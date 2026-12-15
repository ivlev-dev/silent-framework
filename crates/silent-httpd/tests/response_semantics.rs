use bytes::Bytes;
use silent_http::conditional::{ETag, HttpDate};
use silent_http::{BodyKind, Headers, Method, RequestHead, StatusCode, StreamBody, Version};
use silent_httpd::response_semantics::{apply_semantics, ResponseValidators};
use silent_httpd::{Request, Response};

const BODY: &[u8] = b"0123456789abcdef";
const LAST_MODIFIED: i64 = 1_700_000_000;
const NOW: i64 = 1_800_000_000;

fn request(method: Method, headers: &[(&str, &str)]) -> Request {
    let mut head_headers = Headers::new();
    for (name, value) in headers {
        head_headers.append_str(name, value).expect("valid header");
    }
    Request::new(
        RequestHead {
            method,
            target: Bytes::from_static(b"/file"),
            version: Version::Http11,
            headers: head_headers,
            body: BodyKind::None,
        },
        Bytes::new(),
    )
}

fn get(headers: &[(&str, &str)]) -> Request {
    request(Method::Get, headers)
}

fn head(headers: &[(&str, &str)]) -> Request {
    request(Method::Head, headers)
}

fn ok_response() -> Response {
    Response::text(BODY)
        .header("cache-control", "max-age=60")
        .header("vary", "Accept-Encoding")
}

fn validators() -> ResponseValidators {
    ResponseValidators::new(
        Some(ETag::strong("v1")),
        Some(HttpDate::from_unix_timestamp(LAST_MODIFIED).expect("valid date")),
    )
}

fn now() -> HttpDate {
    HttpDate::from_unix_timestamp(NOW).expect("valid date")
}

