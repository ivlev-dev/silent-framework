use std::error::Error;
use std::fmt;

use crate::broker::BrokerError;
use crate::outbox::OutboxError;
use crate::scheduler::SchedulerError;

/// Errors produced by the event bus and its handlers.
///
/// [`EventError::Aggregate`] is used by the bus to report every handler that
/// failed for one publication. [`EventError::Handlers`] stays available for
/// handlers that aggregate their own failures before returning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventError {
    Handler(String),
    Handlers(Vec<EventError>),
    Panicked {
        event: &'static str,
    },
    TooManySubscribers {
        limit: usize,
    },
    Aggregate {
        event_id: u64,
        event: &'static str,
        failures: Vec<EventError>,
    },
    Outbox {
        message: String,
    },
    Scheduler {
        message: String,
    },
    Broker {
        message: String,
    },
}

impl EventError {
    pub fn handler(message: impl Into<String>) -> Self {
        Self::Handler(message.into())
    }

    pub fn panicked(event: &'static str) -> Self {
        Self::Panicked { event }
    }

    pub fn too_many_subscribers(limit: usize) -> Self {
        Self::TooManySubscribers { limit }
    }

    pub fn outbox(error: &OutboxError) -> Self {
        Self::Outbox {
            message: error.to_string(),
        }
    }

    pub fn scheduler(message: impl Into<String>) -> Self {
        Self::Scheduler {
            message: message.into(),
        }
    }

    pub fn broker(message: impl Into<String>) -> Self {
        Self::Broker {
            message: message.into(),
        }
    }

    /// Identifier of the publication that produced this error, when known.
    pub fn event_id(&self) -> Option<u64> {
        match self {
            Self::Aggregate { event_id, .. } => Some(*event_id),
            _ => None,
        }
    }
}

impl fmt::Display for EventError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Handler(message) => write!(formatter, "event handler failed: {message}"),
            Self::Handlers(errors) => {
                write!(formatter, "{} event handler(s) failed", errors.len())?;
                write_failures(formatter, errors)
            }
            Self::Panicked { event } => {
                write!(formatter, "event handler panicked while handling {event}")
            }
            Self::TooManySubscribers { limit } => {
                write!(formatter, "subscriber limit of {limit} reached")
            }
            Self::Aggregate {
                event_id,
                event,
                failures,
            } => {
                write!(
                    formatter,
                    "{} handler(s) failed for event {event} ({event_id})",
                    failures.len()
                )?;
                write_failures(formatter, failures)
            }
            Self::Outbox { message } => write!(formatter, "outbox failure: {message}"),
            Self::Scheduler { message } => write!(formatter, "scheduler failure: {message}"),
            Self::Broker { message } => write!(formatter, "broker failure: {message}"),
        }
    }
}

fn write_failures(formatter: &mut fmt::Formatter<'_>, failures: &[EventError]) -> fmt::Result {
    for (index, failure) in failures.iter().enumerate() {
        let separator = if index == 0 { ": " } else { "; " };
        write!(formatter, "{separator}{failure}")?;
    }
    Ok(())
}

impl Error for EventError {}

impl From<OutboxError> for EventError {
    fn from(error: OutboxError) -> Self {
        Self::outbox(&error)
    }
}

impl From<SchedulerError> for EventError {
    fn from(error: SchedulerError) -> Self {
        Self::scheduler(error.to_string())
    }
}

impl From<BrokerError> for EventError {
    fn from(error: BrokerError) -> Self {
        Self::broker(error.to_string())
    }
}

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
