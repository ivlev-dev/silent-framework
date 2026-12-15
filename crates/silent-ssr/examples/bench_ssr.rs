use std::env;
use std::fs;
use std::hint::black_box;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Instant;

use serde_json::json;
use silent_ssr::{
    render_with_limits_to_chunks, Element, Fragment, RenderLimits, SsrEngine, TsxProject,
    DEFAULT_CHUNK_BYTES,
};

const PAGE: &str = r#"
import { For } from "@ivlev-dev/silent-core";

export function render(props: { title: string; items: string[] }) {
    return (
        <main class="page">
            <h1>{props.title}</h1>
            <ul>
                <For each={props.items}>{(item: string) => <li class="item">{item}</li>}</For>
            </ul>
        </main>
    );
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scenario {
    TsxRender,
    TsxChunks,
    ViewChunks,
}

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Self::TsxRender => "tsx-render",
            Self::TsxChunks => "tsx-chunks",
            Self::ViewChunks => "view-chunks",
        }
    }

    fn parse(value: &str) -> Result<Option<Self>, String> {
        match value {
            "all" => Ok(None),
            "tsx-render" => Ok(Some(Self::TsxRender)),
            "tsx-chunks" => Ok(Some(Self::TsxChunks)),
            "view-chunks" => Ok(Some(Self::ViewChunks)),
            other => Err(format!("unknown scenario: {other}")),
        }
    }
}

struct Config {
    iterations: usize,
    warmup: usize,
    items: usize,
    threads: usize,
    chunk_size: usize,
    json: bool,
    scenarios: Vec<Scenario>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            iterations: 1000,
            warmup: 100,
            items: 1000,
            threads: 1,
            chunk_size: DEFAULT_CHUNK_BYTES,
            json: false,
            scenarios: vec![
                Scenario::TsxRender,
                Scenario::TsxChunks,
                Scenario::ViewChunks,
            ],
        }
    }
}

fn parse_config() -> Result<Config, String> {
    let mut config = Config::default();
    let mut selected = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut take_value = |name: &str| -> Result<String, String> {
            args.next()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match arg.as_str() {
            "--iterations" => {
                config.iterations = parse_usize("--iterations", &take_value("--iterations")?)?
            }
            "--warmup" => config.warmup = parse_usize("--warmup", &take_value("--warmup")?)?,
            "--items" => config.items = parse_usize("--items", &take_value("--items")?)?,
            "--threads" => config.threads = parse_usize("--threads", &take_value("--threads")?)?,
            "--chunk-size" => {
                config.chunk_size = parse_usize("--chunk-size", &take_value("--chunk-size")?)?
            }
            "--scenario" => {
                let value = take_value("--scenario")?;
                selected = Scenario::parse(&value)?;
            }
            "--json" => config.json = true,
            "--help" | "-h" => {
                return Err(usage());
            }
            other => return Err(format!("unknown argument: {other}\n{}", usage())),
        }
    }
    if config.iterations == 0 {
        return Err("--iterations must be greater than zero".to_owned());
    }
    if config.threads == 0 {
        return Err("--threads must be greater than zero".to_owned());
    }
    if let Some(scenario) = selected {
        config.scenarios = vec![scenario];
    }
    Ok(config)
}

fn usage() -> String {
    [
        "usage: bench_ssr [--iterations N] [--warmup N] [--items N] [--threads N]",
        "                 [--chunk-size N] [--scenario all|tsx-render|tsx-chunks|view-chunks]",
        "                 [--json]",
    ]
    .join("\n")
}

fn parse_usize(name: &str, value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("invalid value for {name}: {value}"))
}

fn rss_bytes() -> u64 {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            return kb.saturating_mul(1024);
        }
    }
    0
}

fn build_engine() -> SsrEngine {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", PAGE);
    SsrEngine::new(Arc::new(project))
}

fn build_props(items: usize) -> String {
    let items: Vec<String> = (0..items).map(|index| format!("item-{index}")).collect();
    json!({ "title": "Production SSR benchmark", "items": items }).to_string()
}

fn build_document(items: usize) -> silent_ssr::Document {
    let list = Fragment::new().children((0..items).map(|index| {
        Element::new("li")
            .attr("class", "item")
            .text(format!("item-{index}"))
    }));
    silent_ssr::Document::new("Production SSR benchmark").body_child(
        Element::new("main")
            .attr("class", "page")
            .child(Element::new("h1").text("Production SSR benchmark"))
            .child(Element::new("ul").child(list)),
    )
}

