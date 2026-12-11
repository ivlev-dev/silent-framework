use silent_ws::{Event, Role, WsCodec, WsConfig};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
}

fn codec(role: Role) -> WsCodec {
    WsCodec::new(role, WsConfig::default()).expect("default config is valid")
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng::new(0x5EED);
    for _ in 0..2_000 {
        let length = rng.below(160);
        let bytes: Vec<u8> = (0..length).map(|_| (rng.next() & 0xFF) as u8).collect();
        for role in [Role::Server, Role::Client] {
            let mut codec = codec(role);
            let _ = codec.feed(&bytes);
        }
    }
}

#[test]
fn random_chunks_of_random_bytes_never_panic() {
    let mut rng = Rng::new(0xABCD_1234);
    for _ in 0..500 {
        let length = rng.below(64);
        let bytes: Vec<u8> = (0..length).map(|_| (rng.next() & 0xFF) as u8).collect();
        let mut codec = codec(Role::Server);
        let mut offset = 0;
        while offset < bytes.len() {
            let chunk = rng.below(8).max(1);
            let end = offset.saturating_add(chunk).min(bytes.len());
            if codec.feed(&bytes[offset..end]).is_err() {
                break;
            }
            offset = end;
        }
    }
}

#[test]
fn mutated_valid_stream_never_panics() {
    let mut client = codec(Role::Client);
    let mut stream = client.encode_text("mutation target").expect("encode");
    stream.extend_from_slice(&client.encode_binary(&[1, 2, 3, 4]).expect("encode"));
    stream.extend_from_slice(&client.encode_ping(b"ping").expect("encode"));

    let mut rng = Rng::new(0xF00D);
    for _ in 0..1_000 {
        let mut mutated = stream.clone();
        if !mutated.is_empty() {
            let index = rng.below(mutated.len());
            mutated[index] ^= 1 << (rng.below(8) as u8);
        }
        let mut server = codec(Role::Server);
        let _ = server.feed(&mutated);
    }
}

#[test]
fn random_chunking_of_valid_stream_preserves_events() {
    let mut client = codec(Role::Client);
    let mut stream = client.encode_text("first").expect("encode");
    stream.extend_from_slice(&client.encode_binary(&[9, 8, 7]).expect("encode"));
    stream.extend_from_slice(&client.encode_ping(b"p").expect("encode"));

    let expected = vec![
        Event::Text("first".to_owned()),
        Event::Binary(vec![9, 8, 7]),
        Event::Ping(b"p".to_vec()),
    ];

    let mut rng = Rng::new(42);
    for _ in 0..200 {
        let mut server = codec(Role::Server);
        let mut offset = 0;
        let mut events = Vec::new();
        while offset < stream.len() {
            let chunk = rng.below(6).max(1);
            let end = offset.saturating_add(chunk).min(stream.len());
            events.extend(server.feed(&stream[offset..end]).expect("valid stream"));
            offset = end;
        }
        assert_eq!(events, expected);
    }
}

#[test]
fn random_headers_never_panic() {
    let mut rng = Rng::new(0x7777);
    for _ in 0..500 {
        let length = rng.below(48);
        let mut bytes = b"GET / HTTP/1.1\r\n".to_vec();
        for _ in 0..length {
            bytes.push((rng.next() & 0xFF) as u8);
        }
        let _ = silent_ws::HandshakeRequest::parse(&bytes);
    }
}

#[test]
fn masking_roundtrip_with_random_masks() {
    use silent_ws::apply_mask;

    let mut rng = Rng::new(0x1234_5678);
    for _ in 0..500 {
        let length = rng.below(300);
        let mut payload: Vec<u8> = (0..length).map(|_| (rng.next() & 0xFF) as u8).collect();
        let mask = [
            (rng.next() & 0xFF) as u8,
            (rng.next() & 0xFF) as u8,
            (rng.next() & 0xFF) as u8,
            (rng.next() & 0xFF) as u8,
        ];
        let original = payload.clone();
        apply_mask(&mut payload, mask);
        apply_mask(&mut payload, mask);
        assert_eq!(payload, original);
    }
}
