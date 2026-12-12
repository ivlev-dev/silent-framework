use bytes::Bytes;
use silent_http::{
    BodyKind, Headers, Method, RequestContext, ResponseEncoder, ResponseHead, StatusCode, Version,
};

fn context(method: Method, version: Version, keep_alive: bool) -> RequestContext {
    RequestContext {
        method,
        version,
        keep_alive,
    }
}

fn concat(segments: Vec<Bytes>) -> Vec<u8> {
    segments
        .iter()
        .flat_map(|segment| segment.iter().copied())
        .collect()
}

fn finish(encoder: &mut ResponseEncoder) -> String {
    String::from_utf8(concat(encoder.take_output())).expect("response must be ascii")
}

#[test]
fn fixed_response() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    let head = ResponseHead::new(StatusCode::OK)
        .header("Content-Type", "text/plain")
        .expect("header");
    encoder.start(head, BodyKind::Fixed(5)).expect("start");
    encoder.write(Bytes::from_static(b"hello")).expect("body");
    encoder.finish(&Headers::new()).expect("finish");

    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\n\r\nhello"
    );
    assert!(encoder.keep_alive());
    assert!(encoder.is_done());
}

#[test]
fn inline_fixed_body_is_single_segment() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Fixed(5))
        .expect("start");
    encoder.write_inline(b"hello").expect("body");
    encoder.finish(&Headers::new()).expect("finish");

    let (head, body) = encoder.fixed_output().expect("fixed output");
    assert_eq!(head, b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhello");
    assert!(body.is_empty());
    assert!(encoder.keep_alive());
}

#[test]
fn inline_body_is_rejected_for_chunked() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Chunked)
        .expect("start");
    assert!(encoder.write_inline(b"hello").is_err());
}

#[test]
fn fixed_segments_keep_head_first() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Fixed(5))
        .expect("start");
    assert_eq!(encoder.pending_segments(), 1);
    let head = encoder.next_segment().expect("head");
    assert!(head.starts_with(b"HTTP/1.1 200 OK\r\n"));
    encoder.write(Bytes::from_static(b"hello")).expect("body");
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        encoder.next_segment().expect("body"),
        Bytes::from_static(b"hello")
    );
    assert_eq!(encoder.pending_segments(), 0);
    assert!(encoder.next_segment().is_none());
}

#[test]
fn http10_keep_alive_headers() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http10, true));
    let mut head = ResponseHead::new(StatusCode::OK);
    head.version = Version::Http10;
    encoder.start(head, BodyKind::None).expect("start");
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.0 200 OK\r\ncontent-length: 0\r\nconnection: keep-alive\r\n\r\n"
    );
}

#[test]
fn connection_close_is_written() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, false));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::None)
        .expect("start");
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    );
    assert!(!encoder.keep_alive());
}

#[test]
fn chunked_response_with_trailers() {
    let mut encoder = ResponseEncoder::new(context(Method::Post, Version::Http11, true));
    let head = ResponseHead::new(StatusCode::OK)
        .header("Content-Type", "text/plain")
        .expect("header");
    encoder.start(head, BodyKind::Chunked).expect("start");
    encoder.write(Bytes::from_static(b"hello")).expect("first");
    encoder
        .write(Bytes::from_static(b" world"))
        .expect("second");
    let mut trailers = Headers::new();
    trailers.append_str("X-Checksum", "abc").expect("trailer");
    encoder.finish(&trailers).expect("finish");

    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ntransfer-encoding: chunked\r\n\r\n\
5\r\nhello\r\n6\r\n world\r\n0\r\nx-checksum: abc\r\n\r\n"
    );
}

#[test]
fn empty_chunk_writes_are_ignored() {
    let mut encoder = ResponseEncoder::new(context(Method::Post, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Chunked)
        .expect("start");
    encoder.write(Bytes::new()).expect("empty");
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n0\r\n\r\n"
    );
}

#[test]
fn head_response_has_length_but_no_body() {
    let mut encoder = ResponseEncoder::new(context(Method::Head, Version::Http11, true));
    let head = ResponseHead::new(StatusCode::OK)
        .header("Content-Type", "text/plain")
        .expect("header");
    encoder.start(head, BodyKind::Fixed(5)).expect("start");
    assert_eq!(
        encoder.write(Bytes::from_static(b"hello")),
        Err(silent_http::HttpError::BodyNotAllowed)
    );
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\n\r\n"
    );
}

#[test]
fn no_content_response_strips_body_headers() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    encoder
        .start(
            ResponseHead::new(StatusCode::NO_CONTENT),
            BodyKind::Fixed(5),
        )
        .expect("start");
    assert!(matches!(
        encoder.write(Bytes::from_static(b"hello")),
        Err(silent_http::HttpError::BodyNotAllowed)
    ));
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(finish(&mut encoder), "HTTP/1.1 204 No Content\r\n\r\n");
}

#[test]
fn not_modified_response_keeps_length_without_body() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    encoder
        .start(
            ResponseHead::new(StatusCode::NOT_MODIFIED),
            BodyKind::Fixed(5),
        )
        .expect("start");
    assert!(matches!(
        encoder.write(Bytes::from_static(b"hello")),
        Err(silent_http::HttpError::BodyNotAllowed)
    ));
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 304 Not Modified\r\ncontent-length: 5\r\n\r\n"
    );
}

