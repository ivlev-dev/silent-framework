use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use silent_httpd::Response;

use crate::context::RequestContext;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};

pub const LATENCY_BUCKETS_US: [u64; 10] = [
    100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000,
];

#[derive(Debug, Clone, Default)]
pub struct Metrics {
    inner: Arc<MetricsInner>,
}

#[derive(Debug, Default)]
struct MetricsInner {
    requests_total: AtomicU64,
    in_flight: AtomicU64,
    responses_total: AtomicU64,
    errors_total: AtomicU64,
    bytes_out: AtomicU64,
    latency_sum_us: AtomicU64,
    latency_max_us: AtomicU64,
    latency_count: AtomicU64,
    latency_buckets: [AtomicU64; LATENCY_BUCKETS_US.len()],
    latency_overflow: AtomicU64,
    status_informational: AtomicU64,
    status_success: AtomicU64,
    status_redirection: AtomicU64,
    status_client_error: AtomicU64,
    status_server_error: AtomicU64,
}

pub struct InFlightGuard {
    inner: Arc<MetricsInner>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.inner.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct StatusClassCounts {
    pub informational: u64,
    pub success: u64,
    pub redirection: u64,
    pub client_error: u64,
    pub server_error: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LatencyBucket {
    pub le_us: Option<u64>,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MetricsSnapshot {
    pub requests_total: u64,
    pub in_flight: u64,
    pub responses_total: u64,
    pub errors_total: u64,
    pub bytes_out: u64,
    pub latency_count: u64,
    pub latency_sum_us: u64,
    pub latency_max_us: u64,
    pub status_classes: StatusClassCounts,
    pub buckets: Vec<LatencyBucket>,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn middleware(&self) -> MetricsMiddleware {
        MetricsMiddleware::new(self.clone())
    }

    pub fn requests_total(&self) -> u64 {
        self.inner.requests_total.load(Ordering::Relaxed)
    }

    pub fn in_flight(&self) -> u64 {
        self.inner.in_flight.load(Ordering::Relaxed)
    }

    pub fn responses_total(&self) -> u64 {
        self.inner.responses_total.load(Ordering::Relaxed)
    }

    pub fn errors_total(&self) -> u64 {
        self.inner.errors_total.load(Ordering::Relaxed)
    }

    pub fn bytes_out(&self) -> u64 {
        self.inner.bytes_out.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        let mut buckets = Vec::with_capacity(LATENCY_BUCKETS_US.len() + 1);
        let mut cumulative = 0;
        for (index, upper) in LATENCY_BUCKETS_US.iter().enumerate() {
            cumulative += self.inner.latency_buckets[index].load(Ordering::Relaxed);
            buckets.push(LatencyBucket {
                le_us: Some(*upper),
                count: cumulative,
            });
        }
        let latency_count = self.inner.latency_count.load(Ordering::Relaxed);
        buckets.push(LatencyBucket {
            le_us: None,
            count: latency_count,
        });

        let max_us = self.inner.latency_max_us.load(Ordering::Relaxed);
        let fallback = if max_us > 0 {
            max_us
        } else {
            LATENCY_BUCKETS_US[LATENCY_BUCKETS_US.len() - 1]
        };

        let p50_us = percentile(&buckets, latency_count, 50, fallback);
        let p95_us = percentile(&buckets, latency_count, 95, fallback);
        let p99_us = percentile(&buckets, latency_count, 99, fallback);

        MetricsSnapshot {
            requests_total: self.inner.requests_total.load(Ordering::Relaxed),
            in_flight: self.inner.in_flight.load(Ordering::Relaxed),
            responses_total: self.inner.responses_total.load(Ordering::Relaxed),
            errors_total: self.inner.errors_total.load(Ordering::Relaxed),
            bytes_out: self.inner.bytes_out.load(Ordering::Relaxed),
            latency_count,
            latency_sum_us: self.inner.latency_sum_us.load(Ordering::Relaxed),
            latency_max_us: max_us,
            status_classes: StatusClassCounts {
                informational: self.inner.status_informational.load(Ordering::Relaxed),
                success: self.inner.status_success.load(Ordering::Relaxed),
                redirection: self.inner.status_redirection.load(Ordering::Relaxed),
                client_error: self.inner.status_client_error.load(Ordering::Relaxed),
                server_error: self.inner.status_server_error.load(Ordering::Relaxed),
            },
            buckets,
            p50_us,
            p95_us,
            p99_us,
        }
    }

    fn start_request(&self) -> InFlightGuard {
        self.inner.requests_total.fetch_add(1, Ordering::Relaxed);
        self.inner.in_flight.fetch_add(1, Ordering::Relaxed);
        InFlightGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    fn record(&self, response: &Response, latency_us: u64) {
        self.inner.responses_total.fetch_add(1, Ordering::Relaxed);
        self.inner
            .bytes_out
            .fetch_add(response.body.len() as u64, Ordering::Relaxed);
        self.inner
            .latency_sum_us
            .fetch_add(latency_us, Ordering::Relaxed);
        self.inner.latency_count.fetch_add(1, Ordering::Relaxed);
        self.inner
            .latency_max_us
            .fetch_max(latency_us, Ordering::Relaxed);

        match LATENCY_BUCKETS_US
            .iter()
            .position(|upper| latency_us <= *upper)
        {
            Some(index) => {
                self.inner.latency_buckets[index].fetch_add(1, Ordering::Relaxed);
            }
            None => {
                self.inner.latency_overflow.fetch_add(1, Ordering::Relaxed);
            }
        }

        match response.status.as_u16() / 100 {
            1 => {
                self.inner
                    .status_informational
                    .fetch_add(1, Ordering::Relaxed);
            }
            2 => {
                self.inner.status_success.fetch_add(1, Ordering::Relaxed);
            }
            3 => {
                self.inner
                    .status_redirection
                    .fetch_add(1, Ordering::Relaxed);
            }
            4 => {
                self.inner
                    .status_client_error
                    .fetch_add(1, Ordering::Relaxed);
            }
            5 => {
                self.inner
                    .status_server_error
                    .fetch_add(1, Ordering::Relaxed);
                self.inner.errors_total.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

fn percentile(buckets: &[LatencyBucket], total: u64, percent: u64, fallback: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    let rank = total.saturating_mul(percent).div_ceil(100);
    for bucket in buckets {
        if bucket.count >= rank {
            return bucket.le_us.unwrap_or(fallback);
        }
    }
    fallback
}

#[derive(Debug, Clone)]
pub struct MetricsMiddleware {
    metrics: Metrics,
}

impl MetricsMiddleware {
    pub fn new(metrics: Metrics) -> Self {
        Self { metrics }
    }

    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }
}

impl Middleware for MetricsMiddleware {
    fn call(&self, ctx: RequestContext, next: Next) -> BoxFuture {
        let metrics = self.metrics.clone();
        let started = Instant::now();
        let guard = metrics.start_request();
        Box::pin(async move {
            let response = next.run(ctx).await;
            let latency_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
            metrics.record(&response, latency_us);
            drop(guard);
            response
        })
    }
}
