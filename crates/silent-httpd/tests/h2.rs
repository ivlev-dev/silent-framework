use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{self, Cursor, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::pin::Pin;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use silent_hpack::{Decoder, Encoder, HeaderField};
use silent_http::h2::{error_code, Connection, Event};
use silent_http::{HeaderName, HeaderValue, Headers, Limits, StatusCode};
use silent_httpd::{
    h2, select_protocol, HttpServer, Protocol, Request, Response, Service, Transport,
};
use silent_io::Runtime;
use silent_tls::TlsAcceptor;

#[derive(Clone, Copy)]
struct TestService;

impl Service for TestService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/" => Response::text("hello"),
            b"/echo" => Response::text(request.body),
            b"/big" => Response::new(StatusCode::OK, Bytes::from(big_body()))
                .header("content-type", "application/octet-stream"),
            _ => Response::not_found(),
        }
    }
}

fn big_body() -> Vec<u8> {
    (0..100_000_u32).map(|index| (index % 251) as u8).collect()
}

#[derive(Default)]
struct PipeState {
    client_to_server: VecDeque<u8>,
    server_to_client: VecDeque<u8>,
    closed: bool,
    waker: Option<Waker>,
}

#[derive(Clone, Default)]
struct Pipe {
    state: Arc<Mutex<PipeState>>,
}

impl Pipe {
    fn push_request(&self, data: &[u8]) {
        let mut state = self.state.lock().unwrap();
        state.client_to_server.extend(data.iter().copied());
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }

    fn take_response(&self) -> Vec<u8> {
        let mut state = self.state.lock().unwrap();
        state.server_to_client.drain(..).collect()
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }
}

struct MockTransport {
    pipe: Pipe,
}

impl MockTransport {
    fn new(pipe: Pipe) -> Self {
        Self { pipe }
    }
}

impl Transport for MockTransport {
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pipe = self.pipe.clone();
        std::future::poll_fn(move |cx| {
            let mut state = pipe.state.lock().unwrap();
            if state.client_to_server.is_empty() {
                if state.closed {
                    return Poll::Ready(Ok(0));
                }
                state.waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let take = state.client_to_server.len().min(buf.len());
            for slot in buf.iter_mut().take(take) {
                *slot = state.client_to_server.pop_front().unwrap();
            }
            Poll::Ready(Ok(take))
        })
        .await
    }

    async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut state = self.pipe.state.lock().unwrap();
        state.server_to_client.extend(data.iter().copied());
        Ok(())
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        self.pipe.close();
        Ok(())
    }
}

#[derive(Default)]
struct ClientResponse {
    status: u16,
    headers: Headers,
    body: Vec<u8>,
    ended: bool,
    reset: Option<u32>,
}

struct Harness<'a> {
    server: Pin<Box<dyn Future<Output = io::Result<()>> + 'a>>,
    pipe: Pipe,
    connection: Connection,
    encoder: Encoder,
    decoder: Decoder,
    responses: HashMap<u32, ClientResponse>,
    goaway: Option<u32>,
    settings_ack: bool,
    ping_ack: bool,
    done: bool,
}

impl<'a> Harness<'a> {
    fn new(transport: &'a mut MockTransport, service: &'a TestService, limits: Limits) -> Self {
        let pipe = transport.pipe.clone();
        let mut connection = Connection::client();
        connection.start().unwrap();
        let output = connection.take_output();
        pipe.push_request(&output);
        Self {
            server: Box::pin(h2::serve(transport, service, limits)),
            pipe,
            connection,
            encoder: Encoder::new(4096),
            decoder: Decoder::new(4096),
            responses: HashMap::new(),
            goaway: None,
            settings_ack: false,
            ping_ack: false,
            done: false,
        }
    }

    fn request(
        &mut self,
        stream_id: u32,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        end_stream: bool,
    ) {
        let mut fields = vec![
            HeaderField::new(":method", method),
            HeaderField::new(":scheme", "https"),
            HeaderField::new(":path", path),
            HeaderField::new(":authority", "localhost"),
        ];
        for (name, value) in extra {
            fields.push(HeaderField::new(*name, *value));
        }
        let block = self.encoder.encode(&fields).unwrap();
        self.connection
            .send_headers(stream_id, Bytes::from(block), end_stream)
            .unwrap();
        self.flush_client();
    }

