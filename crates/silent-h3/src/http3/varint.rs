use crate::http3::error::{Error, Result};

pub const MAX_VARINT: u64 = (1u64 << 62) - 1;

pub fn encoded_varint_len(value: u64) -> Result<usize> {
    if value > MAX_VARINT {
        return Err(Error::VarintOverflow);
    }
    Ok(match value {
        0..=0x3f => 1,
        0x40..=0x3fff => 2,
        0x4000..=0x3fff_ffff => 4,
        _ => 8,
    })
}

pub fn encode_varint(value: u64, out: &mut Vec<u8>) -> Result<()> {
    match encoded_varint_len(value)? {
        1 => out.push(value as u8),
        2 => {
            out.push(((value >> 8) as u8) | 0x40);
            out.push(value as u8);
        }
        4 => {
            out.push(((value >> 24) as u8) | 0x80);
            out.push((value >> 16) as u8);
            out.push((value >> 8) as u8);
            out.push(value as u8);
        }
        _ => {
            out.push(((value >> 56) as u8) | 0xc0);
            out.push((value >> 48) as u8);
            out.push((value >> 40) as u8);
            out.push((value >> 32) as u8);
            out.push((value >> 24) as u8);
            out.push((value >> 16) as u8);
            out.push((value >> 8) as u8);
            out.push(value as u8);
        }
    }
    Ok(())
}

pub fn decode_varint(input: &[u8]) -> Result<(u64, usize)> {
    let first = *input.first().ok_or(Error::Incomplete)?;
    let length = 1usize << (first >> 6);
    if input.len() < length {
        return Err(Error::Incomplete);
    }
    let mut value = u64::from(first & 0x3f);
    for byte in input.iter().take(length).skip(1) {
        value = (value << 8) | u64::from(*byte);
    }
    Ok((value, length))
}
