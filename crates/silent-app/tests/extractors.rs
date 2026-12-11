mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use silent_app::{
    controller, App, AppError, Auth, AuthMiddleware, AuthVerifier, Authenticated, Basic, BasicAuth,
    Bearer, BearerAuth, BodyLimit, Cookies, Form, FromRequest, Headers, IntoResponse, Method,
    Request, RequestContext, RequestId, Response, SameSite, Service, SetCookie, SetCookies,
    StatusCode, BASIC_CHALLENGE, BEARER_CHALLENGE,
};
use support::{block_on, body_text, header, request, request_with_body, request_with_headers};

fn request_with(method: Method, target: &str, body: &[u8], headers: &[(&str, &str)]) -> Request {
    let mut values = Headers::new();
    if !body.is_empty() {
        values
            .append_str("content-length", &body.len().to_string())
            .expect("content-length");
    }
    for (name, value) in headers {
        values.append_str(name, value).expect("header");
    }
    request_with_headers(method, target, body, values)
}

fn form_request(target: &str, body: &str) -> Request {
    request_with(
        Method::Post,
        target,
        body.as_bytes(),
        &[("content-type", "application/x-www-form-urlencoded")],
    )
}

fn json_error_message(response: &Response) -> String {
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json error");
    value["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct LoginForm {
    username: String,
    password: String,
}

#[derive(Debug, Deserialize)]
struct AgeForm {
    age: u32,
}

#[test]
fn form_extracts_urlencoded_body() {
    let app = App::new().post("/login", |ctx: RequestContext| async move {
        let Form(form) = Form::<LoginForm>::from_request(&ctx)?;
        Ok::<_, AppError>(format!("{}:{}", form.username, form.password))
    });

    let response = block_on(app.call(form_request("/login", "username=ada&password=secret")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "ada:secret");
}

#[test]
fn form_ignores_content_type_parameters() {
    let app = App::new().post("/login", |ctx: RequestContext| async move {
        Form::<LoginForm>::from_request(&ctx).map(|Form(form)| form.username)
    });

    let response = block_on(app.call(request_with(
        Method::Post,
        "/login",
        b"username=ada&password=secret",
        &[(
            "content-type",
            "application/x-www-form-urlencoded; charset=UTF-8",
        )],
    )));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "ada");
}

#[test]
fn form_rejects_unknown_and_multipart_content_types() {
    let app = App::new().post("/login", |ctx: RequestContext| async move {
        Form::<LoginForm>::from_request(&ctx).map(|_| "ok".to_owned())
    });

    let json = block_on(app.call(request_with(
        Method::Post,
        "/login",
        br#"{"username":"ada"}"#,
        &[("content-type", "application/json")],
    )));
    assert_eq!(json.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let missing = block_on(app.call(request_with_body(
        Method::Post,
        "/login",
        b"username=ada&password=secret",
    )));
    assert_eq!(missing.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let multipart = block_on(app.call(request_with(
        Method::Post,
        "/login",
        b"username=ada",
        &[("content-type", "multipart/form-data; boundary=xyz")],
    )));
    assert_eq!(multipart.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(json_error_message(&multipart).contains("multipart/form-data"));
}

#[test]
fn form_rejects_malformed_body_with_400() {
    let app = App::new().post("/age", |ctx: RequestContext| async move {
        Form::<AgeForm>::from_request(&ctx).map(|Form(form)| form.age.to_string())
    });

    let response = block_on(app.call(form_request("/age", "age=not-a-number")));
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(json_error_message(&response).contains("invalid form body"));
}

#[test]
fn form_respects_body_limit() {
    let app =
        App::new()
            .with_state(BodyLimit::new(4))
            .post("/login", |ctx: RequestContext| async move {
                Form::<LoginForm>::from_request(&ctx).map(|Form(form)| form.username)
            });

    let response = block_on(app.call(form_request("/login", "username=ada&password=secret")));
    assert_eq!(response.status, StatusCode::CONTENT_TOO_LARGE);
}

#[test]
fn cookies_parse_all_cookie_headers() {
    let app = App::new().get("/cookies", |ctx: RequestContext| async move {
        let cookies = Cookies::from_request(&ctx)?;
        let value = cookies.get("session").unwrap_or_default().to_owned();
        let color = cookies.get("color").unwrap_or_default().to_owned();
        Ok::<_, AppError>(format!("{value}:{color}:{}", cookies.len()))
    });

    let response = block_on(app.call(request_with(
        Method::Get,
        "/cookies",
        b"",
        &[
            ("cookie", "session=abc123; theme=dark"),
            ("cookie", "color=\"blue\""),
        ],
    )));
    assert_eq!(body_text(&response), "abc123:blue:3");
}

#[test]
fn emits_multiple_set_cookie_headers() {
    let response = SetCookies::from(vec![
        SetCookie::new("session", "abc")
            .path("/")
            .http_only()
            .secure()
            .same_site(SameSite::Lax),
        SetCookie::new("theme", "dark").path("/").max_age(60),
    ])
    .into_response();

    assert_eq!(response.status, StatusCode::OK);
    let values = response
        .headers
        .get_all_str("set-cookie")
        .filter_map(|value| value.to_str().ok())
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 2);
    assert_eq!(
        values[0],
        "session=abc; Path=/; HttpOnly; Secure; SameSite=Lax"
    );
    assert_eq!(values[1], "theme=dark; Path=/; Max-Age=60");
}

#[test]
fn set_cookie_can_be_appended_to_response() {
    let mut response = Response::text("ok");
    SetCookie::new("token", "value")
        .domain("example.com")
        .append_to(&mut response)
        .expect("cookie");
    assert_eq!(
        header(&response, "set-cookie").as_deref(),
        Some("token=value; Domain=example.com")
    );
}

#[test]
fn bearer_extractor_reads_token() {
    let app = App::new().get("/bearer", |ctx: RequestContext| async move {
        let bearer = Bearer::from_request(&ctx)?;
        Ok::<_, AppError>(bearer.as_str().to_owned())
    });

    let success = block_on(app.call(request_with(
        Method::Get,
        "/bearer",
        b"",
        &[("authorization", "Bearer secret-token")],
    )));
    assert_eq!(success.status, StatusCode::OK);
    assert_eq!(body_text(&success), "secret-token");

    let missing = block_on(app.call(request(Method::Get, "/bearer")));
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&missing, "www-authenticate").as_deref(),
        Some(BEARER_CHALLENGE)
    );

    let wrong_scheme = block_on(app.call(request_with(
        Method::Get,
        "/bearer",
        b"",
        &[("authorization", "Basic dXNlcjpwYXNz")],
    )));
    assert_eq!(wrong_scheme.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&wrong_scheme, "www-authenticate").as_deref(),
        Some(BEARER_CHALLENGE)
    );
}

