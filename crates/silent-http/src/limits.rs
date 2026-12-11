#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_request_line: usize,
    pub max_header_count: usize,
    pub max_header_bytes: usize,
    pub max_body_bytes: u64,
    pub max_chunk_bytes: u64,
    pub max_chunk_line: usize,
    pub max_trailer_bytes: usize,
    pub require_host: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_request_line: 8 * 1024,
            max_header_count: 100,
            max_header_bytes: 64 * 1024,
            max_body_bytes: 16 * 1024 * 1024,
            max_chunk_bytes: 1024 * 1024,
            max_chunk_line: 4 * 1024,
            max_trailer_bytes: 16 * 1024,
            require_host: true,
        }
    }
}
