use silent_http::conditional::{
    evaluate_if_range, evaluate_if_range_with_date_strength, evaluate_preconditions, ETag,
    HttpDate, IfRangeResult, PreconditionResult,
};
use silent_http::{Headers, Method};

fn headers(pairs: &[(&str, &str)]) -> Headers {
    let mut headers = Headers::new();
    for (name, value) in pairs {
        headers.append_str(name, value).unwrap();
    }
    headers
}

fn date(input: &str) -> HttpDate {
    HttpDate::parse(input).unwrap()
}

fn now() -> HttpDate {
    date("Tue, 15 Dec 2026 12:00:00 GMT")
}

#[test]
fn etag_parse_and_format() {
    let strong = ETag::parse("\"abc\"").unwrap();
    assert!(strong.is_strong());
    assert!(!strong.is_weak());
    assert_eq!(strong.opaque_tag(), "abc");
    assert_eq!(strong.to_string(), "\"abc\"");

    let weak = ETag::parse("\"W/abc\"").unwrap();
    assert!(!weak.is_weak());
    assert_eq!(weak.opaque_tag(), "W/abc");

    let weak = ETag::parse("W/\"abc\"").unwrap();
    assert!(weak.is_weak());
    assert_eq!(weak.opaque_tag(), "abc");
    assert_eq!(weak.to_string(), "W/\"abc\"");

    let bytes = ETag::parse_bytes(b"W/\"xyz\"").unwrap();
    assert_eq!(bytes, ETag::weak("xyz"));
    assert_eq!(ETag::strong("a\"b"), ETag::strong("a\"b"));
}

#[test]
fn etag_invalid() {
    assert!(ETag::parse("").is_none());
    assert!(ETag::parse("\"abc").is_none());
    assert!(ETag::parse("abc\"").is_none());
    assert!(ETag::parse("abc").is_none());
    assert!(ETag::parse("\"\"").is_some());
    assert!(ETag::parse("w/\"abc\"").is_none());
    assert!(ETag::parse("W/abc").is_none());
    assert!(ETag::parse("\"a b\"").is_none());
}

#[test]
fn etag_comparison() {
    let strong = ETag::strong("abc");
    let weak_same = ETag::weak("abc");
    let strong_other = ETag::strong("other");
    let weak_other = ETag::weak("other");

    assert!(strong.strong_eq(&ETag::strong("abc")));
    assert!(!strong.strong_eq(&weak_same));
    assert!(!weak_same.strong_eq(&weak_same));
    assert!(!strong.strong_eq(&strong_other));

    assert!(strong.weak_eq(&weak_same));
    assert!(weak_same.weak_eq(&strong));
    assert!(weak_same.weak_eq(&weak_same));
    assert!(weak_same.weak_eq(&ETag::weak("abc")));
    assert!(!strong.weak_eq(&strong_other));
    assert!(!weak_same.weak_eq(&weak_other));
}

#[test]
fn http_date_imf_fixdate() {
    let parsed = date("Sun, 06 Nov 1994 08:49:37 GMT");
    assert_eq!(parsed.to_string(), "Sun, 06 Nov 1994 08:49:37 GMT");
    assert_eq!(parsed.parts(), (1994, 11, 6, 8, 49, 37));
    assert_eq!(parsed.as_unix_timestamp(), 784111777);
}

#[test]
fn http_date_obsolete_formats() {
    let imf = date("Sun, 06 Nov 1994 08:49:37 GMT");
    let rfc850 = date("Sunday, 06-Nov-94 08:49:37 GMT");
    let asctime = date("Sun Nov  6 08:49:37 1994");
    assert_eq!(imf, rfc850);
    assert_eq!(imf, asctime);
    assert_eq!(rfc850.to_string(), "Sun, 06 Nov 1994 08:49:37 GMT");
    assert_eq!(asctime.to_string(), "Sun, 06 Nov 1994 08:49:37 GMT");
}

#[test]
fn http_date_invalid() {
    assert!(HttpDate::parse("").is_none());
    assert!(HttpDate::parse("not a date").is_none());
    assert!(HttpDate::parse("Sun, 06 Nov 1994 08:49:37").is_none());
    assert!(HttpDate::parse("Sun, 06 Nov 1994 08:49:37 UTC").is_none());
    assert!(HttpDate::parse("Sun, 31 Nov 1994 08:49:37 GMT").is_none());
    assert!(HttpDate::parse("Sun, 06 Nov 1994 24:00:00 GMT").is_none());
    assert!(HttpDate::parse("Mon, 06 Nov 1994 08:49:37 GMT").is_none());
    assert!(HttpDate::parse("Sun, 06 Nov 94 08:49:37 GMT").is_none());
    assert!(HttpDate::parse("Sun, 29 Feb 1994 08:49:37 GMT").is_none());
    assert!(HttpDate::parse("Thu, 29 Feb 1996 08:49:37 GMT").is_some());
}

