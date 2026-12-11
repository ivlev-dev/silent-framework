#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_header_list_size: usize,
    pub max_header_count: usize,
    pub max_table_size: usize,
    pub max_string_size: usize,
    pub max_block_size: usize,
}

impl Limits {
    pub const DEFAULT_MAX_HEADER_LIST_SIZE: usize = 16 * 1024;
    pub const DEFAULT_MAX_HEADER_COUNT: usize = 256;
    pub const DEFAULT_MAX_TABLE_SIZE: usize = 4096;
    pub const DEFAULT_MAX_STRING_SIZE: usize = 16 * 1024;
    pub const DEFAULT_MAX_BLOCK_SIZE: usize = 64 * 1024;
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_header_list_size: Self::DEFAULT_MAX_HEADER_LIST_SIZE,
            max_header_count: Self::DEFAULT_MAX_HEADER_COUNT,
            max_table_size: Self::DEFAULT_MAX_TABLE_SIZE,
            max_string_size: Self::DEFAULT_MAX_STRING_SIZE,
            max_block_size: Self::DEFAULT_MAX_BLOCK_SIZE,
        }
    }
}
