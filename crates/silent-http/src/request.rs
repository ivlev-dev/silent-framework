use bytes::{Buf, Bytes, BytesMut};

use crate::body::{BodyDecoder, BodyKind};
use crate::error::HttpError;
use crate::headers::{parse_header_lines, FieldMode, Headers};
use crate::limits::Limits;
use crate::method::Method;
use crate::util::{find_seq, parse_decimal_u64, split_crlf_lines, trim_ows, CRLF, CRLFCRLF};
use crate::version::Version;

#[derive(Clone, Debug)]
pub struct RequestHead {
    pub method: Method,
    pub target: Bytes,
    pub version: Version,
    pub headers: Headers,
    pub body: BodyKind,
}

impl RequestHead {
    pub fn path(&self) -> &[u8] {
        let target: &[u8] = self.target.as_ref();
        match target.iter().position(|&byte| byte == b'?') {
            Some(position) => &target[..position],
            None => target,
        }
    }

    pub fn host(&self) -> Option<&crate::header::HeaderValue> {
        self.headers.get_str("host")
    }

    pub fn is_keep_alive(&self) -> bool {
        match self.version {
            Version::Http11 => !self.headers.has_token("connection", b"close"),
            Version::Http10 => self.headers.has_token("connection", b"keep-alive"),
        }
    }

    pub fn expects_continue(&self) -> bool {
        self.version == Version::Http11 && self.headers.has_token("expect", b"100-continue")
    }

    pub fn is_connect(&self) -> bool {
        matches!(&self.method, Method::Connect)
    }

    pub fn is_upgrade(&self) -> bool {
        self.headers.has_token("connection", b"upgrade") && self.headers.contains_str("upgrade")
    }

    pub fn is_tunnel_candidate(&self) -> bool {
        self.is_connect() || self.is_upgrade()
    }
}

#[derive(Debug, Default)]
pub struct Progress {
    pub head: Option<RequestHead>,
    pub body: Vec<Bytes>,
    pub trailers: Option<Headers>,
    pub complete: bool,
    pub consumed: usize,
}

impl Progress {
    pub fn is_pending(&self) -> bool {
        self.head.is_none() && self.body.is_empty() && self.trailers.is_none() && !self.complete
    }

    pub fn body_len(&self) -> usize {
        self.body.iter().map(Bytes::len).sum()
    }

