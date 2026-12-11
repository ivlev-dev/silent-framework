#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_body_bytes: usize,
    pub max_depth: usize,
    pub max_properties: usize,
    pub max_value_bytes: usize,
    pub max_header_bytes: usize,
    pub max_if_conditions: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_body_bytes: 1024 * 1024,
            max_depth: 32,
            max_properties: 256,
            max_value_bytes: 256 * 1024,
            max_header_bytes: 8 * 1024,
            max_if_conditions: 256,
        }
    }
}
