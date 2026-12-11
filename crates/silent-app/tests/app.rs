mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use silent_app::{
    App, AppError, IntoResponse, Json, Method, Query, RequestContext, Response, Service, StatusCode,
};
use support::{block_on, body_text, header, request, request_json};

#[test]
fn matches_static_and_path_params() {
    let app = App::new()
        .get("/users", |_ctx| async { "list".to_owned() })
        .get("/users/{id}", |ctx: RequestContext| async move {
            let id: u64 = ctx.path_param("id")?;
            Ok::<_, AppError>(format!("user {id}"))
        });

    let list = block_on(app.call(request(Method::Get, "/users")));
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(body_text(&list), "list");

    let user = block_on(app.call(request(Method::Get, "/users/42")));
    assert_eq!(user.status, StatusCode::OK);
    assert_eq!(body_text(&user), "user 42");

    let trailing = block_on(app.call(request(Method::Get, "/users/42/")));
    assert_eq!(body_text(&trailing), "user 42");
}

#[test]
fn decodes_path_parameters() {
    let app = App::new().get("/users/{name}", |ctx: RequestContext| async move {
        ctx.path_param::<String>("name")
    });

    let response = block_on(app.call(request(Method::Get, "/users/john%20doe")));
    assert_eq!(body_text(&response), "john doe");
}

