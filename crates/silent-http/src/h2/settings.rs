use crate::h2::error::{H2Error, H2Result};

pub mod setting_id {
    pub const HEADER_TABLE_SIZE: u16 = 0x1;
    pub const ENABLE_PUSH: u16 = 0x2;
    pub const MAX_CONCURRENT_STREAMS: u16 = 0x3;
    pub const INITIAL_WINDOW_SIZE: u16 = 0x4;
    pub const MAX_FRAME_SIZE: u16 = 0x5;
    pub const MAX_HEADER_LIST_SIZE: u16 = 0x6;
}

pub const DEFAULT_HEADER_TABLE_SIZE: u32 = 4096;
pub const DEFAULT_INITIAL_WINDOW_SIZE: u32 = 65_535;
pub const DEFAULT_MAX_FRAME_SIZE: u32 = 16_384;
pub const MAX_WINDOW_SIZE: u32 = 0x7fff_ffff;
pub const MIN_MAX_FRAME_SIZE: u32 = 16_384;
pub const MAX_MAX_FRAME_SIZE: u32 = 16_777_215;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    pub id: u16,
    pub value: u32,
}

impl Setting {
    pub fn new(id: u16, value: u32) -> Self {
        Self { id, value }
    }

    pub fn validate(&self) -> H2Result<()> {
        match self.id {
            setting_id::ENABLE_PUSH if self.value > 1 => Err(H2Error::InvalidSetting {
                id: self.id,
                value: self.value,
            }),
            setting_id::INITIAL_WINDOW_SIZE if self.value > MAX_WINDOW_SIZE => {
                Err(H2Error::InvalidSetting {
                    id: self.id,
                    value: self.value,
                })
            }
            setting_id::MAX_FRAME_SIZE
                if self.value < MIN_MAX_FRAME_SIZE || self.value > MAX_MAX_FRAME_SIZE =>
            {
                Err(H2Error::InvalidSetting {
                    id: self.id,
                    value: self.value,
                })
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    entries: Vec<Setting>,
}

impl Default for Settings {
    fn default() -> Self {
        Self::new()
    }
}

impl Settings {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn from_entries(entries: Vec<Setting>) -> H2Result<Self> {
        let mut settings = Self::new();
        for entry in entries {
            settings.set(entry)?;
        }
        Ok(settings)
    }

    pub fn entries(&self) -> &[Setting] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Setting> {
        self.entries.iter()
    }

    pub fn get(&self, id: u16) -> Option<u32> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.id == id)
            .map(|entry| entry.value)
    }

    pub fn set(&mut self, setting: Setting) -> H2Result<()> {
        setting.validate()?;
        if let Some(existing) = self.entries.iter_mut().find(|entry| entry.id == setting.id) {
            existing.value = setting.value;
        } else {
            self.entries.push(setting);
        }
        Ok(())
    }

    pub fn remove(&mut self, id: u16) -> Option<u32> {
        let position = self.entries.iter().position(|entry| entry.id == id)?;
        Some(self.entries.remove(position).value)
    }

    pub fn header_table_size(&self) -> u32 {
        self.get(setting_id::HEADER_TABLE_SIZE)
            .unwrap_or(DEFAULT_HEADER_TABLE_SIZE)
    }

    pub fn enable_push(&self) -> Option<bool> {
        self.get(setting_id::ENABLE_PUSH).map(|value| value != 0)
    }

    pub fn max_concurrent_streams(&self) -> Option<u32> {
        self.get(setting_id::MAX_CONCURRENT_STREAMS)
    }

    pub fn initial_window_size(&self) -> u32 {
        self.get(setting_id::INITIAL_WINDOW_SIZE)
            .unwrap_or(DEFAULT_INITIAL_WINDOW_SIZE)
    }

    pub fn max_frame_size(&self) -> u32 {
        self.get(setting_id::MAX_FRAME_SIZE)
            .unwrap_or(DEFAULT_MAX_FRAME_SIZE)
    }

    pub fn max_header_list_size(&self) -> Option<u32> {
        self.get(setting_id::MAX_HEADER_LIST_SIZE)
    }

    pub fn validate(&self) -> H2Result<()> {
        self.entries.iter().try_for_each(Setting::validate)
    }
}
