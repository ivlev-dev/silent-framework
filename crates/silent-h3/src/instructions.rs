use crate::error::Result;
use crate::int::{encode_integer_prefixed, encoded_integer_len};
use crate::wire::write_string_best;
use crate::wire::Reader;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncoderInstruction {
    SetDynamicTableCapacity(u64),
    InsertWithNameReference {
        static_table: bool,
        name_index: u64,
        value: Vec<u8>,
    },
    InsertWithLiteralName {
        name: Vec<u8>,
        value: Vec<u8>,
    },
    Duplicate {
        index: u64,
    },
}

impl EncoderInstruction {
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::SetDynamicTableCapacity(capacity) => {
                encode_integer_prefixed(*capacity, 5, 0x20, out)
            }
            Self::InsertWithNameReference {
                static_table,
                name_index,
                value,
            } => {
                let pattern = if *static_table { 0xc0 } else { 0x80 };
                encode_integer_prefixed(*name_index, 6, pattern, out)?;
                write_string_best(value, 8, 0, out)
            }
            Self::InsertWithLiteralName { name, value } => {
                write_string_best(name, 6, 0x40, out)?;
                write_string_best(value, 8, 0, out)
            }
            Self::Duplicate { index } => encode_integer_prefixed(*index, 5, 0, out),
        }
    }

    pub fn decode(input: &[u8]) -> Result<(Self, usize)> {
        let mut reader = Reader::new(input);
        let first = reader.peek()?;
        let instruction = if first & 0x80 != 0 {
            let static_table = first & 0x40 != 0;
            let name_index = reader.read_integer(6)?;
            let value = reader.read_string(8)?;
            Self::InsertWithNameReference {
                static_table,
                name_index,
                value,
            }
        } else if first & 0x40 != 0 {
            let name = reader.read_string(6)?;
            let value = reader.read_string(8)?;
            Self::InsertWithLiteralName { name, value }
        } else if first & 0x20 != 0 {
            let capacity = reader.read_integer(5)?;
            Self::SetDynamicTableCapacity(capacity)
        } else {
            let index = reader.read_integer(5)?;
            Self::Duplicate { index }
        };
        Ok((instruction, reader.position()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderInstruction {
    SectionAcknowledgment(u64),
    StreamCancellation(u64),
    InsertCountIncrement(u64),
}

impl DecoderInstruction {
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::SectionAcknowledgment(stream_id) => {
                encode_integer_prefixed(*stream_id, 7, 0x80, out)
            }
            Self::StreamCancellation(stream_id) => {
                encode_integer_prefixed(*stream_id, 6, 0x40, out)
            }
            Self::InsertCountIncrement(increment) => encode_integer_prefixed(*increment, 6, 0, out),
        }
    }

    pub fn decode(input: &[u8]) -> Result<(Self, usize)> {
        let mut reader = Reader::new(input);
        let first = reader.peek()?;
        let instruction = if first & 0x80 != 0 {
            Self::SectionAcknowledgment(reader.read_integer(7)?)
        } else if first & 0x40 != 0 {
            Self::StreamCancellation(reader.read_integer(6)?)
        } else {
            Self::InsertCountIncrement(reader.read_integer(6)?)
        };
        Ok((instruction, reader.position()))
    }

    pub fn encoded_len(&self) -> Result<usize> {
        match self {
            Self::SectionAcknowledgment(stream_id) => encoded_integer_len(*stream_id, 7),
            Self::StreamCancellation(stream_id) => encoded_integer_len(*stream_id, 6),
            Self::InsertCountIncrement(increment) => encoded_integer_len(*increment, 6),
        }
    }
}
