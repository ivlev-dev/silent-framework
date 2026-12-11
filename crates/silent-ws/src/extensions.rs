use crate::error::WsError;

pub const MIN_WINDOW_BITS: u8 = 8;
pub const MAX_WINDOW_BITS: u8 = 15;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerMessageDeflateConfig {
    pub server_max_window_bits: Option<u8>,
    pub client_max_window_bits: Option<u8>,
    pub server_no_context_takeover: bool,
    pub client_no_context_takeover: bool,
}

impl PerMessageDeflateConfig {
    pub fn validate(&self) -> Result<(), WsError> {
        if let Some(bits) = self.server_max_window_bits {
            validate_window_bits(bits, "server_max_window_bits")?;
        }
        if let Some(bits) = self.client_max_window_bits {
            validate_window_bits(bits, "client_max_window_bits")?;
        }
        Ok(())
    }

    pub const fn server_window_bits(&self) -> u8 {
        match self.server_max_window_bits {
            Some(bits) => bits,
            None => MAX_WINDOW_BITS,
        }
    }

    pub const fn client_window_bits(&self) -> u8 {
        match self.client_max_window_bits {
            Some(bits) => bits,
            None => MAX_WINDOW_BITS,
        }
    }
}

fn validate_window_bits(bits: u8, name: &'static str) -> Result<(), WsError> {
    if (MIN_WINDOW_BITS..=MAX_WINDOW_BITS).contains(&bits) {
        Ok(())
    } else if name == "server_max_window_bits" {
        Err(WsError::InvalidConfig(
            "server_max_window_bits must be between 8 and 15",
        ))
    } else {
        Err(WsError::InvalidConfig(
            "client_max_window_bits must be between 8 and 15",
        ))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Extensions {
    pub permessage_deflate: Option<PerMessageDeflateConfig>,
}

impl Extensions {
    pub fn is_empty(self) -> bool {
        self.permessage_deflate.is_none()
    }
}
