use std::collections::VecDeque;

use crate::error::{Error, Result};

pub const ENTRY_OVERHEAD: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    name: Vec<u8>,
    value: Vec<u8>,
    size: usize,
}

impl Entry {
    pub fn new(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        let name = name.into();
        let value = value.into();
        let size = name
            .len()
            .saturating_add(value.len())
            .saturating_add(ENTRY_OVERHEAD);
        Self { name, value, size }
    }

    pub fn name(&self) -> &[u8] {
        &self.name
    }

    pub fn value(&self) -> &[u8] {
        &self.value
    }

    pub fn size(&self) -> usize {
        self.size
    }
}

#[derive(Debug, Clone)]
pub struct DynamicTable {
    entries: VecDeque<Entry>,
    size: usize,
    max_size: usize,
    capacity_limit: usize,
}

impl DynamicTable {
    pub fn new(max_size: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            size: 0,
            max_size,
            capacity_limit: max_size,
        }
    }

    pub fn with_limit(capacity_limit: usize) -> Self {
        Self::new(capacity_limit)
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn max_size(&self) -> usize {
        self.max_size
    }

    pub fn capacity_limit(&self) -> usize {
        self.capacity_limit
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.size = 0;
    }

    pub fn set_capacity_limit(&mut self, limit: usize) -> Result<()> {
        self.capacity_limit = limit;
        if self.max_size > limit {
            self.set_max_size(limit)?;
        }
        Ok(())
    }

    pub fn set_max_size(&mut self, size: usize) -> Result<()> {
        if size > self.capacity_limit {
            return Err(Error::TableSizeLimitExceeded {
                requested: size,
                limit: self.capacity_limit,
            });
        }
        self.max_size = size;
        self.evict_to_fit(0);
        Ok(())
    }

    fn evict_to_fit(&mut self, incoming: usize) {
        while self.size.saturating_add(incoming) > self.max_size {
            match self.entries.pop_back() {
                Some(entry) => self.size = self.size.saturating_sub(entry.size),
                None => break,
            }
        }
    }

    pub fn insert(&mut self, name: &[u8], value: &[u8]) -> Result<()> {
        let entry = Entry::new(name.to_vec(), value.to_vec());
        if entry.size > self.max_size {
            self.clear();
            return Ok(());
        }
        self.evict_to_fit(entry.size);
        self.size = self
            .size
            .checked_add(entry.size)
            .ok_or(Error::IntegerOverflow)?;
        self.entries.push_front(entry);
        Ok(())
    }

    pub fn get(&self, index: u64) -> Result<&Entry> {
        if index == 0 {
            return Err(Error::DynamicIndexOutOfRange(0));
        }
        let position =
            usize::try_from(index - 1).map_err(|_| Error::DynamicIndexOutOfRange(index))?;
        self.entries
            .get(position)
            .ok_or(Error::DynamicIndexOutOfRange(index))
    }

    pub fn find_exact(&self, name: &[u8], value: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.name == name && entry.value == value)
            .map(|position| position + 1)
    }

    pub fn find_name(&self, name: &[u8]) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.name == name)
            .map(|position| position + 1)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter()
    }
}

impl Default for DynamicTable {
    fn default() -> Self {
        Self::new(0)
    }
}
