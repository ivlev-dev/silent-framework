mod support;

use std::collections::BTreeMap;

use serde_json::Value;
use silent_app::{
    otlp_metrics_value, render_otlp_metrics_json, render_prometheus, App, AppError, LatencyBucket,
    Metrics, MetricsSnapshot, ObservabilityError, OtlpResource, Service, StatusClassCounts,
    LATENCY_BUCKETS_US, PROMETHEUS_CONTENT_TYPE,
};
use support::{block_on, request};

fn sample_snapshot() -> MetricsSnapshot {
    MetricsSnapshot {
        requests_total: 7,
        in_flight: 2,
        responses_total: 6,
        errors_total: 1,
        bytes_out: 512,
        latency_count: 6,
        latency_sum_us: 12_345,
        latency_max_us: 9_000,
        status_classes: StatusClassCounts {
            informational: 0,
            success: 3,
            redirection: 1,
            client_error: 1,
            server_error: 1,
        },
        buckets: vec![
            LatencyBucket {
                le_us: Some(100),
                count: 1,
            },
            LatencyBucket {
                le_us: Some(250),
                count: 2,
            },
            LatencyBucket {
                le_us: Some(500),
                count: 2,
            },
            LatencyBucket {
                le_us: Some(1_000),
                count: 3,
            },
            LatencyBucket {
                le_us: Some(2_500),
                count: 4,
            },
            LatencyBucket {
                le_us: Some(5_000),
                count: 5,
            },
            LatencyBucket {
                le_us: Some(10_000),
                count: 5,
            },
            LatencyBucket {
                le_us: Some(25_000),
                count: 6,
            },
            LatencyBucket {
                le_us: Some(50_000),
                count: 6,
            },
            LatencyBucket {
                le_us: Some(100_000),
                count: 6,
            },
            LatencyBucket {
                le_us: None,
                count: 6,
            },
        ],
        p50_us: 1_000,
        p95_us: 25_000,
        p99_us: 25_000,
    }
}

fn run_requests(metrics: &Metrics) {
    let app = App::new()
        .with_metrics_instance(metrics.clone())
        .get("/ok", |_ctx| async { "hello" })
        .get("/fail", |_ctx| async {
            Err::<String, _>(AppError::internal("boom"))
        });
    assert_eq!(
        block_on(app.call(request(silent_app::Method::Get, "/ok"))).status,
        silent_app::StatusCode::OK
    );
    assert_eq!(
        block_on(app.call(request(silent_app::Method::Get, "/fail"))).status,
        silent_app::StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        block_on(app.call(request(silent_app::Method::Get, "/missing"))).status,
        silent_app::StatusCode::NOT_FOUND
    );
}

fn metric_lines(body: &str) -> Vec<&str> {
    body.lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .collect()
}

fn value_of<'a>(lines: &[&'a str], prefix: &str) -> &'a str {
    let line = lines
        .iter()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing metric line with prefix {prefix}"));
    line.rsplit(' ').next().expect("value")
}

