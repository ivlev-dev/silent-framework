use std::collections::HashMap;
use std::future::{poll_fn, Future};
use std::io;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use bytes::Bytes;
use silent_hpack::{Decoder, Encoder, HeaderField};
use silent_http::h2::{error_code, setting_id, Connection, Event, H2Limits, Role, Setting};
use silent_http::{
    BodyKind, HeaderName, HeaderValue, Headers, Limits, Method, RequestHead, StatusCode,
    StreamHandle, Version, MAX_STREAM_CHUNK,
};

use crate::service::{Request, Response, Service};
use crate::shutdown::{Shutdown, ShutdownConfig};
use crate::transport::Transport;

pub const H2_PROTOCOL: &[u8] = b"h2";
pub const HTTP11_PROTOCOL: &[u8] = b"http/1.1";

const READ_CHUNK: usize = 16 * 1024;
const HEADER_TABLE_SIZE: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Http2,
    Http11,
}

pub fn select_protocol(alpn: Option<&[u8]>) -> Protocol {
    if alpn == Some(H2_PROTOCOL) {
        Protocol::Http2
    } else {
        Protocol::Http11
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Control {
    Continue,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestError {
    Malformed,
    TooLarge,
}

#[derive(Debug)]
struct IncomingRequest {
    head: Option<RequestHead>,
    expected: Option<u64>,
    body: Vec<u8>,
}

#[derive(Debug)]
enum PendingBody {
    Fixed {
        body: Bytes,
        offset: usize,
    },
    Stream {
        stream: StreamHandle,
        pending: Option<Bytes>,
        ended: bool,
    },
}

#[derive(Debug)]
struct PendingResponse {
    body: PendingBody,
}

struct Session {
    limits: Limits,
    decoder: Decoder,
    encoder: Encoder,
    requests: HashMap<u32, IncomingRequest>,
    responses: HashMap<u32, PendingResponse>,
    stream_waker: Option<Waker>,
}

pub async fn serve<T: Transport, S: Service>(
    transport: &mut T,
    service: &S,
    limits: Limits,
) -> io::Result<()> {
    serve_inner(transport, service, limits, None, &ShutdownConfig::default()).await
}

pub(crate) async fn serve_draining<T: Transport, S: Service>(
    transport: &mut T,
    service: &S,
    limits: Limits,
    shutdown: &Shutdown,
    config: &ShutdownConfig,
) -> io::Result<()> {
    serve_inner(transport, service, limits, Some(shutdown), config).await
}

async fn serve_inner<T: Transport, S: Service>(
    transport: &mut T,
    service: &S,
    limits: Limits,
    shutdown: Option<&Shutdown>,
    config: &ShutdownConfig,
) -> io::Result<()> {
    let h2_limits = h2_limits(limits);
    let mut connection =
        Connection::with_limits(Role::Server, h2_limits).map_err(io::Error::other)?;
    connection.start().map_err(io::Error::other)?;
    let mut session = Session::new(limits);
    let mut buffer = vec![0_u8; READ_CHUNK];
    let mut goaway_sent = false;
    let mut drain_deadline: Option<Instant> = None;
    loop {
        if let Some(shutdown) = shutdown {
            if shutdown.is_triggered() && !goaway_sent {
                let last_stream_id = connection.last_peer_stream_id();
                let _ = connection.send_goaway(last_stream_id, error_code::NO_ERROR, Bytes::new());
                session.flush(&mut connection, transport).await?;
                goaway_sent = true;
                drain_deadline = Some(config.deadline());
            }
        }
        if goaway_sent && session.is_idle(&connection) {
            session.flush(&mut connection, transport).await?;
            return Ok(());
        }
        if drain_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(());
        }
        session.flush(&mut connection, transport).await?;
        let read = match (shutdown, goaway_sent) {
            (Some(shutdown), false) => {
                match read_or_streams_or_shutdown(
                    transport,
                    &mut buffer,
                    &mut session,
                    &mut connection,
                    shutdown,
                )
                .await?
                {
                    Wait::Read(read) => read,
                    Wait::Stream => continue,
                    Wait::Shutdown => continue,
                    Wait::Deadline => return Ok(()),
                }
            }
            (_, true) => {
                let deadline = drain_deadline.unwrap_or_else(Instant::now);
                match read_or_streams_or_deadline(
                    transport,
                    &mut buffer,
                    &mut session,
                    &mut connection,
                    deadline,
                )
                .await?
                {
                    Wait::Read(read) => read,
                    Wait::Stream => continue,
                    Wait::Shutdown => continue,
                    Wait::Deadline => return Ok(()),
                }
            }
            (None, false) => {
                match read_or_streams(transport, &mut buffer, &mut session, &mut connection).await?
                {
                    Some(read) => read,
                    None => continue,
                }
            }
        };
        if read == 0 {
            return Ok(());
        }
        let events = match connection.feed(&buffer[..read]) {
            Ok(events) => events,
            Err(error) => {
                let code = error.code();
                let last_stream_id = connection.last_peer_stream_id();
                let _ = connection.send_goaway(last_stream_id, code, Bytes::new());
                session.flush(&mut connection, transport).await?;
                return Ok(());
            }
        };
        let reset = events
            .iter()
            .filter_map(|event| match event {
                Event::RstStream { stream_id, .. } => Some(*stream_id),
                _ => None,
            })
            .collect::<Vec<_>>();
        for event in events {
            if session
                .handle(&mut connection, event, service, &reset)
                .await?
                == Control::Close
            {
                session.flush(&mut connection, transport).await?;
                return Ok(());
            }
        }
    }
}

impl Session {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            decoder: Decoder::with_limits(decoder_limits(limits)),
            encoder: Encoder::new(HEADER_TABLE_SIZE),
            requests: HashMap::new(),
            responses: HashMap::new(),
            stream_waker: None,
        }
    }

    fn is_idle(&self, connection: &Connection) -> bool {
        connection.active_streams() == 0 && self.requests.is_empty() && self.responses.is_empty()
    }

    async fn handle<S: Service>(
        &mut self,
        connection: &mut Connection,
        event: Event,
        service: &S,
        reset: &[u32],
    ) -> io::Result<Control> {
        match event {
            Event::Settings { settings } => {
                connection.send_settings_ack().map_err(io::Error::other)?;
                apply_encoder_settings(&mut self.encoder, &settings)?;
                self.pump(connection)?;
            }
            Event::SettingsAck | Event::Priority { .. } => {}
            Event::Headers {
                stream_id,
                end_stream,
                header_block,
            } => {
                return self
                    .handle_headers(
                        connection,
                        service,
                        stream_id,
                        end_stream,
                        &header_block,
                        reset.contains(&stream_id),
                    )
                    .await;
            }
            Event::Data {
                stream_id,
                end_stream,
                data,
            } => {
                return self
                    .handle_data(connection, service, stream_id, end_stream, &data)
                    .await;
            }
            Event::RstStream { stream_id, .. } => {
                self.requests.remove(&stream_id);
                self.responses.remove(&stream_id);
            }
            Event::Ping { ack: false, opaque } => {
                connection.send_ping_ack(opaque).map_err(io::Error::other)?;
            }
            Event::Ping { ack: true, .. } => {}
            Event::GoAway { .. } => {
                self.requests.clear();
                self.responses.clear();
                return Ok(Control::Close);
            }
            Event::WindowUpdate { .. } => {
                self.pump(connection)?;
            }
        }
        Ok(Control::Continue)
    }

    async fn handle_headers<S: Service>(
        &mut self,
        connection: &mut Connection,
        service: &S,
        stream_id: u32,
        end_stream: bool,
        header_block: &[u8],
        resetting: bool,
    ) -> io::Result<Control> {
        let fields = match self.decoder.decode(header_block) {
            Ok((fields, _)) => fields,
            Err(_) => {
                self.requests.remove(&stream_id);
                self.responses.remove(&stream_id);
                let last_stream_id = connection.last_peer_stream_id();
                connection
                    .send_goaway(last_stream_id, error_code::COMPRESSION_ERROR, Bytes::new())
                    .map_err(io::Error::other)?;
                return Ok(Control::Close);
            }
        };
        if resetting {
            self.requests.remove(&stream_id);
            self.responses.remove(&stream_id);
            return Ok(Control::Continue);
        }
        if self
            .requests
            .get(&stream_id)
            .is_some_and(|request| request.head.is_some())
        {
            if !end_stream {
                self.reset(connection, stream_id, error_code::PROTOCOL_ERROR)?;
                return Ok(Control::Continue);
            }
            self.complete(connection, service, stream_id).await?;
            return Ok(Control::Continue);
        }
        match decode_request(&fields, &self.limits) {
            Ok((head, expected)) => {
                self.requests.insert(
                    stream_id,
                    IncomingRequest {
                        head: Some(head),
                        expected,
                        body: Vec::new(),
                    },
                );
                if end_stream {
                    self.complete(connection, service, stream_id).await?;
                }
                Ok(Control::Continue)
            }
            Err(RequestError::TooLarge) => {
                self.reset(connection, stream_id, error_code::ENHANCE_YOUR_CALM)?;
                Ok(Control::Continue)
            }
            Err(RequestError::Malformed) => {
                self.reset(connection, stream_id, error_code::PROTOCOL_ERROR)?;
                Ok(Control::Continue)
            }
        }
    }

    async fn handle_data<S: Service>(
        &mut self,
        connection: &mut Connection,
        service: &S,
        stream_id: u32,
        end_stream: bool,
        data: &Bytes,
    ) -> io::Result<Control> {
        if !data.is_empty() {
            let increment =
                u32::try_from(data.len()).map_err(|_| io::Error::other("HTTP/2: кадр DATA"))?;
            connection
                .send_window_update(0, increment)
                .map_err(io::Error::other)?;
            connection
                .send_window_update(stream_id, increment)
                .map_err(io::Error::other)?;
        }
        if !self.requests.contains_key(&stream_id) {
            return Ok(Control::Continue);
        }
        let limit = usize::try_from(self.limits.max_body_bytes).unwrap_or(usize::MAX);
        let fits = self
            .requests
            .get(&stream_id)
            .is_some_and(|request| request.body.len().saturating_add(data.len()) <= limit);
        if !fits {
            self.reset(connection, stream_id, error_code::ENHANCE_YOUR_CALM)?;
            return Ok(Control::Continue);
        }
        if let Some(request) = self.requests.get_mut(&stream_id) {
            request.body.extend_from_slice(data);
        }
        if end_stream {
            self.complete(connection, service, stream_id).await?;
        }
        Ok(Control::Continue)
    }

    async fn complete<S: Service>(
        &mut self,
        connection: &mut Connection,
        service: &S,
        stream_id: u32,
    ) -> io::Result<()> {
        let Some(request) = self.requests.remove(&stream_id) else {
            return Ok(());
        };
        let Some(head) = request.head else {
            return Ok(());
        };
        if let Some(expected) = request.expected {
            let actual = u64::try_from(request.body.len()).unwrap_or(u64::MAX);
            if expected != actual {
                connection
                    .send_rst_stream(stream_id, error_code::PROTOCOL_ERROR)
                    .map_err(io::Error::other)?;
                return Ok(());
            }
        }
        let head_only = matches!(head.method, Method::Head);
        let response = service
            .call(Request::new(head, Bytes::from(request.body)))
            .await;
        let response = if response.is_websocket() {
            Response::empty(StatusCode::NOT_IMPLEMENTED)
        } else {
            response
        };
        write_response(
            connection,
            &mut self.encoder,
            &mut self.responses,
            stream_id,
            head_only,
            response,
        )?;
        self.pump(connection).map(|_| ())
    }

    fn reset(&mut self, connection: &mut Connection, stream_id: u32, code: u32) -> io::Result<()> {
        self.requests.remove(&stream_id);
        self.responses.remove(&stream_id);
        connection
            .send_rst_stream(stream_id, code)
            .map_err(io::Error::other)
    }

    async fn flush<T: Transport>(
        &mut self,
        connection: &mut Connection,
        transport: &mut T,
    ) -> io::Result<()> {
        let output = connection.take_output();
        if output.is_empty() {
            return Ok(());
        }
        transport.write_all(&output).await
    }

    fn pump(&mut self, connection: &mut Connection) -> io::Result<bool> {
        let waker = self
            .stream_waker
            .clone()
            .unwrap_or_else(|| Waker::noop().clone());
        let mut context = Context::from_waker(&waker);
        let mut produced = false;
        let mut finished = Vec::new();
        for (&stream_id, response) in self.responses.iter_mut() {
            let mut stream_budget = MAX_STREAM_CHUNK.saturating_mul(4);
            loop {
                let (can_send, window) = match connection.stream(stream_id) {
                    Some(stream) => (
                        stream.state().can_send(),
                        stream
                            .send_window()
                            .min(connection.connection_send_window()),
                    ),
                    None => (false, 0),
                };
                if !can_send {
                    finished.push(stream_id);
                    break;
                }
                let available = usize::try_from(window.max(0)).unwrap_or(usize::MAX);
                if available == 0 {
                    break;
                }
                match &mut response.body {
                    PendingBody::Fixed { body, offset } => {
                        let remaining = body.len().saturating_sub(*offset);
                        if remaining == 0 {
                            finished.push(stream_id);
                            break;
                        }
                        let take = remaining.min(available);
                        let end = *offset + take;
                        let end_stream = end == body.len();
                        connection
                            .send_data(stream_id, body.slice(*offset..end), end_stream)
                            .map_err(io::Error::other)?;
                        *offset = end;
                        produced = true;
                        if end_stream {
                            finished.push(stream_id);
                            break;
                        }
                    }
                    PendingBody::Stream {
                        stream,
                        pending,
                        ended,
                    } => {
                        if *ended {
                            finished.push(stream_id);
                            break;
                        }
                        let chunk = match pending.take() {
                            Some(chunk) => chunk,
                            None => match stream.poll_next(&mut context) {
                                Poll::Ready(Some(Ok(chunk))) => chunk,
                                Poll::Ready(Some(Err(_))) => {
                                    connection
                                        .send_rst_stream(stream_id, error_code::INTERNAL_ERROR)
                                        .map_err(io::Error::other)?;
                                    finished.push(stream_id);
                                    produced = true;
                                    break;
                                }
                                Poll::Ready(None) => {
                                    connection
                                        .send_data(stream_id, Bytes::new(), true)
                                        .map_err(io::Error::other)?;
                                    *ended = true;
                                    finished.push(stream_id);
                                    produced = true;
                                    break;
                                }
                                Poll::Pending => break,
                            },
                        };
                        if chunk.is_empty() {
                            continue;
                        }
                        let take = chunk.len().min(available).min(stream_budget);
                        let rest = chunk.len() - take;
                        connection
                            .send_data(stream_id, chunk.slice(..take), false)
                            .map_err(io::Error::other)?;
                        stream_budget -= take;
                        produced = true;
                        if rest > 0 {
                            *pending = Some(chunk.slice(take..));
                            break;
                        }
                        if stream_budget == 0 {
                            break;
                        }
                    }
                }
            }
        }
        for stream_id in finished {
            self.responses.remove(&stream_id);
        }
        Ok(produced)
    }
}

