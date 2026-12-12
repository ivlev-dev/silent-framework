use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::task::{Context, Poll};
use std::thread;
use std::time::Duration;

use silent_httpd::{
    HttpServer, Message, Request, Response, Service, WebSocketService,
    DEFAULT_MAX_MESSAGES_PER_EVENT,
};
use silent_io::Runtime;
use silent_ws::{CloseCode, CloseFrame, Event, Role, WsCodec, WsConfig};

const RFC_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

struct PendingOnce {
    payload: Option<Message>,
    polls: Arc<AtomicUsize>,
}

impl Future for PendingOnce {
    type Output = Option<Message>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        if self.polls.fetch_add(1, Ordering::SeqCst) == 0 {
            let waker = context.waker().clone();
            let _ = thread::Builder::new().spawn(move || {
                thread::sleep(Duration::from_millis(5));
                waker.wake();
            });
            return Poll::Pending;
        }
        Poll::Ready(self.payload.take())
    }
}

#[derive(Clone, Default)]
struct AsyncEcho {
    opened: Arc<AtomicBool>,
    polls: Arc<AtomicUsize>,
}

impl WebSocketService for AsyncEcho {
    fn on_open_async(&self) -> Pin<Box<dyn Future<Output = ()> + '_>> {
        self.opened.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn on_message_async(
        &self,
        message: Message,
    ) -> Pin<Box<dyn Future<Output = Option<Message>> + '_>> {
        let opened = if self.opened.load(Ordering::SeqCst) {
            "opened"
        } else {
            "closed"
        };
        let text = format!("{opened}:{}", String::from_utf8_lossy(message.payload()));
        Box::pin(PendingOnce {
            payload: Some(Message::text(text)),
            polls: Arc::clone(&self.polls),
        })
    }
}

struct WsService {
    handler: Arc<dyn WebSocketService>,
}

impl Service for WsService {
    async fn call(&self, _request: Request) -> Response {
        Response::websocket_handler(Arc::clone(&self.handler))
    }
}

fn start_server(handler: Arc<dyn WebSocketService>) -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = HttpServer::bind("127.0.0.1:0".parse().expect("addr")).expect("bind");
        sender.send(server.local_addr()).expect("send");
        runtime
            .block_on(async move { server.serve(WsService { handler }).await })
            .expect("serve")
            .expect("server");
    });
    receiver.recv().expect("address")
}

struct WsClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    codec: WsCodec,
    pending: VecDeque<Event>,
}