#[test]
fn http_date_epoch_and_roundtrip() {
    let epoch = HttpDate::from_unix_timestamp(0).unwrap();
    assert_eq!(epoch.to_string(), "Thu, 01 Jan 1970 00:00:00 GMT");
    let parsed = date("Thu, 01 Jan 1970 00:00:00 GMT");
    assert_eq!(epoch, parsed);
    for timestamp in [-1, 0, 784111777, 951782400, 1_700_000_000] {
        let value = HttpDate::from_unix_timestamp(timestamp).unwrap();
        let reparsed = HttpDate::parse(&value.to_string()).unwrap();
        assert_eq!(value, reparsed);
    }
}

#[test]
fn no_preconditions_proceeds() {
    let headers = headers(&[]);
    assert_eq!(
        evaluate_preconditions(&headers, &Method::Get, None, None, false, now()),
        PreconditionResult::Proceed
    );
    assert_eq!(
        evaluate_if_range(&headers, Some(&ETag::strong("a")), None),
        IfRangeResult::Absent
    );
}

#[test]
fn if_match_strong_and_wildcard() {
    let etag = ETag::strong("abc");
    let h = headers(&[("If-Match", "\"abc\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::Proceed
    );

    let h = headers(&[("If-Match", "\"other\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::PreconditionFailed
    );

    let h = headers(&[("If-Match", "W/\"abc\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::PreconditionFailed
    );

    let h = headers(&[("If-Match", "*")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::Proceed
    );
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, None, None, false, now()),
        PreconditionResult::PreconditionFailed
    );

    let h = headers(&[("If-Match", "\"miss\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, None, None, false, now()),
        PreconditionResult::PreconditionFailed
    );
}

#[test]
fn if_match_list_with_spaces_and_commas_in_tag() {
    let etag = ETag::strong("a,b");
    let h = headers(&[("If-Match", "\"other\", \"a,b\" , W/\"weak\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::Proceed
    );

    let etag = ETag::strong("second");
    let h = headers(&[("If-Match", "\"first\",   \"second\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::Proceed
    );
}

#[test]
fn if_unmodified_since() {
    let last_modified = date("Sun, 06 Nov 1994 08:49:37 GMT");
    let past = headers(&[("If-Unmodified-Since", "Sat, 05 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_preconditions(&past, &Method::Put, None, Some(last_modified), true, now()),
        PreconditionResult::PreconditionFailed
    );

    let same = headers(&[("If-Unmodified-Since", "Sun, 06 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_preconditions(&same, &Method::Put, None, Some(last_modified), true, now()),
        PreconditionResult::Proceed
    );

    let future = headers(&[("If-Unmodified-Since", "Mon, 07 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_preconditions(
            &future,
            &Method::Put,
            None,
            Some(last_modified),
            true,
            now()
        ),
        PreconditionResult::Proceed
    );

    let invalid = headers(&[("If-Unmodified-Since", "bogus")]);
    assert_eq!(
        evaluate_preconditions(
            &invalid,
            &Method::Put,
            None,
            Some(last_modified),
            true,
            now()
        ),
        PreconditionResult::Proceed
    );

    let no_modified = headers(&[("If-Unmodified-Since", "Sat, 05 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_preconditions(&no_modified, &Method::Put, None, None, false, now()),
        PreconditionResult::Proceed
    );
}

#[test]
fn if_match_takes_priority_over_if_unmodified_since() {
    let etag = ETag::strong("abc");
    let last_modified = date("Sun, 06 Nov 1994 08:49:37 GMT");
    let h = headers(&[
        ("If-Match", "\"abc\""),
        ("If-Unmodified-Since", "Sat, 05 Nov 1994 08:49:37 GMT"),
    ]);
    assert_eq!(
        evaluate_preconditions(
            &h,
            &Method::Put,
            Some(&etag),
            Some(last_modified),
            true,
            now()
        ),
        PreconditionResult::Proceed
    );

    let h = headers(&[
        ("If-Match", "\"miss\""),
        ("If-Unmodified-Since", "Mon, 07 Nov 1994 08:49:37 GMT"),
    ]);
    assert_eq!(
        evaluate_preconditions(
            &h,
            &Method::Put,
            Some(&etag),
            Some(last_modified),
            true,
            now()
        ),
        PreconditionResult::PreconditionFailed
    );
}

#[test]
fn if_none_match_weak_and_methods() {
    let etag = ETag::strong("abc");
    let h = headers(&[("If-None-Match", "W/\"abc\"")]);

    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, Some(&etag), None, true, now()),
        PreconditionResult::NotModified
    );
    assert_eq!(
        evaluate_preconditions(&h, &Method::Head, Some(&etag), None, true, now()),
        PreconditionResult::NotModified
    );
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::PreconditionFailed
    );
    assert_eq!(
        evaluate_preconditions(&h, &Method::Post, Some(&etag), None, true, now()),
        PreconditionResult::PreconditionFailed
    );

    let h = headers(&[("If-None-Match", "\"other\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, Some(&etag), None, true, now()),
        PreconditionResult::Proceed
    );
}

#[test]
fn if_none_match_wildcard() {
    let etag = ETag::weak("abc");
    let h = headers(&[("If-None-Match", "*")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, Some(&etag), None, true, now()),
        PreconditionResult::NotModified
    );
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::PreconditionFailed
    );
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, None, None, false, now()),
        PreconditionResult::Proceed
    );
}

#[test]
fn if_none_match_list() {
    let etag = ETag::strong("two");
    let h = headers(&[("If-None-Match", "\"one\", W/\"two\", \"three\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, Some(&etag), None, true, now()),
        PreconditionResult::NotModified
    );
}

#[test]
fn if_none_match_priority_over_if_modified_since() {
    let etag = ETag::strong("abc");
    let last_modified = date("Sun, 06 Nov 1994 08:49:37 GMT");
    let h = headers(&[
        ("If-None-Match", "\"other\""),
        ("If-Modified-Since", "Sun, 06 Nov 1994 08:49:37 GMT"),
    ]);
    assert_eq!(
        evaluate_preconditions(
            &h,
            &Method::Get,
            Some(&etag),
            Some(last_modified),
            true,
            now()
        ),
        PreconditionResult::Proceed
    );
}

#[test]
fn if_modified_since_only_for_get_and_head() {
    let last_modified = date("Sun, 06 Nov 1994 08:49:37 GMT");
    let same = headers(&[("If-Modified-Since", "Sun, 06 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_preconditions(&same, &Method::Get, None, Some(last_modified), true, now()),
        PreconditionResult::NotModified
    );
    assert_eq!(
        evaluate_preconditions(&same, &Method::Head, None, Some(last_modified), true, now()),
        PreconditionResult::NotModified
    );
    assert_eq!(
        evaluate_preconditions(&same, &Method::Put, None, Some(last_modified), true, now()),
        PreconditionResult::Proceed
    );
    assert_eq!(
        evaluate_preconditions(&same, &Method::Post, None, Some(last_modified), true, now()),
        PreconditionResult::Proceed
    );

    let future = headers(&[("If-Modified-Since", "Mon, 07 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_preconditions(
            &future,
            &Method::Get,
            None,
            Some(last_modified),
            true,
            now()
        ),
        PreconditionResult::NotModified
    );

    let past = headers(&[("If-Modified-Since", "Sat, 05 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_preconditions(&past, &Method::Get, None, Some(last_modified), true, now()),
        PreconditionResult::Proceed
    );

    let invalid = headers(&[("If-Modified-Since", "invalid")]);
    assert_eq!(
        evaluate_preconditions(
            &invalid,
            &Method::Get,
            None,
            Some(last_modified),
            true,
            now()
        ),
        PreconditionResult::Proceed
    );

    let no_modified = headers(&[("If-Modified-Since", "Mon, 07 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_preconditions(&no_modified, &Method::Get, None, None, false, now()),
        PreconditionResult::Proceed
    );
}

#[test]
fn multiple_header_lines_combine() {
    let etag = ETag::strong("second");
    let h = headers(&[
        ("If-None-Match", "\"first\""),
        ("If-None-Match", "\"second\""),
    ]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, Some(&etag), None, true, now()),
        PreconditionResult::NotModified
    );
}

#[test]
fn if_range_etag() {
    let etag = ETag::strong("abc");
    let range = ("Range", "bytes=0-1");
    let match_strong = headers(&[range, ("If-Range", "\"abc\"")]);
    assert_eq!(
        evaluate_if_range(&match_strong, Some(&etag), None),
        IfRangeResult::Match
    );

    let mismatch = headers(&[range, ("If-Range", "\"other\"")]);
    assert_eq!(
        evaluate_if_range(&mismatch, Some(&etag), None),
        IfRangeResult::NoMatch
    );

    let weak = headers(&[range, ("If-Range", "W/\"abc\"")]);
    assert_eq!(
        evaluate_if_range(&weak, Some(&etag), None),
        IfRangeResult::NoMatch
    );

    let no_etag = headers(&[range, ("If-Range", "\"abc\"")]);
    assert_eq!(
        evaluate_if_range(&no_etag, None, None),
        IfRangeResult::NoMatch
    );
}

#[test]
fn if_range_date() {
    let last_modified = date("Sun, 06 Nov 1994 08:49:37 GMT");
    let range = ("Range", "bytes=0-1");
    let exact = headers(&[range, ("If-Range", "Sun, 06 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_if_range(&exact, None, Some(last_modified)),
        IfRangeResult::Match
    );

    let later = headers(&[range, ("If-Range", "Mon, 07 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_if_range(&later, None, Some(last_modified)),
        IfRangeResult::NoMatch
    );

    let earlier = headers(&[range, ("If-Range", "Sat, 05 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_if_range(&earlier, None, Some(last_modified)),
        IfRangeResult::NoMatch
    );

    let invalid = headers(&[range, ("If-Range", "garbage")]);
    assert_eq!(
        evaluate_if_range(&invalid, None, Some(last_modified)),
        IfRangeResult::NoMatch
    );
}

#[test]
fn if_range_ignored_without_range_header() {
    let etag = ETag::strong("abc");
    let h = headers(&[("If-Range", "\"abc\"")]);
    assert_eq!(
        evaluate_if_range(&h, Some(&etag), None),
        IfRangeResult::Absent
    );
    let h = headers(&[("If-Range", "garbage")]);
    assert_eq!(
        evaluate_if_range(&h, Some(&etag), None),
        IfRangeResult::Absent
    );
}

#[test]
fn if_range_duplicate_header_is_no_match() {
    let etag = ETag::strong("abc");
    let h = headers(&[
        ("Range", "bytes=0-1"),
        ("If-Range", "\"abc\""),
        ("If-Range", "\"abc\""),
    ]);
    assert_eq!(
        evaluate_if_range(&h, Some(&etag), None),
        IfRangeResult::NoMatch
    );
}

#[test]
fn conditional_ignored_for_options_trace_connect() {
    let etag = ETag::strong("abc");
    let h = headers(&[
        ("If-Match", "\"other\""),
        ("If-None-Match", "*"),
        ("If-Modified-Since", "Mon, 07 Nov 1994 08:49:37 GMT"),
        ("If-Unmodified-Since", "Sat, 05 Nov 1994 08:49:37 GMT"),
    ]);
    let last_modified = date("Sun, 06 Nov 1994 08:49:37 GMT");
    for method in [Method::Options, Method::Trace, Method::Connect] {
        assert_eq!(
            evaluate_preconditions(&h, &method, Some(&etag), Some(last_modified), true, now()),
            PreconditionResult::Proceed,
            "method: {method}"
        );
    }
}

#[test]
fn duplicate_date_headers_are_ignored() {
    let last_modified = date("Sun, 06 Nov 1994 08:49:37 GMT");
    let h = headers(&[
        ("If-Modified-Since", "Mon, 07 Nov 1994 08:49:37 GMT"),
        ("If-Modified-Since", "Mon, 07 Nov 1994 08:49:37 GMT"),
    ]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, None, Some(last_modified), true, now()),
        PreconditionResult::Proceed
    );

    let h = headers(&[
        ("If-Unmodified-Since", "Sat, 05 Nov 1994 08:49:37 GMT"),
        ("If-Unmodified-Since", "Sat, 05 Nov 1994 08:49:37 GMT"),
    ]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, None, Some(last_modified), true, now()),
        PreconditionResult::Proceed
    );
}

#[test]
fn wildcard_mixed_with_tag_is_invalid_and_ignored() {
    let etag = ETag::strong("abc");
    let h = headers(&[("If-Match", "*, \"abc\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, Some(&etag), None, true, now()),
        PreconditionResult::Proceed
    );
    let h = headers(&[("If-Match", "*, \"miss\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Put, None, None, false, now()),
        PreconditionResult::Proceed
    );

    let h = headers(&[("If-None-Match", "*, \"other\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, Some(&etag), None, true, now()),
        PreconditionResult::Proceed
    );
    let h = headers(&[("If-None-Match", "*"), ("If-None-Match", "\"other\"")]);
    assert_eq!(
        evaluate_preconditions(&h, &Method::Get, Some(&etag), None, true, now()),
        PreconditionResult::Proceed
    );
}

#[test]
fn rfc850_two_digit_year_window() {
    let base = 2026;
    assert_eq!(
        HttpDate::parse_with_reference_year("Friday, 06-Nov-76 08:49:37 GMT", base)
            .unwrap()
            .parts()
            .0,
        2076
    );
    assert_eq!(
        HttpDate::parse_with_reference_year("Sunday, 06-Nov-77 08:49:37 GMT", base)
            .unwrap()
            .parts()
            .0,
        1977
    );
    assert_eq!(
        HttpDate::parse_with_reference_year("Saturday, 01-Jan-00 00:00:00 GMT", base)
            .unwrap()
            .parts()
            .0,
        2000
    );
    let current = HttpDate::parse("Sunday, 06-Nov-94 08:49:37 GMT").unwrap();
    assert_eq!(current.to_string(), "Sun, 06 Nov 1994 08:49:37 GMT");
}

#[test]
fn leap_second_normalization() {
    let parsed = date("Sun, 31 Dec 1995 23:59:60 GMT");
    assert_eq!(
        parsed.as_unix_timestamp(),
        date("Mon, 01 Jan 1996 00:00:00 GMT").as_unix_timestamp()
    );
    assert_eq!(parsed.to_string(), "Mon, 01 Jan 1996 00:00:00 GMT");
    assert_eq!(date(&parsed.to_string()), parsed);
    assert!(HttpDate::parse("Sun, 31 Dec 1995 12:00:60 GMT").is_none());
}

#[test]
fn leap_years_1900_2000_2100() {
    assert!(HttpDate::parse("Thu, 29 Feb 1900 00:00:00 GMT").is_none());
    assert!(HttpDate::parse("Tue, 29 Feb 2000 00:00:00 GMT").is_some());
    assert!(HttpDate::parse("Mon, 29 Feb 2100 00:00:00 GMT").is_none());
}

#[test]
fn existing_resource_without_validators_uses_explicit_exists() {
    let if_match = headers(&[("If-Match", "*")]);
    assert_eq!(
        evaluate_preconditions(&if_match, &Method::Put, None, None, true, now()),
        PreconditionResult::Proceed
    );

    let if_none_match = headers(&[("If-None-Match", "*")]);
    assert_eq!(
        evaluate_preconditions(&if_none_match, &Method::Get, None, None, true, now()),
        PreconditionResult::NotModified
    );
    assert_eq!(
        evaluate_preconditions(&if_none_match, &Method::Put, None, None, true, now()),
        PreconditionResult::PreconditionFailed
    );
}

#[test]
fn nonexistent_resource_with_wildcards_uses_explicit_exists() {
    let if_match = headers(&[("If-Match", "*")]);
    assert_eq!(
        evaluate_preconditions(&if_match, &Method::Put, None, None, false, now()),
        PreconditionResult::PreconditionFailed
    );

    let if_none_match = headers(&[("If-None-Match", "*")]);
    assert_eq!(
        evaluate_preconditions(&if_none_match, &Method::Get, None, None, false, now()),
        PreconditionResult::Proceed
    );
    assert_eq!(
        evaluate_preconditions(&if_none_match, &Method::Put, None, None, false, now()),
        PreconditionResult::Proceed
    );

    let etag = ETag::strong("abc");
    assert_eq!(
        evaluate_preconditions(&if_match, &Method::Put, Some(&etag), None, false, now()),
        PreconditionResult::PreconditionFailed
    );
}

#[test]
fn if_range_weak_date_validator_never_matches() {
    let last_modified = date("Sun, 06 Nov 1994 08:49:37 GMT");
    let range = ("Range", "bytes=0-1");
    let exact = headers(&[range, ("If-Range", "Sun, 06 Nov 1994 08:49:37 GMT")]);
    assert_eq!(
        evaluate_if_range_with_date_strength(&exact, None, Some(last_modified), false),
        IfRangeResult::NoMatch
    );
    assert_eq!(
        evaluate_if_range_with_date_strength(&exact, None, Some(last_modified), true),
        IfRangeResult::Match
    );

    let etag = ETag::strong("abc");
    let by_etag = headers(&[range, ("If-Range", "\"abc\"")]);
    assert_eq!(
        evaluate_if_range_with_date_strength(&by_etag, Some(&etag), Some(last_modified), false),
        IfRangeResult::Match
    );
}
