use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use crate::config::{Config, ConfigError};

struct HotState {
    config: Config,
    version: u64,
}

struct SourceState {
    path: Option<PathBuf>,
    contents: Option<Vec<u8>>,
}

#[derive(Clone)]
pub struct HotConfig {
    state: Arc<RwLock<HotState>>,
    source: Arc<Mutex<SourceState>>,
}

impl Default for HotConfig {
    fn default() -> Self {
        Self::new(Config::default())
    }
}

impl fmt::Debug for HotConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.state.read().unwrap_or_else(|error| error.into_inner());
        formatter
            .debug_struct("HotConfig")
            .field("version", &guard.version)
            .field("config", &guard.config)
            .finish()
    }
}

impl HotConfig {
    pub fn new(config: Config) -> Self {
        Self {
            state: Arc::new(RwLock::new(HotState { config, version: 1 })),
            source: Arc::new(Mutex::new(SourceState {
                path: None,
                contents: None,
            })),
        }
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let contents = read_contents(path)?;
        let config = Config::from_json_str_with_path(path, &contents)?;
        Ok(Self {
            state: Arc::new(RwLock::new(HotState { config, version: 1 })),
            source: Arc::new(Mutex::new(SourceState {
                path: Some(path.to_path_buf()),
                contents: Some(contents.into_bytes()),
            })),
        })
    }

    pub fn current(&self) -> Config {
        self.state
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .config
            .clone()
    }

    pub fn version(&self) -> u64 {
        self.state
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .version
    }

    pub fn generation(&self) -> u64 {
        self.version()
    }

    pub fn reload(&self, config: Config) -> u64 {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|error| error.into_inner());
        guard.config = config;
        guard.version += 1;
        guard.version
    }

    pub fn swap(&self, config: Config) -> u64 {
        self.reload(config)
    }

    pub fn reload_from_file(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let path = path.as_ref();
        let contents = read_contents(path)?;
        let config = Config::from_json_str_with_path(path, &contents)?;
        self.reload(config);
        let mut source = self
            .source
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *source = SourceState {
            path: Some(path.to_path_buf()),
            contents: Some(contents.into_bytes()),
        };
        Ok(())
    }

    pub fn reload_if_changed(&self) -> Result<bool, ConfigError> {
        let path = {
            let source = self
                .source
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            source.path.clone()
        };
        let Some(path) = path else {
            return Err(ConfigError::invalid(
                "config",
                "no configuration file is being tracked",
            ));
        };
        self.reload_from_file_if_changed(&path)
    }

    pub fn reload_from_file_if_changed(&self, path: impl AsRef<Path>) -> Result<bool, ConfigError> {
        let path = path.as_ref();
        let contents = read_contents(path)?;
        let mut source = self
            .source
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if source.path.as_deref() == Some(path)
            && source.contents.as_deref() == Some(contents.as_bytes())
        {
            return Ok(false);
        }
        let config = Config::from_json_str_with_path(path, &contents)?;
        self.reload(config);
        *source = SourceState {
            path: Some(path.to_path_buf()),
            contents: Some(contents.into_bytes()),
        };
        Ok(true)
    }

    pub fn tracked_path(&self) -> Option<PathBuf> {
        self.source
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .path
            .clone()
    }
}

fn read_contents(path: &Path) -> Result<String, ConfigError> {
    std::fs::read_to_string(path).map_err(|error| ConfigError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    })
}
