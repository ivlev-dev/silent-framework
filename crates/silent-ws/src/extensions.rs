#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerMessageDeflateConfig {
    pub server_max_window_bits: Option<u8>,
    pub client_max_window_bits: Option<u8>,
    pub server_no_context_takeover: bool,
    pub client_no_context_takeover: bool,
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
