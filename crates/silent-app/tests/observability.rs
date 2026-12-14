mod support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use silent_app::{
    AccessLog, App, AppError, CapturingSink, Clock, Headers, Health, Metrics, MissingKey,
    RateLimitConfig, RateLimitMiddleware, Request, RequestContext, RequestId, Service, StateMap,
    StatusCode,
};
use support::{block_on, body_text, header, request, request_with_headers};

fn request_with_header(
    method: silent_app::Method,
    target: &str,
    name: &str,
    value: &str,
) -> Request {
    let mut headers = Headers::new();
    headers.append_str(name, value).expect("header");
    request_with_headers(method, target, &[], headers)
}

fn api_key(ctx: &RequestContext) -> Option<String> {
    ctx.header_str("x-api-key").map(str::to_owned)
}

fn rate_limit_config(capacity: u32, refill_per_second: f64) -> RateLimitConfig {
    RateLimitConfig {
        capacity,
        refill_per_second,
        max_keys: 16,
        ttl: Duration::from_secs(60),
    }
}

#[test]
fn metrics_tracks_requests_responses_and_status_classes() {
    let metrics = Metrics::new();
    let app = App::new()
        .with_metrics_instance(metrics.clone())
        .get("/ok", |_ctx| async { "hello" })
        .get("/fail", |_ctx| async {
            Err::<String, _>(AppError::internal("boom"))
        });

    let ok = block_on(app.call(request(silent_app::Method::Get, "/ok")));
    assert_eq!(ok.status, StatusCode::OK);
    let fail = block_on(app.call(request(silent_app::Method::Get, "/fail")));
    assert_eq!(fail.status, StatusCode::INTERNAL_SERVER_ERROR);
    let missing = block_on(app.call(request(silent_app::Method::Get, "/missing")));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let snapshot = metrics.snapshot();
    assert_eq!(snapshot.requests_total, 3);
    assert_eq!(snapshot.responses_total, 3);
    assert_eq!(snapshot.in_flight, 0);
    assert_eq!(snapshot.errors_total, 1);
    assert_eq!(snapshot.status_classes.success, 1);
    assert_eq!(snapshot.status_classes.client_error, 1);
    assert_eq!(snapshot.status_classes.server_error, 1);
    assert_eq!(snapshot.latency_count, 3);
    assert_eq!(
        snapshot.bytes_out,
        ok.body.len() as u64 + fail.body.len() as u64 + missing.body.len() as u64
    );
    let last = snapshot.buckets.last().expect("inf bucket");
    assert_eq!(last.le_us, None);
    assert_eq!(last.count, 3);
    assert_eq!(snapshot.p50_us, snapshot.p99_us);
    assert!(snapshot.p99_us >= snapshot.p50_us);
}

