use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use silent_hpack::{Decoder, Encoder, HeaderField};
use silent_http::h2::{error_code, setting_id, Connection, Event, Setting};
use silent_http::{
    sse_body, ChannelBody, HeaderName, HeaderValue, Headers, Limits, SseEvent, StatusCode,
    StreamBody,
};
use silent_httpd::{h2, HttpServer, Request, Response, Service, Transport};
use silent_io::Runtime;

static RST_POLLS: AtomicUsize = AtomicUsize::new(0);

struct TestService;

impl TestService {
    fn stream() -> Response {
        Response::stream(
            StatusCode::OK,
            Headers::new(),
            StreamBody::from_iter(vec![
                Bytes::from_static(b"hello"),
                Bytes::from_static(b" "),
                Bytes::from_static(b"world"),
            ]),
        )
    }

    fn big_stream() -> Response {
        let chunks = (0..16)
            .map(|_| Bytes::from(vec![b'x'; 1024]))
            .collect::<Vec<_>>();
        Response::stream(
            StatusCode::OK,
            Headers::new(),
            StreamBody::from_iter(chunks),
        )
    }

    fn error_stream() -> Response {
        let mut sent = false;
        Response::stream(
            StatusCode::OK,
            Headers::new(),
            StreamBody::from_fn(move |_| {
                if sent {
                    Poll::Ready(Some(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "stream failed",
                    ))))
                } else {
                    sent = true;
                    Poll::Ready(Some(Ok(Bytes::from_static(b"partial"))))
                }
            }),
        )
    }

    fn dropped_stream() -> Response {
        let (body, mut sender) = ChannelBody::pair(4);
        silent_io::spawn(async move {
            let _ = sender.send(Bytes::from_static(b"partial")).await;
            drop(sender);
        });
        Response::stream(StatusCode::OK, Headers::new(), body)
    }

    fn reset_stream() -> Response {
        Response::stream(
            StatusCode::OK,
            Headers::new(),
            StreamBody::from_fn(|_| {
                let polls = RST_POLLS.fetch_add(1, Ordering::SeqCst);
                if polls == 0 {
                    Poll::Ready(Some(Ok(Bytes::from_static(b"first"))))
                } else {
                    Poll::Pending
                }
            }),
        )
    }
}

impl Service for TestService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/" => Response::text("hello"),
            b"/stream" => Self::stream(),
            b"/big-stream" => Self::big_stream(),
            b"/empty-stream" => {
                Response::stream(StatusCode::OK, Headers::new(), StreamBody::empty())
            }
            b"/sse" => Response::sse(sse_body(vec![
                SseEvent::new().event("tick").id("1").data("one"),
                SseEvent::new().data("two"),
            ])),
            b"/error" => Self::error_stream(),
            b"/drop" => Self::dropped_stream(),
            b"/rst" => Self::reset_stream(),
            b"/no-content" => Response::stream(
                StatusCode::NO_CONTENT,
                Headers::new(),
                StreamBody::from_iter(vec![Bytes::from_static(b"ignored")]),
            ),
            b"/not-modified" => Response::stream(
                StatusCode::NOT_MODIFIED,
                Headers::new(),
                StreamBody::from_iter(vec![Bytes::from_static(b"ignored")]),
            ),
            _ => Response::not_found(),
        }
    }
}

struct RawClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl RawClient {
    fn connect(address: SocketAddr) -> Self {
        let stream = TcpStream::connect(address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("write timeout");
        let reader = BufReader::new(stream.try_clone().expect("clone"));
        Self { stream, reader }
    }

    fn send(&mut self, request: &[u8]) {
        self.stream.write_all(request).expect("write request");
    }

    fn head(&mut self) -> (u16, HashMap<String, String>) {
        let mut status_line = String::new();
        self.reader
            .read_line(&mut status_line)
            .expect("status line");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .expect("status")
            .parse()
            .expect("status number");
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            self.reader.read_line(&mut line).expect("header line");
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').expect("header");
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
        (status, headers)
    }

    fn read_chunked(&mut self) -> Vec<u8> {
        let mut body = Vec::new();
        loop {
            let mut line = String::new();
            self.reader.read_line(&mut line).expect("chunk size");
            let size = usize::from_str_radix(line.trim(), 16).expect("chunk size number");
            if size == 0 {
                let mut trailers = String::new();
                self.reader
                    .read_line(&mut trailers)
                    .expect("chunk trailers");
                return body;
            }
            let mut chunk = vec![0_u8; size];
            self.reader.read_exact(&mut chunk).expect("chunk body");
            body.extend_from_slice(&chunk);
            let mut crlf = [0_u8; 2];
            self.reader.read_exact(&mut crlf).expect("chunk crlf");
        }
    }

    fn read_fixed(&mut self, length: usize) -> Vec<u8> {
        let mut body = vec![0_u8; length];
        self.reader.read_exact(&mut body).expect("body");
        body
    }
}

fn start_http1_server() -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = HttpServer::bind("127.0.0.1:0".parse().expect("address")).expect("bind");
        sender.send(server.local_addr()).expect("send address");
        runtime
            .block_on(async move { server.serve(TestService).await })
            .expect("block_on")
            .expect("serve");
    });
    receiver.recv().expect("address")
}

