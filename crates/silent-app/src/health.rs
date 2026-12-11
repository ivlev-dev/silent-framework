use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::Serialize;
use silent_http::StatusCode;
use silent_httpd::Response;

use crate::app::App;
use crate::context::RequestContext;
use crate::metrics::{Metrics, MetricsSnapshot};

type CheckFn = dyn Fn() -> Result<(), String> + Send + Sync + 'static;

#[derive(Clone)]
struct HealthCheck {
    name: Arc<str>,
    check: Arc<CheckFn>,
}

#[derive(Clone)]
pub struct Health {
    started: Instant,
    checks: Vec<HealthCheck>,
}

impl Default for Health {
    fn default() -> Self {
        Self::new()
    }
}

impl Health {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            checks: Vec::new(),
        }
    }

    pub fn with_check<F>(mut self, name: impl Into<String>, check: F) -> Self
    where
        F: Fn() -> Result<(), String> + Send + Sync + 'static,
    {
        self.checks.push(HealthCheck {
            name: Arc::from(name.into()),
            check: Arc::new(check),
        });
        self
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn respond(&self, ctx: &RequestContext) -> Response {
        let uptime_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let verbose = ctx
            .query_map()
            .get("verbose")
            .is_some_and(|value| matches!(value.as_str(), "1" | "true"));

        let metrics = if verbose {
            ctx.state_opt::<Metrics>().map(|metrics| metrics.snapshot())
        } else {
            None
        };

        let mut problems = Vec::new();
        for check in &self.checks {
            if let Err(error) = (check.check)() {
                problems.push(HealthProblem {
                    name: check.name.to_string(),
                    error,
                });
            }
        }

        let healthy = problems.is_empty();
        let body = HealthBody {
            status: if healthy { "ok" } else { "unavailable" },
            version: crate::VERSION,
            uptime_ms,
            metrics,
            problems,
        };
        json_response(
            if healthy {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            },
            &body,
        )
    }
}

#[derive(Serialize)]
struct HealthBody {
    status: &'static str,
    version: &'static str,
    uptime_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    metrics: Option<MetricsSnapshot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    problems: Vec<HealthProblem>,
}

#[derive(Serialize)]
struct HealthProblem {
    name: String,
    error: String,
}

fn json_response<T>(status: StatusCode, value: &T) -> Response
where
    T: Serialize,
{
    match serde_json::to_vec(value) {
        Ok(body) => {
            Response::new(status, Bytes::from(body)).header("content-type", "application/json")
        }
        Err(_) => Response::text("health check failed").status(status),
    }
}

impl App {
    pub fn health(self, path: &str) -> Self {
        self.health_with(path, Health::new())
    }

    pub fn health_with(self, path: &str, health: Health) -> Self {
        self.get(path, move |ctx: RequestContext| {
            let health = health.clone();
            async move { health.respond(&ctx) }
        })
    }
}