#[test]
fn prometheus_renders_counters_gauge_histogram_and_status_classes() {
    let metrics = Metrics::new();
    run_requests(&metrics);
    let snapshot = metrics.snapshot();
    let body = render_prometheus(&snapshot);

    assert!(body.ends_with('\n'));
    assert_eq!(body, metrics.render_prometheus());
    assert_eq!(body, snapshot.prometheus());
    assert_eq!(
        PROMETHEUS_CONTENT_TYPE,
        "text/plain; version=0.0.4; charset=utf-8"
    );

    for name in [
        "silent_http_requests_total",
        "silent_http_responses_total",
        "silent_http_errors_total",
        "silent_http_bytes_out_total",
        "silent_http_in_flight",
        "silent_http_request_duration_microseconds",
        "silent_http_request_duration_quantile_microseconds",
        "silent_http_status_class_total",
    ] {
        assert!(
            body.contains(&format!("# HELP {name} ")),
            "missing HELP for {name}"
        );
        assert!(
            body.contains(&format!("# TYPE {name} ")),
            "missing TYPE for {name}"
        );
    }
    assert!(body.contains("# TYPE silent_http_requests_total counter\n"));
    assert!(body.contains("# TYPE silent_http_in_flight gauge\n"));
    assert!(body.contains("# TYPE silent_http_request_duration_microseconds histogram\n"));
    assert!(body.contains("# TYPE silent_http_request_duration_quantile_microseconds gauge\n"));

    let lines = metric_lines(&body);
    assert_eq!(
        value_of(&lines, "silent_http_requests_total "),
        snapshot.requests_total.to_string()
    );
    assert_eq!(
        value_of(&lines, "silent_http_responses_total "),
        snapshot.responses_total.to_string()
    );
    assert_eq!(
        value_of(&lines, "silent_http_errors_total "),
        snapshot.errors_total.to_string()
    );
    assert_eq!(
        value_of(&lines, "silent_http_bytes_out_total "),
        snapshot.bytes_out.to_string()
    );
    assert_eq!(
        value_of(&lines, "silent_http_in_flight "),
        snapshot.in_flight.to_string()
    );
    assert_eq!(
        value_of(&lines, "silent_http_request_duration_microseconds_sum "),
        snapshot.latency_sum_us.to_string()
    );
    assert_eq!(
        value_of(&lines, "silent_http_request_duration_microseconds_count "),
        snapshot.latency_count.to_string()
    );

    assert_eq!(
        value_of(&lines, "silent_http_status_class_total{class=\"2xx\"} "),
        "1"
    );
    assert_eq!(
        value_of(&lines, "silent_http_status_class_total{class=\"4xx\"} "),
        "1"
    );
    assert_eq!(
        value_of(&lines, "silent_http_status_class_total{class=\"5xx\"} "),
        "1"
    );
    assert_eq!(
        value_of(&lines, "silent_http_status_class_total{class=\"1xx\"} "),
        "0"
    );
    assert_eq!(
        value_of(&lines, "silent_http_status_class_total{class=\"3xx\"} "),
        "0"
    );

    for (index, upper) in LATENCY_BUCKETS_US.iter().enumerate() {
        let prefix = format!("silent_http_request_duration_microseconds_bucket{{le=\"{upper}\"}} ");
        assert_eq!(
            value_of(&lines, &prefix),
            snapshot.buckets[index].count.to_string()
        );
    }
    assert_eq!(
        value_of(
            &lines,
            "silent_http_request_duration_microseconds_bucket{le=\"+Inf\"} "
        ),
        snapshot.latency_count.to_string()
    );
    assert_eq!(
        value_of(
            &lines,
            "silent_http_request_duration_quantile_microseconds{quantile=\"0.5\"} "
        ),
        snapshot.p50_us.to_string()
    );
    assert_eq!(
        value_of(
            &lines,
            "silent_http_request_duration_quantile_microseconds{quantile=\"0.95\"} "
        ),
        snapshot.p95_us.to_string()
    );
    assert_eq!(
        value_of(
            &lines,
            "silent_http_request_duration_quantile_microseconds{quantile=\"0.99\"} "
        ),
        snapshot.p99_us.to_string()
    );

    let bucket_positions: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("silent_http_request_duration_microseconds_bucket"))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(bucket_positions.len(), LATENCY_BUCKETS_US.len() + 1);
    for pair in bucket_positions.windows(2) {
        assert!(pair[0] < pair[1]);
    }

    assert!(!body.contains("NaN"));
    assert!(!body.contains("inf\n") || body.contains("le=\"+Inf\""));

    for line in lines {
        let (series, value) = line.rsplit_once(' ').expect("series value");
        assert!(!series.is_empty());
        assert!(
            value.parse::<f64>().is_ok() || value == "+Inf",
            "invalid value in line: {line}"
        );
    }
}

