use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::dynamic_table::DynamicTable;
use crate::error::{Error, Result};
use crate::field::{Field, FieldLine, FieldSectionPrefix};
use crate::instructions::{DecoderInstruction, EncoderInstruction};
use crate::static_table;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameRef {
    Static(u64),
    Dynamic(u64),
}

#[derive(Debug, Clone)]
struct Outstanding {
    required_insert_count: u64,
    references: BTreeSet<u64>,
}

#[derive(Debug)]
pub struct Encoder {
    table: DynamicTable,
    encoder_stream: Vec<u8>,
    decoder_buffer: Vec<u8>,
    outstanding: BTreeMap<u64, VecDeque<Outstanding>>,
    reference_counts: BTreeMap<u64, usize>,
    known_received_count: u64,
}

impl Encoder {
    pub fn new(max_table_capacity: usize) -> Self {
        Self {
            table: DynamicTable::new(max_table_capacity),
            encoder_stream: Vec::new(),
            decoder_buffer: Vec::new(),
            outstanding: BTreeMap::new(),
            reference_counts: BTreeMap::new(),
            known_received_count: 0,
        }
    }

    pub fn dynamic_table(&self) -> &DynamicTable {
        &self.table
    }

    pub fn known_received_count(&self) -> u64 {
        self.known_received_count
    }

    pub fn outstanding_sections(&self) -> usize {
        self.outstanding.values().map(VecDeque::len).sum()
    }

    pub fn pending_encoder_stream_len(&self) -> usize {
        self.encoder_stream.len()
    }

