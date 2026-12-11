use bytes::Bytes;
use silent_http::{Headers, RequestDecoder, RequestHead};

struct Parsed {
    head: Option<RequestHead>,
    body: Vec<u8>,
    trailers: Option<Headers>,
}

fn drive(input: &[u8], chunk: usize) -> Parsed {
    let mut decoder = RequestDecoder::new();
    let mut head = None;
    let mut body = Vec::new();
    let mut trailers = None;
    let mut complete = false;
    for slice in input.chunks(chunk.max(1)) {
        let progress = decoder.feed(slice).expect("valid input");
        if let Some(parsed) = progress.head {
            head = Some(parsed);
        }
        for part in progress.body {
            body.extend_from_slice(&part);
        }
        if let Some(parsed) = progress.trailers {
            trailers = Some(parsed);
        }
        complete |= progress.complete;
    }
    assert!(complete, "input must complete");
    assert_eq!(decoder.buffered(), 0, "no bytes may remain buffered");
    Parsed {
        head,
        body,
        trailers,
    }
}

const CHUNKED_REQUEST: &[u8] = b"POST /upload HTTP/1.1\r\nHost: example.com\r\nX-Trace: 123\r\n\
Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n4;ext=1\r\ndefg\r\n0\r\nX-Checksum: 42\r\n\r\n";

#[test]
fn one_byte_feeds_match_whole_feed() {
    let whole = drive(CHUNKED_REQUEST, CHUNKED_REQUEST.len());
    for chunk in [1usize, 2, 3, 5, 7, 11, 64] {
        let split = drive(CHUNKED_REQUEST, chunk);
        assert_eq!(
            whole.head.as_ref().map(|head| head.target.clone()),
            split.head.as_ref().map(|head| head.target.clone())
        );
        assert_eq!(whole.body, split.body);
        assert_eq!(
            whole
                .trailers
                .as_ref()
                .and_then(|trailers| trailers.get_str("x-checksum"))
                .map(|value| value.as_bytes().to_vec()),
            split
                .trailers
                .as_ref()
                .and_then(|trailers| trailers.get_str("x-checksum"))
                .map(|value| value.as_bytes().to_vec())
        );
    }
    assert_eq!(whole.body, b"abcdefg");
}

#[test]
fn fixed_body_one_byte_feeds() {
    let input = b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 11\r\n\r\nhello world";
    let parsed = drive(input, 1);
    assert_eq!(parsed.body, b"hello world");
    assert_eq!(
        parsed.head.expect("head").body,
        silent_http::BodyKind::Fixed(11)
    );
}

#[test]
fn split_crlf_boundaries() {
    let mut decoder = RequestDecoder::new();
    let mut complete = false;
    let mut body = Vec::new();
    for byte in
        b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nZ\r\n0\r\n\r\n"
    {
        let progress = decoder.feed(std::slice::from_ref(byte)).expect("byte");
        complete |= progress.complete;
        for part in progress.body {
            body.extend_from_slice(&part);
        }
    }
    assert!(complete);
    assert_eq!(body, b"Z");
}

#[test]
fn empty_feeds_are_idempotent() {
    let mut decoder = RequestDecoder::new();
    assert!(decoder.feed(b"").expect("empty").is_pending());
    let progress = decoder
        .feed(b"GET / HTTP/1.1\r\nHost: a")
        .expect("partial head");
    assert!(progress.is_pending());
    assert!(decoder.feed(b"").expect("empty").is_pending());
    let progress = decoder.feed(b"\r\n\r\n").expect("head end");
    assert!(progress.complete);
    assert!(decoder.feed(b"").expect("empty").is_pending());
}

#[test]
fn head_is_emitted_once_across_feeds() {
    let input = b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\n\r\nabc";
    let mut decoder = RequestDecoder::new();
    let mut heads = 0usize;
    for byte in input {
        let progress = decoder.feed(std::slice::from_ref(byte)).expect("byte");
        if progress.head.is_some() {
            heads += 1;
        }
    }
    assert_eq!(heads, 1);
}

#[test]
fn large_pipelined_stream_with_small_feeds() {
    let mut stream = Vec::new();
    for index in 0..16 {
        stream.extend_from_slice(
            format!("GET /{index} HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\n\r\n").as_bytes(),
        );
    }
    let mut decoder = RequestDecoder::new();
    let mut seen = Vec::new();
    for slice in stream.chunks(3) {
        let progress = decoder.feed(slice).expect("stream");
        if let Some(head) = progress.head {
            seen.push(head.target);
        }
        while decoder.buffered() > 0 && !decoder.is_tunnel() {
            let progress = decoder.poll().expect("pipeline");
            let pending = progress.is_pending();
            if let Some(head) = progress.head {
                seen.push(head.target);
            }
            if pending {
                break;
            }
        }
    }
    assert_eq!(seen.len(), 16);
    for (index, target) in seen.iter().enumerate() {
        assert_eq!(
            target,
            &Bytes::from(format!("/{index}").into_bytes()),
            "request order must be preserved"
        );
    }
}
