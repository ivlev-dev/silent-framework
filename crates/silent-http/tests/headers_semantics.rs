use silent_http::{HeaderName, HeaderValue, Headers, HttpError};

#[test]
fn header_name_parse_lowercases_and_compares() {
    let parsed: HeaderName = HeaderName::parse(b"Content-TYPE").unwrap();
    let static_name: HeaderName = HeaderName::from_static("content-type").unwrap();
    assert_eq!(parsed, static_name);
    assert_eq!(parsed.as_str(), "content-type");
    assert_eq!(parsed.as_bytes(), b"content-type");
    assert_eq!(parsed.len(), 12);
    assert!(!parsed.is_empty());
    assert!(parsed.eq_ignore_ascii_case("CONTENT-TYPE"));
    assert!(parsed.eq_ignore_ascii_case("content-type"));
    assert!(!parsed.eq_ignore_ascii_case("content_type"));
}

#[test]
fn header_name_rejects_invalid_tokens() {
    assert_eq!(HeaderName::parse(&[]), Err(HttpError::InvalidHeaderName));
    assert_eq!(HeaderName::parse(b"x y"), Err(HttpError::InvalidHeaderName));
    assert_eq!(HeaderName::parse(b"x:y"), Err(HttpError::InvalidHeaderName));
    assert_eq!(
        HeaderName::parse("x\x01foo".as_bytes()),
        Err(HttpError::InvalidHeaderName)
    );
    assert_eq!(
        HeaderName::parse(&[0x80, 0x81]),
        Err(HttpError::InvalidHeaderName)
    );
    assert_eq!(
        HeaderName::from_static("X-Foo"),
        Err(HttpError::InvalidHeaderName)
    );
    assert_eq!(
        HeaderName::from_static(""),
        Err(HttpError::InvalidHeaderName)
    );
    assert_eq!(
        HeaderName::from_static("bad name"),
        Err(HttpError::InvalidHeaderName)
    );
}

#[test]
fn header_name_try_from_str_and_bytes() {
    let from_str: HeaderName = HeaderName::try_from("X-Ping").unwrap();
    let from_bytes: HeaderName = HeaderName::try_from(&b"X-Ping"[..]).unwrap();
    assert_eq!(from_str, from_bytes);
    assert_eq!(from_str.as_str(), "x-ping");
    assert!(HeaderName::try_from("bad name").is_err());
    assert!(HeaderName::try_from(&b"bad\xe9"[..]).is_err());
}

#[test]
fn header_value_parse_accepts_valid_and_rejects_controls() {
    let value: HeaderValue = HeaderValue::parse(b"Hello, World!").unwrap();
    assert_eq!(value.as_bytes(), b"Hello, World!");
    assert_eq!(value.to_str().unwrap(), "Hello, World!");
    assert_eq!(value.len(), 13);
    assert!(!value.is_empty());
    assert!(value.eq_ignore_ascii_case(b"hello, world!"));
    assert!(!value.eq_ignore_ascii_case(b"hello world!"));

    let tabbed: HeaderValue = HeaderValue::parse(b"a\tb").unwrap();
    assert_eq!(tabbed.as_bytes(), b"a\tb");

    let empty: HeaderValue = HeaderValue::parse(b"").unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.to_str().unwrap(), "");

    assert_eq!(
        HeaderValue::parse(b"bad\r\nvalue"),
        Err(HttpError::InvalidHeaderValue)
    );
    assert_eq!(
        HeaderValue::parse(&[0x00]),
        Err(HttpError::InvalidHeaderValue)
    );
    assert_eq!(
        HeaderValue::parse(&[0x7f]),
        Err(HttpError::InvalidHeaderValue)
    );
}