#[test]
fn metrics_is_available_from_app() {
    let app = App::new().with_metrics().get("/", |_ctx| async { "ok" });
    let metrics = app.metrics().expect("metrics");
    assert_eq!(metrics.requests_total(), 0);
    let response = block_on(app.call(request(silent_app::Method::Get, "/")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(metrics.snapshot().requests_total, 1);
}

#[test]
fn metrics_tracks_in_flight_requests() {
    let metrics = Metrics::new();
    let started = Arc::new(AtomicBool::new(false));
    let handler_started = Arc::clone(&started);
    let app = App::new()
        .with_metrics_instance(metrics.clone())
        .get("/slow", move |_ctx| {
            let started = Arc::clone(&handler_started);
            async move {
                started.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                "ok"
            }
        });

    let worker = {
        let app = app.clone();
        std::thread::spawn(move || {
            support::block_on(app.call(request(silent_app::Method::Get, "/slow")))
        })
    };

    while !started.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }
    let during = metrics.snapshot();
    assert_eq!(during.requests_total, 1);
    assert_eq!(during.in_flight, 1);
    assert_eq!(during.responses_total, 0);

    let response = worker.join().expect("worker");
    assert_eq!(response.status, StatusCode::OK);
    let after = metrics.snapshot();
    assert_eq!(after.in_flight, 0);
    assert_eq!(after.responses_total, 1);
}

#[test]
fn health_reports_status_version_and_uptime() {
    let app = App::new().health("/health").get("/", |_ctx| async { "ok" });

    let response = block_on(app.call(request(silent_app::Method::Get, "/health")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("application/json")
    );
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(value["status"], "ok");
    assert_eq!(value["version"], silent_app::VERSION);
    assert!(value["uptime_ms"].as_u64().is_some());
    assert!(value.get("metrics").is_none());
    assert!(value.get("problems").is_none());
}

#[test]
fn health_verbose_includes_metrics_snapshot() {
    let app = App::new()
        .with_metrics()
        .health("/health")
        .get("/", |_ctx| async { "ok" });

    let response = block_on(app.call(request(silent_app::Method::Get, "/health?verbose=1")));
    assert_eq!(response.status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(value["status"], "ok");
    let metrics = &value["metrics"];
    assert_eq!(metrics["requests_total"], 1);
    assert_eq!(metrics["in_flight"], 1);
    assert!(metrics["p50_us"].as_u64().is_some());
    assert!(metrics["buckets"].as_array().is_some());
}

#[test]
fn health_readiness_checks_return_503_with_problems() {
    let health = Health::new()
        .with_check("cache", || Ok(()))
        .with_check("db", || Err("connection refused".to_owned()));
    let app = App::new().health_with("/ready", health);

    let response = block_on(app.call(request(silent_app::Method::Get, "/ready")));
    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(value["status"], "unavailable");
    let problems = value["problems"].as_array().expect("problems");
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0]["name"], "db");
    assert_eq!(problems[0]["error"], "connection refused");
}

#[test]
fn health_readiness_succeeds_when_all_checks_pass() {
    let health = Health::new()
        .with_check("db", || Ok(()))
        .with_check("cache", || Ok(()));
    let app = App::new().health_with("/ready", health);

    let response = block_on(app.call(request(silent_app::Method::Get, "/ready")));
    assert_eq!(response.status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(value["status"], "ok");
    assert!(value.get("problems").is_none());
}

#[test]
fn rate_limit_allows_then_denies_with_429_payload() {
    let app = App::new()
        .with_middleware(RateLimitMiddleware::new(rate_limit_config(2, 1.0), api_key))
        .get("/", |_ctx| async { "ok" });

    for _ in 0..2 {
        let response = block_on(app.call(request_with_header(
            silent_app::Method::Get,
            "/",
            "x-api-key",
            "alpha",
        )));
        assert_eq!(response.status, StatusCode::OK);
    }

    let denied = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(denied.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        header(&denied, "content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(header(&denied, "retry-after").as_deref(), Some("1"));
    assert_eq!(
        body_text(&denied),
        r#"{"error":"rate limit exceeded","code":"rate_limited"}"#
    );
}

#[test]
fn rate_limit_isolates_keys() {
    let app = App::new()
        .with_middleware(RateLimitMiddleware::new(rate_limit_config(1, 1.0), api_key))
        .get("/", |_ctx| async { "ok" });

    let first = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(first.status, StatusCode::OK);
    let exhausted = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(exhausted.status, StatusCode::TOO_MANY_REQUESTS);
    let other = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "beta",
    )));
    assert_eq!(other.status, StatusCode::OK);
}

#[test]
fn rate_limit_missing_key_policy() {
    let allow = App::new()
        .with_middleware(RateLimitMiddleware::new(rate_limit_config(1, 1.0), api_key))
        .get("/", |_ctx| async { "ok" });
    let allowed = block_on(allow.call(request(silent_app::Method::Get, "/")));
    assert_eq!(allowed.status, StatusCode::OK);

    let reject = App::new()
        .with_middleware(
            RateLimitMiddleware::new(rate_limit_config(1, 1.0), api_key)
                .with_missing_key_policy(MissingKey::Reject),
        )
        .get("/", |_ctx| async { "ok" });
    let denied = block_on(reject.call(request(silent_app::Method::Get, "/")));
    assert_eq!(denied.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body_text(&denied),
        r#"{"error":"rate limit exceeded","code":"rate_limited"}"#
    );
}

struct ManualClock {
    now: Mutex<Instant>,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
        }
    }

    fn advance(&self, duration: Duration) {
        let mut now = self.now.lock().expect("clock");
        *now += duration;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *self.now.lock().expect("clock")
    }
}

#[test]
fn rate_limit_refills_over_time() {
    let clock = Arc::new(ManualClock::new());
    let app = App::new()
        .with_middleware(
            RateLimitMiddleware::new(rate_limit_config(1, 1.0), api_key)
                .with_clock(Arc::clone(&clock)),
        )
        .get("/", |_ctx| async { "ok" });

    let first = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(first.status, StatusCode::OK);
    let denied = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(denied.status, StatusCode::TOO_MANY_REQUESTS);

    clock.advance(Duration::from_secs(1));
    let refilled = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(refilled.status, StatusCode::OK);
}

#[test]
fn rate_limit_evicts_keys_when_capacity_is_exceeded() {
    let config = RateLimitConfig {
        capacity: 1,
        refill_per_second: 0.0,
        max_keys: 1,
        ttl: Duration::from_secs(3600),
    };
    let app = App::new()
        .with_middleware(RateLimitMiddleware::new(config, api_key))
        .get("/", |_ctx| async { "ok" });

    let alpha_first = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(alpha_first.status, StatusCode::OK);
    let alpha_denied = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(alpha_denied.status, StatusCode::TOO_MANY_REQUESTS);

    let beta = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "beta",
    )));
    assert_eq!(beta.status, StatusCode::OK);
    let alpha_again = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(alpha_again.status, StatusCode::OK);
}

