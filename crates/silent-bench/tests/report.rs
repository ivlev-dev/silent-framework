use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use silent_bench::report::cli::{parse_args, ParseAction};
use silent_bench::report::model::{
    BenchConfig, BinSpec, ClientKind, EntryReport, EntryStatus, Report, RunSample,
};
use silent_bench::report::output::{render_json, render_markdown};
use silent_bench::report::parse::{parse_latency_us, parse_loadgen, parse_number, parse_wrk};
use silent_bench::report::stats::{median, min_max, summarize};

const WRK_DOT: &str = "\
Running 2s test @ http://127.0.0.1:19091/
  2 threads and 8 connections
  Thread Stats   Avg      Stdev     Max   +/- Stdev
    Latency    31.58us   28.96us   1.15ms   97.95%
  Latency Distribution
     50%   29.00us
     75%   37.00us
     90%   40.00us
     99%   94.00us
  501335 requests in 2.10s, 62.15MB read
Requests/sec: 238742.89
Transfer/sec:     29.60MB
";

fn work_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let directory = std::env::temp_dir().join(format!(
        "silent-bench-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).expect("temp directory must be created");
    directory
}

fn write_script(path: &Path, body: &str) {
    fs::write(path, body).expect("script must be written");
    let mut permissions = fs::metadata(path)
        .expect("script metadata must exist")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("script must be executable");
}

fn fake_server_script(directory: &Path) -> (PathBuf, PathBuf) {
    let script = directory.join("fake-server.sh");
    let pid_file = directory.join("server.pid");
    write_script(
        &script,
        &format!(
            "#!/bin/sh\nprintf '%s' \"$$\" > '{}'\necho 'listening on 127.0.0.1:54321'\nexec sleep 30\n",
            pid_file.display()
        ),
    );
    (script, pid_file)
}

fn process_exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn wait_for_exit(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while process_exists(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!process_exists(pid), "process {pid} must be stopped");
}

fn sample(index: usize, rps: f64, p50: f64, p99: f64, rss: u64) -> RunSample {
    let mut sample = RunSample::new(index);
    sample.rps = Some(rps);
    sample.p50_us = Some(p50);
    sample.p99_us = Some(p99);
    sample.rss_peak_kb = Some(rss);
    sample.rss_anon_peak_kb = Some(rss / 2);
    sample
}

fn sample_config(out_dir: PathBuf) -> BenchConfig {
    BenchConfig {
        bins: vec![BinSpec {
            name: "demo".to_string(),
            path: PathBuf::from("/bin/true"),
        }],
        runs: 3,
        addr: "127.0.0.1".to_string(),
        port: 0,
        connections: 16,
        duration: Duration::from_secs(10),
        workers: 1,
        warmup: 1_000,
        pin_server: None,
        pin_client: None,
        out_dir,
        client: ClientKind::Auto,
        threads: 4,
        startup_timeout: Duration::from_secs(10),
        loadgen: None,
        dry_run: false,
        env_only: false,
    }
}

#[test]
fn parses_wrk_dot_decimals() {
    let metrics = parse_wrk(WRK_DOT);
    assert!((metrics.rps.unwrap_or_default() - 238_742.89).abs() < 0.01);
    assert!((metrics.p50_us.unwrap_or_default() - 29.0).abs() < 0.001);
    assert!((metrics.p99_us.unwrap_or_default() - 94.0).abs() < 0.001);
    assert_eq!(metrics.requests, Some(501_335));
    assert!((metrics.duration_ms.unwrap_or_default() - 2_100.0).abs() < 0.001);
}

#[test]
fn parses_wrk_comma_decimals_and_space_grouping() {
    let output = "\
  Latency Distribution
     50%   1,20ms
     99%   2,50ms
  120 000 requests in 1,50s
Requests/sec: 80 000,50
Socket errors: connect 2, read 1, write 0, timeout 3
Non-2xx or 3xx responses: 4
";
    let metrics = parse_wrk(output);
    assert!((metrics.rps.unwrap_or_default() - 80_000.5).abs() < 0.001);
    assert!((metrics.p50_us.unwrap_or_default() - 1_200.0).abs() < 0.001);
    assert!((metrics.p99_us.unwrap_or_default() - 2_500.0).abs() < 0.001);
    assert!((metrics.duration_ms.unwrap_or_default() - 1_500.0).abs() < 0.001);
    assert_eq!(metrics.errors, Some(10));
}

#[test]
fn parses_wrk_missing_fields() {
    let metrics = parse_wrk("Running 10s test\nRequests/sec: 1000.00\n");
    assert_eq!(metrics.rps, Some(1_000.0));
    assert_eq!(metrics.p50_us, None);
    assert_eq!(metrics.p99_us, None);
}

#[test]
fn parses_loadgen_output() {
    let output = "\
addr=127.0.0.1:8080
ok=1000 errors=2 duration_ms=1200.50
rps=833
latency_us p50=58.21 p99=141.03 p999=310.77
";
    let metrics = parse_loadgen(output);
    assert_eq!(metrics.rps, Some(833.0));
    assert_eq!(metrics.p50_us, Some(58.21));
    assert_eq!(metrics.p99_us, Some(141.03));
    assert_eq!(metrics.requests, Some(1_000));
    assert_eq!(metrics.errors, Some(2));
    assert_eq!(metrics.duration_ms, Some(1_200.5));
}

#[test]
fn parses_latency_units() {
    assert_eq!(parse_latency_us("94.00us"), Some(94.0));
    assert_eq!(parse_latency_us("1.15ms"), Some(1_150.0));
    assert_eq!(parse_latency_us("2s"), Some(2_000_000.0));
    assert_eq!(parse_latency_us("500ns"), Some(0.5));
    assert_eq!(parse_latency_us("42"), Some(42.0));
    assert_eq!(parse_latency_us("bogus"), None);
}

#[test]
fn parses_numbers_with_locale_separators() {
    assert_eq!(parse_number("1,5"), Some(1.5));
    assert_eq!(parse_number("1 234,5"), Some(1_234.5));
    assert_eq!(parse_number("1,234.5"), Some(1_234.5));
    assert_eq!(parse_number("n/a"), None);
}

#[test]
fn computes_median_min_and_max() {
    assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
    assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), Some(2.5));
    assert_eq!(median(&[]), None);
    assert_eq!(min_max(&[3.0, 1.0, 2.0]), Some((1.0, 3.0)));
    assert_eq!(min_max(&[]), None);
}

