use std::fmt;
use std::hash::{Hash, Hasher};

use bytes::{Bytes, BytesMut};

use crate::error::HttpError;
use crate::util::{is_token, is_valid_header_value};

#[derive(Clone)]
enum NameRepr {
    Static(&'static [u8]),
    Shared(Bytes),
}

pub struct HeaderName(NameRepr);

impl Clone for HeaderName {
    #[inline]
    fn clone(&self) -> Self {
        match &self.0 {
            NameRepr::Static(bytes) => Self(NameRepr::Static(bytes)),
            NameRepr::Shared(bytes) => Self(NameRepr::Shared(bytes.clone())),
        }
    }
}

fn known_name(raw: &[u8]) -> Option<&'static [u8]> {
    const KNOWN: [&[u8]; 18] = [
        b"host",
        b"connection",
        b"content-length",
        b"content-type",
        b"transfer-encoding",
        b"expect",
        b"upgrade",
        b"user-agent",
        b"accept",
        b"accept-encoding",
        b"accept-language",
        b"authorization",
        b"cache-control",
        b"if-modified-since",
        b"if-none-match",
        b"range",
        b"server",
        b"date",
    ];
    KNOWN
        .iter()
        .copied()
        .find(|name| name.len() == raw.len() && name.eq_ignore_ascii_case(raw))
}

impl HeaderName {
    #[inline]
    pub(crate) fn from_bytes_trusted(bytes: Bytes) -> Self {
        if let Some(name) = known_name(&bytes) {
            return Self(NameRepr::Static(name));
        }
        Self(NameRepr::Shared(bytes))
    }

    #[inline]
    pub(crate) fn from_static_trusted(raw: &'static str) -> Self {
        Self(NameRepr::Static(raw.as_bytes()))
    }

    #[inline]
    pub fn parse(raw: &[u8]) -> Result<Self, HttpError> {
        if let Some(name) = known_name(raw) {
            return Ok(Self(NameRepr::Static(name)));
        }
        if !is_token(raw) {
            return Err(HttpError::InvalidHeaderName);
        }
        let mut bytes = BytesMut::with_capacity(raw.len());
        bytes.extend_from_slice(raw);
        bytes.make_ascii_lowercase();
        Ok(Self(NameRepr::Shared(bytes.freeze())))
    }

    pub fn from_static(raw: &'static str) -> Result<Self, HttpError> {
        let bytes = raw.as_bytes();
        if !is_token(bytes) || bytes.iter().any(u8::is_ascii_uppercase) {
            return Err(HttpError::InvalidHeaderName);
        }
        Ok(Self(NameRepr::Static(bytes)))
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            NameRepr::Static(bytes) => bytes,
            NameRepr::Shared(bytes) => bytes,
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(self.as_bytes()).unwrap_or_default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }

    #[inline]
    pub fn eq_ignore_ascii_case(&self, other: &str) -> bool {
        self.as_bytes().eq_ignore_ascii_case(other.as_bytes())
    }
}

impl PartialEq for HeaderName {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for HeaderName {}

impl Hash for HeaderName {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_bytes().hash(state);
    }
}

impl TryFrom<&str> for HeaderName {
    type Error = HttpError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value.as_bytes())
    }
}

impl TryFrom<&[u8]> for HeaderName {
    type Error = HttpError;

    fn try_from(value: &[u8]) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl fmt::Debug for HeaderName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl fmt::Display for HeaderName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

const INLINE_VALUE: usize = 31;

#[derive(Clone)]
enum ValueRepr {
    Inline { len: u8, bytes: [u8; INLINE_VALUE] },
    Shared(Bytes),
}

pub struct HeaderValue(ValueRepr);

impl Clone for HeaderValue {
    #[inline]
    fn clone(&self) -> Self {
        match &self.0 {
            ValueRepr::Inline { len, bytes } => Self(ValueRepr::Inline {
                len: *len,
                bytes: *bytes,
            }),
            ValueRepr::Shared(bytes) => Self(ValueRepr::Shared(bytes.clone())),
        }
    }
}

impl HeaderValue {
    #[inline]
    fn inline_bytes(raw: &[u8]) -> Self {
        let mut inline = [0u8; INLINE_VALUE];
        inline[..raw.len()].copy_from_slice(raw);
        Self(ValueRepr::Inline {
            len: raw.len() as u8,
            bytes: inline,
        })
    }

    #[inline]
    pub(crate) fn from_bytes_trusted(bytes: Bytes) -> Self {
        if bytes.len() <= INLINE_VALUE {
            return Self::inline_bytes(&bytes);
        }
        Self(ValueRepr::Shared(bytes))
    }

    #[inline]
    pub(crate) fn from_static_trusted(raw: &'static str) -> Self {
        if raw.len() <= INLINE_VALUE {
            return Self::inline_bytes(raw.as_bytes());
        }
        Self(ValueRepr::Shared(Bytes::from_static(raw.as_bytes())))
    }

    #[inline]
    pub fn parse(raw: &[u8]) -> Result<Self, HttpError> {
        if !is_valid_header_value(raw) {
            return Err(HttpError::InvalidHeaderValue);
        }
        if raw.len() <= INLINE_VALUE {
            return Ok(Self::inline_bytes(raw));
        }
        Ok(Self(ValueRepr::Shared(Bytes::copy_from_slice(raw))))
    }

    pub fn from_static(raw: &'static str) -> Result<Self, HttpError> {
        let bytes = raw.as_bytes();
        if !is_valid_header_value(bytes) {
            return Err(HttpError::InvalidHeaderValue);
        }
        if bytes.len() <= INLINE_VALUE {
            return Ok(Self::inline_bytes(bytes));
        }
        Ok(Self(ValueRepr::Shared(Bytes::from_static(bytes))))
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            ValueRepr::Inline { len, bytes } => &bytes[..usize::from(*len)],
            ValueRepr::Shared(bytes) => bytes,
        }
    }

    pub fn to_str(&self) -> Result<&str, HttpError> {
        std::str::from_utf8(self.as_bytes()).map_err(|_| HttpError::InvalidHeaderValue)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }

    #[inline]
    pub fn eq_ignore_ascii_case(&self, other: &[u8]) -> bool {
        self.as_bytes().eq_ignore_ascii_case(other)
    }
}

impl PartialEq for HeaderValue {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for HeaderValue {}

impl Hash for HeaderValue {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_bytes().hash(state);
    }
}

impl TryFrom<&str> for HeaderValue {
    type Error = HttpError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value.as_bytes())
    }
}

impl TryFrom<&[u8]> for HeaderValue {
    type Error = HttpError;

    fn try_from(value: &[u8]) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl fmt::Debug for HeaderValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}", String::from_utf8_lossy(self.as_bytes()))
    }
}
