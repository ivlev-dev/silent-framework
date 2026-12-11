use std::error::Error;
use std::fmt;

/// Errors produced by the event bus and its handlers.
///
/// A handler may return any of these variants; [`EventError::Handlers`] is used
/// by the bus to aggregate failures from multiple handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventError {
    Handler(String),
    Handlers(Vec<EventError>),
}

impl EventError {
    pub fn handler(message: impl Into<String>) -> Self {
        Self::Handler(message.into())
    }
}

impl fmt::Display for EventError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Handler(message) => write!(formatter, "event handler failed: {message}"),
            Self::Handlers(errors) => {
                write!(formatter, "{} event handler(s) failed", errors.len())
            }
        }
    }
}

impl Error for EventError {}

impl From<&str> for EventError {
    fn from(message: &str) -> Self {
        Self::Handler(message.to_owned())
    }
}

impl From<String> for EventError {
    fn from(message: String) -> Self {
        Self::Handler(message)
    }
}