#[test]
fn summarizes_runs_and_skips_failures() {
    let runs = vec![
        sample(1, 100.0, 10.0, 20.0, 1_000),
        sample(2, 300.0, 30.0, 40.0, 1_500),
        RunSample::failed(3, "boom".to_string()),
    ];
    let summary = summarize(&runs);
    assert_eq!(summary.rps_median, Some(200.0));
    assert_eq!(summary.rps_min, Some(100.0));
    assert_eq!(summary.rps_max, Some(300.0));
    assert_eq!(summary.p50_us_median, Some(20.0));
    assert_eq!(summary.p99_us_median, Some(30.0));
    assert_eq!(summary.rss_peak_kb, Some(1_500));
    assert_eq!(summary.successful_runs, 2);
    assert_eq!(summary.total_runs, 3);
}

#[test]
fn renders_markdown_and_json() {
    let directory = work_dir("format");
    let mut entry = EntryReport::new("demo".to_string(), PathBuf::from("/bin/true"), 1, None);
    entry.runs = vec![
        sample(1, 100.0, 10.0, 20.0, 1_000),
        sample(2, 200.0, 20.0, 30.0, 1_200),
        sample(3, 300.0, 30.0, 40.0, 1_100),
    ];
    entry.finalize(false);
    assert_eq!(entry.status, EntryStatus::Ok);
    let report = Report {
        generated_unix_ms: 42,
        wall_ms: 1_000,
        config: sample_config(directory.clone()),
        client: Some(silent_bench::report::model::ClientMode::Wrk),
        taskset: None,
        warnings: vec!["test warning".to_string()],
        environment: silent_bench::report::env::Environment::default(),
        entries: vec![entry],
    };

    let markdown = render_markdown(&report);
    assert!(markdown.contains("| binary | workers | rps median |"));
    assert!(markdown.contains("| demo | 1 | 200 | 100 | 300 | 20.0 | 30.0 | 1200 | 3/3 |"));
    assert!(markdown.contains("test warning"));

    let json = render_json(&report).expect("JSON must render");
    let value: serde_json::Value = serde_json::from_str(&json).expect("JSON must parse");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["client"], "wrk");
    assert_eq!(value["entries"][0]["summary"]["rps_median"], 200.0);
    assert_eq!(value["entries"][0]["summary"]["rps_min"], 100.0);
    assert_eq!(value["entries"][0]["summary"]["rps_max"], 300.0);
    assert_eq!(value["entries"][0]["summary"]["rss_peak_kb"], 1_200);
    assert_eq!(
        value["entries"][0]["runs"].as_array().map(Vec::len),
        Some(3)
    );
    assert!(value["environment"].is_object());
    assert!(markdown.contains("## Environment"));
    fs::remove_dir_all(directory).expect("temp directory must be removed");
}

#[test]
fn env_only_writes_report_without_bins() {
    let directory = work_dir("env-only");
    let out_dir = directory.join("out");
    let status = Command::new(env!("CARGO_BIN_EXE_bench-report"))
        .arg("--env-only")
        .arg("--out")
        .arg(&out_dir)
        .status()
        .expect("bench-report must start");
    assert!(status.success(), "env-only run must succeed");
    let json = fs::read_to_string(out_dir.join("report.json")).expect("report.json must exist");
    let value: serde_json::Value = serde_json::from_str(&json).expect("JSON must parse");
    assert_eq!(value["config"]["env_only"], true);
    assert!(value["environment"]["generated_at_utc"].is_string());
    assert!(value["environment"]["cpu_count"].as_u64().unwrap_or(0) > 0);
    assert!(value["environment"]["noise_status"].is_string());
    let markdown = fs::read_to_string(out_dir.join("report.md")).expect("report.md must exist");
    assert!(markdown.contains("## Environment"));
    fs::remove_dir_all(directory).expect("temp directory must be removed");
}

