mod support;

use bytes::Bytes;
use silent_app::negotiation::{
    negotiate_response, respond_negotiated, respond_negotiated_with, select_media_type, Accept,
    AcceptEncoding, AcceptHeader, AcceptLanguage, Negotiated,
};
use silent_app::{
    App, AppError, FromRequest, Headers, Html, IntoResponse, Json, Method, Request, RequestContext,
    Response, Service, StatusCode,
};
use support::{block_on, body_text, header, request, request_with_headers};

fn get_with_headers(target: &str, headers: &[(&str, &str)]) -> Request {
    let mut values = Headers::new();
    for (name, value) in headers {
        values.append_str(name, value).expect("header");
    }
    request_with_headers(Method::Get, target, &[], values)
}

fn multipart_accept_request(target: &str, values: &[&str]) -> Request {
    let mut headers = Headers::new();
    for value in values {
        headers.append_str("accept", value).expect("accept header");
    }
    request_with_headers(Method::Get, target, &[], headers)
}

fn vary_values(response: &Response) -> Vec<String> {
    response
        .headers
        .get_all_str("vary")
        .filter_map(|value| value.to_str().ok())
        .map(|value| value.to_owned())
        .collect()
}

#[test]
fn accept_missing_header_allows_first_supported() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        let accept = Accept::from_request(&ctx)?;
        Ok::<_, AppError>(
            accept
                .negotiate(&["application/json", "text/html"])
                .unwrap_or_default(),
        )
    });

    let response = block_on(app.call(request(Method::Get, "/item")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "application/json");
}

#[test]
fn accept_extracts_single_media_type() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        let accept = AcceptHeader::from_request(&ctx)?;
        assert!(accept.negotiate(&["application/json"]).is_some());
        let selected = accept
            .negotiate(&["application/json", "text/html"])
            .unwrap_or_default();
        Ok::<_, AppError>(selected)
    });

    let response = block_on(app.call(get_with_headers("/item", &[("accept", "application/json")])));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "application/json");
}

#[test]
fn accept_respects_quality_weights() {
    let accept = Accept::parse("text/html;q=0.9, application/json;q=0.8");
    let selected = accept.negotiate(&["application/json", "text/html"]);
    assert_eq!(selected.as_deref(), Some("text/html"));
    let weighted = accept
        .negotiate_weighted(&["application/json", "text/html"])
        .expect("weighted");
    assert_eq!(weighted.media_type, "text/html");
    assert_eq!(weighted.q, 900);
}

#[test]
fn accept_handles_wildcards_and_type_wildcards() {
    let any = AcceptHeader::parse("*/*");
    assert_eq!(
        any.negotiate(&["application/json", "text/html"]).as_deref(),
        Some("application/json")
    );

    let typed = AcceptHeader::parse("application/*");
    assert_eq!(
        typed
            .negotiate(&["text/html", "application/json"])
            .as_deref(),
        Some("application/json")
    );

    let typed_accept = Accept::parse("text/*;q=0.5, application/*;q=0.9");
    assert_eq!(
        typed_accept
            .negotiate(&["text/html", "application/json"])
            .as_deref(),
        Some("application/json")
    );
}

#[test]
fn accept_zero_quality_excludes_media_type() {
    let excluded = Accept::parse("application/json;q=0");
    assert_eq!(excluded.negotiate(&["application/json", "text/html"]), None);

    let fallback = Accept::parse("application/json;q=0, */*;q=0.1");
    assert_eq!(
        fallback
            .negotiate(&["application/json", "text/html"])
            .as_deref(),
        Some("text/html")
    );
}

#[test]
fn accept_matches_media_parameters_and_quoted_values() {
    let accept = Accept::parse("text/html;level=\"1\";q=0.9, application/json;q=0.5");
    assert_eq!(
        accept
            .negotiate(&["text/html;level=1", "application/json"])
            .as_deref(),
        Some("text/html;level=1")
    );

    let charset = Accept::parse("text/html;charset=utf-8");
    assert_eq!(
        charset
            .negotiate(&["text/html;charset=utf-8", "application/json"])
            .as_deref(),
        Some("text/html;charset=utf-8")
    );
}

