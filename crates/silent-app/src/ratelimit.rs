use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use silent_http::StatusCode;
use silent_httpd::Response;

use crate::context::RequestContext;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};

#[derive(Debug, Clone, PartialEq)]
pub struct RateLimitConfig {
    pub capacity: u32,
    pub refill_per_second: f64,
    pub max_keys: usize,
    pub ttl: Duration,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            capacity: 60,
            refill_per_second: 1.0,
            max_keys: 10_000,
            ttl: Duration::from_secs(300),
        }
    }
}

pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

impl<C> Clock for Arc<C>
where
    C: Clock + ?Sized,
{
    fn now(&self) -> Instant {
        self.as_ref().now()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MissingKey {
    #[default]
    Allow,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitDecision {
    Allow { remaining: u32 },
    Deny { retry_after_secs: u64 },
}

pub trait RateLimitStore: Send + Sync {
    fn check(&self, key: &str, config: &RateLimitConfig, now: Instant) -> RateLimitDecision;
    fn reset(&self, key: &str);
}

impl<S> RateLimitStore for Arc<S>
where
    S: RateLimitStore + ?Sized,
{
    fn check(&self, key: &str, config: &RateLimitConfig, now: Instant) -> RateLimitDecision {
        self.as_ref().check(key, config, now)
    }

    fn reset(&self, key: &str) {
        self.as_ref().reset(key)
    }
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    last_refill: Instant,
    last_seen: Instant,
}

#[derive(Debug, Clone, Default)]
pub struct MemoryRateLimitStore {
    buckets: Arc<Mutex<HashMap<String, Bucket>>>,
}

impl MemoryRateLimitStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.lock_buckets().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn cleanup(&self, now: Instant, ttl: Duration) -> usize {
        if ttl.is_zero() {
            return 0;
        }
        let mut buckets = self.lock_buckets();
        let before = buckets.len();
        buckets.retain(|_, bucket| now.saturating_duration_since(bucket.last_seen) < ttl);
        before - buckets.len()
    }

    fn lock_buckets(&self) -> MutexGuard<'_, HashMap<String, Bucket>> {
        match self.buckets.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl RateLimitStore for MemoryRateLimitStore {
    fn check(&self, key: &str, config: &RateLimitConfig, now: Instant) -> RateLimitDecision {
        let capacity = f64::from(config.capacity);
        let refill = config.refill_per_second;
        let ttl = config.ttl;
        let mut buckets = self.lock_buckets();

        if !buckets.contains_key(key) {
            make_room(&mut buckets, now, config.max_keys, ttl);
        }

        let bucket = buckets.entry(key.to_owned()).or_insert_with(|| Bucket {
            tokens: capacity,
            last_refill: now,
            last_seen: now,
        });

        if !ttl.is_zero() && now.saturating_duration_since(bucket.last_seen) >= ttl {
            bucket.tokens = capacity;
            bucket.last_refill = now;
        }

        let elapsed = now
            .saturating_duration_since(bucket.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 && refill > 0.0 {
            bucket.tokens = (bucket.tokens + elapsed * refill).min(capacity);
        }
        bucket.last_refill = now;
        bucket.last_seen = now;

        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            RateLimitDecision::Allow {
                remaining: bucket.tokens.floor().max(0.0).min(f64::from(u32::MAX)) as u32,
            }
        } else {
            RateLimitDecision::Deny {
                retry_after_secs: retry_after_secs(bucket.tokens, refill),
            }
        }
    }

    fn reset(&self, key: &str) {
        self.lock_buckets().remove(key);
    }
}

/// Per-key token bucket rate limiter backed by a pluggable [`RateLimitStore`].
///
/// `RequestContext` does not expose the peer address, so keys are derived from
/// request data such as `Authorization`, `X-Api-Key`, or other headers. The
/// default store is process-local; pass a shared store to coordinate limits.
pub struct RateLimitMiddleware<F> {
    config: RateLimitConfig,
    key: F,
    store: Arc<dyn RateLimitStore>,
    clock: Arc<dyn Clock>,
    missing_key: MissingKey,
}

impl<F> RateLimitMiddleware<F>
where
    F: Fn(&RequestContext) -> Option<String> + Send + Sync + 'static,
{
    pub fn new(config: RateLimitConfig, key: F) -> Self {
        Self::with_shared_store(config, key, Arc::new(MemoryRateLimitStore::new()))
    }

    pub fn with_store<S>(config: RateLimitConfig, key: F, store: S) -> Self
    where
        S: RateLimitStore + 'static,
    {
        Self::with_shared_store(config, key, Arc::new(store))
    }

    pub fn with_shared_store(
        config: RateLimitConfig,
        key: F,
        store: Arc<dyn RateLimitStore>,
    ) -> Self {
        Self {
            config,
            key,
            store,
            clock: Arc::new(SystemClock),
            missing_key: MissingKey::Allow,
        }
    }

    pub fn with_missing_key_policy(mut self, policy: MissingKey) -> Self {
        self.missing_key = policy;
        self
    }

    pub fn with_clock<C>(mut self, clock: C) -> Self
    where
        C: Clock + 'static,
    {
        self.clock = Arc::new(clock);
        self
    }

    pub fn config(&self) -> &RateLimitConfig {
        &self.config
    }

    pub fn store_arc(&self) -> Arc<dyn RateLimitStore> {
        Arc::clone(&self.store)
    }

    pub fn check(&self, ctx: &RequestContext) -> RateLimitDecision {
        match (self.key)(ctx) {
            Some(key) => self.check_key(&key),
            None => match self.missing_key {
                MissingKey::Allow => RateLimitDecision::Allow {
                    remaining: self.config.capacity,
                },
                MissingKey::Reject => RateLimitDecision::Deny {
                    retry_after_secs: 1,
                },
            },
        }
    }

    pub fn check_key(&self, key: &str) -> RateLimitDecision {
        self.store.check(key, &self.config, self.clock.now())
    }

    pub fn reset(&self, key: &str) {
        self.store.reset(key);
    }
}

fn make_room(buckets: &mut HashMap<String, Bucket>, now: Instant, max_keys: usize, ttl: Duration) {
    let limit = max_keys.max(1);
    if buckets.len() < limit {
        return;
    }
    if !ttl.is_zero() {
        buckets.retain(|_, bucket| now.saturating_duration_since(bucket.last_seen) < ttl);
    }
    if buckets.len() < limit {
        return;
    }
    let oldest = buckets
        .iter()
        .min_by_key(|(_, bucket)| bucket.last_seen)
        .map(|(key, _)| key.clone());
    if let Some(key) = oldest {
        buckets.remove(&key);
    }
}

fn retry_after_secs(tokens: f64, refill: f64) -> u64 {
    if refill <= 0.0 || !refill.is_finite() {
        return 1;
    }
    let needed = (1.0 - tokens).max(0.0);
    let seconds = (needed / refill).ceil();
    if seconds.is_finite() && seconds >= 1.0 {
        seconds as u64
    } else {
        1
    }
}

impl<F> Middleware for RateLimitMiddleware<F>
where
    F: Fn(&RequestContext) -> Option<String> + Send + Sync + 'static,
{
    fn call(&self, ctx: RequestContext, next: Next) -> BoxFuture {
        match self.check(&ctx) {
            RateLimitDecision::Allow { .. } => next.run(ctx),
            RateLimitDecision::Deny { retry_after_secs } => Box::pin(async move {
                let body =
                    Bytes::from_static(br#"{"error":"rate limit exceeded","code":"rate_limited"}"#);
                let mut response = Response::new(StatusCode::TOO_MANY_REQUESTS, body);
                let _ = response
                    .headers
                    .append_static("content-type", "application/json");
                let _ = response
                    .headers
                    .append_str("retry-after", &retry_after_secs.to_string());
                response
            }),
        }
    }
}