impl WsClient {
    fn connect(address: SocketAddr) -> Self {
        let stream = TcpStream::connect(address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let reader = BufReader::new(stream.try_clone().expect("clone"));
        Self {
            stream,
            reader,
            codec: WsCodec::new(Role::Client, WsConfig::default()).expect("codec"),
            pending: VecDeque::new(),
        }
    }

    fn handshake(&mut self) {
        let request = format!(
            "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {RFC_KEY}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        self.stream
            .write_all(request.as_bytes())
            .expect("handshake");
        let mut headers = HashMap::new();
        let mut status_line = String::new();
        self.reader
            .read_line(&mut status_line)
            .expect("status line");
        assert!(
            status_line.starts_with("HTTP/1.1 101"),
            "unexpected: {status_line}"
        );
        loop {
            let mut line = String::new();
            self.reader.read_line(&mut line).expect("header");
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').expect("header pair");
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }

    fn send(&mut self, message: &Message) {
        let frame = self.codec.encode_message(message).expect("encode");
        self.stream.write_all(&frame).expect("write");
    }

    fn send_close(&mut self, close: &CloseFrame) {
        let frame = self.codec.encode_close(close).expect("encode close");
        self.stream.write_all(&frame).expect("write close");
    }

    fn recv(&mut self) -> Event {
        if let Some(event) = self.pending.pop_front() {
            return event;
        }
        loop {
            let mut buffer = [0_u8; 4096];
            let read = self.reader.read(&mut buffer).expect("read");
            assert!(read > 0, "connection closed early");
            let events = self.codec.feed(&buffer[..read]).expect("feed");
            self.pending.extend(events);
            if let Some(event) = self.pending.pop_front() {
                return event;
            }
        }
    }
}

#[test]
fn service_is_object_safe_and_awaits_pending() {
    let service = AsyncEcho::default();
    let erased: Arc<dyn WebSocketService> = Arc::new(service.clone());
    let runtime = Runtime::new().expect("runtime");
    let reply = runtime
        .block_on(async {
            erased.on_open_async().await;
            erased.on_message_async(Message::text("hi")).await
        })
        .expect("block_on");

    assert_eq!(reply, Some(Message::text("opened:hi")));
    assert!(service.polls.load(Ordering::SeqCst) >= 2);
}

#[test]
fn real_connection_awaits_async_handler() {
    let service = Arc::new(AsyncEcho::default());
    let address = start_server(Arc::clone(&service) as Arc<dyn WebSocketService>);
    let mut client = WsClient::connect(address);
    client.handshake();

    client.send(&Message::text("ping"));
    assert_eq!(client.recv(), Event::Text("opened:ping".to_owned()));
    assert!(service.opened.load(Ordering::SeqCst));
}

#[derive(Clone)]
struct ManyReplies {
    count: usize,
}

impl WebSocketService for ManyReplies {
    fn on_message_many(
        &self,
        _message: Message,
    ) -> Pin<Box<dyn Future<Output = Vec<Message>> + '_>> {
        let replies = (0..self.count)
            .map(|index| Message::text(index.to_string()))
            .collect();
        Box::pin(async move { replies })
    }
}

#[test]
fn sends_every_reply_from_many() {
    let address = start_server(Arc::new(ManyReplies { count: 3 }));
    let mut client = WsClient::connect(address);
    client.handshake();

    client.send(&Message::text("go"));
    for index in 0..3 {
        assert_eq!(
            client.recv(),
            Event::Text(index.to_string()),
            "reply {index}"
        );
    }
}

#[test]
fn caps_replies_per_event() {
    let address = start_server(Arc::new(ManyReplies { count: 1000 }));
    let mut client = WsClient::connect(address);
    client.handshake();

    client.send(&Message::text("go"));
    for index in 0..DEFAULT_MAX_MESSAGES_PER_EVENT {
        assert_eq!(
            client.recv(),
            Event::Text(index.to_string()),
            "reply {index}"
        );
    }

    let ping = client.codec.encode_ping(b"probe").expect("ping");
    client.stream.write_all(&ping).expect("ping write");
    assert_eq!(client.recv(), Event::Pong(b"probe".to_vec()));
}

struct CloseService;

impl WebSocketService for CloseService {
    fn on_close(&self, close: &CloseFrame) -> Option<CloseFrame> {
        Some(CloseFrame::new(
            close.code,
            format!("handled:{}", close.reason),
        ))
    }
}

#[test]
fn close_uses_async_close_path() {
    let address = start_server(Arc::new(CloseService));
    let mut client = WsClient::connect(address);
    client.handshake();

    client.send_close(&CloseFrame::new(Some(CloseCode::NORMAL), "bye"));
    match client.recv() {
        Event::Close(close) => {
            assert_eq!(close.code, Some(CloseCode::NORMAL));
            assert_eq!(close.reason, "handled:bye");
        }
        other => panic!("expected close, got {other:?}"),
    }
}

#[derive(Clone, Copy)]
struct SyncEcho;

impl WebSocketService for SyncEcho {
    fn on_message(&self, message: Message) -> Option<Message> {
        Some(Message::text(format!(
            "sync:{}",
            String::from_utf8_lossy(message.payload())
        )))
    }
}

#[test]
fn default_async_message_uses_sync_handler() {
    let address = start_server(Arc::new(SyncEcho));
    let mut client = WsClient::connect(address);
    client.handshake();

    client.send(&Message::text("hello"));
    assert_eq!(client.recv(), Event::Text("sync:hello".to_owned()));
}