#[test]
fn http1_streams_chunked_and_keeps_alive() {
    let address = start_http1_server();
    let mut client = RawClient::connect(address);
    client.send(b"GET /stream HTTP/1.1\r\nHost: test\r\n\r\n");
    let (status, headers) = client.head();
    assert_eq!(status, 200);
    assert_eq!(
        headers.get("transfer-encoding").map(String::as_str),
        Some("chunked")
    );
    assert!(!headers.contains_key("content-length"));
    assert_eq!(client.read_chunked(), b"hello world");

    client.send(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let (status, headers) = client.head();
    assert_eq!(status, 200);
    let length = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .expect("content length");
    assert_eq!(client.read_fixed(length), b"hello");
}

#[test]
fn http1_sse_uses_event_stream() {
    let address = start_http1_server();
    let mut client = RawClient::connect(address);
    client.send(b"GET /sse HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let (status, headers) = client.head();
    assert_eq!(status, 200);
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("text/event-stream")
    );
    assert_eq!(
        client.read_chunked(),
        b"event: tick\nid: 1\ndata: one\n\ndata: two\n\n"
    );
}

#[test]
fn http1_head_stream_has_no_body() {
    let address = start_http1_server();
    let mut client = RawClient::connect(address);
    client.send(b"HEAD /stream HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let (status, headers) = client.head();
    assert_eq!(status, 200);
    assert!(!headers.contains_key("transfer-encoding"));
    let mut rest = Vec::new();
    client.reader.read_to_end(&mut rest).expect("read to end");
    assert!(rest.is_empty());
}

#[test]
fn http1_no_content_and_not_modified_have_no_body() {
    let address = start_http1_server();
    let mut client = RawClient::connect(address);
    client.send(b"GET /no-content HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let (status, _) = client.head();
    assert_eq!(status, 204);
    let mut rest = Vec::new();
    client.reader.read_to_end(&mut rest).expect("read to end");
    assert!(rest.is_empty());

    let mut client = RawClient::connect(address);
    client.send(b"GET /not-modified HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let (status, _) = client.head();
    assert_eq!(status, 304);
    let mut rest = Vec::new();
    client.reader.read_to_end(&mut rest).expect("read to end");
    assert!(rest.is_empty());
}

fn assert_partial_then_eof(path: &[u8]) {
    let address = start_http1_server();
    let mut client = RawClient::connect(address);
    let mut request = Vec::from(b"GET ".as_slice());
    request.extend_from_slice(path);
    request.extend_from_slice(b" HTTP/1.1\r\nHost: test\r\n\r\n");
    client.send(&request);
    let (status, headers) = client.head();
    assert_eq!(status, 200);
    assert_eq!(
        headers.get("transfer-encoding").map(String::as_str),
        Some("chunked")
    );
    let mut line = String::new();
    client.reader.read_line(&mut line).expect("chunk size");
    assert_eq!(line.trim(), "7");
    assert_eq!(client.read_fixed(7), b"partial");
    let mut crlf = [0_u8; 2];
    client.reader.read_exact(&mut crlf).expect("chunk crlf");
    let mut next = String::new();
    let read = client.reader.read_line(&mut next).unwrap_or(0);
    assert_eq!(read, 0);
}

#[test]
fn http1_stream_error_closes_connection() {
    assert_partial_then_eof(b"/error");
}

#[test]
fn http1_dropped_sender_closes_connection() {
    assert_partial_then_eof(b"/drop");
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
        let mut state = self.state.lock().expect("pipe");
        state.client_to_server.extend(data.iter().copied());
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }

    fn take_response(&self) -> Vec<u8> {
        let mut state = self.state.lock().expect("pipe");
        state.server_to_client.drain(..).collect()
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("pipe");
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
            let mut state = pipe.state.lock().expect("pipe");
            if state.client_to_server.is_empty() {
                if state.closed {
                    return Poll::Ready(Ok(0));
                }
                state.waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let take = state.client_to_server.len().min(buf.len());
            for slot in buf.iter_mut().take(take) {
                *slot = state.client_to_server.pop_front().expect("byte");
            }
            Poll::Ready(Ok(take))
        })
        .await
    }

    async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut state = self.pipe.state.lock().expect("pipe");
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
    headers_ended: bool,
    data_frames: usize,
    reset: Option<u32>,
}

struct Harness<'a> {
    server: Pin<Box<dyn Future<Output = io::Result<()>> + 'a>>,
    pipe: Pipe,
    connection: Connection,
    encoder: Encoder,
    decoder: Decoder,
    responses: HashMap<u32, ClientResponse>,
    auto_window: bool,
    done: bool,
}

impl<'a> Harness<'a> {
    fn new(
        transport: &'a mut MockTransport,
        service: &'a TestService,
        window: Option<u32>,
    ) -> Self {
        let pipe = transport.pipe.clone();
        let mut connection = Connection::client();
        connection.start().expect("start");
        if let Some(window) = window {
            connection
                .send_settings(&[Setting::new(setting_id::INITIAL_WINDOW_SIZE, window)])
                .expect("settings");
        }
        let output = connection.take_output();
        pipe.push_request(&output);
        Self {
            server: Box::pin(h2::serve(transport, service, Limits::default())),
            pipe,
            connection,
            encoder: Encoder::new(4096),
            decoder: Decoder::new(4096),
            responses: HashMap::new(),
            auto_window: window.is_none(),
            done: false,
        }
    }

    fn request(&mut self, stream_id: u32, method: &str, path: &str) {
        let fields = vec![
            HeaderField::new(":method", method),
            HeaderField::new(":scheme", "https"),
            HeaderField::new(":path", path),
            HeaderField::new(":authority", "localhost"),
        ];
        let block = self.encoder.encode(&fields).expect("encode");
        self.connection
            .send_headers(stream_id, Bytes::from(block), true)
            .expect("headers");
        self.flush_client();
    }

    fn flush_client(&mut self) {
        let output = self.connection.take_output();
        if !output.is_empty() {
            self.pipe.push_request(&output);
        }
    }

    fn step(&mut self) {
        if self.done {
            return;
        }
        let mut context = Context::from_waker(Waker::noop());
        if let Poll::Ready(result) = self.server.as_mut().poll(&mut context) {
            result.expect("server");
            self.done = true;
        }
        let data = self.pipe.take_response();
        if !data.is_empty() {
            let events = self.connection.feed(&data).expect("feed");
            for event in events {
                self.handle_event(event);
            }
        }
        self.flush_client();
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Settings { .. } => {
                self.connection.send_settings_ack().expect("settings ack");
            }
            Event::Headers {
                stream_id,
                end_stream,
                header_block,
            } => {
                let (fields, _) = self.decoder.decode(&header_block).expect("decode");
                let mut status = None;
                let mut headers = Headers::new();
                for field in fields {
                    if field.name.as_slice() == b":status" {
                        status = std::str::from_utf8(&field.value)
                            .ok()
                            .and_then(|value| value.parse::<u16>().ok());
                    } else {
                        headers.append(
                            HeaderName::parse(&field.name).expect("header name"),
                            HeaderValue::parse(&field.value).expect("header value"),
                        );
                    }
                }
                let response = self.responses.entry(stream_id).or_default();
                if let Some(status) = status {
                    response.status = status;
                    response.headers = headers;
                }
                response.headers_ended = end_stream;
                if end_stream {
                    response.ended = true;
                }
            }
            Event::Data {
                stream_id,
                end_stream,
                data,
            } => {
                if !data.is_empty() && self.auto_window {
                    let increment = u32::try_from(data.len()).expect("increment");
                    self.connection
                        .send_window_update(0, increment)
                        .expect("window");
                    self.connection
                        .send_window_update(stream_id, increment)
                        .expect("window");
                }
                let response = self.responses.entry(stream_id).or_default();
                response.data_frames += 1;
                response.body.extend_from_slice(&data);
                if end_stream {
                    response.ended = true;
                }
            }
            Event::RstStream {
                stream_id,
                error_code,
            } => {
                self.responses.entry(stream_id).or_default().reset = Some(error_code);
            }
            Event::Ping { ack: false, opaque } => {
                self.connection.send_ping_ack(opaque).expect("ping ack");
            }
            Event::GoAway { .. } | Event::Ping { ack: true, .. } => {}
            Event::SettingsAck | Event::WindowUpdate { .. } | Event::Priority { .. } => {}
        }
    }

    fn wait(&mut self, stream_id: u32) -> ClientResponse {
        for _ in 0..1024 {
            if self
                .responses
                .get(&stream_id)
                .is_some_and(|response| response.ended)
            {
                return self.responses.remove(&stream_id).expect("response");
            }
            self.step();
        }
        panic!("no complete response for stream {stream_id}");
    }

    fn wait_data(&mut self, stream_id: u32) {
        for _ in 0..256 {
            if self
                .responses
                .get(&stream_id)
                .is_some_and(|response| !response.body.is_empty())
            {
                return;
            }
            self.step();
        }
        panic!("no data for stream {stream_id}");
    }
}

