use crate::error::HttpError;
use crate::header::{HeaderName, HeaderValue};
use crate::limits::Limits;
use crate::util::{is_ows, trim_ows};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: HeaderName,
    value: HeaderValue,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers {
    entries: smallvec::SmallVec<[Entry; 4]>,
    total_bytes: usize,
}

impl Headers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: smallvec::SmallVec::with_capacity(capacity),
            total_bytes: 0,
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
        self.entries
            .iter()
            .filter(|entry| entry.name.eq_ignore_ascii_case(name))
            .count()
    }

    pub fn contains_str(&self, name: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case(name))
    }

    pub fn has_token(&self, name: &str, token: &[u8]) -> bool {
        self.get_all_str(name).any(|value| {
            value
                .as_bytes()
                .split(|&byte| byte == b',')
                .any(|part| trim_ows(part).eq_ignore_ascii_case(token))
        })
    }

    pub fn append(&mut self, name: HeaderName, value: HeaderValue) {
        self.total_bytes += name.len() + value.len();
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
        let name = HeaderName::from_static(name)?;
        let value = HeaderValue::from_static(value)?;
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
        self.entries
            .retain(|entry| entry.name.as_bytes() != name.as_bytes());
        self.recompute_total();
    }

    pub fn remove_str(&mut self, name: &str) {
        self.entries
            .retain(|entry| !entry.name.eq_ignore_ascii_case(name));
        self.recompute_total();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    fn recompute_total(&mut self) {
        self.total_bytes = self
            .entries
            .iter()
            .map(|entry| entry.name.len() + entry.value.len())
            .sum();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldMode {
    Request,
    Trailer,
}

pub(crate) fn parse_header_lines(
    lines: &[&[u8]],
    limits: &Limits,
    mode: FieldMode,
) -> Result<Headers, HttpError> {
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
        if mode == FieldMode::Trailer && is_forbidden_trailer(name.as_bytes()) {
            return Err(HttpError::ForbiddenTrailer);
        }
        if headers.len() >= limits.max_header_count {
            return Err(HttpError::TooManyHeaders);
        }
        bytes = bytes.saturating_add(line.len() + 2);
        let max_bytes = if mode == FieldMode::Trailer {
            limits.max_trailer_bytes
        } else {
            limits.max_header_bytes
        };
        if bytes > max_bytes {
            return Err(if mode == FieldMode::Trailer {
                HttpError::TrailersTooLarge
            } else {
                HttpError::HeadTooLarge
            });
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