#[test]
fn header_value_from_static_try_from_and_utf8_errors() {
    let static_value: HeaderValue = HeaderValue::from_static("text/plain").unwrap();
    assert_eq!(static_value, HeaderValue::parse(b"text/plain").unwrap());
    assert_eq!(
        HeaderValue::from_static("bad\x01value"),
        Err(HttpError::InvalidHeaderValue)
    );
    assert_eq!(
        HeaderValue::from_static("bad\nvalue"),
        Err(HttpError::InvalidHeaderValue)
    );

    let from_str: HeaderValue = HeaderValue::try_from("keep-alive").unwrap();
    let from_bytes: HeaderValue = HeaderValue::try_from(&b"keep-alive"[..]).unwrap();
    assert_eq!(from_str, from_bytes);

    let high_bytes: HeaderValue = HeaderValue::parse(&[0x66, 0x80, 0xff]).unwrap();
    assert_eq!(high_bytes.len(), 3);
    assert!(!high_bytes.is_empty());
    assert_eq!(high_bytes.to_str(), Err(HttpError::InvalidHeaderValue));
}

#[test]
fn append_and_read_back_all_accessors() {
    let mut headers: Headers = Headers::new();
    assert!(headers.is_empty());
    assert_eq!(headers.len(), 0);

    headers.append_str("X-Custom", "one").unwrap();
    let name: HeaderName = HeaderName::parse(b"x-custom").unwrap();
    let value: HeaderValue = HeaderValue::parse(b"two").unwrap();
    headers.append(name.clone(), value);
    headers.append_static("x-custom", "three").unwrap();

    assert_eq!(headers.len(), 3);
    assert!(!headers.is_empty());

    let first: &HeaderValue = headers.get(&name).unwrap();
    assert_eq!(first.to_str().unwrap(), "one");
    let first_str: &HeaderValue = headers.get_str("X-CUSTOM").unwrap();
    assert_eq!(first_str.to_str().unwrap(), "one");
    assert!(headers
        .get(&HeaderName::from_static("missing").unwrap())
        .is_none());
    assert!(headers.get_str("missing").is_none());

    let by_name: Vec<&str> = headers
        .get_all(&name)
        .filter_map(|v| v.to_str().ok())
        .collect();
    let by_str: Vec<&str> = headers
        .get_all_str("X-Custom")
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(by_name, vec!["one", "two", "three"]);
    assert_eq!(by_str, by_name);

    assert_eq!(headers.count_str("x-custom"), 3);
    assert_eq!(headers.count_str("X-CUSTOM"), 3);
    assert!(headers.contains_str("x-CuStOm"));
    assert_eq!(headers.count_str("missing"), 0);
    assert!(!headers.contains_str("missing"));
}

#[test]
fn append_str_validates_and_leaves_state_untouched_on_error() {
    let mut headers: Headers = Headers::new();
    headers.append_static("x-ok", "1").unwrap();
    let total_before: usize = headers.total_bytes();

    assert_eq!(
        headers.append_str("", "v"),
        Err(HttpError::InvalidHeaderName)
    );
    assert_eq!(
        headers.append_str("bad name", "v"),
        Err(HttpError::InvalidHeaderName)
    );
    assert_eq!(
        headers.append_str("x-ok", "bad\x07value"),
        Err(HttpError::InvalidHeaderValue)
    );
    assert_eq!(
        headers.insert_str("also bad name", "v"),
        Err(HttpError::InvalidHeaderName)
    );
    assert_eq!(
        headers.insert_str("x-ok", "bad\x00value"),
        Err(HttpError::InvalidHeaderValue)
    );

    assert_eq!(headers.len(), 1);
    assert_eq!(headers.total_bytes(), total_before);
    assert_eq!(headers.get_str("x-ok").unwrap().to_str().unwrap(), "1");
}

#[test]
fn preserves_insertion_order_and_duplicate_names() {
    let mut headers: Headers = Headers::new();
    headers.append_static("set-cookie", "a=1").unwrap();
    headers.append_static("x-middle", "m").unwrap();
    headers.append_static("set-cookie", "b=2").unwrap();
    headers.append_static("Set-Cookie", "c=3").unwrap();

    let pairs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(n, v)| (n.as_str(), v.to_str().unwrap()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("set-cookie", "a=1"),
            ("x-middle", "m"),
            ("set-cookie", "b=2"),
            ("Set-Cookie", "c=3"),
        ]
    );

    let cookies: Vec<&str> = headers
        .get_all_str("Set-Cookie")
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(cookies, vec!["a=1", "b=2", "c=3"]);
    assert_eq!(headers.count_str("set-cookie"), 3);
    assert_eq!(
        headers.get_str("set-cookie").unwrap().to_str().unwrap(),
        "a=1"
    );
}

