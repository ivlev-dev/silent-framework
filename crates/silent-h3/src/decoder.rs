use std::collections::BTreeSet;

use crate::dynamic_table::DynamicTable;
use crate::error::{Error, Result};
use crate::field::{Field, FieldLine, FieldSectionPrefix};
use crate::instructions::{DecoderInstruction, EncoderInstruction};
use crate::static_table;
use crate::wire::Reader;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldSection {
    pub fields: Vec<Field>,
    pub required_insert_count: u64,
    pub base: u64,
}

#[derive(Debug)]
pub struct Decoder {
    table: DynamicTable,
    encoder_buffer: Vec<u8>,
    decoder_stream: Vec<u8>,
    max_blocked_streams: u64,
    blocked: BTreeSet<u64>,
    acknowledged_insert_count: u64,
}

impl Decoder {
    pub fn new(max_table_capacity: usize, max_blocked_streams: u64) -> Self {
        Self {
            table: DynamicTable::new(max_table_capacity),
            encoder_buffer: Vec::new(),
            decoder_stream: Vec::new(),
            max_blocked_streams,
            blocked: BTreeSet::new(),
            acknowledged_insert_count: 0,
        }
    }

    pub fn dynamic_table(&self) -> &DynamicTable {
        &self.table
    }

    pub fn blocked_streams(&self) -> usize {
        self.blocked.len()
    }

    pub fn pending_decoder_stream_len(&self) -> usize {
        self.decoder_stream.len()
    }

    pub fn pending_encoder_stream_bytes(&self) -> usize {
        self.encoder_buffer.len()
    }

