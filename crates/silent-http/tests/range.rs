use silent_http::range::{
    build_multipart_response, build_single_response, build_unsatisfiable_response,
    content_range_value, insert_accept_ranges, multipart_boundary, resolve_request,
    unsatisfiable_content_range_value, ByteRange, RangeError, RangeHeader, RangeResolution,
    RangeSet, ResolvedRange, MAX_RANGES,
};
use silent_http::{Headers, Method, StatusCode};

fn rr(start: u64, end: u64) -> ResolvedRange {
    ResolvedRange::new(start, end).expect("valid range")
}

fn resolve(input: &str, len: u64) -> RangeResolution {
    RangeHeader::parse(input.as_bytes())
        .expect("valid range")
        .resolve(len)
}

#[test]
fn parses_single_range() {
    let header = RangeHeader::parse(b"bytes=10-20").unwrap();
    assert_eq!(
        header.set().ranges(),
        &[ByteRange::FromTo { start: 10, end: 20 }]
    );
    assert_eq!(header.resolve(100), RangeResolution::Single(rr(10, 20)));
}

#[test]
fn parses_suffix_range() {
    assert_eq!(
        resolve("bytes=-5", 100),
        RangeResolution::Single(rr(95, 99))
    );
}

#[test]
fn suffix_larger_than_length_covers_whole_resource() {
    assert_eq!(resolve("bytes=-500", 10), RangeResolution::Single(rr(0, 9)));
}

#[test]
fn zero_suffix_is_unsatisfiable() {
    assert_eq!(
        resolve("bytes=-0", 10),
        RangeResolution::Unsatisfiable { len: 10 }
    );
}

#[test]
fn parses_open_ended_range() {
    assert_eq!(
        resolve("bytes=90-", 100),
        RangeResolution::Single(rr(90, 99))
    );
}

#[test]
fn parses_multiple_ranges() {
    assert_eq!(
        resolve("bytes=0-1, 10-12, 90-", 100),
        RangeResolution::Multiple(vec![rr(0, 1), rr(10, 12), rr(90, 99)])
    );
}

#[test]
fn overlapping_and_duplicate_ranges_are_merged() {
    assert_eq!(
        resolve("bytes=0-5, 3-8", 10),
        RangeResolution::Single(rr(0, 8))
    );
    assert_eq!(
        resolve("bytes=0-1, 0-1", 10),
        RangeResolution::Single(rr(0, 1))
    );
    assert_eq!(
        resolve("bytes=4-6, 0-2", 10),
        RangeResolution::Multiple(vec![rr(0, 2), rr(4, 6)])
    );
}

#[test]
fn clamps_end_to_last_byte() {
    assert_eq!(
        resolve("bytes=5-1000", 10),
        RangeResolution::Single(rr(5, 9))
    );
}

#[test]
fn start_beyond_length_is_unsatisfiable() {
    assert_eq!(
        resolve("bytes=10-", 10),
        RangeResolution::Unsatisfiable { len: 10 }
    );
    assert_eq!(
        resolve("bytes=10-20", 10),
        RangeResolution::Unsatisfiable { len: 10 }
    );
}

#[test]
fn reversed_range_is_invalid_syntax() {
    assert_eq!(
        RangeHeader::parse(b"bytes=20-10"),
        Err(RangeError::InvalidSyntax)
    );
    assert_eq!(
        RangeHeader::parse(b"bytes=20-10, 0-1"),
        Err(RangeError::InvalidSyntax)
    );
}

#[test]
fn empty_list_elements_are_ignored() {
    assert_eq!(resolve("bytes=0-1,", 10), RangeResolution::Single(rr(0, 1)));
    assert_eq!(resolve("bytes=,0-1", 10), RangeResolution::Single(rr(0, 1)));
    assert_eq!(
        resolve("bytes=0-1,,2-3", 10),
        RangeResolution::Multiple(vec![rr(0, 1), rr(2, 3)])
    );
    assert_eq!(
        RangeHeader::parse(b"bytes=, ,"),
        Err(RangeError::InvalidSyntax)
    );
}

#[test]
fn zero_length_representation_is_unsatisfiable() {
    assert_eq!(
        resolve("bytes=0-0", 0),
        RangeResolution::Unsatisfiable { len: 0 }
    );
    assert_eq!(
        resolve("bytes=-5", 0),
        RangeResolution::Unsatisfiable { len: 0 }
    );
}

#[test]
fn unit_is_case_insensitive() {
    assert_eq!(resolve("BYTES=0-1", 10), RangeResolution::Single(rr(0, 1)));
}

