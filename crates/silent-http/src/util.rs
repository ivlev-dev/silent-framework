use bytes::BytesMut;

use crate::error::HttpError;

pub(crate) const CRLF: &[u8] = b"\r\n";
pub(crate) const CRLFCRLF: &[u8] = b"\r\n\r\n";

const fn build_token_table() -> [bool; 256] {
    let mut table = [false; 256];
    let mut byte = 0usize;
    while byte < 256 {
        table[byte] = matches!(
            byte as u8,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
                | b'0'..=b'9'
                | b'A'..=b'Z'
                | b'a'..=b'z'
        );
        byte += 1;
    }
    table
}

static TOKEN_TABLE: [bool; 256] = build_token_table();

#[inline]
pub(crate) fn is_token_byte(byte: u8) -> bool {
    TOKEN_TABLE[byte as usize]
}

#[inline]
pub(crate) fn is_token(value: &[u8]) -> bool {
    !value.is_empty() && value.iter().copied().all(is_token_byte)
}

#[inline]
pub(crate) fn is_ows(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

#[inline]
pub(crate) fn trim_ows(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && is_ows(bytes[start]) {
        start += 1;
    }
    while end > start && is_ows(bytes[end - 1]) {
        end -= 1;
    }
    &bytes[start..end]
}

#[inline]
pub(crate) fn is_valid_header_value(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .copied()
        .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte) || byte >= 0x80)
}

#[inline]
pub(crate) fn find_seq(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut offset = from;
    while offset < haystack.len() {
        let position = memchr::memchr(first, &haystack[offset..])? + offset;
        if haystack[position..].starts_with(needle) {
            return Some(position);
        }
        offset = position + 1;
    }
    None
}

pub(crate) fn split_crlf_lines(block: &[u8]) -> Result<Vec<&[u8]>, HttpError> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < block.len() {
        match block[index] {
            b'\r' => {
                if block.get(index + 1) != Some(&b'\n') {
                    return Err(HttpError::InvalidLineEnding);
                }
                lines.push(&block[start..index]);
                index += 2;
                start = index;
            }
            b'\n' => return Err(HttpError::InvalidLineEnding),
            _ => index += 1,
        }
    }
    if start < block.len() {
        lines.push(&block[start..]);
    }
    Ok(lines)
}

pub(crate) fn parse_hex_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 16 {
        return None;
    }
    let mut value = 0u64;
    for &byte in bytes {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return None,
        };
        value = value.checked_mul(16)?.checked_add(u64::from(digit))?;
    }
    Some(value)
}

pub(crate) fn parse_decimal_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 20 {
        return None;
    }
    let mut value = 0u64;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
    }
    Some(value)
}

#[inline]
pub(crate) fn push_u64_dec(out: &mut BytesMut, value: u64) {
    if value < 10 {
        out.extend_from_slice(&[b'0' + value as u8]);
        return;
    }
    let mut buffer = [0u8; 20];
    let mut index = buffer.len();
    let mut remaining = value;
    loop {
        index -= 1;
        buffer[index] = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        if remaining == 0 {
            break;
        }
    }
    out.extend_from_slice(&buffer[index..]);
}

pub(crate) fn push_u64_hex(out: &mut BytesMut, value: u64) {
    let mut buffer = [0u8; 16];
    let mut index = buffer.len();
    let mut remaining = value;
    loop {
        index -= 1;
        let digit = (remaining & 0x0f) as u8;
        buffer[index] = if digit < 10 {
            b'0' + digit
        } else {
            b'a' + digit - 10
        };
        remaining >>= 4;
        if remaining == 0 {
            break;
        }
    }
    out.extend_from_slice(&buffer[index..]);
}

#[inline]
pub(crate) fn push_status_code(out: &mut BytesMut, code: u16) {
    let hundreds = (code / 100) % 10;
    let tens = (code / 10) % 10;
    let ones = code % 10;
    out.extend_from_slice(&[b'0' + hundreds as u8, b'0' + tens as u8, b'0' + ones as u8]);
}
