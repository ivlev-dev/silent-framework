use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::File;
use crate::error::{Error, Result};
use crate::op::IoOp;

const DEFAULT_MODE: u32 = 0o666;

/// Опции открытия файла.
///
/// Набор повторяет минимально необходимую часть [`std::fs::OpenOptions`]:
/// чтение, запись, создание, усечение и добавление.
#[derive(Clone, Debug)]
pub struct OpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    mode: u32,
}

impl OpenOptions {
    pub fn new() -> Self {
        Self {
            read: false,
            write: false,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
            mode: DEFAULT_MODE,
        }
    }

    pub fn read(mut self, read: bool) -> Self {
        self.read = read;
        self
    }

    pub fn write(mut self, write: bool) -> Self {
        self.write = write;
        self
    }

    /// Включает режим добавления в конец; подразумевает запись.
    pub fn append(mut self, append: bool) -> Self {
        self.append = append;
        self
    }

    /// Усекает файл при открытии; требует режима записи.
    pub fn truncate(mut self, truncate: bool) -> Self {
        self.truncate = truncate;
        self
    }

    pub fn create(mut self, create: bool) -> Self {
        self.create = create;
        self
    }

    /// Создаёт файл, завершаясь ошибкой, если он уже существует.
    pub fn create_new(mut self, create_new: bool) -> Self {
        self.create_new = create_new;
        self
    }

    /// Права доступа для создаваемого файла (по умолчанию `0o666`).
    pub fn mode(mut self, mode: u32) -> Self {
        self.mode = mode;
        self
    }

    /// Открывает файл через `io_uring::OpenAt`.
    pub async fn open(&self, path: impl AsRef<Path>) -> Result<File> {
        let flags = self.flags()?;
        let path = CString::new(path.as_ref().as_os_str().as_bytes())
            .map_err(|_| Error::InvalidInput("путь содержит нулевой байт"))?;
        let fd = IoOp::open_at(libc::AT_FDCWD, path.as_ptr(), flags, self.mode)?.await?;
        let fd = libc::c_int::try_from(fd)
            .map_err(|_| Error::InvalidInput("ядро вернуло некорректный дескриптор"))?;
        Ok(File::from_raw_fd(fd))
    }

    fn flags(&self) -> Result<i32> {
        let write = self.write || self.append;
        if self.truncate && !write {
            return Err(Error::InvalidInput(
                "truncate требует режима записи или добавления",
            ));
        }
        let access = match (self.read, write) {
            (true, true) => libc::O_RDWR,
            (false, true) => libc::O_WRONLY,
            _ => libc::O_RDONLY,
        };
        let mut flags = access | libc::O_CLOEXEC | libc::O_NONBLOCK;
        if self.create || self.create_new {
            flags |= libc::O_CREAT;
        }
        if self.create_new {
            flags |= libc::O_EXCL;
        }
        if self.truncate {
            flags |= libc::O_TRUNC;
        }
        if self.append {
            flags |= libc::O_APPEND;
        }
        Ok(flags)
    }
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self::new()
    }
}
