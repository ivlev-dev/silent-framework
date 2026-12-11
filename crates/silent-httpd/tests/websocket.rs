use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use silent_httpd::{HttpServer, Request, Response, Service, WebSocketConfig};
use silent_io::Runtime;
use silent_ws::{CloseCode, CloseFrame, Event, Message, Role, WsCodec, WsConfig};

const RFC_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const RFC_ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

struct WsService;

impl Service for WsService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/ws" => Response::websocket(),
            b"/ws-protocol" => Response::websocket_with(WebSocketConfig {
                subprotocols: vec!["chat".to_string()],
                ..WebSocketConfig::default()
            }),
            b"/ws-small" => Response::websocket_with(WebSocketConfig {
                limits: WsConfig {
                    max_frame_size: 128,
                    max_message_size: 128,
                    ..WsConfig::default()
                },
                ..WebSocketConfig::default()
            }),
            _ => Response::text("hello"),
        }
    }
}

fn start_server() -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().unwrap();
        let server = HttpServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        sender.send(server.local_addr()).unwrap();
        runtime
            .block_on(async move { server.serve(WsService).await })
            .unwrap()
            .unwrap();
    });
    receiver.recv().unwrap()
}

struct WsClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    codec: WsCodec,
    pending: VecDeque<Event>,
}

impl WsClient {
    fn connect(address: SocketAddr) -> Self {
        let stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self {
            stream,
            reader,
            codec: WsCodec::new(Role::Client, WsConfig::default()).unwrap(),
            pending: VecDeque::new(),
        }
    }

    fn handshake(&mut self, path: &str, extra: &[(&str, &str)]) -> (u16, HashMap<String, String>) {
        let mut request = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {RFC_KEY}\r\nSec-WebSocket-Version: 13\r\n"
        );
        for (name, value) in extra {
            request.push_str(name);
            request.push_str(": ");
            request.push_str(value);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        self.send_raw(request.as_bytes());
        self.read_head()
    }

    fn send_raw(&mut self, data: &[u8]) {
        self.stream.write_all(data).unwrap();
    }

    fn read_head(&mut self) -> (u16, HashMap<String, String>) {
        let mut status_line = String::new();
        self.reader.read_line(&mut status_line).unwrap();
        let status = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            self.reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
        (status, headers)
    }

    fn send(&mut self, message: &Message) {
        let frame = self.codec.encode_message(message).unwrap();
        self.send_raw(&frame);
    }

    fn send_close(&mut self, close: &CloseFrame) {
        let frame = self.codec.encode_close(close).unwrap();
        self.send_raw(&frame);
    }

    fn recv(&mut self) -> Event {
        if let Some(event) = self.pending.pop_front() {
            return event;
        }
        loop {
            let mut buffer = [0_u8; 4096];
            let read = self.reader.read(&mut buffer).unwrap();
            assert!(read > 0, "соединение закрыто до получения события");
            let events = self.codec.feed(&buffer[..read]).unwrap();
            self.pending.extend(events);
            if let Some(event) = self.pending.pop_front() {
                return event;
            }
        }
    }

    fn expect_eof(&mut self) {
        let mut buffer = [0_u8; 64];
        let read = self.reader.read(&mut buffer).unwrap();
        assert_eq!(read, 0, "ожидалось закрытие соединения");
    }
}

fn raw_handshake(address: SocketAddr, request: &str) -> (u16, HashMap<String, String>) {
    let mut client = WsClient::connect(address);
    client.send_raw(request.as_bytes());
    client.read_head()
}

#[test]
fn handshake_returns_101_with_accept() {
    let address = start_server();
    let mut client = WsClient::connect(address);
    let (status, headers) = client.handshake("/ws", &[]);
    assert_eq!(status, 101);
    assert_eq!(
        headers.get("upgrade").map(String::as_str),
        Some("websocket")
    );
    assert_eq!(
        headers.get("connection").map(String::as_str),
        Some("Upgrade")
    );
    assert_eq!(
        headers.get("sec-websocket-accept").map(String::as_str),
        Some(RFC_ACCEPT)
    );
}

#[test]
fn handshake_selects_subprotocol() {
    let address = start_server();
    let mut client = WsClient::connect(address);
    let (status, headers) = client.handshake(
        "/ws-protocol",
        &[("Sec-WebSocket-Protocol", "chat, superchat")],
    );
    assert_eq!(status, 101);
    assert_eq!(
        headers.get("sec-websocket-protocol").map(String::as_str),
        Some("chat")
    );
}

#[test]
fn handshake_rejects_wrong_upgrade_header() {
    let address = start_server();
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: h2c\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {RFC_KEY}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    let (status, _) = raw_handshake(address, &request);
    assert_eq!(status, 400);
}

#[test]
fn handshake_rejects_missing_connection_upgrade() {
    let address = start_server();
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nSec-WebSocket-Key: {RFC_KEY}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    let (status, _) = raw_handshake(address, &request);
    assert_eq!(status, 400);
}

#[test]
fn handshake_rejects_invalid_key() {
    let address = start_server();
    let request = "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: abc\r\nSec-WebSocket-Version: 13\r\n\r\n";
    let (status, _) = raw_handshake(address, request);
    assert_eq!(status, 400);
}

#[test]
fn handshake_rejects_unsupported_version() {
    let address = start_server();
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {RFC_KEY}\r\nSec-WebSocket-Version: 12\r\n\r\n"
    );
    let (status, headers) = raw_handshake(address, &request);
    assert_eq!(status, 426);
    assert_eq!(
        headers.get("sec-websocket-version").map(String::as_str),
        Some("13")
    );
}

#[test]
fn echoes_text_and_binary() {
    let address = start_server();
    let mut client = WsClient::connect(address);
    let (status, _) = client.handshake("/ws", &[]);
    assert_eq!(status, 101);

    client.send(&Message::text("привет"));
    assert_eq!(client.recv(), Event::Text("привет".to_string()));

    client.send(&Message::binary(vec![0, 1, 2, 255]));
    assert_eq!(client.recv(), Event::Binary(vec![0, 1, 2, 255]));
}

#[test]
fn responds_to_ping_with_pong() {
    let address = start_server();
    let mut client = WsClient::connect(address);
    let (status, _) = client.handshake("/ws", &[]);
    assert_eq!(status, 101);

    let frame = client.codec.encode_ping(b"probe").unwrap();
    client.send_raw(&frame);
    assert_eq!(client.recv(), Event::Pong(b"probe".to_vec()));
}

#[test]
fn echoes_close_and_shuts_down() {
    let address = start_server();
    let mut client = WsClient::connect(address);
    let (status, _) = client.handshake("/ws", &[]);
    assert_eq!(status, 101);

    client.send_close(&CloseFrame::new(Some(CloseCode::NORMAL), "bye"));
    match client.recv() {
        Event::Close(close) => {
            assert_eq!(close.code, Some(CloseCode::NORMAL));
            assert_eq!(close.reason, "bye");
        }
        other => panic!("ожидался close, получено {other:?}"),
    }
    client.expect_eof();
}

#[test]
fn closes_when_frame_exceeds_limit() {
    let address = start_server();
    let mut client = WsClient::connect(address);
    let (status, _) = client.handshake("/ws-small", &[]);
    assert_eq!(status, 101);

    let payload = "x".repeat(200);
    client.send(&Message::text(payload));
    match client.recv() {
        Event::Close(close) => {
            assert_eq!(close.code, Some(CloseCode::TOO_LARGE));
        }
        other => panic!("ожидался close, получено {other:?}"),
    }
    client.expect_eof();
}
