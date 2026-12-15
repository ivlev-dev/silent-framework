use serde_json::{json, Value};

use crate::report::env::Environment;
use crate::report::model::{EntryStatus, Report};
use crate::report::stats::summarize;

fn rps(value: Option<f64>) -> String {
    value
        .map(|value| format!("{value:.0}"))
        .unwrap_or_else(|| "n/a".to_string())
}

fn micros(value: Option<f64>) -> String {
    value
        .map(|value| format!("{value:.1}"))
        .unwrap_or_else(|| "n/a".to_string())
}

fn count(value: Option<u64>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "n/a".to_string())
}

fn optional_text(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| "—".to_string())
}

fn loadavg_text(value: Option<&crate::report::env::LoadAverage>) -> String {
    value
        .map(|load| {
            format!(
                "{:.2}/{:.2}/{:.2} running={}/{}",
                load.load1, load.load5, load.load15, load.running, load.total
            )
        })
        .unwrap_or_else(|| "n/a".to_string())
}

fn render_environment_markdown(environment: &Environment) -> String {
    let mut output = String::new();
    output.push_str("## Environment\n\n");
    output.push_str(&format!(
        "- generated_at_utc: {}\n",
        environment.generated_at
    ));
    output.push_str(&format!(
        "- kernel: {}\n",
        environment.kernel.as_deref().unwrap_or("n/a")
    ));
    output.push_str(&format!(
        "- rustc: {}\n",
        environment.rustc.as_deref().unwrap_or("n/a")
    ));
    output.push_str(&format!(
        "- cpu: {} ({} cpus)\n",
        environment.cpu_model.as_deref().unwrap_or("n/a"),
        environment
            .cpu_count
            .map(|value| value.to_string())
            .unwrap_or_else(|| "n/a".to_string())
    ));
    let versions: Vec<String> = environment
        .versions
        .iter()
        .map(|(name, version)| format!("{name} {version}"))
        .collect();
    output.push_str(&format!(
        "- crate_versions: {}\n",
        if versions.is_empty() {
            "n/a".to_string()
        } else {
            versions.join(", ")
        }
    ));
    output.push_str(&format!(
        "- loadavg_start: {}\n",
        loadavg_text(environment.loadavg_start.as_ref())
    ));
    output.push_str(&format!(
        "- loadavg_end: {}\n",
        loadavg_text(environment.loadavg_end.as_ref())
    ));
    output.push_str(&format!(
        "- noise: {} ({})\n",
        environment.noise_status.as_str(),
        environment.noise_reason
    ));
    output.push('\n');
    output
}

pub fn render_markdown(report: &Report) -> String {
    let mut output = String::new();
    output.push_str("# silent-bench report\n\n");
    output.push_str(&format!(
        "- generated_unix_ms: {}\n- wall_ms: {}\n- client: {}\n",
        report.generated_unix_ms,
        report.wall_ms,
        report
            .client
            .map(|client| client.as_str())
            .unwrap_or("none (dry-run)")
    ));
    output.push_str(&format!(
        "- addr: {}:{}\n- connections: {}\n- duration_s: {:.3}\n- workers: {}\n- runs: {}\n",
        report.config.addr,
        report.config.port,
        report.config.connections,
        report.config.duration.as_secs_f64(),
        report.config.workers,
        report.config.runs
    ));
    output.push_str(&format!(
        "- pin_server: {}\n- pin_client: {}\n- taskset: {}\n",
        optional_text(&report.config.pin_server),
        optional_text(&report.config.pin_client),
        report
            .taskset
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "not found".to_string())
    ));
    let bins: Vec<String> = report
        .config
        .bins
        .iter()
        .map(|bin| format!("{}={}", bin.name, bin.path.display()))
        .collect();
    output.push_str(&format!("- bins: {}\n\n", bins.join(", ")));
    output.push_str(&render_environment_markdown(&report.environment));

    output.push_str(
        "| binary | workers | rps median | rps min | rps max | p50, µs | p99, µs | rss_peak_kb | runs |\n",
    );
    output.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for entry in &report.entries {
        let summary = summarize(&entry.runs);
        let runs = if entry.status == EntryStatus::DryRun {
            "dry-run".to_string()
        } else {
            format!("{}/{}", summary.successful_runs, summary.total_runs)
        };
        output.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            entry.name,
            entry.workers,
            rps(summary.rps_median),
            rps(summary.rps_min),
            rps(summary.rps_max),
            micros(summary.p50_us_median),
            micros(summary.p99_us_median),
            count(summary.rss_peak_kb),
            runs
        ));
    }

    let mut notes: Vec<String> = report.warnings.clone();
    for entry in &report.entries {
        if let Some(error) = &entry.setup_error {
            notes.push(format!("{}: skipped — {error}", entry.name));
        }
        for run in &entry.runs {
            if let Some(message) = &run.message {
                notes.push(format!("{} run {}: {message}", entry.name, run.index));
            }
        }
    }
    if !notes.is_empty() {
        output.push_str("\n## Notes\n\n");
        for note in notes {
            output.push_str(&format!("- {note}\n"));
        }
    }

    output.push_str("\n## Runs\n\n");
    for entry in &report.entries {
        output.push_str(&format!(
            "### {} ({})\n\n",
            entry.name,
            entry.status.as_str()
        ));
        if entry.runs.is_empty() {
            output.push_str("no runs\n\n");
            continue;
        }
        output.push_str("| run | client | rps | p50, µs | p99, µs | rss_start_kb | rss_end_kb | rss_peak_kb | rss_anon_start_kb | rss_anon_end_kb | rss_anon_peak_kb | errors | message |\n");
        output.push_str("| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
        for run in &entry.runs {
            output.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                run.index,
                run.client.map(|client| client.as_str()).unwrap_or("—"),
                rps(run.rps),
                micros(run.p50_us),
                micros(run.p99_us),
                count(run.rss_start_kb),
                count(run.rss_end_kb),
                count(run.rss_peak_kb),
                count(run.rss_anon_start_kb),
                count(run.rss_anon_end_kb),
                count(run.rss_anon_peak_kb),
                count(run.errors),
                run.message.as_deref().unwrap_or("—")
            ));
        }
        output.push('\n');
    }
    output
}

