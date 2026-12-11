#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_frame_size: usize,
    pub max_header_block: usize,
    pub max_control_buffer: usize,
    pub max_request_body: usize,
    pub max_streams: usize,
    pub max_qpack_table_capacity: usize,
    pub max_blocked_streams: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_size: 1 << 20,
            max_header_block: 1 << 18,
            max_control_buffer: (1 << 20) + 16,
            max_request_body: 1 << 23,
            max_streams: 1024,
            max_qpack_table_capacity: 4096,
            max_blocked_streams: 100,
        }
    }
}

impl Limits {
    pub fn new() -> Self {
        Self::default()
    }
}
