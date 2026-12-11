use core::fmt;

use crate::h2::frame::error_code;
use crate::h2::stream::StreamState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum H2Error {
    Incomplete,
    InvalidPreface,
    AlreadyStarted,
    Failed,
    InvalidLimits,
    FrameTooLarge {
        length: u32,
        max: u32,
    },
    InvalidFrameSize {
        frame_type: u8,
        expected: &'static str,
        actual: usize,
    },
    InvalidStreamId {
        stream_id: u32,
    },
    StreamIdZero,
    InvalidPadding,
    InvalidWeight {
        weight: u16,
    },
    SelfDependency {
        stream_id: u32,
    },
    InvalidSettingsLength {
        length: usize,
    },
    InvalidSetting {
        id: u16,
        value: u32,
    },
    SettingsAckWithPayload {
        length: usize,
    },
    MissingSettings,
    UnexpectedFrame {
        expected: &'static str,
        actual: &'static str,
    },
    InvalidStreamState {
        stream_id: u32,
        state: StreamState,
        frame: &'static str,
    },
    UnknownStream {
        stream_id: u32,
    },
    TooManyStreams {
        limit: u32,
    },
    HeaderBlockTooLarge {
        size: usize,
        max: usize,
    },
    TooManyContinuations {
        limit: usize,
    },
    FlowControlExceeded {
        stream_id: Option<u32>,
        window: i64,
        size: usize,
    },
    WindowOverflow {
        stream_id: Option<u32>,
        window: i64,
    },
    InvalidWindowUpdate {
        increment: u32,
    },
    ZeroWindowUpdate,
    PushPromiseUnsupported,
    GoAwayReceived,
    BufferLimit {
        limit: usize,
    },
}

impl H2Error {
    pub fn code(&self) -> u32 {
        match self {
            Self::FrameTooLarge { .. }
            | Self::InvalidFrameSize { .. }
            | Self::InvalidSettingsLength { .. }
            | Self::SettingsAckWithPayload { .. } => error_code::FRAME_SIZE_ERROR,
            Self::InvalidSetting { id, .. }
                if *id == crate::h2::settings::setting_id::INITIAL_WINDOW_SIZE =>
            {
                error_code::FLOW_CONTROL_ERROR
            }
            Self::InvalidSetting { .. } => error_code::PROTOCOL_ERROR,
            Self::FlowControlExceeded { .. } | Self::WindowOverflow { .. } => {
                error_code::FLOW_CONTROL_ERROR
            }
            Self::TooManyStreams { .. } => error_code::REFUSED_STREAM,
            Self::HeaderBlockTooLarge { .. }
            | Self::TooManyContinuations { .. }
            | Self::BufferLimit { .. } => error_code::ENHANCE_YOUR_CALM,
            Self::Failed => error_code::INTERNAL_ERROR,
            _ => error_code::PROTOCOL_ERROR,
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete input",
            Self::InvalidPreface => "invalid connection preface",
            Self::AlreadyStarted => "connection has already started",
            Self::Failed => "connection is in a failed state",
            Self::InvalidLimits => "invalid http/2 limits",
            Self::FrameTooLarge { .. } => "frame exceeds maximum size",
            Self::InvalidFrameSize { .. } => "frame payload has an invalid size",
            Self::InvalidStreamId { .. } => "invalid stream identifier",
            Self::StreamIdZero => "stream identifier must not be zero",
            Self::InvalidPadding => "invalid frame padding",
            Self::InvalidWeight { .. } => "priority weight is out of range",
            Self::SelfDependency { .. } => "stream cannot depend on itself",
            Self::InvalidSettingsLength { .. } => {
                "settings payload length is not a multiple of six"
            }
            Self::InvalidSetting { .. } => "invalid settings value",
            Self::SettingsAckWithPayload { .. } => "settings acknowledgement carries a payload",
            Self::MissingSettings => "first frame must be a settings frame",
            Self::UnexpectedFrame { .. } => "unexpected frame type",
            Self::InvalidStreamState { .. } => "frame is not allowed in the current stream state",
            Self::UnknownStream { .. } => "frame references an unknown stream",
            Self::TooManyStreams { .. } => "concurrent stream limit exceeded",
            Self::HeaderBlockTooLarge { .. } => "header block exceeds limit",
            Self::TooManyContinuations { .. } => "too many continuation frames",
            Self::FlowControlExceeded { .. } => "flow-control window exceeded",
            Self::WindowOverflow { .. } => "flow-control window overflow",
            Self::InvalidWindowUpdate { .. } => "invalid window update increment",
            Self::ZeroWindowUpdate => "window update increment is zero",
            Self::PushPromiseUnsupported => "push promises are not supported",
            Self::GoAwayReceived => "connection is draining after goaway",
            Self::BufferLimit { .. } => "input buffer limit exceeded",
        }
    }
}

impl fmt::Display for H2Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge { length, max } => {
                write!(formatter, "{}: {length} > {max}", self.message())
            }
            Self::InvalidFrameSize {
                frame_type,
                expected,
                actual,
            } => write!(
                formatter,
                "{}: type {frame_type}, expected {expected}, got {actual}",
                self.message()
            ),
            Self::InvalidStreamId { stream_id } => {
                write!(formatter, "{}: {stream_id}", self.message())
            }
            Self::InvalidWeight { weight } => {
                write!(formatter, "{}: {weight}", self.message())
            }
            Self::SelfDependency { stream_id } => {
                write!(formatter, "{}: {stream_id}", self.message())
            }
            Self::InvalidSettingsLength { length } => {
                write!(formatter, "{}: {length}", self.message())
            }
            Self::InvalidSetting { id, value } => {
                write!(formatter, "{}: id {id}, value {value}", self.message())
            }
            Self::SettingsAckWithPayload { length } => {
                write!(formatter, "{}: {length}", self.message())
            }
            Self::UnexpectedFrame { expected, actual } => {
                write!(
                    formatter,
                    "{}: expected {expected}, got {actual}",
                    self.message()
                )
            }
            Self::InvalidStreamState {
                stream_id,
                state,
                frame,
            } => write!(
                formatter,
                "{}: {frame} on stream {stream_id} in state {state}",
                self.message()
            ),
            Self::UnknownStream { stream_id } => {
                write!(formatter, "{}: {stream_id}", self.message())
            }
            Self::TooManyStreams { limit } => {
                write!(formatter, "{}: {limit}", self.message())
            }
            Self::HeaderBlockTooLarge { size, max } => {
                write!(formatter, "{}: {size} > {max}", self.message())
            }
            Self::TooManyContinuations { limit } => {
                write!(formatter, "{}: {limit}", self.message())
            }
            Self::FlowControlExceeded {
                stream_id,
                window,
                size,
            } => write!(
                formatter,
                "{}: stream {:?}, window {window}, requested {size}",
                self.message(),
                stream_id
            ),
            Self::WindowOverflow { stream_id, window } => {
                write!(
                    formatter,
                    "{}: stream {:?}, window {window}",
                    self.message(),
                    stream_id
                )
            }
            Self::InvalidWindowUpdate { increment } => {
                write!(formatter, "{}: {increment}", self.message())
            }
            Self::BufferLimit { limit } => {
                write!(formatter, "{}: {limit}", self.message())
            }
            _ => formatter.write_str(self.message()),
        }
    }
}

impl std::error::Error for H2Error {}

pub type H2Result<T> = core::result::Result<T, H2Error>;
