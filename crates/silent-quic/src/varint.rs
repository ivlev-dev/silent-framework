//! QUIC varint (RFC 9000 §16).

use crate::error::{Error, Result};
use std::fmt;

pub const MAX_VALUE: u64 = (1u64 << 62) - 1;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct VarInt(u64);

impl VarInt {
    pub const MAX: Self = Self(MAX_VALUE);

    pub const fn from_u64(value: u64) -> Result<Self> {
        if value > MAX_VALUE {
            Err(Error::VarIntOverflow)
        } else {
            Ok(Self(value))
        }
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn encoded_len(self) -> usize {
        encoded_len(self.0)
    }

    pub fn encode(self, buf: &mut Vec<u8>) {
        write(self.0, buf);
    }

    pub fn decode(buf: &[u8]) -> Result<(Self, usize)> {
        let (value, consumed) = read(buf)?;
        Ok((Self(value), consumed))
    }

    pub fn decode_canonical(buf: &[u8]) -> Result<(Self, usize)> {
        let (value, consumed) = Self::decode(buf)?;
        if encoded_len(value.0) != consumed {
            return Err(Error::NonCanonicalVarInt);
        }
        Ok((value, consumed))
    }
}

pub const fn encoded_len(value: u64) -> usize {
    if value < (1 << 6) {
        1
    } else if value < (1 << 14) {
        2
    } else if value < (1 << 30) {
        4
    } else {
        8
    }
}

pub fn encode(value: u64, buf: &mut Vec<u8>) -> Result<()> {
    if value > MAX_VALUE {
        return Err(Error::VarIntOverflow);
    }
    write(value, buf);
    Ok(())
}

pub fn decode(buf: &[u8]) -> Result<(u64, usize)> {
    read(buf)
}

pub fn decode_canonical(buf: &[u8]) -> Result<(u64, usize)> {
    let (value, consumed) = read(buf)?;
    if encoded_len(value) != consumed {
        return Err(Error::NonCanonicalVarInt);
    }
    Ok((value, consumed))
}

fn write(value: u64, buf: &mut Vec<u8>) {
    match encoded_len(value) {
        1 => buf.push(value as u8),
        2 => {
            buf.push(0x40 | ((value >> 8) as u8));
            buf.push(value as u8);
        }
        4 => {
            buf.push(0x80 | ((value >> 24) as u8));
            buf.push((value >> 16) as u8);
            buf.push((value >> 8) as u8);
            buf.push(value as u8);
        }
        _ => {
            buf.push(0xc0 | ((value >> 56) as u8));
            buf.push((value >> 48) as u8);
            buf.push((value >> 40) as u8);
            buf.push((value >> 32) as u8);
            buf.push((value >> 24) as u8);
            buf.push((value >> 16) as u8);
            buf.push((value >> 8) as u8);
            buf.push(value as u8);
        }
    }
}

fn read(buf: &[u8]) -> Result<(u64, usize)> {
    let first = *buf.first().ok_or(Error::UnexpectedEnd)?;
    let length = 1usize << (first >> 6);
    let bytes = buf.get(..length).ok_or(Error::UnexpectedEnd)?;
    let mut value = u64::from(first & 0x3f);
    for byte in &bytes[1..] {
        value = (value << 8) | u64::from(*byte);
    }
    Ok((value, length))
}

impl From<VarInt> for u64 {
    fn from(value: VarInt) -> Self {
        value.0
    }
}

impl From<u8> for VarInt {
    fn from(value: u8) -> Self {
        Self(u64::from(value))
    }
}

impl From<u16> for VarInt {
    fn from(value: u16) -> Self {
        Self(u64::from(value))
    }
}

impl From<u32> for VarInt {
    fn from(value: u32) -> Self {
        Self(u64::from(value))
    }
}

impl TryFrom<u64> for VarInt {
    type Error = Error;

    fn try_from(value: u64) -> Result<Self> {
        Self::from_u64(value)
    }
}

impl fmt::Debug for VarInt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "VarInt({})", self.0)
    }
}

impl fmt::Display for VarInt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RFC_VECTORS: [(u64, &[u8]); 4] = [
        (37, &[0x25]),
        (15293, &[0x7b, 0xbd]),
        (494_878_333, &[0x9d, 0x7f, 0x3e, 0x7d]),
        (
            151_288_809_941_952_652,
            &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c],
        ),
    ];

    #[test]
    fn rfc_vectors_decode() {
        for (value, encoded) in RFC_VECTORS {
            let (decoded, consumed) = decode(encoded).expect("vector");
            assert_eq!(decoded, value);
            assert_eq!(consumed, encoded.len());
            assert_eq!(encoded_len(value), encoded.len());
        }
    }

    #[test]
    fn rfc_vectors_encode() {
        for (value, encoded) in RFC_VECTORS {
            let mut buf = Vec::new();
            encode(value, &mut buf).expect("encode");
            assert_eq!(buf, encoded);
        }
    }

    #[test]
    fn all_widths_roundtrip() {
        let values = [
            0,
            1,
            63,
            64,
            16_383,
            16_384,
            (1 << 30) - 1,
            1 << 30,
            (1 << 62) - 1,
        ];
        for value in values {
            let mut buf = Vec::new();
            encode(value, &mut buf).expect("encode");
            assert_eq!(buf.len(), encoded_len(value));
            let (decoded, consumed) = decode(&buf).expect("decode");
            assert_eq!(decoded, value);
            assert_eq!(consumed, buf.len());
            assert_eq!(
                decode_canonical(&buf).expect("canonical"),
                (value, buf.len())
            );
        }
    }

    #[test]
    fn truncated_inputs_error() {
        let mut buf = Vec::new();
        encode(MAX_VALUE, &mut buf).expect("encode");
        for length in 0..buf.len() {
            assert_eq!(decode(&buf[..length]), Err(Error::UnexpectedEnd));
            assert_eq!(decode_canonical(&buf[..length]), Err(Error::UnexpectedEnd));
        }
    }

    #[test]
    fn overflow_rejected() {
        assert_eq!(VarInt::from_u64(MAX_VALUE + 1), Err(Error::VarIntOverflow));
        assert_eq!(
            encode(MAX_VALUE + 1, &mut Vec::new()),
            Err(Error::VarIntOverflow)
        );
        assert_eq!(VarInt::try_from(u64::MAX), Err(Error::VarIntOverflow));
    }

    #[test]
    fn non_canonical_is_optional() {
        let bytes = [0x40, 0x25];
        assert_eq!(decode(&bytes).expect("lenient"), (37, 2));
        assert_eq!(decode_canonical(&bytes), Err(Error::NonCanonicalVarInt));
        assert_eq!(
            VarInt::decode_canonical(&bytes),
            Err(Error::NonCanonicalVarInt)
        );
    }

    #[test]
    fn prefixes_are_checked() {
        let bytes = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        assert_eq!(decode(&bytes).expect("8 bytes").1, 8);
        assert_eq!(decode(&bytes[..7]), Err(Error::UnexpectedEnd));
    }
}
