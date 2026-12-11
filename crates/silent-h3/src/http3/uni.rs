use crate::http3::error::Result;
use crate::http3::varint::decode_varint;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniStreamType {
    Control,
    Push,
    QpackEncoder,
    QpackDecoder,
    Unknown(u64),
}

impl UniStreamType {
    pub fn from_code(code: u64) -> Self {
        match code {
            0x00 => Self::Control,
            0x01 => Self::Push,
            0x02 => Self::QpackEncoder,
            0x03 => Self::QpackDecoder,
            other => Self::Unknown(other),
        }
    }

    pub fn code(self) -> u64 {
        match self {
            Self::Control => 0x00,
            Self::Push => 0x01,
            Self::QpackEncoder => 0x02,
            Self::QpackDecoder => 0x03,
            Self::Unknown(code) => code,
        }
    }
}

pub fn decode_stream_type(input: &[u8]) -> Result<(UniStreamType, usize)> {
    let (code, consumed) = decode_varint(input)?;
    Ok((UniStreamType::from_code(code), consumed))
}
