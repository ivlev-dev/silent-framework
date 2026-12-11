use silent_h3::{Field, Frame};

pub fn request_fields() -> Vec<Field> {
    vec![
        Field::new(":method", "GET"),
        Field::new(":scheme", "https"),
        Field::new(":authority", "example.com"),
        Field::new(":path", "/index.html"),
        Field::new("user-agent", "silent-h3"),
    ]
}

pub fn response_fields() -> Vec<Field> {
    vec![
        Field::new(":status", "200"),
        Field::new("content-type", "text/plain"),
    ]
}

pub fn trailer_fields() -> Vec<Field> {
    vec![Field::new("x-checksum", "abc123")]
}

pub fn frame_bytes(frame: &Frame) -> Vec<u8> {
    let mut bytes = Vec::new();
    frame.encode(&mut bytes).unwrap();
    bytes
}

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    pub fn byte(&mut self) -> u8 {
        (self.next() >> 32) as u8
    }

    pub fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next() as usize) % bound
        }
    }
}
