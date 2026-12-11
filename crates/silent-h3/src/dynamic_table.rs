use std::collections::VecDeque;

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicEntry {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
}

impl DynamicEntry {
    pub fn new(name: Vec<u8>, value: Vec<u8>) -> Self {
        Self { name, value }
    }

    pub fn size(&self) -> usize {
        self.name
            .len()
            .saturating_add(self.value.len())
            .saturating_add(32)
    }
}

#[derive(Debug, Clone)]
pub struct DynamicTable {
    entries: VecDeque<DynamicEntry>,
    first_absolute_index: u64,
    insert_count: u64,
    size: usize,
    capacity: usize,
    max_capacity: usize,
}

impl DynamicTable {
    pub fn new(max_capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            first_absolute_index: 0,
            insert_count: 0,
            size: 0,
            capacity: 0,
            max_capacity,
        }
    }

    pub fn max_capacity(&self) -> usize {
        self.max_capacity
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn insert_count(&self) -> u64 {
        self.insert_count
    }

    pub fn first_absolute_index(&self) -> u64 {
        self.first_absolute_index
    }

    pub fn get_absolute(&self, absolute_index: u64) -> Option<&DynamicEntry> {
        if absolute_index < self.first_absolute_index {
            return None;
        }
        let offset = usize::try_from(absolute_index - self.first_absolute_index).ok()?;
        self.entries.get(offset)
    }

    pub fn get_relative(&self, relative_index: u64) -> Option<&DynamicEntry> {
        let absolute_index = self
            .insert_count
            .checked_sub(relative_index.checked_add(1)?)?;
        self.get_absolute(absolute_index)
    }

    pub fn relative_index_of(&self, absolute_index: u64) -> Option<u64> {
        if absolute_index >= self.insert_count || absolute_index < self.first_absolute_index {
            return None;
        }
        self.insert_count
            .checked_sub(absolute_index)?
            .checked_sub(1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (u64, &DynamicEntry)> {
        let first = self.first_absolute_index;
        self.entries
            .iter()
            .enumerate()
            .map(move |(offset, entry)| (first.saturating_add(offset as u64), entry))
    }

    pub fn set_capacity(&mut self, capacity: usize) -> Result<()> {
        self.set_capacity_with(capacity, |_| false)
    }

    pub fn set_capacity_with<F>(&mut self, capacity: usize, protected: F) -> Result<()>
    where
        F: Fn(u64) -> bool,
    {
        if capacity > self.max_capacity {
            return Err(Error::CapacityLimitExceeded {
                limit: self.max_capacity,
                requested: capacity,
            });
        }
        self.evict_until(capacity, &protected)?;
        self.capacity = capacity;
        Ok(())
    }

    pub fn insert(&mut self, name: Vec<u8>, value: Vec<u8>) -> Result<u64> {
        self.insert_protected(name, value, |_| false)
    }

    pub fn insert_protected<F>(
        &mut self,
        name: Vec<u8>,
        value: Vec<u8>,
        protected: F,
    ) -> Result<u64>
    where
        F: Fn(u64) -> bool,
    {
        let entry = DynamicEntry::new(name, value);
        let entry_size = entry.size();
        if entry_size > self.capacity {
            return Err(Error::EntryTooLarge {
                size: entry_size,
                capacity: self.capacity,
            });
        }
        let target = self.capacity - entry_size;
        self.evict_until(target, &protected)?;
        let new_size = self
            .size
            .checked_add(entry_size)
            .ok_or(Error::IntegerOverflow)?;
        let absolute_index = self.insert_count;
        self.insert_count = self
            .insert_count
            .checked_add(1)
            .ok_or(Error::InsertCountOverflow)?;
        self.size = new_size;
        self.entries.push_back(entry);
        Ok(absolute_index)
    }

    pub fn duplicate(&mut self, relative_index: u64) -> Result<u64> {
        self.duplicate_protected(relative_index, |_| false)
    }

    pub fn duplicate_protected<F>(&mut self, relative_index: u64, protected: F) -> Result<u64>
    where
        F: Fn(u64) -> bool,
    {
        let entry = self
            .get_relative(relative_index)
            .cloned()
            .ok_or(Error::DynamicIndexOutOfRange(relative_index))?;
        self.insert_protected(entry.name, entry.value, protected)
    }

    fn evict_until<F>(&mut self, target: usize, protected: &F) -> Result<()>
    where
        F: Fn(u64) -> bool,
    {
        let mut projected = self.size;
        let mut count = 0usize;
        while projected > target {
            let Some(entry) = self.entries.get(count) else {
                break;
            };
            let absolute_index = self.first_absolute_index.saturating_add(count as u64);
            if protected(absolute_index) {
                return Err(Error::EvictionBlocked);
            }
            projected = projected.saturating_sub(entry.size());
            count += 1;
        }
        for _ in 0..count {
            let Some(entry) = self.entries.pop_front() else {
                break;
            };
            self.size = self.size.saturating_sub(entry.size());
            self.first_absolute_index = self.first_absolute_index.saturating_add(1);
        }
        Ok(())
    }
}
