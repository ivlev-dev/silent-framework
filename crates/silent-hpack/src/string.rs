use crate::error::{Error, Result};
use crate::huffman;
use crate::int::{decode_integer, encode_integer_prefixed};

#[derive(Debug, Clone)]
pub struct Cursor<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub fn position(&self) -> usize {
        self.position
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    pub fn remaining_slice(&self) -> &'a [u8] {
        self.data.get(self.position..).unwrap_or(&[])
    }

    pub fn peek(&self) -> Result<u8> {
        self.data
            .get(self.position)
            .copied()
            .ok_or(Error::Incomplete)
    }

    pub fn read_u8(&mut self) -> Result<u8> {
        let byte = self.peek()?;
        self.position += 1;
        Ok(byte)
    }

    pub fn skip(&mut self, count: usize) -> Result<()> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(Error::IntegerOverflow)?;
        if end > self.data.len() {
            return Err(Error::Incomplete);
        }
        self.position = end;
        Ok(())
    }

    pub fn read_bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let start = self.position;
        self.skip(count)?;
        self.data.get(start..self.position).ok_or(Error::Incomplete)
    }

    pub fn read_integer(&mut self, prefix: u8) -> Result<u64> {
        let (value, consumed) = decode_integer(self.remaining_slice(), prefix)?;
        self.skip(consumed)?;
        Ok(value)
    }

    pub fn read_string(&mut self, limit: usize) -> Result<Vec<u8>> {
        let first = self.peek()?;
        let compressed = first & 0x80 != 0;
        let length = self.read_integer(7)?;
        let length = usize::try_from(length).map_err(|_| Error::StringTooLong {
            limit,
            actual: usize::MAX,
        })?;
        if length > limit {
            return Err(Error::StringTooLong {
                limit,
                actual: length,
            });
        }
        let bytes = self.read_bytes(length)?;
        if compressed {
            huffman::decode_limited(bytes, limit)
        } else {
            Ok(bytes.to_vec())
        }
    }
}

pub fn encode_string(bytes: &[u8], use_huffman: bool, out: &mut Vec<u8>) -> Result<()> {
    if use_huffman {
        let encoded = huffman::encode(bytes);
        let length = u64::try_from(encoded.len()).map_err(|_| Error::StringTooLong {
            limit: usize::MAX,
            actual: usize::MAX,
        })?;
        encode_integer_prefixed(length, 7, 0x80, out)?;
        out.extend_from_slice(&encoded);
    } else {
        let length = u64::try_from(bytes.len()).map_err(|_| Error::StringTooLong {
            limit: usize::MAX,
            actual: usize::MAX,
        })?;
        encode_integer_prefixed(length, 7, 0, out)?;
        out.extend_from_slice(bytes);
    }
    Ok(())
}

pub fn encode_string_best(bytes: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let use_huffman = !bytes.is_empty() && huffman::encoded_len(bytes) <= bytes.len();
    encode_string(bytes, use_huffman, out)
}

pub fn decode_string(input: &[u8], limit: usize) -> Result<(Vec<u8>, usize)> {
    let mut cursor = Cursor::new(input);
    let value = cursor.read_string(limit)?;
    Ok((value, cursor.position()))
}