#[test]
fn accept_merges_multiple_header_values() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        let accept = Accept::from_request(&ctx)?;
        let selected = accept
            .negotiate(&["text/html", "application/json"])
            .unwrap_or_default();
        Ok::<_, AppError>(selected)
    });

    let response = block_on(app.call(multipart_accept_request(
        "/item",
        &["text/html;q=0.5", "application/json;q=0.9"],
    )));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "application/json");

    let reverse = block_on(app.call(multipart_accept_request(
        "/item",
        &["application/json;q=0.5", "text/html;q=0.9"],
    )));
    assert_eq!(body_text(&reverse), "text/html");
}

#[test]
fn accept_garbage_falls_back_to_first_supported() {
    let garbage = Accept::parse("!!!, ???, not-a-media-type");
    assert!(garbage.is_empty());
    assert_eq!(
        garbage
            .negotiate(&["application/json", "text/html"])
            .as_deref(),
        Some("application/json")
    );

    let partial = Accept::parse("broken, text/html;q=0.8");
    assert_eq!(
        partial
            .negotiate(&["application/json", "text/html"])
            .as_deref(),
        Some("text/html")
    );
}

#[test]
fn respond_negotiated_selects_variant_and_sets_content_type_when_missing() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        respond_negotiated(
            &ctx,
            vec![
                (
                    "application/json",
                    Response::new(StatusCode::OK, Bytes::from_static(br#"{"ok":true}"#))
                        .into_response(),
                ),
                (
                    "text/html",
                    Response::new(StatusCode::OK, Bytes::from_static(b"<p>ok</p>")).into_response(),
                ),
            ],
        )
    });

    let json = block_on(app.call(get_with_headers("/item", &[("accept", "application/json")])));
    assert_eq!(json.status, StatusCode::OK);
    assert_eq!(
        header(&json, "content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(header(&json, "vary").as_deref(), Some("Accept"));
    assert_eq!(body_text(&json), r#"{"ok":true}"#);

    let html = block_on(app.call(get_with_headers("/item", &[("accept", "text/html")])));
    assert_eq!(html.status, StatusCode::OK);
    assert_eq!(header(&html, "content-type").as_deref(), Some("text/html"));
    assert_eq!(header(&html, "vary").as_deref(), Some("Accept"));
    assert_eq!(body_text(&html), "<p>ok</p>");
}

#[test]
fn respond_negotiated_returns_406_with_vary_and_text_plain() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        respond_negotiated(
            &ctx,
            vec![
                (
                    "application/json",
                    Json(serde_json::json!({ "ok": true })).into_response(),
                ),
                ("text/html", Html("<p>ok</p>").into_response()),
            ],
        )
    });

    let response = block_on(app.call(get_with_headers("/item", &[("accept", "application/xml")])));
    assert_eq!(response.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(header(&response, "vary").as_deref(), Some("Accept"));
    assert!(response.body.is_empty());

    let app_empty = App::new().get("/empty", |ctx: RequestContext| async move {
        respond_negotiated(&ctx, Vec::<(&str, Html<&str>)>::new())
    });
    let empty_response = block_on(app_empty.call(request(Method::Get, "/empty")));
    assert_eq!(empty_response.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(
        header(&empty_response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(header(&empty_response, "vary").as_deref(), Some("Accept"));
}

#[test]
fn respond_negotiated_preserves_existing_content_type_and_vary() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        let response = Response::text("plain body").header("vary", "Accept-Encoding");
        respond_negotiated(&ctx, vec![("text/html", response)])
    });

    let response = block_on(app.call(get_with_headers("/item", &[("accept", "text/html")])));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(body_text(&response), "plain body");
    assert_eq!(vary_values(&response), vec!["Accept-Encoding, Accept"]);
}

