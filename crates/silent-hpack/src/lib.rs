#![forbid(unsafe_code)]

pub mod decoder;
pub mod dynamic_table;
pub mod encoder;
pub mod error;
pub mod field;
pub mod huffman;
pub mod int;
pub mod limits;
pub mod static_table;
pub mod string;

pub use decoder::Decoder;
pub use dynamic_table::DynamicTable;
pub use encoder::Encoder;
pub use error::{Error, Result};
pub use field::{HeaderField, HeaderList, Indexing};
pub use limits::Limits;
pub use static_table::StaticEntry;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
