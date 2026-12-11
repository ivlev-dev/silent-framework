use crate::dynamic_table::DynamicTable;
use crate::error::{Error, Result};
use crate::field::{HeaderField, HeaderList, Indexing};
use crate::limits::Limits;
use crate::static_table::{self, STATIC_TABLE_LEN};
use crate::string::Cursor;

#[derive(Debug, Clone)]
pub struct Decoder {
    table: DynamicTable,
    limits: Limits,
    buffer: Vec<u8>,
}

impl Decoder {
    pub fn new(max_table_size: usize) -> Self {
        let limits = Limits {
            max_table_size,
            ..Limits::default()
        };
        Self {
            table: DynamicTable::new(max_table_size),
            limits,
            buffer: Vec::new(),
        }
    }

    pub fn with_limits(limits: Limits) -> Self {
        Self {
            table: DynamicTable::new(limits.max_table_size),
            limits,
            buffer: Vec::new(),
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn set_limits(&mut self, limits: Limits) -> Result<()> {
        self.table.set_capacity_limit(limits.max_table_size)?;
        self.limits = limits;
        Ok(())
    }

    pub fn max_table_size(&self) -> usize {
        self.table.max_size()
    }

    pub fn table_size(&self) -> usize {
        self.table.size()
    }

    pub fn table_len(&self) -> usize {
        self.table.len()
    }

    pub fn set_max_table_size(&mut self, size: usize) -> Result<()> {
        self.table.set_capacity_limit(size)?;
        self.table.set_max_size(size)?;
        self.limits.max_table_size = size;
        Ok(())
    }

    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
    }

    pub fn decode(&mut self, input: &[u8]) -> Result<(HeaderList, usize)> {
        let snapshot = self.table.clone();
        match self.decode_block(input) {
            Ok(headers) => Ok((headers, input.len())),
            Err(error) => {
                self.table = snapshot;
                Err(error)
            }
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Result<usize> {
        let limit = self.limits.max_block_size;
        let total = self
            .buffer
            .len()
            .checked_add(chunk.len())
            .ok_or(Error::BufferTooLarge { limit })?;
        if total > limit {
            return Err(Error::BufferTooLarge { limit });
        }
        self.buffer.extend_from_slice(chunk);
        Ok(chunk.len())
    }

    pub fn finish(&mut self) -> Result<(HeaderList, usize)> {
        let buffered = core::mem::take(&mut self.buffer);
        match self.decode(&buffered) {
            Ok(result) => Ok(result),
            Err(error @ Error::Incomplete) => {
                self.buffer = buffered;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    fn decode_block(&mut self, input: &[u8]) -> Result<HeaderList> {
        let mut cursor = Cursor::new(input);
        let mut headers = HeaderList::new();
        let mut list_size = 0usize;
        let mut at_start = true;
        while !cursor.is_empty() {
            let first = cursor.peek()?;
            if first & 0x80 != 0 {
                let index = cursor.read_integer(7)?;
                let (name, value) = self.resolve_field(index)?;
                list_size = self.push(
                    &mut headers,
                    list_size,
                    HeaderField::with_indexing(name, value, Indexing::WithoutIndexing),
                )?;
                at_start = false;
            } else if first & 0x40 != 0 {
                let index = cursor.read_integer(6)?;
                let name = self.read_name(&mut cursor, index)?;
                let value = cursor.read_string(self.limits.max_string_size)?;
                list_size = self.push(
                    &mut headers,
                    list_size,
                    HeaderField::with_indexing(name.clone(), value.clone(), Indexing::Incremental),
                )?;
                self.table.insert(&name, &value)?;
                at_start = false;
            } else if first & 0x20 != 0 {
                if !at_start {
                    return Err(Error::TableSizeUpdateNotAllowed);
                }
                let size = cursor.read_integer(5)?;
                let size = usize::try_from(size).map_err(|_| Error::TableSizeLimitExceeded {
                    requested: usize::MAX,
                    limit: self.limits.max_table_size,
                })?;
                if size > self.limits.max_table_size {
                    return Err(Error::TableSizeLimitExceeded {
                        requested: size,
                        limit: self.limits.max_table_size,
                    });
                }
                self.table.set_max_size(size)?;
            } else {
                let never_indexed = first & 0x10 != 0;
                let index = cursor.read_integer(4)?;
                let name = self.read_name(&mut cursor, index)?;
                let value = cursor.read_string(self.limits.max_string_size)?;
                let indexing = if never_indexed {
                    Indexing::NeverIndexed
                } else {
                    Indexing::WithoutIndexing
                };
                list_size = self.push(
                    &mut headers,
                    list_size,
                    HeaderField::with_indexing(name, value, indexing),
                )?;
                at_start = false;
            }
        }
        Ok(headers)
    }

    fn push(&self, headers: &mut HeaderList, current: usize, field: HeaderField) -> Result<usize> {
        let limit = self.limits.max_header_count;
        if headers.len() >= limit {
            return Err(Error::TooManyHeaders { limit });
        }
        let list_limit = self.limits.max_header_list_size;
        let next = current
            .checked_add(field.size())
            .ok_or(Error::HeaderListTooLarge {
                limit: list_limit,
                actual: usize::MAX,
            })?;
        if next > list_limit {
            return Err(Error::HeaderListTooLarge {
                limit: list_limit,
                actual: next,
            });
        }
        headers.push(field);
        Ok(next)
    }

    fn read_name(&self, cursor: &mut Cursor<'_>, index: u64) -> Result<Vec<u8>> {
        if index == 0 {
            cursor.read_string(self.limits.max_string_size)
        } else {
            self.resolve_name(index)
        }
    }

    fn resolve_name(&self, index: u64) -> Result<Vec<u8>> {
        if index == 0 {
            return Err(Error::InvalidIndex(0));
        }
        if index <= STATIC_TABLE_LEN as u64 {
            Ok(static_table::get(index)?.name.as_bytes().to_vec())
        } else {
            Ok(self
                .table
                .get(index - STATIC_TABLE_LEN as u64)?
                .name()
                .to_vec())
        }
    }

    fn resolve_field(&self, index: u64) -> Result<(Vec<u8>, Vec<u8>)> {
        if index == 0 {
            return Err(Error::InvalidIndex(0));
        }
        if index <= STATIC_TABLE_LEN as u64 {
            let entry = static_table::get(index)?;
            Ok((
                entry.name.as_bytes().to_vec(),
                entry.value.as_bytes().to_vec(),
            ))
        } else {
            let entry = self.table.get(index - STATIC_TABLE_LEN as u64)?;
            Ok((entry.name().to_vec(), entry.value().to_vec()))
        }
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(4096)
    }
}
