use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::report::model::{BenchConfig, BinSpec, ClientKind};

pub const HELP: &str = "\
bench-report — воспроизводимый сравнительный отчёт silent-bench

Usage:
  bench-report --bin name=path [--bin name=path ...] [OPTIONS]

Options:
  --bin <name=path>       сервер для замера; флаг можно повторять
  --runs <N>              число прогонов на каждый сервер (default 3)
  --addr <IP>             адрес прослушивания (default 127.0.0.1)
  --port <PORT>           порт сервера, 0 — свободный (default 0)
  --connections <N>       keep-alive соединений (default 16)
  --duration <SECS>       длительность одного замера в секундах (default 10)
  --workers <N>           WORKERS для сервера (default 1)
  --warmup <N>            warmup для встроенного loadgen (default 1000)
  --pin-server <CPUS>     taskset -c для сервера, например 0 или 0-3
  --pin-client <CPUS>     taskset -c для клиента нагрузки
  --client <MODES>        auto | wrk | loadgen (default auto)
  --threads <N>           потоки wrk (default min(4, connections))
  --loadgen <PATH>        путь к loadgen (default рядом с bench-report)
  --timeout <SECS>        сколько ждать строку `listening on` (default 10)
  --out <DIR>             каталог отчёта (default target/bench-<unix>)
  --dry-run               только старт/стоп серверов, без нагрузки
  --env-only              только окружение и версии, без запуска серверов
  -h, --help              показать эту справку
";

#[derive(Debug, Clone)]
pub enum ParseAction {
    Run(Box<BenchConfig>),
    Help,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn parse_number<T>(name: &str, raw: &str) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    raw.trim()
        .parse()
        .map_err(|error: T::Err| format!("invalid value for --{name}: {raw} ({error})"))
}

fn parse_positive_usize(name: &str, raw: &str) -> Result<usize, String> {
    let value = parse_number::<usize>(name, raw)?;
    if value == 0 {
        return Err(format!("--{name} must be greater than zero"));
    }
    Ok(value)
}

fn parse_seconds(name: &str, raw: &str) -> Result<Duration, String> {
    let seconds: f64 = parse_number(name, raw)?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err(format!("--{name} must be a positive number of seconds"));
    }
    Ok(Duration::from_secs_f64(seconds))
}

fn parse_bin(raw: &str) -> Result<BinSpec, String> {
    let (name, path) = raw
        .split_once('=')
        .ok_or_else(|| format!("--bin expects name=path, got `{raw}`"))?;
    let name = name.trim();
    let path = path.trim();
    if name.is_empty() {
        return Err("--bin name must not be empty".to_string());
    }
    if path.is_empty() {
        return Err(format!("--bin {name}: path must not be empty"));
    }
    Ok(BinSpec {
        name: name.to_string(),
        path: PathBuf::from(path),
    })
}

fn take_value(raw: &[String], index: &mut usize, name: &str) -> Result<String, String> {
    let Some(value) = raw.get(*index + 1) else {
        return Err(format!("missing value for --{name}"));
    };
    *index += 1;
    Ok(value.clone())
}

pub fn parse_args(raw: &[String]) -> Result<ParseAction, String> {
    let mut bins: Vec<BinSpec> = Vec::new();
    let mut runs = 3usize;
    let mut addr = "127.0.0.1".to_string();
    let mut port = 0u16;
    let mut connections = 16usize;
    let mut duration = Duration::from_secs(10);
    let mut workers = 1usize;
    let mut warmup = 1_000u64;
    let mut pin_server: Option<String> = None;
    let mut pin_client: Option<String> = None;
    let mut client = ClientKind::Auto;
    let mut threads = 0usize;
    let mut startup_timeout = Duration::from_secs(10);
    let mut loadgen: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut env_only = false;

    let mut index = 0;
    while index < raw.len() {
        let argument = raw
            .get(index)
            .ok_or_else(|| "internal argument index error".to_string())?;
        if argument == "-h" || argument == "--help" {
            return Ok(ParseAction::Help);
        }
        let stripped = argument
            .strip_prefix("--")
            .ok_or_else(|| format!("unexpected argument: {argument}"))?;
        let (name, inline) = match stripped.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (stripped, None),
        };

        if name == "dry-run" || name == "env-only" || name == "help" {
            match inline.as_deref() {
                None | Some("true") => {}
                Some(_) => return Err(format!("--{name} does not take a value")),
            }
            if name == "help" {
                return Ok(ParseAction::Help);
            }
            if name == "env-only" {
                env_only = true;
            } else {
                dry_run = true;
            }
            index += 1;
            continue;
        }

        let value = match inline {
            Some(value) => value,
            None => take_value(raw, &mut index, name)?,
        };
        match name {
            "bin" => {
                let spec = parse_bin(&value)?;
                if bins.iter().any(|existing| existing.name == spec.name) {
                    return Err(format!("duplicate --bin name: {}", spec.name));
                }
                bins.push(spec);
            }
            "runs" => runs = parse_positive_usize("runs", &value)?,
            "addr" => {
                if value.trim().is_empty() {
                    return Err("--addr must not be empty".to_string());
                }
                addr = value.trim().to_string();
            }
            "port" => port = parse_number::<u16>("port", &value)?,
            "connections" => connections = parse_positive_usize("connections", &value)?,
            "duration" => duration = parse_seconds("duration", &value)?,
            "workers" => workers = parse_positive_usize("workers", &value)?,
            "warmup" => warmup = parse_number::<u64>("warmup", &value)?,
            "pin-server" => {
                let cpus = value.trim();
                if cpus.is_empty() {
                    return Err("--pin-server must not be empty".to_string());
                }
                pin_server = Some(cpus.to_string());
            }
            "pin-client" => {
                let cpus = value.trim();
                if cpus.is_empty() {
                    return Err("--pin-client must not be empty".to_string());
                }
                pin_client = Some(cpus.to_string());
            }
            "client" => {
                client = ClientKind::parse(value.trim()).ok_or_else(|| {
                    format!("invalid value for --client: {value} (expected auto, wrk or loadgen)")
                })?;
            }
            "threads" => threads = parse_number::<usize>("threads", &value)?,
            "loadgen" => loadgen = Some(PathBuf::from(value)),
            "timeout" => startup_timeout = parse_seconds("timeout", &value)?,
            "out" => {
                if value.trim().is_empty() {
                    return Err("--out must not be empty".to_string());
                }
                out_dir = Some(PathBuf::from(value));
            }
            other => return Err(format!("unknown argument: --{other}")),
        }
        index += 1;
    }

    if bins.is_empty() && !env_only {
        return Err("at least one --bin name=path is required".to_string());
    }

    let threads = if threads == 0 {
        connections.clamp(1, 4)
    } else {
        threads
    };
    let out_dir =
        out_dir.unwrap_or_else(|| PathBuf::from(format!("target/bench-{}", now_unix_ms() / 1_000)));

    Ok(ParseAction::Run(Box::new(BenchConfig {
        bins,
        runs,
        addr,
        port,
        connections,
        duration,
        workers,
        warmup,
        pin_server,
        pin_client,
        out_dir,
        client,
        threads,
        startup_timeout,
        loadgen,
        dry_run,
        env_only,
    })))
}
