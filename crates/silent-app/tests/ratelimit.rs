mod support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use silent_app::{
    App, Clock, Headers, MemoryRateLimitStore, Method, MissingKey, RateLimitConfig,
    RateLimitDecision, RateLimitMiddleware, RateLimitStore, Request, RequestContext, Service,
    StateMap, StatusCode,
};
use support::{block_on, body_text, header, request, request_with_headers};

fn api_key(ctx: &RequestContext) -> Option<String> {
    ctx.header_str("x-api-key").map(str::to_owned)
}

fn config(capacity: u32, refill_per_second: f64) -> RateLimitConfig {
    RateLimitConfig {
        capacity,
        refill_per_second,
        max_keys: 16,
        ttl: Duration::from_secs(60),
    }
}

fn request_with_key(name: Option<&str>) -> Request {
    let mut headers = Headers::new();
    if let Some(value) = name {
        headers.append_str("x-api-key", value).expect("header");
    }
    request_with_headers(Method::Get, "/", &[], headers)
}

fn context_with_key(name: Option<&str>) -> RequestContext {
    RequestContext::new(
        request_with_key(name),
        HashMap::new(),
        HashMap::new(),
        StateMap::new(),
    )
}

fn request_with_header(target: &str, name: &str, value: &str) -> Request {
    let mut headers = Headers::new();
    headers.append_str(name, value).expect("header");
    request_with_headers(Method::Get, target, &[], headers)
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn shared(store: Arc<MemoryRateLimitStore>) -> Arc<dyn RateLimitStore> {
    store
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
        *locked(&self.now) += duration;
    }

    fn peek(&self) -> Instant {
        *locked(&self.now)
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.peek()
    }
}

struct Call {
    key: String,
    config: RateLimitConfig,
    now: Instant,
}

struct StubStore {
    calls: Mutex<Vec<Call>>,
    resets: Mutex<Vec<String>>,
    decision: RateLimitDecision,
}

impl StubStore {
    fn new(decision: RateLimitDecision) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            resets: Mutex::new(Vec::new()),
            decision,
        }
    }

    fn calls(&self) -> Vec<Call> {
        locked(&self.calls)
            .iter()
            .map(|call| Call {
                key: call.key.clone(),
                config: call.config.clone(),
                now: call.now,
            })
            .collect()
    }

    fn reset_calls(&self) -> Vec<String> {
        locked(&self.resets).clone()
    }
}

impl RateLimitStore for StubStore {
    fn check(&self, key: &str, config: &RateLimitConfig, now: Instant) -> RateLimitDecision {
        locked(&self.calls).push(Call {
            key: key.to_owned(),
            config: config.clone(),
            now,
        });
        self.decision
    }

    fn reset(&self, key: &str) {
        locked(&self.resets).push(key.to_owned());
    }
}

#[test]
fn memory_store_allows_then_denies_and_refills() {
    let store = MemoryRateLimitStore::new();
    let cfg = config(2, 1.0);
    let now = Instant::now();

    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Allow { remaining: 1 }
    );
    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );
    assert_eq!(
        store.check("beta", &cfg, now),
        RateLimitDecision::Allow { remaining: 1 }
    );

    assert_eq!(
        store.check("alpha", &cfg, now + Duration::from_millis(1_500)),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        store.check("alpha", &cfg, now + Duration::from_secs(30)),
        RateLimitDecision::Allow { remaining: 1 }
    );
}

#[test]
fn memory_store_is_bounded_by_max_keys() {
    let store = MemoryRateLimitStore::new();
    let cfg = RateLimitConfig {
        capacity: 1,
        refill_per_second: 0.0,
        max_keys: 1,
        ttl: Duration::from_secs(3_600),
    };
    let now = Instant::now();

    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );
    assert_eq!(
        store.check("beta", &cfg, now),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(store.len(), 1);
}

#[test]
fn memory_store_ttl_resets_stale_bucket_and_cleanup_removes_it() {
    let store = MemoryRateLimitStore::new();
    let cfg = RateLimitConfig {
        capacity: 1,
        refill_per_second: 0.0,
        max_keys: 8,
        ttl: Duration::from_secs(1),
    };
    let now = Instant::now();

    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(store.len(), 1);
    assert_eq!(store.cleanup(now, cfg.ttl), 0);
    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );
    assert_eq!(
        store.check("alpha", &cfg, now + Duration::from_secs(2)),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(store.cleanup(now + Duration::from_secs(5), cfg.ttl), 1);
    assert!(store.is_empty());
    assert_eq!(
        store.cleanup(now + Duration::from_secs(5), Duration::ZERO),
        0
    );
}

