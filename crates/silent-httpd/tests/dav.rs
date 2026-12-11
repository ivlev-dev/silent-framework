use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::pin::Pin;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use silent_hpack::{Decoder, Encoder, HeaderField};
use silent_http::h2::{Connection, Event};
use silent_http::Limits;
use silent_httpd::{h2, DavHttpService, HttpServer, Service, Transport};
use silent_io::Runtime;

struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn parse(raw: Vec<u8>) -> Self {
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("нет конца заголовков");
        let head = std::str::from_utf8(&raw[..split]).expect("заголовки не UTF-8");
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse::<u16>().ok())
            .expect("нет статуса");
        let mut headers = HashMap::new();
        for line in lines {
            let (name, value) = line.split_once(':').expect("неверный заголовок");
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
        Self {
            status,
            headers,
            body: raw[split + 4..].to_vec(),
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

struct HttpClient {
    address: SocketAddr,
}

impl HttpClient {
    fn new(address: SocketAddr) -> Self {
        Self { address }
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> HttpResponse {
        let mut stream = TcpStream::connect(self.address).expect("подключение");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("write timeout");
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (name, value) in headers {
            request.push_str(name);
            request.push_str(": ");
            request.push_str(value);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .expect("запись заголовков");
        if !body.is_empty() {
            stream.write_all(body).expect("запись тела");
        }
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("чтение ответа");
        HttpResponse::parse(raw)
    }
}

fn start_server() -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = HttpServer::bind("127.0.0.1:0".parse().expect("адрес")).expect("bind");
        sender.send(server.local_addr()).expect("адрес сервера");
        runtime
            .block_on(async move { server.serve(DavHttpService::memory()).await })
            .expect("serve")
            .expect("server");
    });
    receiver.recv().expect("старт сервера")
}

fn start_workers(workers: usize) -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = HttpServer::bind_reuseport("127.0.0.1:0".parse().expect("адрес"))
            .expect("bind reuseport");
        sender.send(server.local_addr()).expect("адрес сервера");
        runtime
            .block_on(async move {
                server
                    .serve_workers(DavHttpService::memory(), workers)
                    .await
            })
            .expect("serve workers")
            .expect("server");
    });
    receiver.recv().expect("старт workers")
}

fn lock_body(scope: &str) -> Vec<u8> {
    format!(
        "<D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:{scope}/></D:lockscope><D:locktype><D:write/></D:locktype><D:owner><D:href>mailto:alice@example.com</D:href></D:owner></D:lockinfo>"
    )
    .into_bytes()
}

fn lock_token(response: &HttpResponse) -> String {
    response
        .header("lock-token")
        .expect("нет Lock-Token")
        .trim_matches(|character| character == '<' || character == '>')
        .to_string()
}

fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[test]
fn options_advertises_dav_capabilities() {
    let client = HttpClient::new(start_server());
    let response = client.request("OPTIONS", "/", &[], b"");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("dav"), Some("1,2"));
    let allow = response.header("allow").expect("нет Allow");
    for method in [
        "OPTIONS",
        "GET",
        "HEAD",
        "PUT",
        "DELETE",
        "MKCOL",
        "PROPFIND",
        "PROPPATCH",
        "COPY",
        "MOVE",
        "LOCK",
        "UNLOCK",
    ] {
        assert!(allow.contains(method), "в Allow нет {method}");
    }
}

#[test]
fn put_get_head_delete_lifecycle() {
    let client = HttpClient::new(start_server());

    let created = client.request("PUT", "/file.txt", &[], b"hello");
    assert_eq!(created.status, 201);

    let get = client.request("GET", "/file.txt", &[], b"");
    assert_eq!(get.status, 200);
    assert_eq!(get.body, b"hello");

    let head = client.request("HEAD", "/file.txt", &[], b"");
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());

    let replaced = client.request("PUT", "/file.txt", &[], b"changed");
    assert_eq!(replaced.status, 204);

    let get = client.request("GET", "/file.txt", &[], b"");
    assert_eq!(get.body, b"changed");

    let deleted = client.request("DELETE", "/file.txt", &[], b"");
    assert_eq!(deleted.status, 204);

    let missing = client.request("GET", "/file.txt", &[], b"");
    assert_eq!(missing.status, 404);

    let deleted_again = client.request("DELETE", "/file.txt", &[], b"");
    assert_eq!(deleted_again.status, 404);
}

