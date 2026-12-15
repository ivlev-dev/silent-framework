use silent_http::negotiation::{
    negotiate_encoding, negotiate_language, negotiate_media_type, negotiate_media_type_weighted,
    not_acceptable_status, Accept, AcceptEncoding, AcceptLanguage, EncodingRange, LanguageRange,
    MediaRange, MediaType, NOT_ACCEPTABLE_STATUS,
};
use silent_http::StatusCode;

#[test]
fn media_type_parse_basic_and_display() {
    let media = MediaType::parse("Text/HTML; Charset=UTF-8").expect("valid media type");
    assert_eq!(media.type_(), "text");
    assert_eq!(media.subtype(), "html");
    assert_eq!(media.param("charset"), Some("UTF-8"));
    assert_eq!(media.to_string(), "text/html;charset=UTF-8");
}

#[test]
fn media_type_quoted_string_and_escape() {
    let media = MediaType::parse("application/json; note=\"hello, world; \\\"quoted\\\"\"")
        .expect("quoted parameter");
    assert_eq!(media.param("note"), Some("hello, world; \"quoted\""));
    let formatted = media.to_string();
    let reparsed = MediaType::parse(&formatted).expect("roundtrip");
    assert_eq!(reparsed.param("note"), Some("hello, world; \"quoted\""));
    assert!(formatted.contains("\"hello, world; \\\"quoted\\\"\""));
}

#[test]
fn media_type_rejects_wildcards_and_invalid() {
    assert!(MediaType::parse("text/*").is_none());
    assert!(MediaType::parse("*/*").is_none());
    assert!(MediaType::parse("*").is_none());
    assert!(MediaType::parse("text/").is_none());
    assert!(MediaType::parse("/html").is_none());
    assert!(MediaType::parse("text/html;").is_none());
    assert!(MediaType::parse("text/html; name").is_none());
    assert!(MediaType::parse("text/html; name=\"unterminated").is_none());
    assert!(MediaType::parse("text/html extra").is_none());
}

#[test]
fn media_range_parse_and_display() {
    let range = MediaRange::parse("text/html;level=1; q=0.75").expect("range");
    assert_eq!(range.type_(), "text");
    assert_eq!(range.subtype(), "html");
    assert_eq!(range.param("level"), Some("1"));
    assert_eq!(range.q, 750);
    assert!((range.quality() - 0.75).abs() < f32::EPSILON);
    assert_eq!(range.to_string(), "text/html;level=1;q=0.75");

    let any = MediaRange::parse(" */* ").expect("any");
    assert!(any.is_any());
    assert_eq!(any.q, 1000);
    assert_eq!(any.to_string(), "*/*");

    let type_wildcard = MediaRange::parse("text/*").expect("type wildcard");
    assert!(type_wildcard.is_type_wildcard());
    assert_eq!(type_wildcard.subtype(), "*");

    assert!(MediaRange::parse("*/html").is_none());
    assert!(MediaRange::parse("*").is_none());
    assert!(MediaRange::parse("*/*;q=2").is_none());
    assert!(MediaRange::parse("*/*;q=1.5").is_none());
    assert!(MediaRange::parse("*/*;q=-0.5").is_none());
    assert!(MediaRange::parse("*/*;q=.5").is_none());
    assert!(MediaRange::parse("*/*;q=0.1234").is_none());
    assert!(MediaRange::parse("*/*;q=\"0.5\"").is_none());
}

#[test]
fn qvalue_boundaries() {
    assert_eq!(MediaRange::parse("text/html;q=0").unwrap().q, 0);
    assert_eq!(MediaRange::parse("text/html;q=0.").unwrap().q, 0);
    assert_eq!(MediaRange::parse("text/html;q=0.0").unwrap().q, 0);
    assert_eq!(MediaRange::parse("text/html;q=0.001").unwrap().q, 1);
    assert_eq!(MediaRange::parse("text/html;q=0.05").unwrap().q, 50);
    assert_eq!(MediaRange::parse("text/html;q=0.5").unwrap().q, 500);
    assert_eq!(MediaRange::parse("text/html;q=0.999").unwrap().q, 999);
    assert_eq!(MediaRange::parse("text/html;q=1").unwrap().q, 1000);
    assert_eq!(MediaRange::parse("text/html;q=1.").unwrap().q, 1000);
    assert_eq!(MediaRange::parse("text/html;q=1.000").unwrap().q, 1000);
    assert!(MediaRange::parse("text/html;q=1.001").is_none());
    assert!(MediaRange::parse("text/html;q=1.1").is_none());
    assert!(MediaRange::parse("text/html;q=00.5").is_none());
}

