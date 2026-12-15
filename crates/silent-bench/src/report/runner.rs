use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::report::client::{self, ClientContext, Endpoint};
use crate::report::env::Environment;
use crate::report::model::{BenchConfig, ClientKind, ClientMode, EntryReport, Report, RunSample};
use crate::report::output::{render_json, render_markdown};
use crate::report::process::{
    find_in_path, is_executable, read_rss_anon_kb, read_rss_kb, ServerProcess, StartOptions,
};

pub const REPORT_MARKDOWN: &str = "report.md";
pub const REPORT_JSON: &str = "report.json";

struct Runner<'a> {
    config: &'a BenchConfig,
    mode: Option<ClientMode>,
    wrk: Option<PathBuf>,
    loadgen: Option<PathBuf>,
    taskset: Option<PathBuf>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn safe_name(name: &str) -> String {
    let mut result: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect();
    if result.is_empty() {
        result.push_str("bench");
    }
    result
}

fn resolve_mode(
    config: &BenchConfig,
    wrk: Option<&Path>,
    loadgen: Option<&Path>,
    warnings: &mut Vec<String>,
) -> Result<Option<ClientMode>, String> {
    if config.dry_run {
        return Ok(None);
    }
    match config.client {
        ClientKind::Auto => {
            if wrk.is_some() {
                Ok(Some(ClientMode::Wrk))
            } else if loadgen.is_some() {
                warnings.push(
                    "wrk not found in PATH; falling back to built-in loadgen (rps, p50/p99)"
                        .to_string(),
                );
                Ok(Some(ClientMode::Loadgen))
            } else {
                Err("neither wrk nor loadgen is available".to_string())
            }
        }
        ClientKind::Wrk => {
            if wrk.is_some() {
                Ok(Some(ClientMode::Wrk))
            } else {
                Err("--client wrk requested, but wrk is not installed".to_string())
            }
        }
        ClientKind::Loadgen => {
            if loadgen.is_some() {
                Ok(Some(ClientMode::Loadgen))
            } else {
                Err("--client loadgen requested, but loadgen binary was not found".to_string())
            }
        }
    }
}

pub fn run(config: &BenchConfig) -> Result<Report, String> {
    let started = Instant::now();
    let mut warnings = Vec::new();
    let mut environment = Environment::capture();
    fs::create_dir_all(&config.out_dir).map_err(|error| {
        format!(
            "cannot create output directory {}: {error}",
            config.out_dir.display()
        )
    })?;

    let wrk = find_in_path("wrk");
    let current_exe = std::env::current_exe().ok();
    let loadgen = config
        .loadgen
        .clone()
        .filter(|path| is_executable(path))
        .or_else(|| client::default_loadgen_path(current_exe.as_deref()))
        .filter(|path| is_executable(path));
    if let Some(path) = &config.loadgen {
        if !is_executable(path) {
            warnings.push(format!(
                "configured loadgen {} is not executable; ignoring",
                path.display()
            ));
        }
    }
    let mode = resolve_mode(config, wrk.as_deref(), loadgen.as_deref(), &mut warnings)?;

    let taskset = find_in_path("taskset");
    if (config.pin_server.is_some() || config.pin_client.is_some()) && taskset.is_none() {
        warnings.push("taskset not found; CPU pinning disabled".to_string());
    }

    let runner = Runner {
        config,
        mode,
        wrk,
        loadgen,
        taskset,
    };

    if let Some(mode) = runner.mode {
        if config.client == ClientKind::Auto {
            warnings.push(format!("load client: {}", mode.as_str()));
        }
    }

    let mut entries: Vec<EntryReport> = if config.env_only {
        Vec::new()
    } else {
        config
            .bins
            .iter()
            .map(|bin| {
                let setup_error = if is_executable(&bin.path) {
                    None
                } else {
                    Some(format!("{} is not an executable file", bin.path.display()))
                };
                EntryReport::new(
                    bin.name.clone(),
                    bin.path.clone(),
                    config.workers,
                    setup_error,
                )
            })
            .collect()
    };

    if config.env_only {
        warnings.push("env-only mode: servers were not started".to_string());
    } else if config.dry_run {
        for entry in &mut entries {
            if entry.setup_error.is_some() {
                continue;
            }
            runner.run_once(entry, 1, &mut warnings);
        }
    } else {
        for run_index in 1..=config.runs {
            for entry in &mut entries {
                if entry.setup_error.is_some() {
                    continue;
                }
                runner.run_once(entry, run_index, &mut warnings);
            }
        }
    }

    for entry in &mut entries {
        entry.finalize(config.dry_run || config.env_only);
    }
    environment.finish();
    if environment.is_noisy() {
        warnings.push(format!("noisy environment: {}", environment.noise_reason));
    }

    let report = Report {
        generated_unix_ms: now_unix_ms(),
        wall_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        config: config.clone(),
        client: runner.mode,
        taskset: runner.taskset.clone(),
        warnings,
        environment,
        entries,
    };

    write_report(&report)?;
    Ok(report)
}