    fn post(&mut self, stream_id: u32, path: &str, body: &[u8]) {
        let length = body.len().to_string();
        self.request(
            stream_id,
            "POST",
            path,
            &[("content-length", &length)],
            false,
        );
        self.connection
            .send_data(stream_id, Bytes::copy_from_slice(body), true)
            .unwrap();
        self.flush_client();
    }

    fn flush_client(&mut self) {
        let output = self.connection.take_output();
        if !output.is_empty() {
            self.pipe.push_request(&output);
        }
    }

    fn step(&mut self) -> bool {
        if self.done {
            return true;
        }
        let mut context = Context::from_waker(Waker::noop());
        if let Poll::Ready(result) = self.server.as_mut().poll(&mut context) {
            result.unwrap();
            self.done = true;
        }
        let data = self.pipe.take_response();
        if !data.is_empty() {
            let events = self.connection.feed(&data).unwrap();
            for event in events {
                self.handle_event(event);
            }
        }
        self.flush_client();
        self.done
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Settings { .. } => {
                self.connection.send_settings_ack().unwrap();
            }
            Event::SettingsAck => self.settings_ack = true,
            Event::Headers {
                stream_id,
                end_stream,
                header_block,
            } => {
                let (fields, _) = self.decoder.decode(&header_block).unwrap();
                let mut status = None;
                let mut headers = Headers::new();
                for field in fields {
                    if field.name.as_slice() == b":status" {
                        let value = std::str::from_utf8(&field.value).unwrap();
                        status = Some(value.parse::<u16>().unwrap());
                    } else {
                        headers.append(
                            HeaderName::parse(&field.name).unwrap(),
                            HeaderValue::parse(&field.value).unwrap(),
                        );
                    }
                }
                let response = self.responses.entry(stream_id).or_default();
                if let Some(status) = status {
                    response.status = status;
                    response.headers = headers;
                }
                if end_stream {
                    response.ended = true;
                }
            }
            Event::Data {
                stream_id,
                end_stream,
                data,
            } => {
                if !data.is_empty() {
                    let increment = u32::try_from(data.len()).unwrap();
                    self.connection.send_window_update(0, increment).unwrap();
                    self.connection
                        .send_window_update(stream_id, increment)
                        .unwrap();
                }
                let response = self.responses.entry(stream_id).or_default();
                response.body.extend_from_slice(&data);
                if end_stream {
                    response.ended = true;
                }
            }
            Event::RstStream {
                stream_id,
                error_code: code,
            } => {
                self.responses.entry(stream_id).or_default().reset = Some(code);
            }
            Event::Ping { ack: false, opaque } => {
                self.connection.send_ping_ack(opaque).unwrap();
            }
            Event::Ping { ack: true, .. } => self.ping_ack = true,
            Event::GoAway {
                error_code: code, ..
            } => self.goaway = Some(code),
            Event::WindowUpdate { .. } | Event::Priority { .. } => {}
        }
    }

    fn wait(&mut self, stream_id: u32) -> ClientResponse {
        for _ in 0..512 {
            if self
                .responses
                .get(&stream_id)
                .is_some_and(|response| response.ended)
            {
                return self.responses.remove(&stream_id).unwrap();
            }
            self.step();
        }
        panic!("нет ответа для потока {stream_id}");
    }

    fn wait_goaway(&mut self) -> u32 {
        for _ in 0..64 {
            if let Some(code) = self.goaway {
                return code;
            }
            self.step();
        }
        panic!("GOAWAY не получен");
    }
}

fn new_harness<'a>(
    transport: &'a mut MockTransport,
    service: &'a TestService,
    limits: Limits,
) -> Harness<'a> {
    Harness::new(transport, service, limits)
}

#[test]
fn serves_get() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.request(1, "GET", "/", &[], true);
    let response = harness.wait(1);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"hello");
    assert_eq!(
        response.headers.get_str("content-type").unwrap().as_bytes(),
        b"text/plain; charset=utf-8"
    );
    assert_eq!(
        response
            .headers
            .get_str("content-length")
            .unwrap()
            .as_bytes(),
        b"5"
    );
}

#[test]
fn serves_post_body() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.post(1, "/echo", b"hello world");
    let response = harness.wait(1);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"hello world");
}