#[test]
fn parses_repeated_bins_and_defaults() {
    let raw: Vec<String> = [
        "--bin",
        "a=/bin/true",
        "--bin",
        "b=/bin/false",
        "--runs",
        "5",
        "--dry-run",
    ]
    .iter()
    .map(|value| value.to_string())
    .collect();
    match parse_args(&raw).expect("arguments must parse") {
        ParseAction::Run(config) => {
            assert_eq!(config.bins.len(), 2);
            assert_eq!(config.runs, 5);
            assert!(config.dry_run);
            assert_eq!(config.client, ClientKind::Auto);
        }
        ParseAction::Help => panic!("expected run action"),
    }
}

#[test]
fn rejects_duplicate_bin_names() {
    let raw: Vec<String> = ["--bin", "a=/bin/true", "--bin", "a=/bin/false"]
        .iter()
        .map(|value| value.to_string())
        .collect();
    let error = parse_args(&raw).expect_err("duplicate names must fail");
    assert!(error.contains("duplicate"));
}

#[test]
fn dry_run_reports_failure_for_exiting_binary() {
    let directory = work_dir("dry-run-fail");
    let out_dir = directory.join("out");

    let output = Command::new(env!("CARGO_BIN_EXE_bench-report"))
        .arg("--bin")
        .arg("fake=/bin/true")
        .arg("--dry-run")
        .arg("--out")
        .arg(&out_dir)
        .arg("--timeout")
        .arg("5")
        .output()
        .expect("bench-report must start");
    assert!(!output.status.success(), "failed entry must set exit code");

    let json = fs::read_to_string(out_dir.join("report.json")).expect("report.json must exist");
    let value: serde_json::Value = serde_json::from_str(&json).expect("JSON must parse");
    assert_eq!(value["entries"][0]["status"], "failed");
    assert!(value["entries"][0]["runs"][0]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("before listening"));
    fs::remove_dir_all(directory).expect("temp directory must be removed");
}

#[test]
fn dry_run_starts_and_stops_fake_server() {
    let directory = work_dir("dry-run");
    let (server, pid_file) = fake_server_script(&directory);
    let out_dir = directory.join("out");

    let status = Command::new(env!("CARGO_BIN_EXE_bench-report"))
        .arg("--bin")
        .arg(format!("fake={}", server.display()))
        .arg("--dry-run")
        .arg("--out")
        .arg(&out_dir)
        .arg("--timeout")
        .arg("5")
        .status()
        .expect("bench-report must start");
    assert!(status.success(), "dry run must succeed");

    let markdown = fs::read_to_string(out_dir.join("report.md")).expect("report.md must exist");
    assert!(markdown.contains("dry-run"));
    assert!(markdown.contains("| fake | 1 |"));
    let json = fs::read_to_string(out_dir.join("report.json")).expect("report.json must exist");
    let value: serde_json::Value = serde_json::from_str(&json).expect("JSON must parse");
    assert_eq!(value["entries"][0]["status"], "dry-run");

    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("pid file must exist")
        .trim()
        .parse()
        .expect("pid must be numeric");
    wait_for_exit(pid);
    fs::remove_dir_all(directory).expect("temp directory must be removed");
}

#[test]
fn runs_fake_loadgen_twice_and_records_metrics() {
    let directory = work_dir("loadgen");
    let (server, pid_file) = fake_server_script(&directory);
    let loadgen = directory.join("fake-loadgen.sh");
    write_script(
        &loadgen,
        "#!/bin/sh\necho 'rps=12345'\necho 'latency_us p50=11.00 p99=22.00 p999=33.00'\necho 'ok=1000 errors=0 duration_ms=1000.00'\n",
    );
    let out_dir = directory.join("out");

    let status = Command::new(env!("CARGO_BIN_EXE_bench-report"))
        .arg("--bin")
        .arg(format!("fake={}", server.display()))
        .arg("--client")
        .arg("loadgen")
        .arg("--loadgen")
        .arg(&loadgen)
        .arg("--runs")
        .arg("2")
        .arg("--duration")
        .arg("0.2")
        .arg("--timeout")
        .arg("5")
        .arg("--out")
        .arg(&out_dir)
        .status()
        .expect("bench-report must start");
    assert!(status.success(), "loadgen run must succeed");

    let json = fs::read_to_string(out_dir.join("report.json")).expect("report.json must exist");
    let value: serde_json::Value = serde_json::from_str(&json).expect("JSON must parse");
    assert_eq!(value["entries"][0]["status"], "ok");
    assert_eq!(value["entries"][0]["summary"]["rps_median"], 12_345.0);
    assert_eq!(value["entries"][0]["summary"]["p50_us_median"], 11.0);
    assert_eq!(value["entries"][0]["summary"]["p99_us_median"], 22.0);
    assert_eq!(
        value["entries"][0]["runs"].as_array().map(Vec::len),
        Some(2)
    );

    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("pid file must exist")
        .trim()
        .parse()
        .expect("pid must be numeric");
    wait_for_exit(pid);
    fs::remove_dir_all(directory).expect("temp directory must be removed");
}