#[test]
fn prometheus_empty_and_manual_snapshot_are_deterministic() {
    let empty = Metrics::new().snapshot();
    let body = render_prometheus(&empty);
    assert!(body.ends_with('\n'));
    assert!(body.contains("silent_http_requests_total 0\n"));
    assert!(body.contains("silent_http_in_flight 0\n"));
    assert!(body.contains("silent_http_request_duration_microseconds_bucket{le=\"+Inf\"} 0\n"));
    assert!(body.contains("silent_http_request_duration_microseconds_count 0\n"));
    assert_eq!(body, render_prometheus(&empty));

    let no_buckets = MetricsSnapshot {
        requests_total: 0,
        in_flight: 0,
        responses_total: 0,
        errors_total: 0,
        bytes_out: 0,
        latency_count: 4,
        latency_sum_us: 0,
        latency_max_us: 0,
        status_classes: StatusClassCounts::default(),
        buckets: Vec::new(),
        p50_us: 0,
        p95_us: 0,
        p99_us: 0,
    };
    let rendered = render_prometheus(&no_buckets);
    assert!(rendered.contains("silent_http_request_duration_microseconds_bucket{le=\"+Inf\"} 4\n"));
    assert!(rendered.contains("silent_http_request_duration_microseconds_count 4\n"));

    let manual = sample_snapshot();
    let first = render_prometheus(&manual);
    let second = render_prometheus(&manual);
    assert_eq!(first, second);
    assert!(first.contains("silent_http_in_flight 2\n"));
    assert!(first.contains("silent_http_status_class_total{class=\"3xx\"} 1\n"));
}

#[test]
fn prometheus_escapes_help_and_labels() {
    assert_eq!(silent_app::escape_help("a\\b\nc"), "a\\\\b\\nc");
    assert_eq!(silent_app::escape_help("plain"), "plain");
    let escaped = silent_app::escape_help("multi\nline\\help");
    assert!(!escaped.contains('\n'));
    assert!(escaped.contains("\\n"));
    assert!(escaped.contains("\\\\"));
}

