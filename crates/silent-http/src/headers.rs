use crate::error::HttpError;
use crate::header::{HeaderName, HeaderValue};
use crate::limits::Limits;
use crate::util::{is_ows, trim_ows};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: HeaderName,
    value: HeaderValue,
}

const SPECIAL_HOST: u8 = 1 << 0;
const SPECIAL_CONNECTION: u8 = 1 << 1;
const SPECIAL_CONTENT_LENGTH: u8 = 1 << 2;
const SPECIAL_TRANSFER_ENCODING: u8 = 1 << 3;
const SPECIAL_EXPECT: u8 = 1 << 4;
const SPECIAL_UPGRADE: u8 = 1 << 5;

fn special_bit(name: &[u8]) -> u8 {
    match name.len() {
        4 if name.eq_ignore_ascii_case(b"host") => SPECIAL_HOST,
        6 if name.eq_ignore_ascii_case(b"expect") => SPECIAL_EXPECT,
        7 if name.eq_ignore_ascii_case(b"upgrade") => SPECIAL_UPGRADE,
        10 if name.eq_ignore_ascii_case(b"connection") => SPECIAL_CONNECTION,
        14 if name.eq_ignore_ascii_case(b"content-length") => SPECIAL_CONTENT_LENGTH,
        17 if name.eq_ignore_ascii_case(b"transfer-encoding") => SPECIAL_TRANSFER_ENCODING,
        _ => 0,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers {
    entries: smallvec::SmallVec<[Entry; 4]>,
    total_bytes: usize,
    special: u8,
}

impl Headers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: smallvec::SmallVec::with_capacity(capacity),
            total_bytes: 0,
            special: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn iter(&self) -> impl Iterator<Item = (&HeaderName, &HeaderValue)> + '_ {
        self.entries.iter().map(|entry| (&entry.name, &entry.value))
    }

    pub fn get(&self, name: &HeaderName) -> Option<&HeaderValue> {
        self.entries
            .iter()
            .find(|entry| entry.name.as_bytes() == name.as_bytes())
            .map(|entry| &entry.value)
    }

    pub fn get_str(&self, name: &str) -> Option<&HeaderValue> {
        let bit = special_bit(name.as_bytes());
        if bit != 0 && self.special & bit == 0 {
            return None;
        }
        self.entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
            .map(|entry| &entry.value)
    }

    pub fn get_all<'a>(
        &'a self,
        name: &'a HeaderName,
    ) -> impl Iterator<Item = &'a HeaderValue> + 'a {
        self.entries
            .iter()
            .filter(move |entry| entry.name.as_bytes() == name.as_bytes())
            .map(|entry| &entry.value)
    }

    pub fn get_all_str<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a HeaderValue> + 'a {
        self.entries
            .iter()
            .filter(move |entry| entry.name.eq_ignore_ascii_case(name))
            .map(|entry| &entry.value)
    }

    pub fn count_str(&self, name: &str) -> usize {
        let bit = special_bit(name.as_bytes());
        if bit != 0 && self.special & bit == 0 {
            return 0;
        }
        self.entries
            .iter()
            .filter(|entry| entry.name.eq_ignore_ascii_case(name))
            .count()
    }

    pub fn contains_str(&self, name: &str) -> bool {
        let bit = special_bit(name.as_bytes());
        if bit != 0 && self.special & bit == 0 {
            return false;
        }
        self.entries
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case(name))
    }

    pub(crate) fn has_connection_token(&self, token: &[u8]) -> bool {
        if self.special & SPECIAL_CONNECTION == 0 {
            return false;
        }
        self.entries
            .iter()
            .filter(|entry| entry.name.as_bytes().eq_ignore_ascii_case(b"connection"))
            .any(|entry| {
                entry
                    .value
                    .as_bytes()
                    .split(|&byte| byte == b',')
                    .any(|part| trim_ows(part).eq_ignore_ascii_case(token))
            })
    }

    pub(crate) fn has_expect_continue(&self) -> bool {
        if self.special & SPECIAL_EXPECT == 0 {
            return false;
        }
        self.entries
            .iter()
            .filter(|entry| entry.name.as_bytes().eq_ignore_ascii_case(b"expect"))
            .any(|entry| {
                entry
                    .value
                    .as_bytes()
                    .split(|&byte| byte == b',')
                    .any(|part| trim_ows(part).eq_ignore_ascii_case(b"100-continue"))
            })
    }

    pub(crate) fn has_upgrade_header(&self) -> bool {
        self.special & SPECIAL_UPGRADE != 0
    }

    pub(crate) fn connection_flags(&self) -> (bool, bool) {
        let mut upgrade = false;
        let mut close = false;
        if self.special & SPECIAL_CONNECTION == 0 {
            return (upgrade, close);
        }
        for entry in &self.entries {
            if !entry.name.as_bytes().eq_ignore_ascii_case(b"connection") {
                continue;
            }
            for token in entry.value.as_bytes().split(|&byte| byte == b',') {
                let token = trim_ows(token);
                if token.eq_ignore_ascii_case(b"upgrade") {
                    upgrade = true;
                }
                if token.eq_ignore_ascii_case(b"close") {
                    close = true;
                }
            }
        }
        (upgrade, close)
    }

    pub(crate) fn remove_framing(&mut self, drop_connection: bool) {
        let mut mask = SPECIAL_CONTENT_LENGTH | SPECIAL_TRANSFER_ENCODING;
        if drop_connection {
            mask |= SPECIAL_CONNECTION;
        }
        if self.special & mask == 0 {
            return;
        }
        self.entries.retain(|entry| {
            !entry
                .name
                .as_bytes()
                .eq_ignore_ascii_case(b"content-length")
                && !entry
                    .name
                    .as_bytes()
                    .eq_ignore_ascii_case(b"transfer-encoding")
                && (!drop_connection || !entry.name.as_bytes().eq_ignore_ascii_case(b"connection"))
        });
        self.recompute();
    }

    pub fn has_token(&self, name: &str, token: &[u8]) -> bool {
        let bit = special_bit(name.as_bytes());
        if bit != 0 && self.special & bit == 0 {
            return false;
        }
        self.get_all_str(name).any(|value| {
            value
                .as_bytes()
                .split(|&byte| byte == b',')
                .any(|part| trim_ows(part).eq_ignore_ascii_case(token))
        })
    }

    pub fn append(&mut self, name: HeaderName, value: HeaderValue) {
        self.total_bytes += name.len() + value.len();
        self.special |= special_bit(name.as_bytes());
        self.entries.push(Entry { name, value });
    }

    pub fn append_str(&mut self, name: &str, value: &str) -> Result<(), HttpError> {
        let name = HeaderName::parse(name.as_bytes())?;
        let value = HeaderValue::parse(value.as_bytes())?;
        self.append(name, value);
        Ok(())
    }

    pub fn append_static(
        &mut self,
        name: &'static str,
        value: &'static str,
    ) -> Result<(), HttpError> {
        let name = HeaderName::from_static_trusted(name);
        let value = HeaderValue::from_static_trusted(value);
        self.append(name, value);
        Ok(())
    }

    pub fn insert(&mut self, name: HeaderName, value: HeaderValue) {
        self.remove(&name);
        self.append(name, value);
    }

    pub fn insert_str(&mut self, name: &str, value: &str) -> Result<(), HttpError> {
        let name = HeaderName::parse(name.as_bytes())?;
        let value = HeaderValue::parse(value.as_bytes())?;
        self.insert(name, value);
        Ok(())
    }

    pub fn remove(&mut self, name: &HeaderName) {
        let bit = special_bit(name.as_bytes());
        if bit != 0 && self.special & bit == 0 {
            return;
        }
        self.entries
            .retain(|entry| entry.name.as_bytes() != name.as_bytes());
        self.recompute();
    }

    pub fn remove_str(&mut self, name: &str) {
        let bit = special_bit(name.as_bytes());
        if bit != 0 && self.special & bit == 0 {
            return;
        }
        self.entries
            .retain(|entry| !entry.name.eq_ignore_ascii_case(name));
        self.recompute();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
        self.special = 0;
    }

    fn recompute(&mut self) {
        let mut total = 0usize;
        let mut special = 0u8;
        for entry in &self.entries {
            total += entry.name.len() + entry.value.len();
            special |= special_bit(entry.name.as_bytes());
        }
        self.total_bytes = total;
        self.special = special;
    }
}

