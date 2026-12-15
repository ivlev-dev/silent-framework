use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const TRACKED_CRATES: [&str; 9] = [
    "hyper",
    "hyper-util",
    "tokio",
    "monoio",
    "glommio-ng",
    "glommio",
    "silent-io",
    "silent-http",
    "silent-httpd",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadAverage {
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub running: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NoiseStatus {
    #[default]
    Unknown,
    Isolated,
    Noisy,
}

impl NoiseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Isolated => "isolated",
            Self::Noisy => "noisy",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Environment {
    pub generated_at: String,
    pub kernel: Option<String>,
    pub rustc: Option<String>,
    pub cpu_model: Option<String>,
    pub cpu_count: Option<usize>,
    pub versions: BTreeMap<String, String>,
    pub loadavg_start: Option<LoadAverage>,
    pub loadavg_end: Option<LoadAverage>,
    pub noise_status: NoiseStatus,
    pub noise_reason: String,
}

impl Environment {
    pub fn capture() -> Self {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0);
        Self {
            generated_at: format_utc(now_ms / 1000),
            kernel: read_trimmed("/proc/sys/kernel/osrelease"),
            rustc: rustc_version(),
            cpu_model: cpu_model(),
            cpu_count: cpu_count(),
            versions: crate_versions(),
            loadavg_start: read_loadavg(),
            loadavg_end: None,
            noise_status: NoiseStatus::Unknown,
            noise_reason: String::new(),
        }
    }

    pub fn finish(&mut self) {
        if self.loadavg_end.is_none() {
            self.loadavg_end = read_loadavg();
        }
        let start = self.loadavg_start.as_ref();
        let end = self.loadavg_end.as_ref();
        let sample = match (start, end) {
            (Some(start), Some(end)) => LoadAverage {
                load1: start.load1.max(end.load1),
                load5: start.load5.max(end.load5),
                load15: start.load15.max(end.load15),
                running: start.running.max(end.running),
                total: start.total.max(end.total),
            },
            (Some(start), None) => start.clone(),
            (None, Some(end)) => end.clone(),
            (None, None) => {
                self.noise_status = NoiseStatus::Unknown;
                self.noise_reason = "loadavg unavailable".to_string();
                return;
            }
        };
        let Some(cpus) = self.cpu_count else {
            self.noise_status = NoiseStatus::Unknown;
            self.noise_reason = format!("cpu count unavailable; load1 max {:.2}", sample.load1);
            return;
        };
        let threshold = (cpus as f64 * 0.25).max(1.0);
        if sample.load1 <= threshold {
            self.noise_status = NoiseStatus::Isolated;
            self.noise_reason = format!(
                "max load1 {:.2} <= {:.2} (0.25 x {cpus} cpus)",
                sample.load1, threshold
            );
        } else {
            self.noise_status = NoiseStatus::Noisy;
            self.noise_reason = format!(
                "max load1 {:.2} > {:.2} (0.25 x {cpus} cpus)",
                sample.load1, threshold
            );
        }
    }

    pub fn is_noisy(&self) -> bool {
        self.noise_status == NoiseStatus::Noisy
    }
}

fn read_trimmed(path: &str) -> Option<String> {
    let value = fs::read_to_string(path).ok()?;
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn rustc_version() -> Option<String> {
    let program = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let output = Command::new(program).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn cpu_model() -> Option<String> {
    let info = fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in info.lines() {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim() == "model name" {
                let model = value.trim();
                if !model.is_empty() {
                    return Some(model.to_string());
                }
            }
        }
    }
    None
}

fn cpu_count() -> Option<usize> {
    if let Ok(info) = fs::read_to_string("/proc/cpuinfo") {
        let count = info
            .lines()
            .filter(|line| {
                line.split_once(':')
                    .is_some_and(|(key, _)| key.trim() == "processor")
            })
            .count();
        if count > 0 {
            return Some(count);
        }
    }
    std::thread::available_parallelism()
        .ok()
        .map(|value| value.get())
}

fn find_cargo_lock() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(current) = std::env::current_dir() {
        candidates.push(current);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.to_path_buf());
        }
    }
    for base in candidates {
        let mut cursor: Option<&Path> = Some(base.as_path());
        while let Some(directory) = cursor {
            let candidate = directory.join("Cargo.lock");
            if candidate.is_file() {
                return Some(candidate);
            }
            cursor = directory.parent();
        }
    }
    None
}