#[test]
fn accept_parse_skips_invalid_elements() {
    let accept = Accept::parse("text/html;q=bad, application/json;q=0.5, garbage, text/plain");
    assert_eq!(accept.ranges.len(), 2);
    assert_eq!(accept.ranges[0].type_(), "application");
    assert_eq!(accept.ranges[0].q, 500);
    assert_eq!(accept.ranges[1].type_(), "text");
}

#[test]
fn accept_parse_with_commas_inside_quotes() {
    let accept = Accept::parse("application/json; profile=\"a,b\";q=0.8, text/plain;q=0.2");
    assert_eq!(accept.ranges.len(), 2);
    assert_eq!(accept.ranges[0].param("profile"), Some("a,b"));
    assert_eq!(accept.ranges[0].q, 800);
    assert_eq!(accept.ranges[1].type_(), "text");
}

#[test]
fn accept_negotiate_absent_header_returns_first_supported() {
    assert_eq!(
        negotiate_media_type(b"", &["application/json", "text/html"]),
        Some("application/json".to_string())
    );
    let empty = Accept::parse("   ");
    assert!(empty.is_empty());
    assert_eq!(
        empty.negotiate_media_type(&["text/plain", "text/html"]),
        Some("text/plain".to_string())
    );
    assert_eq!(negotiate_media_type(b"text/html", &[]), None);
}

#[test]
fn accept_negotiate_exact_precedence_and_q() {
    let accept = b"text/*;q=0.8, text/html;q=0.9, application/json;q=0.5";
    let supported = ["application/json", "text/plain", "text/html"];
    let result = negotiate_media_type_weighted(accept, &supported).expect("match");
    assert_eq!(result.media_type, "text/html");
    assert_eq!(result.q, 900);
}

#[test]
fn accept_negotiate_higher_q_wins_across_types() {
    let accept = b"text/html;q=0.5, */*;q=0.9";
    let supported = ["text/html", "application/json"];
    let result = negotiate_media_type_weighted(accept, &supported).expect("match");
    assert_eq!(result.media_type, "application/json");
    assert_eq!(result.q, 900);
}

#[test]
fn accept_negotiate_specificity_overrides_wildcard_q() {
    let accept = b"text/*;q=1, text/html;q=0.1";
    let result = negotiate_media_type_weighted(accept, &["text/html"]).expect("match");
    assert_eq!(result.media_type, "text/html");
    assert_eq!(result.q, 100);
}

#[test]
fn accept_negotiate_q_zero_forbids_range() {
    assert_eq!(
        negotiate_media_type(b"text/html;q=0, */*;q=0.5", &["text/html", "text/plain"]),
        Some("text/plain".to_string())
    );
    assert_eq!(
        negotiate_media_type(b"text/html;q=0, */*", &["text/html"]),
        None
    );
    assert_eq!(
        negotiate_media_type(b"text/*;q=0.5, text/html;q=0", &["text/html", "text/plain"]),
        Some("text/plain".to_string())
    );
    assert_eq!(negotiate_media_type(b"*/*;q=0", &["text/html"]), None);
}

#[test]
fn accept_negotiate_wildcards() {
    assert_eq!(
        negotiate_media_type(
            b"application/*;q=0.7, text/*;q=0.6",
            &["text/html", "application/json"]
        ),
        Some("application/json".to_string())
    );
    assert_eq!(
        negotiate_media_type(b"*/*", &["text/plain", "text/html"]),
        Some("text/plain".to_string())
    );
}

#[test]
fn accept_negotiate_ties_keep_header_order_then_supported_order() {
    let accept = b"text/html, text/plain";
    assert_eq!(
        negotiate_media_type(accept, &["text/plain", "text/html"]),
        Some("text/html".to_string())
    );
    let accept = b"text/*, application/*";
    assert_eq!(
        negotiate_media_type(accept, &["application/json", "text/html"]),
        Some("text/html".to_string())
    );
    let accept = b"text/*, text/*";
    assert_eq!(
        negotiate_media_type(accept, &["text/plain", "text/html"]),
        Some("text/plain".to_string())
    );
}