    pub fn take_encoder_stream(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.encoder_stream)
    }

    pub fn set_capacity(&mut self, capacity: usize) -> Result<()> {
        let references = &self.reference_counts;
        self.table
            .set_capacity_with(capacity, |index| references.contains_key(&index))?;
        let mut bytes = Vec::new();
        EncoderInstruction::SetDynamicTableCapacity(capacity as u64).encode(&mut bytes)?;
        self.encoder_stream.extend_from_slice(&bytes);
        Ok(())
    }

    pub fn insert_literal(&mut self, name: Vec<u8>, value: Vec<u8>) -> Result<u64> {
        let mut bytes = Vec::new();
        EncoderInstruction::InsertWithLiteralName {
            name: name.clone(),
            value: value.clone(),
        }
        .encode(&mut bytes)?;
        let references = &self.reference_counts;
        let index = self
            .table
            .insert_protected(name, value, |entry| references.contains_key(&entry))?;
        self.encoder_stream.extend_from_slice(&bytes);
        Ok(index)
    }

    pub fn insert_with_name_reference(&mut self, name_ref: NameRef, value: Vec<u8>) -> Result<u64> {
        let name = match name_ref {
            NameRef::Static(index) => static_table::get(index)?.name.as_bytes().to_vec(),
            NameRef::Dynamic(index) => self
                .table
                .get_relative(index)
                .ok_or(Error::DynamicIndexOutOfRange(index))?
                .name
                .clone(),
        };
        let mut bytes = Vec::new();
        let (static_table, name_index) = match name_ref {
            NameRef::Static(index) => (true, index),
            NameRef::Dynamic(index) => (false, index),
        };
        EncoderInstruction::InsertWithNameReference {
            static_table,
            name_index,
            value: value.clone(),
        }
        .encode(&mut bytes)?;
        let references = &self.reference_counts;
        let index = self
            .table
            .insert_protected(name, value, |entry| references.contains_key(&entry))?;
        self.encoder_stream.extend_from_slice(&bytes);
        Ok(index)
    }

    pub fn duplicate(&mut self, relative_index: u64) -> Result<u64> {
        let entry = self
            .table
            .get_relative(relative_index)
            .cloned()
            .ok_or(Error::DynamicIndexOutOfRange(relative_index))?;
        let mut bytes = Vec::new();
        EncoderInstruction::Duplicate {
            index: relative_index,
        }
        .encode(&mut bytes)?;
        let references = &self.reference_counts;
        let index = self
            .table
            .insert_protected(entry.name, entry.value, |entry_index| {
                references.contains_key(&entry_index)
            })?;
        self.encoder_stream.extend_from_slice(&bytes);
        Ok(index)
    }

    pub fn encode_field_section(&mut self, stream_id: u64, fields: &[Field]) -> Result<Vec<u8>> {
        let base = self.table.insert_count();
        self.encode_field_section_with_base(stream_id, fields, base)
    }

    pub fn encode_field_section_with_base(
        &mut self,
        stream_id: u64,
        fields: &[Field],
        base: u64,
    ) -> Result<Vec<u8>> {
        if base > self.table.insert_count() {
            return Err(Error::InvalidBase);
        }
        let mut representations = Vec::new();
        let mut references = BTreeSet::new();
        for field in fields {
            self.encode_field(field, base, &mut representations, &mut references)?;
        }
        let required_insert_count = references
            .iter()
            .next_back()
            .map(|index| index.saturating_add(1))
            .unwrap_or(0);
        let prefix = FieldSectionPrefix {
            required_insert_count,
            base: if required_insert_count == 0 { 0 } else { base },
        };
        let mut out = Vec::new();
        prefix.encode(self.table.max_capacity(), &mut out)?;
        out.extend_from_slice(&representations);
        if required_insert_count != 0 {
            self.track_outstanding(stream_id, required_insert_count, &references);
        }
        Ok(out)
    }

    fn encode_field(
        &self,
        field: &Field,
        base: u64,
        out: &mut Vec<u8>,
        references: &mut BTreeSet<u64>,
    ) -> Result<()> {
        if !field.sensitive {
            if let Some(index) = static_table::find_exact(&field.name, &field.value) {
                return FieldLine::Indexed {
                    static_table: true,
                    index: index as u64,
                }
                .encode(out);
            }
            if let Some(index) = self.find_dynamic_exact(&field.name, &field.value) {
                references.insert(index);
                return if index < base {
                    FieldLine::Indexed {
                        static_table: false,
                        index: base - index - 1,
                    }
                } else {
                    FieldLine::IndexedPostBase {
                        index: index - base,
                    }
                }
                .encode(out);
            }
        }
        if let Some(index) = static_table::find_name(&field.name) {
            return FieldLine::LiteralWithNameReference {
                static_table: true,
                index: index as u64,
                value: field.value.clone(),
                never_indexed: field.sensitive,
            }
            .encode(out);
        }
        if let Some(index) = self.find_dynamic_name(&field.name) {
            references.insert(index);
            return if index < base {
                FieldLine::LiteralWithNameReference {
                    static_table: false,
                    index: base - index - 1,
                    value: field.value.clone(),
                    never_indexed: field.sensitive,
                }
            } else {
                FieldLine::LiteralWithPostBaseNameReference {
                    index: index - base,
                    value: field.value.clone(),
                    never_indexed: field.sensitive,
                }
            }
            .encode(out);
        }
        FieldLine::LiteralWithLiteralName {
            name: field.name.clone(),
            value: field.value.clone(),
            never_indexed: field.sensitive,
        }
        .encode(out)
    }

    fn find_dynamic_exact(&self, name: &[u8], value: &[u8]) -> Option<u64> {
        self.table
            .iter()
            .filter(|(_, entry)| entry.name == name && entry.value == value)
            .map(|(index, _)| index)
            .max()
    }

    fn find_dynamic_name(&self, name: &[u8]) -> Option<u64> {
        self.table
            .iter()
            .filter(|(_, entry)| entry.name == name)
            .map(|(index, _)| index)
            .max()
    }

    fn track_outstanding(
        &mut self,
        stream_id: u64,
        required_insert_count: u64,
        references: &BTreeSet<u64>,
    ) {
        for index in references {
            let count = self.reference_counts.entry(*index).or_insert(0);
            *count = count.saturating_add(1);
        }
        self.outstanding
            .entry(stream_id)
            .or_default()
            .push_back(Outstanding {
                required_insert_count,
                references: references.clone(),
            });
    }

    fn on_decoder_instruction(&mut self, instruction: DecoderInstruction) -> Result<()> {
        match instruction {
            DecoderInstruction::SectionAcknowledgment(stream_id) => {
                let section = {
                    let sections = self
                        .outstanding
                        .get_mut(&stream_id)
                        .ok_or(Error::UnknownStream(stream_id))?;
                    let section = sections
                        .pop_front()
                        .ok_or(Error::UnknownStream(stream_id))?;
                    if sections.is_empty() {
                        self.outstanding.remove(&stream_id);
                    }
                    section
                };
                self.release_references(&section.references);
                self.known_received_count =
                    self.known_received_count.max(section.required_insert_count);
                Ok(())
            }
            DecoderInstruction::StreamCancellation(stream_id) => {
                if let Some(sections) = self.outstanding.remove(&stream_id) {
                    for section in sections {
                        self.release_references(&section.references);
                    }
                }
                Ok(())
            }
            DecoderInstruction::InsertCountIncrement(increment) => {
                if increment == 0 {
                    return Err(Error::ZeroIncrement);
                }
                let known = self.known_received_count.checked_add(increment).ok_or(
                    Error::IncrementOverflow {
                        known: self.known_received_count,
                        insert_count: self.table.insert_count(),
                    },
                )?;
                if known > self.table.insert_count() {
                    return Err(Error::IncrementOverflow {
                        known,
                        insert_count: self.table.insert_count(),
                    });
                }
                self.known_received_count = known;
                Ok(())
            }
        }
    }

    fn release_references(&mut self, references: &BTreeSet<u64>) {
        for index in references {
            let remove = match self.reference_counts.get_mut(index) {
                Some(count) => {
                    *count = count.saturating_sub(1);
                    *count == 0
                }
                None => false,
            };
            if remove {
                self.reference_counts.remove(index);
            }
        }
    }

    pub fn feed_decoder_stream(&mut self, data: &[u8]) -> Result<usize> {
        self.decoder_buffer.extend_from_slice(data);
        let mut offset = 0usize;
        let mut count = 0usize;
        loop {
            match DecoderInstruction::decode(&self.decoder_buffer[offset..]) {
                Ok((instruction, consumed)) => {
                    if let Err(error) = self.on_decoder_instruction(instruction) {
                        self.decoder_buffer.drain(..offset + consumed);
                        return Err(error);
                    }
                    offset += consumed;
                    count += 1;
                }
                Err(Error::Incomplete) => break,
                Err(error) => {
                    self.decoder_buffer.drain(..offset);
                    return Err(error);
                }
            }
        }
        self.decoder_buffer.drain(..offset);
        Ok(count)
    }

    pub fn pending_decoder_stream_bytes(&self) -> usize {
        self.decoder_buffer.len()
    }
}
