use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use crate::postgres::error::PgError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SslMode {
    #[default]
    Disable,
    Prefer,
    Require,
}

impl SslMode {
    pub fn parse(value: &str) -> Result<Self, PgError> {
        match value {
            "disable" => Ok(Self::Disable),
            "prefer" => Ok(Self::Prefer),
            "require" => Ok(Self::Require),
            _ => Err(PgError::Config("неизвестный sslmode")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    pub database: String,
    pub sslmode: SslMode,
    pub connect_timeout: Option<Duration>,
    pub application_name: String,
}

impl PgConfig {
    pub fn new(user: impl Into<String>, database: impl Into<String>) -> Self {
        Self {
            host: "127.0.0.1".to_owned(),
            port: 5432,
            user: user.into(),
            password: None,
            database: database.into(),
            sslmode: SslMode::Disable,
            connect_timeout: None,
            application_name: "silent-app-orm".to_owned(),
        }
    }

    pub fn host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into();
        self
    }

    pub fn port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = user.into();
        self
    }

    pub fn password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(password.into());
        self
    }

    pub fn database(mut self, database: impl Into<String>) -> Self {
        self.database = database.into();
        self
    }

    pub fn sslmode(mut self, sslmode: SslMode) -> Self {
        self.sslmode = sslmode;
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    pub fn application_name(mut self, name: impl Into<String>) -> Self {
        self.application_name = name.into();
        self
    }

    pub fn resolve(&self) -> Result<SocketAddr, PgError> {
        if let Ok(ip) = self.host.parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, self.port));
        }
        let mut addresses = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|_| PgError::Config("не удалось разрешить адрес сервера"))?;
        addresses
            .next()
            .ok_or(PgError::Config("хост не вернул ни одного адреса"))
    }
}
