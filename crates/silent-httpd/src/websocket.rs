use std::future::Future;
use std::io;
use std::pin::Pin;

use bytes::Bytes;
use silent_ws::{CloseCode, CloseFrame, Event, Message, WsCodec, WsError};

use crate::transport::Transport;

const READ_CHUNK: usize = 16 * 1024;

/// Максимум ответов, отправляемых на одно входящее сообщение.
///
/// Ответы сверх лимита отбрасываются, соединение остаётся открытым.
pub const DEFAULT_MAX_MESSAGES_PER_EVENT: usize = 64;

/// Максимум суммарного payload ответов на одно входящее сообщение.
///
/// Первый ответ отправляется всегда, последующие — пока сумма не превысит лимит;
/// остальные отбрасываются, соединение остаётся открытым.
pub const DEFAULT_MAX_RESPONSE_BYTES_PER_EVENT: usize = 8 * 1024 * 1024;

/// Обработчик WebSocket-соединения.
///
/// Синхронные методы [`WebSocketService::on_message`] и
/// [`WebSocketService::on_close`] сохраняют прежнее поведение: по умолчанию
/// [`WebSocketService::on_message`] возвращает эхо, [`WebSocketService::on_close`]
/// оставляет стандартный close-ответ.
///
/// Асинхронные методы возвращают `Pin<Box<dyn Future + '_>>`, поэтому типаж
/// остаётся dyn-совместимым (`Arc<dyn WebSocketService>`). Future не обязан быть
/// `Send`: соединение обслуживается в одном потоке runtime.
///
/// Сервер вызывает [`WebSocketService::on_open_async`] после рукопожатия,
/// [`WebSocketService::on_message_many`] на каждое текстовое или бинарное
/// сообщение и [`WebSocketService::on_close_async`] на close-кадр. Общий объём
/// ответов ограничен [`DEFAULT_MAX_MESSAGES_PER_EVENT`] и
/// [`DEFAULT_MAX_RESPONSE_BYTES_PER_EVENT`].
///
/// Паники в future не перехватываются: соединение завершается вместе с задачей
/// runtime.
pub trait WebSocketService: Send + Sync {
    fn on_message(&self, message: Message) -> Option<Message> {
        Some(message)
    }

    fn on_ping(&self, _payload: &[u8]) {}

    fn on_pong(&self, _payload: &[u8]) {}

    fn on_close(&self, _close: &CloseFrame) -> Option<CloseFrame> {
        None
    }

    fn on_open_async(&self) -> Pin<Box<dyn Future<Output = ()> + '_>> {
        Box::pin(async {})
    }

    fn on_message_async(
        &self,
        message: Message,
    ) -> Pin<Box<dyn Future<Output = Option<Message>> + '_>> {
        Box::pin(async move { self.on_message(message) })
    }

    fn on_message_many(
        &self,
        message: Message,
    ) -> Pin<Box<dyn Future<Output = Vec<Message>> + '_>> {
        Box::pin(async move { self.on_message_async(message).await.into_iter().collect() })
    }

    fn on_close_async<'a>(
        &'a self,
        close: &'a CloseFrame,
    ) -> Pin<Box<dyn Future<Output = Option<CloseFrame>> + 'a>> {
        Box::pin(async move { self.on_close(close) })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EchoService;

impl WebSocketService for EchoService {}

pub(crate) async fn serve<T: Transport>(
    transport: &mut T,
    mut codec: WsCodec,
    early: Bytes,
    handler: &dyn WebSocketService,
) -> io::Result<()> {
    let mut buffer = vec![0_u8; READ_CHUNK];
    let mut pending = Some(early);

    handler.on_open_async().await;

    loop {
        let fed = match pending.take() {
            Some(bytes) if !bytes.is_empty() => codec.feed(&bytes),
            _ => {
                let read = transport.read(&mut buffer).await?;
                if read == 0 {
                    return Ok(());
                }
                codec.feed(&buffer[..read])
            }
        };
        let events = match fed {
            Ok(events) => events,
            Err(error) => {
                send_failure(transport, &mut codec, &error).await?;
                return Ok(());
            }
        };

        for event in events {
            match event {
                Event::Text(value) => {
                    let replies = handler.on_message_many(Message::Text(value)).await;
                    write_replies(transport, &mut codec, replies).await?;
                }
                Event::Binary(value) => {
                    let replies = handler.on_message_many(Message::Binary(value)).await;
                    write_replies(transport, &mut codec, replies).await?;
                }
                Event::Ping(payload) => {
                    handler.on_ping(&payload);
                    let frame = codec.encode_pong(&payload).map_err(io::Error::other)?;
                    transport.write_all(&frame).await?;
                }
                Event::Pong(payload) => handler.on_pong(&payload),
                Event::Close(close) => {
                    let reply = handler
                        .on_close_async(&close)
                        .await
                        .unwrap_or_else(|| echo_close(&close));
                    let frame = match codec.encode_close(&reply) {
                        Ok(frame) => frame,
                        Err(_) => codec
                            .encode_close(&CloseFrame::new(reply.code, String::new()))
                            .map_err(io::Error::other)?,
                    };
                    transport.write_all(&frame).await?;
                    return Ok(());
                }
            }
        }
    }
}

async fn write_replies<T: Transport>(
    transport: &mut T,
    codec: &mut WsCodec,
    replies: Vec<Message>,
) -> io::Result<()> {
    let mut bytes = 0_usize;
    for (sent, reply) in replies.into_iter().enumerate() {
        if sent >= DEFAULT_MAX_MESSAGES_PER_EVENT {
            break;
        }
        let length = reply.payload().len();
        if sent > 0 && bytes.saturating_add(length) > DEFAULT_MAX_RESPONSE_BYTES_PER_EVENT {
            break;
        }
        bytes = bytes.saturating_add(length);
        write_message(transport, codec, &reply).await?;
    }
    Ok(())
}

async fn write_message<T: Transport>(
    transport: &mut T,
    codec: &mut WsCodec,
    message: &Message,
) -> io::Result<()> {
    let frame = codec.encode_message(message).map_err(io::Error::other)?;
    transport.write_all(&frame).await
}

async fn send_failure<T: Transport>(
    transport: &mut T,
    codec: &mut WsCodec,
    error: &WsError,
) -> io::Result<()> {
    let Some(code) = error.close_code() else {
        return Ok(());
    };
    let Ok(code) = CloseCode::new(code) else {
        return Ok(());
    };
    let close = CloseFrame::new(Some(code), String::new());
    if let Ok(frame) = codec.encode_close(&close) {
        transport.write_all(&frame).await?;
    }
    Ok(())
}

fn echo_close(close: &CloseFrame) -> CloseFrame {
    let reason = if close.reason.len() <= 123 {
        close.reason.clone()
    } else {
        String::new()
    };
    CloseFrame::new(close.code, reason)
}
