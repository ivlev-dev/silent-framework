use core::fmt;

use crate::Error as QpackError;

pub type Result<T> = core::result::Result<T, Error>;

pub mod application_error {
    pub const H3_NO_ERROR: u64 = 0x0100;
    pub const H3_GENERAL_PROTOCOL_ERROR: u64 = 0x0101;
    pub const H3_INTERNAL_ERROR: u64 = 0x0102;
    pub const H3_STREAM_CREATION_ERROR: u64 = 0x0103;
    pub const H3_CLOSED_CRITICAL_STREAM: u64 = 0x0104;
    pub const H3_FRAME_UNEXPECTED: u64 = 0x0105;
    pub const H3_FRAME_ERROR: u64 = 0x0106;
    pub const H3_EXCESSIVE_LOAD: u64 = 0x0107;
    pub const H3_ID_ERROR: u64 = 0x0108;
    pub const H3_SETTINGS_ERROR: u64 = 0x0109;
    pub const H3_MISSING_SETTINGS: u64 = 0x010a;
    pub const H3_REQUEST_REJECTED: u64 = 0x010b;
    pub const H3_REQUEST_CANCELLED: u64 = 0x010c;
    pub const H3_REQUEST_INCOMPLETE: u64 = 0x010d;
    pub const H3_MESSAGE_ERROR: u64 = 0x010e;
    pub const H3_CONNECT_ERROR: u64 = 0x010f;
    pub const H3_VERSION_FALLBACK: u64 = 0x0110;
    pub const QPACK_DECOMPRESSION_FAILED: u64 = 0x0200;
    pub const QPACK_ENCODER_STREAM_ERROR: u64 = 0x0201;
    pub const QPACK_DECODER_STREAM_ERROR: u64 = 0x0202;
}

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
    PushStreamNotAllowed,
    PushFrameUnexpected,
    DuplicateCancelPush(u64),
    DuplicateControlStream,
    DuplicateEncoderStream,
    DuplicateDecoderStream,
    MissingHeaders,
    DuplicateHeaders,
    HeadersAfterTrailers,
    DataAfterTrailers,
    StreamFinished,
    ClosedCriticalStream,
    UnknownStream(u64),
    Qpack(QpackError),
    QpackDecompression(QpackError),
    QpackEncoderStream(QpackError),
    QpackDecoderStream(QpackError),
}

impl From<QpackError> for Error {
    fn from(value: QpackError) -> Self {
        Self::Qpack(value)
    }
}