struct WorkerContext {
    engine: SsrEngine,
    document: silent_ssr::Document,
}

impl WorkerContext {
    fn run(
        &mut self,
        scenario: Scenario,
        props: &str,
        state: &str,
        chunk_size: usize,
    ) -> Result<usize, String> {
        match scenario {
            Scenario::TsxRender => {
                let page = self
                    .engine
                    .render_export(props, state)
                    .map_err(|error| error.to_string())?;
                Ok(page.html().len() + page.hydration_script().len())
            }
            Scenario::TsxChunks => {
                let mut total = 0usize;
                self.engine
                    .render_export_to_chunks(props, state, |chunk| {
                        total = total.saturating_add(chunk.len());
                        Ok(())
                    })
                    .map_err(|error| error.to_string())?;
                Ok(total)
            }
            Scenario::ViewChunks => {
                let mut total = 0usize;
                render_with_limits_to_chunks(
                    &self.document,
                    RenderLimits::default(),
                    chunk_size,
                    |chunk| {
                        total = total.saturating_add(chunk.len());
                        Ok(())
                    },
                )
                .map_err(|error| error.to_string())?;
                Ok(total)
            }
        }
    }
}

struct Report {
    scenario: Scenario,
    iterations_per_thread: usize,
    total_iterations: usize,
    threads: usize,
    wall_ms: f64,
    throughput_rps: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    mean_ms: f64,
    min_ms: f64,
    max_ms: f64,
    output_bytes: usize,
    rss_before_bytes: u64,
    rss_after_warmup_bytes: u64,
    rss_after_bytes: u64,
}

fn percentile(sorted: &[u64], percentile: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((percentile / 100.0) * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index] as f64 / 1_000_000.0
}

fn run_scenario(
    config: &Config,
    scenario: Scenario,
    engine: &SsrEngine,
    props: &Arc<String>,
    state: &Arc<String>,
) -> Result<Report, String> {
    let rss_before = rss_bytes();
    let warmup_barrier = Arc::new(Barrier::new(config.threads + 1));
    let start_barrier = Arc::new(Barrier::new(config.threads + 1));
    let mut handles = Vec::with_capacity(config.threads);

    for _ in 0..config.threads {
        let engine = engine.clone();
        let props = Arc::clone(props);
        let state = Arc::clone(state);
        let items = config.items;
        let iterations = config.iterations;
        let warmup = config.warmup;
        let chunk_size = config.chunk_size;
        let warmup_barrier = Arc::clone(&warmup_barrier);
        let start_barrier = Arc::clone(&start_barrier);
        handles.push(thread::spawn(
            move || -> Result<(Vec<u64>, usize), String> {
                let mut context = WorkerContext {
                    engine,
                    document: build_document(items),
                };
                context.run(scenario, &props, &state, chunk_size)?;
                for _ in 0..warmup {
                    black_box(context.run(scenario, &props, &state, chunk_size)?);
                }
                warmup_barrier.wait();
                start_barrier.wait();

                let mut latencies = Vec::with_capacity(iterations);
                let mut output_bytes = 0usize;
                for _ in 0..iterations {
                    let start = Instant::now();
                    output_bytes = context.run(scenario, &props, &state, chunk_size)?;
                    latencies.push(u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX));
                }
                Ok((latencies, output_bytes))
            },
        ));
    }

    warmup_barrier.wait();
    let rss_after_warmup = rss_bytes();
    let wall_start = Instant::now();
    start_barrier.wait();

    let mut latencies = Vec::with_capacity(config.iterations * config.threads);
    let mut output_bytes = 0usize;
    for handle in handles {
        let (thread_latencies, thread_output) = handle
            .join()
            .map_err(|_| "benchmark worker panicked".to_owned())??;
        latencies.extend(thread_latencies);
        output_bytes = output_bytes.max(thread_output);
    }
    let wall_ms = wall_start.elapsed().as_secs_f64() * 1000.0;
    let rss_after = rss_bytes();

    let total_iterations = latencies.len();
    latencies.sort_unstable();
    let sum_ns: f64 = latencies.iter().map(|value| *value as f64).sum();
    let mean_ms = if latencies.is_empty() {
        0.0
    } else {
        sum_ns / latencies.len() as f64 / 1_000_000.0
    };
    let min_ms = latencies
        .first()
        .map(|value| *value as f64 / 1_000_000.0)
        .unwrap_or(0.0);
    let max_ms = latencies
        .last()
        .map(|value| *value as f64 / 1_000_000.0)
        .unwrap_or(0.0);
    let throughput_rps = if wall_ms > 0.0 {
        total_iterations as f64 * 1000.0 / wall_ms
    } else {
        0.0
    };

    Ok(Report {
        scenario,
        iterations_per_thread: config.iterations,
        total_iterations,
        threads: config.threads,
        wall_ms,
        throughput_rps,
        p50_ms: percentile(&latencies, 50.0),
        p95_ms: percentile(&latencies, 95.0),
        p99_ms: percentile(&latencies, 99.0),
        mean_ms,
        min_ms,
        max_ms,
        output_bytes,
        rss_before_bytes: rss_before,
        rss_after_warmup_bytes: rss_after_warmup,
        rss_after_bytes: rss_after,
    })
}

