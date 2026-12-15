use std::cell::{Cell, RefCell};
use std::fmt;
use std::io::IoSlice;
use std::net::{Shutdown as StdShutdown, SocketAddr};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::rc::Rc;
use std::time::Duration;

use bytes::BufMut;
use socket2::{Domain, Protocol, SockRef, Socket, Type};

use crate::error::{Error, Result};
use crate::op::IoOp;
use crate::tcp::addr;
use crate::tcp::recv::RecvSlot;

/// Минимальный размер буфера, для которого `write_all` пробует `send_zc`.
pub const ZERO_COPY_THRESHOLD: usize = 16 * 1024;
pub const ZERO_COPY_MAX: usize = 1024 * 1024;

const LEGACY_READ_BUF_LIMIT: usize = 16 * 1024;

pub struct TcpStream {
    fd: OwnedFd,
    recv: RefCell<Option<Rc<RecvSlot>>>,
    reading: Cell<bool>,
}

impl TcpStream {
    /// Устанавливает TCP-соединение с `address` через `io_uring`.
    ///
    /// Сокет создаётся неблокирующим; `EINPROGRESS`/`EAGAIN` обрабатываются
    /// ожиданием готовности к записи и повторной попыткой `connect`. Future
    /// отменяема: при дропе ожидающая операция снимается с кольца.
    pub async fn connect(address: SocketAddr) -> Result<Self> {
        Self::connect_inner(address, None).await
    }

    /// Как [`TcpStream::connect`], но с ограничением времени ожидания.
    pub async fn connect_timeout(address: SocketAddr, timeout: Duration) -> Result<Self> {
        Self::connect_inner(address, Some(timeout)).await
    }

    async fn connect_inner(address: SocketAddr, timeout: Option<Duration>) -> Result<Self> {
        let domain = if address.is_ipv4() {
            Domain::IPV4
        } else {
            Domain::IPV6
        };
        let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_nonblocking(true)?;
        let fd: OwnedFd = socket.into();
        let raw = fd.as_raw_fd();
        let (storage, len) = addr::to_storage(address);
        let pointer = (&storage as *const libc::sockaddr_storage).cast::<libc::sockaddr>();
        let future = async { IoOp::connect(raw, pointer, len)?.await };
        match timeout {
            Some(duration) => crate::time::timeout(duration, future).await??,
            None => future.await?,
        };
        Self::from_owned(fd)
    }

    pub(crate) fn from_owned(fd: OwnedFd) -> Result<Self> {
        addr::set_nonblocking(fd.as_raw_fd())?;
        addr::set_nodelay(fd.as_raw_fd())?;
        Ok(Self {
            fd,
            recv: RefCell::new(None),
            reading: Cell::new(false),
        })
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(addr::local_addr(self.fd.as_raw_fd())?)
    }

    pub fn peer_addr(&self) -> Result<SocketAddr> {
        Ok(addr::peer_addr(self.fd.as_raw_fd())?)
    }

    #[cold]
    fn create_recv_slot(&self) -> Result<bool> {
        if self.recv.borrow().is_some() {
            return Ok(true);
        }
        let Some(pool) = crate::runtime::recv_pool() else {
            return Ok(false);
        };
        let slot = RecvSlot::new(self.fd.as_raw_fd(), pool);
        *self.recv.borrow_mut() = Some(slot);
        Ok(true)
    }

    #[inline]
    fn recv_slot(&self) -> Result<Option<Rc<RecvSlot>>> {
        {
            let recv = self.recv.borrow();
            if let Some(slot) = recv.as_ref() {
                return Ok(Some(Rc::clone(slot)));
            }
        }
        if !self.create_recv_slot()? {
            return Ok(None);
        }
        let recv = self.recv.borrow();
        let slot = recv.as_ref().ok_or(Error::Closed)?;
        Ok(Some(Rc::clone(slot)))
    }