#[test]
fn supports_multiple_streams() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.request(1, "GET", "/", &[], true);
    harness.request(3, "GET", "/missing", &[], true);
    harness.post(5, "/echo", b"stream five");
    let first = harness.wait(1);
    let second = harness.wait(3);
    let third = harness.wait(5);
    assert_eq!(first.body, b"hello");
    assert_eq!(second.status, 404);
    assert_eq!(second.body, b"not found");
    assert_eq!(third.body, b"stream five");
}

#[test]
fn head_has_length_without_body() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.request(1, "HEAD", "/", &[], true);
    let response = harness.wait(1);
    assert_eq!(response.status, 200);
    assert_eq!(
        response
            .headers
            .get_str("content-length")
            .unwrap()
            .as_bytes(),
        b"5"
    );
    assert!(response.body.is_empty());
}

#[test]
fn returns_404_for_unknown_path() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.request(1, "GET", "/nope", &[], true);
    let response = harness.wait(1);
    assert_eq!(response.status, 404);
    assert_eq!(response.body, b"not found");
}

#[test]
fn acknowledges_settings_and_ping() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    for _ in 0..8 {
        if harness.settings_ack {
            break;
        }
        harness.step();
    }
    assert!(harness.settings_ack, "сервер не подтвердил SETTINGS");
    harness.connection.send_ping([7; 8]).unwrap();
    harness.flush_client();
    for _ in 0..8 {
        if harness.ping_ack {
            break;
        }
        harness.step();
    }
    assert!(harness.ping_ack, "сервер не ответил на PING");
}

#[test]
fn rst_stream_cancels_request() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.request(1, "GET", "/", &[], false);
    harness
        .connection
        .send_rst_stream(1, error_code::CANCEL)
        .unwrap();
    harness.flush_client();
    harness.step();
    harness.step();
    assert!(!harness.responses.contains_key(&1));
    harness.request(3, "GET", "/", &[], true);
    let response = harness.wait(3);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"hello");
    assert!(!harness.responses.contains_key(&1));
}

#[test]
fn rst_stream_after_end_stream_in_same_batch_keeps_connection() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.request(1, "GET", "/", &[], true);
    harness
        .connection
        .send_rst_stream(1, error_code::CANCEL)
        .unwrap();
    harness.connection.send_ping([9; 8]).unwrap();
    harness.flush_client();
    for _ in 0..8 {
        if harness.ping_ack {
            break;
        }
        harness.step();
    }
    assert!(harness.ping_ack, "сервер закрыл соединение вместо PING ACK");
    assert!(!harness.responses.contains_key(&1));
    assert!(!harness.done, "соединение не должно закрываться после RST");
    harness.request(3, "GET", "/", &[], true);
    let response = harness.wait(3);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"hello");
}

#[test]
fn header_limit_closes_connection() {
    let limits = Limits {
        max_header_bytes: 256,
        ..Limits::default()
    };
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, limits);
    let huge = "x".repeat(1024);
    harness.request(1, "GET", "/", &[("x-big", huge.as_str())], true);
    assert_eq!(harness.wait_goaway(), error_code::COMPRESSION_ERROR);
    assert!(harness.done);
}

#[test]
fn large_response_respects_flow_control() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.request(1, "GET", "/big", &[], true);
    let response = harness.wait(1);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, big_body());
}

#[test]
fn selects_alpn_protocol() {
    assert_eq!(select_protocol(Some(b"h2")), Protocol::Http2);
    assert_eq!(select_protocol(Some(b"http/1.1")), Protocol::Http11);
    assert_eq!(select_protocol(Some(b"h3")), Protocol::Http11);
    assert_eq!(select_protocol(None), Protocol::Http11);
}

#[test]
fn closes_when_client_disconnects() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = new_harness(&mut transport, &service, Limits::default());
    harness.step();
    harness.pipe.close();
    assert!(harness.step());
}

fn start_tls_server() -> (SocketAddr, CertificateDer<'static>) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let acceptor = TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .unwrap();
    let certificate = cert.der().clone();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().unwrap();
        let server = HttpServer::bind("127.0.0.1:0".parse().unwrap())
            .unwrap()
            .tls(acceptor);
        sender.send(server.local_addr()).unwrap();
        runtime
            .block_on(async move { server.serve(TestService).await })
            .unwrap()
            .unwrap();
    });
    (receiver.recv().unwrap(), certificate)
}

