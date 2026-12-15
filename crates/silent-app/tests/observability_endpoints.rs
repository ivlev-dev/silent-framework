mod support;

use serde_json::Value;
use silent_app::{
    App, Method, Metrics, OtlpResource, Service, StatusCode, PROMETHEUS_CONTENT_TYPE,
};
use support::{block_on, body_text, header, request};

fn metric_value(body: &str, prefix: &str) -> u64 {
    let line = body
        .lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing metric line with prefix {prefix}"));
    line.rsplit(' ')
        .next()
        .expect("value")
        .parse::<u64>()
        .expect("unsigned value")
}

fn otlp_metrics(value: &Value) -> Vec<String> {
    value["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .map(|metric| metric["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn find_metric<'a>(value: &'a Value, name: &str) -> &'a Value {
    value["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .find(|metric| metric["name"] == name)
        .unwrap_or_else(|| panic!("missing metric {name}"))
}

fn timestamp_of(point: &Value) -> u64 {
    let value = &point["timeUnixNano"];
    match value.as_str() {
        Some(raw) => raw.parse::<u64>().expect("nanosecond timestamp"),
        None => value.as_u64().expect("nanosecond timestamp"),
    }
}

fn app_with_metrics(metrics: &Metrics) -> App {
    App::new()
        .with_metrics_instance(metrics.clone())
        .get("/ok", |_ctx| async { "hello" })
        .get("/fail", |_ctx| async {
            Err::<String, _>(silent_app::AppError::internal("boom"))
        })
}

#[test]
fn prometheus_endpoint_serves_snapshot_with_headers() {
    let metrics = Metrics::new();
    let app = app_with_metrics(&metrics).metrics_prometheus("/metrics");

    for _ in 0..2 {
        let response = block_on(app.call(request(Method::Get, "/ok")));
        assert_eq!(response.status, StatusCode::OK);
    }
    let response = block_on(app.call(request(Method::Get, "/fail")));
    assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);

    let response = block_on(app.call(request(Method::Get, "/metrics")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some(PROMETHEUS_CONTENT_TYPE)
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("no-store")
    );

    let body = body_text(&response);
    let snapshot = metrics.snapshot();
    assert!(body.contains("# TYPE silent_http_requests_total counter\n"));
    assert_eq!(
        metric_value(&body, "silent_http_requests_total "),
        snapshot.requests_total
    );
    assert_eq!(snapshot.requests_total, 4);
    assert_eq!(metric_value(&body, "silent_http_in_flight "), 1);
    assert_eq!(metric_value(&body, "silent_http_responses_total "), 3);
    assert_eq!(metric_value(&body, "silent_http_errors_total "), 1);
    assert_eq!(
        metric_value(&body, "silent_http_status_class_total{class=\"2xx\"} "),
        2
    );
    assert_eq!(
        metric_value(&body, "silent_http_status_class_total{class=\"5xx\"} "),
        1
    );
    assert_eq!(
        metric_value(&body, "silent_http_request_duration_microseconds_count "),
        3
    );
    assert!(metric_value(&body, "silent_http_bytes_out_total ") >= 10);
    assert_eq!(
        metric_value(&body, "silent_http_status_class_total{class=\"4xx\"} "),
        0
    );
}

#[test]
fn prometheus_endpoint_reflects_latest_values() {
    let metrics = Metrics::new();
    let app = app_with_metrics(&metrics).metrics_prometheus("/metrics");

    let first = body_text(&block_on(app.call(request(Method::Get, "/metrics"))));
    let first_requests = metric_value(&first, "silent_http_requests_total ");
    let first_responses = metric_value(&first, "silent_http_responses_total ");
    let first_bytes = metric_value(&first, "silent_http_bytes_out_total ");
    assert_eq!(first_requests, 1);
    assert_eq!(first_responses, 0);
    assert_eq!(metric_value(&first, "silent_http_in_flight "), 1);
    assert_eq!(
        metric_value(&first, "silent_http_status_class_total{class=\"2xx\"} "),
        0
    );

    block_on(app.call(request(Method::Get, "/ok")));
    block_on(app.call(request(Method::Get, "/ok")));

    let second = body_text(&block_on(app.call(request(Method::Get, "/metrics"))));
    assert_eq!(
        metric_value(&second, "silent_http_requests_total "),
        first_requests + 3
    );
    assert_eq!(
        metric_value(&second, "silent_http_responses_total "),
        first_responses + 3
    );
    assert_eq!(
        metric_value(&second, "silent_http_status_class_total{class=\"2xx\"} "),
        3
    );
    assert!(metric_value(&second, "silent_http_bytes_out_total ") > first_bytes);
}

#[test]
fn otlp_endpoint_serves_json_snapshot() {
    let metrics = Metrics::new();
    let app = app_with_metrics(&metrics).metrics_otlp("/metrics/otlp");

    block_on(app.call(request(Method::Get, "/ok")));

    let response = block_on(app.call(request(Method::Get, "/metrics/otlp")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(
        header(&response, "cache-control").as_deref(),
        Some("no-store")
    );

    let body = body_text(&response);
    let value: Value = serde_json::from_str(&body).expect("otlp json");
    assert_eq!(
        otlp_metrics(&value),
        vec![
            "silent.http.requests",
            "silent.http.responses",
            "silent.http.errors",
            "silent.http.bytes_out",
            "silent.http.in_flight",
            "silent.http.request_duration",
            "silent.http.status_class",
        ]
    );

    let attributes = value["resourceMetrics"][0]["resource"]["attributes"]
        .as_array()
        .expect("resource attributes");
    assert_eq!(attributes[0]["key"], "service.name");
    assert_eq!(attributes[0]["value"]["stringValue"], "silent-app");
    assert_eq!(attributes[1]["key"], "service.version");
    assert_eq!(attributes[1]["value"]["stringValue"], silent_app::VERSION);

    let scope = &value["resourceMetrics"][0]["scopeMetrics"][0]["scope"];
    assert_eq!(scope["name"], "silent-app");
    assert_eq!(scope["version"], silent_app::VERSION);

    let requests = find_metric(&value, "silent.http.requests");
    assert_eq!(requests["sum"]["isMonotonic"], true);
    let point = &requests["sum"]["dataPoints"][0];
    assert_eq!(point["asInt"], "2");
    let timestamp = timestamp_of(point);
    assert!(timestamp > 0, "expected unix timestamp in nanoseconds");
    assert_eq!(
        timestamp_of(&find_metric(&value, "silent.http.in_flight")["gauge"]["dataPoints"][0]),
        timestamp
    );

    assert_eq!(
        find_metric(&value, "silent.http.responses")["sum"]["dataPoints"][0]["asInt"],
        "1"
    );
    assert_eq!(
        find_metric(&value, "silent.http.in_flight")["gauge"]["dataPoints"][0]["asInt"],
        "1"
    );
    let duration = find_metric(&value, "silent.http.request_duration");
    let histogram_point = &duration["histogram"]["dataPoints"][0];
    assert_eq!(histogram_point["count"], "1");
    assert!(duration["histogram"]["aggregationTemporality"] == 2);
    let status_points = find_metric(&value, "silent.http.status_class")["sum"]["dataPoints"]
        .as_array()
        .expect("status points");
    assert_eq!(status_points.len(), 5);
    let success = status_points
        .iter()
        .find(|point| point["attributes"][0]["value"]["stringValue"] == "2xx")
        .expect("2xx point");
    assert_eq!(success["asInt"], "1");
}

#[test]
fn otlp_endpoint_with_custom_resource() {
    let metrics = Metrics::new();
    let resource =
        OtlpResource::new("checkout", "2.1.0").with_attribute("deployment.environment", "staging");
    let app =
        app_with_metrics(&metrics).metrics_otlp_with_resource("/metrics/otlp", resource.clone());

    let response = block_on(app.call(request(Method::Get, "/metrics/otlp")));
    assert_eq!(response.status, StatusCode::OK);
    let value: Value = serde_json::from_str(&body_text(&response)).expect("otlp json");
    let attributes = value["resourceMetrics"][0]["resource"]["attributes"]
        .as_array()
        .expect("resource attributes");
    assert_eq!(attributes[0]["value"]["stringValue"], "checkout");
    assert_eq!(attributes[1]["value"]["stringValue"], "2.1.0");
    assert_eq!(attributes[2]["key"], "deployment.environment");
    assert_eq!(attributes[2]["value"]["stringValue"], "staging");
    assert_eq!(otlp_metrics(&value).len(), 7);
}

#[test]
fn endpoints_report_internal_error_without_metrics_state() {
    let app = App::new().metrics_endpoints();

    let prometheus = block_on(app.call(request(Method::Get, "/metrics")));
    assert_eq!(prometheus.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        header(&prometheus, "content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(header(&prometheus, "cache-control").as_deref(), None);
    let value: Value = serde_json::from_str(&body_text(&prometheus)).expect("error json");
    assert_eq!(value["error"]["status"], 500);
    assert_eq!(
        value["error"]["message"],
        "metrics are not registered in application state"
    );

    let otlp = block_on(app.call(request(Method::Get, "/metrics/otlp")));
    assert_eq!(otlp.status, StatusCode::INTERNAL_SERVER_ERROR);
    let value: Value = serde_json::from_str(&body_text(&otlp)).expect("error json");
    assert_eq!(value["error"]["status"], 500);
    assert_eq!(
        value["error"]["message"],
        "metrics are not registered in application state"
    );
}

#[test]
fn metrics_endpoints_registers_both_default_routes() {
    let metrics = Metrics::new();
    let app = app_with_metrics(&metrics).metrics_endpoints();

    let prometheus = block_on(app.call(request(Method::Get, "/metrics")));
    assert_eq!(prometheus.status, StatusCode::OK);
    assert_eq!(
        header(&prometheus, "content-type").as_deref(),
        Some(PROMETHEUS_CONTENT_TYPE)
    );

    let otlp = block_on(app.call(request(Method::Get, "/metrics/otlp")));
    assert_eq!(otlp.status, StatusCode::OK);
    assert_eq!(
        header(&otlp, "content-type").as_deref(),
        Some("application/json")
    );
    let value: Value = serde_json::from_str(&body_text(&otlp)).expect("otlp json");
    assert_eq!(
        find_metric(&value, "silent.http.requests")["sum"]["dataPoints"][0]["asInt"],
        "2"
    );
}

#[test]
fn metrics_routes_reject_other_methods_and_unknown_paths() {
    let app = App::new()
        .with_metrics()
        .metrics_prometheus("/metrics")
        .metrics_otlp("/metrics/otlp");

    let post = block_on(app.call(request(Method::Post, "/metrics")));
    assert_eq!(post.status, StatusCode::METHOD_NOT_ALLOWED);
    let allow = header(&post, "allow").unwrap_or_default();
    assert!(allow.contains("GET"), "unexpected allow header: {allow}");
    assert!(allow.contains("HEAD"), "unexpected allow header: {allow}");
    assert!(
        !body_text(&post).contains("silent_http_requests_total"),
        "prometheus body must not leak into 405"
    );

    let post_otlp = block_on(app.call(request(Method::Post, "/metrics/otlp")));
    assert_eq!(post_otlp.status, StatusCode::METHOD_NOT_ALLOWED);

    let missing = block_on(app.call(request(Method::Get, "/metrics/unknown")));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let options = block_on(app.call(request(Method::Options, "/metrics")));
    assert_eq!(options.status, StatusCode::NO_CONTENT);
    assert!(header(&options, "allow")
        .unwrap_or_default()
        .contains("GET"));
}

#[test]
fn metrics_routes_answer_head_without_body() {
    let metrics = Metrics::new();
    let app = app_with_metrics(&metrics).metrics_endpoints();

    let head = block_on(app.call(request(Method::Head, "/metrics")));
    assert_eq!(head.status, StatusCode::OK);
    assert!(head.body.is_empty());
    assert_eq!(
        header(&head, "content-type").as_deref(),
        Some(PROMETHEUS_CONTENT_TYPE)
    );
    assert_eq!(header(&head, "cache-control").as_deref(), Some("no-store"));

    let head_otlp = block_on(app.call(request(Method::Head, "/metrics/otlp")));
    assert_eq!(head_otlp.status, StatusCode::OK);
    assert!(head_otlp.body.is_empty());
    assert_eq!(
        header(&head_otlp, "content-type").as_deref(),
        Some("application/json")
    );
}

#[test]
fn endpoints_survive_mount_prefix_and_shared_state() {
    let metrics = Metrics::new();
    let inner = App::new()
        .metrics_prometheus("/metrics")
        .metrics_otlp("/metrics/otlp");
    let app = App::new()
        .with_metrics_instance(metrics.clone())
        .mount("/internal", inner);

    block_on(app.call(request(Method::Get, "/internal/metrics")));
    let otlp = block_on(app.call(request(Method::Get, "/internal/metrics/otlp")));
    assert_eq!(otlp.status, StatusCode::OK);
    let value: Value = serde_json::from_str(&body_text(&otlp)).expect("otlp json");
    let requests = metric_value(
        &body_text(&block_on(
            app.call(request(Method::Get, "/internal/metrics")),
        )),
        "silent_http_requests_total ",
    );
    assert_eq!(requests, 3);
    assert_eq!(
        find_metric(&value, "silent.http.requests")["sum"]["dataPoints"][0]["asInt"],
        "2"
    );

    let unprefixed = block_on(app.call(request(Method::Get, "/metrics")));
    assert_eq!(unprefixed.status, StatusCode::NOT_FOUND);
}
