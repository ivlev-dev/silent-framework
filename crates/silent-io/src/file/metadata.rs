use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Метаданные файла, полученные через `Statx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    size: u64,
    mode: u32,
    modified: Option<SystemTime>,
}

impl Metadata {
    pub(crate) fn from_statx(stat: &libc::statx) -> Self {
        let modified = if stat.stx_mask & libc::STATX_MTIME != 0 {
            timestamp(&stat.stx_mtime)
        } else {
            None
        };
        Self {
            size: stat.stx_size,
            mode: u32::from(stat.stx_mode),
            modified,
        }
    }

    /// Размер файла в байтах.
    pub fn len(&self) -> u64 {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    pub fn mode(&self) -> u32 {
        self.mode
    }

    pub fn permissions(&self) -> Permissions {
        Permissions { mode: self.mode }
    }

    pub fn is_file(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFREG
    }

    pub fn is_dir(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFDIR
    }

    /// Время последнего изменения, если ядро вернуло `STATX_MTIME`.
    pub fn modified(&self) -> Option<SystemTime> {
        self.modified
    }
}

/// Права доступа файла.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    mode: u32,
}

impl Permissions {
    pub fn mode(&self) -> u32 {
        self.mode
    }

    pub fn readonly(&self) -> bool {
        self.mode & 0o222 == 0
    }
}

/// Псевдоним [`Metadata`] для явного имени файловых метаданных.
pub type FileMetadata = Metadata;

fn timestamp(value: &libc::statx_timestamp) -> Option<SystemTime> {
    let seconds = u64::try_from(value.tv_sec).ok()?;
    let duration =
        Duration::new(seconds, 0).checked_add(Duration::from_nanos(u64::from(value.tv_nsec)))?;
    UNIX_EPOCH.checked_add(duration)
}
