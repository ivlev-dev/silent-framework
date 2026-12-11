use crate::h2::error::{H2Error, H2Result};
use crate::h2::frame::{FRAME_HEADER_LEN, MAX_FRAME_SIZE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H2Limits {
    pub max_frame_size: u32,
    pub max_header_block_size: usize,
    pub max_concurrent_streams: u32,
    pub max_continuations: usize,
    pub max_buffered_bytes: usize,
}

impl Default for H2Limits {
    fn default() -> Self {
        Self {
            max_frame_size: 16_384,
            max_header_block_size: 64 * 1024,
            max_concurrent_streams: 100,
            max_continuations: 16,
            max_buffered_bytes: 1024 * 1024,
        }
    }
}

impl H2Limits {
    pub fn validate(&self) -> H2Result<()> {
        if self.max_frame_size < 16_384 || self.max_frame_size > MAX_FRAME_SIZE {
            return Err(H2Error::InvalidSetting {
                id: crate::h2::settings::setting_id::MAX_FRAME_SIZE,
                value: self.max_frame_size,
            });
        }
        if self.max_header_block_size == 0
            || self.max_continuations == 0
            || self.max_buffered_bytes < self.max_frame_size as usize + FRAME_HEADER_LEN
        {
            return Err(H2Error::InvalidLimits);
        }
        Ok(())
    }
}
