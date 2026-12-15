use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use serde_json::{json, Value};
use silent_http::StatusCode;
use silent_httpd::Response;

use crate::app::App;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::metrics::{Metrics, MetricsSnapshot};

pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
pub const OTLP_JSON_CONTENT_TYPE: &str = "application/json";
pub const METRICS_CACHE_CONTROL: &str = "no-store";
pub const PROMETHEUS_METRICS_PATH: &str = "/metrics";
pub const OTLP_METRICS_PATH: &str = "/metrics/otlp";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservabilityError {
    Serialization(String),
}

impl fmt::Display for ObservabilityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Serialization(message) => write!(formatter, "serialization error: {message}"),
        }
    }
}

impl std::error::Error for ObservabilityError {}

impl From<serde_json::Error> for ObservabilityError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtlpResource {
    pub service_name: String,
    pub version: String,
    pub attributes: BTreeMap<String, String>,
}

impl Default for OtlpResource {
    fn default() -> Self {
        Self {
            service_name: "silent-app".to_owned(),
            version: crate::VERSION.to_owned(),
            attributes: BTreeMap::new(),
        }
    }
}

impl OtlpResource {
    pub fn new(service_name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
            version: version.into(),
            attributes: BTreeMap::new(),
        }
    }

    pub fn with_attribute(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.attributes.insert(key.into(), value.into());
        self
    }
}

