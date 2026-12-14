use std::error::Error;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SqlState([u8; 5]);

impl SqlState {
    pub const UNIQUE_VIOLATION: Self = Self(*b"23505");
    pub const FOREIGN_KEY_VIOLATION: Self = Self(*b"23503");
    pub const NOT_NULL_VIOLATION: Self = Self(*b"23502");
    pub const CHECK_VIOLATION: Self = Self(*b"23514");
    pub const SYNTAX_ERROR: Self = Self(*b"42601");
    pub const UNDEFINED_TABLE: Self = Self(*b"42P01");
    pub const UNDEFINED_COLUMN: Self = Self(*b"42703");
    pub const SERIALIZATION_FAILURE: Self = Self(*b"40001");

    pub fn parse(value: &[u8]) -> Option<Self> {
        let bytes: [u8; 5] = value.try_into().ok()?;
        Some(Self(bytes))
    }

    pub fn as_str(&self) -> &str {
        match std::str::from_utf8(&self.0) {
            Ok(value) => value,
            Err(_) => "?????",
        }
    }

    pub fn as_bytes(&self) -> &[u8; 5] {
        &self.0
    }
}

impl Default for SqlState {
    fn default() -> Self {
        Self(*b"XX000")
    }
}

impl fmt::Display for SqlState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PgServerError {
    pub severity: String,
    pub code: SqlState,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    pub position: Option<i32>,
}

#[derive(Debug)]
pub enum PgError {
    Io(silent_io::Error),
    Protocol(String),
    Server(PgServerError),
    Authentication(String),
    Config(&'static str),
    Conversion(&'static str),
    Unsupported(&'static str),
    Tls(silent_tls::TlsError),
    TlsUnsupported,
    Closed,
    PoolClosed,
    Timeout,
    Transaction(&'static str),
    ChecksumMismatch {
        version: i64,
        expected: String,
        actual: String,
    },
}

impl PgError {
    pub(crate) fn protocol(message: impl Into<String>) -> Self {
        Self::Protocol(message.into())
    }

    pub fn server_error(&self) -> Option<&PgServerError> {
        match self {
            Self::Server(error) => Some(error),
            _ => None,
        }
    }

    pub fn sql_state(&self) -> Option<SqlState> {
        self.server_error().map(|error| error.code)
    }

    pub fn is_unique_violation(&self) -> bool {
        matches!(self.sql_state(), Some(code) if code == SqlState::UNIQUE_VIOLATION)
    }
}

impl fmt::Display for PgError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "ошибка ввода-вывода: {error}"),
            Self::Protocol(message) => write!(formatter, "нарушение протокола: {message}"),
            Self::Server(error) => write!(
                formatter,
                "ошибка сервера {} ({}): {}",
                error.severity, error.code, error.message
            ),
            Self::Authentication(message) => write!(formatter, "ошибка аутентификации: {message}"),
            Self::Config(message) => write!(formatter, "ошибка конфигурации: {message}"),
            Self::Conversion(message) => write!(formatter, "ошибка преобразования: {message}"),
            Self::Unsupported(feature) => {
                write!(formatter, "функция не поддерживается: {feature}")
            }
            Self::Tls(error) => write!(formatter, "ошибка TLS: {error}"),
            Self::TlsUnsupported => formatter.write_str("TLS не поддерживается"),
            Self::Closed => formatter.write_str("соединение закрыто"),
            Self::PoolClosed => formatter.write_str("пул соединений закрыт"),
            Self::Timeout => formatter.write_str("истекло время ожидания"),
            Self::Transaction(message) => write!(formatter, "ошибка транзакции: {message}"),
            Self::ChecksumMismatch {
                version,
                expected,
                actual,
            } => write!(
                formatter,
                "контрольная сумма миграции {version} не совпадает: ожидалась {expected}, в базе {actual}"
            ),
        }
    }
}

impl Error for PgError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Tls(error) => Some(error),
            _ => None,
        }
    }
}

impl From<silent_io::Error> for PgError {
    fn from(error: silent_io::Error) -> Self {
        Self::Io(error)
    }
}