#[test]
fn invalid_unit_is_rejected() {
    assert_eq!(
        RangeHeader::parse(b"items=0-1"),
        Err(RangeError::InvalidSyntax)
    );
    assert_eq!(RangeHeader::parse(b"0-1"), Err(RangeError::InvalidSyntax));
}

#[test]
fn invalid_syntax_is_rejected() {
    for input in [
        "",
        "bytes=",
        "bytes=-",
        "bytes=a-b",
        "bytes=1-2-3",
        "bytes=1-2, bad",
        "bytes=1--2",
        "bytes=18446744073709551616-",
        "bytes=1",
        "bytes=  1 - 2 ",
    ] {
        assert_eq!(
            RangeHeader::parse(input.as_bytes()),
            Err(RangeError::InvalidSyntax),
            "input: {input:?}"
        );
    }
}

#[test]
fn empty_list_is_rejected() {
    assert_eq!(
        RangeHeader::parse(b"bytes="),
        Err(RangeError::InvalidSyntax)
    );
}

#[test]
fn too_many_ranges_is_rejected() {
    let specs = (0..=MAX_RANGES)
        .map(|index| format!("{index}-{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let input = format!("bytes={specs}");
    assert_eq!(
        RangeHeader::parse(input.as_bytes()),
        Err(RangeError::TooManyRanges)
    );

    let max_specs = (0..MAX_RANGES)
        .map(|index| format!("{index}-{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let max_input = format!("bytes={max_specs}");
    let header = RangeHeader::parse(max_input.as_bytes()).unwrap();
    assert_eq!(header.set().len(), MAX_RANGES);
}

#[test]
fn unsatisfiable_in_list_are_dropped_when_others_valid() {
    assert_eq!(
        resolve("bytes=100-200, 0-1", 10),
        RangeResolution::Single(rr(0, 1))
    );
}

#[test]
fn all_unsatisfiable_in_list_yields_unsatisfiable() {
    assert_eq!(
        resolve("bytes=100-200, 50-60", 10),
        RangeResolution::Unsatisfiable { len: 10 }
    );
}

#[test]
fn resolve_from_headers_and_ignore_missing_or_invalid() {
    let mut headers = Headers::new();
    assert_eq!(
        resolve_request(&Method::Get, &headers, 10),
        RangeResolution::Ignore
    );

    headers.insert_str("Range", "bytes=0-1").unwrap();
    assert_eq!(
        resolve_request(&Method::Get, &headers, 10),
        RangeResolution::Single(rr(0, 1))
    );
    assert_eq!(
        resolve_request(&Method::Head, &headers, 10),
        RangeResolution::Single(rr(0, 1))
    );

    headers.insert_str("Range", "bogus").unwrap();
    assert_eq!(
        resolve_request(&Method::Get, &headers, 10),
        RangeResolution::Ignore
    );

    headers.remove_str("Range");
    headers.insert_str("range", "BYTES=-2").unwrap();
    assert_eq!(
        resolve_request(&Method::Get, &headers, 10),
        RangeResolution::Single(rr(8, 9))
    );
}

#[test]
fn resolve_request_ignores_range_for_non_get_or_head_methods() {
    let mut headers = Headers::new();
    headers.insert_str("Range", "bytes=0-1").unwrap();
    for method in [
        Method::Post,
        Method::Put,
        Method::Delete,
        Method::Patch,
        Method::Options,
        Method::Trace,
        Method::Connect,
    ] {
        assert_eq!(
            resolve_request(&method, &headers, 10),
            RangeResolution::Ignore,
            "method: {method}"
        );
    }
    assert_eq!(
        resolve_request(&Method::Get, &headers, 10),
        RangeResolution::Single(rr(0, 1))
    );
    assert_eq!(
        resolve_request(&Method::Head, &headers, 10),
        RangeResolution::Single(rr(0, 1))
    );
}

#[test]
fn duplicate_range_header_is_rejected() {
    let mut headers = Headers::new();
    headers.append_str("Range", "bytes=0-1").unwrap();
    headers.append_str("Range", "bytes=2-3").unwrap();
    assert_eq!(
        RangeHeader::from_headers(&headers),
        Err(RangeError::InvalidSyntax)
    );
    assert_eq!(
        resolve_request(&Method::Get, &headers, 10),
        RangeResolution::Ignore
    );
}

#[test]
fn raw_part_limit_rejects_excessive_empty_elements() {
    let input = format!("bytes={},0-1", ",".repeat(64));
    assert_eq!(
        RangeHeader::parse(input.as_bytes()),
        Err(RangeError::TooManyRanges)
    );
}

#[test]
fn range_set_direct_construction() {
    let set = RangeSet::new(vec![ByteRange::From { start: 2 }]).unwrap();
    assert_eq!(set.resolve(5), RangeResolution::Single(rr(2, 4)));
    assert!(!set.is_empty());
    assert_eq!(set.iter().count(), 1);
}

#[test]
fn range_set_rejects_empty_and_excessive_ranges() {
    assert_eq!(RangeSet::new(Vec::new()), Err(RangeError::InvalidSyntax));
    let too_many = vec![ByteRange::From { start: 0 }; MAX_RANGES + 1];
    assert_eq!(RangeSet::new(too_many), Err(RangeError::TooManyRanges));
}

#[test]
fn resolved_range_invariants_and_safe_accessors() {
    assert_eq!(ResolvedRange::new(5, 4), Err(RangeError::InvalidRange));
    assert_eq!(
        ResolvedRange::new(0, u64::MAX),
        Err(RangeError::InvalidRange)
    );
    let range = rr(u64::MAX, u64::MAX);
    assert_eq!(range.len(), 1);
    assert!(!range.is_empty());
    assert_eq!(range.start(), u64::MAX);
    assert_eq!(range.end(), u64::MAX);
    assert_eq!(range.slice(b"abc"), None);

    let range = rr(2, 5);
    assert_eq!(range.len(), 4);
    assert_eq!(range.slice(b"0123456789"), Some(&b"2345"[..]));
    assert_eq!(range.slice(b"012"), None);
}

#[test]
fn content_range_values() {
    let range = rr(2, 5);
    assert_eq!(content_range_value(range, 10), "bytes 2-5/10");
    assert_eq!(unsatisfiable_content_range_value(10), "bytes */10");
}

#[test]
fn single_partial_response() {
    let range = rr(2, 5);
    let response = build_single_response(range, 10, "text/plain", b"0123456789").unwrap();
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response
            .headers
            .get_str("Content-Range")
            .unwrap()
            .as_bytes(),
        b"bytes 2-5/10"
    );
    assert_eq!(
        response.headers.get_str("Content-Type").unwrap().as_bytes(),
        b"text/plain"
    );
    assert_eq!(
        response
            .headers
            .get_str("Content-Length")
            .unwrap()
            .as_bytes(),
        b"4"
    );
    assert_eq!(
        response
            .headers
            .get_str("Accept-Ranges")
            .unwrap()
            .as_bytes(),
        b"bytes"
    );
    assert_eq!(&response.body[..], b"2345");
}

#[test]
fn single_builder_rejects_invalid_content_type() {
    let range = rr(2, 5);
    for content_type in [
        "text/plain\r\nX: y",
        "text/plain\nX: y",
        "",
        "text/plain\u{7f}",
        "text/plain\u{1}",
    ] {
        assert_eq!(
            build_single_response(range, 10, content_type, b"0123456789"),
            Err(RangeError::InvalidContentType),
            "content type: {content_type:?}"
        );
    }
    assert!(build_single_response(range, 10, "text/plain; charset=utf-8", b"0123456789").is_ok());
}

#[test]
fn single_builder_validates_bounds_and_length() {
    assert_eq!(
        build_single_response(rr(2, 10), 10, "text/plain", b"0123456789"),
        Err(RangeError::RangeOutOfBounds)
    );
    assert_eq!(
        build_single_response(rr(2, 5), 10, "text/plain", b"0123456789xxxx"),
        Err(RangeError::RangeOutOfBounds)
    );
    assert_eq!(
        build_single_response(rr(2, 5), 20, "text/plain", b"0123456789"),
        Err(RangeError::RangeOutOfBounds)
    );
}

#[test]
fn unsatisfiable_response_is_416() {
    let response = build_unsatisfiable_response(10);
    assert_eq!(response.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        response
            .headers
            .get_str("Content-Range")
            .unwrap()
            .as_bytes(),
        b"bytes */10"
    );
    assert_eq!(
        response
            .headers
            .get_str("Content-Length")
            .unwrap()
            .as_bytes(),
        b"0"
    );
    assert!(response.body.is_empty());
}

#[test]
fn accept_ranges_helper() {
    let mut headers = Headers::new();
    insert_accept_ranges(&mut headers);
    assert_eq!(
        headers.get_str("Accept-Ranges").unwrap().as_bytes(),
        b"bytes"
    );
}

#[test]
fn multipart_byteranges_body_structure() {
    let ranges = [rr(0, 1), rr(4, 5)];
    let boundary = multipart_boundary(42);
    let response =
        build_multipart_response(&ranges, 10, "text/plain", b"0123456789", &boundary).unwrap();
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response.headers.get_str("Content-Type").unwrap().as_bytes(),
        format!("multipart/byteranges; boundary={boundary}").as_bytes()
    );
    assert_eq!(
        response
            .headers
            .get_str("Content-Length")
            .unwrap()
            .as_bytes(),
        response.body.len().to_string().as_bytes()
    );
    let expected = format!(
        "--{boundary}\r\nContent-Type: text/plain\r\nContent-Range: bytes 0-1/10\r\n\r\n01\r\n--{boundary}\r\nContent-Type: text/plain\r\nContent-Range: bytes 4-5/10\r\n\r\n45\r\n--{boundary}--\r\n"
    );
    assert_eq!(&response.body[..], expected.as_bytes());
    assert!(response.body.starts_with(b"--"));
    assert!(response.body.ends_with(b"--\r\n"));
    assert!(!response.body.windows(2).any(|pair| pair == b"\n\n"));
}

#[test]
fn multipart_builder_rejects_invalid_content_type() {
    let ranges = [rr(0, 1)];
    for content_type in ["text/plain\r\nX: y", "", "text/plain\nX: y"] {
        assert_eq!(
            build_multipart_response(&ranges, 10, content_type, b"0123456789", "abc"),
            Err(RangeError::InvalidContentType),
            "content type: {content_type:?}"
        );
    }
}

#[test]
fn multipart_builder_validates_bounds_and_amplification() {
    let boundary = "abc";
    assert_eq!(
        build_multipart_response(&[rr(0, 10)], 10, "text/plain", b"0123456789", boundary),
        Err(RangeError::RangeOutOfBounds)
    );
    assert_eq!(
        build_multipart_response(&[rr(0, 1)], 10, "text/plain", b"0123456789xxxx", boundary),
        Err(RangeError::RangeOutOfBounds)
    );
    assert_eq!(
        build_multipart_response(
            &[rr(0, 6), rr(3, 9)],
            10,
            "text/plain",
            b"0123456789",
            boundary
        ),
        Err(RangeError::RangeOutOfBounds)
    );
    assert_eq!(
        build_multipart_response(
            &[rr(0, 4), rr(5, 9)],
            10,
            "text/plain",
            b"0123456789",
            boundary
        )
        .map(|response| response.status),
        Ok(StatusCode::PARTIAL_CONTENT)
    );
}

#[test]
fn multipart_rejects_empty_ranges_and_invalid_boundary() {
    let range = [rr(0, 0)];
    assert_eq!(
        build_multipart_response(&[], 10, "text/plain", b"0123456789", "abc"),
        Err(RangeError::InvalidSyntax)
    );
    assert_eq!(
        build_multipart_response(&range, 10, "text/plain", b"0123456789", ""),
        Err(RangeError::InvalidBoundary)
    );
    assert_eq!(
        build_multipart_response(&range, 10, "text/plain", b"0123456789", "bad boundary"),
        Err(RangeError::InvalidBoundary)
    );
}

#[test]
fn multipart_boundary_length_and_characters() {
    let range = [rr(0, 0)];
    let boundary_70 = "a".repeat(70);
    assert!(
        build_multipart_response(&range, 10, "text/plain", b"0123456789", &boundary_70).is_ok()
    );
    let boundary_71 = "a".repeat(71);
    assert_eq!(
        build_multipart_response(&range, 10, "text/plain", b"0123456789", &boundary_71),
        Err(RangeError::InvalidBoundary)
    );
    for boundary in [
        "a b", "a:b", "a/b", "a\"b", "a@b", "a,b", "a;b", "a+b", "a=b", "a?b", "a\tb",
    ] {
        assert_eq!(
            build_multipart_response(&range, 10, "text/plain", b"0123456789", boundary),
            Err(RangeError::InvalidBoundary),
            "boundary: {boundary:?}"
        );
    }
    let boundary = "abc-123_XYZ.0";
    assert!(build_multipart_response(&range, 10, "text/plain", b"0123456789", boundary).is_ok());
    let boundary_non_ascii = "aä";
    assert_eq!(
        build_multipart_response(&range, 10, "text/plain", b"0123456789", boundary_non_ascii),
        Err(RangeError::InvalidBoundary)
    );
}