fn write_report(report: &Report) -> Result<(), String> {
    let markdown_path = report.config.out_dir.join(REPORT_MARKDOWN);
    fs::write(&markdown_path, render_markdown(report)).map_err(|error| {
        format!(
            "cannot write markdown report {}: {error}",
            markdown_path.display()
        )
    })?;
    let json =
        render_json(report).map_err(|error| format!("cannot serialize report JSON: {error}"))?;
    let json_path = report.config.out_dir.join(REPORT_JSON);
    fs::write(&json_path, json)
        .map_err(|error| format!("cannot write JSON report {}: {error}", json_path.display()))?;
    Ok(())
}

impl Runner<'_> {
    fn run_once(&self, entry: &mut EntryReport, run_index: usize, warnings: &mut Vec<String>) {
        let log_path = self
            .config
            .out_dir
            .join(format!("{}.server.log", safe_name(&entry.name)));
        let options = StartOptions {
            name: &entry.name,
            binary: &entry.path,
            addr: &self.config.addr,
            port: self.config.port,
            workers: self.config.workers,
            pin: self.config.pin_server.as_deref(),
            taskset: self.taskset.as_deref(),
            log_path: &log_path,
            run_index,
            timeout: self.config.startup_timeout,
        };

        let mut server = match ServerProcess::start(&options) {
            Ok(server) => server,
            Err(error) => {
                entry.runs.push(RunSample::failed(run_index, error));
                return;
            }
        };

        let endpoint = match Endpoint::parse(server.address()) {
            Some(endpoint) => endpoint,
            None => {
                let message = format!("cannot parse listening address `{}`", server.address());
                let stop_warning = server.terminate();
                let mut sample = RunSample::failed(run_index, message);
                sample.rss_peak_kb = server.rss_peak_kb();
                sample.rss_anon_peak_kb = server.rss_anon_peak_kb();
                entry.runs.push(sample);
                if let Some(warning) = stop_warning {
                    warnings.push(format!("{}: {warning}", entry.name));
                }
                return;
            }
        };

        let mut sample = RunSample::new(run_index);
        sample.rss_start_kb = server.rss_start_kb();
        sample.rss_anon_start_kb = server.rss_anon_start_kb();

        if let Some(mode) = self.mode {
            let context = ClientContext {
                mode,
                wrk: self.wrk.as_deref(),
                loadgen: self.loadgen.as_deref(),
                taskset: self.taskset.as_deref(),
                pin: self.config.pin_client.as_deref(),
                connections: self.config.connections,
                duration: self.config.duration,
                threads: self.config.threads,
                warmup: self.config.warmup,
            };
            let outcome = client::run(&context, &endpoint);
            sample.client = Some(outcome.mode);
            sample.rps = outcome.metrics.rps;
            sample.p50_us = outcome.metrics.p50_us;
            sample.p99_us = outcome.metrics.p99_us;
            sample.duration_ms = outcome.metrics.duration_ms;
            sample.ok_requests = outcome.metrics.requests;
            sample.errors = outcome.metrics.errors;
            sample.message = outcome.message;
            let output_path = self.config.out_dir.join(format!(
                "{}.run-{}.{}.txt",
                safe_name(&entry.name),
                run_index,
                outcome.mode.as_str()
            ));
            if let Err(error) = fs::write(&output_path, &outcome.output) {
                warnings.push(format!(
                    "cannot write client output {}: {error}",
                    output_path.display()
                ));
            }
        }

        sample.rss_end_kb = read_rss_kb(server.pid());
        sample.rss_anon_end_kb = read_rss_anon_kb(server.pid());
        if let Some(warning) = server.terminate() {
            warnings.push(format!("{} run {run_index}: {warning}", entry.name));
        }
        sample.rss_peak_kb = server.rss_peak_kb();
        sample.rss_anon_peak_kb = server.rss_anon_peak_kb();
        entry.runs.push(sample);
    }
}
