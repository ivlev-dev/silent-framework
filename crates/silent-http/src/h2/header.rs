use bytes::Bytes;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderField {
    pub name: Bytes,
    pub value: Bytes,
}

impl HeaderField {
    pub fn new(name: Bytes, value: Bytes) -> Self {
        Self { name, value }
    }
}

pub trait HeaderDecoder {
    type Error;

    fn decode(&mut self, block: &[u8]) -> Result<Vec<HeaderField>, Self::Error>;
}

pub trait HeaderEncoder {
    type Error;

    fn encode(&mut self, fields: &[HeaderField]) -> Result<Bytes, Self::Error>;
}

pub fn decode_header_block<D: HeaderDecoder>(
    decoder: &mut D,
    block: &[u8],
) -> Result<Vec<HeaderField>, D::Error> {
    decoder.decode(block)
}

pub fn encode_header_block<E: HeaderEncoder>(
    encoder: &mut E,
    fields: &[HeaderField],
) -> Result<Bytes, E::Error> {
    encoder.encode(fields)
}