pub(crate) fn parse_trailer_lines(lines: &[&[u8]], limits: &Limits) -> Result<Headers, HttpError> {
    let mut headers = Headers::with_capacity(lines.len());
    let mut bytes = 0usize;
    for line in lines {
        if line.is_empty() {
            return Err(HttpError::InvalidHeader);
        }
        if matches!(line.first(), Some(byte) if is_ows(*byte)) {
            return Err(HttpError::ObsoleteLineFolding);
        }
        let Some(colon) = line.iter().position(|&byte| byte == b':') else {
            return Err(HttpError::InvalidHeader);
        };
        let name_bytes = &line[..colon];
        if name_bytes.iter().copied().any(is_ows) {
            return Err(HttpError::InvalidHeaderName);
        }
        let value_bytes = trim_ows(&line[colon + 1..]);
        let name = HeaderName::parse(name_bytes)?;
        let value = HeaderValue::parse(value_bytes)?;
        if is_forbidden_trailer(name.as_bytes()) {
            return Err(HttpError::ForbiddenTrailer);
        }
        if headers.len() >= limits.max_header_count {
            return Err(HttpError::TooManyHeaders);
        }
        bytes = bytes.saturating_add(line.len() + 2);
        if bytes > limits.max_trailer_bytes {
            return Err(HttpError::TrailersTooLarge);
        }
        headers.append(name, value);
    }
    Ok(headers)
}

pub(crate) fn is_forbidden_trailer(name: &[u8]) -> bool {
    const FORBIDDEN: [&[u8]; 8] = [
        b"content-length",
        b"transfer-encoding",
        b"host",
        b"connection",
        b"trailer",
        b"expect",
        b"upgrade",
        b"content-encoding",
    ];
    FORBIDDEN
        .iter()
        .any(|forbidden| name.eq_ignore_ascii_case(forbidden))
}