fn parse_lock_versions(lock: &str) -> BTreeMap<String, String> {
    let mut versions = BTreeMap::new();
    let mut current_name: Option<String> = None;
    for line in lock.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("name = \"") {
            current_name = rest.strip_suffix('"').map(str::to_string);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("version = \"") {
            if let (Some(name), Some(version)) = (current_name.take(), rest.strip_suffix('"')) {
                if TRACKED_CRATES.contains(&name.as_str()) {
                    versions.insert(name, version.to_string());
                }
            }
        }
    }
    versions
}

fn crate_versions() -> BTreeMap<String, String> {
    find_cargo_lock()
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|lock| parse_lock_versions(&lock))
        .unwrap_or_default()
}

fn read_loadavg() -> Option<LoadAverage> {
    let raw = fs::read_to_string("/proc/loadavg").ok()?;
    parse_loadavg(&raw)
}

pub fn parse_loadavg(raw: &str) -> Option<LoadAverage> {
    let mut tokens = raw.split_whitespace();
    let load1 = tokens.next()?.parse::<f64>().ok()?;
    let load5 = tokens.next()?.parse::<f64>().ok()?;
    let load15 = tokens.next()?.parse::<f64>().ok()?;
    let processes = tokens.next()?;
    let (running, total) = processes.split_once('/')?;
    Some(LoadAverage {
        load1,
        load5,
        load15,
        running: running.parse().ok()?,
        total: total.parse().ok()?,
    })
}

pub fn format_utc(unix_seconds: u64) -> String {
    let days = (unix_seconds / 86_400) as i64;
    let seconds_of_day = unix_seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = (z - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_loadavg_line() {
        let parsed = parse_loadavg("56.63 22.36 30.34 15/2318 850532\n").expect("loadavg parses");
        assert!((parsed.load1 - 56.63).abs() < 1e-6);
        assert!((parsed.load5 - 22.36).abs() < 1e-6);
        assert!((parsed.load15 - 30.34).abs() < 1e-6);
        assert_eq!(parsed.running, 15);
        assert_eq!(parsed.total, 2318);
    }

    #[test]
    fn rejects_malformed_loadavg() {
        assert!(parse_loadavg("not a loadavg").is_none());
        assert!(parse_loadavg("1.0 2.0 3.0").is_none());
    }

    #[test]
    fn formats_utc_dates() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(1_797_326_884), "2026-12-15T09:28:04Z");
    }

    #[test]
    fn parses_tracked_lock_versions() {
        let lock = "\
[[package]]
name = \"hyper\"
version = \"1.13.1\"

[[package]]
name = \"tokio\"
version = \"1.54.1\"

[[package]]
name = \"serde\"
version = \"1.0.0\"
";
        let versions = parse_lock_versions(lock);
        assert_eq!(versions.get("hyper").map(String::as_str), Some("1.13.1"));
        assert_eq!(versions.get("tokio").map(String::as_str), Some("1.54.1"));
        assert!(!versions.contains_key("serde"));
    }

    #[test]
    fn classifies_noise_from_load_and_cpus() {
        let mut env = Environment {
            cpu_count: Some(8),
            loadavg_start: Some(LoadAverage {
                load1: 0.5,
                load5: 0.4,
                load15: 0.3,
                running: 1,
                total: 100,
            }),
            ..Environment::default()
        };
        env.loadavg_end = env.loadavg_start.clone();
        env.finish();
        assert_eq!(env.noise_status, NoiseStatus::Isolated);

        let mut noisy = Environment {
            cpu_count: Some(8),
            loadavg_start: Some(LoadAverage {
                load1: 12.0,
                load5: 6.0,
                load15: 4.0,
                running: 10,
                total: 100,
            }),
            ..Environment::default()
        };
        noisy.loadavg_end = noisy.loadavg_start.clone();
        noisy.finish();
        assert_eq!(noisy.noise_status, NoiseStatus::Noisy);
        assert!(noisy.is_noisy());
    }

    #[test]
    fn captures_current_environment() {
        let env = Environment::capture();
        assert!(env.generated_at.ends_with('Z'));
        assert!(env.cpu_count.unwrap_or(0) > 0);
    }
}
