//! Packet Number encoding и decoding (RFC 9000 §17.1, Appendix A.2/A.3).

use crate::error::{Error, Result};

pub const MAX_PACKET_NUMBER: u64 = (1u64 << 62) - 1;

pub fn encode(full: u64, largest_acked: Option<u64>) -> Result<(u64, u8)> {
    if full > MAX_PACKET_NUMBER {
        return Err(Error::PacketNumberTooLarge);
    }
    let unacked = match largest_acked {
        Some(largest) if largest >= full => {
            full.checked_add(1).ok_or(Error::PacketNumberTooLarge)?
        }
        Some(largest) => full - largest,
        None => full.checked_add(1).ok_or(Error::PacketNumberTooLarge)?,
    };
    let bits = 64 - unacked.leading_zeros();
    if bits > 32 {
        return Err(Error::PacketNumberEncoding);
    }
    let length = bits.div_ceil(8).clamp(1, 4) as u8;
    let mask = (1u64 << (u32::from(length) * 8)) - 1;
    Ok((full & mask, length))
}

pub fn encode_into(full: u64, largest_acked: Option<u64>, buf: &mut Vec<u8>) -> Result<u8> {
    let (truncated, length) = encode(full, largest_acked)?;
    write(truncated, length, buf)?;
    Ok(length)
}

pub fn write(truncated: u64, length: u8, buf: &mut Vec<u8>) -> Result<()> {
    if !(1..=4).contains(&length) {
        return Err(Error::InvalidPacketNumberLength(length));
    }
    let bits = u32::from(length) * 8;
    if truncated >= 1u64 << bits {
        return Err(Error::PacketNumberTooLarge);
    }
    let bytes = truncated.to_be_bytes();
    buf.extend_from_slice(&bytes[(8 - usize::from(length))..]);
    Ok(())
}

pub fn read(buf: &[u8], length: u8) -> Result<u64> {
    if !(1..=4).contains(&length) {
        return Err(Error::InvalidPacketNumberLength(length));
    }
    let bytes = buf.get(..usize::from(length)).ok_or(Error::UnexpectedEnd)?;
    let mut value = 0u64;
    for byte in bytes {
        value = (value << 8) | u64::from(*byte);
    }
    Ok(value)
}

pub fn decode(largest_pn: u64, truncated: u64, length: u8) -> Result<u64> {
    if largest_pn > MAX_PACKET_NUMBER {
        return Err(Error::PacketNumberTooLarge);
    }
    if !(1..=4).contains(&length) {
        return Err(Error::InvalidPacketNumberLength(length));
    }
    let bits = u32::from(length) * 8;
    let window = 1u64 << bits;
    if truncated >= window {
        return Err(Error::PacketNumberTooLarge);
    }
    let expected = largest_pn
        .checked_add(1)
        .ok_or(Error::PacketNumberTooLarge)?;
    let half_window = window / 2;
    let mask = window - 1;
    let candidate = (expected & !mask) | truncated;
    let decoded = if candidate + half_window <= expected && candidate < (1u64 << 62) - window {
        candidate + window
    } else if candidate > expected + half_window && candidate >= window {
        candidate - window
    } else {
        candidate
    };
    if decoded > MAX_PACKET_NUMBER {
        return Err(Error::PacketNumberTooLarge);
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_9000_a3_vector() {
        assert_eq!(decode(0xa82f_30ea, 0x9b32, 2).expect("decode"), 0xa82f_9b32);
    }

    #[test]
    fn rfc_9000_a2_vector() {
        let (truncated, length) = encode(0xac_5c02, Some(0xab_e8b3)).expect("encode");
        assert_eq!(truncated, 0x5c02);
        assert_eq!(length, 2);
    }

    #[test]
    fn lengths_cover_expected_ranges() {
        assert_eq!(encode(0, None).expect("pn"), (0, 1));
        assert_eq!(encode(254, None).expect("pn"), (254, 1));
        assert_eq!(encode(255, None).expect("pn"), (255, 2));
        assert_eq!(encode(256, None).expect("pn"), (256, 2));
        assert_eq!(encode(0xffff, None).expect("pn"), (0xffff, 3));
        assert_eq!(encode(0x1_0000, None).expect("pn"), (0x1_0000, 3));
        assert_eq!(encode(0xffff_ffff, None), Err(Error::PacketNumberEncoding));
        assert_eq!(encode(0xffff_ffff, Some(0)).expect("pn"), (0xffff_ffff, 4));
    }

    #[test]
    fn encode_never_exceeds_four_bytes() {
        for full in [0, 1, 0xff, 0x1_0000, MAX_PACKET_NUMBER] {
            for largest in [None, Some(full.saturating_sub(1)), Some(full)] {
                match encode(full, largest) {
                    Ok((truncated, length)) => {
                        assert!((1..=4).contains(&length));
                        assert!(truncated < 1u64 << (u32::from(length) * 8));
                    }
                    Err(error) => assert_eq!(error, Error::PacketNumberEncoding),
                }
            }
        }
        assert_eq!(
            encode(MAX_PACKET_NUMBER, Some(0)),
            Err(Error::PacketNumberEncoding)
        );
    }

    #[test]
    fn decode_handles_wrap_up() {
        assert_eq!(decode(0xff, 0x01, 1).expect("decode"), 0x101);
        assert_eq!(decode(0x0100, 0x01, 1).expect("decode"), 0x101);
    }

    #[test]
    fn decode_handles_wrap_down() {
        assert_eq!(decode(0x0100, 0xf0, 1).expect("decode"), 0xf0);
        assert_eq!(decode(0x0200, 0xfe, 1).expect("decode"), 0x1fe);
    }

    #[test]
    fn decode_keeps_high_bits() {
        assert_eq!(
            decode(0x1234_5678_9abc_def0, 0x1234, 2).expect("decode"),
            0x1234_5678_9abd_1234
        );
    }

    #[test]
    fn write_read_roundtrip() {
        for length in 1..=4u8 {
            let value = (1u64 << (u32::from(length) * 8)) - 1;
            let mut buf = Vec::new();
            write(value, length, &mut buf).expect("write");
            assert_eq!(buf.len(), usize::from(length));
            assert_eq!(read(&buf, length).expect("read"), value);
        }
    }

    #[test]
    fn invalid_inputs_rejected() {
        assert_eq!(
            encode(MAX_PACKET_NUMBER + 1, None),
            Err(Error::PacketNumberTooLarge)
        );
        assert_eq!(read(&[0], 0), Err(Error::InvalidPacketNumberLength(0)));
        assert_eq!(read(&[0], 5), Err(Error::InvalidPacketNumberLength(5)));
        assert_eq!(read(&[], 1), Err(Error::UnexpectedEnd));
        assert_eq!(
            write(256, 1, &mut Vec::new()),
            Err(Error::PacketNumberTooLarge)
        );
        assert_eq!(decode(0, 256, 1), Err(Error::PacketNumberTooLarge));
    }

    #[test]
    fn encode_into_matches_encode() {
        let (truncated, length) = encode(0x1234, Some(0x1000)).expect("encode");
        let mut buf = Vec::new();
        assert_eq!(
            encode_into(0x1234, Some(0x1000), &mut buf).expect("encode"),
            length
        );
        assert_eq!(read(&buf, length).expect("read"), truncated);
    }
}
