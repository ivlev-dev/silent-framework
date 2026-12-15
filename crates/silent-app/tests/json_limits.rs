mod support;

use serde::Deserialize;
use silent_app::{
    deserialize_json_with_limits, parse_json_limited, validate_json_limits, App, AppError,
    FromRequest, Json, JsonLimitError, JsonLimits, JsonParseError, Method, RequestContext,
    Response, Service, StatusCode, DEFAULT_JSON_MAX_DEPTH, DEFAULT_JSON_MAX_FIELDS,
};
use support::{block_on, body_text, header, request_json};

fn objects(depth: usize) -> String {
    let mut json = String::new();
    for _ in 0..depth {
        json.push_str(r#"{"a":"#);
    }
    json.push('1');
    for _ in 0..depth {
        json.push('}');
    }
    json
}

fn arrays(depth: usize) -> String {
    let mut json = String::new();
    for _ in 0..depth {
        json.push('[');
    }
    json.push('1');
    for _ in 0..depth {
        json.push(']');
    }
    json
}

fn fields(count: usize) -> String {
    let mut json = String::from("{");
    for index in 0..count {
        if index > 0 {
            json.push(',');
        }
        json.push_str(&format!("\"f{index}\":{index}"));
    }
    json.push('}');
    json
}

fn limits(max_depth: usize, max_fields: usize) -> JsonLimits {
    JsonLimits::new(max_depth, max_fields)
}

fn error_message(response: &Response) -> String {
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json error");
    value["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Payload {
    name: String,
    value: u32,
}

#[test]
fn default_limits_are_documented() {
    assert_eq!(DEFAULT_JSON_MAX_DEPTH, 64);
    assert_eq!(DEFAULT_JSON_MAX_FIELDS, 1024);
    assert_eq!(
        JsonLimits::default(),
        limits(DEFAULT_JSON_MAX_DEPTH, DEFAULT_JSON_MAX_FIELDS)
    );
    assert_eq!(JsonLimits::unlimited(), limits(0, 0));
    assert_eq!(
        JsonLimits::default().with_max_depth(1).with_max_fields(2),
        limits(1, 2)
    );
}

#[test]
fn object_depth_at_limit_is_accepted() {
    assert_eq!(
        validate_json_limits(
            objects(DEFAULT_JSON_MAX_DEPTH).as_bytes(),
            JsonLimits::default()
        ),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(br#"{"a":{"b":1}}"#, limits(2, 10)),
        Ok(())
    );
    assert_eq!(validate_json_limits(br#"{}"#, limits(1, 10)), Ok(()));
}

#[test]
fn object_depth_above_limit_is_rejected() {
    assert_eq!(
        validate_json_limits(
            objects(DEFAULT_JSON_MAX_DEPTH + 1).as_bytes(),
            JsonLimits::default()
        ),
        Err(JsonLimitError::TooDeep {
            limit: DEFAULT_JSON_MAX_DEPTH
        })
    );
    assert_eq!(
        validate_json_limits(br#"{"a":{"b":{"c":1}}}"#, limits(2, 10)),
        Err(JsonLimitError::TooDeep { limit: 2 })
    );
}

#[test]
fn array_depth_boundaries() {
    assert_eq!(
        validate_json_limits(arrays(3).as_bytes(), limits(3, 10)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(arrays(4).as_bytes(), limits(3, 10)),
        Err(JsonLimitError::TooDeep { limit: 3 })
    );
    assert_eq!(
        validate_json_limits(b"[[1],[2,3]]", limits(1, 10)),
        Err(JsonLimitError::TooDeep { limit: 1 })
    );
    assert_eq!(validate_json_limits(b"[1,2]", limits(1, 10)), Ok(()));
}

#[test]
fn mixed_nested_structure_depth() {
    let input = br#"[{"a":[1,{"b":2}]}]"#;
    assert_eq!(validate_json_limits(input, limits(4, 10)), Ok(()));
    assert_eq!(
        validate_json_limits(input, limits(3, 10)),
        Err(JsonLimitError::TooDeep { limit: 3 })
    );
    assert_eq!(validate_json_limits(input, limits(10, 2)), Ok(()));
    assert_eq!(
        validate_json_limits(input, limits(10, 1)),
        Err(JsonLimitError::TooManyFields { limit: 1 })
    );
}

#[test]
fn field_count_boundaries() {
    assert_eq!(
        validate_json_limits(
            fields(DEFAULT_JSON_MAX_FIELDS).as_bytes(),
            JsonLimits::default()
        ),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(
            fields(DEFAULT_JSON_MAX_FIELDS + 1).as_bytes(),
            JsonLimits::default()
        ),
        Err(JsonLimitError::TooManyFields {
            limit: DEFAULT_JSON_MAX_FIELDS
        })
    );
    assert_eq!(
        validate_json_limits(br#"{"a":1,"b":2,"c":3}"#, limits(5, 3)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(br#"{"a":1,"b":2,"c":3}"#, limits(5, 2)),
        Err(JsonLimitError::TooManyFields { limit: 2 })
    );
}

#[test]
fn fields_are_counted_across_levels() {
    assert_eq!(
        validate_json_limits(br#"{"a":{"b":{"c":1}}}"#, limits(5, 3)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(br#"{"a":{"b":{"c":1}}}"#, limits(5, 2)),
        Err(JsonLimitError::TooManyFields { limit: 2 })
    );
    assert_eq!(
        validate_json_limits(br#"[{"a":1},{"b":2},{"c":3}]"#, limits(5, 2)),
        Err(JsonLimitError::TooManyFields { limit: 2 })
    );
}

#[test]
fn string_values_and_array_items_are_not_fields() {
    let input = br#"{"keep":"{\"not\":\"a_field\"}","x":["a","b","c"]}"#;
    assert_eq!(validate_json_limits(input, limits(3, 2)), Ok(()));
    assert_eq!(
        validate_json_limits(input, limits(3, 1)),
        Err(JsonLimitError::TooManyFields { limit: 1 })
    );
    assert_eq!(
        validate_json_limits(br#"["{","}",":",","]"#, limits(1, 1)),
        Ok(())
    );
}

#[test]
fn braces_and_colons_inside_strings_do_not_affect_depth_or_fields() {
    let input = br#"{"a":"{{[[::]]}}","b":"}"}"#;
    assert_eq!(validate_json_limits(input, limits(1, 2)), Ok(()));
    assert_eq!(
        validate_json_limits(input, limits(1, 1)),
        Err(JsonLimitError::TooManyFields { limit: 1 })
    );
    assert_eq!(
        validate_json_limits(input, JsonLimits::default()),
        Ok(()),
        "input is valid json"
    );
    let value: serde_json::Value = parse_json_limited(input, JsonLimits::default()).expect("valid");
    assert_eq!(value["a"], "{{[[::]]}}");
    assert_eq!(value["b"], "}");
}

#[test]
fn escaped_quotes_and_backslashes_are_skipped() {
    let escaped_quotes = br#"{"a":"{\"deep\":{\"x\":1},\"y\":[1,2]}","b":2}"#;
    assert_eq!(validate_json_limits(escaped_quotes, limits(1, 2)), Ok(()));
    assert_eq!(
        validate_json_limits(escaped_quotes, limits(1, 1)),
        Err(JsonLimitError::TooManyFields { limit: 1 })
    );
    assert_eq!(
        validate_json_limits(br#"{"a":"x\\"}"#, limits(1, 1)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(br#"{"a":"c:\\\\"}"#, limits(1, 1)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(br#"["\\","\"","\\\\"]"#, limits(1, 1)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(br#"{"a":[1]}"#, limits(1, 1)),
        Err(JsonLimitError::TooDeep { limit: 1 })
    );
}

#[test]
fn unicode_escapes_are_skipped() {
    assert_eq!(
        validate_json_limits(br#"{"a":"\u0022b\u0022"}"#, limits(1, 1)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(br#"{"a":"\u007b\u007d\u003a","b":"\u0022"}"#, limits(1, 2)),
        Ok(())
    );
    let value: serde_json::Value =
        parse_json_limited(br#"{"a":"\u0022b\u0022"}"#, JsonLimits::default()).expect("valid");
    assert_eq!(value["a"], "\"b\"");
}

#[test]
fn empty_containers_and_scalars_are_within_limits() {
    let inputs: Vec<&[u8]> = vec![b"{}", b"[]", b"1", b"null", b"true", b"\"\"", b"   ", b""];
    for input in inputs {
        assert_eq!(
            validate_json_limits(input, limits(1, 0)),
            Ok(()),
            "input: {input:?}"
        );
    }
    assert_eq!(
        validate_json_limits(br#"{"a":{},"b":[]}"#, limits(2, 2)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(br#"{"a":{},"b":[]}"#, limits(1, 2)),
        Err(JsonLimitError::TooDeep { limit: 1 })
    );
}

#[test]
fn malformed_input_never_panics() {
    let samples: Vec<Vec<u8>> = vec![
        b"{".to_vec(),
        b"[1,".to_vec(),
        b"[}".to_vec(),
        b"}".to_vec(),
        b"]".to_vec(),
        b"\"unterminated".to_vec(),
        b"{\"a\":".to_vec(),
        b"{\"a\"".to_vec(),
        b"{\"a\": }".to_vec(),
        b"{\"a\":1".to_vec(),
        b"[1,2".to_vec(),
        b"{\x00\"a\":1}".to_vec(),
        b"{\"\xc3\x28\":1}".to_vec(),
        b"\"a\\".to_vec(),
        b"\\\"a".to_vec(),
        vec![b'{', b'"', b'a', b'"', b':', b'"', 0xf0, 0x9f],
        b"[[[[[[[".to_vec(),
        b"}}}}}}}".to_vec(),
        vec![0xff, 0xfe, b'{', b'"'],
    ];
    for sample in &samples {
        let unlimited = validate_json_limits(sample, JsonLimits::unlimited());
        if let Err(error) = unlimited {
            assert_eq!(error, JsonLimitError::InvalidJson, "input: {sample:?}");
        }
        let limited = validate_json_limits(sample, limits(1, 1));
        assert!(
            limited.is_ok()
                || matches!(
                    limited,
                    Err(JsonLimitError::TooDeep { limit: 1 })
                        | Err(JsonLimitError::TooManyFields { limit: 1 })
                        | Err(JsonLimitError::InvalidJson)
                ),
            "input: {sample:?}"
        );
        let parsed = parse_json_limited::<serde_json::Value>(sample, JsonLimits::default());
        assert!(parsed.is_err(), "input must not deserialize: {sample:?}");
    }
}

#[test]
fn structurally_broken_input_reports_invalid_json() {
    assert_eq!(
        validate_json_limits(b"{", JsonLimits::default()),
        Err(JsonLimitError::InvalidJson)
    );
    assert_eq!(
        validate_json_limits(b"[1,", JsonLimits::default()),
        Err(JsonLimitError::InvalidJson)
    );
    assert_eq!(
        validate_json_limits(b"[}", JsonLimits::default()),
        Err(JsonLimitError::InvalidJson)
    );
    assert_eq!(
        validate_json_limits(b"\"abc", JsonLimits::default()),
        Err(JsonLimitError::InvalidJson)
    );
    assert_eq!(
        validate_json_limits(b"}", JsonLimits::default()),
        Err(JsonLimitError::InvalidJson)
    );
    assert_eq!(
        validate_json_limits(b"[1,2", JsonLimits::default()),
        Err(JsonLimitError::InvalidJson),
        "unclosed container is structural damage"
    );
    assert_eq!(
        validate_json_limits(br#"{"a": }"#, JsonLimits::default()),
        Ok(()),
        "grammar is left to serde"
    );
    assert_eq!(
        validate_json_limits(br#"{"a":1,,}`"#, JsonLimits::default()),
        Ok(()),
        "grammar is left to serde"
    );
}

#[test]
fn zero_limits_mean_unlimited() {
    let deep = objects(5_000);
    let wide = fields(5_000);
    assert_eq!(validate_json_limits(deep.as_bytes(), limits(0, 0)), Ok(()));
    assert_eq!(validate_json_limits(wide.as_bytes(), limits(0, 0)), Ok(()));
    assert_eq!(
        validate_json_limits(wide.as_bytes(), limits(0, 4_999)),
        Err(JsonLimitError::TooManyFields { limit: 4_999 })
    );
    assert_eq!(
        validate_json_limits(deep.as_bytes(), limits(5_000, 0)),
        Ok(())
    );
    assert_eq!(
        validate_json_limits(deep.as_bytes(), limits(4_999, 0)),
        Err(JsonLimitError::TooDeep { limit: 4_999 })
    );
}

#[test]
fn parse_json_limited_accepts_valid_input() {
    let payload: Payload =
        parse_json_limited(br#"{"name":"ada","value":42}"#, JsonLimits::default()).expect("valid");
    assert_eq!(
        payload,
        Payload {
            name: "ada".to_owned(),
            value: 42
        }
    );
}

#[test]
fn parse_json_limited_reports_depth_limit() {
    let error = parse_json_limited::<serde_json::Value>(objects(3).as_bytes(), limits(2, 10))
        .expect_err("too deep");
    assert_eq!(
        error,
        JsonParseError::Limit(JsonLimitError::TooDeep { limit: 2 })
    );
    assert!(error.is_limit());
    assert_eq!(error.limit(), Some(&JsonLimitError::TooDeep { limit: 2 }));
}

#[test]
fn parse_json_limited_reports_field_limit() {
    let error = parse_json_limited::<serde_json::Value>(fields(4).as_bytes(), limits(5, 3))
        .expect_err("too many fields");
    assert_eq!(
        error,
        JsonParseError::Limit(JsonLimitError::TooManyFields { limit: 3 })
    );
    assert!(error.is_limit());
}

#[test]
fn parse_json_limited_reports_syntax_error() {
    let inputs: Vec<&[u8]> = vec![b"{", b"[1,2", b"nope", b"{\"a\"", b"{\"a\":1,,\"b\":2}"];
    for input in inputs {
        let error = parse_json_limited::<serde_json::Value>(input, JsonLimits::default())
            .expect_err("syntax error");
        match error {
            JsonParseError::Syntax(message) => {
                assert!(!message.is_empty(), "message for {input:?}");
            }
            other => panic!("unexpected error for {input:?}: {other:?}"),
        }
    }
}

#[test]
fn parse_json_limited_reports_type_errors_as_syntax() {
    let error = parse_json_limited::<Payload>(br#"{"name":"a","value":1,"#, limits(10, 10))
        .expect_err("tr");
    assert!(matches!(error, JsonParseError::Syntax(_)), "{error:?}");
    assert!(!error.is_limit());

    let error = parse_json_limited::<Payload>(br#"{"name":"a","value":"b"}"#, limits(10, 10))
        .expect_err("ty");
    assert!(matches!(error, JsonParseError::Syntax(_)), "{error:?}");
}

#[test]
fn limits_are_enforced_before_syntax_validation() {
    let deep_and_broken = format!("{}]", objects(4));
    let error = parse_json_limited::<serde_json::Value>(deep_and_broken.as_bytes(), limits(2, 10))
        .expect_err("limit first");
    assert_eq!(
        error,
        JsonParseError::Limit(JsonLimitError::TooDeep { limit: 2 })
    );

    let wide_and_broken = format!("{}]", fields(4));
    let error = parse_json_limited::<serde_json::Value>(wide_and_broken.as_bytes(), limits(10, 3))
        .expect_err("limit first");
    assert_eq!(
        error,
        JsonParseError::Limit(JsonLimitError::TooManyFields { limit: 3 })
    );
}

#[test]
fn deserialize_json_with_limits_maps_errors_to_app_status() {
    let value: Payload =
        deserialize_json_with_limits(br#"{"name":"ada","value":1}"#, JsonLimits::default())
            .expect("ok");
    assert_eq!(value.name, "ada");

    let deep = objects(DEFAULT_JSON_MAX_DEPTH + 1);
    let error =
        deserialize_json_with_limits::<serde_json::Value>(deep.as_bytes(), JsonLimits::default())
            .expect_err("too deep");
    assert_eq!(error.status_code(), StatusCode::CONTENT_TOO_LARGE);
    assert!(error.message().expect("message").contains("nesting"));

    let wide = fields(DEFAULT_JSON_MAX_FIELDS + 1);
    let error =
        deserialize_json_with_limits::<serde_json::Value>(wide.as_bytes(), JsonLimits::default())
            .expect_err("too many fields");
    assert_eq!(error.status_code(), StatusCode::CONTENT_TOO_LARGE);
    assert!(error.message().expect("message").contains("fields"));

    let error = deserialize_json_with_limits::<serde_json::Value>(b"{", JsonLimits::default())
        .expect_err("syntax");
    assert_eq!(error.status_code(), StatusCode::BAD_REQUEST);

    let relaxed: serde_json::Value =
        deserialize_json_with_limits(deep.as_bytes(), JsonLimits::unlimited()).expect("relaxed");
    assert!(relaxed.is_object());
}

#[test]
fn json_limit_errors_render_messages() {
    assert_eq!(
        JsonLimitError::TooDeep { limit: 7 }.to_string(),
        "JSON nesting depth exceeds 7 levels"
    );
    assert_eq!(
        JsonLimitError::TooManyFields { limit: 9 }.to_string(),
        "JSON object field count exceeds 9 fields"
    );
    assert_eq!(
        JsonLimitError::InvalidJson.to_string(),
        "JSON is structurally invalid"
    );
    assert_eq!(
        JsonParseError::Limit(JsonLimitError::TooDeep { limit: 7 }).to_string(),
        "JSON nesting depth exceeds 7 levels"
    );
    assert_eq!(
        JsonParseError::Syntax("boom".to_owned()).to_string(),
        "invalid JSON: boom"
    );
}

fn app() -> App {
    App::new().post("/echo", |ctx: RequestContext| async move {
        let Json(payload) = Json::<serde_json::Value>::from_request(&ctx)?;
        Ok::<Json<serde_json::Value>, AppError>(Json(payload))
    })
}

#[test]
fn json_extractor_accepts_body_within_default_limits() {
    let response = block_on(app().call(request_json(
        Method::Post,
        "/echo",
        r#"{"name":"ada","nested":{"deep":[{"a":1}]}}"#,
    )));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("application/json")
    );
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(value["nested"]["deep"][0]["a"], 1);
}

#[test]
fn json_extractor_rejects_too_deep_body_with_413() {
    let response = block_on(app().call(request_json(
        Method::Post,
        "/echo",
        &objects(DEFAULT_JSON_MAX_DEPTH + 1),
    )));
    assert_eq!(response.status, StatusCode::CONTENT_TOO_LARGE);
    assert!(error_message(&response).contains("nesting"));
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("application/json")
    );
}

#[test]
fn json_extractor_rejects_too_many_fields_with_413() {
    let response = block_on(app().call(request_json(
        Method::Post,
        "/echo",
        &fields(DEFAULT_JSON_MAX_FIELDS + 1),
    )));
    assert_eq!(response.status, StatusCode::CONTENT_TOO_LARGE);
    assert!(error_message(&response).contains("fields"));
    assert!(body_text(&response).contains("413"));
}

#[test]
fn json_extractor_keeps_malformed_body_as_400() {
    let response = block_on(app().call(request_json(Method::Post, "/echo", "{")));
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(!error_message(&response).is_empty());

    let response = block_on(app().call(request_json(Method::Post, "/echo", "nope")));
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(error_message(&response).contains("expected"));
}

#[test]
fn request_context_json_applies_the_same_limits() {
    let deep = objects(DEFAULT_JSON_MAX_DEPTH + 1);
    let response = block_on(app().call(request_json(Method::Post, "/echo", &deep)));
    assert_eq!(response.status, StatusCode::CONTENT_TOO_LARGE);

    let valid = block_on(app().call(request_json(
        Method::Post,
        "/echo",
        &objects(DEFAULT_JSON_MAX_DEPTH),
    )));
    assert_eq!(valid.status, StatusCode::OK);
}