fn h2_limits(limits: Limits) -> H2Limits {
    H2Limits {
        max_header_block_size: limits.max_header_bytes.max(16 * 1024),
        ..H2Limits::default()
    }
}

fn decoder_limits(limits: Limits) -> silent_hpack::Limits {
    silent_hpack::Limits {
        max_header_list_size: limits.max_header_bytes,
        max_header_count: limits.max_header_count,
        max_table_size: HEADER_TABLE_SIZE,
        max_string_size: limits.max_header_bytes,
        max_block_size: limits.max_header_bytes.max(16 * 1024),
    }
}

fn apply_encoder_settings(encoder: &mut Encoder, settings: &[Setting]) -> io::Result<()> {
    for setting in settings {
        if setting.id == setting_id::HEADER_TABLE_SIZE {
            let size = usize::try_from(setting.value)
                .unwrap_or(usize::MAX)
                .min(encoder.max_table_size());
            encoder.set_max_table_size(size).map_err(io::Error::other)?;
        }
    }
    Ok(())
}

fn decode_request(
    fields: &[HeaderField],
    limits: &Limits,
) -> Result<(RequestHead, Option<u64>), RequestError> {
    if fields.len() > limits.max_header_count {
        return Err(RequestError::TooLarge);
    }
    let mut total = 0usize;
    for field in fields {
        total = total
            .saturating_add(field.name.len())
            .saturating_add(field.value.len());
    }
    if total > limits.max_header_bytes {
        return Err(RequestError::TooLarge);
    }

    let mut method: Option<Method> = None;
    let mut target: Option<Bytes> = None;
    let mut scheme = false;
    let mut authority: Option<HeaderValue> = None;
    let mut headers = Headers::with_capacity(fields.len());
    let mut content_length: Option<u64> = None;
    let mut regular = false;

    for field in fields {
        let name = field.name.as_slice();
        if name.is_empty() {
            return Err(RequestError::Malformed);
        }
        if name.first() == Some(&b':') {
            if regular {
                return Err(RequestError::Malformed);
            }
            match name {
                b":method" => {
                    if method.is_some() {
                        return Err(RequestError::Malformed);
                    }
                    method =
                        Some(Method::parse(&field.value).map_err(|_| RequestError::Malformed)?);
                }
                b":path" => {
                    if target.is_some() {
                        return Err(RequestError::Malformed);
                    }
                    validate_target(&field.value)?;
                    target = Some(Bytes::copy_from_slice(&field.value));
                }
                b":scheme" => {
                    if scheme {
                        return Err(RequestError::Malformed);
                    }
                    validate_target(&field.value)?;
                    scheme = true;
                }
                b":authority" => {
                    if authority.is_some() {
                        return Err(RequestError::Malformed);
                    }
                    authority = Some(
                        HeaderValue::parse(&field.value).map_err(|_| RequestError::Malformed)?,
                    );
                }
                _ => return Err(RequestError::Malformed),
            }
            continue;
        }
        regular = true;
        if name.iter().any(u8::is_ascii_uppercase) {
            return Err(RequestError::Malformed);
        }
        if name.eq_ignore_ascii_case(b"te") {
            if !field.value.trim_ascii().eq_ignore_ascii_case(b"trailers") {
                return Err(RequestError::Malformed);
            }
            continue;
        }
        if is_connection_specific(name) {
            return Err(RequestError::Malformed);
        }
        let header_name = HeaderName::parse(name).map_err(|_| RequestError::Malformed)?;
        let value = HeaderValue::parse(&field.value).map_err(|_| RequestError::Malformed)?;
        if header_name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(RequestError::Malformed);
            }
            let parsed = std::str::from_utf8(value.as_bytes())
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
                .ok_or(RequestError::Malformed)?;
            if parsed > limits.max_body_bytes {
                return Err(RequestError::TooLarge);
            }
            content_length = Some(parsed);
        }
        headers.append(header_name, value);
    }

    let method = method.ok_or(RequestError::Malformed)?;
    let is_connect = matches!(method, Method::Connect);
    let target = if is_connect {
        if target.is_some() {
            return Err(RequestError::Malformed);
        }
        let authority = authority.as_ref().ok_or(RequestError::Malformed)?;
        validate_target(authority.as_bytes())?;
        Bytes::copy_from_slice(authority.as_bytes())
    } else {
        if !scheme {
            return Err(RequestError::Malformed);
        }
        target.ok_or(RequestError::Malformed)?
    };
    if let Some(authority) = authority {
        if !headers.contains_str("host") {
            let host = HeaderName::from_static("host").map_err(|_| RequestError::Malformed)?;
            headers.append(host, authority);
        }
    }
    let body = match content_length {
        Some(length) => BodyKind::Fixed(length),
        None => BodyKind::None,
    };
    Ok((
        RequestHead {
            method,
            target,
            version: Version::Http11,
            headers,
            body,
        },
        content_length,
    ))
}

