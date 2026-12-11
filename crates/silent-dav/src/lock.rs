use std::fmt;

use crate::depth::Depth;
use crate::error::{DavError, Result};
use crate::limits::Limits;
use crate::xml::{self, Event, Reader, StartTag};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockScope {
    Exclusive,
    Shared,
}

impl LockScope {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim() {
            "exclusive" => Ok(Self::Exclusive),
            "shared" => Ok(Self::Shared),
            _ => Err(DavError::InvalidLockScope),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exclusive => "exclusive",
            Self::Shared => "shared",
        }
    }
}

impl fmt::Display for LockScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockType {
    Write,
}

impl LockType {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim() {
            "write" => Ok(Self::Write),
            _ => Err(DavError::InvalidLockType),
        }
    }

    pub const fn as_str(self) -> &'static str {
        "write"
    }
}

impl fmt::Display for LockType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockInfo {
    pub scope: LockScope,
    pub lock_type: LockType,
    pub owner: Option<String>,
    pub depth: Option<Depth>,
}

impl LockInfo {
    pub fn parse(input: &[u8], limits: Limits) -> Result<Self> {
        parse_lockinfo(input, limits)
    }
}

pub fn parse_lockinfo(input: &[u8], limits: Limits) -> Result<LockInfo> {
    let (mut reader, root) = xml::parse_root(input, limits, "lockinfo")?;
    if root.empty {
        return Err(DavError::MissingLockScope);
    }

    let mut scope: Option<LockScope> = None;
    let mut lock_type: Option<LockType> = None;
    let mut owner: Option<String> = None;
    let mut depth: Option<Depth> = None;

    loop {
        match reader.next()? {
            Event::End { .. } => break,
            Event::Start(tag) => {
                if !tag.name.is_dav() {
                    return Err(DavError::UnknownPropertyStructure);
                }
                match tag.name.local() {
                    "lockscope" => {
                        if scope.is_some() {
                            return Err(DavError::DuplicateLockElement);
                        }
                        scope = Some(parse_lockscope(&mut reader, &tag)?);
                    }
                    "locktype" => {
                        if lock_type.is_some() {
                            return Err(DavError::DuplicateLockElement);
                        }
                        lock_type = Some(parse_locktype(&mut reader, &tag)?);
                    }
                    "owner" => {
                        if owner.is_some() {
                            return Err(DavError::DuplicateLockElement);
                        }
                        let value = reader.read_raw(&tag)?;
                        owner = if value.trim().is_empty() {
                            None
                        } else {
                            Some(value)
                        };
                    }
                    "depth" => {
                        if depth.is_some() {
                            return Err(DavError::DuplicateLockElement);
                        }
                        if tag.empty {
                            return Err(DavError::InvalidDepth);
                        }
                        depth = Some(Depth::parse(&reader.read_text(&tag)?)?);
                    }
                    _ => return Err(DavError::UnknownPropertyStructure),
                }
            }
            Event::Eof => return Err(DavError::UnexpectedEnd),
        }
    }

    xml::expect_eof(&mut reader)?;

    Ok(LockInfo {
        scope: scope.ok_or(DavError::MissingLockScope)?,
        lock_type: lock_type.ok_or(DavError::MissingLockType)?,
        owner,
        depth,
    })
}

fn parse_lockscope(reader: &mut Reader<'_>, tag: &StartTag) -> Result<LockScope> {
    if tag.empty {
        return Err(DavError::MissingLockScope);
    }
    let scope = match reader.next()? {
        Event::Start(inner) if inner.empty && inner.name.is_dav() => {
            LockScope::parse(inner.name.local())?
        }
        Event::Start(_) | Event::End { .. } | Event::Eof => return Err(DavError::InvalidLockScope),
    };
    match reader.next()? {
        Event::End { .. } => Ok(scope),
        Event::Start(_) | Event::Eof => Err(DavError::InvalidLockScope),
    }
}

fn parse_locktype(reader: &mut Reader<'_>, tag: &StartTag) -> Result<LockType> {
    if tag.empty {
        return Err(DavError::MissingLockType);
    }
    let lock_type = match reader.next()? {
        Event::Start(inner) if inner.empty && inner.name.is_dav() => {
            LockType::parse(inner.name.local())?
        }
        Event::Start(_) | Event::End { .. } | Event::Eof => return Err(DavError::InvalidLockType),
    };
    match reader.next()? {
        Event::End { .. } => Ok(lock_type),
        Event::Start(_) | Event::Eof => Err(DavError::InvalidLockType),
    }
}
