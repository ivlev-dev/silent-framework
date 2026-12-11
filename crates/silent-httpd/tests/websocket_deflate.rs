use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use silent_httpd::{HttpServer, Request, Response, Service, WebSocketConfig};
use silent_io::Runtime;
use silent_ws::{Event, Extensions, Message, PerMessageDeflateConfig, Role, WsCodec, WsConfig};

const RFC_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

struct DeflateService;

impl Service for DeflateService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/ws-deflate" => Response::websocket_with(WebSocketConfig {
                limits: WsConfig {
                    extensions: Extensions {
                        permessage_deflate: Some(PerMessageDeflateConfig {
                            server_max_window_bits: Some(12),
                            client_max_window_bits: Some(11),
                            server_no_context_takeover: true,
                            client_no_context_takeover: true,
                        }),
                    },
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
            .block_on(async move { server.serve(DeflateService).await })
            .unwrap()
            .unwrap();
    });
    receiver.recv().unwrap()
}

struct WsClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    codec: WsCodec,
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
        self.stream.write_all(request.as_bytes()).unwrap();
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

    fn set_config(&mut self, config: WsConfig) {
        self.codec = WsCodec::new(Role::Client, config).unwrap();
    }

    fn send(&mut self, message: &Message) {
        let frame = self.codec.encode_message(message).unwrap();
        self.stream.write_all(&frame).unwrap();
    }

    fn recv(&mut self) -> Event {
        loop {
            let mut buffer = [0_u8; 4096];
            let read = self.reader.read(&mut buffer).unwrap();
            assert!(read > 0, "connection closed before an event arrived");
            let events = self.codec.feed(&buffer[..read]).unwrap();
            if let Some(event) = events.into_iter().next() {
                return event;
            }
        }
    }
}

fn deflate_config() -> PerMessageDeflateConfig {
    PerMessageDeflateConfig {
        server_max_window_bits: Some(12),
        client_max_window_bits: Some(11),
        server_no_context_takeover: true,
        client_no_context_takeover: true,
    }
}

#[test]
fn websocket_config_negotiates_permessage_deflate_and_echoes_compressed_messages() {
    let address = start_server();
    let mut client = WsClient::connect(address);
    let (status, headers) = client.handshake(
        "/ws-deflate",
        &[(
            "Sec-WebSocket-Extensions",
            "permessage-deflate; client_max_window_bits; server_max_window_bits=15",
        )],
    );
    assert_eq!(status, 101);
    let extension = headers
        .get("sec-websocket-extensions")
        .expect("extension must be negotiated");
    for expected in [
        "permessage-deflate",
        "server_max_window_bits=12",
        "client_max_window_bits=11",
        "server_no_context_takeover",
        "client_no_context_takeover",
    ] {
        assert!(extension.contains(expected), "{extension}");
    }

    client.set_config(WsConfig {
        extensions: Extensions {
            permessage_deflate: Some(deflate_config()),
        },
        ..WsConfig::default()
    });

    let text = "compressed over silent-httpd ".repeat(32);
    client.send(&Message::text(&text));
    assert_eq!(client.recv(), Event::Text(text));

    let binary = vec![7u8; 4096];
    client.send(&Message::binary(binary.clone()));
    assert_eq!(client.recv(), Event::Binary(binary));
}

#[test]
fn invalid_extension_offer_is_ignored_by_the_server() {
    let address = start_server();
    let mut client = WsClient::connect(address);
    let (status, headers) = client.handshake(
        "/ws-deflate",
        &[(
            "Sec-WebSocket-Extensions",
            "permessage-deflate; server_max_window_bits=7",
        )],
    );
    assert_eq!(status, 101);
    assert!(!headers.contains_key("sec-websocket-extensions"));

    let text = "plain echo";
    client.send(&Message::text(text));
    assert_eq!(client.recv(), Event::Text(text.to_owned()));
}
