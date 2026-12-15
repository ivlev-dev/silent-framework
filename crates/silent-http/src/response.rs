use std::collections::VecDeque;

use bytes::{Bytes, BytesMut};

use crate::body::BodyKind;
use crate::error::HttpError;
use crate::header::{HeaderName, HeaderValue};
use crate::headers::{is_forbidden_trailer, Headers};
use crate::method::Method;
use crate::request::RequestHead;
use crate::status::StatusCode;
use crate::util::{push_status_code, push_u64_dec, push_u64_hex, CRLF};
use crate::version::Version;

#[derive(Debug, Clone)]
pub struct RequestContext {
    pub method: Method,
    pub version: Version,
    pub keep_alive: bool,
}

impl RequestContext {
    pub fn new(method: Method, version: Version) -> Self {
        Self {
            method,
            version,
            keep_alive: version == Version::Http11,
        }
    }

    #[inline]
    pub fn from_head(head: &RequestHead) -> Self {
        Self {
            method: head.method.clone(),
            version: head.version,
            keep_alive: head.is_keep_alive(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResponseHead {
    pub version: Version,
    pub status: StatusCode,
    pub reason: Option<Bytes>,
    pub headers: Headers,
}

impl ResponseHead {
    pub fn new(status: StatusCode) -> Self {
        Self {
            version: Version::Http11,
            status,
            reason: None,
            headers: Headers::new(),
        }
    }

    pub fn with_reason(status: StatusCode, reason: Bytes) -> Self {
        Self {
            version: Version::Http11,
            status,
            reason: Some(reason),
            headers: Headers::new(),
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Result<Self, HttpError> {
        let name = HeaderName::parse(name.as_bytes())?;
        let value = HeaderValue::parse(value.as_bytes())?;
        self.headers.append(name, value);
        Ok(self)
    }
}

#[derive(Debug)]
pub struct ResponseEncoder {
    context: RequestContext,
    scratch: BytesMut,
    queue: VecDeque<Bytes>,
    plan: BodyKind,
    send_body: bool,
    keep_alive: bool,
    started: bool,
    finished: bool,
    written: u64,
    head_pending: bool,
}

impl ResponseEncoder {
    pub fn new(context: RequestContext) -> Self {
        Self {
            context,
            scratch: BytesMut::new(),
            queue: VecDeque::new(),
            plan: BodyKind::None,
            send_body: false,
            keep_alive: false,
            started: false,
            finished: false,
            written: 0,
            head_pending: false,
        }
    }

    #[inline]
    pub fn start(&mut self, head: ResponseHead, body: BodyKind) -> Result<(), HttpError> {
        if self.started {
            return Err(HttpError::AlreadyStarted);
        }
        if self.finished {
            return Err(HttpError::AlreadyFinished);
        }
        let ResponseHead {
            version,
            status,
            reason,
            mut headers,
        } = head;
        if let Some(reason) = &reason {
            if reason.iter().any(|&byte| byte == b'\r' || byte == b'\n') {
                return Err(HttpError::InvalidReason);
            }
        }
        let (upgrade, user_close) = headers.connection_flags();
        let is_connect_tunnel =
            matches!(&self.context.method, Method::Connect) && status.is_success();
        let strip_body =
            status.is_informational() || status == StatusCode::NO_CONTENT || is_connect_tunnel;
        let plan =
            if strip_body || (status == StatusCode::NOT_MODIFIED && body == BodyKind::Chunked) {
                BodyKind::None
            } else {
                body
            };
        if plan == BodyKind::Chunked
            && (self.context.version == Version::Http10 || version == Version::Http10)
        {
            return Err(HttpError::UnsupportedTransferEncoding);
        }
        let legacy_http = self.context.version == Version::Http10 || version == Version::Http10;
        let send_body = !(matches!(&self.context.method, Method::Head)
            || !status.allows_body()
            || is_connect_tunnel);
        let zero_length = plan == BodyKind::None && send_body;
        let keep_alive = self.context.keep_alive && !user_close;
        headers.remove_framing(!upgrade);

        self.scratch.clear();
        if reason.is_none() && version == Version::Http11 && status == StatusCode::OK {
            self.scratch.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
        } else {
            self.scratch.extend_from_slice(version.as_str().as_bytes());
            self.scratch.extend_from_slice(b" ");
            push_status_code(&mut self.scratch, status.as_u16());
            self.scratch.extend_from_slice(b" ");
            match &reason {
                Some(reason) => self.scratch.extend_from_slice(reason),
                None => self
                    .scratch
                    .extend_from_slice(status.reason_phrase().as_bytes()),
            }
            self.scratch.extend_from_slice(CRLF);
        }
        for (name, value) in headers.iter() {
            self.scratch.extend_from_slice(name.as_bytes());
            self.scratch.extend_from_slice(b": ");
            self.scratch.extend_from_slice(value.as_bytes());
            self.scratch.extend_from_slice(CRLF);
        }
        match plan {
            BodyKind::Fixed(length) => {
                self.scratch.extend_from_slice(b"content-length: ");
                push_u64_dec(&mut self.scratch, length);
                self.scratch.extend_from_slice(CRLF);
            }
            BodyKind::Chunked => self
                .scratch
                .extend_from_slice(b"transfer-encoding: chunked\r\n"),
            BodyKind::None => {
                if zero_length {
                    self.scratch.extend_from_slice(b"content-length: 0\r\n");
                }
            }
        }
        if !upgrade {
            if !keep_alive {
                self.scratch.extend_from_slice(b"connection: close\r\n");
            } else if legacy_http {
                self.scratch
                    .extend_from_slice(b"connection: keep-alive\r\n");
            }
        }
        self.scratch.extend_from_slice(CRLF);
        self.plan = plan;
        self.send_body = send_body;
        self.keep_alive = keep_alive;
        self.started = true;
        if plan == BodyKind::Chunked {
            self.flush_scratch();
        } else {
            self.head_pending = !self.scratch.is_empty();
        }
        Ok(())
    }

    #[inline]
    pub fn reset(&mut self, context: RequestContext) {
        self.context = context;
        self.scratch.clear();
        self.queue.clear();
        self.plan = BodyKind::None;
        self.send_body = false;
        self.keep_alive = false;
        self.started = false;
        self.finished = false;
        self.written = 0;
        self.head_pending = false;
    }

    #[inline]
    pub fn write(&mut self, data: Bytes) -> Result<(), HttpError> {
        self.ensure_open()?;
        if data.is_empty() {
            return Ok(());
        }
        if !self.send_body {
            return Err(HttpError::BodyNotAllowed);
        }
        match self.plan {
            BodyKind::None => Err(HttpError::BodyNotAllowed),
            BodyKind::Fixed(length) => {
                let next = self
                    .written
                    .checked_add(data.len() as u64)
                    .ok_or(HttpError::BodyLengthMismatch)?;
                if next > length {
                    return Err(HttpError::BodyLengthMismatch);
                }
                self.written = next;
                self.queue.push_back(data);
                Ok(())
            }
            BodyKind::Chunked => {
                push_u64_hex(&mut self.scratch, data.len() as u64);
                self.scratch.extend_from_slice(CRLF);
                self.flush_scratch();
                self.queue.push_back(data);
                self.queue.push_back(Bytes::from_static(CRLF));
                Ok(())
            }
        }
    }

    pub fn write_slice(&mut self, data: &[u8]) -> Result<(), HttpError> {
        self.write(Bytes::copy_from_slice(data))
    }

    /// Дописывает тело фиксированной длины прямо после заголовков, чтобы
    /// отправить ответ одним буфером без `writev`.
    #[inline]
    pub fn write_inline(&mut self, data: &[u8]) -> Result<(), HttpError> {
        self.ensure_open()?;
        if data.is_empty() {
            return Ok(());
        }
        if !self.send_body {
            return Err(HttpError::BodyNotAllowed);
        }
        match self.plan {
            BodyKind::Fixed(length) => {
                let next = self
                    .written
                    .checked_add(data.len() as u64)
                    .ok_or(HttpError::BodyLengthMismatch)?;
                if next > length {
                    return Err(HttpError::BodyLengthMismatch);
                }
                self.written = next;
                self.scratch.extend_from_slice(data);
                Ok(())
            }
            _ => Err(HttpError::BodyNotAllowed),
        }
    }

    #[inline]
    pub fn finish(&mut self, trailers: &Headers) -> Result<(), HttpError> {
        self.ensure_open()?;
        if trailers.is_empty() && self.plan != BodyKind::Chunked {
            if self.send_body {
                if let BodyKind::Fixed(length) = self.plan {
                    if self.written != length {
                        return Err(HttpError::BodyLengthMismatch);
                    }
                }
            }
            self.finished = true;
            return Ok(());
        }
        if !self.send_body && !trailers.is_empty() {
            return Err(HttpError::TrailersNotAllowed);
        }
        if !trailers.is_empty() && self.plan != BodyKind::Chunked {
            return Err(HttpError::TrailersNotAllowed);
        }
        validate_trailers(trailers)?;
        if self.send_body {
            match self.plan {
                BodyKind::Fixed(length) => {
                    if self.written != length {
                        return Err(HttpError::BodyLengthMismatch);
                    }
                }
                BodyKind::Chunked => {
                    self.scratch.extend_from_slice(b"0\r\n");
                    for (name, value) in trailers.iter() {
                        self.scratch.extend_from_slice(name.as_bytes());
                        self.scratch.extend_from_slice(b": ");
                        self.scratch.extend_from_slice(value.as_bytes());
                        self.scratch.extend_from_slice(CRLF);
                    }
                    self.scratch.extend_from_slice(CRLF);
                }
                BodyKind::None => {}
            }
        }
        self.finished = true;
        if self.plan == BodyKind::Chunked {
            self.flush_scratch();
        }
        Ok(())
    }

    #[inline]
    pub fn next_segment(&mut self) -> Option<Bytes> {
        self.flush_pending_head();
        self.queue.pop_front()
    }

    #[inline]
    pub fn pending_segments(&self) -> usize {
        self.queue.len() + usize::from(self.head_pending)
    }

    #[inline]
    pub fn is_done(&self) -> bool {
        self.finished
    }

    #[inline]
    pub fn keep_alive(&self) -> bool {
        self.keep_alive
    }

    #[inline]
    pub fn plan(&self) -> BodyKind {
        self.plan
    }

    #[inline]
    pub fn fixed_output(&mut self) -> Option<(&[u8], &[Bytes])> {
        if !matches!(self.plan, BodyKind::Fixed(_) | BodyKind::None) {
            return None;
        }
        if self.queue.is_empty() {
            return Some((&self.scratch, &[]));
        }
        Some((&self.scratch, self.queue.make_contiguous()))
    }

    pub fn take_output(&mut self) -> Vec<Bytes> {
        self.prepare_output();
        self.queue.drain(..).collect()
    }

    pub fn take_output_into(&mut self, output: &mut Vec<Bytes>) {
        self.prepare_output();
        output.extend(self.queue.drain(..));
    }

    fn prepare_output(&mut self) {
        if matches!(self.plan, BodyKind::Fixed(_) | BodyKind::None) {
            self.flush_pending_head();
        } else {
            self.flush_scratch();
        }
    }

    fn flush_pending_head(&mut self) {
        if !self.head_pending {
            return;
        }
        self.head_pending = false;
        if !self.scratch.is_empty() {
            self.queue.push_front(self.scratch.split().freeze());
        }
    }

    fn ensure_open(&self) -> Result<(), HttpError> {
        if !self.started {
            return Err(HttpError::NotStarted);
        }
        if self.finished {
            return Err(HttpError::AlreadyFinished);
        }
        Ok(())
    }

    fn flush_scratch(&mut self) {
        if !self.scratch.is_empty() {
            self.queue.push_back(self.scratch.split().freeze());
        }
    }
}

fn validate_trailers(trailers: &Headers) -> Result<(), HttpError> {
    for (name, _) in trailers.iter() {
        if is_forbidden_trailer(name.as_bytes()) {
            return Err(HttpError::ForbiddenTrailer);
        }
    }
    Ok(())
}