#[test]
fn basic_extractor_decodes_credentials() {
    let app = App::new().get("/basic", |ctx: RequestContext| async move {
        let basic = Basic::from_request(&ctx)?;
        Ok::<_, AppError>(format!("{}:{}", basic.username, basic.password))
    });

    let success = block_on(app.call(request_with(
        Method::Get,
        "/basic",
        b"",
        &[("authorization", "Basic dXNlcjpwYXNz")],
    )));
    assert_eq!(success.status, StatusCode::OK);
    assert_eq!(body_text(&success), "user:pass");

    let missing = block_on(app.call(request(Method::Get, "/basic")));
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&missing, "www-authenticate").as_deref(),
        Some(BASIC_CHALLENGE)
    );

    let invalid = block_on(app.call(request_with(
        Method::Get,
        "/basic",
        b"",
        &[("authorization", "Basic not-base64!")],
    )));
    assert_eq!(invalid.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&invalid, "www-authenticate").as_deref(),
        Some(BASIC_CHALLENGE)
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Principal(String);

fn auth_app(called: Arc<AtomicBool>) -> App {
    App::new()
        .with_middleware(AuthMiddleware::new(BearerAuth::new(
            |token: &str| match token {
                "secret" => Ok(Principal("ada".to_owned())),
                _ => Err(AppError::unauthorized_challenge(
                    "invalid token",
                    BEARER_CHALLENGE,
                )),
            },
        )))
        .get("/me", move |ctx: RequestContext| {
            let called = Arc::clone(&called);
            async move {
                let Auth(principal) = Auth::<Principal>::from_request(&ctx)?;
                called.store(true, Ordering::SeqCst);
                Ok::<_, AppError>(principal.0)
            }
        })
}

