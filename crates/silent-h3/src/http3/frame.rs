use crate::http3::error::{Error, Result};
use crate::http3::varint::{decode_varint, encode_varint, encoded_varint_len, MAX_VARINT};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    Data,
    Headers,
    CancelPush,
    Settings,
    PushPromise,
    GoAway,
    MaxPushId,
    DuplicatePush,
    Unknown(u64),
}

impl FrameType {
    pub fn from_code(code: u64) -> Result<Self> {
        match code {
            0x00 => Ok(Self::Data),
            0x01 => Ok(Self::Headers),
            0x03 => Ok(Self::CancelPush),
            0x04 => Ok(Self::Settings),
            0x05 => Ok(Self::PushPromise),
            0x07 => Ok(Self::GoAway),
            0x0d => Ok(Self::MaxPushId),
            0x0e => Ok(Self::DuplicatePush),
            0x02 | 0x06 | 0x08 | 0x09 => Err(Error::ReservedFrameType(code)),
            other => Ok(Self::Unknown(other)),
        }
    }

    pub fn code(self) -> u64 {
        match self {
            Self::Data => 0x00,
            Self::Headers => 0x01,
            Self::CancelPush => 0x03,
            Self::Settings => 0x04,
            Self::PushPromise => 0x05,
            Self::GoAway => 0x07,
            Self::MaxPushId => 0x0d,
            Self::DuplicatePush => 0x0e,
            Self::Unknown(code) => code,
        }
    }

    pub fn is_reserved(code: u64) -> bool {
        matches!(code, 0x02 | 0x06 | 0x08 | 0x09)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub frame_type: FrameType,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(frame_type: FrameType, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            frame_type,
            payload: payload.into(),
        }
    }

    pub fn decode(input: &[u8], max_frame_size: usize) -> Result<(Self, usize)> {
        let (type_code, type_length) = decode_varint(input)?;
        let frame_type = FrameType::from_code(type_code)?;
        let (length, length_length) = decode_varint(&input[type_length..])?;
        if length > max_frame_size as u64 {
            let size = match usize::try_from(length) {
                Ok(size) => size,
                Err(_) => usize::MAX,
            };
            return Err(Error::FrameTooLarge {
                frame_type: type_code,
                size,
                limit: max_frame_size,
            });
        }
        let length = usize::try_from(length).map_err(|_| Error::FrameTooLarge {
            frame_type: type_code,
            size: usize::MAX,
            limit: max_frame_size,
        })?;
        let header_length = type_length
            .checked_add(length_length)
            .ok_or(Error::VarintOverflow)?;
        let total = header_length
            .checked_add(length)
            .ok_or(Error::VarintOverflow)?;
        if input.len() < total {
            return Err(Error::Incomplete);
        }
        let payload = input
            .get(header_length..total)
            .ok_or(Error::Incomplete)?
            .to_vec();
        Ok((
            Self {
                frame_type,
                payload,
            },
            total,
        ))
    }

    pub fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        let code = self.frame_type.code();
        if FrameType::is_reserved(code) {
            return Err(Error::ReservedFrameType(code));
        }
        if code > MAX_VARINT {
            return Err(Error::VarintOverflow);
        }
        let length = u64::try_from(self.payload.len()).map_err(|_| Error::VarintOverflow)?;
        if length > MAX_VARINT {
            return Err(Error::VarintOverflow);
        }
        encode_varint(code, out)?;
        encode_varint(length, out)?;
        out.extend_from_slice(&self.payload);
        Ok(())
    }

    pub fn encoded_len(&self) -> Result<usize> {
        let code = self.frame_type.code();
        if FrameType::is_reserved(code) {
            return Err(Error::ReservedFrameType(code));
        }
        if code > MAX_VARINT {
            return Err(Error::VarintOverflow);
        }
        let length = u64::try_from(self.payload.len()).map_err(|_| Error::VarintOverflow)?;
        let type_length = encoded_varint_len(code)?;
        let length_length = encoded_varint_len(length)?;
        type_length
            .checked_add(length_length)
            .and_then(|value| value.checked_add(self.payload.len()))
            .ok_or(Error::VarintOverflow)
    }
}