#[test]
fn wildcard_captures_rest_of_path() {
    let app = App::new()
        .get("/files/*", |ctx: RequestContext| async move {
            Ok::<_, AppError>(ctx.param("*").unwrap_or_default().to_owned())
        })
        .get("/named/{*rest}", |ctx: RequestContext| async move {
            Ok::<_, AppError>(ctx.param("rest").unwrap_or_default().to_owned())
        });

    let response = block_on(app.call(request(Method::Get, "/files/a/b/c.txt")));
    assert_eq!(body_text(&response), "a/b/c.txt");

    let named = block_on(app.call(request(Method::Get, "/named/one/two")));
    assert_eq!(body_text(&named), "one/two");
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct ListQuery {
    limit: Option<u32>,
    offset: Option<u32>,
    active: Option<bool>,
}

#[test]
fn parses_query_string_and_query_extractor() {
    let app = App::new()
        .get("/search", |ctx: RequestContext| async move {
            let raw: u32 = ctx.query_param("page")?;
            Ok::<_, AppError>(raw.to_string())
        })
        .get("/list", |ctx: RequestContext| async move {
            let query: ListQuery = ctx.query()?;
            Ok::<_, AppError>(Json(query))
        })
        .get("/typed", |_ctx: RequestContext| async move {
            let query: Query<ListQuery> = silent_app::FromRequest::from_request(&_ctx)?;
            Ok::<_, AppError>(Json(query.0))
        });

    let response = block_on(app.call(request(Method::Get, "/search?page=3&sort=name")));
    assert_eq!(body_text(&response), "3");

    let list = block_on(app.call(request(Method::Get, "/list?limit=10&offset=20&active=true")));
    assert_eq!(
        header(&list, "content-type").as_deref(),
        Some("application/json")
    );
    let parsed: ListQuery = serde_json::from_slice(&list.body).expect("json");
    assert_eq!(
        parsed,
        ListQuery {
            limit: Some(10),
            offset: Some(20),
            active: Some(true),
        }
    );

    let typed = block_on(app.call(request(Method::Get, "/typed?limit=5")));
    let parsed: ListQuery = serde_json::from_slice(&typed.body).expect("json");
    assert_eq!(parsed.limit, Some(5));
    assert_eq!(parsed.active, None);
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct User {
    id: u64,
    name: String,
}

#[derive(Debug, Deserialize)]
struct CreateUser {
    name: String,
}

#[test]
fn parses_json_body_and_returns_json() {
    let app = App::new().post("/users", |ctx: RequestContext| async move {
        let input: CreateUser = ctx.json()?;
        Ok::<_, AppError>((
            StatusCode::CREATED,
            Json(User {
                id: 1,
                name: input.name,
            }),
        ))
    });

    let response = block_on(app.call(request_json(Method::Post, "/users", r#"{"name":"Ada"}"#)));
    assert_eq!(response.status, StatusCode::CREATED);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("application/json")
    );
    let user: User = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(
        user,
        User {
            id: 1,
            name: "Ada".to_owned()
        }
    );

    let invalid = block_on(app.call(request_json(Method::Post, "/users", "{")));
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        header(&invalid, "content-type").as_deref(),
        Some("application/json")
    );
}

#[test]
fn returns_not_found_and_method_not_allowed() {
    let app = App::new().get("/users", |_ctx| async { "ok" });

    let missing = block_on(app.call(request(Method::Get, "/missing")));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let wrong_method = block_on(app.call(request(Method::Post, "/users")));
    assert_eq!(wrong_method.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        header(&wrong_method, "allow").as_deref(),
        Some("GET, HEAD, OPTIONS")
    );
}

#[test]
fn handles_options_automatically() {
    let app = App::new()
        .get("/users", |_ctx| async { "get" })
        .post("/users", |_ctx| async { "post" });

    let response = block_on(app.call(request(Method::Options, "/users")));
    assert_eq!(response.status, StatusCode::NO_CONTENT);
    assert_eq!(
        header(&response, "allow").as_deref(),
        Some("GET, HEAD, OPTIONS, POST")
    );

    let custom = App::new().options("/custom", |_ctx| async {
        Response::empty(StatusCode::NO_CONTENT).header("x-custom", "yes")
    });
    let response = block_on(custom.call(request(Method::Options, "/custom")));
    assert_eq!(header(&response, "x-custom").as_deref(), Some("yes"));
}

#[test]
fn head_falls_back_to_get_without_body() {
    let app = App::new().get("/hello", |_ctx| async { "hello" });

    let response = block_on(app.call(request(Method::Head, "/hello")));
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.body.is_empty());
}

#[test]
fn middleware_wraps_handler_in_order() {
    let log = Arc::new(Mutex::new(Vec::new()));

    let outer_log = Arc::clone(&log);
    let inner_log = Arc::clone(&log);
    let app = App::new()
        .with_middleware(move |ctx: RequestContext, next: silent_app::Next| {
            let log = Arc::clone(&outer_log);
            async move {
                log.lock().expect("log").push("outer-before");
                let response = next.run(ctx).await;
                log.lock().expect("log").push("outer-after");
                response
            }
        })
        .with_middleware(move |ctx: RequestContext, next: silent_app::Next| {
            let log = Arc::clone(&inner_log);
            async move {
                log.lock().expect("log").push("inner-before");
                let response = next.run(ctx).await;
                log.lock().expect("log").push("inner-after");
                response
            }
        })
        .get("/", |_ctx| async { "ok" });

    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(body_text(&response), "ok");
    assert_eq!(
        *log.lock().expect("log"),
        vec!["outer-before", "inner-before", "inner-after", "outer-after"]
    );
}

#[test]
fn middleware_can_short_circuit() {
    let called = Arc::new(AtomicBool::new(false));

    let handler_called = Arc::clone(&called);
    let app = App::new()
        .with_middleware(|_ctx: RequestContext, _next: silent_app::Next| async move {
            Response::text("blocked").status(StatusCode::UNAUTHORIZED)
        })
        .get("/", move |_ctx| {
            let handler_called = Arc::clone(&handler_called);
            async move {
                handler_called.store(true, Ordering::SeqCst);
                "ok"
            }
        });

    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::UNAUTHORIZED);
    assert!(!called.load(Ordering::SeqCst));
}

#[test]
fn middleware_applies_to_not_found() {
    let app =
        App::new().with_middleware(|ctx: RequestContext, next: silent_app::Next| async move {
            let mut response = next.run(ctx).await;
            let _ = response.headers.append_static("x-middleware", "on");
            response
        });

    let response = block_on(app.call(request(Method::Get, "/missing")));
    assert_eq!(response.status, StatusCode::NOT_FOUND);
    assert_eq!(header(&response, "x-middleware").as_deref(), Some("on"));
}

#[test]
fn scopes_and_mounts_prefixes() {
    let mounted = App::new().get("/ping", |_ctx| async { "pong" });
    let app = App::new()
        .scope("/api", |app| app.get("/health", |_ctx| async { "healthy" }))
        .mount("/v1", mounted)
        .get("/", |_ctx| async { "root" });

    let health = block_on(app.call(request(Method::Get, "/api/health")));
    assert_eq!(body_text(&health), "healthy");

    let ping = block_on(app.call(request(Method::Get, "/v1/ping")));
    assert_eq!(body_text(&ping), "pong");

    let root = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(body_text(&root), "root");
}

#[test]
fn state_is_available_from_context_and_app() {
    let app = App::new()
        .with_state(41u32)
        .with_state("shared".to_owned())
        .get("/state", |ctx: RequestContext| async move {
            let value = *ctx.state::<u32>()?;
            let text = ctx.state::<String>()?;
            Ok::<_, AppError>(format!("{value}:{text}"))
        });

    assert!(app.has_state::<u32>());
    let value = app.state::<u32>().expect("state");
    assert_eq!(*value, 41);

    let response = block_on(app.call(request(Method::Get, "/state")));
    assert_eq!(body_text(&response), "41:shared");
}

#[test]
fn app_errors_become_json_responses() {
    let app = App::new().get("/missing", |_ctx| async {
        Err::<String, _>(AppError::not_found("user not found"))
    });

    let response = block_on(app.call(request(Method::Get, "/missing")));
    assert_eq!(response.status, StatusCode::NOT_FOUND);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("application/json")
    );
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(value["error"]["message"], "user not found");
    assert_eq!(value["error"]["status"], 404);
}

#[test]
fn response_conversions() {
    let json = Json(User {
        id: 7,
        name: "Grace".to_owned(),
    })
    .into_response();
    assert_eq!(json.status, StatusCode::OK);
    assert_eq!(
        header(&json, "content-type").as_deref(),
        Some("application/json")
    );

    let status = StatusCode::ACCEPTED.into_response();
    assert_eq!(status.status, StatusCode::ACCEPTED);
    assert!(status.body.is_empty());

    let text = "plain".to_owned().into_response();
    assert_eq!(body_text(&text), "plain");

    let unit = ().into_response();
    assert_eq!(unit.status, StatusCode::OK);

    let custom = Response::text("custom").status(StatusCode::CREATED);
    assert_eq!(custom.into_response().status, StatusCode::CREATED);

    let bad = AppError::bad_request("bad").into_response();
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
}

#[test]
fn custom_status_and_tuple_responses() {
    let app = App::new().post("/items", |_ctx| async {
        (
            StatusCode::CREATED,
            Json(User {
                id: 2,
                name: "Lin".to_owned(),
            }),
        )
    });

    let response = block_on(app.call(request(Method::Post, "/items")));
    assert_eq!(response.status, StatusCode::CREATED);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("application/json")
    );
}
