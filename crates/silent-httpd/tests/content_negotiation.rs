use bytes::Bytes;
use silent_http::{BodyKind, Headers, Method, RequestHead, StatusCode, StreamBody, Version};
use silent_httpd::content_negotiation::{
    add_vary, negotiate, negotiated_response, not_acceptable_response,
};
use silent_httpd::{Request, Response};

const JSON_HTML: &[&str] = &["application/json", "text/html"];

fn request_with_accept(accept: Option<&str>) -> Request {
    let mut headers = Headers::new();
    if let Some(value) = accept {
        headers.append_str("accept", value).unwrap();
    }
    let head = RequestHead {
        method: Method::Get,
        target: Bytes::from_static(b"/resource"),
        version: Version::Http11,
        headers,
        body: BodyKind::None,
    };
    Request::new(head, Bytes::new())
}

fn header_value(response: &Response, name: &str) -> Option<String> {
    response
        .headers
        .get_str(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

#[test]
fn negotiate_returns_supported_media_type() {
    let request = request_with_accept(Some("application/json"));
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "application/json");
    assert_eq!(negotiated.q, 1000);
}

#[test]
fn negotiate_respects_quality_weights() {
    let request = request_with_accept(Some("text/html;q=0.9, application/json;q=0.8"));
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "text/html");
    assert_eq!(negotiated.q, 900);
}

#[test]
fn negotiate_prefers_highest_quality_out_of_order() {
    let request = request_with_accept(Some("text/html;q=0.5, application/json;q=0.9"));
    let negotiated = negotiate(&request, &["text/html", "application/json"]).unwrap();
    assert_eq!(negotiated.media_type, "application/json");
    assert_eq!(negotiated.q, 900);
}

#[test]
fn negotiate_wildcard_selects_first_supported() {
    let request = request_with_accept(Some("*/*"));
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "application/json");
    assert_eq!(negotiated.q, 1000);
}

#[test]
fn negotiate_subtype_wildcard() {
    let request = request_with_accept(Some("text/*;q=0.7"));
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "text/html");
    assert_eq!(negotiated.q, 700);
}

#[test]
fn negotiate_without_accept_selects_first_supported() {
    let request = request_with_accept(None);
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "application/json");
    assert_eq!(negotiated.q, 1000);
}

#[test]
fn negotiate_with_empty_accept_selects_first_supported() {
    let request = request_with_accept(Some(""));
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "application/json");
    assert_eq!(negotiated.q, 1000);
}

#[test]
fn negotiate_matches_media_type_parameters() {
    let request = request_with_accept(Some("text/html;charset=utf-8"));
    let negotiated = negotiate(&request, &["text/html;charset=utf-8"]).unwrap();
    assert_eq!(negotiated.media_type, "text/html;charset=utf-8");
    assert_eq!(negotiated.q, 1000);
}

