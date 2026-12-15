use crate::http3::error::{Error, Result};
use crate::http3::frame::{Frame, FrameType};
use crate::http3::varint::{decode_varint, encode_varint, MAX_VARINT};

pub const SETTINGS_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
pub const SETTINGS_RESERVED_02: u64 = 0x02;
pub const SETTINGS_RESERVED_03: u64 = 0x03;
pub const SETTINGS_RESERVED_04: u64 = 0x04;
pub const SETTINGS_RESERVED_05: u64 = 0x05;
pub const SETTINGS_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
pub const SETTINGS_QPACK_BLOCKED_STREAMS: u64 = 0x07;
pub const SETTINGS_ENABLE_CONNECT_PROTOCOL: u64 = 0x08;
pub const SETTINGS_H3_DATAGRAM: u64 = 0x33;
pub const SETTINGS_WT_ENABLED: u64 = 0x20b8933b;
pub const SETTINGS_WT_INITIAL_MAX_DATA: u64 = 0x2b61;
pub const SETTINGS_WT_INITIAL_MAX_STREAMS_UNI: u64 = 0x2b64;
pub const SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI: u64 = 0x2b65;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    entries: Vec<(u64, u64)>,
}

impl Settings {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[(u64, u64)] {
        &self.entries
    }

    pub fn get(&self, id: u64) -> Option<u64> {
        self.entries
            .iter()
            .find(|(entry_id, _)| *entry_id == id)
            .map(|(_, value)| *value)
    }

    pub fn insert(&mut self, id: u64, value: u64) -> Result<()> {
        if matches!(
            id,
            SETTINGS_RESERVED_02
                | SETTINGS_RESERVED_03
                | SETTINGS_RESERVED_04
                | SETTINGS_RESERVED_05
        ) {
            return Err(Error::ReservedSettingId(id));
        }
        if self.get(id).is_some() {
            return Err(Error::DuplicateSetting(id));
        }
        if is_boolean_setting(id) && value > 1 {
            return Err(Error::InvalidSettingValue { id, value });
        }
        if is_wt_initial_limit_setting(id) && value > MAX_VARINT {
            return Err(Error::InvalidSettingValue { id, value });
        }
        self.entries.push((id, value));
        Ok(())
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut settings = Self::new();
        let mut offset = 0usize;
        while offset < payload.len() {
            let (id, id_length) =
                decode_varint(&payload[offset..]).map_err(|_| Error::InvalidFramePayload {
                    frame_type: FrameType::Settings.code(),
                })?;
            offset += id_length;
            let (value, value_length) =
                decode_varint(&payload[offset..]).map_err(|_| Error::InvalidFramePayload {
                    frame_type: FrameType::Settings.code(),
                })?;
            offset += value_length;
            settings.insert(id, value)?;
        }
        Ok(settings)
    }

    pub fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        for (id, value) in &self.entries {
            encode_varint(*id, out)?;
            encode_varint(*value, out)?;
        }
        Ok(())
    }

    pub fn frame(&self) -> Result<Frame> {
        let mut payload = Vec::new();
        self.encode(&mut payload)?;
        Ok(Frame::new(FrameType::Settings, payload))
    }

    pub fn max_field_section_size(&self) -> Option<u64> {
        self.get(SETTINGS_MAX_FIELD_SECTION_SIZE)
    }

    pub fn qpack_max_table_capacity(&self) -> Option<u64> {
        self.get(SETTINGS_QPACK_MAX_TABLE_CAPACITY)
    }

    pub fn qpack_blocked_streams(&self) -> Option<u64> {
        self.get(SETTINGS_QPACK_BLOCKED_STREAMS)
    }

    pub fn enable_connect_protocol(&self) -> Option<bool> {
        self.get(SETTINGS_ENABLE_CONNECT_PROTOCOL)
            .map(|value| value != 0)
    }

    pub fn h3_datagram(&self) -> Option<bool> {
        self.get(SETTINGS_H3_DATAGRAM).map(|value| value != 0)
    }

    pub fn wt_enabled(&self) -> Option<bool> {
        self.get(SETTINGS_WT_ENABLED).map(|value| value != 0)
    }

    pub fn wt_initial_max_data(&self) -> Option<u64> {
        self.get(SETTINGS_WT_INITIAL_MAX_DATA)
    }

    pub fn wt_initial_max_streams_bidi(&self) -> Option<u64> {
        self.get(SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI)
    }

    pub fn wt_initial_max_streams_uni(&self) -> Option<u64> {
        self.get(SETTINGS_WT_INITIAL_MAX_STREAMS_UNI)
    }

    pub fn set_qpack_max_table_capacity(&mut self, value: u64) -> Result<()> {
        self.insert(SETTINGS_QPACK_MAX_TABLE_CAPACITY, value)
    }

    pub fn set_max_field_section_size(&mut self, value: u64) -> Result<()> {
        self.insert(SETTINGS_MAX_FIELD_SECTION_SIZE, value)
    }

    pub fn set_qpack_blocked_streams(&mut self, value: u64) -> Result<()> {
        self.insert(SETTINGS_QPACK_BLOCKED_STREAMS, value)
    }

    pub fn set_enable_connect_protocol(&mut self, enabled: bool) -> Result<()> {
        self.insert(
            SETTINGS_ENABLE_CONNECT_PROTOCOL,
            if enabled { 1 } else { 0 },
        )
    }

    pub fn set_h3_datagram(&mut self, enabled: bool) -> Result<()> {
        self.insert(SETTINGS_H3_DATAGRAM, if enabled { 1 } else { 0 })
    }

    pub fn set_wt_enabled(&mut self, enabled: bool) -> Result<()> {
        self.insert(SETTINGS_WT_ENABLED, if enabled { 1 } else { 0 })
    }

    pub fn set_wt_initial_max_data(&mut self, value: u64) -> Result<()> {
        self.insert(SETTINGS_WT_INITIAL_MAX_DATA, value)
    }

    pub fn set_wt_initial_max_streams_bidi(&mut self, value: u64) -> Result<()> {
        self.insert(SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI, value)
    }

    pub fn set_wt_initial_max_streams_uni(&mut self, value: u64) -> Result<()> {
        self.insert(SETTINGS_WT_INITIAL_MAX_STREAMS_UNI, value)
    }
}

fn is_boolean_setting(id: u64) -> bool {
    matches!(
        id,
        SETTINGS_ENABLE_CONNECT_PROTOCOL | SETTINGS_H3_DATAGRAM | SETTINGS_WT_ENABLED
    )
}

fn is_wt_initial_limit_setting(id: u64) -> bool {
    matches!(
        id,
        SETTINGS_WT_INITIAL_MAX_DATA
            | SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI
            | SETTINGS_WT_INITIAL_MAX_STREAMS_UNI
    )
}
