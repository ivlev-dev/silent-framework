use std::io;
use std::mem::size_of;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::fd::RawFd;

pub(crate) fn peer_addr(fd: RawFd) -> io::Result<SocketAddr> {
    sockname(fd, true)
}

pub(crate) fn local_addr(fd: RawFd) -> io::Result<SocketAddr> {
    sockname(fd, false)
}

pub(crate) fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl is called with a valid descriptor and checked immediately.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: same descriptor, only the O_NONBLOCK bit is added.
    let result = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn set_nodelay(fd: RawFd) -> io::Result<()> {
    let enabled: libc::c_int = 1;
    // SAFETY: enabled is a valid c_int of the declared size for TCP_NODELAY.
    let result = unsafe {
        libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_NODELAY,
            (&enabled as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn convert(
    storage: &libc::sockaddr_storage,
    len: libc::socklen_t,
) -> Option<SocketAddr> {
    match storage.ss_family as libc::c_int {
        libc::AF_INET => {
            if (len as usize) < size_of::<libc::sockaddr_in>() {
                return None;
            }
            // SAFETY: the family is AF_INET and the buffer is at least sockaddr_in sized.
            let address = unsafe {
                &*((storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in>())
            };
            let ip = Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr));
            let port = u16::from_be(address.sin_port);
            Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
        }
        libc::AF_INET6 => {
            if (len as usize) < size_of::<libc::sockaddr_in6>() {
                return None;
            }
            // SAFETY: the family is AF_INET6 and the buffer is at least sockaddr_in6 sized.
            let address = unsafe {
                &*((storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in6>())
            };
            let ip = Ipv6Addr::from(address.sin6_addr.s6_addr);
            let port = u16::from_be(address.sin6_port);
            Some(SocketAddr::V6(SocketAddrV6::new(
                ip,
                port,
                u32::from_be(address.sin6_flowinfo),
                address.sin6_scope_id,
            )))
        }
        _ => None,
    }
}

pub(crate) fn to_storage(address: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    let mut storage = zeroed_storage();
    match address {
        SocketAddr::V4(value) => {
            // SAFETY: storage is large enough for sockaddr_in and is reinterpreted in place.
            let target = unsafe {
                &mut *((&mut storage as *mut libc::sockaddr_storage).cast::<libc::sockaddr_in>())
            };
            target.sin_family = libc::AF_INET as libc::sa_family_t;
            target.sin_port = value.port().to_be();
            target.sin_addr.s_addr = u32::from_be_bytes(value.ip().octets()).to_be();
            (storage, size_of::<libc::sockaddr_in>() as libc::socklen_t)
        }
        SocketAddr::V6(value) => {
            // SAFETY: storage is large enough for sockaddr_in6 and is reinterpreted in place.
            let target = unsafe {
                &mut *((&mut storage as *mut libc::sockaddr_storage).cast::<libc::sockaddr_in6>())
            };
            target.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            target.sin6_port = value.port().to_be();
            target.sin6_flowinfo = value.flowinfo().to_be();
            target.sin6_addr.s6_addr = value.ip().octets();
            target.sin6_scope_id = value.scope_id();
            (storage, size_of::<libc::sockaddr_in6>() as libc::socklen_t)
        }
    }
}

fn zeroed_storage() -> libc::sockaddr_storage {
    // SAFETY: sockaddr_storage is a plain data type where all-zero is a valid value.
    unsafe { std::mem::zeroed() }
}

fn sockname(fd: RawFd, peer: bool) -> io::Result<SocketAddr> {
    let mut storage = zeroed_storage();
    let mut len = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: storage is writable for its full size and len describes that size.
    let result = unsafe {
        if peer {
            libc::getpeername(
                fd,
                (&mut storage as *mut libc::sockaddr_storage).cast(),
                &mut len,
            )
        } else {
            libc::getsockname(
                fd,
                (&mut storage as *mut libc::sockaddr_storage).cast(),
                &mut len,
            )
        }
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    convert(&storage, len).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "неподдерживаемый формат адреса сокета",
        )
    })
}
