#![allow(dead_code)]

use silent_ws::OpCode;

pub const CLIENT_MASK: [u8; 4] = [0x12, 0x34, 0x56, 0x78];

pub fn raw_frame(
    fin: bool,
    rsv1: bool,
    opcode: OpCode,
    payload: &[u8],
    mask: Option<[u8; 4]>,
) -> Vec<u8> {
    let mut output = Vec::new();
    let mut first = opcode.as_u8();
    if fin {
        first |= 0x80;
    }
    if rsv1 {
        first |= 0x40;
    }
    output.push(first);

    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    let length = payload.len();
    if length < 126 {
        output.push(mask_bit | length as u8);
    } else if length <= u16::MAX as usize {
        output.push(mask_bit | 126);
        output.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        output.push(mask_bit | 127);
        output.extend_from_slice(&(length as u64).to_be_bytes());
    }

    if let Some(key) = mask {
        output.extend_from_slice(&key);
    }
    for (index, byte) in payload.iter().enumerate() {
        let masked = mask.map_or(*byte, |key| byte ^ key[index & 3]);
        output.push(masked);
    }
    output
}

pub fn client_frame(fin: bool, opcode: OpCode, payload: &[u8]) -> Vec<u8> {
    raw_frame(fin, false, opcode, payload, Some(CLIENT_MASK))
}

pub fn server_frame(fin: bool, opcode: OpCode, payload: &[u8]) -> Vec<u8> {
    raw_frame(fin, false, opcode, payload, None)
}

pub fn oversized_client_header(payload_len: u64) -> Vec<u8> {
    let mut output = Vec::new();
    output.push(0x81);
    output.push(0x80 | 127);
    output.extend_from_slice(&payload_len.to_be_bytes());
    output.extend_from_slice(&CLIENT_MASK);
    output
}

pub fn close_payload(code: Option<u16>, reason: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    if let Some(code) = code {
        payload.extend_from_slice(&code.to_be_bytes());
    }
    payload.extend_from_slice(reason.as_bytes());
    payload
}
