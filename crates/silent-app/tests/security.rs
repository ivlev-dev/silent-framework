mod support;

use std::time::Duration;

use silent_app::{
    App, AppError, CapturingSink, CorsConfig, CsrfConfig, CsrfToken, FromRequest, HstsConfig,
    LogRecord, Method, RequestContext, Response, SecurityHeadersConfig, Service, SessionConfig,
    StatusCode,
};
use support::{block_on, body_text, header, request, request_with_headers};

fn session_app() -> App {
    App::new().with_sessions(SessionConfig::new(b"csrf-secret".to_vec()).secure(false))
}

fn cookie_header(response: &Response) -> String {
    response
        .headers
        .get_all_str("set-cookie")
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("silent_session="))
        .and_then(|value| value.split(';').next())
        .map(str::to_owned)
        .unwrap_or_default()
}

fn request_with_cookie(
    method: Method,
    target: &str,
    body: &[u8],
    cookie: &str,
) -> silent_app::Request {
    let mut headers = silent_app::Headers::new();
    if !body.is_empty() {
        headers
            .append_str("content-length", &body.len().to_string())
            .expect("content-length");
    }
    headers.append_str("cookie", cookie).expect("cookie");
    request_with_headers(method, target, body, headers)
}

fn request_with_header(
    method: Method,
    target: &str,
    name: &str,
    value: &str,
) -> silent_app::Request {
    let mut headers = silent_app::Headers::new();
    headers.append_str(name, value).expect("header");
    request_with_headers(method, target, &[], headers)
}

fn csrf_app() -> App {
    session_app()
        .with_csrf(CsrfConfig::default())
        .get("/token", |ctx: RequestContext| async move {
            let token = CsrfToken::from_request(&ctx)?;
            Ok::<_, AppError>(token.0)
        })
        .post("/submit", |_ctx: RequestContext| async move { "accepted" })
}

#[test]
fn csrf_safe_request_issues_token_and_cookie() {
    let app = csrf_app();
    let response = block_on(app.call(request(Method::Get, "/token")));
    assert_eq!(response.status, StatusCode::OK);
    assert!(!body_text(&response).is_empty());
    assert!(!cookie_header(&response).is_empty());
}

#[test]
fn csrf_rejects_post_without_token() {
    let app = csrf_app();
    let token_response = block_on(app.call(request(Method::Get, "/token")));
    let cookie = cookie_header(&token_response);
    let response = block_on(app.call(request_with_cookie(Method::Post, "/submit", b"", &cookie)));
    assert_eq!(response.status, StatusCode::FORBIDDEN);
}

#[test]
fn csrf_accepts_header_token() {
    let app = csrf_app();
    let token_response = block_on(app.call(request(Method::Get, "/token")));
    let cookie = cookie_header(&token_response);
    let token = body_text(&token_response);
    let mut headers = silent_app::Headers::new();
    headers.append_str("cookie", &cookie).expect("cookie");
    headers
        .append_str("x-csrf-token", &token)
        .expect("csrf header");
    let response = block_on(app.call(request_with_headers(Method::Post, "/submit", b"", headers)));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "accepted");
}

#[test]
fn csrf_accepts_form_field() {
    let app = csrf_app();
    let token_response = block_on(app.call(request(Method::Get, "/token")));
    let cookie = cookie_header(&token_response);
    let token = body_text(&token_response);
    let body = format!("_csrf={token}&value=1");
    let mut headers = silent_app::Headers::new();
    headers.append_str("cookie", &cookie).expect("cookie");
    headers
        .append_static("content-type", "application/x-www-form-urlencoded")
        .expect("content-type");
    let response = block_on(app.call(request_with_headers(
        Method::Post,
        "/submit",
        body.as_bytes(),
        headers,
    )));
    assert_eq!(response.status, StatusCode::OK);
}