fn main() -> Result<(), String> {
    let config = parse_config()?;
    let engine = build_engine();
    engine.prewarm().map_err(|error| error.to_string())?;
    let props = Arc::new(build_props(config.items));
    let state = Arc::new(r#"{"route":"/","bench":true}"#.to_owned());
    let mut reports = Vec::new();
    for scenario in &config.scenarios {
        let report = run_scenario(&config, *scenario, &engine, &props, &state)?;
        reports.push(report);
    }

    if config.json {
        let output: Vec<_> = reports
            .iter()
            .map(|report| {
                json!({
                    "scenario": report.scenario.name(),
                    "iterations_per_thread": report.iterations_per_thread,
                    "total_iterations": report.total_iterations,
                    "threads": report.threads,
                    "items": config.items,
                    "chunk_size": config.chunk_size,
                    "wall_ms": round3(report.wall_ms),
                    "throughput_rps": round2(report.throughput_rps),
                    "p50_ms": round3(report.p50_ms),
                    "p95_ms": round3(report.p95_ms),
                    "p99_ms": round3(report.p99_ms),
                    "mean_ms": round3(report.mean_ms),
                    "min_ms": round3(report.min_ms),
                    "max_ms": round3(report.max_ms),
                    "output_bytes": report.output_bytes,
                    "rss_before_bytes": report.rss_before_bytes,
                    "rss_after_warmup_bytes": report.rss_after_warmup_bytes,
                    "rss_after_bytes": report.rss_after_bytes,
                    "rss_growth_bytes": report.rss_after_bytes.saturating_sub(report.rss_after_warmup_bytes),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "reports": output }))
                .map_err(|error| error.to_string())?
        );
        return Ok(());
    }

    println!(
        "Rust SSR benchmark: items={}, iterations={} per thread, warmup={} per thread, threads={}, chunk_size={}",
        config.items, config.iterations, config.warmup, config.threads, config.chunk_size
    );
    println!(
        "{:<12} {:>10} {:>12} {:>8} {:>8} {:>8} {:>9} {:>12}",
        "scenario", "total", "rps", "p50 ms", "p95 ms", "p99 ms", "bytes", "rss growth"
    );
    for report in &reports {
        println!(
            "{:<12} {:>10} {:>12.0} {:>8.3} {:>8.3} {:>8.3} {:>9} {:>12}",
            report.scenario.name(),
            report.total_iterations,
            report.throughput_rps,
            report.p50_ms,
            report.p95_ms,
            report.p99_ms,
            report.output_bytes,
            format_bytes(
                report
                    .rss_after_bytes
                    .saturating_sub(report.rss_after_warmup_bytes)
            )
        );
    }
    println!(
        "RSS: before={}, after warmup={}, after={}",
        format_bytes(reports.first().map(|r| r.rss_before_bytes).unwrap_or(0)),
        format_bytes(
            reports
                .first()
                .map(|r| r.rss_after_warmup_bytes)
                .unwrap_or(0)
        ),
        format_bytes(reports.last().map(|r| r.rss_after_bytes).unwrap_or(0))
    );
    Ok(())
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn format_bytes(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}
