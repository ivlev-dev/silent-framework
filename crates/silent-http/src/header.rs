use std::fmt;

use bytes::{Bytes, BytesMut};

use crate::error::HttpError;
use crate::util::{is_token, is_valid_header_value};

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct HeaderName(Bytes);

impl HeaderName {
    pub(crate) fn from_bytes_trusted(bytes: Bytes) -> Self {
        Self(bytes)
    }

    pub(crate) fn from_static_trusted(raw: &'static str) -> Self {
        Self(Bytes::from_static(raw.as_bytes()))
    }

    #[inline]
    pub fn parse(raw: &[u8]) -> Result<Self, HttpError> {
        if !is_token(raw) {
            return Err(HttpError::InvalidHeaderName);
        }
        let mut bytes = BytesMut::with_capacity(raw.len());
        bytes.extend_from_slice(raw);
        bytes.make_ascii_lowercase();
        Ok(Self(bytes.freeze()))
    }

    pub fn from_static(raw: &'static str) -> Result<Self, HttpError> {
        let bytes = raw.as_bytes();
        if !is_token(bytes) || bytes.iter().any(u8::is_ascii_uppercase) {
            return Err(HttpError::InvalidHeaderName);
        }
        Ok(Self(Bytes::from_static(bytes)))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn eq_ignore_ascii_case(&self, other: &str) -> bool {
        self.0.eq_ignore_ascii_case(other.as_bytes())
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

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct HeaderValue(Bytes);

impl HeaderValue {
    pub(crate) fn from_bytes_trusted(bytes: Bytes) -> Self {
        Self(bytes)
    }

    pub(crate) fn from_static_trusted(raw: &'static str) -> Self {
        Self(Bytes::from_static(raw.as_bytes()))
    }

    #[inline]
    pub fn parse(raw: &[u8]) -> Result<Self, HttpError> {
        if !is_valid_header_value(raw) {
            return Err(HttpError::InvalidHeaderValue);
        }
        Ok(Self(Bytes::copy_from_slice(raw)))
    }

    pub fn from_static(raw: &'static str) -> Result<Self, HttpError> {
        let bytes = raw.as_bytes();
        if !is_valid_header_value(bytes) {
            return Err(HttpError::InvalidHeaderValue);
        }
        Ok(Self(Bytes::from_static(bytes)))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn to_str(&self) -> Result<&str, HttpError> {
        std::str::from_utf8(&self.0).map_err(|_| HttpError::InvalidHeaderValue)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn eq_ignore_ascii_case(&self, other: &[u8]) -> bool {
        self.0.eq_ignore_ascii_case(other)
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
        write!(formatter, "{:?}", String::from_utf8_lossy(&self.0))
    }
}
