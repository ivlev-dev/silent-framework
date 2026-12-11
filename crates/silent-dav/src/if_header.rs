use std::fmt;

use crate::error::{DavError, Result};
use crate::limits::Limits;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfHeader {
    pub lists: Vec<IfList>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfList {
    pub resource: Option<ResourceTag>,
    pub conditions: Vec<IfCondition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceTag(String);

impl ResourceTag {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if valid_coded_url(&value) {
            Ok(Self(value))
        } else {
            Err(DavError::InvalidIfHeader)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ResourceTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfCondition {
    pub negated: bool,
    pub item: IfItem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IfItem {
    StateToken(String),
    EntityTag(EntityTag),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityTag {
    pub weak: bool,
    pub value: String,
}

impl EntityTag {
    pub fn new(value: impl Into<String>, weak: bool) -> Result<Self> {
        let value = value.into();
        if value.contains(['"', '\r', '\n', '\0']) {
            return Err(DavError::InvalidEntityTag);
        }
        Ok(Self { weak, value })
    }
}

impl IfHeader {
    pub fn parse(value: &str, limits: Limits) -> Result<Self> {
        parse_if_header(value, limits)
    }
}

pub fn parse_if_header(value: &str, limits: Limits) -> Result<IfHeader> {
    if value.len() > limits.max_header_bytes {
        return Err(DavError::HeaderTooLarge);
    }
    Parser {
        bytes: value.as_bytes(),
        pos: 0,
        limits,
        total: 0,
    }
    .parse()
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    limits: Limits,
    total: usize,
}

impl Parser<'_> {
    fn parse(mut self) -> Result<IfHeader> {
        let mut lists = Vec::new();
        let mut tagged: Option<bool> = None;
        loop {
            self.skip_ws();
            if self.eof() {
                break;
            }
            let resource = if self.peek() == Some(b'<') {
                if tagged == Some(false) {
                    return Err(DavError::MixedIfLists);
                }
                tagged = Some(true);
                Some(ResourceTag(self.parse_angle()?))
            } else {
                if tagged == Some(true) {
                    return Err(DavError::MixedIfLists);
                }
                tagged = Some(false);
                None
            };

            let mut count = 0usize;
            loop {
                self.skip_ws();
                if self.peek() != Some(b'(') {
                    break;
                }
                let conditions = self.parse_list()?;
                lists.push(IfList {
                    resource: resource.clone(),
                    conditions,
                });
                count += 1;
            }
            if count == 0 {
                return Err(DavError::InvalidIfHeader);
            }
        }
        if lists.is_empty() {
            return Err(DavError::InvalidIfHeader);
        }
        Ok(IfHeader { lists })
    }

    fn parse_list(&mut self) -> Result<Vec<IfCondition>> {
        if self.peek() != Some(b'(') {
            return Err(DavError::InvalidIfHeader);
        }
        self.pos += 1;

        let mut conditions = Vec::new();
        loop {
            self.skip_ws();
            if self.eof() {
                return Err(DavError::InvalidIfHeader);
            }
            if self.peek() == Some(b')') {
                self.pos += 1;
                break;
            }
            let negated = self.try_not();
            self.skip_ws();
            let item = match self.peek() {
                Some(b'<') => IfItem::StateToken(self.parse_angle()?),
                Some(b'[') => IfItem::EntityTag(self.parse_entity_tag()?),
                _ => return Err(DavError::InvalidIfHeader),
            };
            if self.total >= self.limits.max_if_conditions {
                return Err(DavError::TooManyConditions);
            }
            self.total += 1;
            conditions.push(IfCondition { negated, item });
        }
        if conditions.is_empty() {
            return Err(DavError::EmptyConditionList);
        }
        Ok(conditions)
    }

    fn try_not(&mut self) -> bool {
        let rest = self.bytes.get(self.pos..).unwrap_or(&[]);
        if rest.len() < 3
            || !rest
                .get(..3)
                .is_some_and(|word| word.eq_ignore_ascii_case(b"Not"))
        {
            return false;
        }
        match rest.get(3) {
            None | Some(b' ') | Some(b'\t') => {
                self.pos += 3;
                true
            }
            Some(_) => false,
        }
    }

    fn parse_angle(&mut self) -> Result<String> {
        if self.peek() != Some(b'<') {
            return Err(DavError::InvalidIfHeader);
        }
        self.pos += 1;
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if byte == b'>' {
                let value = self.decode(start, self.pos)?;
                self.pos += 1;
                if !valid_coded_url(&value) {
                    return Err(DavError::InvalidIfHeader);
                }
                return Ok(value);
            }
            if byte == b'<' {
                return Err(DavError::InvalidIfHeader);
            }
            self.pos += 1;
        }
        Err(DavError::InvalidIfHeader)
    }

    fn parse_entity_tag(&mut self) -> Result<EntityTag> {
        if self.peek() != Some(b'[') {
            return Err(DavError::InvalidIfHeader);
        }
        self.pos += 1;
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if byte == b']' {
                let raw = self.decode(start, self.pos)?;
                self.pos += 1;
                return parse_etag_value(raw.trim());
            }
            self.pos += 1;
        }
        Err(DavError::InvalidEntityTag)
    }

    fn decode(&self, start: usize, end: usize) -> Result<String> {
        let bytes = self
            .bytes
            .get(start..end)
            .ok_or(DavError::InvalidIfHeader)?;
        std::str::from_utf8(bytes)
            .map(str::to_string)
            .map_err(|_| DavError::InvalidIfHeader)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }
}

fn parse_etag_value(raw: &str) -> Result<EntityTag> {
    let (weak, quoted) = match raw.strip_prefix("W/") {
        Some(rest) => (true, rest),
        None => (false, raw),
    };
    if quoted.len() < 2 || !quoted.starts_with('"') || !quoted.ends_with('"') {
        return Err(DavError::InvalidEntityTag);
    }
    let value = &quoted[1..quoted.len() - 1];
    if value.chars().any(|ch| ch.is_control() || ch == '"') {
        return Err(DavError::InvalidEntityTag);
    }
    Ok(EntityTag {
        weak,
        value: value.to_string(),
    })
}

fn valid_coded_url(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '<' | '>'))
}