#[test]
fn propfind_respects_depth() {
    let client = HttpClient::new(start_server());
    assert_eq!(client.request("MKCOL", "/docs", &[], b"").status, 201);
    assert_eq!(client.request("PUT", "/docs/a.txt", &[], b"a").status, 201);
    assert_eq!(client.request("PUT", "/docs/b.txt", &[], b"b").status, 201);

    let zero = client.request("PROPFIND", "/docs", &[("Depth", "0")], b"");
    assert_eq!(zero.status, 207);
    assert!(zero
        .header("content-type")
        .is_some_and(|value| value.contains("xml")));
    let zero_text = zero.text();
    assert_eq!(count(&zero_text, "<D:response>"), 1);
    assert!(zero_text.contains("/docs"));
    assert!(!zero_text.contains("/docs/a.txt"));

    let one = client.request("PROPFIND", "/docs", &[("Depth", "1")], b"");
    assert_eq!(one.status, 207);
    let one_text = one.text();
    assert_eq!(count(&one_text, "<D:response>"), 3);
    assert!(one_text.contains("/docs/a.txt"));
    assert!(one_text.contains("/docs/b.txt"));

    let invalid = client.request("PROPFIND", "/docs", &[("Depth", "2")], b"");
    assert_eq!(invalid.status, 400);
}

#[test]
fn proppatch_updates_dead_properties() {
    let client = HttpClient::new(start_server());
    assert_eq!(
        client.request("PUT", "/patch.txt", &[], b"data").status,
        201
    );
    let patch = br#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:displayname>Patched</D:displayname></D:prop></D:set></D:propertyupdate>"#;
    let response = client.request("PROPPATCH", "/patch.txt", &[], patch);
    assert_eq!(response.status, 207);
    assert!(response.text().contains("displayname"));

    let find = br#"<D:propfind xmlns:D="DAV:"><D:prop><D:displayname/></D:prop></D:propfind>"#;
    let found = client.request("PROPFIND", "/patch.txt", &[("Depth", "0")], find);
    assert_eq!(found.status, 207);
    assert!(found.text().contains("Patched"));
}

#[test]
fn lock_token_guards_writes_and_unlock_releases() {
    let client = HttpClient::new(start_server());
    assert_eq!(
        client.request("PUT", "/locked.txt", &[], b"initial").status,
        201
    );

    let lock = client.request("LOCK", "/locked.txt", &[], &lock_body("exclusive"));
    assert_eq!(lock.status, 200);
    let token = lock_token(&lock);
    assert!(!token.is_empty());

    let blocked = client.request("PUT", "/locked.txt", &[], b"blocked");
    assert_eq!(blocked.status, 423);

    let if_value = format!("(<{token}>)");
    let allowed = client.request(
        "PUT",
        "/locked.txt",
        &[("If", if_value.as_str())],
        b"allowed",
    );
    assert_eq!(allowed.status, 204);

    let lock_header = format!("<{token}>");
    let refreshed = client.request(
        "LOCK",
        "/locked.txt",
        &[
            ("Lock-Token", lock_header.as_str()),
            ("Timeout", "Second-120"),
        ],
        b"",
    );
    assert_eq!(refreshed.status, 200);
    assert!(refreshed.text().contains("Second-120"));

    let unlock = client.request(
        "UNLOCK",
        "/locked.txt",
        &[("Lock-Token", lock_header.as_str())],
        b"",
    );
    assert_eq!(unlock.status, 204);

    let free = client.request("PUT", "/locked.txt", &[], b"free");
    assert_eq!(free.status, 204);

    let created = client.request("LOCK", "/fresh.txt", &[], &lock_body("exclusive"));
    assert_eq!(created.status, 201);
    let fresh_token = lock_token(&created);
    let unlock = client.request(
        "UNLOCK",
        "/fresh.txt",
        &[("Lock-Token", format!("<{fresh_token}>").as_str())],
        b"",
    );
    assert_eq!(unlock.status, 204);
}