#[test]
fn accept_negotiate_parameters_affect_matching_and_specificity() {
    let accept = b"text/html;level=1;q=0.8, text/html;q=0.5";
    let result =
        negotiate_media_type_weighted(accept, &["text/html;level=1", "text/html"]).expect("match");
    assert_eq!(result.media_type, "text/html;level=1");
    assert_eq!(result.q, 800);

    let accept = b"text/html;level=2";
    assert_eq!(negotiate_media_type(accept, &["text/html;level=1"]), None);

    let accept = b"text/html;charset=utf-8";
    assert_eq!(
        negotiate_media_type(accept, &["text/html;CHARSET=UTF-8"]),
        Some("text/html;CHARSET=UTF-8".to_string())
    );
}

#[test]
fn accept_negotiate_case_insensitive_types() {
    assert_eq!(
        negotiate_media_type(b"TEXT/HTML", &["text/html"]),
        Some("text/html".to_string())
    );
    assert_eq!(
        negotiate_media_type(
            b"Application/JSON;Charset=UTF-8",
            &["application/json;charset=utf-8"]
        ),
        Some("application/json;charset=utf-8".to_string())
    );
}

#[test]
fn accept_negotiate_invalid_only_falls_back() {
    assert_eq!(
        negotiate_media_type(b"invalid, ;;;", &["text/html"]),
        Some("text/html".to_string())
    );
    assert_eq!(
        negotiate_media_type(b"text/html", &["not a media type"]),
        None
    );
}

#[test]
fn accept_display_roundtrip() {
    let accept = Accept::parse("text/html;q=0.5, application/json; profile=\"a b\"");
    let formatted = accept.to_string();
    let reparsed = Accept::parse(&formatted);
    assert_eq!(reparsed, accept);
}

#[test]
fn encoding_parse_and_display() {
    let accept = AcceptEncoding::parse("GZip;q=0.5, br, *;q=0");
    assert_eq!(accept.ranges.len(), 3);
    assert_eq!(
        accept.ranges[0],
        EncodingRange {
            coding: "gzip".to_string(),
            q: 500
        }
    );
    assert_eq!(accept.ranges[1].coding, "br");
    assert_eq!(accept.ranges[1].q, 1000);
    assert_eq!(accept.ranges[2].coding, "*");
    assert_eq!(accept.ranges[2].q, 0);
    assert_eq!(accept.to_string(), "gzip;q=0.5, br, *;q=0");
    assert!(AcceptEncoding::parse("gzip;q=2, br;q=bad, gzip;q=0.5;q=0.4").is_empty());
    assert!(EncodingRange::parse("gzip;foo=bar").is_none());
    assert!(EncodingRange::parse("g*ip").is_none());
}

#[test]
fn encoding_absent_header_accepts_any() {
    assert_eq!(
        negotiate_encoding(None, &["gzip", "br"]),
        Some("gzip".to_string())
    );
    assert_eq!(negotiate_encoding(None, &[]), None);
}

#[test]
fn encoding_negotiate_basic_and_q() {
    assert_eq!(
        negotiate_encoding(Some(b"gzip, br"), &["gzip", "br"]),
        Some("gzip".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"gzip, br;q=0.8"), &["gzip", "br"]),
        Some("gzip".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=0.5, br;q=0.9"), &["gzip", "br"]),
        Some("br".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"BR"), &["gzip", "br"]),
        Some("br".to_string())
    );
}

#[test]
fn encoding_wildcard_and_q_zero() {
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=0, *;q=0.5"), &["gzip", "br"]),
        Some("br".to_string())
    );
    assert_eq!(negotiate_encoding(Some(b"*;q=0"), &["gzip", "br"]), None);
    assert_eq!(
        negotiate_encoding(Some(b"*;q=0.2, br;q=0.9"), &["gzip", "br"]),
        Some("br".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=0, *;q=0.5"), &["gzip"]),
        None
    );
}

#[test]
fn encoding_identity_semantics() {
    assert_eq!(
        negotiate_encoding(Some(b"gzip"), &["gzip", "identity"]),
        Some("gzip".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=0.5"), &["identity", "gzip"]),
        Some("identity".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=0"), &["gzip", "identity"]),
        Some("identity".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=0, identity;q=0"), &["gzip", "identity"]),
        None
    );
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=0, *;q=0"), &["gzip", "identity"]),
        None
    );
    assert_eq!(
        negotiate_encoding(Some(b"*;q=0, identity;q=0.3"), &["gzip", "identity"]),
        Some("identity".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b""), &["gzip", "identity"]),
        Some("identity".to_string())
    );
    assert_eq!(negotiate_encoding(Some(b""), &["gzip"]), None);
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=0.5"), &["gzip"]),
        Some("gzip".to_string())
    );
}