#[test]
fn rate_limit_ttl_resets_stale_bucket() {
    let clock = Arc::new(ManualClock::new());
    let config = RateLimitConfig {
        capacity: 1,
        refill_per_second: 0.0,
        max_keys: 8,
        ttl: Duration::from_secs(1),
    };
    let app = App::new()
        .with_middleware(RateLimitMiddleware::new(config, api_key).with_clock(Arc::clone(&clock)))
        .get("/", |_ctx| async { "ok" });

    let first = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(first.status, StatusCode::OK);
    let denied = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(denied.status, StatusCode::TOO_MANY_REQUESTS);

    clock.advance(Duration::from_secs(2));
    let refreshed = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(refreshed.status, StatusCode::OK);
}

#[test]
fn access_log_records_request_id_statuses_and_bytes() {
    let sink = CapturingSink::new();
    let app = App::new()
        .with_middleware(RequestId::new())
        .with_middleware(AccessLog::new(sink.clone()))
        .get("/ok", |_ctx| async { "ok" })
        .get("/fail", |_ctx| async {
            Err::<String, _>(AppError::internal("boom"))
        });

    let ok = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/ok",
        "x-request-id",
        "abc-123",
    )));
    let missing = block_on(app.call(request(silent_app::Method::Get, "/missing")));
    let fail = block_on(app.call(request(silent_app::Method::Get, "/fail")));

    let entries = sink.entries();
    assert_eq!(entries.len(), 3);

    assert_eq!(entries[0].request_id.as_deref(), Some("abc-123"));
    assert_eq!(entries[0].method, "GET");
    assert_eq!(entries[0].route, "/ok");
    assert_eq!(entries[0].status, 200);
    assert_eq!(entries[0].bytes_out, ok.body.len() as u64);
    assert_eq!(header(&ok, "x-request-id").as_deref(), Some("abc-123"));

    assert_eq!(entries[1].status, 404);
    assert_eq!(entries[1].bytes_out, missing.body.len() as u64);
    let generated = entries[1].request_id.as_deref().expect("request id");
    assert_eq!(generated.len(), 32);

    assert_eq!(entries[2].status, 500);
    assert_eq!(entries[2].bytes_out, fail.body.len() as u64);
}

#[test]
fn middleware_chain_combines_metrics_logging_and_rate_limit() {
    let metrics = Metrics::new();
    let sink = CapturingSink::new();
    let app = App::new()
        .with_metrics_instance(metrics.clone())
        .with_middleware(RequestId::new())
        .with_middleware(AccessLog::new(sink.clone()))
        .with_middleware(RateLimitMiddleware::new(rate_limit_config(1, 1.0), api_key))
        .get("/", |_ctx| async { "ok" });

    let first = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(first.status, StatusCode::OK);
    let second = block_on(app.call(request_with_header(
        silent_app::Method::Get,
        "/",
        "x-api-key",
        "alpha",
    )));
    assert_eq!(second.status, StatusCode::TOO_MANY_REQUESTS);

    let entries = sink.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].status, 200);
    assert_eq!(entries[1].status, 429);
    assert!(entries.iter().all(|entry| entry.request_id.is_some()));

    let snapshot = metrics.snapshot();
    assert_eq!(snapshot.requests_total, 2);
    assert_eq!(snapshot.responses_total, 2);
    assert_eq!(snapshot.status_classes.success, 1);
    assert_eq!(snapshot.status_classes.client_error, 1);
    assert_eq!(snapshot.errors_total, 0);
}

#[test]
fn concurrent_requests_are_counted() {
    let metrics = Metrics::new();
    let app = App::new()
        .with_metrics_instance(metrics.clone())
        .get("/", |_ctx| async { "ok" });

    let workers: u64 = 8;
    let per_worker: u64 = 25;
    let mut handles = Vec::new();
    for _ in 0..workers {
        let app = app.clone();
        handles.push(std::thread::spawn(move || {
            let runtime = silent_io::Runtime::new().expect("runtime");
            for _ in 0..per_worker {
                let response = runtime
                    .block_on(app.call(request(silent_app::Method::Get, "/")))
                    .expect("block_on");
                assert_eq!(response.status, StatusCode::OK);
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker");
    }

    let snapshot = metrics.snapshot();
    let expected = workers * per_worker;
    assert_eq!(snapshot.requests_total, expected);
    assert_eq!(snapshot.responses_total, expected);
    assert_eq!(snapshot.in_flight, 0);
    assert_eq!(snapshot.bytes_out, expected * 2);
}

#[test]
fn rate_limit_check_exposes_decisions() {
    let middleware = RateLimitMiddleware::new(rate_limit_config(1, 1.0), api_key);
    let keyed = |name: &str| {
        let mut headers = Headers::new();
        headers.append_str("x-api-key", name).expect("header");
        RequestContext::new(
            request_with_headers(silent_app::Method::Get, "/", &[], headers),
            HashMap::new(),
            HashMap::new(),
            StateMap::new(),
        )
    };

    let first = middleware.check(&keyed("alpha"));
    assert_eq!(first, silent_app::RateLimitDecision::Allow { remaining: 0 });
    let second = middleware.check(&keyed("alpha"));
    assert_eq!(
        second,
        silent_app::RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );
}