#[test]
fn auth_middleware_injects_state_for_extractor() {
    let called = Arc::new(AtomicBool::new(false));
    let app = auth_app(Arc::clone(&called));

    let success = block_on(app.call(request_with(
        Method::Get,
        "/me",
        b"",
        &[("authorization", "Bearer secret")],
    )));
    assert_eq!(success.status, StatusCode::OK);
    assert_eq!(body_text(&success), "ada");
    assert!(called.load(Ordering::SeqCst));

    let rejected = block_on(app.call(request_with(
        Method::Get,
        "/me",
        b"",
        &[("authorization", "Bearer wrong")],
    )));
    assert_eq!(rejected.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&rejected, "www-authenticate").as_deref(),
        Some(BEARER_CHALLENGE)
    );
}

#[test]
fn auth_extractor_without_middleware_fails_internally() {
    let app = App::new().get("/me", |ctx: RequestContext| async move {
        let Auth(_principal) = Auth::<Principal>::from_request(&ctx)?;
        Ok::<_, AppError>("unreachable".to_owned())
    });

    let response = block_on(app.call(request(Method::Get, "/me")));
    assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[test]
fn auth_extractor_uses_registered_verifier() {
    let app = App::new()
        .with_state(AuthVerifier::<Principal>::new(|ctx| {
            let bearer = Bearer::from_request(ctx)?;
            if bearer.as_str() == "secret" {
                Ok(Principal("ada".to_owned()))
            } else {
                Err(AppError::unauthorized_challenge(
                    "invalid token",
                    BEARER_CHALLENGE,
                ))
            }
        }))
        .get("/me", |ctx: RequestContext| async move {
            let Authenticated(principal) = Authenticated::<Principal>::from_request(&ctx)?;
            Ok::<_, AppError>(principal.0)
        });

    let success = block_on(app.call(request_with(
        Method::Get,
        "/me",
        b"",
        &[("authorization", "Bearer secret")],
    )));
    assert_eq!(success.status, StatusCode::OK);
    assert_eq!(body_text(&success), "ada");

    let rejected = block_on(app.call(request(Method::Get, "/me")));
    assert_eq!(rejected.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&rejected, "www-authenticate").as_deref(),
        Some(BEARER_CHALLENGE)
    );
}

#[test]
fn basic_auth_middleware_verifies_credentials() {
    let app = App::new()
        .with_middleware(AuthMiddleware::new(BasicAuth::new(
            |username: &str, password: &str| {
                if username == "user" && password == "pass" {
                    Ok(Principal(username.to_owned()))
                } else {
                    Err(AppError::unauthorized_challenge(
                        "invalid credentials",
                        BASIC_CHALLENGE,
                    ))
                }
            },
        )))
        .get("/me", |ctx: RequestContext| async move {
            let Auth(principal) = Auth::<Principal>::from_request(&ctx)?;
            Ok::<_, AppError>(principal.0)
        });

    let success = block_on(app.call(request_with(
        Method::Get,
        "/me",
        b"",
        &[("authorization", "Basic dXNlcjpwYXNz")],
    )));
    assert_eq!(success.status, StatusCode::OK);
    assert_eq!(body_text(&success), "user");

    let rejected = block_on(app.call(request_with(
        Method::Get,
        "/me",
        b"",
        &[("authorization", "Basic d3Jvbmc6Y3JlZHM=")],
    )));
    assert_eq!(rejected.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&rejected, "www-authenticate").as_deref(),
        Some(BASIC_CHALLENGE)
    );
}