impl Error {
    pub const fn application_code(&self) -> u64 {
        use application_error as code;
        match self {
            Self::FrameUnexpected { .. } => code::H3_FRAME_UNEXPECTED,
            Self::ReservedFrameType(_) => code::H3_FRAME_UNEXPECTED,
            Self::DuplicateSettings => code::H3_FRAME_UNEXPECTED,
            Self::InvalidFramePayload { .. } => code::H3_FRAME_ERROR,
            Self::FrameTooLarge { .. }
            | Self::HeaderBlockTooLarge { .. }
            | Self::ControlBufferTooLarge { .. }
            | Self::BodyTooLarge { .. }
            | Self::TooManyStreams { .. } => code::H3_EXCESSIVE_LOAD,
            Self::MissingSettings => code::H3_MISSING_SETTINGS,
            Self::ReservedSettingId(_)
            | Self::DuplicateSetting(_)
            | Self::InvalidSettingValue { .. } => code::H3_SETTINGS_ERROR,
            Self::GoAwayIncreases { .. }
            | Self::MaxPushIdDecreases { .. }
            | Self::PushNotAllowed
            | Self::DuplicateCancelPush(_) => code::H3_ID_ERROR,
            Self::PushStreamNotAllowed
            | Self::DuplicateControlStream
            | Self::DuplicateEncoderStream
            | Self::DuplicateDecoderStream => code::H3_STREAM_CREATION_ERROR,
            Self::ClosedCriticalStream => code::H3_CLOSED_CRITICAL_STREAM,
            Self::PushFrameUnexpected | Self::MissingHeaders => code::H3_FRAME_UNEXPECTED,
            Self::DuplicateHeaders
            | Self::HeadersAfterTrailers
            | Self::DataAfterTrailers
            | Self::StreamFinished
            | Self::Incomplete
            | Self::VarintOverflow
            | Self::UnknownStream(_) => code::H3_MESSAGE_ERROR,
            Self::Qpack(_) => code::QPACK_DECOMPRESSION_FAILED,
            Self::QpackDecompression(_) => code::QPACK_DECOMPRESSION_FAILED,
            Self::QpackEncoderStream(_) => code::QPACK_ENCODER_STREAM_ERROR,
            Self::QpackDecoderStream(_) => code::QPACK_DECODER_STREAM_ERROR,
        }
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
            Self::PushStreamNotAllowed => f.write_str("client opened a push stream"),
            Self::PushFrameUnexpected => f.write_str("push frame on a request stream"),
            Self::DuplicateCancelPush(id) => write!(f, "duplicate CANCEL_PUSH for {id}"),
            Self::DuplicateControlStream => f.write_str("duplicate control stream"),
            Self::DuplicateEncoderStream => f.write_str("duplicate qpack encoder stream"),
            Self::DuplicateDecoderStream => f.write_str("duplicate qpack decoder stream"),
            Self::MissingHeaders => f.write_str("request stream has no HEADERS"),
            Self::DuplicateHeaders => f.write_str("duplicate HEADERS frame"),
            Self::HeadersAfterTrailers => f.write_str("HEADERS frame after trailers"),
            Self::DataAfterTrailers => f.write_str("DATA frame after trailers"),
            Self::StreamFinished => f.write_str("stream is already finished"),
            Self::ClosedCriticalStream => f.write_str("critical stream was closed"),
            Self::UnknownStream(stream_id) => write!(f, "unknown stream id: {stream_id}"),
            Self::Qpack(error) => write!(f, "qpack error: {error}"),
            Self::QpackDecompression(error) => write!(f, "qpack decompression failed: {error}"),
            Self::QpackEncoderStream(error) => write!(f, "qpack encoder stream error: {error}"),
            Self::QpackDecoderStream(error) => write!(f, "qpack decoder stream error: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Qpack(error)
            | Self::QpackDecompression(error)
            | Self::QpackEncoderStream(error)
            | Self::QpackDecoderStream(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_codes_follow_rfc9114() {
        assert_eq!(
            Error::FrameUnexpected {
                frame_type: 0,
                stream_id: None
            }
            .application_code(),
            application_error::H3_FRAME_UNEXPECTED
        );
        assert_eq!(
            Error::MissingSettings.application_code(),
            application_error::H3_MISSING_SETTINGS
        );
        assert_eq!(
            Error::InvalidFramePayload { frame_type: 4 }.application_code(),
            application_error::H3_FRAME_ERROR
        );
        assert_eq!(
            Error::ReservedSettingId(2).application_code(),
            application_error::H3_SETTINGS_ERROR
        );
        assert_eq!(
            Error::DuplicateSetting(64).application_code(),
            application_error::H3_SETTINGS_ERROR
        );
        assert_eq!(
            Error::GoAwayIncreases { previous: 0, id: 4 }.application_code(),
            application_error::H3_ID_ERROR
        );
        assert_eq!(
            Error::MaxPushIdDecreases { previous: 5, id: 3 }.application_code(),
            application_error::H3_ID_ERROR
        );
        assert_eq!(
            Error::PushNotAllowed.application_code(),
            application_error::H3_ID_ERROR
        );
        assert_eq!(
            Error::DuplicateControlStream.application_code(),
            application_error::H3_STREAM_CREATION_ERROR
        );
        assert_eq!(
            Error::DuplicateEncoderStream.application_code(),
            application_error::H3_STREAM_CREATION_ERROR
        );
        assert_eq!(
            Error::DuplicateDecoderStream.application_code(),
            application_error::H3_STREAM_CREATION_ERROR
        );
        assert_eq!(
            Error::PushStreamNotAllowed.application_code(),
            application_error::H3_STREAM_CREATION_ERROR
        );
        assert_eq!(
            Error::ClosedCriticalStream.application_code(),
            application_error::H3_CLOSED_CRITICAL_STREAM
        );
        assert_eq!(
            Error::FrameTooLarge {
                frame_type: 7,
                size: 1,
                limit: 0
            }
            .application_code(),
            application_error::H3_EXCESSIVE_LOAD
        );
        assert_eq!(
            Error::Qpack(crate::Error::ZeroIncrement).application_code(),
            application_error::QPACK_DECOMPRESSION_FAILED
        );
        assert_eq!(
            Error::QpackEncoderStream(crate::Error::ZeroIncrement).application_code(),
            application_error::QPACK_ENCODER_STREAM_ERROR
        );
        assert_eq!(
            Error::QpackDecoderStream(crate::Error::ZeroIncrement).application_code(),
            application_error::QPACK_DECODER_STREAM_ERROR
        );
        assert_eq!(
            Error::PushFrameUnexpected.application_code(),
            application_error::H3_FRAME_UNEXPECTED
        );
        assert_eq!(
            Error::MissingHeaders.application_code(),
            application_error::H3_FRAME_UNEXPECTED
        );
    }
}
