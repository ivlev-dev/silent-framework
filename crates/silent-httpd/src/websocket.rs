use std::io;

use bytes::Bytes;
use silent_ws::{CloseCode, CloseFrame, Event, Message, WsCodec, WsError};

use crate::transport::Transport;

const READ_CHUNK: usize = 16 * 1024;

pub trait WebSocketService: Send + Sync {
    fn on_message(&self, message: Message) -> Option<Message> {
        Some(message)
    }

    fn on_ping(&self, _payload: &[u8]) {}

    fn on_pong(&self, _payload: &[u8]) {}

    fn on_close(&self, _close: &CloseFrame) -> Option<CloseFrame> {
        None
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
                    let message = Message::Text(value);
                    if let Some(reply) = handler.on_message(message) {
                        write_message(transport, &mut codec, &reply).await?;
                    }
                }
                Event::Binary(value) => {
                    let message = Message::Binary(value);
                    if let Some(reply) = handler.on_message(message) {
                        write_message(transport, &mut codec, &reply).await?;
                    }
                }
                Event::Ping(payload) => {
                    handler.on_ping(&payload);
                    let frame = codec.encode_pong(&payload).map_err(io::Error::other)?;
                    transport.write_all(&frame).await?;
                }
                Event::Pong(payload) => handler.on_pong(&payload),
                Event::Close(close) => {
                    let reply = handler
                        .on_close(&close)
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
