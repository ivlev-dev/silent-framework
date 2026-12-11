use std::fmt;
use std::str::FromStr;

use crate::error::{DavError, Result};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DavPath(String);

impl DavPath {
    pub fn root() -> Self {
        Self(String::from("/"))
    }

    pub fn parse(input: &str) -> Result<Self> {
        if !input.starts_with('/') || input.contains('\\') {
            return Err(DavError::InvalidPath);
        }
        if input.chars().any(char::is_control) {
            return Err(DavError::InvalidPath);
        }
        if input == "/" {
            return Ok(Self::root());
        }
        if input.ends_with('/') {
            return Err(DavError::InvalidPath);
        }
        let mut normalized = String::with_capacity(input.len());
        for segment in input.split('/').skip(1) {
            if segment.is_empty() || !valid_segment(segment) {
                return Err(DavError::InvalidPath);
            }
            normalized.push('/');
            normalized.push_str(segment);
        }
        Ok(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_root(&self) -> bool {
        self.0 == "/"
    }

    pub fn depth(&self) -> usize {
        self.0.matches('/').count()
    }

    pub fn name(&self) -> Option<&str> {
        if self.is_root() {
            return None;
        }
        self.0.rsplit('/').next()
    }

    pub fn parent(&self) -> Option<Self> {
        if self.is_root() {
            return None;
        }
        let index = self.0.rfind('/')?;
        if index == 0 {
            return Some(Self::root());
        }
        self.0.get(..index).map(|value| Self(value.to_string()))
    }

    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/').filter(|segment| !segment.is_empty())
    }

    pub fn is_ancestor_of(&self, other: &Self) -> bool {
        if self == other {
            return false;
        }
        if self.is_root() {
            return true;
        }
        other.0.len() > self.0.len()
            && other.0.starts_with(&self.0)
            && other.0.as_bytes().get(self.0.len()) == Some(&b'/')
    }

    pub fn is_descendant_of(&self, other: &Self) -> bool {
        other.is_ancestor_of(self)
    }

    pub fn covers(&self, other: &Self) -> bool {
        self == other || self.is_ancestor_of(other)
    }

    pub fn join(&self, segment: &str) -> Result<Self> {
        if segment.is_empty() || segment.contains('/') {
            return Err(DavError::InvalidPath);
        }
        let mut value = String::from(self.as_str());
        if !self.is_root() {
            value.push('/');
        }
        value.push_str(segment);
        Self::parse(&value)
    }
}

impl fmt::Display for DavPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for DavPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for DavPath {
    type Err = DavError;

    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl TryFrom<&str> for DavPath {
    type Error = DavError;

    fn try_from(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

fn valid_segment(segment: &str) -> bool {
    if segment == "." || segment == ".." {
        return false;
    }
    match decode_segment(segment) {
        Some(decoded) => {
            decoded != "."
                && decoded != ".."
                && !decoded
                    .chars()
                    .any(|ch| ch == '/' || ch == '\\' || ch.is_control())
        }
        None => true,
    }
}

fn decode_segment(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes.get(index).copied()?;
        if byte == b'%' {
            let high = hex_digit(*bytes.get(index + 1)?)?;
            let low = hex_digit(*bytes.get(index + 2)?)?;
            decoded.push(high * 16 + low);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_digit(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}