#[test]
fn copy_and_move_use_destination_and_overwrite() {
    let client = HttpClient::new(start_server());
    assert_eq!(
        client.request("PUT", "/src.txt", &[], b"copy me").status,
        201
    );

    let copied = client.request(
        "COPY",
        "/src.txt",
        &[("Destination", "http://localhost/copy.txt")],
        b"",
    );
    assert_eq!(copied.status, 201);
    assert_eq!(copied.header("location"), Some("/copy.txt"));
    assert_eq!(
        client.request("GET", "/copy.txt", &[], b"").body,
        b"copy me"
    );

    let refused = client.request(
        "COPY",
        "/src.txt",
        &[("Destination", "/copy.txt"), ("Overwrite", "F")],
        b"",
    );
    assert_eq!(refused.status, 412);

    let overwritten = client.request(
        "COPY",
        "/src.txt",
        &[("Destination", "/copy.txt"), ("Overwrite", "T")],
        b"",
    );
    assert_eq!(overwritten.status, 204);

    let moved = client.request("MOVE", "/copy.txt", &[("Destination", "/moved.txt")], b"");
    assert_eq!(moved.status, 201);
    assert_eq!(client.request("GET", "/copy.txt", &[], b"").status, 404);
    assert_eq!(
        client.request("GET", "/moved.txt", &[], b"").body,
        b"copy me"
    );

    let missing_destination = client.request("COPY", "/src.txt", &[], b"");
    assert_eq!(missing_destination.status, 502);

    let invalid_destination =
        client.request("COPY", "/src.txt", &[("Destination", "relative/path")], b"");
    assert_eq!(invalid_destination.status, 400);
}

#[test]
fn malformed_paths_and_headers_return_400() {
    let client = HttpClient::new(start_server());
    assert_eq!(client.request("GET", "/a/../b", &[], b"").status, 400);
    assert_eq!(
        client
            .request("GET", "/", &[("Overwrite", "maybe")], b"")
            .status,
        400
    );
    assert_eq!(
        client.request("GET", "/", &[("If", "garbage")], b"").status,
        400
    );
    assert_eq!(
        client
            .request("UNLOCK", "/x", &[("Lock-Token", "<>")], b"")
            .status,
        400
    );
}

#[test]
fn workers_share_memory_backend() {
    let client = HttpClient::new(start_workers(2));
    let created = client.request("PUT", "/workers.txt", &[], b"shared");
    assert!(matches!(created.status, 201 | 204));
    for _ in 0..8 {
        let get = client.request("GET", "/workers.txt", &[], b"");
        assert_eq!(get.status, 200);
        assert_eq!(get.body, b"shared");
    }
}

#[test]
fn http2_put_and_get() {
    let mut transport = MockTransport::new(Pipe::default());
    let service = DavHttpService::memory();
    let mut harness = Harness::new(&mut transport, &service, Limits::default());
    harness.put(1, "/h2.txt", b"h2 body");
    let put = harness.wait(1);
    assert!(matches!(put.status, 201 | 204));
    harness.request(3, "GET", "/h2.txt", &[], true);
    let get = harness.wait(3);
    assert_eq!(get.status, 200);
    assert_eq!(get.body, b"h2 body");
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
        let mut state = self.state.lock().expect("pipe lock");
        state.client_to_server.extend(data.iter().copied());
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }

    fn take_response(&self) -> Vec<u8> {
        let mut state = self.state.lock().expect("pipe lock");
        state.server_to_client.drain(..).collect()
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("pipe lock");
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
            let mut state = pipe.state.lock().expect("pipe lock");
            if state.client_to_server.is_empty() {
                if state.closed {
                    return Poll::Ready(Ok(0));
                }
                state.waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let take = state.client_to_server.len().min(buf.len());
            for slot in buf.iter_mut().take(take) {
                *slot = state.client_to_server.pop_front().expect("байт запроса");
            }
            Poll::Ready(Ok(take))
        })
        .await
    }

    async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut state = self.pipe.state.lock().expect("pipe lock");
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
    body: Vec<u8>,
    ended: bool,
}

