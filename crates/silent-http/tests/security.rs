use silent_http::{HttpError, Limits, RequestDecoder};

fn expect_error(input: &[u8], expected: HttpError) {
    let mut decoder = RequestDecoder::new();
    let error = decoder.feed(input).expect_err("input must be rejected");
    assert_eq!(error, expected);
    assert!(decoder.is_failed());
    assert!(matches!(decoder.feed(b""), Err(HttpError::Poisoned)));
}

#[test]
fn rejects_content_length_with_transfer_encoding() {
    expect_error(
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n",
        HttpError::ConflictingFraming,
    );
}

#[test]
fn rejects_duplicate_content_length() {
    expect_error(
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\n",
        HttpError::MultipleContentLength,
    );
}

#[test]
fn rejects_content_length_list() {
    expect_error(
        b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5, 5\r\n\r\n",
        HttpError::MultipleContentLength,
    );
}

#[test]
fn rejects_invalid_content_length() {
    for value in [&b"+5"[..], &b"5x"[..], &b""[..], &b" 5 5"[..]] {
        let mut input = Vec::from(&b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: "[..]);
        input.extend_from_slice(value);
        input.extend_from_slice(b"\r\n\r\n");
        expect_error(&input, HttpError::InvalidContentLength);
    }
}

#[test]
fn rejects_duplicate_host_case_insensitive() {
    expect_error(
        b"GET / HTTP/1.1\r\nHost: a\r\nHOST: b\r\n\r\n",
        HttpError::DuplicateHost,
    );
}

#[test]
fn rejects_invalid_host_values() {
    expect_error(b"GET / HTTP/1.1\r\nHost:\r\n\r\n", HttpError::InvalidHost);
    expect_error(
        b"GET / HTTP/1.1\r\nHost: a, b\r\n\r\n",
        HttpError::InvalidHost,
    );
    expect_error(
        b"GET / HTTP/1.1\r\nHost: a b\r\n\r\n",
        HttpError::InvalidHost,
    );
}

#[test]
fn rejects_missing_host_on_http11() {
    expect_error(b"GET / HTTP/1.1\r\n\r\n", HttpError::MissingHost);
}

#[test]
fn rejects_obsolete_line_folding() {
    expect_error(
        b"GET / HTTP/1.1\r\nHost: a\r\nX-Test: one\r\n two\r\n\r\n",
        HttpError::ObsoleteLineFolding,
    );
}

#[test]
fn rejects_whitespace_before_colon() {
    expect_error(
        b"GET / HTTP/1.1\r\nHost : a\r\n\r\n",
        HttpError::InvalidHeaderName,
    );
}

#[test]
fn rejects_bare_lf() {
    expect_error(
        b"GET / HTTP/1.1\nHost: a\r\nX-Test: b\r\n\r\n",
        HttpError::InvalidLineEnding,
    );
}

#[test]
fn rejects_control_bytes_in_value() {
    expect_error(
        b"GET / HTTP/1.1\r\nHost: a\r\nX-Test: a\x00b\r\n\r\n",
        HttpError::InvalidHeaderValue,
    );
}

#[test]
fn rejects_unsupported_transfer_encoding() {
    for value in [
        &b"gzip"[..],
        &b"chunked, gzip"[..],
        &b"chunked, chunked"[..],
    ] {
        let mut input = Vec::from(&b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: "[..]);
        input.extend_from_slice(value);
        input.extend_from_slice(b"\r\n\r\n");
        expect_error(&input, HttpError::UnsupportedTransferEncoding);
    }
}

#[test]
fn rejects_bad_request_lines() {
    expect_error(
        b"GET  / HTTP/1.1\r\nHost: a\r\n\r\n",
        HttpError::InvalidRequestLine,
    );
    expect_error(
        b"GET / HTTP/2.0\r\nHost: a\r\n\r\n",
        HttpError::UnsupportedVersion,
    );
    expect_error(
        b"GE@T / HTTP/1.1\r\nHost: a\r\n\r\n",
        HttpError::InvalidMethod,
    );
    expect_error(
        b"GET /a\x01b HTTP/1.1\r\nHost: a\r\n\r\n",
        HttpError::InvalidTarget,
    );
    expect_error(
        b"GET / HTTP/1.1 extra\r\nHost: a\r\n\r\n",
        HttpError::InvalidRequestLine,
    );
    expect_error(b"\r\n\r\n", HttpError::InvalidRequestLine);
}

#[test]
fn rejects_connect_with_body() {
    expect_error(
        b"CONNECT a:443 HTTP/1.1\r\nHost: a:443\r\nContent-Length: 3\r\n\r\nabc",
        HttpError::BodyNotAllowed,
    );
    expect_error(
        b"CONNECT a:443 HTTP/1.1\r\nHost: a:443\r\nTransfer-Encoding: chunked\r\n\r\n",
        HttpError::BodyNotAllowed,
    );
}

#[test]
fn rejects_chunk_smuggling_shapes() {
    let prefix = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n";
    for chunk in [&b"zz\r\n"[..], &b"FFFFFFFFFFFFFFFFF\r\n"[..]] {
        let mut input = Vec::from(prefix);
        input.extend_from_slice(chunk);
        expect_error(&input, HttpError::InvalidChunkSize);
    }

    let mut input = Vec::from(prefix);
    input.extend_from_slice(b"5\r\nhelloXX");
    let mut decoder = RequestDecoder::new();
    assert_eq!(decoder.feed(&input).unwrap_err(), HttpError::MalformedChunk);
}

#[test]
fn rejects_forbidden_trailer() {
    let input = b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nContent-Length: 5\r\n\r\n";
    expect_error(input, HttpError::ForbiddenTrailer);
}

#[test]
fn enforces_body_limit() {
    let limits = Limits {
        max_body_bytes: 4,
        ..Limits::default()
    };
    let mut decoder = RequestDecoder::with_limits(limits);
    assert_eq!(
        decoder
            .feed(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\n")
            .unwrap_err(),
        HttpError::BodyTooLarge
    );
}

#[test]
fn enforces_chunk_limit() {
    let limits = Limits {
        max_chunk_bytes: 4,
        ..Limits::default()
    };
    let mut decoder = RequestDecoder::with_limits(limits);
    assert_eq!(
        decoder
            .feed(b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello")
            .unwrap_err(),
        HttpError::ChunkTooLarge
    );
}

#[test]
fn enforces_chunk_line_limit() {
    let limits = Limits {
        max_chunk_line: 4,
        ..Limits::default()
    };
    let mut decoder = RequestDecoder::with_limits(limits);
    assert_eq!(
        decoder
            .feed(b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n000005\r\nhello\r\n0\r\n\r\n")
            .unwrap_err(),
        HttpError::ChunkLineTooLong
    );
}

#[test]
fn enforces_header_count_limit() {
    let limits = Limits {
        max_header_count: 1,
        ..Limits::default()
    };
    let mut decoder = RequestDecoder::with_limits(limits);
    assert_eq!(
        decoder
            .feed(b"GET / HTTP/1.1\r\nHost: a\r\nX-Test: b\r\n\r\n")
            .unwrap_err(),
        HttpError::TooManyHeaders
    );
}

#[test]
fn enforces_header_byte_limit() {
    let limits = Limits {
        max_header_bytes: 4,
        ..Limits::default()
    };
    let mut decoder = RequestDecoder::with_limits(limits);
    assert_eq!(
        decoder
            .feed(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n")
            .unwrap_err(),
        HttpError::HeadTooLarge
    );
}

#[test]
fn enforces_request_line_limit() {
    let limits = Limits {
        max_request_line: 4,
        ..Limits::default()
    };
    let mut decoder = RequestDecoder::with_limits(limits);
    assert_eq!(
        decoder
            .feed(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n")
            .unwrap_err(),
        HttpError::RequestLineTooLong
    );
}

#[test]
fn enforces_trailer_limit() {
    let limits = Limits {
        max_trailer_bytes: 4,
        max_header_count: 100,
        ..Limits::default()
    };
    let mut decoder = RequestDecoder::with_limits(limits);
    assert_eq!(
        decoder
            .feed(b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Trace: abcdef\r\n\r\n")
            .unwrap_err(),
        HttpError::TrailersTooLarge
    );
}

#[test]
fn content_length_zero_is_allowed() {
    let mut decoder = RequestDecoder::new();
    let progress = decoder
        .feed(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\n\r\n")
        .expect("zero length");
    assert!(progress.complete);
    assert_eq!(progress.body_len(), 0);
}

#[test]
fn case_insensitive_transfer_encoding_chunked() {
    let mut decoder = RequestDecoder::new();
    let progress = decoder
        .feed(b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: Chunked\r\n\r\n0\r\n\r\n")
        .expect("chunked");
    assert!(progress.complete);
}
