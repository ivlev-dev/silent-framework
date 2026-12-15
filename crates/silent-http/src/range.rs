use bytes::Bytes;

use crate::header::HeaderValue;
use crate::headers::Headers;
use crate::method::Method;
use crate::status::StatusCode;
use crate::util::trim_ows;

pub const MAX_RANGES: usize = 16;
pub const ACCEPT_RANGES_BYTES: &str = "bytes";
const MAX_RAW_RANGE_PARTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteRange {
    FromTo { start: u64, end: u64 },
    From { start: u64 },
    Suffix { length: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RangeError {
    InvalidSyntax,
    TooManyRanges,
    InvalidBoundary,
    InvalidContentType,
    InvalidRange,
    RangeOutOfBounds,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeSet {
    ranges: Vec<ByteRange>,
}

impl RangeSet {
    pub fn new(ranges: Vec<ByteRange>) -> Result<Self, RangeError> {
        if ranges.is_empty() {
            return Err(RangeError::InvalidSyntax);
        }
        if ranges.len() > MAX_RANGES {
            return Err(RangeError::TooManyRanges);
        }
        Ok(Self { ranges })
    }

    pub fn parse(input: &[u8]) -> Result<Self, RangeError> {
        let value = trim_ows(input);
        let eq = value
            .iter()
            .position(|&byte| byte == b'=')
            .ok_or(RangeError::InvalidSyntax)?;
        let unit = trim_ows(&value[..eq]);
        if !unit.eq_ignore_ascii_case(b"bytes") {
            return Err(RangeError::InvalidSyntax);
        }
        let list = &value[eq + 1..];
        if list.is_empty() {
            return Err(RangeError::InvalidSyntax);
        }

        let mut ranges = Vec::new();
        let mut raw_parts = 0usize;
        for part in list.split(|&byte| byte == b',') {
            raw_parts += 1;
            if raw_parts > MAX_RAW_RANGE_PARTS {
                return Err(RangeError::TooManyRanges);
            }
            let spec = trim_ows(part);
            if spec.is_empty() {
                continue;
            }
            if ranges.len() >= MAX_RANGES {
                return Err(RangeError::TooManyRanges);
            }
            ranges.push(parse_byte_range(spec)?);
        }
        Self::new(ranges)
    }

    pub fn ranges(&self) -> &[ByteRange] {
        &self.ranges
    }

    pub fn iter(&self) -> impl Iterator<Item = &ByteRange> + '_ {
        self.ranges.iter()
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn resolve(&self, representation_len: u64) -> RangeResolution {
        if self.ranges.is_empty() {
            return RangeResolution::Ignore;
        }
        if self.ranges.len() == 1 {
            return match self.ranges[0].resolve(representation_len) {
                Some(range) => RangeResolution::Single(range),
                None => RangeResolution::Unsatisfiable {
                    len: representation_len,
                },
            };
        }
        let mut resolved = Vec::with_capacity(self.ranges.len());
        for range in &self.ranges {
            if let Some(item) = range.resolve(representation_len) {
                resolved.push(item);
            }
        }
        if resolved.is_empty() {
            return RangeResolution::Unsatisfiable {
                len: representation_len,
            };
        }
        let merged = merge_overlapping(resolved);
        if merged.len() == 1 {
            RangeResolution::Single(merged[0])
        } else {
            RangeResolution::Multiple(merged)
        }
    }
}

fn merge_overlapping(mut ranges: Vec<ResolvedRange>) -> Vec<ResolvedRange> {
    ranges.sort_by_key(|range| (range.start(), range.end()));
    let mut merged: Vec<ResolvedRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start() <= last.end() => {
                if range.end() > last.end() {
                    *last = ResolvedRange {
                        start: last.start(),
                        end: range.end(),
                    };
                }
            }
            _ => merged.push(range),
        }
    }
    merged
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeHeader {
    set: RangeSet,
}

impl RangeHeader {
    pub fn parse(input: &[u8]) -> Result<Self, RangeError> {
        Ok(Self {
            set: RangeSet::parse(input)?,
        })
    }

    pub fn from_headers(headers: &Headers) -> Result<Option<Self>, RangeError> {
        match headers.count_str("range") {
            0 => Ok(None),
            1 => {
                let value = headers.get_str("range").ok_or(RangeError::InvalidSyntax)?;
                Self::parse(value.as_bytes()).map(Some)
            }
            _ => Err(RangeError::InvalidSyntax),
        }
    }

    pub fn set(&self) -> &RangeSet {
        &self.set
    }

    pub fn into_set(self) -> RangeSet {
        self.set
    }

    pub fn resolve(&self, representation_len: u64) -> RangeResolution {
        self.set.resolve(representation_len)
    }
}

pub fn resolve_request(
    method: &Method,
    headers: &Headers,
    representation_len: u64,
) -> RangeResolution {
    if !matches!(method, Method::Get | Method::Head) {
        return RangeResolution::Ignore;
    }
    match RangeHeader::from_headers(headers) {
        Ok(Some(header)) => header.resolve(representation_len),
        Ok(None) | Err(_) => RangeResolution::Ignore,
    }
}

fn parse_byte_range(spec: &[u8]) -> Result<ByteRange, RangeError> {
    if let Some(rest) = spec.strip_prefix(b"-") {
        let length = parse_u64(rest).ok_or(RangeError::InvalidSyntax)?;
        return Ok(ByteRange::Suffix { length });
    }
    let dash = spec
        .iter()
        .position(|&byte| byte == b'-')
        .ok_or(RangeError::InvalidSyntax)?;
    let start = parse_u64(&spec[..dash]).ok_or(RangeError::InvalidSyntax)?;
    let rest = &spec[dash + 1..];
    if rest.is_empty() {
        return Ok(ByteRange::From { start });
    }
    let end = parse_u64(rest).ok_or(RangeError::InvalidSyntax)?;
    if start > end {
        return Err(RangeError::InvalidSyntax);
    }
    Ok(ByteRange::FromTo { start, end })
}

fn parse_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || !bytes.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut value: u64 = 0;
    for &byte in bytes {
        let digit = u64::from(byte - b'0');
        value = value.checked_mul(10)?.checked_add(digit)?;
    }
    Some(value)
}

impl ByteRange {
    pub fn resolve(&self, representation_len: u64) -> Option<ResolvedRange> {
        match *self {
            ByteRange::FromTo { start, end } => {
                if start > end || start >= representation_len {
                    return None;
                }
                let end = end.min(representation_len - 1);
                ResolvedRange::new(start, end).ok()
            }
            ByteRange::From { start } => {
                if start >= representation_len {
                    return None;
                }
                ResolvedRange::new(start, representation_len - 1).ok()
            }
            ByteRange::Suffix { length } => {
                if length == 0 || representation_len == 0 {
                    return None;
                }
                let start = representation_len.saturating_sub(length);
                ResolvedRange::new(start, representation_len - 1).ok()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedRange {
    start: u64,
    end: u64,
}

impl ResolvedRange {
    pub fn new(start: u64, end: u64) -> Result<Self, RangeError> {
        if start > end {
            return Err(RangeError::InvalidRange);
        }
        let _ = end
            .checked_sub(start)
            .and_then(|difference| difference.checked_add(1))
            .ok_or(RangeError::InvalidRange)?;
        Ok(Self { start, end })
    }

    pub fn start(&self) -> u64 {
        self.start
    }

    pub fn end(&self) -> u64 {
        self.end
    }

    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn content_range_value(&self, representation_len: u64) -> String {
        format!("bytes {}-{}/{}", self.start, self.end, representation_len)
    }

    pub fn slice<'a>(&self, representation: &'a [u8]) -> Option<&'a [u8]> {
        let start = usize::try_from(self.start).ok()?;
        let end = usize::try_from(self.end).ok()?.checked_add(1)?;
        representation.get(start..end)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RangeResolution {
    Single(ResolvedRange),
    Multiple(Vec<ResolvedRange>),
    Unsatisfiable { len: u64 },
    Ignore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeResponse {
    pub status: StatusCode,
    pub headers: Headers,
    pub body: Bytes,
}

pub fn content_range_value(range: ResolvedRange, representation_len: u64) -> String {
    range.content_range_value(representation_len)
}

pub fn unsatisfiable_content_range_value(representation_len: u64) -> String {
    format!("bytes */{}", representation_len)
}

pub fn insert_accept_ranges(headers: &mut Headers) {
    headers
        .insert_str("Accept-Ranges", ACCEPT_RANGES_BYTES)
        .expect("static header is valid");
}

pub fn multipart_boundary(seed: u64) -> String {
    format!("silent-http-{seed:016x}")
}

fn validate_content_type(content_type: &str) -> Result<(), RangeError> {
    let bytes = content_type.as_bytes();
    if bytes.is_empty()
        || bytes.iter().any(|&byte| byte < 0x20 || byte == 0x7f)
        || HeaderValue::parse(bytes).is_err()
    {
        return Err(RangeError::InvalidContentType);
    }
    Ok(())
}

fn validate_representation(
    representation_len: u64,
    representation: &[u8],
) -> Result<(), RangeError> {
    let actual = u64::try_from(representation.len()).map_err(|_| RangeError::RangeOutOfBounds)?;
    if actual != representation_len {
        return Err(RangeError::RangeOutOfBounds);
    }
    Ok(())
}

fn validate_range(range: ResolvedRange, representation_len: u64) -> Result<(), RangeError> {
    if range.start() > range.end() || range.end() >= representation_len {
        return Err(RangeError::RangeOutOfBounds);
    }
    Ok(())
}

fn validate_multipart_ranges(
    ranges: &[ResolvedRange],
    representation_len: u64,
) -> Result<(), RangeError> {
    let mut total: u64 = 0;
    for &range in ranges {
        validate_range(range, representation_len)?;
        total = total
            .checked_add(range.len())
            .ok_or(RangeError::RangeOutOfBounds)?;
    }
    if total > representation_len {
        return Err(RangeError::RangeOutOfBounds);
    }
    Ok(())
}

pub fn build_single_response(
    range: ResolvedRange,
    representation_len: u64,
    content_type: &str,
    representation: &[u8],
) -> Result<RangeResponse, RangeError> {
    validate_content_type(content_type)?;
    validate_representation(representation_len, representation)?;
    validate_range(range, representation_len)?;
    let data = range
        .slice(representation)
        .ok_or(RangeError::RangeOutOfBounds)?;
    let mut headers = Headers::new();
    insert_accept_ranges(&mut headers);
    headers
        .insert_str("Content-Type", content_type)
        .map_err(|_| RangeError::InvalidContentType)?;
    headers
        .insert_str(
            "Content-Range",
            &range.content_range_value(representation_len),
        )
        .expect("content range header is valid");
    headers
        .insert_str("Content-Length", &data.len().to_string())
        .expect("content length header is valid");
    Ok(RangeResponse {
        status: StatusCode::PARTIAL_CONTENT,
        headers,
        body: Bytes::copy_from_slice(data),
    })
}

pub fn build_multipart_response(
    ranges: &[ResolvedRange],
    representation_len: u64,
    content_type: &str,
    representation: &[u8],
    boundary: &str,
) -> Result<RangeResponse, RangeError> {
    if ranges.is_empty() {
        return Err(RangeError::InvalidSyntax);
    }
    if !is_valid_boundary(boundary) {
        return Err(RangeError::InvalidBoundary);
    }
    validate_content_type(content_type)?;
    validate_representation(representation_len, representation)?;
    validate_multipart_ranges(ranges, representation_len)?;

    let mut body = Vec::new();
    for range in ranges {
        let data = range
            .slice(representation)
            .ok_or(RangeError::RangeOutOfBounds)?;
        body.extend_from_slice(b"--");
        body.extend_from_slice(boundary.as_bytes());
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(b"Content-Type: ");
        body.extend_from_slice(content_type.as_bytes());
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(b"Content-Range: ");
        body.extend_from_slice(range.content_range_value(representation_len).as_bytes());
        body.extend_from_slice(b"\r\n\r\n");
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");

    let mut headers = Headers::new();
    insert_accept_ranges(&mut headers);
    headers
        .insert_str(
            "Content-Type",
            &format!("multipart/byteranges; boundary={}", boundary),
        )
        .expect("multipart content type header is valid");
    headers
        .insert_str("Content-Length", &body.len().to_string())
        .expect("content length header is valid");
    Ok(RangeResponse {
        status: StatusCode::PARTIAL_CONTENT,
        headers,
        body: Bytes::from(body),
    })
}

pub fn build_unsatisfiable_response(representation_len: u64) -> RangeResponse {
    let mut headers = Headers::new();
    insert_accept_ranges(&mut headers);
    headers
        .insert_str(
            "Content-Range",
            &unsatisfiable_content_range_value(representation_len),
        )
        .expect("content range header is valid");
    headers
        .insert_str("Content-Length", "0")
        .expect("content length header is valid");
    RangeResponse {
        status: StatusCode::RANGE_NOT_SATISFIABLE,
        headers,
        body: Bytes::new(),
    }
}

fn is_valid_boundary(boundary: &str) -> bool {
    !boundary.is_empty()
        && boundary.len() <= 70
        && boundary
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
