use std::fmt;
use std::str::FromStr;

use crate::error::{DavError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Depth {
    Zero,
    One,
    Infinity,
}

impl Depth {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim() {
            "0" => Ok(Self::Zero),
            "1" => Ok(Self::One),
            value if value.eq_ignore_ascii_case("infinity") => Ok(Self::Infinity),
            _ => Err(DavError::InvalidDepth),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
            Self::Infinity => "infinity",
        }
    }

    pub const fn is_infinity(self) -> bool {
        matches!(self, Self::Infinity)
    }
}

impl FromStr for Depth {
    type Err = DavError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl fmt::Display for Depth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