#[test]
fn respond_negotiated_does_not_duplicate_accept_in_vary() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        let response = Response::text("body").header("vary", "accept");
        respond_negotiated(&ctx, vec![("text/plain", response)])
    });

    let response = block_on(app.call(get_with_headers("/item", &[("accept", "text/plain")])));
    assert_eq!(vary_values(&response), vec!["accept"]);

    let wildcard_app = App::new().get("/item", |ctx: RequestContext| async move {
        let response = Response::text("body").header("vary", "*");
        respond_negotiated(&ctx, vec![("text/plain", response)])
    });
    let wildcard =
        block_on(wildcard_app.call(get_with_headers("/item", &[("accept", "text/plain")])));
    assert_eq!(vary_values(&wildcard), vec!["*"]);
}

#[test]
fn respond_negotiated_works_with_json_html_and_text() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        respond_negotiated(
            &ctx,
            vec![
                (
                    "application/json",
                    Json(serde_json::json!({ "ok": true })).into_response(),
                ),
                ("text/html", Html("<p>ok</p>").into_response()),
                ("text/plain", String::from("ok").into_response()),
            ],
        )
    });

    let json = block_on(app.call(get_with_headers(
        "/item",
        &[("accept", "text/html;q=0.4, application/json;q=0.9")],
    )));
    assert_eq!(json.status, StatusCode::OK);
    assert_eq!(
        header(&json, "content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(header(&json, "vary").as_deref(), Some("Accept"));
    let parsed: serde_json::Value = serde_json::from_slice(&json.body).expect("json body");
    assert_eq!(parsed["ok"], true);

    let html = block_on(app.call(get_with_headers("/item", &[("accept", "text/html")])));
    assert_eq!(
        header(&html, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(body_text(&html), "&lt;p&gt;ok&lt;/p&gt;");

    let text = block_on(app.call(get_with_headers("/item", &[("accept", "text/plain")])));
    assert_eq!(
        header(&text, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(body_text(&text), "ok");
}

#[test]
fn negotiate_response_reports_selected_media_type_and_quality() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        let result = negotiate_response(
            &ctx,
            vec![
                (
                    "application/json",
                    Json(serde_json::json!({ "ok": true })).into_response(),
                ),
                ("text/html", Html("<p>ok</p>").into_response()),
            ],
        );
        match result {
            Ok(Negotiated {
                media_type,
                q,
                value,
            }) => {
                assert_eq!(media_type, "text/html");
                assert_eq!(q, 900);
                let mut response = value.into_response();
                response
                    .headers
                    .append_str("x-media-type", &media_type)
                    .expect("x-media-type");
                Ok::<_, AppError>(response)
            }
            Err(response) => Ok(response),
        }
    });

    let response = block_on(app.call(get_with_headers(
        "/item",
        &[("accept", "text/html;q=0.9, application/json;q=0.2")],
    )));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        header(&response, "x-media-type").as_deref(),
        Some("text/html")
    );
}

#[test]
fn respond_negotiated_with_lazy_variants() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        respond_negotiated_with(
            &ctx,
            vec![
                (
                    "application/json",
                    Box::new(|| Json(serde_json::json!({ "ok": true })).into_response())
                        as Box<dyn FnOnce() -> Response>,
                ),
                (
                    "text/plain",
                    Box::new(|| Response::text("plain")) as Box<dyn FnOnce() -> Response>,
                ),
            ],
        )
    });

    let json = block_on(app.call(get_with_headers("/item", &[("accept", "application/json")])));
    assert_eq!(json.status, StatusCode::OK);
    assert_eq!(
        header(&json, "content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(header(&json, "vary").as_deref(), Some("Accept"));
}

#[test]
fn select_media_type_handles_empty_supported() {
    let app = App::new().get("/item", |ctx: RequestContext| async move {
        match select_media_type(&ctx, &[]) {
            Ok(selected) => Response::text(selected.media_type),
            Err(response) => response,
        }
    });

    let response = block_on(app.call(get_with_headers("/item", &[("accept", "*/*")])));
    assert_eq!(response.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(header(&response, "vary").as_deref(), Some("Accept"));
}

#[test]
fn accept_language_extractor_negotiates() {
    let app = App::new().get("/lang", |ctx: RequestContext| async move {
        let language = AcceptLanguage::from_request(&ctx)?;
        Ok::<_, AppError>(
            language
                .negotiate(&["fr", "en-US", "de"])
                .unwrap_or_else(|| "none".to_owned()),
        )
    });

    let missing = block_on(app.call(request(Method::Get, "/lang")));
    assert_eq!(body_text(&missing), "fr");

    let weighted = block_on(app.call(get_with_headers(
        "/lang",
        &[("accept-language", "fr;q=0.5, en-US;q=0.9")],
    )));
    assert_eq!(body_text(&weighted), "en-US");

    let excluded = block_on(app.call(get_with_headers(
        "/lang",
        &[("accept-language", "fr;q=0, *;q=0.1")],
    )));
    assert_eq!(body_text(&excluded), "en-US");

    let wildcard = block_on(app.call(get_with_headers("/lang", &[("accept-language", "*")])));
    assert_eq!(body_text(&wildcard), "fr");

    let none = block_on(app.call(get_with_headers(
        "/lang",
        &[("accept-language", "fr;q=0, en-US;q=0, de;q=0")],
    )));
    assert_eq!(body_text(&none), "none");
}

#[test]
fn accept_encoding_extractor_negotiates() {
    let app = App::new().get("/enc", |ctx: RequestContext| async move {
        let encoding = AcceptEncoding::from_request(&ctx)?;
        Ok::<_, AppError>(
            encoding
                .negotiate(&["gzip", "br", "identity"])
                .unwrap_or_else(|| "none".to_owned()),
        )
    });

    let missing = block_on(app.call(request(Method::Get, "/enc")));
    assert_eq!(body_text(&missing), "gzip");

    let identity_preferred = block_on(app.call(get_with_headers(
        "/enc",
        &[("accept-encoding", "gzip;q=0.4, br;q=0.9")],
    )));
    assert_eq!(body_text(&identity_preferred), "identity");

    let weighted = block_on(app.call(get_with_headers(
        "/enc",
        &[("accept-encoding", "gzip;q=0.4, br;q=0.9, identity;q=0")],
    )));
    assert_eq!(body_text(&weighted), "br");

    let wildcard = block_on(app.call(get_with_headers(
        "/enc",
        &[("accept-encoding", "br;q=1, identity;q=0")],
    )));
    assert_eq!(body_text(&wildcard), "br");

    let wildcard_no_identity = block_on(app.call(get_with_headers(
        "/enc",
        &[("accept-encoding", "*;q=1, identity;q=0")],
    )));
    assert_eq!(body_text(&wildcard_no_identity), "gzip");

    let excluded = block_on(app.call(get_with_headers(
        "/enc",
        &[("accept-encoding", "gzip;q=0, br;q=0")],
    )));
    assert_eq!(body_text(&excluded), "identity");

    let none = block_on(app.call(get_with_headers(
        "/enc",
        &[("accept-encoding", "gzip;q=0, br;q=0, identity;q=0")],
    )));
    assert_eq!(body_text(&none), "none");

    let empty = block_on(app.call(get_with_headers("/enc", &[("accept-encoding", "")])));
    assert_eq!(body_text(&empty), "identity");
}

#[test]
fn accept_encoding_merges_multiple_headers() {
    let app = App::new().get("/enc", |ctx: RequestContext| async move {
        let encoding = AcceptEncoding::from_request(&ctx)?;
        Ok::<_, AppError>(
            encoding
                .negotiate(&["gzip", "br"])
                .unwrap_or_else(|| "none".to_owned()),
        )
    });

    let mut headers = Headers::new();
    headers
        .append_str("accept-encoding", "gzip;q=0.3")
        .expect("accept-encoding");
    headers
        .append_str("accept-encoding", "br;q=0.9")
        .expect("accept-encoding");
    let response = block_on(app.call(request_with_headers(Method::Get, "/enc", &[], headers)));
    assert_eq!(body_text(&response), "br");
}
