use crate::error::{Error, Result};
use crate::huffman;
use crate::int::{decode_integer, encode_integer_prefixed};

#[derive(Debug, Clone)]
pub struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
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

    pub fn read_u8(&mut self) -> Result<u8> {
        let byte = self.peek()?;
        self.position += 1;
        Ok(byte)
    }

    pub fn read_bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let start = self.position;
        self.skip(count)?;
        Ok(self.data.get(start..self.position).unwrap_or(&[]))
    }

    pub fn read_integer(&mut self, prefix: u8) -> Result<u64> {
        let (value, consumed) = decode_integer(self.remaining_slice(), prefix)?;
        self.skip(consumed)?;
        Ok(value)
    }

    pub fn read_string(&mut self, bits: u8) -> Result<Vec<u8>> {
        if !(2..=8).contains(&bits) {
            return Err(Error::InvalidIntegerPrefix(bits));
        }
        let first = self.peek()?;
        let huffman_bit = 1u8 << (bits - 1);
        let compressed = first & huffman_bit != 0;
        let length = self.read_integer(bits - 1)?;
        let length = usize::try_from(length).map_err(|_| Error::StringTooLong)?;
        let bytes = self.read_bytes(length)?;
        if compressed {
            huffman::decode(bytes)
        } else {
            Ok(bytes.to_vec())
        }
    }
}

fn push_string(
    bytes: &[u8],
    bits: u8,
    pattern: u8,
    compressed: bool,
    out: &mut Vec<u8>,
) -> Result<()> {
    if !(2..=8).contains(&bits) {
        return Err(Error::InvalidIntegerPrefix(bits));
    }
    let data = if compressed {
        huffman::encode(bytes)
    } else {
        bytes.to_vec()
    };
    let length = u64::try_from(data.len()).map_err(|_| Error::StringTooLong)?;
    let huffman_bit = if compressed { 1u8 << (bits - 1) } else { 0 };
    encode_integer_prefixed(length, bits - 1, pattern | huffman_bit, out)?;
    out.extend_from_slice(&data);
    Ok(())
}

pub(crate) fn write_string_best(
    bytes: &[u8],
    bits: u8,
    pattern: u8,
    out: &mut Vec<u8>,
) -> Result<()> {
    let compressed = huffman::encoded_len(bytes) < bytes.len();
    push_string(bytes, bits, pattern, compressed, out)
}

pub fn encode_string(bytes: &[u8], compressed: bool, out: &mut Vec<u8>) -> Result<()> {
    push_string(bytes, 8, 0, compressed, out)
}

pub fn encode_string_best(bytes: &[u8], out: &mut Vec<u8>) -> Result<()> {
    write_string_best(bytes, 8, 0, out)
}

pub fn decode_string(input: &[u8]) -> Result<(Vec<u8>, usize)> {
    let mut reader = Reader::new(input);
    let value = reader.read_string(8)?;
    Ok((value, reader.position()))
}
