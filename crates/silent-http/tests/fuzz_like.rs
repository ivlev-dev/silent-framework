use std::panic::{catch_unwind, AssertUnwindSafe};

use bytes::Bytes;
use silent_http::{
    BodyKind, Headers, Limits, Method, RequestContext, RequestDecoder, ResponseEncoder,
    ResponseHead, StatusCode, Version,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut state = self.0;
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        self.0 = state;
        state
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next_u64() & 0xff) as u8).collect()
    }
}

fn feed_in_chunks(decoder: &mut RequestDecoder, data: &[u8], sizes: &[usize]) {
    let mut offset = 0;
    let mut index = 0;
    while offset < data.len() {
        let take = sizes[index % sizes.len()].min(data.len() - offset);
        let _ = decoder.feed(&data[offset..offset + take]);
        offset += take;
        index += 1;
    }
    let _ = decoder.feed(b"");
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng::new(0x1234_5678_9abc_def0);
    for case in 0..4000 {
        let length = rng.below(400);
        let data = rng.bytes(length);
        let sizes: Vec<usize> = (0..8).map(|_| 1 + rng.below(31)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = RequestDecoder::new();
            feed_in_chunks(&mut decoder, &data, &sizes);
        }));
        assert!(result.is_ok(), "panic on random case {case}");
    }
}

#[test]
fn random_bytes_under_tiny_limits_never_panic() {
    let mut rng = Rng::new(0x0f0f_0f0f_aaaa_5555);
    let limits = Limits {
        max_request_line: 8,
        max_header_count: 2,
        max_header_bytes: 16,
        max_body_bytes: 16,
        max_chunk_bytes: 8,
        max_chunk_line: 8,
        max_trailer_bytes: 8,
        require_host: true,
    };
    for case in 0..2000 {
        let length = rng.below(200);
        let data = rng.bytes(length);
        let sizes: Vec<usize> = (0..4).map(|_| 1 + rng.below(13)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = RequestDecoder::with_limits(limits);
            feed_in_chunks(&mut decoder, &data, &sizes);
        }));
        assert!(result.is_ok(), "panic on tiny-limit case {case}");
    }
}

#[test]
fn random_chunked_bodies_never_panic() {
    let mut rng = Rng::new(0xdead_beef_cafe_1234);
    let prefixes: [&[u8]; 2] = [
        b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 32\r\n\r\n",
    ];
    for case in 0..3000 {
        let prefix = prefixes[rng.below(prefixes.len())];
        let mut data = Vec::from(prefix);
        let extra = rng.below(160);
        data.extend_from_slice(&rng.bytes(extra));
        let sizes: Vec<usize> = (0..5).map(|_| 1 + rng.below(17)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = RequestDecoder::new();
            feed_in_chunks(&mut decoder, &data, &sizes);
        }));
        assert!(result.is_ok(), "panic on chunked case {case}");
    }
}

#[test]
fn random_headers_never_panic() {
    let mut rng = Rng::new(0xabcd_ef01_2345_6789);
    let alphabet = b"!#$%&'*+-.^_`|~0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    for case in 0..2000 {
        let mut data = Vec::from(&b"GET / HTTP/1.1\r\nHost: a\r\n"[..]);
        let header_count = rng.below(8);
        for _ in 0..header_count {
            let name_len = 1 + rng.below(8);
            for _ in 0..name_len {
                data.push(alphabet[rng.below(alphabet.len())]);
            }
            data.extend_from_slice(b": ");
            let value_len = rng.below(16);
            for _ in 0..value_len {
                let byte = rng.bytes(1)[0];
                if byte >= 0x20 && byte != 0x7f {
                    data.push(byte);
                }
            }
            data.extend_from_slice(b"\r\n");
        }
        data.extend_from_slice(b"\r\n");
        let sizes: Vec<usize> = (0..4).map(|_| 1 + rng.below(19)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = RequestDecoder::new();
            feed_in_chunks(&mut decoder, &data, &sizes);
        }));
        assert!(result.is_ok(), "panic on header case {case}");
    }
}

#[test]
fn random_responses_never_panic() {
    let methods = [
        Method::Get,
        Method::Head,
        Method::Post,
        Method::Connect,
        Method::Options,
    ];
    let mut rng = Rng::new(0x5555_aaaa_1111_2222);
    for case in 0..2000 {
        let method = methods[rng.below(methods.len())].clone();
        let version = if rng.below(2) == 0 {
            Version::Http10
        } else {
            Version::Http11
        };
        let status = StatusCode::from_u16(100 + rng.below(500) as u16).unwrap_or(StatusCode::OK);
        let body_choice = rng.below(3);
        let body_length = rng.below(64);
        let plan = match body_choice {
            0 => BodyKind::None,
            1 => BodyKind::Fixed(body_length as u64),
            _ => BodyKind::Chunked,
        };
        let payload = rng.bytes(body_length);
        let sizes: Vec<usize> = (0..4).map(|_| 1 + rng.below(17)).collect();
        let context = RequestContext {
            method,
            version,
            keep_alive: rng_seed_bit(case),
        };
        let result = catch_unwind(AssertUnwindSafe(move || {
            let mut encoder = ResponseEncoder::new(context);
            let head = ResponseHead::new(status)
                .header("X-Case", "value")
                .unwrap_or_else(|_| ResponseHead::new(status));
            let _ = encoder.start(head, plan);
            let mut offset = 0;
            let mut index = 0;
            while offset < payload.len() {
                let take = sizes[index % sizes.len()].min(payload.len() - offset);
                let chunk = Bytes::copy_from_slice(&payload[offset..offset + take]);
                let _ = encoder.write(chunk);
                offset += take;
                index += 1;
            }
            let _ = encoder.finish(&Headers::new());
            let _ = encoder.take_output();
        }));
        assert!(result.is_ok(), "panic on response case {case}");
    }
}

fn rng_seed_bit(case: usize) -> bool {
    case.is_multiple_of(2)
}
