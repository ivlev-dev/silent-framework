use std::fmt;
use std::str::FromStr;

use crate::error::{DavError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DavMethod {
    PropFind,
    PropPatch,
    MkCol,
    Copy,
    Move,
    Lock,
    Unlock,
    Delete,
    Get,
    Put,
    Head,
    Options,
}

impl DavMethod {
    pub const ALL: [Self; 12] = [
        Self::PropFind,
        Self::PropPatch,
        Self::MkCol,
        Self::Copy,
        Self::Move,
        Self::Lock,
        Self::Unlock,
        Self::Delete,
        Self::Get,
        Self::Put,
        Self::Head,
        Self::Options,
    ];

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "PROPFIND" => Ok(Self::PropFind),
            "PROPPATCH" => Ok(Self::PropPatch),
            "MKCOL" => Ok(Self::MkCol),
            "COPY" => Ok(Self::Copy),
            "MOVE" => Ok(Self::Move),
            "LOCK" => Ok(Self::Lock),
            "UNLOCK" => Ok(Self::Unlock),
            "DELETE" => Ok(Self::Delete),
            "GET" => Ok(Self::Get),
            "PUT" => Ok(Self::Put),
            "HEAD" => Ok(Self::Head),
            "OPTIONS" => Ok(Self::Options),
            _ => Err(DavError::UnknownMethod),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PropFind => "PROPFIND",
            Self::PropPatch => "PROPPATCH",
            Self::MkCol => "MKCOL",
            Self::Copy => "COPY",
            Self::Move => "MOVE",
            Self::Lock => "LOCK",
            Self::Unlock => "UNLOCK",
            Self::Delete => "DELETE",
            Self::Get => "GET",
            Self::Put => "PUT",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
        }
    }

    pub const fn is_dav(self) -> bool {
        matches!(
            self,
            Self::PropFind
                | Self::PropPatch
                | Self::MkCol
                | Self::Copy
                | Self::Move
                | Self::Lock
                | Self::Unlock
        )
    }

    pub const fn has_request_body(self) -> bool {
        matches!(
            self,
            Self::PropFind | Self::PropPatch | Self::Lock | Self::Put
        )
    }

    pub const fn has_response_body(self) -> bool {
        !matches!(self, Self::Head)
    }
}

impl FromStr for DavMethod {
    type Err = DavError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl fmt::Display for DavMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
