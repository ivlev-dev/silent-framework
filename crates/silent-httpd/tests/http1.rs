use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use silent_http::StatusCode;
use silent_httpd::{HttpServer, Request, Response, Service};
use silent_io::Runtime;

struct TestService;

impl Service for TestService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/" => Response::text("hello"),
            b"/echo" => Response::text(request.body),
            b"/medium" => Response::new(StatusCode::OK, Bytes::from(vec![b'm'; 4096])),
            b"/large" => Response::new(StatusCode::OK, Bytes::from(vec![b'l'; 128 * 1024])),
            _ => Response::not_found(),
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
            .block_on(async move { server.serve(TestService).await })
            .unwrap()
            .unwrap();
    });
    receiver.recv().unwrap()
}

struct Client {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Client {
    fn connect(address: SocketAddr) -> Self {
        let stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self { stream, reader }
    }

    fn send(&mut self, request: &[u8]) {
        self.stream.write_all(request).unwrap();
    }

    fn response(&mut self, read_body: bool) -> (u16, HashMap<String, String>, Vec<u8>) {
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
        let length = headers
            .get("content-length")
            .map(|value| value.parse().unwrap())
            .unwrap_or(0);
        let mut body = vec![0; if read_body { length } else { 0 }];
        if read_body {
            self.reader.read_exact(&mut body).unwrap();
            if length == 0 {
                body.clear();
            }
        }
        (status, headers, body)
    }
}

#[test]
fn serves_get_and_keep_alive() {
    let address = start_server();
    let mut client = Client::connect(address);
    client.send(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n");
    let (status, headers, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello");
    assert_eq!(
        headers.get("content-type").unwrap(),
        "text/plain; charset=utf-8"
    );
    client.send(b"GET /missing HTTP/1.1\r\nHost: test\r\n\r\n");
    let (status, _, body) = client.response(true);
    assert_eq!(status, 404);
    assert_eq!(body, b"not found");
}

#[test]
fn serves_repeated_identical_keep_alive_requests() {
    let address = start_server();
    let mut client = Client::connect(address);
    for _ in 0..3 {
        client.send(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n");
        let (status, headers, body) = client.response(true);
        assert_eq!(status, 200);
        assert_eq!(headers.get("content-length").unwrap(), "5");
        assert_eq!(body, b"hello");
    }
    client.send(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let (status, _, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello");
}

#[test]
fn supports_post_body_and_pipelining() {
    let address = start_server();
    let mut client = Client::connect(address);
    client.send(
        b"POST /echo HTTP/1.1\r\nHost: test\r\nContent-Length: 5\r\n\r\nworld\
          GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n",
    );
    let (status, _, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(body, b"world");
    let (status, _, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello");
}

#[test]
fn pipelined_responses_keep_order_and_complete() {
    const REQUESTS: usize = 32;
    let address = start_server();
    let mut client = Client::connect(address);
    let mut batch = Vec::new();
    for index in 0..REQUESTS {
        if index % 2 == 0 {
            batch.extend_from_slice(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n");
        } else {
            batch.extend_from_slice(b"GET /missing HTTP/1.1\r\nHost: test\r\n\r\n");
        }
    }
    batch.extend_from_slice(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    client.send(&batch);
    for index in 0..REQUESTS {
        let (status, _, body) = client.response(true);
        if index % 2 == 0 {
            assert_eq!(status, 200);
            assert_eq!(body, b"hello");
        } else {
            assert_eq!(status, 404);
            assert_eq!(body, b"not found");
        }
    }
    let (status, _, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello");
}

#[test]
fn pipelined_fixed_responses_mix_small_and_large_bodies() {
    let address = start_server();
    let mut client = Client::connect(address);
    client.send(
        b"GET /medium HTTP/1.1\r\nHost: test\r\n\r\n\
          GET /large HTTP/1.1\r\nHost: test\r\n\r\n\
          GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n",
    );
    let (status, headers, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(headers.get("content-length").unwrap(), "4096");
    assert!(body.iter().all(|&byte| byte == b'm'));
    let (status, headers, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(headers.get("content-length").unwrap(), "131072");
    assert!(body.iter().all(|&byte| byte == b'l'));
    let (status, _, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello");
}

#[test]
fn supports_chunked_request() {
    let address = start_server();
    let mut client = Client::connect(address);
    client.send(
        b"POST /echo HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
          5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
    );
    let (status, _, body) = client.response(true);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello world");
}

#[test]
fn head_has_length_but_no_body() {
    let address = start_server();
    let mut client = Client::connect(address);
    client.send(b"HEAD / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let (status, headers, body) = client.response(false);
    assert_eq!(status, 200);
    assert_eq!(headers.get("content-length").unwrap(), "5");
    assert!(body.is_empty());
}

#[test]
fn returns_404_for_unknown_path() {
    let address = start_server();
    let mut client = Client::connect(address);
    client.send(b"GET /nope HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let (status, _, body) = client.response(true);
    assert_eq!(status, 404);
    assert_eq!(body, b"not found");
}

#[test]
fn connect_still_returns_not_implemented() {
    let address = start_server();
    let mut client = Client::connect(address);
    client.send(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n");
    let (status, _, body) = client.response(true);
    assert_eq!(status, 501);
    assert_eq!(body, b"tunnel is not supported");
}