#[test]
fn insert_replaces_all_values_and_moves_entry_to_end() {
    let mut headers: Headers = Headers::new();
    headers.append_static("x", "1").unwrap();
    headers.append_static("y", "2").unwrap();
    headers.append_static("x", "3").unwrap();
    assert_eq!(headers.count_str("x"), 2);

    headers.insert_str("x", "4").unwrap();
    let pairs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(n, v)| (n.as_str(), v.to_str().unwrap()))
        .collect();
    assert_eq!(pairs, vec![("y", "2"), ("x", "4")]);
    assert_eq!(headers.count_str("X"), 1);
    assert_eq!(headers.len(), 2);
    assert_eq!(headers.total_bytes(), 4);

    let name: HeaderName = HeaderName::parse(b"X").unwrap();
    let value: HeaderValue = HeaderValue::from_static("5").unwrap();
    headers.insert(name, value);
    assert_eq!(headers.get_str("x").unwrap().to_str().unwrap(), "5");
    assert_eq!(headers.count_str("x"), 1);
}

#[test]
fn remove_clears_all_occurrences_and_state() {
    let mut headers: Headers = Headers::new();
    headers.append_static("x-multi", "a").unwrap();
    headers.append_static("x-multi", "b").unwrap();
    headers.append_static("x-keep", "k").unwrap();
    let before_total: usize = headers.total_bytes();

    let name: HeaderName = HeaderName::parse(b"X-MULTI").unwrap();
    headers.remove(&name);
    assert_eq!(headers.count_str("x-multi"), 0);
    assert!(headers.get_str("x-multi").is_none());
    assert!(!headers.contains_str("x-multi"));
    assert!(headers.get_str("x-keep").is_some());
    assert!(headers.total_bytes() < before_total);
    assert_eq!(headers.len(), 1);

    headers.remove(&HeaderName::from_static("never-there").unwrap());
    headers.remove_str("never-there");
    assert_eq!(headers.len(), 1);

    headers.remove_str("X-KEEP");
    assert!(headers.is_empty());
    assert_eq!(headers.total_bytes(), 0);
}

#[test]
fn remove_and_get_str_work_for_special_headers() {
    let mut headers: Headers = Headers::with_capacity(8);
    headers.append_str("Content-Length", "10").unwrap();
    headers.append_str("content-length", "10").unwrap();
    headers.append_str("Host", "example.com").unwrap();
    headers.append_str("Connection", "keep-alive").unwrap();
    assert_eq!(headers.count_str("content-length"), 2);

    headers.remove_str("CONTENT-LENGTH");
    assert_eq!(headers.count_str("content-length"), 0);
    assert!(headers.get_str("content-length").is_none());
    assert!(!headers.contains_str("content-length"));
    assert_eq!(headers.count_str("connection"), 1);

    let host_name: HeaderName = HeaderName::parse(b"HOST").unwrap();
    headers.remove(&host_name);
    assert!(!headers.contains_str("Host"));
    assert!(headers.get_str("host").is_none());

    let kept: usize = headers.total_bytes();
    headers.clear();
    assert!(headers.is_empty());
    assert_eq!(headers.len(), 0);
    assert_eq!(headers.total_bytes(), 0);
    assert!(kept > 0);
    assert!(!headers.contains_str("connection"));
    assert_eq!(headers.count_str("Connection"), 0);
}

