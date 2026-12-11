use core::fmt;

pub type Result<T> = core::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Incomplete,
    InvalidIntegerPrefix(u8),
    IntegerOverflow,
    StringTooLong,
    HuffmanEos,
    HuffmanInvalidCode,
    HuffmanPadding,
    StaticIndexOutOfRange(u64),
    DynamicIndexOutOfRange(u64),
    PostBaseIndexOutOfRange(u64),
    EvictedIndex(u64),
    EntryTooLarge { size: usize, capacity: usize },
    CapacityLimitExceeded { limit: usize, requested: usize },
    EvictionBlocked,
    InsertCountOverflow,
    InvalidInstruction,
    InvalidRequiredInsertCount,
    InvalidBase,
    Blocked { required: u64, available: u64 },
    TooManyBlockedStreams { limit: u64 },
    UnknownStream(u64),
    ZeroIncrement,
    IncrementOverflow { known: u64, insert_count: u64 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => f.write_str("incomplete input"),
            Self::InvalidIntegerPrefix(prefix) => {
                write!(f, "invalid integer prefix: {prefix}")
            }
            Self::IntegerOverflow => f.write_str("integer overflow"),
            Self::StringTooLong => f.write_str("string length does not fit in memory"),
            Self::HuffmanEos => f.write_str("huffman decoded the end-of-string symbol"),
            Self::HuffmanInvalidCode => f.write_str("invalid huffman code"),
            Self::HuffmanPadding => f.write_str("invalid huffman padding"),
            Self::StaticIndexOutOfRange(index) => {
                write!(f, "static table index out of range: {index}")
            }
            Self::DynamicIndexOutOfRange(index) => {
                write!(f, "dynamic table index out of range: {index}")
            }
            Self::PostBaseIndexOutOfRange(index) => {
                write!(f, "post-base index out of range: {index}")
            }
            Self::EvictedIndex(index) => {
                write!(f, "dynamic table entry was evicted: {index}")
            }
            Self::EntryTooLarge { size, capacity } => {
                write!(
                    f,
                    "dynamic table entry of {size} bytes exceeds capacity {capacity}"
                )
            }
            Self::CapacityLimitExceeded { limit, requested } => {
                write!(
                    f,
                    "dynamic table capacity {requested} exceeds limit {limit}"
                )
            }
            Self::EvictionBlocked => f.write_str("dynamic table eviction is blocked"),
            Self::InsertCountOverflow => f.write_str("insert count overflow"),
            Self::InvalidInstruction => f.write_str("invalid qpack instruction"),
            Self::InvalidRequiredInsertCount => {
                f.write_str("invalid required insert count encoding")
            }
            Self::InvalidBase => f.write_str("invalid field section base"),
            Self::Blocked {
                required,
                available,
            } => write!(
                f,
                "field section is blocked: required insert count {required}, available {available}"
            ),
            Self::TooManyBlockedStreams { limit } => {
                write!(f, "blocked stream limit exceeded: {limit}")
            }
            Self::UnknownStream(stream_id) => {
                write!(f, "unknown stream id: {stream_id}")
            }
            Self::ZeroIncrement => f.write_str("insert count increment of zero"),
            Self::IncrementOverflow {
                known,
                insert_count,
            } => write!(
                f,
                "insert count increment overflows known received count {known} above {insert_count}"
            ),
        }
    }
}

impl std::error::Error for Error {}
