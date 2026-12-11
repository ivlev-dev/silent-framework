use std::error::Error;
use std::fmt;

/// Errors returned by repository and transaction operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrmError {
    /// The requested entity does not exist.
    NotFound,
    /// An entity with the same identifier already exists.
    Conflict,
    /// The operation arguments are invalid.
    Invalid(&'static str),
}

impl fmt::Display for OrmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => formatter.write_str("entity not found"),
            Self::Conflict => formatter.write_str("entity already exists"),
            Self::Invalid(message) => write!(formatter, "invalid operation: {message}"),
        }
    }
}

impl Error for OrmError {}
