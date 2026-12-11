use std::fmt;
use std::io;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    NoRuntime,
    Closed,
    QueueFull,
    TaskCancelled,
    TimedOut,
    InvalidInput(&'static str),
}

impl Error {
    pub(crate) fn from_raw_os_error(code: i32) -> Self {
        Self::Io(io::Error::from_raw_os_error(code))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "ошибка ввода-вывода: {error}"),
            Self::NoRuntime => formatter.write_str("нет активного runtime silent-io"),
            Self::Closed => formatter.write_str("ресурс закрыт"),
            Self::QueueFull => formatter.write_str("очередь io_uring переполнена"),
            Self::TaskCancelled => formatter.write_str("задача отменена до завершения"),
            Self::TimedOut => formatter.write_str("истекло время ожидания"),
            Self::InvalidInput(reason) => write!(formatter, "некорректный аргумент: {reason}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Io(inner) => inner,
            other => io::Error::other(other),
        }
    }
}
