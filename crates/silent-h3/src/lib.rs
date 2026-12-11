#![forbid(unsafe_code)]

mod decoder;
mod dynamic_table;
mod encoder;
mod error;
mod field;
mod http3;
mod huffman;
mod instructions;
mod int;
mod static_table;
mod wire;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use decoder::{Decoder, FieldSection};
pub use dynamic_table::{DynamicEntry, DynamicTable};
pub use encoder::{Encoder, NameRef};
pub use error::{Error, Result};
pub use field::{
    decode_required_insert_count, encode_required_insert_count, max_entries, Field, FieldLine,
    FieldSectionPrefix,
};
pub use http3::*;
pub use huffman::{
    decode as huffman_decode, encode as huffman_encode, encoded_len as huffman_encoded_len,
};
pub use instructions::{DecoderInstruction, EncoderInstruction};
pub use int::{decode_integer, encode_integer, encode_integer_prefixed, encoded_integer_len};
pub use static_table::{
    find_exact as static_find_exact, find_name as static_find_name, get as static_get, StaticEntry,
    STATIC_TABLE,
};
pub use wire::{decode_string, encode_string, encode_string_best, Reader};
