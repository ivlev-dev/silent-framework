use std::fmt;
use std::net::SocketAddr;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};

use socket2::{Domain, Protocol, Socket, Type};

use crate::ecn::EcnCodepoint;
use crate::error::{Error, Result};
use crate::op::IoOp;
use crate::udp::msg::{RecvMessage, SendMessage};

pub struct UdpSocket {
    fd: OwnedFd,
    local: SocketAddr,
}

impl UdpSocket {
    pub fn bind(address: SocketAddr) -> Result<Self> {
        let domain = if address.is_ipv4() {
            Domain::IPV4
        } else {
            Domain::IPV6
        };
        let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
        if address.is_ipv6() {
            socket.set_only_v6(true)?;
            socket.set_recv_tclass_v6(true)?;
        } else {
            socket.set_recv_tos_v4(true)?;
        }
        socket.set_nonblocking(true)?;
        socket.bind(&address.into())?;
        let local = socket.local_addr()?.as_socket().ok_or(Error::InvalidInput(
            "не удалось определить локальный адрес сокета",
        ))?;
        Ok(Self {
            fd: socket.into(),
            local,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub async fn recv_from(&self, buffer: &mut [u8]) -> Result<(usize, SocketAddr)> {
        let (length, source, _) = self.recv_from_ecn(buffer).await?;
        Ok((length, source))
    }

    pub async fn recv_from_ecn(
        &self,
        buffer: &mut [u8],
    ) -> Result<(usize, SocketAddr, Option<EcnCodepoint>)> {
        let mut message = RecvMessage::new(buffer);
        let length = IoOp::recv_msg(self.fd.as_raw_fd(), message.pointer())?.await?;
        let source = message.source()?;
        Ok((length, source, message.ecn()))
    }

    pub async fn send_to(&self, buffer: &[u8], target: SocketAddr) -> Result<usize> {
        self.send_to_ecn(buffer, target, EcnCodepoint::NotEct).await
    }

    pub async fn send_to_ecn(
        &self,
        buffer: &[u8],
        target: SocketAddr,
        ecn: EcnCodepoint,
    ) -> Result<usize> {
        let mut message = SendMessage::new(buffer, target, Some(ecn));
        IoOp::send_msg(self.fd.as_raw_fd(), message.pointer())?.await
    }
}

impl AsFd for UdpSocket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl AsRawFd for UdpSocket {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl fmt::Debug for UdpSocket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UdpSocket")
            .field("addr", &self.local)
            .field("fd", &self.fd.as_raw_fd())
            .finish()
    }
}