#[test]
fn empty_body_response_is_framed_with_zero_length() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::None)
        .expect("start");
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n"
    );
    assert!(encoder.keep_alive());
}

#[test]
fn http10_rejects_chunked_body() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http10, true));
    assert_eq!(
        encoder.start(ResponseHead::new(StatusCode::OK), BodyKind::Chunked),
        Err(silent_http::HttpError::UnsupportedTransferEncoding)
    );
}

#[test]
fn body_length_mismatches_are_errors() {
    let mut short = ResponseEncoder::new(context(Method::Post, Version::Http11, true));
    short
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Fixed(5))
        .expect("start");
    short.write(Bytes::from_static(b"abc")).expect("partial");
    assert_eq!(
        short.finish(&Headers::new()),
        Err(silent_http::HttpError::BodyLengthMismatch)
    );

    let mut long = ResponseEncoder::new(context(Method::Post, Version::Http11, true));
    long.start(ResponseHead::new(StatusCode::OK), BodyKind::Fixed(2))
        .expect("start");
    assert_eq!(
        long.write(Bytes::from_static(b"abc")),
        Err(silent_http::HttpError::BodyLengthMismatch)
    );
}

#[test]
fn trailers_are_rejected_without_chunked() {
    let mut encoder = ResponseEncoder::new(context(Method::Post, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Fixed(0))
        .expect("start");
    let mut trailers = Headers::new();
    trailers.append_str("X-Trace", "1").expect("trailer");
    assert_eq!(
        encoder.finish(&trailers),
        Err(silent_http::HttpError::TrailersNotAllowed)
    );
}

#[test]
fn forbidden_response_trailer_is_rejected() {
    let mut encoder = ResponseEncoder::new(context(Method::Post, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Chunked)
        .expect("start");
    let mut trailers = Headers::new();
    trailers.append_str("Content-Length", "1").expect("trailer");
    assert_eq!(
        encoder.finish(&trailers),
        Err(silent_http::HttpError::ForbiddenTrailer)
    );
}

#[test]
fn custom_reason_phrase() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    let head = ResponseHead::with_reason(StatusCode::OK, Bytes::from_static(b"Fine"));
    encoder.start(head, BodyKind::None).expect("start");
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 200 Fine\r\ncontent-length: 0\r\n\r\n"
    );
}

#[test]
fn response_state_machine_is_enforced() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    assert_eq!(
        encoder.write(Bytes::from_static(b"x")),
        Err(silent_http::HttpError::NotStarted)
    );
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::None)
        .expect("start");
    assert_eq!(
        encoder.start(ResponseHead::new(StatusCode::OK), BodyKind::None),
        Err(silent_http::HttpError::AlreadyStarted)
    );
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        encoder.finish(&Headers::new()),
        Err(silent_http::HttpError::AlreadyFinished)
    );
}

#[test]
fn switching_protocols_preserves_upgrade_headers() {
    let mut encoder = ResponseEncoder::new(context(Method::Get, Version::Http11, true));
    let head = ResponseHead::new(StatusCode::SWITCHING_PROTOCOLS)
        .header("Connection", "Upgrade")
        .expect("connection")
        .header("Upgrade", "websocket")
        .expect("upgrade");
    encoder.start(head, BodyKind::None).expect("start");
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(
        finish(&mut encoder),
        "HTTP/1.1 101 Switching Protocols\r\nconnection: Upgrade\r\nupgrade: websocket\r\n\r\n"
    );
}

#[test]
fn connect_success_has_no_body() {
    let mut encoder = ResponseEncoder::new(context(Method::Connect, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Fixed(10))
        .expect("start");
    assert!(matches!(
        encoder.write(Bytes::from_static(b"0123456789")),
        Err(silent_http::HttpError::BodyNotAllowed)
    ));
    encoder.finish(&Headers::new()).expect("finish");
    assert_eq!(finish(&mut encoder), "HTTP/1.1 200 OK\r\n\r\n");
}

#[test]
fn fixed_body_is_zero_copy() {
    let payload = Bytes::from_static(b"hello");
    let payload_ptr = payload.as_ptr();
    let mut encoder = ResponseEncoder::new(context(Method::Post, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Fixed(5))
        .expect("start");
    encoder.write(payload).expect("body");
    encoder.finish(&Headers::new()).expect("finish");
    let segments = encoder.take_output();
    let body = segments
        .iter()
        .find(|segment| segment.as_ref() == b"hello")
        .expect("body segment");
    assert_eq!(body.as_ptr(), payload_ptr);
}

#[test]
fn chunked_body_is_zero_copy() {
    let payload = Bytes::from_static(b"hello");
    let payload_ptr = payload.as_ptr();
    let mut encoder = ResponseEncoder::new(context(Method::Post, Version::Http11, true));
    encoder
        .start(ResponseHead::new(StatusCode::OK), BodyKind::Chunked)
        .expect("start");
    encoder.write(payload).expect("body");
    encoder.finish(&Headers::new()).expect("finish");
    let segments = encoder.take_output();
    let body = segments
        .iter()
        .find(|segment| segment.as_ref() == b"hello")
        .expect("body segment");
    assert_eq!(body.as_ptr(), payload_ptr);
}
