//! Connection ID и детерминированный генератор (RFC 9000 §5.1).

use crate::error::{Error, Result};
use std::fmt;

pub const MAX_CONNECTION_ID_LEN: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ConnectionId {
    len: u8,
    bytes: [u8; MAX_CONNECTION_ID_LEN],
}

impl ConnectionId {
    pub const MAX_LEN: usize = MAX_CONNECTION_ID_LEN;

    pub const fn empty() -> Self {
        Self {
            len: 0,
            bytes: [0; MAX_CONNECTION_ID_LEN],
        }
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CONNECTION_ID_LEN {
            return Err(Error::InvalidConnectionIdLength(bytes.len()));
        }
        let mut value = Self::empty();
        value.bytes[..bytes.len()].copy_from_slice(bytes);
        value.len = bytes.len() as u8;
        Ok(value)
    }

    pub const fn from_array(bytes: [u8; MAX_CONNECTION_ID_LEN]) -> Self {
        Self {
            len: MAX_CONNECTION_ID_LEN as u8,
            bytes,
        }
    }

    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len()]
    }

    pub fn encode(&self, buf: &mut Vec<u8>) {
        buf.push(self.len);
        buf.extend_from_slice(self.as_slice());
    }

    pub fn decode(buf: &[u8]) -> Result<(Self, usize)> {
        let len = *buf.first().ok_or(Error::UnexpectedEnd)?;
        let (value, consumed) = Self::decode_with_len(&buf[1..], usize::from(len))?;
        Ok((value, consumed + 1))
    }

    pub fn decode_with_len(buf: &[u8], len: usize) -> Result<(Self, usize)> {
        if len > MAX_CONNECTION_ID_LEN {
            return Err(Error::InvalidConnectionIdLength(len));
        }
        let bytes = buf.get(..len).ok_or(Error::UnexpectedEnd)?;
        Ok((Self::from_slice(bytes)?, len))
    }

    pub fn to_hex(&self) -> String {
        let mut hex = String::with_capacity(self.len() * 2);
        for byte in self.as_slice() {
            use std::fmt::Write;
            let _ = write!(hex, "{byte:02x}");
        }
        hex
    }
}

impl AsRef<[u8]> for ConnectionId {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl TryFrom<&[u8]> for ConnectionId {
    type Error = Error;

    fn try_from(value: &[u8]) -> Result<Self> {
        Self::from_slice(value)
    }
}

impl<const N: usize> TryFrom<[u8; N]> for ConnectionId {
    type Error = Error;

    fn try_from(value: [u8; N]) -> Result<Self> {
        Self::from_slice(&value)
    }
}

impl fmt::Debug for ConnectionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "ConnectionId({})", self.to_hex())
    }
}

#[derive(Clone, Debug)]
pub struct ConnectionIdGenerator {
    seed: [u8; 32],
    counter: u64,
    len: u8,
}

impl ConnectionIdGenerator {
    pub fn new(seed: [u8; 32], len: usize) -> Result<Self> {
        if len > MAX_CONNECTION_ID_LEN {
            return Err(Error::InvalidConnectionIdLength(len));
        }
        Ok(Self {
            seed,
            counter: 0,
            len: len as u8,
        })
    }

    pub fn from_u64_seed(seed: u64, len: usize) -> Result<Self> {
        let mut expanded = [0u8; 32];
        let mut state = seed;
        for chunk in expanded.chunks_mut(8) {
            let value = split_mix64(&mut state);
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        Self::new(expanded, len)
    }

    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn generate(&mut self) -> ConnectionId {
        let mut state = self.counter ^ (u64::from(self.len) << 59);
        for chunk in self.seed.as_chunks::<8>().0 {
            state ^= u64::from_le_bytes(*chunk);
            state = split_mix64(&mut state);
        }
        let mut bytes = [0u8; MAX_CONNECTION_ID_LEN];
        for chunk in bytes.chunks_mut(8) {
            let value = split_mix64(&mut state).to_le_bytes();
            let length = chunk.len();
            chunk.copy_from_slice(&value[..length]);
        }
        self.counter = self.counter.wrapping_add(1);
        ConnectionId {
            len: self.len,
            bytes,
        }
    }
}

fn split_mix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_full_lengths() {
        let empty = ConnectionId::empty();
        assert!(empty.is_empty());
        assert_eq!(empty.as_slice(), &[]);

        let full = ConnectionId::from_array([0xab; 20]);
        assert_eq!(full.len(), 20);
        assert_eq!(full.as_slice(), &[0xab; 20]);
        assert!(!full.is_empty());
    }

    #[test]
    fn encode_decode_roundtrip() {
        for len in 0..=MAX_CONNECTION_ID_LEN {
            let bytes: Vec<u8> = (0..len).map(|value| value as u8).collect();
            let cid = ConnectionId::from_slice(&bytes).expect("cid");
            let mut buf = Vec::new();
            cid.encode(&mut buf);
            assert_eq!(buf.len(), len + 1);
            let (decoded, consumed) = ConnectionId::decode(&buf).expect("decode");
            assert_eq!(decoded, cid);
            assert_eq!(consumed, buf.len());
        }
    }

    #[test]
    fn invalid_lengths_rejected() {
        assert_eq!(
            ConnectionId::from_slice(&[0; 21]),
            Err(Error::InvalidConnectionIdLength(21))
        );
        assert_eq!(
            ConnectionId::decode(&[21]),
            Err(Error::InvalidConnectionIdLength(21))
        );
        assert_eq!(ConnectionId::decode(&[]), Err(Error::UnexpectedEnd));
        assert_eq!(ConnectionId::decode(&[5, 1, 2]), Err(Error::UnexpectedEnd));
    }

    #[test]
    fn hex_formatting() {
        let cid = ConnectionId::from_slice(&[0x00, 0x0f, 0xff]).expect("cid");
        assert_eq!(cid.to_hex(), "000fff");
        assert_eq!(format!("{cid:?}"), "ConnectionId(000fff)");
    }

    #[test]
    fn generator_is_deterministic() {
        let mut first = ConnectionIdGenerator::new([7u8; 32], 16).expect("generator");
        let mut second = ConnectionIdGenerator::new([7u8; 32], 16).expect("generator");
        for _ in 0..64 {
            let left = first.generate();
            let right = second.generate();
            assert_eq!(left, right);
            assert_eq!(left.len(), 16);
        }
    }

    #[test]
    fn generator_varies_by_seed_and_length() {
        let mut left = ConnectionIdGenerator::new([1u8; 32], 8).expect("generator");
        let mut right = ConnectionIdGenerator::new([2u8; 32], 8).expect("generator");
        assert_ne!(left.generate(), right.generate());

        let mut short = ConnectionIdGenerator::from_u64_seed(42, 4).expect("generator");
        let mut long = ConnectionIdGenerator::from_u64_seed(42, 20).expect("generator");
        assert_eq!(short.generate().len(), 4);
        assert_eq!(long.generate().len(), 20);
    }

    #[test]
    fn generator_has_no_immediate_collisions() {
        let mut generator = ConnectionIdGenerator::from_u64_seed(99, 8).expect("generator");
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..1000 {
            assert!(seen.insert(generator.generate()));
        }
    }

    #[test]
    fn generator_rejects_long_ids() {
        assert_eq!(
            ConnectionIdGenerator::new([0; 32], 21).map(|_| ()),
            Err(Error::InvalidConnectionIdLength(21))
        );
    }
}