fn start_tls_workers(workers: usize) -> (SocketAddr, CertificateDer<'static>) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let acceptor = TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .unwrap();
    let certificate = cert.der().clone();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().unwrap();
        let server = HttpServer::bind_reuseport("127.0.0.1:0".parse().unwrap())
            .unwrap()
            .tls(acceptor);
        sender.send(server.local_addr()).unwrap();
        runtime
            .block_on(async move { server.serve_workers(TestService, workers).await })
            .unwrap()
            .unwrap();
    });
    (receiver.recv().unwrap(), certificate)
}

fn tls_client(
    address: SocketAddr,
    certificate: CertificateDer<'static>,
) -> (TcpStream, ClientConnection) {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    let mut config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let mut connection =
        ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").unwrap())
            .unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let mut output = Vec::new();
        while connection.write_tls(&mut output).unwrap() > 0 {}
        if !output.is_empty() {
            stream.write_all(&output).unwrap();
        }
        if !connection.is_handshaking() {
            break;
        }
        let read = stream.read(&mut buffer).unwrap();
        assert!(read > 0, "TLS server closed during handshake");
        connection
            .read_tls(&mut Cursor::new(&buffer[..read]))
            .unwrap();
        connection.process_new_packets().unwrap();
    }
    (stream, connection)
}

fn tls_write(stream: &mut TcpStream, connection: &mut ClientConnection, data: &[u8]) {
    connection.writer().write_all(data).unwrap();
    let mut output = Vec::new();
    while connection.write_tls(&mut output).unwrap() > 0 {}
    stream.write_all(&output).unwrap();
}

fn tls_read(stream: &mut TcpStream, connection: &mut ClientConnection) -> Option<Vec<u8>> {
    let mut buffer = [0_u8; 16 * 1024];
    let read = stream.read(&mut buffer).unwrap();
    if read == 0 {
        return None;
    }
    connection
        .read_tls(&mut Cursor::new(&buffer[..read]))
        .unwrap();
    connection.process_new_packets().unwrap();
    let mut output = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match connection.reader().read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => output.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("TLS read error: {error}"),
        }
    }
    Some(output)
}

fn h2_over_tls(address: SocketAddr, certificate: CertificateDer<'static>) -> (u16, Vec<u8>) {
    let (mut stream, mut tls) = tls_client(address, certificate);
    assert_eq!(tls.alpn_protocol(), Some(b"h2".as_slice()));

    let mut client = Connection::client();
    client.start().unwrap();
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096);
    let fields = vec![
        HeaderField::new(":method", "GET"),
        HeaderField::new(":scheme", "https"),
        HeaderField::new(":path", "/"),
        HeaderField::new(":authority", "localhost"),
    ];
    let block = encoder.encode(&fields).unwrap();
    client.send_headers(1, Bytes::from(block), true).unwrap();
    tls_write(&mut stream, &mut tls, &client.take_output());

    let mut status = 0u16;
    let mut body = Vec::new();
    let mut ended = false;
    for _ in 0..64 {
        let Some(chunk) = tls_read(&mut stream, &mut tls) else {
            break;
        };
        for event in client.feed(&chunk).unwrap() {
            match event {
                Event::Settings { .. } => client.send_settings_ack().unwrap(),
                Event::Headers {
                    stream_id: 1,
                    end_stream,
                    header_block,
                } => {
                    let (fields, _) = decoder.decode(&header_block).unwrap();
                    for field in fields {
                        if field.name.as_slice() == b":status" {
                            status = std::str::from_utf8(&field.value)
                                .unwrap()
                                .parse::<u16>()
                                .unwrap();
                        }
                    }
                    if end_stream {
                        ended = true;
                    }
                }
                Event::Data {
                    stream_id: 1,
                    end_stream,
                    data,
                } => {
                    body.extend_from_slice(&data);
                    if end_stream {
                        ended = true;
                    }
                }
                _ => {}
            }
        }
        let output = client.take_output();
        if !output.is_empty() {
            tls_write(&mut stream, &mut tls, &output);
        }
        if ended {
            break;
        }
    }
    (status, body)
}

#[test]
fn tls_alpn_selects_h2() {
    let (address, certificate) = start_tls_server();
    let (status, body) = h2_over_tls(address, certificate);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello");
}

#[test]
fn tls_alpn_selects_h2_with_workers() {
    let (address, certificate) = start_tls_workers(4);
    for _ in 0..16 {
        let (status, body) = h2_over_tls(address, certificate.clone());
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");
    }
}
