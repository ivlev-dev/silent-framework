use crate::error::{Error, Result};

const MAX_PREFIX: u8 = 8;

fn prefix_mask(prefix: u8) -> Result<u64> {
    if !(1..=MAX_PREFIX).contains(&prefix) {
        return Err(Error::InvalidIntegerPrefix(prefix));
    }
    Ok((1u64 << prefix) - 1)
}

pub fn encode_integer(value: u64, prefix: u8, out: &mut Vec<u8>) -> Result<()> {
    encode_integer_prefixed(value, prefix, 0, out)
}

pub fn encode_integer_prefixed(
    value: u64,
    prefix: u8,
    pattern: u8,
    out: &mut Vec<u8>,
) -> Result<()> {
    let mask = prefix_mask(prefix)?;
    if value < mask {
        out.push(pattern | value as u8);
        return Ok(());
    }
    out.push(pattern | mask as u8);
    let mut rest = value - mask;
    while rest >= 128 {
        out.push((rest as u8 & 0x7f) | 0x80);
        rest >>= 7;
    }
    out.push(rest as u8);
    Ok(())
}

pub fn encoded_integer_len(value: u64, prefix: u8) -> Result<usize> {
    let mask = prefix_mask(prefix)?;
    if value < mask {
        return Ok(1);
    }
    let mut rest = value - mask;
    let mut len = 1usize;
    while rest >= 128 {
        rest >>= 7;
        len += 1;
    }
    Ok(len + 1)
}

pub fn decode_integer(input: &[u8], prefix: u8) -> Result<(u64, usize)> {
    let mask = prefix_mask(prefix)?;
    let first = *input.first().ok_or(Error::Incomplete)?;
    let value = u64::from(first) & mask;
    if value < mask {
        return Ok((value, 1));
    }
    let mut value = mask;
    let mut shift = 0u32;
    let mut position = 1usize;
    loop {
        let byte = *input.get(position).ok_or(Error::Incomplete)?;
        position += 1;
        let chunk = u64::from(byte & 0x7f);
        if chunk != 0 {
            if shift >= 64 || chunk > (u64::MAX >> shift) {
                return Err(Error::IntegerOverflow);
            }
            let add = chunk.checked_shl(shift).ok_or(Error::IntegerOverflow)?;
            value = value.checked_add(add).ok_or(Error::IntegerOverflow)?;
        }
        if byte & 0x80 == 0 {
            return Ok((value, position));
        }
        shift = shift.checked_add(7).ok_or(Error::IntegerOverflow)?;
    }
}