#[test]
fn encoding_invalid_values_are_skipped() {
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=5, br;q=0.4"), &["gzip", "br"]),
        Some("br".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"gzip;q=oops, *;q=0.1"), &["gzip", "br"]),
        Some("gzip".to_string())
    );
    assert_eq!(
        negotiate_encoding(Some(b"identity;q=0, garbage;q=x"), &["identity"]),
        None
    );
}

#[test]
fn language_parse_and_display() {
    let accept = AcceptLanguage::parse("EN-us;q=0.8, fr, *;q=0.1");
    assert_eq!(accept.ranges.len(), 3);
    assert_eq!(accept.ranges[0].tag, "en-us");
    assert_eq!(accept.ranges[0].q, 800);
    assert_eq!(accept.ranges[1].tag, "fr");
    assert_eq!(accept.ranges[2].tag, "*");
    assert_eq!(accept.to_string(), "en-us;q=0.8, fr, *;q=0.1");
    assert!(LanguageRange::parse("en_US").is_none());
    assert!(LanguageRange::parse("-en").is_none());
    assert!(LanguageRange::parse("en-").is_none());
    assert!(LanguageRange::parse("toolongsubtag").is_none());
    assert!(LanguageRange::parse("en;q=1.2").is_none());
    assert!(AcceptLanguage::parse("en;q=bad, fr").ranges.len() == 1);
}

#[test]
fn language_absent_header_returns_first_supported() {
    assert_eq!(
        negotiate_language(None, &["en", "fr"]),
        Some("en".to_string())
    );
    assert_eq!(negotiate_language(None, &[]), None);
    assert_eq!(
        negotiate_language(Some(b""), &["en", "fr"]),
        Some("en".to_string())
    );
}

#[test]
fn language_prefix_matching() {
    assert_eq!(
        negotiate_language(Some(b"en"), &["en-US", "fr"]),
        Some("en-US".to_string())
    );
    assert_eq!(
        negotiate_language(Some(b"en-US"), &["en-GB", "en-US"]),
        Some("en-US".to_string())
    );
    assert_eq!(negotiate_language(Some(b"en"), &["eng"]), None);
    assert_eq!(negotiate_language(Some(b"en-US"), &["en"]), None);
    assert_eq!(
        negotiate_language(Some(b"EN-us"), &["en-US"]),
        Some("en-US".to_string())
    );
}

#[test]
fn language_q_and_specificity() {
    assert_eq!(
        negotiate_language(Some(b"en;q=0.5, en-US;q=0.9"), &["en-US", "en-GB"]),
        Some("en-US".to_string())
    );
    assert_eq!(
        negotiate_language(Some(b"en;q=0.5, en-US;q=0.9"), &["en-GB", "en-US"]),
        Some("en-US".to_string())
    );
    assert_eq!(
        negotiate_language(Some(b"en-US;q=0.1, en;q=0.9"), &["en-US"]),
        Some("en-US".to_string())
    );
    assert_eq!(
        negotiate_language(Some(b"fr;q=0.9, en;q=0.4"), &["en", "fr"]),
        Some("fr".to_string())
    );
    assert_eq!(
        negotiate_language(Some(b"en;q=0.5, fr;q=0.5"), &["fr", "en"]),
        Some("en".to_string())
    );
}

#[test]
fn language_wildcard_and_q_zero() {
    assert_eq!(
        negotiate_language(Some(b"en;q=0, *"), &["en", "fr"]),
        Some("fr".to_string())
    );
    assert_eq!(negotiate_language(Some(b"en;q=0, *"), &["en"]), None);
    assert_eq!(negotiate_language(Some(b"*;q=0"), &["en"]), None);
    assert_eq!(
        negotiate_language(Some(b"en;q=0, en-US;q=0.5"), &["en-US"]),
        Some("en-US".to_string())
    );
    assert_eq!(
        negotiate_language(Some(b"en-US;q=0, en;q=0.5"), &["en-US"]),
        None
    );
}

#[test]
fn not_acceptable_status_helper() {
    assert_eq!(not_acceptable_status(), StatusCode::NOT_ACCEPTABLE);
    assert_eq!(NOT_ACCEPTABLE_STATUS, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(not_acceptable_status().as_u16(), 406);
}