struct Harness<'a> {
    server: Pin<Box<dyn Future<Output = io::Result<()>> + 'a>>,
    pipe: Pipe,
    connection: Connection,
    encoder: Encoder,
    decoder: Decoder,
    responses: HashMap<u32, ClientResponse>,
}

impl<'a> Harness<'a> {
    fn new<S: Service + 'a>(
        transport: &'a mut MockTransport,
        service: &'a S,
        limits: Limits,
    ) -> Self {
        let pipe = transport.pipe.clone();
        let mut connection = Connection::client();
        connection.start().expect("h2 start");
        let output = connection.take_output();
        pipe.push_request(&output);
        Self {
            server: Box::pin(h2::serve(transport, service, limits)),
            pipe,
            connection,
            encoder: Encoder::new(4096),
            decoder: Decoder::new(4096),
            responses: HashMap::new(),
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
            HeaderField::new(":scheme", "http"),
            HeaderField::new(":path", path),
            HeaderField::new(":authority", "localhost"),
        ];
        for (name, value) in extra {
            fields.push(HeaderField::new(*name, *value));
        }
        let block = self.encoder.encode(&fields).expect("hpack encode");
        self.connection
            .send_headers(stream_id, Bytes::from(block), end_stream)
            .expect("send headers");
        self.flush_client();
    }

    fn put(&mut self, stream_id: u32, path: &str, body: &[u8]) {
        let length = body.len().to_string();
        self.request(
            stream_id,
            "PUT",
            path,
            &[("content-length", length.as_str())],
            false,
        );
        self.connection
            .send_data(stream_id, Bytes::copy_from_slice(body), true)
            .expect("send data");
        self.flush_client();
    }

    fn flush_client(&mut self) {
        let output = self.connection.take_output();
        if !output.is_empty() {
            self.pipe.push_request(&output);
        }
    }

    fn step(&mut self) {
        let mut context = Context::from_waker(Waker::noop());
        if let Poll::Ready(result) = self.server.as_mut().poll(&mut context) {
            result.expect("h2 server");
        }
        let data = self.pipe.take_response();
        if !data.is_empty() {
            let events = self.connection.feed(&data).expect("h2 feed");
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
                let (fields, _) = self.decoder.decode(&header_block).expect("hpack decode");
                let mut status = None;
                for field in fields {
                    if field.name.as_slice() == b":status" {
                        status = std::str::from_utf8(&field.value)
                            .ok()
                            .and_then(|value| value.parse::<u16>().ok());
                    }
                }
                let response = self.responses.entry(stream_id).or_default();
                if let Some(status) = status {
                    response.status = status;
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
                    let increment = u32::try_from(data.len()).expect("flow control");
                    self.connection
                        .send_window_update(0, increment)
                        .expect("window update");
                    self.connection
                        .send_window_update(stream_id, increment)
                        .expect("window update");
                }
                let response = self.responses.entry(stream_id).or_default();
                response.body.extend_from_slice(&data);
                if end_stream {
                    response.ended = true;
                }
            }
            Event::Ping { ack: false, opaque } => {
                self.connection.send_ping_ack(opaque).expect("ping ack");
            }
            Event::RstStream { stream_id, .. } => {
                self.responses.entry(stream_id).or_default().ended = true;
            }
            Event::Ping { .. }
            | Event::GoAway { .. }
            | Event::SettingsAck
            | Event::WindowUpdate { .. }
            | Event::Priority { .. } => {}
        }
    }

    fn wait(&mut self, stream_id: u32) -> ClientResponse {
        for _ in 0..512 {
            if self
                .responses
                .get(&stream_id)
                .is_some_and(|response| response.ended)
            {
                return self.responses.remove(&stream_id).expect("ответ");
            }
            self.step();
        }
        panic!("нет ответа для потока {stream_id}");
    }
}