#[test]
fn otlp_metrics_json_contains_resource_scope_and_metric_types() {
    let snapshot = sample_snapshot();
    let resource = OtlpResource::default()
        .with_attribute("deployment.environment", "test")
        .with_attribute("service.name", "ignored");
    assert_eq!(resource.service_name, "silent-app");
    assert_eq!(resource.version, silent_app::VERSION);
    let timestamp = 1_700_000_000_000_000_000_u64;
    let body = render_otlp_metrics_json(&snapshot, &resource, timestamp).expect("otlp json");
    let value: Value = serde_json::from_str(&body).expect("json");

    let resource_metrics = value["resourceMetrics"]
        .as_array()
        .expect("resourceMetrics");
    assert_eq!(resource_metrics.len(), 1);
    let attributes = resource_metrics[0]["resource"]["attributes"]
        .as_array()
        .expect("attributes");
    assert_eq!(attributes[0]["key"], "service.name");
    assert_eq!(attributes[0]["value"]["stringValue"], "silent-app");
    assert_eq!(attributes[1]["key"], "service.version");
    assert_eq!(attributes[1]["value"]["stringValue"], silent_app::VERSION);
    assert_eq!(attributes[2]["key"], "deployment.environment");
    assert_eq!(attributes[2]["value"]["stringValue"], "test");
    assert_eq!(
        attributes
            .iter()
            .filter(|attr| attr["key"] == "service.name")
            .count(),
        1
    );

    let scope_metrics = resource_metrics[0]["scopeMetrics"]
        .as_array()
        .expect("scopeMetrics");
    assert_eq!(scope_metrics.len(), 1);
    assert_eq!(scope_metrics[0]["scope"]["name"], "silent-app");
    assert_eq!(scope_metrics[0]["scope"]["version"], silent_app::VERSION);

    let metrics = scope_metrics[0]["metrics"].as_array().expect("metrics");
    let by_name = |name: &str| -> &Value {
        metrics
            .iter()
            .find(|metric| metric["name"] == name)
            .unwrap_or_else(|| panic!("missing metric {name}"))
    };

    let requests = by_name("silent.http.requests");
    assert_eq!(requests["unit"], "1");
    assert_eq!(requests["sum"]["aggregationTemporality"], 2);
    assert_eq!(requests["sum"]["isMonotonic"], true);
    let point = &requests["sum"]["dataPoints"][0];
    assert_eq!(point["asInt"], "7");
    assert_eq!(point["timeUnixNano"], timestamp.to_string());

    let responses = by_name("silent.http.responses");
    assert_eq!(responses["sum"]["dataPoints"][0]["asInt"], "6");
    let errors = by_name("silent.http.errors");
    assert_eq!(errors["sum"]["dataPoints"][0]["asInt"], "1");
    let bytes_out = by_name("silent.http.bytes_out");
    assert_eq!(bytes_out["sum"]["dataPoints"][0]["asInt"], "512");

    let in_flight = by_name("silent.http.in_flight");
    assert_eq!(in_flight["unit"], "1");
    assert_eq!(in_flight["gauge"]["dataPoints"][0]["asInt"], "2");
    assert_eq!(
        in_flight["gauge"]["dataPoints"][0]["timeUnixNano"],
        timestamp.to_string()
    );
    assert!(in_flight.get("sum").is_none());

    let duration = by_name("silent.http.request_duration");
    assert_eq!(duration["unit"], "us");
    let histogram = &duration["histogram"];
    assert_eq!(histogram["aggregationTemporality"], 2);
    let histogram_point = &histogram["dataPoints"][0];
    assert_eq!(histogram_point["count"], "6");
    assert_eq!(histogram_point["sum"], 12_345.0);
    assert_eq!(histogram_point["timeUnixNano"], timestamp.to_string());
    assert_eq!(
        histogram_point["explicitBounds"],
        serde_json::json!(LATENCY_BUCKETS_US)
    );
    let bucket_counts: Vec<u64> = histogram_point["bucketCounts"]
        .as_array()
        .expect("bucketCounts")
        .iter()
        .map(|value| {
            value
                .as_str()
                .expect("bucket count string")
                .parse::<u64>()
                .expect("bucket count")
        })
        .collect();
    assert_eq!(bucket_counts.len(), LATENCY_BUCKETS_US.len() + 1);
    assert_eq!(bucket_counts.iter().sum::<u64>(), 6);
    assert_eq!(&bucket_counts[..10], &[1, 1, 0, 1, 1, 1, 0, 1, 0, 0]);
    assert_eq!(bucket_counts[10], 0);

    let status_class = by_name("silent.http.status_class");
    let status_points = status_class["sum"]["dataPoints"]
        .as_array()
        .expect("status points");
    assert_eq!(status_points.len(), 5);
    let classes: Vec<&str> = status_points
        .iter()
        .map(|point| {
            point["attributes"][0]["value"]["stringValue"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(classes, vec!["1xx", "2xx", "3xx", "4xx", "5xx"]);
    let counts: Vec<&str> = status_points
        .iter()
        .map(|point| point["asInt"].as_str().unwrap())
        .collect();
    assert_eq!(counts, vec!["0", "3", "1", "1", "1"]);

    assert_eq!(
        body,
        render_otlp_metrics_json(&snapshot, &resource, timestamp).expect("repeat")
    );
    assert_eq!(
        body,
        snapshot
            .otlp_json(&resource, timestamp)
            .expect("snapshot method")
    );
}

#[test]
fn otlp_integration_counts_real_requests_and_overflow_bucket() {
    let metrics = Metrics::new();
    run_requests(&metrics);
    let snapshot = metrics.snapshot();
    let body = metrics
        .otlp_json(&OtlpResource::new("custom-service", "1.2.3"), 42)
        .expect("otlp");
    let value: Value = serde_json::from_str(&body).expect("json");
    let resource_metrics = &value["resourceMetrics"][0];
    assert_eq!(
        resource_metrics["resource"]["attributes"][0]["value"]["stringValue"],
        "custom-service"
    );
    assert_eq!(
        resource_metrics["resource"]["attributes"][1]["value"]["stringValue"],
        "1.2.3"
    );
    let metrics_json = resource_metrics["scopeMetrics"][0]["metrics"]
        .as_array()
        .expect("metrics");
    let requests = metrics_json
        .iter()
        .find(|metric| metric["name"] == "silent.http.requests")
        .expect("requests");
    assert_eq!(requests["sum"]["dataPoints"][0]["asInt"], "3");
    assert_eq!(requests["sum"]["dataPoints"][0]["timeUnixNano"], "42");

    let duration = metrics_json
        .iter()
        .find(|metric| metric["name"] == "silent.http.request_duration")
        .expect("duration");
    let point = &duration["histogram"]["dataPoints"][0];
    assert_eq!(point["count"], snapshot.latency_count.to_string());
    assert_eq!(point["sum"], snapshot.latency_sum_us as f64);
    let bucket_counts = point["bucketCounts"].as_array().expect("bucketCounts");
    let total: u64 = bucket_counts
        .iter()
        .map(|value| value.as_str().unwrap().parse::<u64>().unwrap())
        .sum();
    assert_eq!(total, snapshot.latency_count);

    let direct = otlp_metrics_value(&snapshot, &OtlpResource::new("custom-service", "1.2.3"), 42);
    assert_eq!(direct, value);
}

#[test]
fn otlp_empty_snapshot_is_valid_and_deterministic() {
    let snapshot = Metrics::new().snapshot();
    let resource = OtlpResource::default();
    let first = render_otlp_metrics_json(&snapshot, &resource, 0).expect("otlp");
    let second = render_otlp_metrics_json(&snapshot, &resource, 0).expect("otlp");
    assert_eq!(first, second);
    let value: Value = serde_json::from_str(&first).expect("json");
    let metrics = value["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
        .as_array()
        .expect("metrics");
    assert_eq!(metrics.len(), 7);
    let duration = metrics
        .iter()
        .find(|metric| metric["name"] == "silent.http.request_duration")
        .expect("duration");
    let point = &duration["histogram"]["dataPoints"][0];
    assert_eq!(point["count"], "0");
    assert_eq!(point["sum"], 0.0);
    assert!(point.get("max").is_none());
    let bucket_counts = point["bucketCounts"].as_array().expect("bucketCounts");
    assert_eq!(bucket_counts.len(), LATENCY_BUCKETS_US.len() + 1);
    assert!(bucket_counts
        .iter()
        .all(|value| value.as_str() == Some("0")));
}

#[test]
fn otlp_resource_defaults_and_attributes_are_stable() {
    let resource = OtlpResource::default();
    assert_eq!(resource.service_name, "silent-app");
    assert_eq!(resource.version, silent_app::VERSION);
    assert!(resource.attributes.is_empty());

    let mut attributes = BTreeMap::new();
    attributes.insert("z".to_owned(), "last".to_owned());
    attributes.insert("a".to_owned(), "first".to_owned());
    let custom = OtlpResource {
        service_name: "svc".to_owned(),
        version: "9".to_owned(),
        attributes,
    };
    let snapshot = sample_snapshot();
    let value = otlp_metrics_value(&snapshot, &custom, 7);
    let attributes = value["resourceMetrics"][0]["resource"]["attributes"]
        .as_array()
        .expect("attributes");
    let keys: Vec<&str> = attributes
        .iter()
        .map(|attr| attr["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, vec!["service.name", "service.version", "a", "z"]);
}

#[test]
fn observability_error_displays_serialization_failure() {
    let error = ObservabilityError::Serialization("broken pipe".to_owned());
    assert_eq!(error.to_string(), "serialization error: broken pipe");
    let as_error: &dyn std::error::Error = &error;
    assert_eq!(as_error.to_string(), "serialization error: broken pipe");
    let converted: ObservabilityError = serde_json::from_str::<Value>("{")
        .expect_err("invalid json")
        .into();
    assert!(matches!(converted, ObservabilityError::Serialization(_)));
}
