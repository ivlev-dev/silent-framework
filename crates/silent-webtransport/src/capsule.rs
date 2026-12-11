use std::fmt;

use bytes::{Buf, Bytes, BytesMut};
use silent_quic::varint;

#[derive(Debug)]
pub enum CapsuleError {
    VarInt(silent_quic::Error),
    TooLarge,
    LengthOverflow,
}

impl fmt::Display for CapsuleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VarInt(error) => write!(formatter, "capsule varint: {error}"),
            Self::TooLarge => formatter.write_str("capsule превышает лимит"),
            Self::LengthOverflow => formatter.write_str("длина capsule не помещается в usize"),
        }
    }
}

impl std::error::Error for CapsuleError {}

impl From<silent_quic::Error> for CapsuleError {
    fn from(error: silent_quic::Error) -> Self {
        Self::VarInt(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capsule {
    pub capsule_type: u64,
    pub payload: Bytes,
}

impl Capsule {
    pub fn new(capsule_type: u64, payload: impl Into<Bytes>) -> Self {
        Self {
            capsule_type,
            payload: payload.into(),
        }
    }
}

#[derive(Debug)]
pub struct CapsuleDecoder {
    buffer: BytesMut,
    max_capsule_size: usize,
}

impl CapsuleDecoder {
    pub fn new(max_capsule_size: usize) -> Self {
        Self {
            buffer: BytesMut::new(),
            max_capsule_size,
        }
    }

    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<Capsule>, CapsuleError> {
        self.buffer.extend_from_slice(data);
        let mut capsules = Vec::new();
        loop {
            if self.buffer.is_empty() {
                break;
            }
            let (capsule_type, type_len) = match varint::decode(&self.buffer) {
                Ok(value) => value,
                Err(silent_quic::Error::UnexpectedEnd) => break,
                Err(error) => return Err(error.into()),
            };
            let length_start = type_len;
            let (length, length_len) = match varint::decode(&self.buffer[length_start..]) {
                Ok(value) => value,
                Err(silent_quic::Error::UnexpectedEnd) => break,
                Err(error) => return Err(error.into()),
            };
            let length = usize::try_from(length).map_err(|_| CapsuleError::LengthOverflow)?;
            if length > self.max_capsule_size {
                return Err(CapsuleError::TooLarge);
            }
            let header = type_len
                .checked_add(length_len)
                .ok_or(CapsuleError::LengthOverflow)?;
            let total = header
                .checked_add(length)
                .ok_or(CapsuleError::LengthOverflow)?;
            if self.buffer.len() < total {
                break;
            }
            let mut frame = self.buffer.split_to(total);
            frame.advance(header);
            capsules.push(Capsule {
                capsule_type,
                payload: frame.freeze(),
            });
        }
        Ok(capsules)
    }
}

pub fn encode_capsule(capsule: &Capsule, output: &mut Vec<u8>) -> Result<(), CapsuleError> {
    varint::encode(capsule.capsule_type, output)?;
    varint::encode(
        u64::try_from(capsule.payload.len()).map_err(|_| CapsuleError::LengthOverflow)?,
        output,
    )?;
    output.extend_from_slice(&capsule.payload);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_multiple_capsules() {
        let first = Capsule::new(0x2843, Bytes::from_static(b"close"));
        let second = Capsule::new(0x78ae, Bytes::from_static(b"drain"));
        let mut wire = Vec::new();
        encode_capsule(&first, &mut wire).unwrap();
        encode_capsule(&second, &mut wire).unwrap();
        let mut decoder = CapsuleDecoder::new(1024);
        assert_eq!(decoder.feed(&wire).unwrap(), vec![first, second]);
    }

    #[test]
    fn partial_feed_by_one_byte() {
        let capsule = Capsule::new(0x190b4d3f, Bytes::from_static(b"flow"));
        let mut wire = Vec::new();
        encode_capsule(&capsule, &mut wire).unwrap();
        let mut decoder = CapsuleDecoder::new(1024);
        let mut result = Vec::new();
        for byte in wire {
            result.extend(decoder.feed(&[byte]).unwrap());
        }
        assert_eq!(result, vec![capsule]);
    }

    #[test]
    fn unknown_capsule_is_preserved() {
        let capsule = Capsule::new(0x3f, Bytes::from_static(b"unknown"));
        let mut wire = Vec::new();
        encode_capsule(&capsule, &mut wire).unwrap();
        let mut decoder = CapsuleDecoder::new(1024);
        assert_eq!(decoder.feed(&wire).unwrap(), vec![capsule]);
    }

    #[test]
    fn oversized_capsule_is_rejected() {
        let capsule = Capsule::new(1, Bytes::from_static(b"12345"));
        let mut wire = Vec::new();
        encode_capsule(&capsule, &mut wire).unwrap();
        let mut decoder = CapsuleDecoder::new(4);
        assert!(matches!(decoder.feed(&wire), Err(CapsuleError::TooLarge)));
    }

    #[test]
    fn truncated_header_waits_for_more_data() {
        let mut decoder = CapsuleDecoder::new(16);
        assert!(decoder.feed(&[0x40]).unwrap().is_empty());
        let capsule = Capsule::new(1, Bytes::from_static(b"x"));
        let mut wire = Vec::new();
        encode_capsule(&capsule, &mut wire).unwrap();
        assert_eq!(decoder.feed(&wire).unwrap(), vec![capsule]);
    }
}
