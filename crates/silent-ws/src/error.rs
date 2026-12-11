use std::fmt;
use std::str::Utf8Error;

use crate::handshake::HandshakeResponse;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpStatus {
    SwitchingProtocols,
    BadRequest,
    MethodNotAllowed,
    UpgradeRequired,
}

impl HttpStatus {
    pub const fn code(self) -> u16 {
        match self {
            Self::SwitchingProtocols => 101,
            Self::BadRequest => 400,
            Self::MethodNotAllowed => 405,
            Self::UpgradeRequired => 426,
        }
    }

    pub const fn reason(self) -> &'static str {
        match self {
            Self::SwitchingProtocols => "Switching Protocols",
            Self::BadRequest => "Bad Request",
            Self::MethodNotAllowed => "Method Not Allowed",
            Self::UpgradeRequired => "Upgrade Required",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeRejection {
    pub status: HttpStatus,
    pub detail: &'static str,
}

impl HandshakeRejection {
    pub const fn new(status: HttpStatus, detail: &'static str) -> Self {
        Self { status, detail }
    }

    pub fn response(self) -> HandshakeResponse {
        HandshakeResponse::rejection(self)
    }
}

impl fmt::Display for HandshakeRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "handshake rejected with {} {}: {}",
            self.status.code(),
            self.status.reason(),
            self.detail
        )
    }
}

impl std::error::Error for HandshakeRejection {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    ReservedBits,
    InvalidOpcode(u8),
    FragmentedControlFrame,
    ControlPayloadTooLarge,
    UnexpectedContinuation,
    DataFrameDuringFragmentation,
    UnmaskedClientFrame,
    MaskedServerFrame,
    InvalidFrameLength,
    InvalidCloseFrameLength,
    InvalidCloseFrame,
    InvalidCloseCode(u16),
    InvalidCloseReason,
    InvalidCompressedData,
    CompressionFailed,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReservedBits => formatter.write_str("reserved bits are set"),
            Self::InvalidOpcode(opcode) => write!(formatter, "invalid opcode 0x{opcode:02x}"),
            Self::FragmentedControlFrame => formatter.write_str("control frame is fragmented"),
            Self::ControlPayloadTooLarge => {
                formatter.write_str("control frame payload exceeds 125 bytes")
            }
            Self::UnexpectedContinuation => {
                formatter.write_str("continuation frame without an open message")
            }
            Self::DataFrameDuringFragmentation => {
                formatter.write_str("new data frame while a fragmented message is open")
            }
            Self::UnmaskedClientFrame => formatter.write_str("client frame is not masked"),
            Self::MaskedServerFrame => formatter.write_str("server frame is masked"),
            Self::InvalidFrameLength => formatter.write_str("invalid frame length encoding"),
            Self::InvalidCloseFrameLength => formatter.write_str("invalid close frame length"),
            Self::InvalidCloseFrame => formatter.write_str("invalid close frame"),
            Self::InvalidCloseCode(code) => write!(formatter, "invalid close code {code}"),
            Self::InvalidCloseReason => formatter.write_str("close reason is not valid UTF-8"),
            Self::InvalidCompressedData => {
                formatter.write_str("invalid permessage-deflate compressed data")
            }
            Self::CompressionFailed => formatter.write_str("permessage-deflate compression failed"),
        }
    }
}

impl std::error::Error for ProtocolError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsError {
    Incomplete,
    Closed,
    InvalidConfig(&'static str),
    UnsupportedExtension,
    Protocol(ProtocolError),
    Utf8(Utf8Error),
    FrameTooLarge { limit: usize, actual: u64 },
    MessageTooLarge { limit: usize },
    MaskRequired,
    MaskForbidden,
    Handshake(HandshakeRejection),
}

impl WsError {
    pub fn close_code(&self) -> Option<u16> {
        match self {
            Self::Utf8(_) | Self::Protocol(ProtocolError::InvalidCloseReason) => Some(1007),
            Self::FrameTooLarge { .. } | Self::MessageTooLarge { .. } => Some(1009),
            Self::Protocol(_) => Some(1002),
            _ => None,
        }
    }

    pub fn handshake_response(&self) -> Option<HandshakeResponse> {
        match self {
            Self::Handshake(rejection) => Some(rejection.response()),
            _ => None,
        }
    }
}

impl fmt::Display for WsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => formatter.write_str("incomplete input"),
            Self::Closed => formatter.write_str("websocket is closed"),
            Self::InvalidConfig(detail) => write!(formatter, "invalid configuration: {detail}"),
            Self::UnsupportedExtension => formatter.write_str("unsupported websocket extension"),
            Self::Protocol(error) => write!(formatter, "protocol error: {error}"),
            Self::Utf8(error) => write!(formatter, "invalid UTF-8: {error}"),
            Self::FrameTooLarge { limit, actual } => {
                write!(formatter, "frame is {actual} bytes, limit is {limit}")
            }
            Self::MessageTooLarge { limit } => {
                write!(formatter, "message exceeds the {limit} byte limit")
            }
            Self::MaskRequired => formatter.write_str("client frames must be masked"),
            Self::MaskForbidden => formatter.write_str("server frames must not be masked"),
            Self::Handshake(rejection) => write!(formatter, "{rejection}"),
        }
    }
}

impl std::error::Error for WsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Utf8(error) => Some(error),
            Self::Handshake(rejection) => Some(rejection),
            Self::Protocol(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ProtocolError> for WsError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

impl From<HandshakeRejection> for WsError {
    fn from(rejection: HandshakeRejection) -> Self {
        Self::Handshake(rejection)
    }
}
