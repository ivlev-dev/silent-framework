use crate::error::{Error, Result};
use crate::int::encode_integer_prefixed;
use crate::wire::{write_string_best, Reader};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Field {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    pub sensitive: bool,
}

impl Field {
    pub fn new(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: false,
        }
    }

    pub fn sensitive(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            sensitive: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FieldSectionPrefix {
    pub required_insert_count: u64,
    pub base: u64,
}

impl FieldSectionPrefix {
    pub fn encode(&self, max_table_capacity: usize, out: &mut Vec<u8>) -> Result<()> {
        let max_entries = max_entries(max_table_capacity);
        let encoded = encode_required_insert_count(self.required_insert_count, max_entries)?;
        encode_integer_prefixed(encoded, 8, 0, out)?;
        let (sign, delta) = if self.base >= self.required_insert_count {
            (0, self.base - self.required_insert_count)
        } else {
            (0x80, self.required_insert_count - self.base - 1)
        };
        encode_integer_prefixed(delta, 7, sign, out)
    }

    pub fn decode(
        input: &[u8],
        total_insert_count: u64,
        max_table_capacity: usize,
    ) -> Result<(Self, usize)> {
        let mut reader = Reader::new(input);
        let encoded = reader.read_integer(8)?;
        let required_insert_count = decode_required_insert_count(
            encoded,
            total_insert_count,
            max_entries(max_table_capacity),
        )?;
        let first = reader.peek()?;
        let sign = first & 0x80 != 0;
        let delta = reader.read_integer(7)?;
        let base = if sign {
            required_insert_count
                .checked_sub(delta)
                .and_then(|value| value.checked_sub(1))
                .ok_or(Error::InvalidBase)?
        } else {
            required_insert_count
                .checked_add(delta)
                .ok_or(Error::InvalidBase)?
        };
        Ok((
            Self {
                required_insert_count,
                base,
            },
            reader.position(),
        ))
    }
}

pub fn max_entries(max_table_capacity: usize) -> u64 {
    (max_table_capacity / 32) as u64
}

pub fn encode_required_insert_count(required_insert_count: u64, max_entries: u64) -> Result<u64> {
    if required_insert_count == 0 {
        return Ok(0);
    }
    if max_entries == 0 {
        return Err(Error::InvalidRequiredInsertCount);
    }
    let full_range = max_entries.checked_mul(2).ok_or(Error::IntegerOverflow)?;
    Ok(required_insert_count % full_range + 1)
}

pub fn decode_required_insert_count(
    encoded: u64,
    total_insert_count: u64,
    max_entries: u64,
) -> Result<u64> {
    if encoded == 0 {
        return Ok(0);
    }
    let full_range = max_entries.checked_mul(2).ok_or(Error::IntegerOverflow)?;
    if full_range == 0 || encoded > full_range {
        return Err(Error::InvalidRequiredInsertCount);
    }
    let max_value = total_insert_count
        .checked_add(max_entries)
        .ok_or(Error::IntegerOverflow)?;
    let max_wrapped = (max_value / full_range)
        .checked_mul(full_range)
        .ok_or(Error::IntegerOverflow)?;
    let mut required = max_wrapped
        .checked_add(encoded - 1)
        .ok_or(Error::IntegerOverflow)?;
    if required > max_value {
        if required <= full_range {
            return Err(Error::InvalidRequiredInsertCount);
        }
        required -= full_range;
    }
    if required == 0 {
        return Err(Error::InvalidRequiredInsertCount);
    }
    Ok(required)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldLine {
    Indexed {
        static_table: bool,
        index: u64,
    },
    IndexedPostBase {
        index: u64,
    },
    LiteralWithNameReference {
        static_table: bool,
        index: u64,
        value: Vec<u8>,
        never_indexed: bool,
    },
    LiteralWithPostBaseNameReference {
        index: u64,
        value: Vec<u8>,
        never_indexed: bool,
    },
    LiteralWithLiteralName {
        name: Vec<u8>,
        value: Vec<u8>,
        never_indexed: bool,
    },
}

impl FieldLine {
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Indexed {
                static_table,
                index,
            } => {
                let pattern = if *static_table { 0xc0 } else { 0x80 };
                encode_integer_prefixed(*index, 6, pattern, out)
            }
            Self::IndexedPostBase { index } => encode_integer_prefixed(*index, 4, 0x10, out),
            Self::LiteralWithNameReference {
                static_table,
                index,
                value,
                never_indexed,
            } => {
                let pattern = 0x40
                    | if *never_indexed { 0x20 } else { 0 }
                    | if *static_table { 0x10 } else { 0 };
                encode_integer_prefixed(*index, 4, pattern, out)?;
                write_string_best(value, 8, 0, out)
            }
            Self::LiteralWithPostBaseNameReference {
                index,
                value,
                never_indexed,
            } => {
                let pattern = if *never_indexed { 0x08 } else { 0 };
                encode_integer_prefixed(*index, 3, pattern, out)?;
                write_string_best(value, 8, 0, out)
            }
            Self::LiteralWithLiteralName {
                name,
                value,
                never_indexed,
            } => {
                let pattern = 0x20 | if *never_indexed { 0x10 } else { 0 };
                write_string_best(name, 4, pattern, out)?;
                write_string_best(value, 8, 0, out)
            }
        }
    }

    pub fn decode(input: &[u8]) -> Result<(Self, usize)> {
        let mut reader = Reader::new(input);
        let first = reader.peek()?;
        let line = if first & 0x80 != 0 {
            let static_table = first & 0x40 != 0;
            let index = reader.read_integer(6)?;
            Self::Indexed {
                static_table,
                index,
            }
        } else if first & 0x40 != 0 {
            let never_indexed = first & 0x20 != 0;
            let static_table = first & 0x10 != 0;
            let index = reader.read_integer(4)?;
            let value = reader.read_string(8)?;
            Self::LiteralWithNameReference {
                static_table,
                index,
                value,
                never_indexed,
            }
        } else if first & 0x20 != 0 {
            let never_indexed = first & 0x10 != 0;
            let name = reader.read_string(4)?;
            let value = reader.read_string(8)?;
            Self::LiteralWithLiteralName {
                name,
                value,
                never_indexed,
            }
        } else if first & 0x10 != 0 {
            let index = reader.read_integer(4)?;
            Self::IndexedPostBase { index }
        } else {
            let never_indexed = first & 0x08 != 0;
            let index = reader.read_integer(3)?;
            let value = reader.read_string(8)?;
            Self::LiteralWithPostBaseNameReference {
                index,
                value,
                never_indexed,
            }
        };
        Ok((line, reader.position()))
    }
}
