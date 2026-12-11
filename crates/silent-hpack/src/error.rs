use core::fmt;

pub type Result<T> = core::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Incomplete,
    InvalidIntegerPrefix(u8),
    IntegerOverflow,
    InvalidHuffmanCode,
    HuffmanEos,
    HuffmanPadding,
    StaticIndexOutOfRange(u64),
    DynamicIndexOutOfRange(u64),
    InvalidIndex(u64),
    TableSizeLimitExceeded { requested: usize, limit: usize },
    TableSizeUpdateNotAllowed,
    StringTooLong { limit: usize, actual: usize },
    HeaderListTooLarge { limit: usize, actual: usize },
    TooManyHeaders { limit: usize },
    BufferTooLarge { limit: usize },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => f.write_str("incomplete input"),
            Self::InvalidIntegerPrefix(prefix) => {
                write!(f, "invalid integer prefix: {prefix}")
            }
            Self::IntegerOverflow => f.write_str("integer overflow"),
            Self::InvalidHuffmanCode => f.write_str("invalid huffman code"),
            Self::HuffmanEos => f.write_str("huffman decoded the end-of-string symbol"),
            Self::HuffmanPadding => f.write_str("invalid huffman padding"),
            Self::StaticIndexOutOfRange(index) => {
                write!(f, "static table index out of range: {index}")
            }
            Self::DynamicIndexOutOfRange(index) => {
                write!(f, "dynamic table index out of range: {index}")
            }
            Self::InvalidIndex(index) => {
                write!(f, "invalid header field index: {index}")
            }
            Self::TableSizeLimitExceeded { requested, limit } => {
                write!(f, "dynamic table size {requested} exceeds limit {limit}")
            }
            Self::TableSizeUpdateNotAllowed => {
                f.write_str("dynamic table size update is not at the start of the block")
            }
            Self::StringTooLong { limit, actual } => {
                write!(f, "string of {actual} bytes exceeds limit {limit}")
            }
            Self::HeaderListTooLarge { limit, actual } => {
                write!(f, "header list of {actual} bytes exceeds limit {limit}")
            }
            Self::TooManyHeaders { limit } => {
                write!(f, "header list exceeds {limit} fields")
            }
            Self::BufferTooLarge { limit } => {
                write!(f, "buffered header block exceeds {limit} bytes")
            }
        }
    }
}

impl std::error::Error for Error {}