    /// Читает не больше `buffer.len()` байт.
    ///
    /// На Linux с поддержкой provided buffers чтение идёт через
    /// multishot-`recv` и общий пул буферов worker'а; данные копируются в
    /// `buffer`, после чего буфер возвращается в пул. Параллельные вызовы
    /// `read`/`read_buf` на одном `TcpStream` не поддерживаются.
    #[inline]
    pub async fn read(&self, buffer: &mut [u8]) -> Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        match self.recv_slot()? {
            Some(slot) => {
                let _guard = ReadGuard::enter(&self.reading)?;
                std::future::poll_fn(|context| RecvSlot::poll_read(&slot, context, buffer)).await
            }
            None => IoOp::read(self.fd.as_raw_fd(), buffer)?.await,
        }
    }

    /// Читает в `BufMut` без промежуточного пользовательского буфера.
    pub async fn read_buf<B: BufMut>(&self, buffer: &mut B) -> Result<usize> {
        self.read_buf_limited(buffer, usize::MAX).await
    }

    /// Читает не больше `limit` байт в `BufMut`.
    #[inline]
    pub async fn read_buf_limited<B: BufMut>(&self, buffer: &mut B, limit: usize) -> Result<usize> {
        if limit == 0 || buffer.remaining_mut() == 0 {
            return Ok(0);
        }
        match self.recv_slot()? {
            Some(slot) => {
                let _guard = ReadGuard::enter(&self.reading)?;
                std::future::poll_fn(|context| {
                    RecvSlot::poll_read_buf_limited(&slot, context, buffer, limit)
                })
                .await
            }
            None => Box::pin(self.read_buf_legacy(buffer, limit)).await,
        }
    }

    pub fn try_read_buf_limited<B: BufMut>(
        &self,
        buffer: &mut B,
        limit: usize,
    ) -> Result<Option<usize>> {
        if limit == 0 || buffer.remaining_mut() == 0 {
            return Ok(Some(0));
        }
        {
            let recv = self.recv.borrow();
            if let Some(slot) = recv.as_ref() {
                if !slot.has_buffered() {
                    return Ok(None);
                }
                let _guard = ReadGuard::enter(&self.reading)?;
                return RecvSlot::try_read_buf_limited(slot, buffer, limit).transpose();
            }
        }
        if !self.create_recv_slot()? {
            return Ok(None);
        }
        let recv = self.recv.borrow();
        let slot = recv.as_ref().ok_or(Error::Closed)?;
        if !slot.has_buffered() {
            return Ok(None);
        }
        let _guard = ReadGuard::enter(&self.reading)?;
        RecvSlot::try_read_buf_limited(slot, buffer, limit).transpose()
    }

    #[cold]
    #[inline(never)]
    async fn read_buf_legacy<B: BufMut>(&self, buffer: &mut B, limit: usize) -> Result<usize> {
        let limit = buffer.remaining_mut().min(limit).min(LEGACY_READ_BUF_LIMIT);
        if limit == 0 {
            return Ok(0);
        }
        let mut scratch = [0u8; LEGACY_READ_BUF_LIMIT];
        let read = IoOp::read(self.fd.as_raw_fd(), &mut scratch[..limit])?.await?;
        buffer.put_slice(&scratch[..read]);
        Ok(read)
    }

    #[inline]
    pub async fn write(&self, buffer: &[u8]) -> Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if buffer.len() < ZERO_COPY_THRESHOLD {
            if let Some(written) = self.try_send(buffer)? {
                return Ok(written);
            }
        }
        IoOp::write(self.fd.as_raw_fd(), buffer)?.await
    }

    fn try_send(&self, buffer: &[u8]) -> Result<Option<usize>> {
        let socket = SockRef::from(&self.fd);
        loop {
            match socket.send_with_flags(buffer, libc::MSG_NOSIGNAL) {
                Ok(written) => return Ok(Some(written)),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn try_send_vectored(&self, slices: &[IoSlice<'_>]) -> Result<Option<usize>> {
        let socket = SockRef::from(&self.fd);
        loop {
            match socket.send_vectored_with_flags(slices, libc::MSG_NOSIGNAL) {
                Ok(written) => return Ok(Some(written)),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Записывает буфер целиком.
    ///
    /// Для буферов от [`ZERO_COPY_THRESHOLD`] сначала пробует `send_zc`;
    /// если ядро не поддерживает zero-copy, автоматически переходит на
    /// обычный `write`. Малые ответы всегда пишутся через `write`.
    pub fn try_write_all(&self, buffer: &[u8]) -> Result<Option<usize>> {
        if buffer.is_empty() {
            return Ok(Some(0));
        }
        if buffer.len() >= ZERO_COPY_THRESHOLD {
            return Ok(None);
        }
        let mut remaining = buffer;
        loop {
            if remaining.is_empty() {
                return Ok(Some(buffer.len()));
            }
            match self.try_send(remaining)? {
                Some(0) => return Err(Error::Closed),
                Some(written) => {
                    remaining = &remaining[written.min(remaining.len())..];
                }
                None => {
                    let written = buffer.len() - remaining.len();
                    return Ok((written > 0).then_some(written));
                }
            }
        }
    }

    pub fn try_write_all_vectored(&self, parts: &[&[u8]]) -> Result<Option<usize>> {
        const MAX_VECTORED: usize = 8;
        let total = parts
            .iter()
            .fold(0usize, |sum, part| sum.saturating_add(part.len()));
        if total == 0 {
            return Ok(Some(0));
        }
        if total >= ZERO_COPY_THRESHOLD {
            return Ok(None);
        }
        let mut index = 0usize;
        let mut offset = 0usize;
        let mut written_total = 0usize;
        while index < parts.len() {
            while index < parts.len() && offset >= parts[index].len() {
                index += 1;
                offset = 0;
            }
            if index >= parts.len() {
                break;
            }
            let mut slices = [IoSlice::new(&[]); MAX_VECTORED];
            let mut count = 0usize;
            let mut cursor = index;
            let mut cursor_offset = offset;
            while cursor < parts.len() && count < MAX_VECTORED {
                let data = &parts[cursor][cursor_offset..];
                if !data.is_empty() {
                    slices[count] = IoSlice::new(data);
                    count += 1;
                }
                cursor += 1;
                cursor_offset = 0;
            }
            if count == 0 {
                break;
            }
            let Some(written) = self.try_send_vectored(&slices[..count])? else {
                return Ok((written_total > 0).then_some(written_total));
            };
            if written == 0 {
                return Err(Error::Closed);
            }
            written_total += written;
            let mut remaining = written;
            while remaining > 0 && index < parts.len() {
                let left = parts[index].len() - offset;
                if remaining >= left {
                    remaining -= left;
                    index += 1;
                    offset = 0;
                } else {
                    offset += remaining;
                    remaining = 0;
                }
            }
        }
        Ok(Some(written_total))
    }

    #[inline]
    pub async fn write_all(&self, buffer: &[u8]) -> Result<()> {
        if buffer.len() < ZERO_COPY_THRESHOLD {
            match self.try_write_all(buffer)? {
                Some(written) if written == buffer.len() => return Ok(()),
                Some(written) => {
                    self.write_all_inner(&buffer[written..]).await?;
                    return Ok(());
                }
                None => {
                    self.write_all_inner(buffer).await?;
                    return Ok(());
                }
            }
        }
        if buffer.len() <= ZERO_COPY_MAX && self.write_zero_copy(buffer).await? {
            return Ok(());
        }
        self.write_all_inner(buffer).await
    }

    /// Записывает несколько буферов одним `writev`, повторяя при частичной записи.
    pub async fn write_all_vectored(&self, parts: &[&[u8]]) -> Result<()> {
        const MAX_VECTORED: usize = 8;
        let mut index = 0usize;
        let mut offset = 0usize;
        while index < parts.len() {
            while index < parts.len() && offset >= parts[index].len() {
                index += 1;
                offset = 0;
            }
            if index >= parts.len() {
                break;
            }
            let mut iovecs = [libc::iovec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            }; MAX_VECTORED];
            let mut slices = [IoSlice::new(&[]); MAX_VECTORED];
            let mut count = 0usize;
            let mut total = 0usize;
            let mut cursor = index;
            let mut cursor_offset = offset;
            while cursor < parts.len() && count < MAX_VECTORED {
                let data = &parts[cursor][cursor_offset..];
                if !data.is_empty() {
                    iovecs[count] = libc::iovec {
                        iov_base: data.as_ptr() as *mut libc::c_void,
                        iov_len: data.len(),
                    };
                    slices[count] = IoSlice::new(data);
                    total = total.saturating_add(data.len());
                    count += 1;
                }
                cursor += 1;
                cursor_offset = 0;
            }
            if count == 0 {
                break;
            }
            let written = if total < ZERO_COPY_THRESHOLD {
                match self.try_send_vectored(&slices[..count])? {
                    Some(written) => written,
                    None => IoOp::write_vectored(self.fd.as_raw_fd(), &iovecs[..count])?.await?,
                }
            } else {
                IoOp::write_vectored(self.fd.as_raw_fd(), &iovecs[..count])?.await?
            };
            if written == 0 {
                return Err(Error::Closed);
            }
            let mut remaining = written;
            while remaining > 0 && index < parts.len() {
                let left = parts[index].len() - offset;
                if remaining >= left {
                    remaining -= left;
                    index += 1;
                    offset = 0;
                } else {
                    offset += remaining;
                    remaining = 0;
                }
            }
        }
        Ok(())
    }

    /// Записывает буфер целиком через `send_zc`, если размер достигает
    /// [`ZERO_COPY_THRESHOLD`], иначе обычным `write`.
    ///
    /// Буфер удерживается до получения notification-CQE, поэтому вызывающая
    /// сторона может освободить его сразу после завершения future.
    pub async fn write_all_zero_copy(&self, buffer: &[u8]) -> Result<()> {
        if buffer.len() >= ZERO_COPY_THRESHOLD && self.write_zero_copy(buffer).await? {
            return Ok(());
        }
        self.write_all_inner(buffer).await
    }

    /// Записывает буфер через зарегистрированные в io_uring fixed-буферы.
    ///
    /// Если свободного слота нет или регистрация недоступна, остаток буфера
    /// пишется обычным `write_all_inner`.
    pub async fn write_all_registered(&self, buffer: &[u8]) -> Result<()> {
        if buffer.is_empty() {
            return Ok(());
        }
        let Some(pool) = crate::runtime::fixed_pool() else {
            return self.write_all_inner(buffer).await;
        };
        let mut offset = 0usize;
        while offset < buffer.len() {
            let Some(lease) = pool.try_lease() else {
                return self.write_all_inner(&buffer[offset..]).await;
            };
            let take = lease.capacity().min(buffer.len() - offset);
            if take == 0 {
                drop(lease);
                return self.write_all_inner(&buffer[offset..]).await;
            }
            lease.fill(&buffer[offset..offset + take])?;
            let written =
                IoOp::write_fixed(self.fd.as_raw_fd(), lease.pointer(), take, lease.index())?
                    .await?;
            drop(lease);
            if written == 0 {
                return Err(Error::Closed);
            }
            offset += written.min(take);
        }
        Ok(())
    }

    async fn write_all_inner(&self, mut buffer: &[u8]) -> Result<()> {
        while !buffer.is_empty() {
            let written = self.write(buffer).await?;
            if written == 0 {
                return Err(Error::Closed);
            }
            buffer = &buffer[written..];
        }
        Ok(())
    }

    async fn write_zero_copy(&self, buffer: &[u8]) -> Result<bool> {
        let mut offset = 0usize;
        while offset < buffer.len() {
            let remaining = &buffer[offset..];
            match IoOp::send_zc(self.fd.as_raw_fd(), remaining)?.await {
                Ok(0) => return Err(Error::Closed),
                Ok(written) => offset += written.min(remaining.len()),
                Err(error) if offset == 0 && is_unsupported(&error) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    pub async fn shutdown(&self, how: StdShutdown) -> Result<()> {
        let how = match how {
            StdShutdown::Read => libc::SHUT_RD,
            StdShutdown::Write => libc::SHUT_WR,
            StdShutdown::Both => libc::SHUT_RDWR,
        };
        IoOp::shutdown(self.fd.as_raw_fd(), how)?.await.map(|_| ())
    }
}

impl Drop for TcpStream {
    fn drop(&mut self) {
        if let Some(slot) = self.recv.get_mut().take() {
            slot.cancel();
        }
    }
}

struct ReadGuard<'a> {
    flag: &'a Cell<bool>,
}

impl<'a> ReadGuard<'a> {
    fn enter(flag: &'a Cell<bool>) -> Result<Self> {
        if flag.replace(true) {
            return Err(Error::InvalidInput(
                "параллельное чтение из TcpStream не поддерживается",
            ));
        }
        Ok(Self { flag })
    }
}

impl Drop for ReadGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

fn is_unsupported(error: &Error) -> bool {
    match error {
        Error::Io(inner) => matches!(
            inner.raw_os_error(),
            Some(code)
                if code == libc::EOPNOTSUPP
                    || code == libc::ENOSYS
                    || code == libc::EINVAL
        ),
        _ => false,
    }
}

impl AsFd for TcpStream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl AsRawFd for TcpStream {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl fmt::Debug for TcpStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TcpStream")
            .field("fd", &self.fd.as_raw_fd())
            .finish()
    }
}