#[test]
fn http2_stream_uses_data_frames_without_end_stream_headers() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = Harness::new(&mut transport, &service, None);
    harness.request(1, "GET", "/stream");
    let response = harness.wait(1);
    assert_eq!(response.status, 200);
    assert!(!response.headers_ended);
    assert!(response.data_frames >= 1);
    assert_eq!(response.body, b"hello world");
    assert!(!response.headers.contains_str("content-length"));
}

#[test]
fn http2_empty_stream_ends_with_data_frame() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = Harness::new(&mut transport, &service, None);
    harness.request(1, "GET", "/empty-stream");
    let response = harness.wait(1);
    assert_eq!(response.status, 200);
    assert!(!response.headers_ended);
    assert!(response.body.is_empty());
}

#[test]
fn http2_head_stream_has_no_body() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = Harness::new(&mut transport, &service, None);
    harness.request(1, "HEAD", "/stream");
    let response = harness.wait(1);
    assert_eq!(response.status, 200);
    assert!(response.headers_ended);
    assert!(response.body.is_empty());
    assert!(!response.headers.contains_str("content-length"));
}

#[test]
fn http2_stream_respects_flow_control() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = Harness::new(&mut transport, &service, Some(1024));
    harness.request(1, "GET", "/big-stream");
    for _ in 0..32 {
        harness.step();
    }
    let received = harness
        .responses
        .get(&1)
        .map(|response| response.body.len())
        .unwrap_or(0);
    assert_eq!(received, 1024);
    assert!(!harness
        .responses
        .get(&1)
        .is_some_and(|response| response.ended));

    for _ in 0..64 {
        if harness
            .responses
            .get(&1)
            .is_some_and(|response| response.ended)
        {
            break;
        }
        harness
            .connection
            .send_window_update(1, 1024)
            .expect("stream window");
        harness
            .connection
            .send_window_update(0, 1024)
            .expect("connection window");
        harness.flush_client();
        harness.step();
    }
    let response = harness.wait(1);
    assert_eq!(response.body.len(), 16 * 1024);
    assert!(response.body.iter().all(|byte| *byte == b'x'));
}

