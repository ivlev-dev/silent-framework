use crate::h2::error::{H2Error, H2Result};
use crate::h2::settings::MAX_WINDOW_SIZE;

pub const DEFAULT_WINDOW: u32 = 65_535;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowControl {
    connection_send: i64,
    connection_recv: i64,
    initial_send: u32,
    initial_recv: u32,
}

impl Default for FlowControl {
    fn default() -> Self {
        Self::new()
    }
}

impl FlowControl {
    pub fn new() -> Self {
        Self::with_windows(DEFAULT_WINDOW, DEFAULT_WINDOW)
    }

    pub fn with_windows(initial_send: u32, initial_recv: u32) -> Self {
        Self {
            connection_send: i64::from(DEFAULT_WINDOW),
            connection_recv: i64::from(DEFAULT_WINDOW),
            initial_send,
            initial_recv,
        }
    }

    pub fn connection_send(&self) -> i64 {
        self.connection_send
    }

    pub fn connection_recv(&self) -> i64 {
        self.connection_recv
    }

    pub fn initial_send(&self) -> u32 {
        self.initial_send
    }

    pub fn initial_recv(&self) -> u32 {
        self.initial_recv
    }

    pub fn take_send(&mut self, amount: usize) -> H2Result<()> {
        take(&mut self.connection_send, amount, None)
    }

    pub fn take_recv(&mut self, amount: usize) -> H2Result<()> {
        take(&mut self.connection_recv, amount, None)
    }

    pub fn update_send(&mut self, increment: u32) -> H2Result<()> {
        update(&mut self.connection_send, increment, None)
    }

    pub fn update_recv(&mut self, increment: u32) -> H2Result<()> {
        update(&mut self.connection_recv, increment, None)
    }

    pub fn set_initial_send(&mut self, value: u32) -> H2Result<i64> {
        if value > MAX_WINDOW_SIZE {
            return Err(H2Error::InvalidSetting {
                id: crate::h2::settings::setting_id::INITIAL_WINDOW_SIZE,
                value,
            });
        }
        let delta = i64::from(value) - i64::from(self.initial_send);
        self.initial_send = value;
        Ok(delta)
    }

    pub fn set_initial_recv(&mut self, value: u32) -> H2Result<i64> {
        if value > MAX_WINDOW_SIZE {
            return Err(H2Error::InvalidSetting {
                id: crate::h2::settings::setting_id::INITIAL_WINDOW_SIZE,
                value,
            });
        }
        let delta = i64::from(value) - i64::from(self.initial_recv);
        self.initial_recv = value;
        Ok(delta)
    }
}

pub fn take(window: &mut i64, amount: usize, stream_id: Option<u32>) -> H2Result<()> {
    let requested = i64::try_from(amount).map_err(|_| H2Error::FlowControlExceeded {
        stream_id,
        window: *window,
        size: amount,
    })?;
    if requested > *window {
        return Err(H2Error::FlowControlExceeded {
            stream_id,
            window: *window,
            size: amount,
        });
    }
    *window -= requested;
    Ok(())
}

pub fn update(window: &mut i64, increment: u32, stream_id: Option<u32>) -> H2Result<()> {
    if increment == 0 {
        return Err(H2Error::ZeroWindowUpdate);
    }
    if increment > MAX_WINDOW_SIZE {
        return Err(H2Error::InvalidWindowUpdate { increment });
    }
    let next = window
        .checked_add(i64::from(increment))
        .ok_or(H2Error::WindowOverflow {
            stream_id,
            window: *window,
        })?;
    if next > i64::from(MAX_WINDOW_SIZE) {
        return Err(H2Error::WindowOverflow {
            stream_id,
            window: next,
        });
    }
    *window = next;
    Ok(())
}

pub fn adjust(window: i64, delta: i64, stream_id: Option<u32>) -> H2Result<i64> {
    let next = window
        .checked_add(delta)
        .ok_or(H2Error::WindowOverflow { stream_id, window })?;
    if next > i64::from(MAX_WINDOW_SIZE) {
        return Err(H2Error::WindowOverflow {
            stream_id,
            window: next,
        });
    }
    Ok(next)
}