#[test]
fn request_id_is_generated_and_exposed() {
    let app =
        App::new()
            .with_middleware(RequestId::new())
            .get("/id", |ctx: RequestContext| async move {
                Ok::<_, AppError>(ctx.request_id().unwrap_or_default().to_owned())
            });

    let response = block_on(app.call(request(Method::Get, "/id")));
    assert_eq!(response.status, StatusCode::OK);
    let body = body_text(&response);
    assert!(!body.is_empty());
    assert_eq!(
        header(&response, "x-request-id").as_deref(),
        Some(body.as_str())
    );
}

#[test]
fn request_id_is_propagated_from_request() {
    let app =
        App::new()
            .with_middleware(RequestId::new())
            .get("/id", |ctx: RequestContext| async move {
                Ok::<_, AppError>(ctx.request_id().unwrap_or_default().to_owned())
            });

    let response = block_on(app.call(request_with(
        Method::Get,
        "/id",
        b"",
        &[("x-request-id", "trace-123")],
    )));
    assert_eq!(body_text(&response), "trace-123");
    assert_eq!(
        header(&response, "x-request-id").as_deref(),
        Some("trace-123")
    );
}

struct SecureController;

#[controller("/secure")]
impl SecureController {
    #[post("/login")]
    async fn login(
        &self,
        Form(form): Form<LoginForm>,
        cookies: Cookies,
        bearer: Bearer,
    ) -> Result<String, AppError> {
        let theme = cookies.get("theme").unwrap_or("light");
        Ok(format!("{}:{}:{theme}", form.username, bearer.as_str()))
    }

    #[get("/basic")]
    async fn basic(&self, basic: Basic) -> Result<String, AppError> {
        Ok(format!("{}:{}", basic.username, basic.password))
    }

    #[get("/me")]
    async fn me(&self, Auth(principal): Auth<Principal>) -> Result<String, AppError> {
        Ok(principal.0)
    }

    #[get("/alias")]
    async fn alias(
        &self,
        Authenticated(principal): Authenticated<Principal>,
    ) -> Result<String, AppError> {
        Ok(principal.0)
    }
}

fn secure_app() -> App {
    App::new()
        .with_middleware(AuthMiddleware::new(BearerAuth::new(
            |token: &str| match token {
                "secret" => Ok(Principal("ada".to_owned())),
                _ => Err(AppError::unauthorized_challenge(
                    "invalid token",
                    BEARER_CHALLENGE,
                )),
            },
        )))
        .controller(SecureController)
}

#[test]
fn controller_supports_form_cookies_and_bearer() {
    let response = block_on(secure_app().call(request_with(
        Method::Post,
        "/secure/login",
        b"username=ada&password=secret",
        &[
            ("content-type", "application/x-www-form-urlencoded"),
            ("cookie", "theme=dark"),
            ("authorization", "Bearer secret"),
        ],
    )));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "ada:secret:dark");
}

#[test]
fn controller_supports_basic_extractor() {
    let app = App::new().controller(SecureController);

    let basic = block_on(app.call(request_with(
        Method::Get,
        "/secure/basic",
        b"",
        &[("authorization", "Basic dXNlcjpwYXNz")],
    )));
    assert_eq!(basic.status, StatusCode::OK);
    assert_eq!(body_text(&basic), "user:pass");
}

#[test]
fn controller_supports_auth_extractors() {
    let app = secure_app();

    let me = block_on(app.call(request_with(
        Method::Get,
        "/secure/me",
        b"",
        &[("authorization", "Bearer secret")],
    )));
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(body_text(&me), "ada");

    let alias = block_on(app.call(request_with(
        Method::Get,
        "/secure/alias",
        b"",
        &[("authorization", "Bearer secret")],
    )));
    assert_eq!(alias.status, StatusCode::OK);
    assert_eq!(body_text(&alias), "ada");
}