#[test]
fn csrf_without_session_returns_500() {
    let app = App::new()
        .with_csrf(CsrfConfig::default())
        .post("/submit", |_ctx: RequestContext| async move { "accepted" });
    let response = block_on(app.call(request(Method::Post, "/submit")));
    assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[test]
fn csrf_exempt_path_skips_token() {
    let app = session_app()
        .with_csrf(CsrfConfig::default().exempt("/webhook"))
        .post("/webhook", |_ctx: RequestContext| async move { "ok" });
    let response = block_on(app.call(request(Method::Post, "/webhook")));
    assert_eq!(response.status, StatusCode::OK);
}

#[test]
fn security_headers_are_applied_and_not_overwritten() {
    let app = App::new()
        .with_security_headers(
            SecurityHeadersConfig::new()
                .content_security_policy("default-src 'self'")
                .hsts(HstsConfig::new(Duration::from_secs(60)).preload(true))
                .frame_options("SAMEORIGIN")
                .permissions_policy("geolocation=()"),
        )
        .get("/", |_ctx: RequestContext| async move {
            let mut response = Response::text("ok");
            response
                .headers
                .insert_str("x-frame-options", "DENY")
                .expect("header");
            response
        });
    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(
        header(&response, "x-frame-options").as_deref(),
        Some("DENY")
    );
    assert_eq!(
        header(&response, "content-security-policy").as_deref(),
        Some("default-src 'self'")
    );
    assert_eq!(
        header(&response, "x-content-type-options").as_deref(),
        Some("nosniff")
    );
    assert_eq!(
        header(&response, "referrer-policy").as_deref(),
        Some("no-referrer")
    );
    assert_eq!(
        header(&response, "strict-transport-security").as_deref(),
        Some("max-age=60; includeSubDomains; preload")
    );
    assert_eq!(
        header(&response, "permissions-policy").as_deref(),
        Some("geolocation=()")
    );
}

#[test]
fn cors_preflight_and_actual_request() {
    let app = App::new()
        .with_cors(CorsConfig::new(["https://app.example".to_owned()]).credentials(true))
        .post("/api", |_ctx: RequestContext| async move { "ok" });
    let mut headers = silent_app::Headers::new();
    headers
        .append_static("origin", "https://app.example")
        .expect("origin");
    headers
        .append_static("access-control-request-method", "POST")
        .expect("method");
    headers
        .append_static("access-control-request-headers", "content-type, x-api-key")
        .expect("headers");
    let response = block_on(app.call(request_with_headers(Method::Options, "/api", b"", headers)));
    assert_eq!(response.status, StatusCode::NO_CONTENT);
    assert_eq!(
        header(&response, "access-control-allow-origin").as_deref(),
        Some("https://app.example")
    );
    assert_eq!(
        header(&response, "access-control-allow-credentials").as_deref(),
        Some("true")
    );
    assert_eq!(
        header(&response, "access-control-allow-methods").as_deref(),
        Some("GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS")
    );
    assert_eq!(
        header(&response, "access-control-allow-headers").as_deref(),
        Some("content-type, x-api-key")
    );
    assert!(header(&response, "vary").is_some());
}

#[test]
fn cors_rejects_disallowed_preflight() {
    let app = App::new()
        .with_cors(CorsConfig::new(["https://app.example".to_owned()]))
        .get("/api", |_ctx: RequestContext| async move { "ok" });
    let mut headers = silent_app::Headers::new();
    headers
        .append_static("origin", "https://evil.example")
        .expect("origin");
    headers
        .append_static("access-control-request-method", "GET")
        .expect("method");
    let response = block_on(app.call(request_with_headers(Method::Options, "/api", b"", headers)));
    assert_eq!(response.status, StatusCode::FORBIDDEN);
}

#[test]
fn cors_wildcard_allows_any_origin() {
    let app = App::new()
        .with_cors(CorsConfig::default().allow_any_origin())
        .get("/api", |_ctx: RequestContext| async move { "ok" });
    let response = block_on(app.call(request_with_header(
        Method::Get,
        "/api",
        "origin",
        "https://any.example",
    )));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        header(&response, "access-control-allow-origin").as_deref(),
        Some("*")
    );
}

#[test]
fn timeout_returns_504() {
    let runtime = silent_io::Runtime::new().expect("runtime");
    let app = App::new().with_timeout(Duration::from_millis(10)).get(
        "/slow",
        |_ctx: RequestContext| async move {
            let _ = silent_io::sleep(Duration::from_millis(120)).await;
            "late"
        },
    );
    let response = runtime
        .block_on(app.call(request(Method::Get, "/slow")))
        .expect("runtime");
    assert_eq!(response.status, StatusCode::GATEWAY_TIMEOUT);
}

#[test]
fn access_log_uses_route_template() {
    let sink = CapturingSink::new();
    let app = App::new()
        .with_middleware(silent_app::AccessLog::new(sink.clone()))
        .get("/users/{id}", |_ctx: RequestContext| async move { "user" });
    block_on(app.call(request(Method::Get, "/users/42")));
    block_on(app.call(request(Method::Get, "/missing")));
    let records: Vec<LogRecord> = sink.entries();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].route, "/users/{id}");
    assert_eq!(records[1].route, "unmatched");
}
