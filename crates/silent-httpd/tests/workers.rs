use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use silent_httpd::{HttpServer, Request, Response, Service};
use silent_io::Runtime;
use silent_ws::{Event, Role, WsCodec, WsConfig};

const RFC_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const RFC_ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

#[derive(Clone, Copy)]
struct WorkerService;

impl Service for WorkerService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/ws" => Response::websocket(),
            _ => Response::text(format!("{:?}", thread::current().id())),
        }
    }
}

fn start_workers(workers: usize) -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().unwrap();
        let server = HttpServer::bind_reuseport("127.0.0.1:0".parse().unwrap()).unwrap();
        sender.send(server.local_addr()).unwrap();
        runtime
            .block_on(async move { server.serve_workers(WorkerService, workers).await })
            .unwrap()
            .unwrap();
    });
    receiver.recv().unwrap()
}

fn get_body(address: SocketAddr) -> Vec<u8> {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let position = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap();
    response[position + 4..].to_vec()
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

    fn handshake(&mut self) -> HashMap<String, String> {
        let request = format!(
            "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {RFC_KEY}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        self.stream.write_all(request.as_bytes()).unwrap();
        let mut status_line = String::new();
        self.reader.read_line(&mut status_line).unwrap();
        assert!(
            status_line.starts_with("HTTP/1.1 101 Switching Protocols"),
            "{status_line}"
        );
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
        headers
    }

    fn send_text(&mut self, message: &str) {
        let frame = self.codec.encode_text(message).unwrap();
        self.stream.write_all(&frame).unwrap();
    }

    fn recv(&mut self) -> Event {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return event;
            }
            let mut chunk = [0_u8; 4096];
            let read = self.reader.read(&mut chunk).unwrap();
            assert!(read > 0, "websocket закрылся без ответа");
            self.pending
                .extend(self.codec.feed(&chunk[..read]).unwrap());
        }
    }
}

#[test]
fn serve_workers_distributes_connections_across_threads() {
    const WORKERS: usize = 4;
    const CONNECTIONS: usize = 256;

    let address = start_workers(WORKERS);
    let mut threads = HashSet::new();
    for _ in 0..CONNECTIONS {
        let body = get_body(address);
        let thread = String::from_utf8(body).unwrap();
        assert!(thread.starts_with("ThreadId("), "{thread}");
        threads.insert(thread);
    }

    assert_eq!(
        threads.len(),
        WORKERS,
        "не все worker-потоки обработали соединения: {threads:?}"
    );
}

#[test]
fn serve_workers_supports_websocket() {
    let address = start_workers(2);
    for index in 0..8 {
        let mut client = WsClient::connect(address);
        let headers = client.handshake();
        assert_eq!(
            headers.get("sec-websocket-accept").map(String::as_str),
            Some(RFC_ACCEPT)
        );
        let message = format!("worker echo {index}");
        client.send_text(&message);
        match client.recv() {
            Event::Text(received) => assert_eq!(received, message),
            other => panic!("неожиданное событие: {other:?}"),
        }
    }
}