    pub fn body_bytes(&self) -> Bytes {
        match self.body.len() {
            0 => Bytes::new(),
            1 => self.body[0].clone(),
            _ => {
                let mut merged = BytesMut::with_capacity(self.body_len());
                for part in &self.body {
                    merged.extend_from_slice(part);
                }
                merged.freeze()
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecoderState {
    Head,
    Body,
    Done,
    Tunnel,
}

#[derive(Debug)]
pub struct RequestDecoder {
    buffer: BytesMut,
    limits: Limits,
    state: DecoderState,
    decoder: Option<BodyDecoder>,
    tunnel: bool,
    failed: bool,
    head_scan: usize,
    line_scan: usize,
    line_len: Option<usize>,
}

impl RequestDecoder {
    pub fn new() -> Self {
        Self::with_limits(Limits::default())
    }

    pub fn with_limits(limits: Limits) -> Self {
        Self {
            buffer: BytesMut::new(),
            limits,
            state: DecoderState::Head,
            decoder: None,
            tunnel: false,
            failed: false,
            head_scan: 0,
            line_scan: 0,
            line_len: None,
        }
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    pub fn is_tunnel(&self) -> bool {
        self.state == DecoderState::Tunnel
    }

    pub fn is_failed(&self) -> bool {
        self.failed
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<Progress, HttpError> {
        if self.failed {
            return Err(HttpError::Poisoned);
        }
        if self.state == DecoderState::Tunnel {
            if data.is_empty() {
                return Ok(Progress::default());
            }
            return Err(HttpError::TunnelActive);
        }
        if !data.is_empty() {
            self.buffer.extend_from_slice(data);
        }
        self.poll()
    }

    pub fn poll(&mut self) -> Result<Progress, HttpError> {
        match self.advance() {
            Ok(progress) => Ok(progress),
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    pub fn take_remaining(&mut self) -> Bytes {
        self.head_scan = 0;
        self.line_scan = 0;
        self.line_len = None;
        self.buffer.split().freeze()
    }

    pub fn take_tunnel(&mut self) -> Bytes {
        self.state = DecoderState::Tunnel;
        self.take_remaining()
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
        self.state = DecoderState::Head;
        self.decoder = None;
        self.tunnel = false;
        self.failed = false;
        self.head_scan = 0;
        self.line_scan = 0;
        self.line_len = None;
    }

    fn advance(&mut self) -> Result<Progress, HttpError> {
        if self.failed {
            return Err(HttpError::Poisoned);
        }
        if self.state == DecoderState::Tunnel {
            return Ok(Progress::default());
        }
        if self.state == DecoderState::Done {
            self.state = DecoderState::Head;
            self.head_scan = 0;
            self.line_scan = 0;
            self.line_len = None;
        }
        let before = self.buffer.len();
        let mut progress = Progress::default();
        if self.state == DecoderState::Head {
            let Some(head) = self.try_parse_head()? else {
                progress.consumed = before.saturating_sub(self.buffer.len());
                return Ok(progress);
            };
            let kind = head.body;
            self.tunnel = head.is_tunnel_candidate();
            progress.head = Some(head);
            if kind == BodyKind::None {
                self.complete_message();
                progress.complete = true;
                progress.consumed = before.saturating_sub(self.buffer.len());
                return Ok(progress);
            }
            self.decoder = Some(BodyDecoder::new(kind, &self.limits));
            self.state = DecoderState::Body;
        }
        if self.state == DecoderState::Body {
            loop {
                let Some(decoder) = self.decoder.as_mut() else {
                    return Err(HttpError::Poisoned);
                };
                let event = decoder.decode(&mut self.buffer)?;
                let had_data = event.data.is_some();
                if let Some(data) = event.data {
                    if !data.is_empty() {
                        progress.body.push(data);
                    }
                }
                if let Some(trailers) = event.trailers {
                    progress.trailers = Some(trailers);
                }
                if event.finished {
                    progress.complete = true;
                    self.decoder = None;
                    self.complete_message();
                    break;
                }
                if !had_data {
                    break;
                }
            }
        }
        progress.consumed = before.saturating_sub(self.buffer.len());
        Ok(progress)
    }

    fn complete_message(&mut self) {
        self.state = if self.tunnel {
            DecoderState::Tunnel
        } else {
            DecoderState::Done
        };
        self.head_scan = 0;
        self.line_scan = 0;
        self.line_len = None;
    }

    fn try_parse_head(&mut self) -> Result<Option<RequestHead>, HttpError> {
        if let Some(end) = find_seq(&self.buffer, CRLFCRLF, self.head_scan) {
            let head = parse_request_head(&self.buffer[..end], &self.limits)?;
            self.buffer.advance(end + CRLFCRLF.len());
            self.head_scan = 0;
            self.line_scan = 0;
            self.line_len = None;
            return Ok(Some(head));
        }
        if self.line_len.is_none() {
            match find_seq(&self.buffer, CRLF, self.line_scan) {
                Some(position) => {
                    if position > self.limits.max_request_line {
                        return Err(HttpError::RequestLineTooLong);
                    }
                    self.line_len = Some(position);
                }
                None => {
                    if self.buffer.len() > self.limits.max_request_line {
                        return Err(HttpError::RequestLineTooLong);
                    }
                    self.line_scan = self.buffer.len().saturating_sub(1);
                }
            }
        }
        let max_head = self
            .limits
            .max_request_line
            .saturating_add(self.limits.max_header_bytes)
            .saturating_add(CRLFCRLF.len());
        if self.buffer.len() > max_head {
            return Err(HttpError::HeadTooLarge);
        }
        self.head_scan = self.buffer.len().saturating_sub(CRLFCRLF.len() - 1);
        Ok(None)
    }
}

impl Default for RequestDecoder {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_request_head(block: &[u8], limits: &Limits) -> Result<RequestHead, HttpError> {
    let lines = split_crlf_lines(block)?;
    let Some((request_line, header_lines)) = lines.split_first() else {
        return Err(HttpError::InvalidRequestLine);
    };
    let (method, target, version) = parse_request_line(request_line, limits)?;
    let headers = parse_header_lines(header_lines, limits, FieldMode::Request)?;
    let host_count = headers.count_str("host");
    if host_count > 1 {
        return Err(HttpError::DuplicateHost);
    }
    if host_count == 0 && version == Version::Http11 && limits.require_host {
        return Err(HttpError::MissingHost);
    }
    if let Some(host) = headers.get_str("host") {
        if host.is_empty()
            || host
                .as_bytes()
                .iter()
                .any(|&byte| byte == b' ' || byte == b'\t' || byte == b',')
        {
            return Err(HttpError::InvalidHost);
        }
    }
    let body = determine_body(&method, &headers, limits)?;
    if matches!(&method, Method::Connect) && !matches!(body, BodyKind::None | BodyKind::Fixed(0)) {
        return Err(HttpError::BodyNotAllowed);
    }
    Ok(RequestHead {
        method,
        target,
        version,
        headers,
        body,
    })
}

fn parse_request_line(line: &[u8], limits: &Limits) -> Result<(Method, Bytes, Version), HttpError> {
    if line.len() > limits.max_request_line {
        return Err(HttpError::RequestLineTooLong);
    }
    if line.contains(&b'\t') {
        return Err(HttpError::InvalidRequestLine);
    }
    let mut parts = line.split(|&byte| byte == b' ');
    let Some(method_raw) = parts.next() else {
        return Err(HttpError::InvalidRequestLine);
    };
    let Some(target_raw) = parts.next() else {
        return Err(HttpError::InvalidRequestLine);
    };
    let Some(version_raw) = parts.next() else {
        return Err(HttpError::InvalidRequestLine);
    };
    if parts.next().is_some() {
        return Err(HttpError::InvalidRequestLine);
    }
    if method_raw.is_empty() || target_raw.is_empty() || version_raw.is_empty() {
        return Err(HttpError::InvalidRequestLine);
    }
    validate_target(target_raw)?;
    let method = Method::parse(method_raw)?;
    let version = Version::parse(version_raw)?;
    Ok((method, Bytes::copy_from_slice(target_raw), version))
}

fn validate_target(target: &[u8]) -> Result<(), HttpError> {
    if target.is_empty()
        || target
            .iter()
            .copied()
            .any(|byte| byte <= 0x20 || byte == 0x7f)
    {
        return Err(HttpError::InvalidTarget);
    }
    Ok(())
}

fn determine_body(
    method: &Method,
    headers: &Headers,
    limits: &Limits,
) -> Result<BodyKind, HttpError> {
    let has_transfer_encoding = headers.contains_str("transfer-encoding");
    let has_content_length = headers.contains_str("content-length");
    if has_transfer_encoding && has_content_length {
        return Err(HttpError::ConflictingFraming);
    }
    if has_transfer_encoding {
        let mut tokens: Vec<&[u8]> = Vec::new();
        for value in headers.get_all_str("transfer-encoding") {
            for token in value.as_bytes().split(|&byte| byte == b',') {
                let token = trim_ows(token);
                if !token.is_empty() {
                    tokens.push(token);
                }
            }
        }
        if tokens.len() != 1 || !tokens[0].eq_ignore_ascii_case(b"chunked") {
            return Err(HttpError::UnsupportedTransferEncoding);
        }
        if matches!(method, Method::Connect) {
            return Err(HttpError::BodyNotAllowed);
        }
        return Ok(BodyKind::Chunked);
    }
    if has_content_length {
        if headers.count_str("content-length") > 1 {
            return Err(HttpError::MultipleContentLength);
        }
        let Some(value) = headers.get_str("content-length") else {
            return Err(HttpError::InvalidContentLength);
        };
        if value.as_bytes().contains(&b',') {
            return Err(HttpError::MultipleContentLength);
        }
        let length = parse_decimal_u64(value.as_bytes()).ok_or(HttpError::InvalidContentLength)?;
        if length > limits.max_body_bytes {
            return Err(HttpError::BodyTooLarge);
        }
        return Ok(BodyKind::Fixed(length));
    }
    Ok(BodyKind::None)
}