#[test]
fn http2_rst_stream_stops_polling() {
    RST_POLLS.store(0, Ordering::SeqCst);
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = Harness::new(&mut transport, &service, None);
    harness.request(1, "GET", "/rst");
    harness.wait_data(1);
    harness
        .connection
        .send_rst_stream(1, error_code::CANCEL)
        .expect("reset");
    harness.flush_client();
    for _ in 0..16 {
        harness.step();
    }
    let after_reset = RST_POLLS.load(Ordering::SeqCst);
    let body_len = harness
        .responses
        .get(&1)
        .map(|response| response.body.len())
        .unwrap_or(0);
    for _ in 0..16 {
        harness.step();
    }
    assert_eq!(RST_POLLS.load(Ordering::SeqCst), after_reset);
    assert_eq!(
        harness
            .responses
            .get(&1)
            .map(|response| response.body.len())
            .unwrap_or(0),
        body_len
    );
}

#[test]
fn http2_stream_error_resets_stream_and_keeps_connection() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = TestService;
    let mut harness = Harness::new(&mut transport, &service, None);
    harness.request(1, "GET", "/error");
    for _ in 0..32 {
        harness.step();
        if harness
            .responses
            .get(&1)
            .is_some_and(|response| response.reset.is_some())
        {
            break;
        }
    }
    let response = harness.responses.remove(&1).expect("response");
    assert_eq!(response.reset, Some(error_code::INTERNAL_ERROR));
    assert_eq!(response.body, b"partial");
    assert!(!harness.done);

    harness.request(3, "GET", "/");
    let response = harness.wait(3);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"hello");
}
