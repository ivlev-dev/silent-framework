use crate::dynamic_table::DynamicTable;
use crate::error::{Error, Result};
use crate::field::{HeaderField, Indexing};
use crate::int::encode_integer_prefixed;
use crate::static_table::{self, STATIC_TABLE_LEN};
use crate::string::{encode_string, encode_string_best};

#[derive(Debug, Clone)]
pub struct Encoder {
    table: DynamicTable,
    pending_size_update: Option<usize>,
    huffman: bool,
    in_block: bool,
}

impl Encoder {
    pub fn new(max_table_size: usize) -> Self {
        Self {
            table: DynamicTable::new(max_table_size),
            pending_size_update: None,
            huffman: true,
            in_block: false,
        }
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

    pub fn huffman(&self) -> bool {
        self.huffman
    }

    pub fn set_huffman(&mut self, enabled: bool) {
        self.huffman = enabled;
    }

    pub fn set_capacity_limit(&mut self, limit: usize) -> Result<()> {
        self.table.set_capacity_limit(limit)
    }

    pub fn set_max_table_size(&mut self, size: usize) -> Result<()> {
        if size > self.table.capacity_limit() {
            return Err(Error::TableSizeLimitExceeded {
                requested: size,
                limit: self.table.capacity_limit(),
            });
        }
        if !self.in_block {
            self.table.set_max_size(size)?;
        }
        self.pending_size_update = Some(size);
        Ok(())
    }

    pub fn reset(&mut self) {
        self.table.clear();
        self.pending_size_update = None;
        self.in_block = false;
    }

    pub fn begin_block(&mut self, out: &mut Vec<u8>) -> Result<()> {
        if self.in_block {
            return Ok(());
        }
        if let Some(size) = self.pending_size_update {
            self.table.set_max_size(size)?;
            encode_integer_prefixed(size as u64, 5, 0x20, out)?;
            self.pending_size_update = None;
        }
        self.in_block = true;
        Ok(())
    }

    pub fn end_block(&mut self) {
        self.in_block = false;
    }

    pub fn encode(&mut self, headers: &[HeaderField]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.encode_into(headers, &mut out)?;
        Ok(out)
    }

    pub fn encode_into(&mut self, headers: &[HeaderField], out: &mut Vec<u8>) -> Result<()> {
        self.begin_block(out)?;
        for field in headers {
            self.encode_field(field, out)?;
        }
        self.end_block();
        Ok(())
    }

    pub fn encode_field(&mut self, field: &HeaderField, out: &mut Vec<u8>) -> Result<()> {
        if !self.in_block {
            self.begin_block(out)?;
        }
        if matches!(field.indexing, Indexing::Auto | Indexing::Incremental) {
            if let Some(index) = self.find_exact(&field.name, &field.value) {
                encode_integer_prefixed(index as u64, 7, 0x80, out)?;
                return Ok(());
            }
        }
        let indexing = match field.indexing {
            Indexing::Auto => {
                if field.size() <= self.table.max_size() {
                    Indexing::Incremental
                } else {
                    Indexing::WithoutIndexing
                }
            }
            other => other,
        };
        let (pattern, prefix, add_to_table) = match indexing {
            Indexing::Incremental => (0x40u8, 6u8, true),
            Indexing::WithoutIndexing | Indexing::Auto => (0x00u8, 4u8, false),
            Indexing::NeverIndexed => (0x10u8, 4u8, false),
        };
        match self.find_name(&field.name) {
            Some(index) => {
                encode_integer_prefixed(index as u64, prefix, pattern, out)?;
            }
            None => {
                encode_integer_prefixed(0, prefix, pattern, out)?;
                self.write_string(&field.name, out)?;
            }
        }
        self.write_string(&field.value, out)?;
        if add_to_table {
            self.table.insert(&field.name, &field.value)?;
        }
        Ok(())
    }

    fn write_string(&self, bytes: &[u8], out: &mut Vec<u8>) -> Result<()> {
        if self.huffman {
            encode_string_best(bytes, out)
        } else {
            encode_string(bytes, false, out)
        }
    }

    fn find_exact(&self, name: &[u8], value: &[u8]) -> Option<usize> {
        if let Some(index) = static_table::find_exact(name, value) {
            return Some(index);
        }
        self.table
            .find_exact(name, value)
            .map(|position| STATIC_TABLE_LEN + position)
    }

    fn find_name(&self, name: &[u8]) -> Option<usize> {
        static_table::find_name(name).or_else(|| {
            self.table
                .find_name(name)
                .map(|position| STATIC_TABLE_LEN + position)
        })
    }
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new(4096)
    }
}
