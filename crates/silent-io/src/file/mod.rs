//! Асинхронные файловые операции поверх io_uring.
//!
//! Все операции выполняются через `OpenAt`/`Read`/`Write`/`Fsync`/`Statx`
//! без блокирующих вызовов `std::fs`. Дескриптор файла закрывается
//! синхронно в [`Drop`] (эквивалент io_uring `Close`), поэтому утечки
//! дескрипторов не происходит даже без явного [`File::close`].

mod metadata;
mod options;

use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::rc::Rc;

pub use metadata::{FileMetadata, Metadata, Permissions};
pub use options::OpenOptions;

use crate::error::{Error, Result};
use crate::op::IoOp;

/// Смещение `-1` для `pread`/`pwrite`: использовать текущую позицию файла.
pub(crate) const CURRENT_OFFSET: u64 = u64::MAX;

/// Асинхронный файл, открытый через `io_uring`.
///
/// Тип `!Send`: операции должны выполняться на том же потоке, что и
/// [`Runtime`](crate::Runtime), как и у сетевых типов крейта.
pub struct File {
    fd: RawFd,
    closed: Cell<bool>,
    _not_send: PhantomData<Rc<()>>,
}

impl File {
    /// Открывает файл только для чтения.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        OpenOptions::new().read(true).open(path).await
    }

    /// Создаёт файл, усекая существующий.
    pub async fn create(path: impl AsRef<Path>) -> Result<Self> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .await
    }

    pub(crate) fn from_raw_fd(fd: RawFd) -> Self {
        Self {
            fd,
            closed: Cell::new(false),
            _not_send: PhantomData,
        }
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.fd
    }

    /// Читает в текущую позицию файла и сдвигает её.
    pub async fn read(&self, buffer: &mut [u8]) -> Result<usize> {
        self.read_at_impl(CURRENT_OFFSET, buffer).await
    }

    /// Читает по абсолютному смещению, не меняя позицию файла.
    pub async fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        self.read_at_impl(offset, buffer).await
    }

    async fn read_at_impl(&self, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        IoOp::read_at(self.fd, buffer, offset)?.await
    }

    /// Пишет в текущую позицию файла и сдвигает её.
    pub async fn write(&self, buffer: &[u8]) -> Result<usize> {
        self.write_at_impl(CURRENT_OFFSET, buffer).await
    }

    /// Пишет по абсолютному смещению, не меняя позицию файла.
    pub async fn write_at(&self, offset: u64, buffer: &[u8]) -> Result<usize> {
        self.write_at_impl(offset, buffer).await
    }

    async fn write_at_impl(&self, offset: u64, buffer: &[u8]) -> Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        IoOp::write_at(self.fd, buffer, offset)?.await
    }

    /// Записывает буфер целиком в текущую позицию.
    pub async fn write_all(&self, mut buffer: &[u8]) -> Result<()> {
        while !buffer.is_empty() {
            let written = self.write(buffer).await?;
            if written == 0 {
                return Err(Error::Closed);
            }
            buffer = &buffer[written..];
        }
        Ok(())
    }

    /// Записывает буфер целиком по абсолютному смещению.
    pub async fn write_all_at(&self, offset: u64, mut buffer: &[u8]) -> Result<()> {
        let mut position = offset;
        while !buffer.is_empty() {
            let written = self.write_at(position, buffer).await?;
            if written == 0 {
                return Err(Error::Closed);
            }
            let step = u64::try_from(written)
                .map_err(|_| Error::InvalidInput("размер записи не помещается в u64"))?;
            position = position
                .checked_add(step)
                .ok_or(Error::InvalidInput("смещение записи переполнено"))?;
            buffer = &buffer[written..];
        }
        Ok(())
    }

    /// Возвращает метаданные через `Statx` с `AT_EMPTY_PATH`.
    pub async fn metadata(&self) -> Result<Metadata> {
        let mut stat = Box::new(zeroed_statx());
        IoOp::statx(self.fd, stat.as_mut(), libc::STATX_BASIC_STATS)?.await?;
        Ok(Metadata::from_statx(&stat))
    }

    /// Сбрасывает на диск данные, не трогая метаданные.
    pub async fn sync_data(&self) -> Result<()> {
        IoOp::fsync(self.fd, true)?.await.map(|_| ())
    }

    /// Сбрасывает на диск данные и метаданные.
    pub async fn sync_all(&self) -> Result<()> {
        IoOp::fsync(self.fd, false)?.await.map(|_| ())
    }

    /// Явно закрывает файл, не дожидаясь [`Drop`].
    ///
    /// На Linux дескриптор освобождается даже при ошибке `close(2)`,
    /// поэтому повторного закрытия не происходит.
    pub fn close(mut self) -> Result<()> {
        self.close_inner()
    }

    fn close_inner(&mut self) -> Result<()> {
        if self.closed.replace(true) {
            return Ok(());
        }
        // SAFETY: дескриптор принадлежит этому File и не используется
        // асинхронными операциями: их future'ы заимствуют `&self`, поэтому не
        // могут пережить владельца.
        let result = unsafe { libc::close(self.fd) };
        if result < 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let _ = self.close_inner();
    }
}

impl AsRawFd for File {
    fn as_raw_fd(&self) -> RawFd {
        self.fd
    }
}

impl fmt::Debug for File {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("File")
            .field("fd", &self.fd)
            .field("closed", &self.closed.get())
            .finish()
    }
}

fn zeroed_statx() -> libc::statx {
    // SAFETY: `libc::statx` — C-структура из целочисленных полей и padding,
    // для которой все нули являются корректным значением; при успешном
    // `statx` ядро заполняет её целиком.
    unsafe { std::mem::zeroed() }
}
