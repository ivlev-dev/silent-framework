use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::di::{AppContext, DiError, Injectable};

const SENSITIVE_MARKERS: [&str; 4] = ["secret", "password", "token", "key"];
const REDACTED: &str = "***";

#[derive(Clone, PartialEq)]
pub struct Config {
    entries: Arc<BTreeMap<String, Value>>,
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_map()
            .entries(self.redacted().entries())
            .finish()
    }
}

impl Config {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(BTreeMap::new()),
        }
    }

    pub fn set<V>(mut self, key: impl AsRef<str>, value: V) -> Self
    where
        V: Into<Value>,
    {
        self.set_value(key.as_ref(), value.into());
        self
    }

    pub fn set_value(&mut self, key: &str, value: Value) {
        let key = normalize_key(key);
        if key.is_empty() {
            return;
        }
        Arc::make_mut(&mut self.entries).insert(key, value);
    }

    pub fn with_default<V>(self, key: impl AsRef<str>, value: V) -> Self
    where
        V: Into<Value>,
    {
        let key = normalize_key(key.as_ref());
        if key.is_empty() || self.entries.contains_key(&key) {
            return self;
        }
        let mut config = self;
        config.set_value(&key, value.into());
        config
    }

    pub fn merge(mut self, other: Config) -> Self {
        Arc::make_mut(&mut self.entries).extend(
            other
                .entries
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        self
    }

    pub fn get<T>(&self, key: &str) -> Result<Option<T>, ConfigError>
    where
        T: DeserializeOwned,
    {
        let key = normalize_key(key);
        let Some(value) = self.entries.get(&key) else {
            return Ok(None);
        };
        decode(&key, value).map(Some)
    }

    pub fn require<T>(&self, key: &str) -> Result<T, ConfigError>
    where
        T: DeserializeOwned,
    {
        let normalized = normalize_key(key);
        self.get::<T>(&normalized)?
            .ok_or(ConfigError::Missing(normalized))
    }

    pub fn raw(&self, key: &str) -> Option<&Value> {
        self.entries.get(&normalize_key(key))
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(&normalize_key(key))
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn redacted(&self) -> Config {
        let mut redacted = Config::new();
        for (key, value) in self.entries.iter() {
            let masked = if is_sensitive(key) {
                Value::String(REDACTED.to_owned())
            } else {
                value.clone()
            };
            Arc::make_mut(&mut redacted.entries).insert(key.clone(), masked);
        }
        redacted
    }

    pub fn from_env(prefix: &str) -> Config {
        let prefix = prefix.trim_matches('_');
        let mut config = Config::new();
        for (name, value) in std::env::vars_os() {
            let (Some(name), Some(value)) = (name.to_str(), value.to_str()) else {
                continue;
            };
            let Some(key) = env_key(name, prefix) else {
                continue;
            };
            config.set_value(&key, Value::String(value.to_owned()));
        }
        config
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Config, ConfigError> {
        let path = path.as_ref();
        let contents = std::fs::read_to_string(path).map_err(|error| ConfigError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
        Self::from_json_str_with_path(path, &contents)
    }

    pub(crate) fn from_json_str_with_path(
        path: &Path,
        contents: &str,
    ) -> Result<Config, ConfigError> {
        let value: Value = serde_json::from_str(contents).map_err(|error| ConfigError::Json {
            path: Some(path.to_path_buf()),
            message: error.to_string(),
        })?;
        Self::from_json_with_path(value, Some(path.to_path_buf()))
    }

    pub fn with_file(self, path: impl AsRef<Path>) -> Result<Config, ConfigError> {
        let other = Config::from_file(path)?;
        Ok(self.merge(other))
    }

    pub fn from_json(value: Value) -> Result<Config, ConfigError> {
        Self::from_json_with_path(value, None)
    }

    fn from_json_with_path(value: Value, path: Option<PathBuf>) -> Result<Config, ConfigError> {
        let Value::Object(map) = value else {
            return Err(ConfigError::Json {
                path,
                message: "root value must be a JSON object".to_owned(),
            });
        };
        let mut entries = BTreeMap::new();
        flatten("", &Value::Object(map), &mut entries);
        Ok(Config {
            entries: Arc::new(entries),
        })
    }
}

impl Injectable for Config {
    fn inject(ctx: &AppContext) -> Result<Self, DiError> {
        if let Some(hot) = ctx.resolve_optional_arc::<crate::hot_reload::HotConfig>() {
            return Ok(hot.current());
        }
        ctx.resolve::<Config>()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Missing(String),
    Invalid {
        key: String,
        message: String,
    },
    Io {
        path: PathBuf,
        message: String,
    },
    Json {
        path: Option<PathBuf>,
        message: String,
    },
}

impl ConfigError {
    pub fn missing(key: impl Into<String>) -> Self {
        Self::Missing(key.into())
    }

    pub fn invalid(key: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Invalid {
            key: key.into(),
            message: message.into(),
        }
    }

    pub fn key(&self) -> Option<&str> {
        match self {
            Self::Missing(key) | Self::Invalid { key, .. } => Some(key),
            Self::Io { .. } | Self::Json { .. } => None,
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(key) => write!(formatter, "missing configuration key `{key}`"),
            Self::Invalid { key, message } => {
                write!(
                    formatter,
                    "invalid value for configuration key `{key}`: {message}"
                )
            }
            Self::Io { path, message } => {
                write!(
                    formatter,
                    "failed to read configuration file `{}`: {message}",
                    path.display()
                )
            }
            Self::Json { path, message } => match path {
                Some(path) => write!(formatter, "invalid JSON in `{}`: {message}", path.display()),
                None => write!(formatter, "invalid JSON configuration: {message}"),
            },
        }
    }
}

impl std::error::Error for ConfigError {}

fn decode<T>(key: &str, value: &Value) -> Result<T, ConfigError>
where
    T: DeserializeOwned,
{
    match serde_json::from_value::<T>(value.clone()) {
        Ok(decoded) => Ok(decoded),
        Err(primary) => {
            if let Value::String(text) = value {
                if let Ok(decoded) = serde_json::from_str::<T>(text.trim()) {
                    return Ok(decoded);
                }
                return Err(ConfigError::invalid(key, primary.to_string()));
            }
            Err(ConfigError::invalid(key, primary.to_string()))
        }
    }
}

fn normalize_key(key: &str) -> String {
    key.split('.')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

fn env_key(name: &str, prefix: &str) -> Option<String> {
    let rest = if prefix.is_empty() {
        name
    } else {
        name.strip_prefix(prefix)?.strip_prefix('_')?
    };
    let normalized = rest
        .to_ascii_lowercase()
        .split('_')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(".");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn is_sensitive(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SENSITIVE_MARKERS.iter().any(|marker| key.contains(marker))
}

fn flatten(prefix: &str, value: &Value, entries: &mut BTreeMap<String, Value>) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, nested) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&path, nested, entries);
            }
        }
        other => {
            let key = normalize_key(prefix);
            if !key.is_empty() {
                entries.insert(key, other.clone());
            }
        }
    }
}