#[test]
fn negotiate_rejects_unsupported_media_type() {
    let request = request_with_accept(Some("image/png"));
    let error = negotiate(&request, JSON_HTML).unwrap_err();
    assert_eq!(error.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(error.body, Bytes::new());
    assert_eq!(header_value(&error, "vary").as_deref(), Some("Accept"));
    assert_eq!(
        header_value(&error, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
}

#[test]
fn negotiate_prefers_type_rejected_by_zero_quality() {
    let request = request_with_accept(Some("text/html;q=0, application/json"));
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "application/json");
    assert_eq!(negotiated.q, 1000);
}

#[test]
fn negotiate_rejects_zero_quality_for_every_candidate() {
    let request = request_with_accept(Some("text/html;q=0, application/json;q=0"));
    let error = negotiate(&request, JSON_HTML).unwrap_err();
    assert_eq!(error.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(header_value(&error, "vary").as_deref(), Some("Accept"));
}

#[test]
fn negotiate_ignores_malformed_ranges() {
    let request = request_with_accept(Some("text/, application/json"));
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "application/json");

    let request = request_with_accept(Some("text/"));
    let negotiated = negotiate(&request, JSON_HTML).unwrap();
    assert_eq!(negotiated.media_type, "application/json");
    assert_eq!(negotiated.q, 1000);
}

#[test]
fn negotiate_rejects_empty_supported() {
    let with_accept = request_with_accept(Some("*/*"));
    let error = negotiate(&with_accept, &[]).unwrap_err();
    assert_eq!(error.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(header_value(&error, "vary").as_deref(), Some("Accept"));

    let without_accept = request_with_accept(None);
    let error = negotiate(&without_accept, &[]).unwrap_err();
    assert_eq!(error.status, StatusCode::NOT_ACCEPTABLE);
}

#[test]
fn not_acceptable_response_shape() {
    let response = not_acceptable_response();
    assert_eq!(response.status.as_u16(), 406);
    assert_eq!(response.status, StatusCode::NOT_ACCEPTABLE);
    assert!(response.body.is_empty());
    assert!(!response.is_stream());
    assert!(!response.is_websocket());
    assert_eq!(header_value(&response, "Vary").as_deref(), Some("Accept"));
    assert_eq!(
        header_value(&response, "Content-Type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
}

#[test]
fn add_vary_sets_header_when_absent() {
    let mut response = Response::text("hello");
    add_vary(&mut response, "Accept");
    assert_eq!(response.headers.count_str("vary"), 1);
    assert_eq!(header_value(&response, "vary").as_deref(), Some("Accept"));
}

#[test]
fn add_vary_appends_to_existing_value() {
    let mut response = Response::text("hello");
    add_vary(&mut response, "Accept");
    add_vary(&mut response, "Accept-Encoding");
    assert_eq!(response.headers.count_str("vary"), 1);
    assert_eq!(
        header_value(&response, "vary").as_deref(),
        Some("Accept, Accept-Encoding")
    );
}

#[test]
fn add_vary_ignores_duplicate_regardless_of_case() {
    let mut response = Response::text("hello");
    add_vary(&mut response, "accept");
    add_vary(&mut response, "Accept");
    add_vary(&mut response, "ACCEPT");
    assert_eq!(response.headers.count_str("vary"), 1);
    assert_eq!(header_value(&response, "vary").as_deref(), Some("accept"));
}

#[test]
fn add_vary_merges_multiple_headers_without_duplicates() {
    let mut response = Response::text("hello");
    response.headers.append_str("vary", "Accept").unwrap();
    response.headers.append_str("vary", "Origin").unwrap();
    response
        .headers
        .append_str("vary", "accept, Accept-Language")
        .unwrap();
    add_vary(&mut response, "Accept-Encoding");
    assert_eq!(response.headers.count_str("vary"), 1);
    assert_eq!(
        header_value(&response, "vary").as_deref(),
        Some("Accept, Origin, Accept-Language, Accept-Encoding")
    );
}

#[test]
fn add_vary_keeps_wildcard_and_ignores_blank_field() {
    let mut response = Response::text("hello");
    response.headers.append_str("vary", "*").unwrap();
    add_vary(&mut response, "Accept");
    assert_eq!(header_value(&response, "vary").as_deref(), Some("*"));

    let mut blank = Response::text("hello");
    add_vary(&mut blank, "");
    add_vary(&mut blank, "   ");
    assert_eq!(blank.headers.count_str("vary"), 0);
}

#[test]
fn add_vary_does_not_touch_other_headers_or_body() {
    let mut response = Response::html("<p>hi</p>").status(StatusCode::CREATED);
    add_vary(&mut response, "Accept");
    assert_eq!(response.status, StatusCode::CREATED);
    assert_eq!(response.body, Bytes::from_static(b"<p>hi</p>"));
    assert_eq!(
        header_value(&response, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
}

#[test]
fn negotiated_response_adds_vary_and_keeps_content_type() {
    let request = request_with_accept(Some("text/html;q=0.9, application/json;q=0.8"));
    let response = Response::text("payload");
    let response = negotiated_response(&request, JSON_HTML, response);
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body, Bytes::from_static(b"payload"));
    assert_eq!(
        header_value(&response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(header_value(&response, "vary").as_deref(), Some("Accept"));
}

#[test]
fn negotiated_response_sets_content_type_when_missing() {
    let request = request_with_accept(Some("application/json"));
    let response = Response::new(StatusCode::OK, Bytes::from_static(b"{}"));
    let response = negotiated_response(&request, JSON_HTML, response);
    assert_eq!(
        header_value(&response, "content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(header_value(&response, "vary").as_deref(), Some("Accept"));
}

#[test]
fn negotiated_response_keeps_existing_vary() {
    let request = request_with_accept(Some("text/html"));
    let mut response = Response::text("payload");
    response.headers.append_str("vary", "Origin").unwrap();
    let response = negotiated_response(&request, JSON_HTML, response);
    assert_eq!(response.headers.count_str("vary"), 1);
    assert_eq!(
        header_value(&response, "vary").as_deref(),
        Some("Origin, Accept")
    );
}

#[test]
fn negotiated_response_skips_stream_responses() {
    let request = request_with_accept(Some("image/png"));
    let response = Response::stream(
        StatusCode::OK,
        Headers::new(),
        StreamBody::from_iter(vec![Bytes::from_static(b"chunk")]),
    );
    let response = negotiated_response(&request, JSON_HTML, response);
    assert!(response.is_stream());
    assert_eq!(response.status, StatusCode::OK);
    assert!(!response.headers.contains_str("vary"));
    assert!(!response.headers.contains_str("content-type"));
}

#[test]
fn negotiated_response_skips_upgrade_responses() {
    let request = request_with_accept(Some("image/png"));
    let response = Response::websocket();
    let response = negotiated_response(&request, JSON_HTML, response);
    assert!(response.is_websocket());
    assert_eq!(response.status, StatusCode::SWITCHING_PROTOCOLS);
    assert!(!response.headers.contains_str("vary"));
}

#[test]
fn negotiated_response_returns_not_acceptable_on_conflict() {
    let request = request_with_accept(Some("image/png"));
    let response = Response::text("payload");
    let response = negotiated_response(&request, JSON_HTML, response);
    assert_eq!(response.status, StatusCode::NOT_ACCEPTABLE);
    assert!(response.body.is_empty());
    assert_eq!(header_value(&response, "vary").as_deref(), Some("Accept"));
    assert_eq!(
        header_value(&response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
}

#[test]
fn negotiated_response_returns_not_acceptable_for_empty_supported() {
    let request = request_with_accept(Some("text/html"));
    let response = negotiated_response(&request, &[], Response::text("payload"));
    assert_eq!(response.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(response.headers.count_str("vary"), 1);
    assert_eq!(header_value(&response, "vary").as_deref(), Some("Accept"));
}
