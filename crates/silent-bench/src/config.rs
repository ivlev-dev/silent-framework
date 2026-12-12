use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;

#[derive(Debug, Clone)]
pub enum ConfigError {
    UnknownArgument(String),
    MissingValue(String),
    InvalidValue {
        name: String,
        value: String,
        reason: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownArgument(argument) => write!(f, "unknown argument: {argument}"),
            Self::MissingValue(name) => write!(f, "missing value for --{name}"),
            Self::InvalidValue {
                name,
                value,
                reason,
            } => write!(f, "invalid value for --{name}: {value} ({reason})"),
        }
    }
}

impl Error for ConfigError {}

#[derive(Debug, Clone)]
pub struct Args {
    values: HashMap<String, String>,
}

impl Args {
    pub fn parse(raw: &[String], allowed: &[&str]) -> Result<Self, ConfigError> {
        let mut values = HashMap::new();
        let mut index = 0;
        while index < raw.len() {
            let argument = &raw[index];
            let stripped = argument
                .strip_prefix("--")
                .ok_or_else(|| ConfigError::UnknownArgument(argument.clone()))?;
            let (name, value) = match stripped.split_once('=') {
                Some((name, value)) => (name.to_string(), value.to_string()),
                None => {
                    let value = raw
                        .get(index + 1)
                        .ok_or_else(|| ConfigError::MissingValue(stripped.to_string()))?;
                    index += 1;
                    (stripped.to_string(), value.clone())
                }
            };
            if !allowed.contains(&name.as_str()) {
                return Err(ConfigError::UnknownArgument(format!("--{name}")));
            }
            values.insert(name, value);
            index += 1;
        }
        Ok(Self { values })
    }

    fn get(&self, name: &str) -> Option<String> {
        self.values
            .get(name)
            .cloned()
            .or_else(|| env::var(name.to_ascii_uppercase()).ok())
    }

    fn typed<T>(&self, name: &str, default: &str) -> Result<T, ConfigError>
    where
        T: FromStr,
        T::Err: fmt::Display,
    {
        let raw = self.get(name).unwrap_or_else(|| default.to_string());
        raw.parse()
            .map_err(|error: T::Err| ConfigError::InvalidValue {
                name: name.to_string(),
                value: raw.clone(),
                reason: error.to_string(),
            })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
    pub addr: IpAddr,
    pub port: u16,
}

impl Endpoint {
    pub fn from_env(default_port: u16) -> Result<Self, ConfigError> {
        let raw: Vec<String> = env::args().skip(1).collect();
        let args = Args::parse(
            &raw,
            &[
                "addr",
                "port",
                "connections",
                "requests",
                "warmup",
                "workers",
            ],
        )?;
        Self::from_args(&args, default_port)
    }

    pub fn from_args(args: &Args, default_port: u16) -> Result<Self, ConfigError> {
        let addr = args.typed("addr", "127.0.0.1")?;
        let port = args.typed("port", &default_port.to_string())?;
        Ok(Self { addr, port })
    }

    pub fn socket_addr(self) -> SocketAddr {
        SocketAddr::new(self.addr, self.port)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ServerConfig {
    pub endpoint: Endpoint,
    pub workers: usize,
}

impl ServerConfig {
    pub fn from_env(default_port: u16) -> Result<Self, ConfigError> {
        let raw: Vec<String> = env::args().skip(1).collect();
        let args = Args::parse(&raw, &["addr", "port", "workers"])?;
        Self::from_args(&args, default_port)
    }

    pub fn from_args(args: &Args, default_port: u16) -> Result<Self, ConfigError> {
        let endpoint = Endpoint::from_args(args, default_port)?;
        let workers: usize = args.typed("workers", "1")?;
        if workers == 0 {
            return Err(ConfigError::InvalidValue {
                name: "workers".to_string(),
                value: workers.to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        Ok(Self { endpoint, workers })
    }
}

#[derive(Debug, Clone)]
pub struct LoadConfig {
    pub endpoint: Endpoint,
    pub connections: usize,
    pub requests: u64,
    pub warmup: u64,
    pub duration: Option<f64>,
}

impl LoadConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let raw: Vec<String> = env::args().skip(1).collect();
        let args = Args::parse(
            &raw,
            &[
                "addr",
                "port",
                "connections",
                "requests",
                "warmup",
                "duration",
            ],
        )?;
        let endpoint = Endpoint::from_args(&args, 8080)?;
        let connections: usize = args.typed("connections", "16")?;
        let requests: u64 = args.typed("requests", "100000")?;
        let warmup: u64 = args.typed("warmup", "1000")?;
        let duration = match args.get("duration") {
            Some(raw) => {
                let seconds: f64 =
                    raw.parse::<f64>()
                        .map_err(|error| ConfigError::InvalidValue {
                            name: "duration".to_string(),
                            value: raw.clone(),
                            reason: error.to_string(),
                        })?;
                if !seconds.is_finite() || seconds <= 0.0 {
                    return Err(ConfigError::InvalidValue {
                        name: "duration".to_string(),
                        value: raw,
                        reason: "must be a positive number of seconds".to_string(),
                    });
                }
                Some(seconds)
            }
            None => None,
        };
        if connections == 0 {
            return Err(ConfigError::InvalidValue {
                name: "connections".to_string(),
                value: connections.to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        if requests == 0 {
            return Err(ConfigError::InvalidValue {
                name: "requests".to_string(),
                value: requests.to_string(),
                reason: "must be greater than zero".to_string(),
            });
        }
        Ok(Self {
            endpoint,
            connections,
            requests,
            warmup,
            duration,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_equals_and_separate_values() {
        let parsed = Args::parse(
            &args(&["--addr", "0.0.0.0", "--port=9000"]),
            &["addr", "port"],
        )
        .expect("arguments should parse");
        let endpoint = Endpoint::from_args(&parsed, 0).expect("endpoint should parse");
        assert_eq!(endpoint.port, 9000);
        assert_eq!(endpoint.addr.to_string(), "0.0.0.0");
    }

    #[test]
    fn rejects_unknown_argument() {
        let error = Args::parse(&args(&["--unknown", "1"]), &["port"])
            .expect_err("unknown argument must fail");
        assert!(matches!(error, ConfigError::UnknownArgument(_)));
    }

    #[test]
    fn rejects_missing_value() {
        let error =
            Args::parse(&args(&["--port"]), &["port"]).expect_err("missing value must fail");
        assert!(matches!(error, ConfigError::MissingValue(_)));
    }

    #[test]
    fn rejects_invalid_port() {
        let parsed =
            Args::parse(&args(&["--port=70000"]), &["port"]).expect("arguments should parse");
        let error = Endpoint::from_args(&parsed, 0).expect_err("invalid port must fail");
        assert!(matches!(error, ConfigError::InvalidValue { .. }));
    }

    #[test]
    fn parses_server_workers() {
        let parsed =
            Args::parse(&args(&["--workers=4"]), &["workers"]).expect("arguments should parse");
        let config = ServerConfig::from_args(&parsed, 0).expect("server config should parse");
        assert_eq!(config.workers, 4);
    }

    #[test]
    fn rejects_zero_workers() {
        let parsed =
            Args::parse(&args(&["--workers=0"]), &["workers"]).expect("arguments should parse");
        let error = ServerConfig::from_args(&parsed, 0).expect_err("zero workers must fail");
        assert!(matches!(error, ConfigError::InvalidValue { .. }));
    }
}
