use bytes::Bytes;
use silent_http::h2::{
    ContinuationFrame, Event, Frame, H2Error, H2Limits, HeadersFrame, StreamState,
};

use crate::common::{frame_bytes, start_pair, start_pair_with};

fn headers_frame(stream_id: u32, block: &'static [u8], end_headers: bool) -> Bytes {
    frame_bytes(&Frame::Headers(HeadersFrame {
        stream_id,
        end_stream: false,
        end_headers,
        priority: None,
        block: Bytes::from_static(block),
        padding: None,
    }))
}

fn continuation_frame(stream_id: u32, block: &'static [u8], end_headers: bool) -> Bytes {
    frame_bytes(&Frame::Continuation(ContinuationFrame {
        stream_id,
        end_headers,
        block: Bytes::from_static(block),
    }))
}

#[test]
fn header_block_is_reassembled_from_continuations() {
    let (mut client, mut server) = start_pair();
    let block = Bytes::from(vec![0x82u8; 20_000]);
    client
        .send_headers(1, block.clone(), false)
        .expect("headers");
    let events = server.feed(&client.take_output()).expect("headers");
    assert_eq!(events.len(), 1);
    match &events[0] {
        Event::Headers {
            stream_id: 1,
            end_stream: false,
            header_block,
        } => assert_eq!(header_block, &block),
        other => panic!("unexpected event {other:?}"),
    }
    assert_eq!(server.stream(1).expect("stream").state(), StreamState::Open);
}

#[test]
fn interleaved_frame_between_header_fragments_is_rejected() {
    let (_client, mut server) = start_pair();
    let mut input = Vec::from(headers_frame(1, b"a", false).as_ref());
    input.extend_from_slice(
        frame_bytes(&Frame::Ping(silent_http::h2::PingFrame {
            ack: false,
            opaque: *b"12345678",
        }))
        .as_ref(),
    );
    assert_eq!(
        server.feed(&input),
        Err(H2Error::UnexpectedFrame {
            expected: "CONTINUATION",
            actual: "PING",
        })
    );
}

#[test]
fn continuation_limit_is_enforced() {
    let limits = H2Limits {
        max_continuations: 2,
        ..H2Limits::default()
    };
    let (_client, mut server) = start_pair_with(H2Limits::default(), limits);
    let mut input = Vec::from(headers_frame(1, b"a", false).as_ref());
    input.extend_from_slice(continuation_frame(1, b"b", false).as_ref());
    input.extend_from_slice(continuation_frame(1, b"c", false).as_ref());
    input.extend_from_slice(continuation_frame(1, b"d", true).as_ref());
    assert_eq!(
        server.feed(&input),
        Err(H2Error::TooManyContinuations { limit: 2 })
    );
}

#[test]
fn header_block_size_limit_is_enforced() {
    let limits = H2Limits {
        max_header_block_size: 8,
        ..H2Limits::default()
    };
    let (_client, mut server) = start_pair_with(H2Limits::default(), limits);
    let input = headers_frame(1, b"123456789", true);
    assert_eq!(
        server.feed(&input),
        Err(H2Error::HeaderBlockTooLarge { size: 9, max: 8 })
    );
}

#[test]
fn continuation_without_headers_is_rejected() {
    let (_client, mut server) = start_pair();
    let input = continuation_frame(1, b"a", true);
    assert_eq!(
        server.feed(&input),
        Err(H2Error::UnexpectedFrame {
            expected: "HEADERS",
            actual: "CONTINUATION",
        })
    );
}

#[test]
fn continuation_on_another_stream_is_rejected() {
    let (_client, mut server) = start_pair();
    let mut input = Vec::from(headers_frame(1, b"a", false).as_ref());
    input.extend_from_slice(continuation_frame(3, b"b", true).as_ref());
    assert_eq!(
        server.feed(&input),
        Err(H2Error::UnexpectedFrame {
            expected: "CONTINUATION on the same stream",
            actual: "CONTINUATION on another stream",
        })
    );
}

#[test]
fn empty_continuation_completes_header_block() {
    let (_client, mut server) = start_pair();
    let mut input = Vec::from(headers_frame(1, b"x", false).as_ref());
    input.extend_from_slice(continuation_frame(1, b"", true).as_ref());
    let events = server.feed(&input).expect("headers");
    assert_eq!(
        events,
        vec![Event::Headers {
            stream_id: 1,
            end_stream: false,
            header_block: Bytes::from_static(b"x"),
        }]
    );
}

#[test]
fn continuation_after_end_headers_is_rejected() {
    let (_client, mut server) = start_pair();
    let mut input = Vec::from(headers_frame(1, b"x", true).as_ref());
    input.extend_from_slice(continuation_frame(1, b"y", true).as_ref());
    assert_eq!(
        server.feed(&input),
        Err(H2Error::UnexpectedFrame {
            expected: "HEADERS",
            actual: "CONTINUATION",
        })
    );
}