fn header(response: &Response, name: &str) -> Option<String> {
    response
        .headers
        .get_str(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[test]
fn get_publishes_validators_accept_ranges_and_content_length() {
    let applied = apply_semantics(&get(&[]), ok_response(), &validators(), now());
    assert_eq!(applied.status, StatusCode::OK);
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
    assert_eq!(
        header(&applied, "last-modified").as_deref(),
        Some("Tue, 14 Nov 2023 22:13:20 GMT")
    );
    assert_eq!(header(&applied, "accept-ranges").as_deref(), Some("bytes"));
    assert_eq!(header(&applied, "content-length").as_deref(), Some("16"));
    assert_eq!(
        header(&applied, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(applied.body, BODY);
}

#[test]
fn get_if_none_match_returns_304_without_entity_headers() {
    let applied = apply_semantics(
        &get(&[("if-none-match", "\"v1\"")]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::NOT_MODIFIED);
    assert!(applied.body.is_empty());
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
    assert!(applied.headers.contains_str("last-modified"));
    assert_eq!(
        header(&applied, "cache-control").as_deref(),
        Some("max-age=60")
    );
    assert_eq!(header(&applied, "vary").as_deref(), Some("Accept-Encoding"));
    assert!(!applied.headers.contains_str("content-type"));
    assert!(!applied.headers.contains_str("content-length"));
}

#[test]
fn head_if_modified_since_returns_304() {
    let condition = HttpDate::from_unix_timestamp(LAST_MODIFIED + 60)
        .expect("valid date")
        .to_string();
    let applied = apply_semantics(
        &head(&[("if-modified-since", condition.as_str())]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::NOT_MODIFIED);
    assert!(applied.body.is_empty());
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
}

#[test]
fn get_if_match_mismatch_returns_412_with_validators() {
    let applied = apply_semantics(
        &get(&[("if-match", "\"other\"")]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::PRECONDITION_FAILED);
    assert!(applied.body.is_empty());
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
    assert!(applied.headers.contains_str("last-modified"));
    assert!(!applied.headers.contains_str("content-type"));
}

#[test]
fn put_failing_if_match_returns_412() {
    let request = request(Method::Put, &[("if-match", "\"other\"")]);
    let applied = apply_semantics(&request, ok_response(), &validators(), now());
    assert_eq!(applied.status, StatusCode::PRECONDITION_FAILED);
    assert!(applied.body.is_empty());
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
    assert!(applied.headers.contains_str("last-modified"));
    assert!(!applied.headers.contains_str("accept-ranges"));
    assert!(!applied.headers.contains_str("content-type"));
}

#[test]
fn put_if_none_match_wildcard_returns_412() {
    let request = request(Method::Put, &[("if-none-match", "*")]);
    let applied = apply_semantics(&request, ok_response(), &validators(), now());
    assert_eq!(applied.status, StatusCode::PRECONDITION_FAILED);
    assert!(applied.body.is_empty());
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
    assert!(!applied.headers.contains_str("accept-ranges"));
}

#[test]
fn put_no_precondition_with_range_is_left_unchanged() {
    let original = ok_response();
    let applied = apply_semantics(
        &request(Method::Put, &[("range", "bytes=0-3")]),
        original.clone(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::OK);
    assert_eq!(applied.headers, original.headers);
    assert_eq!(applied.body, original.body);
}

#[test]
fn post_with_range_is_left_completely_unchanged() {
    let original = ok_response();
    let applied = apply_semantics(
        &request(Method::Post, &[("range", "bytes=0-3")]),
        original.clone(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, original.status);
    assert_eq!(applied.headers, original.headers);
    assert_eq!(applied.body, original.body);
}

#[test]
fn single_range_returns_206_with_slice_and_content_range() {
    let applied = apply_semantics(
        &get(&[("range", "bytes=2-5")]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(applied.body, Bytes::from_static(b"2345"));
    assert_eq!(
        header(&applied, "content-range").as_deref(),
        Some("bytes 2-5/16")
    );
    assert_eq!(header(&applied, "content-length").as_deref(), Some("4"));
    assert_eq!(header(&applied, "accept-ranges").as_deref(), Some("bytes"));
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
    assert_eq!(
        header(&applied, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        header(&applied, "cache-control").as_deref(),
        Some("max-age=60")
    );
}

#[test]
fn unsatisfiable_range_returns_416_with_open_ended_content_range() {
    let applied = apply_semantics(
        &get(&[("range", "bytes=100-200")]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert!(applied.body.is_empty());
    assert_eq!(
        header(&applied, "content-range").as_deref(),
        Some("bytes */16")
    );
    assert_eq!(header(&applied, "content-length").as_deref(), Some("0"));
    assert_eq!(header(&applied, "accept-ranges").as_deref(), Some("bytes"));
    assert!(!applied.headers.contains_str("content-type"));
}

#[test]
fn multiple_ranges_return_206_multipart_byteranges() {
    let applied = apply_semantics(
        &get(&[("range", "bytes=0-1,8-9")]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::PARTIAL_CONTENT);
    let content_type = header(&applied, "content-type").expect("multipart content type");
    assert!(content_type.starts_with("multipart/byteranges; boundary="));
    let boundary = content_type
        .split_once("boundary=")
        .expect("boundary parameter")
        .1
        .to_owned();
    let body = String::from_utf8(applied.body.to_vec()).expect("utf-8 multipart body");
    assert!(body.contains(&format!("--{boundary}\r\n")));
    assert!(body.contains(
        "--{boundary}--\r\n"
            .replace("{boundary}", &boundary)
            .as_str()
    ));
    assert!(body.contains("Content-Range: bytes 0-1/16"));
    assert!(body.contains("Content-Range: bytes 8-9/16"));
    assert!(body.contains("Content-Type: text/plain; charset=utf-8"));
    assert!(body.contains("01"));
    assert!(body.contains("89"));
    assert_eq!(
        header(&applied, "content-length"),
        Some(applied.body.len().to_string())
    );
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
}

#[test]
fn if_range_date_mismatch_falls_back_to_full_200() {
    let applied = apply_semantics(
        &get(&[
            ("range", "bytes=0-3"),
            ("if-range", "Tue, 15 Nov 1994 08:12:31 GMT"),
        ]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::OK);
    assert_eq!(applied.body, BODY);
    assert!(!applied.headers.contains_str("content-range"));
    assert_eq!(header(&applied, "content-length").as_deref(), Some("16"));
    assert_eq!(header(&applied, "accept-ranges").as_deref(), Some("bytes"));
}

#[test]
fn if_range_etag_match_and_last_modified_date_match_return_206() {
    let by_etag = apply_semantics(
        &get(&[("range", "bytes=0-3"), ("if-range", "\"v1\"")]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(by_etag.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(by_etag.body, Bytes::from_static(b"0123"));
    assert_eq!(
        header(&by_etag, "content-range").as_deref(),
        Some("bytes 0-3/16")
    );

    let date = HttpDate::from_unix_timestamp(LAST_MODIFIED)
        .expect("valid date")
        .to_string();
    let by_date = apply_semantics(
        &get(&[("range", "bytes=0-3"), ("if-range", date.as_str())]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(by_date.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(by_date.body, Bytes::from_static(b"0123"));
}

#[test]
fn head_with_range_keeps_headers_but_drops_body() {
    let applied = apply_semantics(
        &head(&[("range", "bytes=4-")]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::PARTIAL_CONTENT);
    assert!(applied.body.is_empty());
    assert_eq!(
        header(&applied, "content-range").as_deref(),
        Some("bytes 4-15/16")
    );
    assert_eq!(header(&applied, "content-length").as_deref(), Some("12"));
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"v1\""));
}

#[test]
fn post_is_left_completely_unchanged() {
    let original = ok_response();
    let applied = apply_semantics(
        &request(Method::Post, &[]),
        original.clone(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, original.status);
    assert_eq!(applied.headers, original.headers);
    assert_eq!(applied.body, original.body);
}

#[test]
fn stream_and_upgrade_responses_are_left_unchanged() {
    let streaming = Response::stream(StatusCode::OK, Headers::new(), StreamBody::empty());
    let applied = apply_semantics(
        &get(&[("range", "bytes=0-1")]),
        streaming.clone(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::OK);
    assert!(applied.is_stream());
    assert!(!applied.headers.contains_str("etag"));
    assert!(!applied.headers.contains_str("accept-ranges"));

    let upgrading = Response::websocket();
    let applied = apply_semantics(&get(&[]), upgrading.clone(), &validators(), now());
    assert_eq!(applied.status, StatusCode::SWITCHING_PROTOCOLS);
    assert!(applied.upgrade.is_some());
}

#[test]
fn non_ok_status_is_left_unchanged() {
    let original = Response::text("gone").status(StatusCode::NOT_FOUND);
    let applied = apply_semantics(&get(&[]), original.clone(), &validators(), now());
    assert_eq!(applied.status, StatusCode::NOT_FOUND);
    assert!(!applied.headers.contains_str("etag"));
    assert!(!applied.headers.contains_str("accept-ranges"));
}

#[test]
fn empty_body_publishes_zero_content_length_and_range_yields_416() {
    let plain = apply_semantics(
        &get(&[]),
        Response::empty(StatusCode::OK),
        &validators(),
        now(),
    );
    assert_eq!(plain.status, StatusCode::OK);
    assert!(plain.body.is_empty());
    assert_eq!(header(&plain, "content-length").as_deref(), Some("0"));
    assert_eq!(header(&plain, "etag").as_deref(), Some("\"v1\""));

    let ranged = apply_semantics(
        &get(&[("range", "bytes=0-10")]),
        Response::empty(StatusCode::OK),
        &validators(),
        now(),
    );
    assert_eq!(ranged.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert!(ranged.body.is_empty());
    assert_eq!(
        header(&ranged, "content-range").as_deref(),
        Some("bytes */0")
    );
}

#[test]
fn invalid_range_syntax_is_ignored_and_keeps_full_200() {
    let applied = apply_semantics(
        &get(&[("range", "bytes=abc")]),
        ok_response(),
        &validators(),
        now(),
    );
    assert_eq!(applied.status, StatusCode::OK);
    assert_eq!(applied.body, BODY);
    assert_eq!(header(&applied, "content-length").as_deref(), Some("16"));
    assert!(!applied.headers.contains_str("content-range"));
}

#[test]
fn existing_response_etag_header_is_not_overwritten() {
    let original = Response::text(BODY).header("etag", "\"custom\"");
    let applied = apply_semantics(&get(&[]), original, &validators(), now());
    assert_eq!(header(&applied, "etag").as_deref(), Some("\"custom\""));
}
