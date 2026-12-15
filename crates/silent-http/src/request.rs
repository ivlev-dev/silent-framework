use bytes::{Buf, Bytes, BytesMut};

use crate::body::{BodyDecoder, BodyKind};
use crate::error::HttpError;
use crate::header::{HeaderName, HeaderValue};
use crate::headers::Headers;
use crate::limits::Limits;
use crate::method::Method;
use crate::util::{
    find_seq, is_ows, is_token, is_valid_header_value, parse_decimal_u64, trim_ows, CRLF, CRLFCRLF,
};
use crate::version::Version;

#[derive(Debug)]
pub struct RequestHead {
    pub method: Method,
    pub target: Bytes,
    pub version: Version,
    pub headers: Headers,
    pub body: BodyKind,
}

impl Clone for RequestHead {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            method: self.method.clone(),
            target: self.target.clone(),
            version: self.version,
            headers: self.headers.clone(),
            body: self.body,
        }
    }
}

impl RequestHead {
    #[inline]
    pub fn path(&self) -> &[u8] {
        let target: &[u8] = self.target.as_ref();
        match target.iter().position(|&byte| byte == b'?') {
            Some(position) => &target[..position],
            None => target,
        }
    }

    #[inline]
    pub fn host(&self) -> Option<&crate::header::HeaderValue> {
        self.headers.get_str("host")
    }

    #[inline]
    pub fn is_keep_alive(&self) -> bool {
        match self.version {
            Version::Http11 => !self.headers.connection_flags().1,
            Version::Http10 => self.headers.has_connection_keep_alive(),
        }
    }

    #[inline]
    pub fn expects_continue(&self) -> bool {
        self.version == Version::Http11 && self.headers.has_expect_continue()
    }

    #[inline]
    pub fn is_connect(&self) -> bool {
        matches!(&self.method, Method::Connect)
    }

    #[inline]
    pub fn is_upgrade(&self) -> bool {
        self.headers.connection_flags().0 && self.headers.has_upgrade_header()
    }

    #[inline]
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
    #[inline]
    pub fn reset(&mut self) {
        self.head = None;
        self.body.clear();
        self.trailers = None;
        self.complete = false;
        self.consumed = 0;
    }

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
    cached_head: Option<(Bytes, RequestHead)>,
}

impl RequestDecoder {
    pub fn new() -> Self {
        Self::with_limits(Limits::default())
    }

