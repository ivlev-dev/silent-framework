use std::mem::size_of;
use std::ptr;

const ECN_MASK: u8 = 0x03;
const ALIGN: usize = size_of::<libc::size_t>();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EcnCodepoint {
    #[default]
    NotEct,
    Ect1,
    Ect0,
    Ce,
}

impl EcnCodepoint {
    pub const fn from_bits(bits: u8) -> Self {
        match bits & ECN_MASK {
            0b01 => Self::Ect1,
            0b10 => Self::Ect0,
            0b11 => Self::Ce,
            _ => Self::NotEct,
        }
    }

    pub const fn bits(self) -> u8 {
        match self {
            Self::NotEct => 0b00,
            Self::Ect1 => 0b01,
            Self::Ect0 => 0b10,
            Self::Ce => 0b11,
        }
    }

    pub const fn is_ect(self) -> bool {
        matches!(self, Self::Ect0 | Self::Ect1)
    }
}

const fn align(length: usize) -> usize {
    (length + ALIGN - 1) & !(ALIGN - 1)
}

pub(crate) fn encode(control: &mut [u8], ipv6: bool, ecn: EcnCodepoint) -> Option<usize> {
    let header = size_of::<libc::cmsghdr>();
    let data_offset = align(header);
    let length = data_offset + size_of::<libc::c_int>();
    let space = align(length);
    let buffer = control.get_mut(..space)?;
    buffer.fill(0);
    let (level, kind) = if ipv6 {
        (libc::IPPROTO_IPV6, libc::IPV6_TCLASS)
    } else {
        (libc::IPPROTO_IP, libc::IP_TOS)
    };
    let header_value = libc::cmsghdr {
        cmsg_len: length,
        cmsg_level: level,
        cmsg_type: kind,
    };
    // SAFETY: `buffer` is at least `space` bytes, which covers the aligned header
    // and the payload; both writes are unaligned because the buffer has byte alignment.
    unsafe {
        ptr::write_unaligned(buffer.as_mut_ptr().cast::<libc::cmsghdr>(), header_value);
        ptr::write_unaligned(
            buffer.as_mut_ptr().add(data_offset).cast::<libc::c_int>(),
            libc::c_int::from(ecn.bits()),
        );
    }
    Some(space)
}

pub(crate) fn decode(control: &[u8]) -> Option<EcnCodepoint> {
    let header_len = size_of::<libc::cmsghdr>();
    let data_offset = align(header_len);
    let int_len = size_of::<libc::c_int>();
    let mut offset = 0usize;
    while offset.checked_add(header_len)? <= control.len() {
        // SAFETY: the bounds check above guarantees a full header is readable;
        // the read is unaligned because the control buffer has byte alignment.
        let header =
            unsafe { ptr::read_unaligned(control.as_ptr().add(offset).cast::<libc::cmsghdr>()) };
        let length = header.cmsg_len;
        if length < header_len || offset.checked_add(length)? > control.len() {
            return None;
        }
        let data = offset.checked_add(data_offset)?;
        if header.cmsg_level == libc::IPPROTO_IP && header.cmsg_type == libc::IP_TOS {
            if length > data_offset {
                // SAFETY: `length` covers the data offset plus one byte inside `control`.
                let value = unsafe { *control.as_ptr().add(data) };
                return Some(EcnCodepoint::from_bits(value));
            }
        } else if header.cmsg_level == libc::IPPROTO_IPV6
            && header.cmsg_type == libc::IPV6_TCLASS
            && length >= data_offset + int_len
        {
            // SAFETY: `length` covers the data offset plus a full `int`; the read is unaligned.
            let value =
                unsafe { ptr::read_unaligned(control.as_ptr().add(data).cast::<libc::c_int>()) };
            return Some(EcnCodepoint::from_bits(value as u8));
        }
        let advance = align(length);
        if advance == 0 {
            return None;
        }
        offset = offset.checked_add(advance)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codepoint_bits_roundtrip() {
        let cases = [
            (0b00u8, EcnCodepoint::NotEct),
            (0b01, EcnCodepoint::Ect1),
            (0b10, EcnCodepoint::Ect0),
            (0b11, EcnCodepoint::Ce),
        ];
        for (bits, codepoint) in cases {
            assert_eq!(EcnCodepoint::from_bits(bits), codepoint);
            assert_eq!(codepoint.bits(), bits);
        }
        assert_eq!(EcnCodepoint::from_bits(0b1111_0110), EcnCodepoint::Ect0);
        assert!(EcnCodepoint::Ect1.is_ect());
        assert!(!EcnCodepoint::Ce.is_ect());
    }

    #[test]
    fn encode_decode_ipv4_and_ipv6() {
        for ipv6 in [false, true] {
            for ecn in [
                EcnCodepoint::NotEct,
                EcnCodepoint::Ect1,
                EcnCodepoint::Ect0,
                EcnCodepoint::Ce,
            ] {
                let mut control = [0u8; 256];
                let used = encode(&mut control, ipv6, ecn).expect("кодирование cmsg");
                assert_eq!(used, 24);
                assert_eq!(decode(&control[..used]), Some(ecn));
                assert_eq!(decode(&control), Some(ecn));
            }
        }
    }

    #[test]
    fn decode_rejects_truncated_and_empty_control() {
        assert_eq!(decode(&[]), None);
        assert_eq!(decode(&[0u8; 4]), None);
        let mut control = [0u8; 256];
        let used = encode(&mut control, false, EcnCodepoint::Ect0).expect("кодирование cmsg");
        assert_eq!(
            decode(&control[..std::mem::size_of::<libc::cmsghdr>()]),
            None
        );
        control[..size_of::<libc::size_t>()].copy_from_slice(&usize::MAX.to_ne_bytes());
        assert_eq!(decode(&control[..used]), None);
    }

    #[test]
    fn decode_skips_unknown_control_message() {
        let mut control = [0u8; 256];
        let used = encode(&mut control, true, EcnCodepoint::Ce).expect("кодирование cmsg");
        let header = size_of::<libc::cmsghdr>();
        let data_offset = align(header);
        let unknown_len = data_offset + 8;
        let mut buffer = Vec::with_capacity(align(unknown_len) + used);
        buffer.resize(align(unknown_len), 0);
        // SAFETY: the synthetic buffer has room for a header and payload.
        unsafe {
            ptr::write_unaligned(
                buffer.as_mut_ptr().cast::<libc::cmsghdr>(),
                libc::cmsghdr {
                    cmsg_len: unknown_len,
                    cmsg_level: libc::SOL_SOCKET,
                    cmsg_type: libc::SCM_RIGHTS,
                },
            );
        }
        buffer.extend_from_slice(&control[..used]);
        assert_eq!(decode(&buffer), Some(EcnCodepoint::Ce));
    }
}
