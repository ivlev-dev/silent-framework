use std::io;
use std::mem::{size_of, MaybeUninit};
use std::net::SocketAddr;

use crate::addr;
use crate::ecn::{self, EcnCodepoint};

pub(crate) const CONTROL_LEN: usize = 256;

pub(crate) struct RecvMessage {
    header: Box<libc::msghdr>,
    _iov: Box<[libc::iovec; 1]>,
    name: Box<libc::sockaddr_storage>,
    control: Box<[u8; CONTROL_LEN]>,
}

impl RecvMessage {
    pub(crate) fn new(buffer: &mut [u8]) -> Self {
        let mut iov = Box::new([libc::iovec {
            iov_base: buffer.as_mut_ptr().cast(),
            iov_len: buffer.len(),
        }]);
        let mut name = Box::new(empty_storage());
        let mut control = Box::new([0u8; CONTROL_LEN]);
        let mut header = Box::new(empty_header());
        header.msg_name = (&mut *name as *mut libc::sockaddr_storage).cast();
        header.msg_namelen = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        header.msg_iov = iov.as_mut_ptr();
        header.msg_iovlen = 1;
        header.msg_control = control.as_mut_ptr().cast();
        header.msg_controllen = CONTROL_LEN;
        Self {
            header,
            _iov: iov,
            name,
            control,
        }
    }

    pub(crate) fn pointer(&mut self) -> *mut libc::msghdr {
        &mut *self.header
    }

    pub(crate) fn source(&self) -> io::Result<SocketAddr> {
        addr::convert(&self.name, self.header.msg_namelen).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "неподдерживаемый формат адреса источника",
            )
        })
    }

    pub(crate) fn ecn(&self) -> Option<EcnCodepoint> {
        ecn::decode(self.control())
    }

    fn control(&self) -> &[u8] {
        &self.control[..self.header.msg_controllen.min(CONTROL_LEN)]
    }
}

pub(crate) struct SendMessage {
    header: Box<libc::msghdr>,
    _iov: Box<[libc::iovec; 1]>,
    _name: Box<libc::sockaddr_storage>,
    _control: Option<Box<[u8; CONTROL_LEN]>>,
}

impl SendMessage {
    pub(crate) fn new(buffer: &[u8], target: SocketAddr, ecn: Option<EcnCodepoint>) -> Self {
        let (storage, name_len) = addr::to_storage(target);
        let mut iov = Box::new([libc::iovec {
            iov_base: buffer.as_ptr().cast_mut().cast(),
            iov_len: buffer.len(),
        }]);
        let mut name = Box::new(storage);
        let mut header = Box::new(empty_header());
        header.msg_name = (&mut *name as *mut libc::sockaddr_storage).cast();
        header.msg_namelen = name_len;
        header.msg_iov = iov.as_mut_ptr();
        header.msg_iovlen = 1;
        let mut control = ecn.map(|codepoint| {
            let mut control = Box::new([0u8; CONTROL_LEN]);
            let length = ecn::encode(&mut control[..], target.is_ipv6(), codepoint).unwrap_or(0);
            (control, length)
        });
        if let Some((control, length)) = control.as_mut() {
            if *length > 0 {
                header.msg_control = control.as_mut_ptr().cast();
                header.msg_controllen = *length;
            }
        }
        Self {
            header,
            _iov: iov,
            _name: name,
            _control: control.map(|(control, _)| control),
        }
    }

    pub(crate) fn pointer(&mut self) -> *const libc::msghdr {
        &*self.header
    }
}

fn empty_header() -> libc::msghdr {
    // SAFETY: msghdr is plain data, all-zero is a valid empty message header.
    unsafe { MaybeUninit::<libc::msghdr>::zeroed().assume_init() }
}

fn empty_storage() -> libc::sockaddr_storage {
    // SAFETY: sockaddr_storage is plain data, all-zero is a valid value.
    unsafe { MaybeUninit::<libc::sockaddr_storage>::zeroed().assume_init() }
}