pub fn render_json(report: &Report) -> Result<String, serde_json::Error> {
    let entries: Vec<Value> = report
        .entries
        .iter()
        .map(|entry| {
            let summary = summarize(&entry.runs);
            let runs: Vec<Value> = entry
                .runs
                .iter()
                .map(|run| {
                    json!({
                        "index": run.index,
                        "client": run.client.map(|client| client.as_str()),
                        "rps": run.rps,
                        "p50_us": run.p50_us,
                        "p99_us": run.p99_us,
                        "duration_ms": run.duration_ms,
                        "ok_requests": run.ok_requests,
                        "errors": run.errors,
                        "rss_start_kb": run.rss_start_kb,
                        "rss_end_kb": run.rss_end_kb,
                        "rss_peak_kb": run.rss_peak_kb,
                        "rss_anon_start_kb": run.rss_anon_start_kb,
                        "rss_anon_end_kb": run.rss_anon_end_kb,
                        "rss_anon_peak_kb": run.rss_anon_peak_kb,
                        "message": run.message,
                    })
                })
                .collect();
            json!({
                "name": entry.name,
                "path": entry.path.display().to_string(),
                "workers": entry.workers,
                "status": entry.status.as_str(),
                "setup_error": entry.setup_error,
                "summary": {
                    "rps_median": summary.rps_median,
                    "rps_min": summary.rps_min,
                    "rps_max": summary.rps_max,
                    "p50_us_median": summary.p50_us_median,
                    "p99_us_median": summary.p99_us_median,
                    "rss_peak_kb": summary.rss_peak_kb,
                    "rss_anon_peak_kb": entry.runs.iter().filter_map(|run| run.rss_anon_peak_kb).max(),
                    "successful_runs": summary.successful_runs,
                    "total_runs": summary.total_runs,
                },
                "runs": runs,
            })
        })
        .collect();
    let bins: Vec<Value> = report
        .config
        .bins
        .iter()
        .map(|bin| {
            json!({
                "name": bin.name,
                "path": bin.path.display().to_string(),
            })
        })
        .collect();
    let value = json!({
        "schema_version": 1,
        "generated_unix_ms": report.generated_unix_ms,
        "wall_ms": report.wall_ms,
        "client": report.client.map(|client| client.as_str()),
        "config": {
            "bins": bins,
            "runs": report.config.runs,
            "addr": report.config.addr,
            "port": report.config.port,
            "connections": report.config.connections,
            "duration_s": report.config.duration.as_secs_f64(),
            "workers": report.config.workers,
            "warmup": report.config.warmup,
            "pin_server": report.config.pin_server,
            "pin_client": report.config.pin_client,
            "threads": report.config.threads,
            "dry_run": report.config.dry_run,
            "env_only": report.config.env_only,
        },
        "taskset": report.taskset.as_ref().map(|path| path.display().to_string()),
        "environment": {
            "generated_at_utc": report.environment.generated_at,
            "kernel": report.environment.kernel,
            "rustc": report.environment.rustc,
            "cpu_model": report.environment.cpu_model,
            "cpu_count": report.environment.cpu_count,
            "versions": report.environment.versions,
            "loadavg_start": report.environment.loadavg_start.as_ref().map(|load| json!({
                "load1": load.load1,
                "load5": load.load5,
                "load15": load.load15,
                "running": load.running,
                "total": load.total,
            })),
            "loadavg_end": report.environment.loadavg_end.as_ref().map(|load| json!({
                "load1": load.load1,
                "load5": load.load5,
                "load15": load.load15,
                "running": load.running,
                "total": load.total,
            })),
            "noise_status": report.environment.noise_status.as_str(),
            "noise_reason": report.environment.noise_reason,
        },
        "warnings": report.warnings,
        "entries": entries,
    });
    serde_json::to_string_pretty(&value)
}
