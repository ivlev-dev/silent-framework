use std::fmt;
use std::net::{Shutdown as StdShutdown, SocketAddr};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};

use crate::error::{Error, Result};
use crate::op::IoOp;
use crate::tcp::addr;

pub struct TcpStream {
    fd: OwnedFd,
}

impl TcpStream {
    pub(crate) fn from_owned(fd: OwnedFd) -> Result<Self> {
        addr::set_nonblocking(fd.as_raw_fd())?;
        addr::set_nodelay(fd.as_raw_fd())?;
        Ok(Self { fd })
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

    pub async fn read(&self, buffer: &mut [u8]) -> Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        IoOp::read(self.fd.as_raw_fd(), buffer)?.await
    }

    pub async fn write(&self, buffer: &[u8]) -> Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        IoOp::write(self.fd.as_raw_fd(), buffer)?.await
    }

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

    pub async fn shutdown(&self, how: StdShutdown) -> Result<()> {
        let how = match how {
            StdShutdown::Read => libc::SHUT_RD,
            StdShutdown::Write => libc::SHUT_WR,
            StdShutdown::Both => libc::SHUT_RDWR,
        };
        IoOp::shutdown(self.fd.as_raw_fd(), how)?.await.map(|_| ())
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
