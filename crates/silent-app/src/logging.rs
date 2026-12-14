use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::context::RequestContext;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};

#[derive(Debug, Clone, Copy)]
pub struct LogEntry<'a> {
    pub request_id: Option<&'a str>,
    pub method: &'a str,
    pub route: &'a str,
    pub status: u16,
    pub latency_us: u64,
    pub bytes_out: u64,
}

pub trait LogSink: Send + Sync + 'static {
    fn log(&self, entry: &LogEntry<'_>);
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NoopSink;

impl NoopSink {
    pub fn new() -> Self {
        Self
    }
}

impl LogSink for NoopSink {
    fn log(&self, _entry: &LogEntry<'_>) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub request_id: Option<String>,
    pub method: String,
    pub route: String,
    pub status: u16,
    pub latency_us: u64,
    pub bytes_out: u64,
}

#[derive(Debug, Clone, Default)]
pub struct CapturingSink {
    entries: Arc<Mutex<Vec<LogRecord>>>,
}

impl CapturingSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> Vec<LogRecord> {
        match self.entries.lock() {
            Ok(entries) => entries.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub fn len(&self) -> usize {
        match self.entries.lock() {
            Ok(entries) => entries.len(),
            Err(poisoned) => poisoned.into_inner().len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        match self.entries.lock() {
            Ok(mut entries) => entries.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
    }
}

impl LogSink for CapturingSink {
    fn log(&self, entry: &LogEntry<'_>) {
        let record = LogRecord {
            request_id: entry.request_id.map(str::to_owned),
            method: entry.method.to_owned(),
            route: entry.route.to_owned(),
            status: entry.status,
            latency_us: entry.latency_us,
            bytes_out: entry.bytes_out,
        };
        match self.entries.lock() {
            Ok(mut entries) => entries.push(record),
            Err(poisoned) => poisoned.into_inner().push(record),
        }
    }
}

#[derive(Clone)]
pub struct AccessLog {
    sink: Arc<dyn LogSink>,
}

impl AccessLog {
    pub fn new<S>(sink: S) -> Self
    where
        S: LogSink,
    {
        Self {
            sink: Arc::new(sink),
        }
    }

    pub fn from_arc(sink: Arc<dyn LogSink>) -> Self {
        Self { sink }
    }
}

impl Middleware for AccessLog {
    fn call(&self, ctx: RequestContext, next: Next) -> BoxFuture {
        let sink = Arc::clone(&self.sink);
        let started = Instant::now();
        let method = ctx.method().as_str().to_owned();
        let route = ctx.route_template().unwrap_or("unmatched").to_owned();
        let request_id = ctx.request_id().map(str::to_owned);
        Box::pin(async move {
            let response = next.run(ctx).await;
            let latency_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
            sink.log(&LogEntry {
                request_id: request_id.as_deref(),
                method: &method,
                route: &route,
                status: response.status.as_u16(),
                latency_us,
                bytes_out: response.body.len() as u64,
            });
            response
        })
    }
}