#[test]
fn memory_store_reset_clears_key_and_clone_shares_state() {
    let store = MemoryRateLimitStore::new();
    let clone = store.clone();
    let cfg = config(1, 0.0);
    let now = Instant::now();

    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(clone.len(), 1);
    assert_eq!(
        clone.check("alpha", &cfg, now),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );

    clone.reset("alpha");
    assert_eq!(store.len(), 0);
    assert_eq!(
        store.check("alpha", &cfg, now),
        RateLimitDecision::Allow { remaining: 0 }
    );
}

#[test]
fn default_constructor_gives_a_shareable_memory_store() {
    let first = RateLimitMiddleware::new(config(3, 1.0), api_key);
    assert_eq!(first.config().capacity, 3);
    assert_eq!(first.config().max_keys, 16);
    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 2 }
    );
    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 1 }
    );

    let second = RateLimitMiddleware::with_shared_store(config(3, 1.0), api_key, first.store_arc());
    assert_eq!(
        second.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );

    second.reset("alpha");
    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 2 }
    );
}

#[test]
fn shared_store_limits_are_used_by_both_middlewares() {
    let memory = Arc::new(MemoryRateLimitStore::new());
    let first = RateLimitMiddleware::with_shared_store(
        config(2, 0.0),
        api_key,
        shared(Arc::clone(&memory)),
    );
    let second = RateLimitMiddleware::with_shared_store(config(2, 0.0), api_key, first.store_arc());

    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 1 }
    );
    assert_eq!(
        second.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );
    assert_eq!(
        second.check_key("beta"),
        RateLimitDecision::Allow { remaining: 1 }
    );

    second.reset("alpha");
    assert_eq!(memory.len(), 1);
    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 1 }
    );
    assert_eq!(memory.len(), 2);
}

#[test]
fn separate_stores_do_not_share_limits() {
    let first = RateLimitMiddleware::new(config(1, 0.0), api_key);
    let second = RateLimitMiddleware::new(config(1, 0.0), api_key);

    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        first.check_key("alpha"),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );
    assert_eq!(
        second.check_key("alpha"),
        RateLimitDecision::Allow { remaining: 0 }
    );
}

#[test]
fn custom_store_receives_key_config_and_clock_time() {
    let clock = Arc::new(ManualClock::new());
    let stub = Arc::new(StubStore::new(RateLimitDecision::Allow { remaining: 7 }));
    let cfg = RateLimitConfig {
        capacity: 4,
        refill_per_second: 2.5,
        max_keys: 9,
        ttl: Duration::from_secs(30),
    };
    let middleware = RateLimitMiddleware::with_shared_store(cfg.clone(), api_key, stub.clone())
        .with_clock(Arc::clone(&clock));

    assert_eq!(
        middleware.check(&context_with_key(Some("alpha"))),
        RateLimitDecision::Allow { remaining: 7 }
    );

    clock.advance(Duration::from_secs(3));
    assert_eq!(
        middleware.check_key("beta"),
        RateLimitDecision::Allow { remaining: 7 }
    );
    middleware.reset("beta");

    let calls = stub.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].key, "alpha");
    assert_eq!(calls[1].key, "beta");
    assert_eq!(calls[0].config, cfg);
    assert_eq!(calls[1].config, cfg);
    assert_eq!(calls[0].now, clock.peek() - Duration::from_secs(3));
    assert_eq!(calls[1].now, clock.peek());
    assert_eq!(stub.reset_calls(), vec!["beta".to_owned()]);
}

#[test]
fn custom_store_decision_is_returned_verbatim() {
    let middleware = RateLimitMiddleware::with_store(
        config(1, 1.0),
        api_key,
        StubStore::new(RateLimitDecision::Deny {
            retry_after_secs: 42,
        }),
    );
    assert_eq!(
        middleware.check_key("alpha"),
        RateLimitDecision::Deny {
            retry_after_secs: 42
        }
    );
}

#[test]
fn missing_key_policy_short_circuits_the_store() {
    let stub = Arc::new(StubStore::new(RateLimitDecision::Deny {
        retry_after_secs: 9,
    }));
    let allow = RateLimitMiddleware::with_shared_store(config(5, 1.0), api_key, stub.clone());
    assert_eq!(
        allow.check(&context_with_key(None)),
        RateLimitDecision::Allow { remaining: 5 }
    );

    let reject = RateLimitMiddleware::with_shared_store(config(5, 1.0), api_key, stub.clone())
        .with_missing_key_policy(MissingKey::Reject);
    assert_eq!(
        reject.check(&context_with_key(None)),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );
    assert!(stub.calls().is_empty());
    assert_eq!(
        reject.check(&context_with_key(Some("alpha"))),
        RateLimitDecision::Deny {
            retry_after_secs: 9
        }
    );
    assert_eq!(stub.calls().len(), 1);
}