const CONNECTION_SPECIFIC: [&[u8]; 5] = [
    b"connection",
    b"keep-alive",
    b"proxy-connection",
    b"transfer-encoding",
    b"upgrade",
];

pub(crate) fn is_connection_specific(name: &[u8]) -> bool {
    CONNECTION_SPECIFIC
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

fn validate_target(target: &[u8]) -> Result<(), RequestError> {
    if target.is_empty() || target.iter().any(|&byte| byte <= 0x20 || byte == 0x7f) {
        return Err(RequestError::Malformed);
    }
    Ok(())
}

fn write_response(
    connection: &mut Connection,
    encoder: &mut Encoder,
    pending: &mut HashMap<u32, PendingResponse>,
    stream_id: u32,
    head_only: bool,
    response: Response,
) -> io::Result<()> {
    let Response {
        status,
        headers,
        body,
        stream,
        ..
    } = response;
    let body_allowed = status.allows_body();
    let streaming = stream.is_some();
    let has_body = body_allowed && !head_only && (streaming || !body.is_empty());
    let mut fields: Vec<HeaderField> = Vec::with_capacity(headers.len() + 2);
    fields.push(HeaderField::new(":status", status.as_u16().to_string()));
    if body_allowed && !streaming {
        fields.push(HeaderField::new("content-length", body.len().to_string()));
    }
    for (name, value) in headers.iter() {
        let name = name.as_bytes();
        if is_connection_specific(name) || name.eq_ignore_ascii_case(b"content-length") {
            continue;
        }
        fields.push(HeaderField::new(name, value.as_bytes()));
    }
    let block = encoder.encode(&fields).map_err(io::Error::other)?;
    connection
        .send_headers(stream_id, Bytes::from(block), !has_body)
        .map_err(io::Error::other)?;
    if has_body {
        let body = match stream {
            Some(stream) => PendingBody::Stream {
                stream,
                pending: None,
                ended: false,
            },
            None => PendingBody::Fixed { body, offset: 0 },
        };
        pending.insert(stream_id, PendingResponse { body });
    }
    Ok(())
}

enum Wait {
    Read(usize),
    Stream,
    Shutdown,
    Deadline,
}

async fn read_or_streams<T: Transport>(
    transport: &mut T,
    buffer: &mut [u8],
    session: &mut Session,
    connection: &mut Connection,
) -> io::Result<Option<usize>> {
    let mut read = pin!(transport.read(buffer));
    poll_fn(|cx| {
        match read.as_mut().poll(cx) {
            Poll::Ready(result) => return Poll::Ready(result.map(Some)),
            Poll::Pending => {}
        }
        session.stream_waker = Some(cx.waker().clone());
        match session.pump(connection) {
            Ok(true) => Poll::Ready(Ok(None)),
            Ok(false) => Poll::Pending,
            Err(error) => Poll::Ready(Err(error)),
        }
    })
    .await
}

async fn read_or_streams_or_shutdown<T: Transport>(
    transport: &mut T,
    buffer: &mut [u8],
    session: &mut Session,
    connection: &mut Connection,
    shutdown: &Shutdown,
) -> io::Result<Wait> {
    let mut read = pin!(read_or_streams(transport, buffer, session, connection));
    let mut wait = pin!(shutdown.wait());
    poll_fn(|cx| {
        if wait.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(Wait::Shutdown));
        }
        match read.as_mut().poll(cx) {
            Poll::Ready(Ok(Some(read))) => Poll::Ready(Ok(Wait::Read(read))),
            Poll::Ready(Ok(None)) => Poll::Ready(Ok(Wait::Stream)),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

async fn read_or_streams_or_deadline<T: Transport>(
    transport: &mut T,
    buffer: &mut [u8],
    session: &mut Session,
    connection: &mut Connection,
    deadline: Instant,
) -> io::Result<Wait> {
    let now = Instant::now();
    if now >= deadline {
        return Ok(Wait::Deadline);
    }
    let remaining = deadline.saturating_duration_since(now);
    let mut read = pin!(read_or_streams(transport, buffer, session, connection));
    let mut timer = pin!(silent_io::sleep(remaining));
    poll_fn(|cx| {
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(Wait::Deadline));
        }
        match read.as_mut().poll(cx) {
            Poll::Ready(Ok(Some(read))) => Poll::Ready(Ok(Wait::Read(read))),
            Poll::Ready(Ok(None)) => Poll::Ready(Ok(Wait::Stream)),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}
