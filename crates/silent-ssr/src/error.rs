use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    ByteLimitExceeded { limit: usize, written: usize },
    DepthLimitExceeded { limit: usize },
    NodeLimitExceeded { limit: usize },
    DuplicateKey { key: String },
    InvalidTagName { tag: String },
    InvalidAttributeName { name: String },
    WriteFailed,
}

impl fmt::Display for RenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ByteLimitExceeded { limit, written } => {
                write!(
                    formatter,
                    "render output exceeded {limit} bytes (written: {written})"
                )
            }
            Self::DepthLimitExceeded { limit } => {
                write!(formatter, "render depth exceeded limit {limit}")
            }
            Self::NodeLimitExceeded { limit } => {
                write!(formatter, "render node count exceeded limit {limit}")
            }
            Self::DuplicateKey { key } => {
                write!(formatter, "duplicate key in keyed render: {key}")
            }
            Self::InvalidTagName { tag } => {
                write!(formatter, "invalid tag name: {tag}")
            }
            Self::InvalidAttributeName { name } => {
                write!(formatter, "invalid attribute name: {name}")
            }
            Self::WriteFailed => formatter.write_str("failed to write rendered output"),
        }
    }
}

impl std::error::Error for RenderError {}

impl From<fmt::Error> for RenderError {
    fn from(_: fmt::Error) -> Self {
        Self::WriteFailed
    }
}
