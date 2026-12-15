use std::path::PathBuf;
use std::time::Duration;

use crate::report::env::Environment;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinSpec {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientKind {
    Auto,
    Wrk,
    Loadgen,
}

impl ClientKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(Self::Auto),
            "wrk" => Some(Self::Wrk),
            "loadgen" => Some(Self::Loadgen),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Wrk => "wrk",
            Self::Loadgen => "loadgen",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientMode {
    Wrk,
    Loadgen,
}

impl ClientMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wrk => "wrk",
            Self::Loadgen => "loadgen",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BenchConfig {
    pub bins: Vec<BinSpec>,
    pub runs: usize,
    pub addr: String,
    pub port: u16,
    pub connections: usize,
    pub duration: Duration,
    pub workers: usize,
    pub warmup: u64,
    pub pin_server: Option<String>,
    pub pin_client: Option<String>,
    pub out_dir: PathBuf,
    pub client: ClientKind,
    pub threads: usize,
    pub startup_timeout: Duration,
    pub loadgen: Option<PathBuf>,
    pub dry_run: bool,
    pub env_only: bool,
}

#[derive(Debug, Clone)]
pub struct RunSample {
    pub index: usize,
    pub client: Option<ClientMode>,
    pub rps: Option<f64>,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    pub duration_ms: Option<f64>,
    pub ok_requests: Option<u64>,
    pub errors: Option<u64>,
    pub rss_start_kb: Option<u64>,
    pub rss_end_kb: Option<u64>,
    pub rss_peak_kb: Option<u64>,
    pub rss_anon_start_kb: Option<u64>,
    pub rss_anon_end_kb: Option<u64>,
    pub rss_anon_peak_kb: Option<u64>,
    pub message: Option<String>,
}

impl RunSample {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            client: None,
            rps: None,
            p50_us: None,
            p99_us: None,
            duration_ms: None,
            ok_requests: None,
            errors: None,
            rss_start_kb: None,
            rss_end_kb: None,
            rss_peak_kb: None,
            rss_anon_start_kb: None,
            rss_anon_end_kb: None,
            rss_anon_peak_kb: None,
            message: None,
        }
    }

    pub fn failed(index: usize, message: String) -> Self {
        let mut sample = Self::new(index);
        sample.message = Some(message);
        sample
    }

    pub fn succeeded(&self) -> bool {
        self.rps.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryStatus {
    Ok,
    Partial,
    Failed,
    Skipped,
    DryRun,
}

impl EntryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::DryRun => "dry-run",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EntryReport {
    pub name: String,
    pub path: PathBuf,
    pub workers: usize,
    pub status: EntryStatus,
    pub setup_error: Option<String>,
    pub runs: Vec<RunSample>,
}

impl EntryReport {
    pub fn new(name: String, path: PathBuf, workers: usize, setup_error: Option<String>) -> Self {
        Self {
            name,
            path,
            workers,
            status: EntryStatus::Failed,
            setup_error,
            runs: Vec::new(),
        }
    }

    pub fn finalize(&mut self, dry_run: bool) {
        if self.setup_error.is_some() {
            self.status = EntryStatus::Skipped;
            return;
        }
        if dry_run {
            let failed = self.runs.iter().any(|run| run.message.is_some());
            self.status = if failed || self.runs.is_empty() {
                EntryStatus::Failed
            } else {
                EntryStatus::DryRun
            };
            return;
        }
        let successful = self.runs.iter().filter(|run| run.succeeded()).count();
        self.status = if successful == 0 {
            EntryStatus::Failed
        } else if successful < self.runs.len() {
            EntryStatus::Partial
        } else {
            EntryStatus::Ok
        };
    }
}

#[derive(Debug, Clone)]
pub struct Report {
    pub generated_unix_ms: u64,
    pub wall_ms: u64,
    pub config: BenchConfig,
    pub client: Option<ClientMode>,
    pub taskset: Option<PathBuf>,
    pub warnings: Vec<String>,
    pub environment: Environment,
    pub entries: Vec<EntryReport>,
}