    pub fn with_limits(limits: Limits) -> Self {
        Self {
            buffer: BytesMut::with_capacity(1024),
            limits,
            state: DecoderState::Head,
            decoder: None,
            tunnel: false,
            failed: false,
            head_scan: 0,
            line_scan: 0,
            line_len: None,
            cached_head: None,
        }
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    #[inline]
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    #[inline]
    pub fn read_buffer(&mut self) -> &mut BytesMut {
        &mut self.buffer
    }

    #[inline]
    pub fn is_tunnel(&self) -> bool {
        self.state == DecoderState::Tunnel
    }

    #[inline]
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

    #[inline]
    pub fn poll(&mut self) -> Result<Progress, HttpError> {
        match self.advance() {
            Ok(progress) => Ok(progress),
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    #[inline]
    pub fn poll_into(&mut self, progress: &mut Progress) -> Result<(), HttpError> {
        match self.advance_into(progress) {
            Ok(()) => Ok(()),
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
        self.cached_head = None;
    }

    #[inline]
    fn advance(&mut self) -> Result<Progress, HttpError> {
        let mut progress = Progress::default();
        self.advance_into(&mut progress)?;
        Ok(progress)
    }

    fn advance_into(&mut self, progress: &mut Progress) -> Result<(), HttpError> {
        progress.reset();
        if self.failed {
            return Err(HttpError::Poisoned);
        }
        if self.state == DecoderState::Tunnel {
            return Ok(());
        }
        if self.state == DecoderState::Done {
            self.state = DecoderState::Head;
            self.head_scan = 0;
            self.line_scan = 0;
            self.line_len = None;
        }
        let before = self.buffer.len();
        if self.state == DecoderState::Head {
            let Some(head) = self.try_parse_head()? else {
                progress.consumed = before.saturating_sub(self.buffer.len());
                return Ok(());
            };
            let kind = head.body;
            self.tunnel = head.is_tunnel_candidate();
            progress.head = Some(head);
            if kind == BodyKind::None {
                self.complete_message();
                progress.complete = true;
                progress.consumed = before.saturating_sub(self.buffer.len());
                return Ok(());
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
        Ok(())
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

    #[inline]
    fn try_parse_head(&mut self) -> Result<Option<RequestHead>, HttpError> {
        if let Some((raw, head)) = &self.cached_head {
            if self.buffer.len() >= raw.len() && raw.as_ref() == &self.buffer[..raw.len()] {
                self.buffer.advance(raw.len());
                let head = head.clone();
                self.head_scan = 0;
                self.line_scan = 0;
                self.line_len = None;
                return Ok(Some(head));
            }
        }
        if let Some(end) = find_seq(&self.buffer, CRLFCRLF, self.head_scan) {
            let total = end + CRLFCRLF.len();
            let mut raw_buffer = self.buffer.split_to(total);
            let (line, header_count) = normalize_head(&mut raw_buffer[..end], &self.limits)?;
            let raw = raw_buffer.freeze();
            let head = parse_request_head(&raw, end, line, header_count, &self.limits)?;
            self.cached_head = Some((raw, head.clone()));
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

fn parse_request_head(
    raw: &Bytes,
    end: usize,
    line: RequestLine,
    header_count: usize,
    limits: &Limits,
) -> Result<RequestHead, HttpError> {
    let block = &raw[..end];
    let target_bytes = &block[line.target_start..line.target_end];
    let target = if target_bytes == b"/" {
        Bytes::from_static(b"/")
    } else {
        raw.slice_ref(target_bytes)
    };
    let mut headers = Headers::with_capacity(header_count);
    for raw_line in block.split(|&byte| byte == b'\n').skip(1) {
        let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let colon = raw_line
            .iter()
            .position(|&byte| byte == b':')
            .ok_or(HttpError::InvalidHeader)?;
        let name = HeaderName::from_bytes_trusted(raw.slice_ref(&raw_line[..colon]));
        let value_bytes = trim_ows(&raw_line[colon + 1..]);
        let value = HeaderValue::from_bytes_trusted(raw.slice_ref(value_bytes));
        headers.append(name, value);
    }
    let host_count = headers.count_str("host");
    if host_count > 1 {
        return Err(HttpError::DuplicateHost);
    }
    if host_count == 0 && line.version == Version::Http11 && limits.require_host {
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
    let body = determine_body(&line.method, &headers, limits)?;
    if matches!(&line.method, Method::Connect)
        && !matches!(body, BodyKind::None | BodyKind::Fixed(0))
    {
        return Err(HttpError::BodyNotAllowed);
    }
    Ok(RequestHead {
        method: line.method,
        target,
        version: line.version,
        headers,
        body,
    })
}

struct RequestLine {
    method: Method,
    target_start: usize,
    target_end: usize,
    version: Version,
}

fn normalize_head(block: &mut [u8], limits: &Limits) -> Result<(RequestLine, usize), HttpError> {
    let mut start = 0usize;
    let mut index = 0usize;
    let mut line_no = 0usize;
    let mut header_bytes = 0usize;
    let mut request_line = None;
    loop {
        match block.get(index) {
            None => {
                if start < block.len() || line_no == 0 {
                    if line_no == 0 {
                        request_line = Some(parse_request_line(block, start, block.len(), limits)?);
                    } else {
                        normalize_header_line(
                            block,
                            start,
                            block.len(),
                            limits,
                            line_no,
                            header_bytes,
                        )?;
                    }
                }
                break;
            }
            Some(b'\r') => {
                if block.get(index + 1) != Some(&b'\n') {
                    return Err(HttpError::InvalidLineEnding);
                }
                if line_no == 0 {
                    request_line = Some(parse_request_line(block, start, index, limits)?);
                } else {
                    header_bytes =
                        normalize_header_line(block, start, index, limits, line_no, header_bytes)?;
                }
                index += 2;
                start = index;
                line_no += 1;
            }
            Some(b'\n') => return Err(HttpError::InvalidLineEnding),
            Some(_) => index += 1,
        }
    }
    let request_line = request_line.ok_or(HttpError::InvalidRequestLine)?;
    Ok((request_line, line_no))
}

fn normalize_header_line(
    block: &mut [u8],
    start: usize,
    end: usize,
    limits: &Limits,
    line_no: usize,
    header_bytes: usize,
) -> Result<usize, HttpError> {
    if end == start {
        return Err(HttpError::InvalidHeader);
    }
    if is_ows(block[start]) {
        return Err(HttpError::ObsoleteLineFolding);
    }
    let colon = block[start..end]
        .iter()
        .position(|&byte| byte == b':')
        .ok_or(HttpError::InvalidHeader)?;
    let name_end = start + colon;
    if block[start..name_end].iter().copied().any(is_ows) {
        return Err(HttpError::InvalidHeaderName);
    }
    if !is_token(&block[start..name_end]) {
        return Err(HttpError::InvalidHeaderName);
    }
    let value = trim_ows(&block[name_end + 1..end]);
    if !is_valid_header_value(value) {
        return Err(HttpError::InvalidHeaderValue);
    }
    if line_no > limits.max_header_count {
        return Err(HttpError::TooManyHeaders);
    }
    let bytes = header_bytes.saturating_add(end - start + 2);
    if bytes > limits.max_header_bytes {
        return Err(HttpError::HeadTooLarge);
    }
    for byte in &mut block[start..name_end] {
        *byte = byte.to_ascii_lowercase();
    }
    Ok(bytes)
}

fn parse_request_line(
    block: &[u8],
    start: usize,
    end: usize,
    limits: &Limits,
) -> Result<RequestLine, HttpError> {
    let line = &block[start..end];
    if line.len() > limits.max_request_line {
        return Err(HttpError::RequestLineTooLong);
    }
    if line.contains(&b'\t') {
        return Err(HttpError::InvalidRequestLine);
    }
    let first = line
        .iter()
        .position(|&byte| byte == b' ')
        .ok_or(HttpError::InvalidRequestLine)?;
    let second = line[first + 1..]
        .iter()
        .position(|&byte| byte == b' ')
        .map(|position| position + first + 1)
        .ok_or(HttpError::InvalidRequestLine)?;
    let method_raw = &line[..first];
    let target_raw = &line[first + 1..second];
    let version_raw = &line[second + 1..];
    if method_raw.is_empty() || target_raw.is_empty() || version_raw.is_empty() {
        return Err(HttpError::InvalidRequestLine);
    }
    if version_raw.contains(&b' ') {
        return Err(HttpError::InvalidRequestLine);
    }
    validate_target(target_raw)?;
    Ok(RequestLine {
        method: Method::parse(method_raw)?,
        target_start: start + first + 1,
        target_end: start + second,
        version: Version::parse(version_raw)?,
    })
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
