use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use silent_io::spawn_blocking;

use crate::postgres::error::PgError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SslMode {
    #[default]
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl SslMode {
    pub fn parse(value: &str) -> Result<Self, PgError> {
        match value {
            "disable" => Ok(Self::Disable),
            "prefer" => Ok(Self::Prefer),
            "require" => Ok(Self::Require),
            "verify-ca" | "verify_ca" => Ok(Self::VerifyCa),
            "verify-full" | "verify_full" => Ok(Self::VerifyFull),
            _ => Err(PgError::Config("неизвестный sslmode")),
        }
    }

    pub(crate) fn verifies_certificate(self) -> bool {
        matches!(self, Self::VerifyCa | Self::VerifyFull)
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
    pub ssl_root_cert: Option<PathBuf>,
    pub ssl_client_cert: Option<(PathBuf, PathBuf)>,
    pub ssl_server_name: Option<String>,
    pub connect_timeout: Option<Duration>,
    pub startup_timeout: Option<Duration>,
    pub statement_timeout: Option<Duration>,
    pub application_name: String,
    pub address: Option<SocketAddr>,
    pub allow_legacy_auth: bool,
    pub sslmode_explicit: bool,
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
            ssl_root_cert: None,
            ssl_client_cert: None,
            ssl_server_name: None,
            connect_timeout: None,
            startup_timeout: None,
            statement_timeout: None,
            application_name: "silent-app-orm".to_owned(),
            address: None,
            allow_legacy_auth: false,
            sslmode_explicit: false,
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
        self.sslmode_explicit = true;
        self
    }

    pub fn ssl_root_cert(mut self, path: impl AsRef<Path>) -> Self {
        self.ssl_root_cert = Some(path.as_ref().to_path_buf());
        self
    }

    pub fn ssl_client_cert(mut self, certificate: impl AsRef<Path>, key: impl AsRef<Path>) -> Self {
        self.ssl_client_cert = Some((
            certificate.as_ref().to_path_buf(),
            key.as_ref().to_path_buf(),
        ));
        self
    }

    pub fn ssl_server_name(mut self, name: impl Into<String>) -> Self {
        self.ssl_server_name = Some(name.into());
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    pub fn startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = Some(timeout);
        self
    }

    pub fn statement_timeout(mut self, timeout: Duration) -> Self {
        self.statement_timeout = Some(timeout);
        self
    }

    pub fn address(mut self, address: SocketAddr) -> Self {
        self.address = Some(address);
        self
    }

    pub fn allow_legacy_auth(mut self, value: bool) -> Self {
        self.allow_legacy_auth = value;
        self
    }

    /// Включает TLS по умолчанию для не-loopback хостов, если `sslmode`
    /// не задан явно. Явный `SslMode::Disable` остаётся явным отказом.
    pub fn effective_sslmode(&self) -> SslMode {
        if self.sslmode_explicit || self.sslmode != SslMode::Disable {
            return self.sslmode;
        }
        if host_is_loopback(&self.host) {
            SslMode::Disable
        } else {
            SslMode::Require
        }
    }

    pub fn application_name(mut self, name: impl Into<String>) -> Self {
        self.application_name = name.into();
        self
    }

    /// Синхронный резолв адреса. `getaddrinfo` блокирует вызывающий поток;
    /// в асинхронном коде используйте [`PgConfig::resolve_async`].
    pub fn resolve(&self) -> Result<SocketAddr, PgError> {
        if let Some(address) = self.address {
            return Ok(address);
        }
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

    /// Резолв адреса без блокировки reactor-потока: `getaddrinfo` выполняется
    /// в пуле [`silent_io::spawn_blocking`]. Заданный `address` возвращается сразу.
    pub async fn resolve_async(&self) -> Result<SocketAddr, PgError> {
        if let Some(address) = self.address {
            return Ok(address);
        }
        if let Ok(ip) = self.host.parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, self.port));
        }
        let host = self.host.clone();
        let port = self.port;
        let addresses = spawn_blocking(move || (host.as_str(), port).to_socket_addrs())
            .await
            .map_err(|_| PgError::Config("не удалось разрешить адрес сервера"))?;
        addresses
            .into_iter()
            .next()
            .ok_or(PgError::Config("хост не вернул ни одного адреса"))
    }
}

fn host_is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .map(|address| address.is_loopback())
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssl_mode_parses_libpq_names() {
        assert!(matches!(SslMode::parse("disable"), Ok(SslMode::Disable)));
        assert!(matches!(SslMode::parse("prefer"), Ok(SslMode::Prefer)));
        assert!(matches!(SslMode::parse("require"), Ok(SslMode::Require)));
        assert!(matches!(SslMode::parse("verify-ca"), Ok(SslMode::VerifyCa)));
        assert!(matches!(
            SslMode::parse("verify-full"),
            Ok(SslMode::VerifyFull)
        ));
        assert!(SslMode::parse("on").is_err());
    }

    #[test]
    fn sslmode_requires_tls_for_remote_hosts_by_default() {
        let local = PgConfig::new("user", "db");
        assert_eq!(local.effective_sslmode(), SslMode::Disable);
        let remote = PgConfig::new("user", "db").host("db.example.com");
        assert_eq!(remote.effective_sslmode(), SslMode::Require);
        let explicit = PgConfig::new("user", "db")
            .host("db.example.com")
            .sslmode(SslMode::Disable);
        assert_eq!(explicit.effective_sslmode(), SslMode::Disable);
    }

    #[test]
    fn legacy_auth_is_disabled_by_default() {
        let config = PgConfig::new("user", "db");
        assert!(!config.allow_legacy_auth);
        assert!(config.allow_legacy_auth(true).allow_legacy_auth);
    }

    #[test]
    fn address_overrides_host_without_dns() {
        let address: SocketAddr = "127.0.0.1:6543".parse().unwrap();
        let config = PgConfig::new("user", "db")
            .host("unresolvable.invalid")
            .address(address);
        assert_eq!(config.resolve().unwrap(), address);
        assert_eq!(
            silent_io::block_on(config.resolve_async())
                .unwrap()
                .unwrap(),
            address
        );
    }

    #[test]
    fn resolve_async_uses_resolver_pool_for_hostname() {
        let config = PgConfig::new("user", "db").host("localhost");
        let address = silent_io::block_on(config.resolve_async())
            .unwrap()
            .unwrap();
        assert_eq!(address.port(), 5432);
    }

    #[test]
    fn tls_builders_store_options() {
        let config = PgConfig::new("user", "db")
            .sslmode(SslMode::VerifyFull)
            .ssl_root_cert("/etc/ssl/root.pem")
            .ssl_client_cert("/etc/ssl/client.pem", "/etc/ssl/client.key")
            .ssl_server_name("db.internal");
        assert_eq!(config.sslmode, SslMode::VerifyFull);
        assert_eq!(
            config.ssl_root_cert.as_deref(),
            Some(Path::new("/etc/ssl/root.pem"))
        );
        assert_eq!(
            config.ssl_client_cert,
            Some((
                PathBuf::from("/etc/ssl/client.pem"),
                PathBuf::from("/etc/ssl/client.key")
            ))
        );
        assert_eq!(config.ssl_server_name.as_deref(), Some("db.internal"));
    }
}
