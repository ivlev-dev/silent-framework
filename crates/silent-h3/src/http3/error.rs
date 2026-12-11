use core::fmt;

use crate::Error as QpackError;

pub type Result<T> = core::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Incomplete,
    VarintOverflow,
    FrameTooLarge {
        frame_type: u64,
        size: usize,
        limit: usize,
    },
    HeaderBlockTooLarge {
        size: usize,
        limit: usize,
    },
    ControlBufferTooLarge {
        limit: usize,
    },
    BodyTooLarge {
        limit: usize,
    },
    TooManyStreams {
        limit: usize,
    },
    ReservedFrameType(u64),
    FrameUnexpected {
        frame_type: u64,
        stream_id: Option<u64>,
    },
    InvalidFramePayload {
        frame_type: u64,
    },
    MissingSettings,
    DuplicateSettings,
    ReservedSettingId(u64),
    DuplicateSetting(u64),
    InvalidSettingValue {
        id: u64,
        value: u64,
    },
    GoAwayIncreases {
        previous: u64,
        id: u64,
    },
    MaxPushIdDecreases {
        previous: u64,
        id: u64,
    },
    PushNotAllowed,
    DuplicateCancelPush(u64),
    DuplicateControlStream,
    MissingHeaders,
    DuplicateHeaders,
    HeadersAfterTrailers,
    DataAfterTrailers,
    StreamFinished,
    ClosedCriticalStream,
    UnknownStream(u64),
    Qpack(QpackError),
}

impl From<QpackError> for Error {
    fn from(value: QpackError) -> Self {
        Self::Qpack(value)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => f.write_str("incomplete input"),
            Self::VarintOverflow => f.write_str("varint exceeds the QUIC 62-bit range"),
            Self::FrameTooLarge {
                frame_type,
                size,
                limit,
            } => write!(
                f,
                "frame {frame_type} of {size} bytes exceeds limit {limit}"
            ),
            Self::HeaderBlockTooLarge { size, limit } => {
                write!(f, "header block of {size} bytes exceeds limit {limit}")
            }
            Self::ControlBufferTooLarge { limit } => {
                write!(f, "control stream buffer exceeds limit {limit}")
            }
            Self::BodyTooLarge { limit } => {
                write!(f, "request body exceeds limit {limit}")
            }
            Self::TooManyStreams { limit } => {
                write!(f, "stream count exceeds limit {limit}")
            }
            Self::ReservedFrameType(frame_type) => {
                write!(f, "reserved frame type: {frame_type}")
            }
            Self::FrameUnexpected {
                frame_type,
                stream_id,
            } => match stream_id {
                Some(stream_id) => {
                    write!(f, "frame {frame_type} is unexpected on stream {stream_id}")
                }
                None => write!(f, "frame {frame_type} is unexpected on this stream"),
            },
            Self::InvalidFramePayload { frame_type } => {
                write!(f, "invalid payload for frame {frame_type}")
            }
            Self::MissingSettings => f.write_str("control stream did not start with SETTINGS"),
            Self::DuplicateSettings => f.write_str("duplicate SETTINGS frame"),
            Self::ReservedSettingId(id) => write!(f, "reserved setting id: {id}"),
            Self::DuplicateSetting(id) => write!(f, "duplicate setting id: {id}"),
            Self::InvalidSettingValue { id, value } => {
                write!(f, "invalid value {value} for setting {id}")
            }
            Self::GoAwayIncreases { previous, id } => {
                write!(f, "GOAWAY id increased from {previous} to {id}")
            }
            Self::MaxPushIdDecreases { previous, id } => {
                write!(f, "MAX_PUSH_ID decreased from {previous} to {id}")
            }
            Self::PushNotAllowed => f.write_str("server push is disabled"),
            Self::DuplicateCancelPush(id) => write!(f, "duplicate CANCEL_PUSH for {id}"),
            Self::DuplicateControlStream => f.write_str("duplicate control stream"),
            Self::MissingHeaders => f.write_str("request stream has no HEADERS"),
            Self::DuplicateHeaders => f.write_str("duplicate HEADERS frame"),
            Self::HeadersAfterTrailers => f.write_str("HEADERS frame after trailers"),
            Self::DataAfterTrailers => f.write_str("DATA frame after trailers"),
            Self::StreamFinished => f.write_str("stream is already finished"),
            Self::ClosedCriticalStream => f.write_str("critical stream was closed"),
            Self::UnknownStream(stream_id) => write!(f, "unknown stream id: {stream_id}"),
            Self::Qpack(error) => write!(f, "qpack error: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Qpack(error) => Some(error),
            _ => None,
        }
    }
}
