use std::fmt;

use crate::error::{ProtocolError, WsError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpCode {
    Continuation,
    Text,
    Binary,
    Close,
    Ping,
    Pong,
}

impl OpCode {
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x0 => Some(Self::Continuation),
            0x1 => Some(Self::Text),
            0x2 => Some(Self::Binary),
            0x8 => Some(Self::Close),
            0x9 => Some(Self::Ping),
            0xA => Some(Self::Pong),
            _ => None,
        }
    }

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Continuation => 0x0,
            Self::Text => 0x1,
            Self::Binary => 0x2,
            Self::Close => 0x8,
            Self::Ping => 0x9,
            Self::Pong => 0xA,
        }
    }

    pub const fn is_control(self) -> bool {
        matches!(self, Self::Close | Self::Ping | Self::Pong)
    }

    pub const fn is_data(self) -> bool {
        matches!(self, Self::Text | Self::Binary)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CloseCode(u16);

impl CloseCode {
    pub const NORMAL: Self = Self(1000);
    pub const GOING_AWAY: Self = Self(1001);
    pub const PROTOCOL_ERROR: Self = Self(1002);
    pub const UNSUPPORTED: Self = Self(1003);
    pub const INVALID_PAYLOAD: Self = Self(1007);
    pub const POLICY_VIOLATION: Self = Self(1008);
    pub const TOO_LARGE: Self = Self(1009);
    pub const EXTENSION_REQUIRED: Self = Self(1010);
    pub const INTERNAL_ERROR: Self = Self(1011);
    pub const SERVICE_RESTART: Self = Self(1012);
    pub const TRY_AGAIN_LATER: Self = Self(1013);
    pub const BAD_GATEWAY: Self = Self(1014);

    pub fn new(code: u16) -> Result<Self, WsError> {
        if Self::is_valid(code) {
            Ok(Self(code))
        } else {
            Err(ProtocolError::InvalidCloseCode(code).into())
        }
    }

    pub const fn is_valid(code: u16) -> bool {
        matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999)
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

impl fmt::Display for CloseCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseFrame {
    pub code: Option<CloseCode>,
    pub reason: String,
}

impl CloseFrame {
    pub fn new(code: Option<CloseCode>, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
        }
    }

    pub fn empty() -> Self {
        Self {
            code: None,
            reason: String::new(),
        }
    }

    pub fn parse(payload: &[u8]) -> Result<Self, WsError> {
        if payload.is_empty() {
            return Ok(Self::empty());
        }
        if payload.len() == 1 {
            return Err(ProtocolError::InvalidCloseFrameLength.into());
        }
        let code_bytes = payload
            .get(..2)
            .and_then(|bytes| <[u8; 2]>::try_from(bytes).ok())
            .ok_or(ProtocolError::InvalidCloseFrameLength)?;
        let code = CloseCode::new(u16::from_be_bytes(code_bytes))?;
        let reason_bytes = payload
            .get(2..)
            .ok_or(ProtocolError::InvalidCloseFrameLength)?;
        let reason = std::str::from_utf8(reason_bytes)
            .map_err(|_| ProtocolError::InvalidCloseReason)?
            .to_owned();
        Ok(Self {
            code: Some(code),
            reason,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, WsError> {
        if self.code.is_none() && !self.reason.is_empty() {
            return Err(ProtocolError::InvalidCloseFrame.into());
        }
        let mut payload = Vec::with_capacity(self.reason.len().saturating_add(2));
        if let Some(code) = self.code {
            payload.extend_from_slice(&code.get().to_be_bytes());
        }
        payload.extend_from_slice(self.reason.as_bytes());
        if payload.len() > 125 {
            return Err(ProtocolError::ControlPayloadTooLarge.into());
        }
        Ok(payload)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: OpCode,
    pub payload: Vec<u8>,
    pub mask: Option<[u8; 4]>,
}

impl Frame {
    pub fn new(opcode: OpCode, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            fin: true,
            opcode,
            payload: payload.into(),
            mask: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub fin: bool,
    pub rsv1: bool,
    pub rsv2: bool,
    pub rsv3: bool,
    pub opcode: OpCode,
    pub masked: bool,
    pub payload_len: u64,
    pub mask: Option<[u8; 4]>,
}

impl FrameHeader {
    pub fn encoded_len(self) -> usize {
        let extended = if self.payload_len < 126 {
            0
        } else if self.payload_len <= u64::from(u16::MAX) {
            2
        } else {
            8
        };
        let mask = if self.masked { 4 } else { 0 };
        2 + extended + mask
    }
}

pub fn parse_header(input: &[u8]) -> Result<(FrameHeader, usize), WsError> {
    let first = *input.first().ok_or(WsError::Incomplete)?;
    let second = *input.get(1).ok_or(WsError::Incomplete)?;

    let fin = first & 0x80 != 0;
    let rsv1 = first & 0x40 != 0;
    let rsv2 = first & 0x20 != 0;
    let rsv3 = first & 0x10 != 0;
    let opcode = OpCode::from_byte(first & 0x0F).ok_or(WsError::Protocol(
        ProtocolError::InvalidOpcode(first & 0x0F),
    ))?;

    let masked = second & 0x80 != 0;
    let length_marker = second & 0x7F;
    let mut offset: usize = 2;

    let payload_len = match length_marker {
        126 => {
            let bytes = input
                .get(offset..offset.saturating_add(2))
                .ok_or(WsError::Incomplete)?;
            let value = u16::from_be_bytes([bytes[0], bytes[1]]);
            if value < 126 {
                return Err(ProtocolError::InvalidFrameLength.into());
            }
            offset = offset.saturating_add(2);
            u64::from(value)
        }
        127 => {
            let bytes = input
                .get(offset..offset.saturating_add(8))
                .ok_or(WsError::Incomplete)?;
            let value = u64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            if value & (1 << 63) != 0 || value <= u64::from(u16::MAX) {
                return Err(ProtocolError::InvalidFrameLength.into());
            }
            offset = offset.saturating_add(8);
            value
        }
        value => u64::from(value),
    };

    let mask = if masked {
        let bytes = input
            .get(offset..offset.saturating_add(4))
            .ok_or(WsError::Incomplete)?;
        offset = offset.saturating_add(4);
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    } else {
        None
    };

    Ok((
        FrameHeader {
            fin,
            rsv1,
            rsv2,
            rsv3,
            opcode,
            masked,
            payload_len,
            mask,
        },
        offset,
    ))
}

pub fn apply_mask(payload: &mut [u8], mask: [u8; 4]) {
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[index & 3];
    }
}