    pub fn take_decoder_stream(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.decoder_stream)
    }

    pub fn feed_encoder_stream(&mut self, data: &[u8]) -> Result<usize> {
        self.encoder_buffer.extend_from_slice(data);
        let mut offset = 0usize;
        let mut count = 0usize;
        loop {
            match EncoderInstruction::decode(&self.encoder_buffer[offset..]) {
                Ok((instruction, consumed)) => {
                    if let Err(error) = self.apply_encoder_instruction(instruction) {
                        self.encoder_buffer.drain(..offset + consumed);
                        return Err(error);
                    }
                    offset += consumed;
                    count += 1;
                }
                Err(Error::Incomplete) => break,
                Err(error) => {
                    self.encoder_buffer.drain(..offset);
                    return Err(error);
                }
            }
        }
        self.encoder_buffer.drain(..offset);
        Ok(count)
    }

    pub fn apply_encoder_instruction(&mut self, instruction: EncoderInstruction) -> Result<()> {
        match instruction {
            EncoderInstruction::SetDynamicTableCapacity(capacity) => {
                let requested = usize::try_from(capacity).unwrap_or(usize::MAX);
                self.table.set_capacity(requested)?;
            }
            EncoderInstruction::InsertWithNameReference {
                static_table,
                name_index,
                value,
            } => {
                let name = if static_table {
                    static_table::get(name_index)?.name.as_bytes().to_vec()
                } else {
                    self.table
                        .get_relative(name_index)
                        .ok_or(Error::DynamicIndexOutOfRange(name_index))?
                        .name
                        .clone()
                };
                self.table.insert(name, value)?;
            }
            EncoderInstruction::InsertWithLiteralName { name, value } => {
                self.table.insert(name, value)?;
            }
            EncoderInstruction::Duplicate { index } => {
                self.table.duplicate(index)?;
            }
        }
        Ok(())
    }

    pub fn decode_field_section(&mut self, stream_id: u64, encoded: &[u8]) -> Result<FieldSection> {
        let (prefix, consumed) = FieldSectionPrefix::decode(
            encoded,
            self.table.insert_count(),
            self.table.max_capacity(),
        )?;
        if prefix.required_insert_count > self.table.insert_count() {
            if !self.blocked.contains(&stream_id) {
                if self.blocked.len() as u64 >= self.max_blocked_streams {
                    return Err(Error::TooManyBlockedStreams {
                        limit: self.max_blocked_streams,
                    });
                }
                self.blocked.insert(stream_id);
            }
            return Err(Error::Blocked {
                required: prefix.required_insert_count,
                available: self.table.insert_count(),
            });
        }
        self.blocked.remove(&stream_id);
        let mut reader = Reader::new(encoded);
        reader.skip(consumed)?;
        let mut fields = Vec::new();
        while !reader.is_empty() {
            let (line, consumed) = FieldLine::decode(reader.remaining_slice())?;
            reader.skip(consumed)?;
            fields.push(self.resolve(line, prefix.base)?);
        }
        if prefix.required_insert_count != 0 {
            let mut instruction = Vec::new();
            DecoderInstruction::SectionAcknowledgment(stream_id).encode(&mut instruction)?;
            self.decoder_stream.extend_from_slice(&instruction);
            self.acknowledged_insert_count = self
                .acknowledged_insert_count
                .max(prefix.required_insert_count);
        }
        Ok(FieldSection {
            fields,
            required_insert_count: prefix.required_insert_count,
            base: prefix.base,
        })
    }

    pub fn cancel_stream(&mut self, stream_id: u64) -> Result<()> {
        self.blocked.remove(&stream_id);
        let mut instruction = Vec::new();
        DecoderInstruction::StreamCancellation(stream_id).encode(&mut instruction)?;
        self.decoder_stream.extend_from_slice(&instruction);
        Ok(())
    }

    pub fn acknowledge_inserts(&mut self) -> Result<bool> {
        let delta = self
            .table
            .insert_count()
            .saturating_sub(self.acknowledged_insert_count);
        if delta == 0 {
            return Ok(false);
        }
        let mut instruction = Vec::new();
        DecoderInstruction::InsertCountIncrement(delta).encode(&mut instruction)?;
        self.decoder_stream.extend_from_slice(&instruction);
        self.acknowledged_insert_count = self.acknowledged_insert_count.saturating_add(delta);
        Ok(true)
    }

    fn resolve(&self, line: FieldLine, base: u64) -> Result<Field> {
        match line {
            FieldLine::Indexed {
                static_table: true,
                index,
            } => {
                let entry = static_table::get(index)?;
                Ok(Field::new(
                    entry.name.as_bytes().to_vec(),
                    entry.value.as_bytes().to_vec(),
                ))
            }
            FieldLine::Indexed {
                static_table: false,
                index,
            } => {
                let absolute = relative_absolute(base, index)?;
                let entry = self.dynamic_entry(absolute, index)?;
                Ok(Field::new(entry.name.clone(), entry.value.clone()))
            }
            FieldLine::IndexedPostBase { index } => {
                let absolute = base
                    .checked_add(index)
                    .ok_or(Error::PostBaseIndexOutOfRange(index))?;
                let entry = self
                    .table
                    .get_absolute(absolute)
                    .ok_or(Error::PostBaseIndexOutOfRange(index))?;
                Ok(Field::new(entry.name.clone(), entry.value.clone()))
            }
            FieldLine::LiteralWithNameReference {
                static_table: true,
                index,
                value,
                never_indexed,
            } => {
                let entry = static_table::get(index)?;
                Ok(Field {
                    name: entry.name.as_bytes().to_vec(),
                    value,
                    sensitive: never_indexed,
                })
            }
            FieldLine::LiteralWithNameReference {
                static_table: false,
                index,
                value,
                never_indexed,
            } => {
                let absolute = relative_absolute(base, index)?;
                let entry = self.dynamic_entry(absolute, index)?;
                Ok(Field {
                    name: entry.name.clone(),
                    value,
                    sensitive: never_indexed,
                })
            }
            FieldLine::LiteralWithPostBaseNameReference {
                index,
                value,
                never_indexed,
            } => {
                let absolute = base
                    .checked_add(index)
                    .ok_or(Error::PostBaseIndexOutOfRange(index))?;
                let entry = self
                    .table
                    .get_absolute(absolute)
                    .ok_or(Error::PostBaseIndexOutOfRange(index))?;
                Ok(Field {
                    name: entry.name.clone(),
                    value,
                    sensitive: never_indexed,
                })
            }
            FieldLine::LiteralWithLiteralName {
                name,
                value,
                never_indexed,
            } => Ok(Field {
                name,
                value,
                sensitive: never_indexed,
            }),
        }
    }

    fn dynamic_entry(
        &self,
        absolute_index: u64,
        relative_index: u64,
    ) -> Result<&crate::dynamic_table::DynamicEntry> {
        match self.table.get_absolute(absolute_index) {
            Some(entry) => Ok(entry),
            None if absolute_index < self.table.first_absolute_index() => {
                Err(Error::EvictedIndex(absolute_index))
            }
            None => Err(Error::DynamicIndexOutOfRange(relative_index)),
        }
    }
}

fn relative_absolute(base: u64, relative_index: u64) -> Result<u64> {
    base.checked_sub(
        relative_index
            .checked_add(1)
            .ok_or(Error::DynamicIndexOutOfRange(relative_index))?,
    )
    .ok_or(Error::DynamicIndexOutOfRange(relative_index))
}