#[test]
fn external_store_never_reads_system_time() {
    let memory = Arc::new(MemoryRateLimitStore::new());
    let middleware = RateLimitMiddleware::with_shared_store(
        config(1, 1.0),
        api_key,
        shared(Arc::clone(&memory)),
    )
    .with_clock(ManualClock::new());

    assert_eq!(
        middleware.check(&context_with_key(Some("alpha"))),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        middleware.check(&context_with_key(Some("alpha"))),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );
    assert_eq!(memory.len(), 1);
}

#[test]
fn middleware_refills_over_fake_clock_time() {
    let clock = Arc::new(ManualClock::new());
    let middleware =
        RateLimitMiddleware::with_store(config(2, 1.0), api_key, MemoryRateLimitStore::new())
            .with_clock(Arc::clone(&clock));

    assert_eq!(
        middleware.check(&context_with_key(Some("alpha"))),
        RateLimitDecision::Allow { remaining: 1 }
    );
    assert_eq!(
        middleware.check(&context_with_key(Some("alpha"))),
        RateLimitDecision::Allow { remaining: 0 }
    );
    assert_eq!(
        middleware.check(&context_with_key(Some("alpha"))),
        RateLimitDecision::Deny {
            retry_after_secs: 1
        }
    );

    clock.advance(Duration::from_secs(2));
    assert_eq!(
        middleware.check(&context_with_key(Some("alpha"))),
        RateLimitDecision::Allow { remaining: 1 }
    );
}

#[test]
fn app_returns_429_with_retry_after_from_shared_store() {
    let memory = Arc::new(MemoryRateLimitStore::new());
    let app = App::new()
        .with_middleware(RateLimitMiddleware::with_shared_store(
            config(1, 1.0),
            api_key,
            shared(Arc::clone(&memory)),
        ))
        .get("/", |_ctx| async { "ok" });
    let other = App::new()
        .with_middleware(RateLimitMiddleware::with_shared_store(
            config(1, 1.0),
            api_key,
            shared(Arc::clone(&memory)),
        ))
        .get("/", |_ctx| async { "ok" });

    let allowed = block_on(app.call(request_with_header("/", "x-api-key", "alpha")));
    assert_eq!(allowed.status, StatusCode::OK);

    let denied = block_on(other.call(request_with_header("/", "x-api-key", "alpha")));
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

    let bypassed = block_on(other.call(request_with_header("/", "x-api-key", "beta")));
    assert_eq!(bypassed.status, StatusCode::OK);
    assert_eq!(memory.len(), 2);
}

#[test]
fn app_rejects_without_key_when_policy_is_reject() {
    let app = App::new()
        .with_middleware(
            RateLimitMiddleware::new(config(1, 1.0), api_key)
                .with_missing_key_policy(MissingKey::Reject),
        )
        .get("/", |_ctx| async { "ok" });

    let denied = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(denied.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&denied, "retry-after").as_deref(), Some("1"));
}

#[test]
fn app_uses_custom_store_decision_for_retry_after() {
    let app = App::new()
        .with_middleware(RateLimitMiddleware::with_store(
            config(10, 1.0),
            api_key,
            StubStore::new(RateLimitDecision::Deny {
                retry_after_secs: 42,
            }),
        ))
        .get("/", |_ctx| async { "ok" });

    let denied = block_on(app.call(request_with_header("/", "x-api-key", "alpha")));
    assert_eq!(denied.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&denied, "retry-after").as_deref(), Some("42"));
}

#[test]
fn shared_store_survives_concurrent_middlewares() {
    let memory = Arc::new(MemoryRateLimitStore::new());
    let allowed = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();

    for _ in 0..4 {
        let store = shared(Arc::clone(&memory));
        let counter = Arc::clone(&allowed);
        handles.push(std::thread::spawn(move || {
            let middleware = RateLimitMiddleware::with_shared_store(config(5, 0.0), api_key, store);
            let ctx = context_with_key(Some("alpha"));
            for _ in 0..10 {
                if let RateLimitDecision::Allow { .. } = middleware.check(&ctx) {
                    counter.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }

    for handle in handles {
        handle.join().expect("worker");
    }

    assert_eq!(allowed.load(Ordering::Relaxed), 5);
    assert_eq!(memory.len(), 1);
}

#[test]
fn middleware_and_store_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<RateLimitMiddleware<fn(&RequestContext) -> Option<String>>>();
    assert_send_sync::<Arc<dyn RateLimitStore>>();
    assert_send_sync::<MemoryRateLimitStore>();
    assert_send_sync::<StubStore>();
}
