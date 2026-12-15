use silent_http::conditional::{ETag, HttpDate};
use silent_http::representation::{build, Representation, RepresentationResponse};
use silent_http::{Headers, Method, StatusCode};

const BODY: &[u8] = b"Hello, world!";

fn now() -> HttpDate {
    HttpDate::from_unix_timestamp(1_700_000_000).unwrap()
}

fn modified() -> HttpDate {
    HttpDate::from_unix_timestamp(1_600_000_000).unwrap()
}

fn request_headers(pairs: &[(&str, &str)]) -> Headers {
    let mut headers = Headers::new();
    for (name, value) in pairs {
        headers
            .append_str(name, value)
            .expect("valid request header");
    }
    headers
}

fn header_value<'r>(response: &'r RepresentationResponse, name: &str) -> Option<&'r str> {
    response
        .headers
        .get_str(name)
        .map(|value| value.to_str().expect("utf-8 header value"))
}

fn get<'r>(
    body: &'r [u8],
    etag: Option<&'r ETag>,
    last_modified: Option<HttpDate>,
) -> Representation<'r> {
    Representation {
        content_type: "text/plain",
        body,
        etag,
        last_modified,
    }
}

#[test]
fn full_get_returns_200_with_all_headers() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Get,
        &request_headers(&[]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(&response.body[..], BODY);
    assert_eq!(header_value(&response, "content-type"), Some("text/plain"));
    assert_eq!(header_value(&response, "content-length"), Some("13"));
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));
    assert_eq!(header_value(&response, "etag"), Some("\"abc\""));
    assert_eq!(
        header_value(&response, "last-modified"),
        Some(modified().to_string().as_str())
    );
}

#[test]
fn full_head_returns_200_with_empty_body_and_headers() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Head,
        &request_headers(&[]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.body.is_empty());
    assert_eq!(header_value(&response, "content-length"), Some("13"));
    assert_eq!(header_value(&response, "content-type"), Some("text/plain"));
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));
    assert!(response.headers.contains_str("etag"));
    assert!(response.headers.contains_str("last-modified"));
}

#[test]
fn if_none_match_returns_304_without_body() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Get,
        &request_headers(&[("if-none-match", "\"abc\"")]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::NOT_MODIFIED);
    assert!(response.body.is_empty());
    assert_eq!(header_value(&response, "etag"), Some("\"abc\""));
    assert!(response.headers.contains_str("last-modified"));
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));
    assert!(response.headers.get_str("content-type").is_none());
    assert!(response.headers.get_str("content-length").is_none());
}

#[test]
fn if_match_mismatch_returns_412_without_body() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Get,
        &request_headers(&[("if-match", "\"nope\"")]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::PRECONDITION_FAILED);
    assert!(response.body.is_empty());
    assert_eq!(header_value(&response, "etag"), Some("\"abc\""));
    assert!(response.headers.contains_str("last-modified"));
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));
}

#[test]
fn single_range_returns_206_with_content_range() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=0-4")]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(&response.body[..], b"Hello");
    assert_eq!(
        header_value(&response, "content-range"),
        Some("bytes 0-4/13")
    );
    assert_eq!(header_value(&response, "content-length"), Some("5"));
    assert_eq!(header_value(&response, "content-type"), Some("text/plain"));
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));
    assert_eq!(header_value(&response, "etag"), Some("\"abc\""));
}

#[test]
fn suffix_range_resolves_from_the_end() {
    let response = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=-6")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(&response.body[..], b"world!");
    assert_eq!(
        header_value(&response, "content-range"),
        Some("bytes 7-12/13")
    );
}

#[test]
fn unsatisfiable_range_returns_416() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=99-200")]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert!(response.body.is_empty());
    assert_eq!(header_value(&response, "content-range"), Some("bytes */13"));
    assert_eq!(header_value(&response, "content-length"), Some("0"));
    assert_eq!(header_value(&response, "etag"), Some("\"abc\""));
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));
}

#[test]
fn multiple_ranges_return_multipart_byteranges() {
    let response = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=0-1,5-6")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    let content_type = header_value(&response, "content-type").unwrap().to_string();
    let boundary = content_type
        .strip_prefix("multipart/byteranges; boundary=")
        .expect("multipart content type");
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));
    assert!(response.headers.contains_str("content-length"));
    let body = String::from_utf8(response.body.to_vec()).unwrap();
    assert!(body.contains(&format!("--{boundary}\r\n")));
    assert!(body.contains("Content-Type: text/plain\r\n"));
    assert!(body.contains("Content-Range: bytes 0-1/13"));
    assert!(body.contains("Content-Range: bytes 5-6/13"));
    assert!(body.contains("He"));
    assert!(body.contains(", "));
    assert!(body.ends_with(&format!("--{boundary}--\r\n")));
    let declared_length: usize = header_value(&response, "content-length")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(declared_length, response.body.len());
}

#[test]
fn if_range_etag_mismatch_falls_back_to_full_200() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=0-4"), ("if-range", "\"other\"")]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(&response.body[..], BODY);
    assert!(response.headers.get_str("content-range").is_none());
}

