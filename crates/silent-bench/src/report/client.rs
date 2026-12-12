use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::report::model::ClientMode;
use crate::report::parse::{parse_loadgen, parse_wrk, ClientMetrics};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    pub fn parse(address: &str) -> Option<Self> {
        let trimmed = address.trim();
        if let Some(rest) = trimmed.strip_prefix('[') {
            let (host, port) = rest.split_once("]:")?;
            return Some(Self {
                host: host.to_string(),
                port: port.parse().ok()?,
            });
        }
        let (host, port) = trimmed.rsplit_once(':')?;
        if host.is_empty() {
            return None;
        }
        Some(Self {
            host: host.to_string(),
            port: port.parse().ok()?,
        })
    }

    pub fn wrk_url(&self) -> String {
        if self.host.contains(':') {
            format!("http://[{}]:{}/", self.host, self.port)
        } else {
            format!("http://{}:{}/", self.host, self.port)
        }
    }
}

pub struct ClientContext<'a> {
    pub mode: ClientMode,
    pub wrk: Option<&'a Path>,
    pub loadgen: Option<&'a Path>,
    pub taskset: Option<&'a Path>,
    pub pin: Option<&'a str>,
    pub connections: usize,
    pub duration: Duration,
    pub threads: usize,
    pub warmup: u64,
}

pub struct ClientRun {
    pub mode: ClientMode,
    pub metrics: ClientMetrics,
    pub output: String,
    pub message: Option<String>,
}

fn seconds(duration: Duration) -> String {
    let value = duration.as_secs_f64();
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn tail(text: &str, limit: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let start = lines.len().saturating_sub(limit);
    lines.get(start..).unwrap_or(&[]).join(" | ")
}

fn base_command(program: &Path, taskset: Option<&Path>, pin: Option<&str>) -> Command {
    match (pin, taskset) {
        (Some(cpus), Some(taskset)) => {
            let mut command = Command::new(taskset);
            command.arg("-c").arg(cpus).arg(program);
            command
        }
        _ => Command::new(program),
    }
}

pub fn run(context: &ClientContext<'_>, endpoint: &Endpoint) -> ClientRun {
    let mut command = match context.mode {
        ClientMode::Wrk => {
            let Some(wrk) = context.wrk else {
                return ClientRun {
                    mode: context.mode,
                    metrics: ClientMetrics::default(),
                    output: String::new(),
                    message: Some("wrk binary not found".to_string()),
                };
            };
            let mut command = base_command(wrk, context.taskset, context.pin);
            command
                .arg(format!("-t{}", context.threads))
                .arg(format!("-c{}", context.connections))
                .arg(format!("-d{}s", seconds(context.duration)))
                .arg("--latency")
                .arg(endpoint.wrk_url());
            command
        }
        ClientMode::Loadgen => {
            let Some(loadgen) = context.loadgen else {
                return ClientRun {
                    mode: context.mode,
                    metrics: ClientMetrics::default(),
                    output: String::new(),
                    message: Some("loadgen binary not found".to_string()),
                };
            };
            let mut command = base_command(loadgen, context.taskset, context.pin);
            command
                .arg("--addr")
                .arg(&endpoint.host)
                .arg("--port")
                .arg(endpoint.port.to_string())
                .arg("--connections")
                .arg(context.connections.to_string())
                .arg("--duration")
                .arg(seconds(context.duration))
                .arg("--warmup")
                .arg(context.warmup.to_string());
            command
        }
    };

    let result = command.output();
    let (output, stderr, success) = match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let success = output.status.success();
            let combined = if stderr.trim().is_empty() {
                stdout
            } else {
                format!("{stdout}\n[stderr]\n{stderr}")
            };
            (combined, stderr, success)
        }
        Err(error) => {
            return ClientRun {
                mode: context.mode,
                metrics: ClientMetrics::default(),
                output: String::new(),
                message: Some(format!("cannot run {}: {error}", context.mode.as_str())),
            };
        }
    };

    let metrics = match context.mode {
        ClientMode::Wrk => parse_wrk(&output),
        ClientMode::Loadgen => parse_loadgen(&output),
    };
    let message = if !success {
        Some(format!(
            "{} exited with an error: {}",
            context.mode.as_str(),
            tail(&stderr, 5)
        ))
    } else if metrics.rps.is_none() {
        Some(format!(
            "{} output has no Requests/sec: {}",
            context.mode.as_str(),
            tail(&output, 5)
        ))
    } else {
        None
    };

    ClientRun {
        mode: context.mode,
        metrics,
        output,
        message,
    }
}

pub fn default_loadgen_path(current_exe: Option<&Path>) -> Option<PathBuf> {
    let directory = current_exe.and_then(|path| path.parent())?;
    let candidate = directory.join("loadgen");
    candidate.is_file().then_some(candidate)
}