#[test]
fn has_token_matches_case_insensitively_with_ows_and_lists() {
    let mut headers: Headers = Headers::new();
    headers
        .append_static("connection", "Keep-Alive,  Upgrade\t,close")
        .unwrap();
    headers
        .append_static("x-flags", " Alpha ,BETA, gamma ")
        .unwrap();
    headers.append_static("x-flags", "delta,,epsilon").unwrap();

    assert!(headers.has_token("Connection", b"upgrade"));
    assert!(headers.has_token("connection", b"CLOSE"));
    assert!(headers.has_token("connection", b"keep-alive"));
    assert!(!headers.has_token("connection", b"keep"));
    assert!(!headers.has_token("connection", b"downgrade"));

    assert!(headers.has_token("X-Flags", b"alpha"));
    assert!(headers.has_token("x-flags", b"bEtA"));
    assert!(headers.has_token("x-flags", b"gamma"));
    assert!(headers.has_token("x-flags", b"DELTA"));
    assert!(headers.has_token("x-flags", b"epsilon"));
    assert!(!headers.has_token("x-flags", b"alph"));

    assert!(!headers.has_token("missing", b"close"));
    assert!(!headers.has_token("transfer-encoding", b"chunked"));
    assert!(!headers.has_token("connection", b""));
}

#[test]
fn total_bytes_and_len_track_every_operation() {
    let mut headers: Headers = Headers::new();
    assert_eq!(headers.total_bytes(), 0);
    assert!(headers.is_empty());

    headers.append_str("x-a", "1").unwrap();
    assert_eq!(headers.total_bytes(), 4);
    headers.append_static("x-a", "22").unwrap();
    assert_eq!(headers.total_bytes(), 9);
    assert_eq!(headers.len(), 2);
    headers.insert_str("x-a", "3").unwrap();
    assert_eq!(headers.total_bytes(), 4);
    assert_eq!(headers.len(), 1);

    headers.append_static("content-length", "123").unwrap();
    let with_body_size: usize = headers.total_bytes();
    assert_eq!(with_body_size, 4 + 14 + 3);
    headers.remove_str("content-length");
    assert_eq!(headers.total_bytes(), 4);

    headers.clear();
    assert_eq!(headers.total_bytes(), 0);
    headers.append_static("x-a", "").unwrap();
    assert_eq!(headers.total_bytes(), 3);
    assert_eq!(headers.len(), 1);
    assert_eq!(headers.get_str("x-a").unwrap().len(), 0);
}

#[test]
fn header_value_inline_boundary_preserves_behavior() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    for length in [0usize, 1, 22, 23, 24, 31, 32, 48] {
        let raw: String = std::iter::repeat_n('v', length).collect();
        let parsed = HeaderValue::parse(raw.as_bytes()).unwrap();
        let statik = HeaderValue::from_static(Box::leak(raw.clone().into_boxed_str())).unwrap();
        let cloned = parsed.clone();
        assert_eq!(parsed.as_bytes(), raw.as_bytes());
        assert_eq!(parsed, cloned);
        assert_eq!(parsed, statik);
        assert_eq!(parsed.len(), length);
        let mut first = DefaultHasher::new();
        let mut second = DefaultHasher::new();
        parsed.hash(&mut first);
        statik.hash(&mut second);
        assert_eq!(first.finish(), second.finish());
    }
}

#[test]
fn known_header_names_compare_equal_to_parsed_names() {
    for name in [
        "Host",
        "CONNECTION",
        "Content-Length",
        "X-Custom-Header",
        "Range",
    ] {
        let parsed = HeaderName::parse(name.as_bytes()).unwrap();
        let lower = name.to_ascii_lowercase();
        let from_static =
            HeaderName::from_static(Box::leak(name.to_ascii_lowercase().into_boxed_str())).unwrap();
        assert_eq!(parsed.as_str(), lower);
        assert_eq!(parsed, from_static);
        assert!(parsed.eq_ignore_ascii_case(&lower));
    }
}

#[test]
fn error_variants_expose_expected_messages() {
    assert_eq!(
        HttpError::InvalidHeaderName.message(),
        "invalid header name"
    );
    assert_eq!(
        HttpError::InvalidHeaderValue.message(),
        "invalid header value"
    );
    let display: String = HttpError::InvalidHeaderName.to_string();
    assert_eq!(display, "invalid header name");
}