#[test]
fn if_range_etag_match_returns_206() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=0-4"), ("if-range", "\"abc\"")]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(&response.body[..], b"Hello");
}

#[test]
fn if_range_date_match_returns_206_and_stale_date_returns_200() {
    let etag = ETag::strong("abc");
    let matching = build(
        &Method::Get,
        &request_headers(&[
            ("range", "bytes=0-4"),
            ("if-range", modified().to_string().as_str()),
        ]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(matching.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(&matching.body[..], b"Hello");

    let stale = build(
        &Method::Get,
        &request_headers(&[
            ("range", "bytes=0-4"),
            ("if-range", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(stale.status, StatusCode::OK);
    assert_eq!(&stale.body[..], BODY);
    assert!(stale.headers.get_str("content-range").is_none());
}

#[test]
fn post_ignores_range_and_returns_full_body() {
    let response = build(
        &Method::Post,
        &request_headers(&[("range", "bytes=0-4")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(&response.body[..], BODY);
    assert!(response.headers.get_str("content-range").is_none());
    assert_eq!(header_value(&response, "content-length"), Some("13"));
}

#[test]
fn empty_body_returns_200_and_suffix_range_returns_416() {
    let response = build(
        &Method::Get,
        &request_headers(&[]),
        get(b"", None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.body.is_empty());
    assert_eq!(header_value(&response, "content-length"), Some("0"));
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));

    let ranged = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=-500")]),
        get(b"", None, None),
        now(),
    );
    assert_eq!(ranged.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(header_value(&ranged, "content-range"), Some("bytes */0"));
    assert!(ranged.body.is_empty());
}

#[test]
fn representation_without_validators_omits_etag_and_last_modified() {
    let response = build(
        &Method::Get,
        &request_headers(&[]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.headers.get_str("etag").is_none());
    assert!(response.headers.get_str("last-modified").is_none());
    assert_eq!(header_value(&response, "accept-ranges"), Some("bytes"));

    let ranged = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=0-4")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(ranged.status, StatusCode::PARTIAL_CONTENT);
    assert!(ranged.headers.get_str("etag").is_none());
    assert!(ranged.headers.get_str("last-modified").is_none());
}

#[test]
fn head_with_range_returns_206_headers_and_empty_body() {
    let etag = ETag::strong("abc");
    let response = build(
        &Method::Head,
        &request_headers(&[("range", "bytes=0-4")]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    assert!(response.body.is_empty());
    assert_eq!(
        header_value(&response, "content-range"),
        Some("bytes 0-4/13")
    );
    assert_eq!(header_value(&response, "content-length"), Some("5"));
    assert_eq!(header_value(&response, "etag"), Some("\"abc\""));
}

#[test]
fn head_with_multiple_ranges_keeps_multipart_headers_and_empty_body() {
    let response = build(
        &Method::Head,
        &request_headers(&[("range", "bytes=0-1,5-6")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
    assert!(response.body.is_empty());
    let content_type = header_value(&response, "content-type").unwrap();
    assert!(content_type.starts_with("multipart/byteranges; boundary="));
    assert!(response.headers.contains_str("content-length"));
}

#[test]
fn malformed_range_falls_back_to_full_200() {
    let response = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=abc")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(&response.body[..], BODY);
    assert!(response.headers.get_str("content-range").is_none());
}

#[test]
fn weak_etag_still_matches_if_none_match() {
    let etag = ETag::weak("abc");
    let response = build(
        &Method::Get,
        &request_headers(&[("if-none-match", "\"abc\"")]),
        get(BODY, Some(&etag), Some(modified())),
        now(),
    );
    assert_eq!(response.status, StatusCode::NOT_MODIFIED);
    assert_eq!(header_value(&response, "etag"), Some("W/\"abc\""));
}

#[test]
fn wildcard_preconditions_without_validators_treat_resource_as_existing() {
    let response = build(
        &Method::Get,
        &request_headers(&[("if-match", "*")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(&response.body[..], BODY);

    let not_modified = build(
        &Method::Get,
        &request_headers(&[("if-none-match", "*")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(not_modified.status, StatusCode::NOT_MODIFIED);
    assert!(not_modified.body.is_empty());

    let failed = build(
        &Method::Put,
        &request_headers(&[("if-none-match", "*")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(failed.status, StatusCode::PRECONDITION_FAILED);
    assert!(failed.body.is_empty());
}

#[test]
fn put_ignores_valid_range_and_returns_full_body() {
    let response = build(
        &Method::Put,
        &request_headers(&[("range", "bytes=0-4")]),
        get(BODY, None, None),
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(&response.body[..], BODY);
    assert!(response.headers.get_str("content-range").is_none());
    assert_eq!(header_value(&response, "content-length"), Some("13"));
}

#[test]
fn invalid_content_type_with_range_falls_back_to_full_200() {
    let mut resource = get(BODY, None, None);
    resource.content_type = "text/plain\r\nX: y";
    let response = build(
        &Method::Get,
        &request_headers(&[("range", "bytes=0-4")]),
        resource,
        now(),
    );
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(&response.body[..], BODY);
    assert!(response.headers.get_str("content-range").is_none());
    assert_eq!(header_value(&response, "content-length"), Some("13"));
}