pub fn escape_help(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn escape_label(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn push_help_type(output: &mut String, name: &str, help: &str, kind: &str) {
    let _ = writeln!(output, "# HELP {name} {}", escape_help(help));
    let _ = writeln!(output, "# TYPE {name} {kind}");
}

pub fn render_prometheus(snapshot: &MetricsSnapshot) -> String {
    let mut output = String::new();

    push_help_type(
        &mut output,
        "silent_http_requests_total",
        "Total number of HTTP requests started",
        "counter",
    );
    let _ = writeln!(
        output,
        "silent_http_requests_total {}",
        snapshot.requests_total
    );

    push_help_type(
        &mut output,
        "silent_http_responses_total",
        "Total number of HTTP responses completed",
        "counter",
    );
    let _ = writeln!(
        output,
        "silent_http_responses_total {}",
        snapshot.responses_total
    );

    push_help_type(
        &mut output,
        "silent_http_errors_total",
        "Total number of HTTP 5xx responses",
        "counter",
    );
    let _ = writeln!(output, "silent_http_errors_total {}", snapshot.errors_total);

    push_help_type(
        &mut output,
        "silent_http_bytes_out_total",
        "Total number of response body bytes written",
        "counter",
    );
    let _ = writeln!(output, "silent_http_bytes_out_total {}", snapshot.bytes_out);

    push_help_type(
        &mut output,
        "silent_http_in_flight",
        "Number of HTTP requests currently in flight",
        "gauge",
    );
    let _ = writeln!(output, "silent_http_in_flight {}", snapshot.in_flight);

    push_help_type(
        &mut output,
        "silent_http_request_duration_microseconds",
        "HTTP request duration in microseconds",
        "histogram",
    );
    let mut has_inf = false;
    for bucket in &snapshot.buckets {
        match bucket.le_us {
            Some(upper) => {
                let _ = writeln!(
                    output,
                    "silent_http_request_duration_microseconds_bucket{{le=\"{upper}\"}} {}",
                    bucket.count
                );
            }
            None => {
                has_inf = true;
                let _ = writeln!(
                    output,
                    "silent_http_request_duration_microseconds_bucket{{le=\"+Inf\"}} {}",
                    bucket.count
                );
            }
        }
    }
    if !has_inf {
        let _ = writeln!(
            output,
            "silent_http_request_duration_microseconds_bucket{{le=\"+Inf\"}} {}",
            snapshot.latency_count
        );
    }
    let _ = writeln!(
        output,
        "silent_http_request_duration_microseconds_sum {}",
        snapshot.latency_sum_us
    );
    let _ = writeln!(
        output,
        "silent_http_request_duration_microseconds_count {}",
        snapshot.latency_count
    );

    push_help_type(
        &mut output,
        "silent_http_request_duration_quantile_microseconds",
        "HTTP request duration quantiles in microseconds",
        "gauge",
    );
    let _ = writeln!(
        output,
        "silent_http_request_duration_quantile_microseconds{{quantile=\"0.5\"}} {}",
        snapshot.p50_us
    );
    let _ = writeln!(
        output,
        "silent_http_request_duration_quantile_microseconds{{quantile=\"0.95\"}} {}",
        snapshot.p95_us
    );
    let _ = writeln!(
        output,
        "silent_http_request_duration_quantile_microseconds{{quantile=\"0.99\"}} {}",
        snapshot.p99_us
    );

    push_help_type(
        &mut output,
        "silent_http_status_class_total",
        "Total HTTP responses by status class",
        "counter",
    );
    let classes = [
        ("1xx", snapshot.status_classes.informational),
        ("2xx", snapshot.status_classes.success),
        ("3xx", snapshot.status_classes.redirection),
        ("4xx", snapshot.status_classes.client_error),
        ("5xx", snapshot.status_classes.server_error),
    ];
    for (class, count) in classes {
        let _ = writeln!(
            output,
            "silent_http_status_class_total{{class=\"{}\"}} {count}",
            escape_label(class)
        );
    }

    output
}

fn resource_attributes(resource: &OtlpResource) -> Vec<Value> {
    let mut attributes = Vec::new();
    let mut entries: Vec<(&str, &str)> = vec![
        ("service.name", resource.service_name.as_str()),
        ("service.version", resource.version.as_str()),
    ];
    for (key, value) in &resource.attributes {
        if key == "service.name" || key == "service.version" {
            continue;
        }
        entries.push((key.as_str(), value.as_str()));
    }
    for (key, value) in entries {
        attributes.push(json!({
            "key": key,
            "value": { "stringValue": value }
        }));
    }
    attributes
}

fn sum_metric_with_points(
    name: &str,
    unit: &str,
    description: &str,
    is_monotonic: bool,
    data_points: Vec<Value>,
) -> Value {
    json!({
        "name": name,
        "unit": unit,
        "description": description,
        "sum": {
            "dataPoints": data_points,
            "aggregationTemporality": 2,
            "isMonotonic": is_monotonic
        }
    })
}

pub fn otlp_metrics_value(
    snapshot: &MetricsSnapshot,
    resource: &OtlpResource,
    timestamp_unix_nano: u64,
) -> Value {
    let timestamp = timestamp_unix_nano.to_string();
    let point = |value: u64| {
        json!({
            "asInt": value.to_string(),
            "timeUnixNano": timestamp
        })
    };

    let requests = sum_metric_with_points(
        "silent.http.requests",
        "1",
        "Total number of HTTP requests started",
        true,
        vec![point(snapshot.requests_total)],
    );
    let responses = sum_metric_with_points(
        "silent.http.responses",
        "1",
        "Total number of HTTP responses completed",
        true,
        vec![point(snapshot.responses_total)],
    );
    let errors = sum_metric_with_points(
        "silent.http.errors",
        "1",
        "Total number of HTTP 5xx responses",
        true,
        vec![point(snapshot.errors_total)],
    );
    let bytes_out = sum_metric_with_points(
        "silent.http.bytes_out",
        "By",
        "Total number of response body bytes written",
        true,
        vec![point(snapshot.bytes_out)],
    );
    let in_flight = json!({
        "name": "silent.http.in_flight",
        "unit": "1",
        "description": "Number of HTTP requests currently in flight",
        "gauge": {
            "dataPoints": [{
                "asInt": snapshot.in_flight.to_string(),
                "timeUnixNano": timestamp
            }]
        }
    });

    let mut explicit_bounds = Vec::new();
    let mut bucket_counts = Vec::new();
    let mut previous = 0_u64;
    let mut inf_total = snapshot.latency_count;
    for bucket in &snapshot.buckets {
        match bucket.le_us {
            Some(bound) => {
                explicit_bounds.push(bound);
                let diff = bucket.count.saturating_sub(previous);
                bucket_counts.push(diff.to_string());
                previous = bucket.count;
            }
            None => {
                inf_total = bucket.count;
            }
        }
    }
    bucket_counts.push(inf_total.saturating_sub(previous).to_string());
    let latency_sum = snapshot.latency_sum_us as f64;
    let mut duration_point = json!({
        "timeUnixNano": timestamp,
        "count": snapshot.latency_count.to_string(),
        "sum": latency_sum,
        "bucketCounts": bucket_counts,
        "explicitBounds": explicit_bounds
    });
    if snapshot.latency_count > 0 {
        if let Some(object) = duration_point.as_object_mut() {
            object.insert("max".to_owned(), json!(snapshot.latency_max_us));
            object.insert("min".to_owned(), json!(0));
        }
    }
    let duration = json!({
        "name": "silent.http.request_duration",
        "unit": "us",
        "description": "HTTP request duration in microseconds",
        "histogram": {
            "dataPoints": [duration_point],
            "aggregationTemporality": 2
        }
    });

    let classes = [
        ("1xx", snapshot.status_classes.informational),
        ("2xx", snapshot.status_classes.success),
        ("3xx", snapshot.status_classes.redirection),
        ("4xx", snapshot.status_classes.client_error),
        ("5xx", snapshot.status_classes.server_error),
    ];
    let status_points: Vec<Value> = classes
        .into_iter()
        .map(|(class, count)| {
            json!({
                "asInt": count.to_string(),
                "timeUnixNano": timestamp,
                "attributes": [{
                    "key": "class",
                    "value": { "stringValue": class }
                }]
            })
        })
        .collect();
    let status_class = sum_metric_with_points(
        "silent.http.status_class",
        "1",
        "Total HTTP responses by status class",
        true,
        status_points,
    );

    json!({
        "resourceMetrics": [{
            "resource": {
                "attributes": resource_attributes(resource)
            },
            "scopeMetrics": [{
                "scope": {
                    "name": "silent-app",
                    "version": crate::VERSION
                },
                "metrics": [
                    requests,
                    responses,
                    errors,
                    bytes_out,
                    in_flight,
                    duration,
                    status_class
                ]
            }]
        }]
    })
}

pub fn render_otlp_metrics_json(
    snapshot: &MetricsSnapshot,
    resource: &OtlpResource,
    timestamp_unix_nano: u64,
) -> Result<String, ObservabilityError> {
    let value = otlp_metrics_value(snapshot, resource, timestamp_unix_nano);
    serde_json::to_string(&value).map_err(ObservabilityError::from)
}

impl Metrics {
    pub fn render_prometheus(&self) -> String {
        render_prometheus(&self.snapshot())
    }

    pub fn otlp_json(
        &self,
        resource: &OtlpResource,
        timestamp_unix_nano: u64,
    ) -> Result<String, ObservabilityError> {
        render_otlp_metrics_json(&self.snapshot(), resource, timestamp_unix_nano)
    }
}

impl MetricsSnapshot {
    pub fn prometheus(&self) -> String {
        render_prometheus(self)
    }

    pub fn otlp_json(
        &self,
        resource: &OtlpResource,
        timestamp_unix_nano: u64,
    ) -> Result<String, ObservabilityError> {
        render_otlp_metrics_json(self, resource, timestamp_unix_nano)
    }
}

fn now_unix_nano() -> u64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

fn metrics_response(status: StatusCode, content_type: &str, body: String) -> Response {
    Response::new(status, Bytes::from(body))
        .header("content-type", content_type)
        .header("cache-control", METRICS_CACHE_CONTROL)
}

fn registered_metrics(ctx: &RequestContext) -> Result<Metrics, AppError> {
    ctx.state_opt::<Metrics>()
        .map(|metrics| (*metrics).clone())
        .ok_or_else(|| AppError::internal("metrics are not registered in application state"))
}

fn prometheus_response(ctx: &RequestContext) -> Result<Response, AppError> {
    let metrics = registered_metrics(ctx)?;
    Ok(metrics_response(
        StatusCode::OK,
        PROMETHEUS_CONTENT_TYPE,
        metrics.render_prometheus(),
    ))
}

fn otlp_response(ctx: &RequestContext, resource: &OtlpResource) -> Result<Response, AppError> {
    let metrics = registered_metrics(ctx)?;
    let body = metrics
        .otlp_json(resource, now_unix_nano())
        .map_err(|error| AppError::internal(error.to_string()))?;
    Ok(metrics_response(
        StatusCode::OK,
        OTLP_JSON_CONTENT_TYPE,
        body,
    ))
}

impl App {
    pub fn metrics_prometheus(self, path: &str) -> Self {
        self.get(path, |ctx: RequestContext| async move {
            prometheus_response(&ctx)
        })
    }

    pub fn metrics_otlp(self, path: &str) -> Self {
        self.metrics_otlp_with_resource(path, OtlpResource::default())
    }

    pub fn metrics_otlp_with_resource(self, path: &str, resource: OtlpResource) -> Self {
        self.get(path, move |ctx: RequestContext| {
            let resource = resource.clone();
            async move { otlp_response(&ctx, &resource) }
        })
    }

    pub fn metrics_endpoints(self) -> Self {
        self.metrics_prometheus(PROMETHEUS_METRICS_PATH)
            .metrics_otlp(OTLP_METRICS_PATH)
    }
}
