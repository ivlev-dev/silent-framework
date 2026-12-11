use bytes::{BufMut, Bytes, BytesMut};

use crate::h2::error::{H2Error, H2Result};
use crate::h2::settings::Setting;

pub const FRAME_HEADER_LEN: usize = 9;
pub const MAX_FRAME_SIZE: u32 = 16_777_215;
pub const MAX_STREAM_ID: u32 = 0x7fff_ffff;

pub mod flag {
    pub const END_STREAM: u8 = 0x1;
    pub const ACK: u8 = 0x1;
    pub const END_HEADERS: u8 = 0x4;
    pub const PADDED: u8 = 0x8;
    pub const PRIORITY: u8 = 0x20;
}

pub mod error_code {
    pub const NO_ERROR: u32 = 0x0;
    pub const PROTOCOL_ERROR: u32 = 0x1;
    pub const INTERNAL_ERROR: u32 = 0x2;
    pub const FLOW_CONTROL_ERROR: u32 = 0x3;
    pub const SETTINGS_TIMEOUT: u32 = 0x4;
    pub const STREAM_CLOSED: u32 = 0x5;
    pub const FRAME_SIZE_ERROR: u32 = 0x6;
    pub const REFUSED_STREAM: u32 = 0x7;
    pub const CANCEL: u32 = 0x8;
    pub const COMPRESSION_ERROR: u32 = 0x9;
    pub const CONNECT_ERROR: u32 = 0xa;
    pub const ENHANCE_YOUR_CALM: u32 = 0xb;
    pub const INADEQUATE_SECURITY: u32 = 0xc;
    pub const HTTP_1_1_REQUIRED: u32 = 0xd;
}

pub fn error_code_name(code: u32) -> &'static str {
    match code {
        error_code::NO_ERROR => "NO_ERROR",
        error_code::PROTOCOL_ERROR => "PROTOCOL_ERROR",
        error_code::INTERNAL_ERROR => "INTERNAL_ERROR",
        error_code::FLOW_CONTROL_ERROR => "FLOW_CONTROL_ERROR",
        error_code::SETTINGS_TIMEOUT => "SETTINGS_TIMEOUT",
        error_code::STREAM_CLOSED => "STREAM_CLOSED",
        error_code::FRAME_SIZE_ERROR => "FRAME_SIZE_ERROR",
        error_code::REFUSED_STREAM => "REFUSED_STREAM",
        error_code::CANCEL => "CANCEL",
        error_code::COMPRESSION_ERROR => "COMPRESSION_ERROR",
        error_code::CONNECT_ERROR => "CONNECT_ERROR",
        error_code::ENHANCE_YOUR_CALM => "ENHANCE_YOUR_CALM",
        error_code::INADEQUATE_SECURITY => "INADEQUATE_SECURITY",
        error_code::HTTP_1_1_REQUIRED => "HTTP_1_1_REQUIRED",
        _ => "UNKNOWN",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameType {
    Data,
    Headers,
    Priority,
    RstStream,
    Settings,
    PushPromise,
    Ping,
    GoAway,
    WindowUpdate,
    Continuation,
    Unknown(u8),
}

impl FrameType {
    pub fn from_u8(value: u8) -> Self {
        match value {
            0x0 => Self::Data,
            0x1 => Self::Headers,
            0x2 => Self::Priority,
            0x3 => Self::RstStream,
            0x4 => Self::Settings,
            0x5 => Self::PushPromise,
            0x6 => Self::Ping,
            0x7 => Self::GoAway,
            0x8 => Self::WindowUpdate,
            0x9 => Self::Continuation,
            other => Self::Unknown(other),
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::Data => 0x0,
            Self::Headers => 0x1,
            Self::Priority => 0x2,
            Self::RstStream => 0x3,
            Self::Settings => 0x4,
            Self::PushPromise => 0x5,
            Self::Ping => 0x6,
            Self::GoAway => 0x7,
            Self::WindowUpdate => 0x8,
            Self::Continuation => 0x9,
            Self::Unknown(value) => value,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Data => "DATA",
            Self::Headers => "HEADERS",
            Self::Priority => "PRIORITY",
            Self::RstStream => "RST_STREAM",
            Self::Settings => "SETTINGS",
            Self::PushPromise => "PUSH_PROMISE",
            Self::Ping => "PING",
            Self::GoAway => "GOAWAY",
            Self::WindowUpdate => "WINDOW_UPDATE",
            Self::Continuation => "CONTINUATION",
            Self::Unknown(_) => "UNKNOWN",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub length: u32,
    pub frame_type: FrameType,
    pub flags: u8,
    pub stream_id: u32,
}

impl FrameHeader {
    pub fn parse(bytes: &[u8]) -> H2Result<Self> {
        if bytes.len() < FRAME_HEADER_LEN {
            return Err(H2Error::Incomplete);
        }
        let length = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
        let frame_type = FrameType::from_u8(bytes[3]);
        let flags = bytes[4];
        let stream_id =
            u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]) & MAX_STREAM_ID;
        Ok(Self {
            length,
            frame_type,
            flags,
            stream_id,
        })
    }

    pub fn encode(&self, out: &mut BytesMut) -> H2Result<()> {
        if self.length > MAX_FRAME_SIZE {
            return Err(H2Error::FrameTooLarge {
                length: self.length,
                max: MAX_FRAME_SIZE,
            });
        }
        if self.stream_id > MAX_STREAM_ID {
            return Err(H2Error::InvalidStreamId {
                stream_id: self.stream_id,
            });
        }
        out.reserve(FRAME_HEADER_LEN);
        out.extend_from_slice(&[
            (self.length >> 16) as u8,
            (self.length >> 8) as u8,
            self.length as u8,
            self.frame_type.as_u8(),
            self.flags,
        ]);
        out.extend_from_slice(&(self.stream_id & MAX_STREAM_ID).to_be_bytes());
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priority {
    pub dependency: u32,
    pub exclusive: bool,
    pub weight: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFrame {
    pub stream_id: u32,
    pub end_stream: bool,
    pub data: Bytes,
    pub padding: Option<usize>,
}

impl DataFrame {
    pub fn flow_size(&self) -> usize {
        self.data.len() + self.padding.map(|padding| 1 + padding).unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadersFrame {
    pub stream_id: u32,
    pub end_stream: bool,
    pub end_headers: bool,
    pub priority: Option<Priority>,
    pub block: Bytes,
    pub padding: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorityFrame {
    pub stream_id: u32,
    pub priority: Priority,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RstStreamFrame {
    pub stream_id: u32,
    pub error_code: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsFrame {
    pub ack: bool,
    pub settings: Vec<Setting>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushPromiseFrame {
    pub stream_id: u32,
    pub end_headers: bool,
    pub promised_stream_id: u32,
    pub block: Bytes,
    pub padding: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PingFrame {
    pub ack: bool,
    pub opaque: [u8; 8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoAwayFrame {
    pub last_stream_id: u32,
    pub error_code: u32,
    pub debug_data: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowUpdateFrame {
    pub stream_id: u32,
    pub increment: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuationFrame {
    pub stream_id: u32,
    pub end_headers: bool,
    pub block: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownFrame {
    pub frame_type: u8,
    pub flags: u8,
    pub stream_id: u32,
    pub payload: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Data(DataFrame),
    Headers(HeadersFrame),
    Priority(PriorityFrame),
    RstStream(RstStreamFrame),
    Settings(SettingsFrame),
    PushPromise(PushPromiseFrame),
    Ping(PingFrame),
    GoAway(GoAwayFrame),
    WindowUpdate(WindowUpdateFrame),
    Continuation(ContinuationFrame),
    Unknown(UnknownFrame),
}

impl Frame {
    pub fn frame_type(&self) -> FrameType {
        match self {
            Self::Data(_) => FrameType::Data,
            Self::Headers(_) => FrameType::Headers,
            Self::Priority(_) => FrameType::Priority,
            Self::RstStream(_) => FrameType::RstStream,
            Self::Settings(_) => FrameType::Settings,
            Self::PushPromise(_) => FrameType::PushPromise,
            Self::Ping(_) => FrameType::Ping,
            Self::GoAway(_) => FrameType::GoAway,
            Self::WindowUpdate(_) => FrameType::WindowUpdate,
            Self::Continuation(_) => FrameType::Continuation,
            Self::Unknown(frame) => FrameType::Unknown(frame.frame_type),
        }
    }

    pub fn stream_id(&self) -> u32 {
        match self {
            Self::Data(frame) => frame.stream_id,
            Self::Headers(frame) => frame.stream_id,
            Self::Priority(frame) => frame.stream_id,
            Self::RstStream(frame) => frame.stream_id,
            Self::Settings(_) => 0,
            Self::PushPromise(frame) => frame.stream_id,
            Self::Ping(_) => 0,
            Self::GoAway(_) => 0,
            Self::WindowUpdate(frame) => frame.stream_id,
            Self::Continuation(frame) => frame.stream_id,
            Self::Unknown(frame) => frame.stream_id,
        }
    }

    pub fn header(&self) -> H2Result<FrameHeader> {
        let (length, flags, stream_id) = self.describe()?;
        Ok(FrameHeader {
            length,
            frame_type: self.frame_type(),
            flags,
            stream_id,
        })
    }

    pub fn encode(&self, out: &mut BytesMut) -> H2Result<()> {
        let (length, flags, stream_id) = self.describe()?;
        if length > MAX_FRAME_SIZE {
            return Err(H2Error::FrameTooLarge {
                length,
                max: MAX_FRAME_SIZE,
            });
        }
        let header = FrameHeader {
            length,
            frame_type: self.frame_type(),
            flags,
            stream_id,
        };
        header.encode(out)?;
        self.encode_payload(out)
    }

    fn describe(&self) -> H2Result<(u32, u8, u32)> {
        match self {
            Self::Data(frame) => {
                validate_stream(frame.stream_id, true)?;
                let padding = padding_overhead(frame.padding)?;
                let length = frame
                    .data
                    .len()
                    .checked_add(padding)
                    .ok_or(H2Error::InvalidLimits)?;
                let mut flags = 0;
                if frame.end_stream {
                    flags |= flag::END_STREAM;
                }
                if padding > 0 {
                    flags |= flag::PADDED;
                }
                Ok((frame_length(length)?, flags, frame.stream_id))
            }
            Self::Headers(frame) => {
                validate_stream(frame.stream_id, true)?;
                let mut length = frame.block.len();
                let mut flags = 0;
                if frame.end_stream {
                    flags |= flag::END_STREAM;
                }
                if frame.end_headers {
                    flags |= flag::END_HEADERS;
                }
                if let Some(priority) = frame.priority {
                    validate_priority(frame.stream_id, priority)?;
                    length = length.checked_add(5).ok_or(H2Error::InvalidLimits)?;
                    flags |= flag::PRIORITY;
                }
                let padding = padding_overhead(frame.padding)?;
                length = length.checked_add(padding).ok_or(H2Error::InvalidLimits)?;
                if padding > 0 {
                    flags |= flag::PADDED;
                }
                Ok((frame_length(length)?, flags, frame.stream_id))
            }
            Self::Priority(frame) => {
                validate_stream(frame.stream_id, true)?;
                validate_priority(frame.stream_id, frame.priority)?;
                Ok((5, 0, frame.stream_id))
            }
            Self::RstStream(frame) => {
                validate_stream(frame.stream_id, true)?;
                Ok((4, 0, frame.stream_id))
            }
            Self::Settings(frame) => {
                if frame.ack && !frame.settings.is_empty() {
                    return Err(H2Error::SettingsAckWithPayload {
                        length: frame.settings.len() * 6,
                    });
                }
                frame.settings.iter().try_for_each(Setting::validate)?;
                let length = frame
                    .settings
                    .len()
                    .checked_mul(6)
                    .ok_or(H2Error::InvalidLimits)?;
                let flags = if frame.ack { flag::ACK } else { 0 };
                Ok((frame_length(length)?, flags, 0))
            }
            Self::PushPromise(frame) => {
                validate_stream(frame.stream_id, true)?;
                if frame.promised_stream_id == 0 || frame.promised_stream_id > MAX_STREAM_ID {
                    return Err(H2Error::InvalidStreamId {
                        stream_id: frame.promised_stream_id,
                    });
                }
                let padding = padding_overhead(frame.padding)?;
                let length = frame
                    .block
                    .len()
                    .checked_add(4 + padding)
                    .ok_or(H2Error::InvalidLimits)?;
                let mut flags = 0;
                if frame.end_headers {
                    flags |= flag::END_HEADERS;
                }
                if padding > 0 {
                    flags |= flag::PADDED;
                }
                Ok((frame_length(length)?, flags, frame.stream_id))
            }
            Self::Ping(frame) => {
                let flags = if frame.ack { flag::ACK } else { 0 };
                Ok((8, flags, 0))
            }
            Self::GoAway(frame) => {
                if frame.last_stream_id > MAX_STREAM_ID {
                    return Err(H2Error::InvalidStreamId {
                        stream_id: frame.last_stream_id,
                    });
                }
                let length = frame
                    .debug_data
                    .len()
                    .checked_add(8)
                    .ok_or(H2Error::InvalidLimits)?;
                Ok((frame_length(length)?, 0, 0))
            }
            Self::WindowUpdate(frame) => {
                if frame.stream_id > MAX_STREAM_ID {
                    return Err(H2Error::InvalidStreamId {
                        stream_id: frame.stream_id,
                    });
                }
                if frame.increment == 0 || frame.increment > MAX_STREAM_ID {
                    return Err(H2Error::InvalidWindowUpdate {
                        increment: frame.increment,
                    });
                }
                Ok((4, 0, frame.stream_id))
            }
            Self::Continuation(frame) => {
                validate_stream(frame.stream_id, true)?;
                let flags = if frame.end_headers {
                    flag::END_HEADERS
                } else {
                    0
                };
                Ok((frame_length(frame.block.len())?, flags, frame.stream_id))
            }
            Self::Unknown(frame) => Ok((
                frame_length(frame.payload.len())?,
                frame.flags,
                frame.stream_id,
            )),
        }
    }

    fn encode_payload(&self, out: &mut BytesMut) -> H2Result<()> {
        match self {
            Self::Data(frame) => {
                if let Some(padding) = frame.padding {
                    out.put_u8(padding as u8);
                }
                out.extend_from_slice(&frame.data);
                if let Some(padding) = frame.padding {
                    out.extend(std::iter::repeat_n(0u8, padding));
                }
            }
            Self::Headers(frame) => {
                if let Some(padding) = frame.padding {
                    out.put_u8(padding as u8);
                }
                if let Some(priority) = frame.priority {
                    encode_priority(out, priority);
                }
                out.extend_from_slice(&frame.block);
                if let Some(padding) = frame.padding {
                    out.extend(std::iter::repeat_n(0u8, padding));
                }
            }
            Self::Priority(frame) => encode_priority(out, frame.priority),
            Self::RstStream(frame) => out.put_u32(frame.error_code),
            Self::Settings(frame) => {
                for setting in &frame.settings {
                    out.put_u16(setting.id);
                    out.put_u32(setting.value);
                }
            }
            Self::PushPromise(frame) => {
                if let Some(padding) = frame.padding {
                    out.put_u8(padding as u8);
                }
                out.put_u32(frame.promised_stream_id & MAX_STREAM_ID);
                out.extend_from_slice(&frame.block);
                if let Some(padding) = frame.padding {
                    out.extend(std::iter::repeat_n(0u8, padding));
                }
            }
            Self::Ping(frame) => out.extend_from_slice(&frame.opaque),
            Self::GoAway(frame) => {
                out.put_u32(frame.last_stream_id & MAX_STREAM_ID);
                out.put_u32(frame.error_code);
                out.extend_from_slice(&frame.debug_data);
            }
            Self::WindowUpdate(frame) => out.put_u32(frame.increment & MAX_STREAM_ID),
            Self::Continuation(frame) => out.extend_from_slice(&frame.block),
            Self::Unknown(frame) => out.extend_from_slice(&frame.payload),
        }
        Ok(())
    }

    pub fn decode(input: &[u8], max_frame_size: u32) -> H2Result<(Self, usize)> {
        decode(input, max_frame_size)
    }
}

pub fn encode(frame: &Frame, out: &mut BytesMut) -> H2Result<()> {
    frame.encode(out)
}

pub fn decode(input: &[u8], max_frame_size: u32) -> H2Result<(Frame, usize)> {
    let header = FrameHeader::parse(input)?;
    if header.length > max_frame_size {
        return Err(H2Error::FrameTooLarge {
            length: header.length,
            max: max_frame_size,
        });
    }
    let total = FRAME_HEADER_LEN
        .checked_add(header.length as usize)
        .ok_or(H2Error::InvalidLimits)?;
    if input.len() < total {
        return Err(H2Error::Incomplete);
    }
    let payload = &input[FRAME_HEADER_LEN..total];
    let frame = decode_payload(header, payload)?;
    Ok((frame, total))
}

fn decode_payload(header: FrameHeader, payload: &[u8]) -> H2Result<Frame> {
    let frame_type = header.frame_type;
    match frame_type {
        FrameType::Data => {
            validate_stream(header.stream_id, true)?;
            let (body, padding) = strip_padding(header.flags, payload)?;
            Ok(Frame::Data(DataFrame {
                stream_id: header.stream_id,
                end_stream: header.flags & flag::END_STREAM != 0,
                data: Bytes::copy_from_slice(body),
                padding,
            }))
        }
        FrameType::Headers => {
            validate_stream(header.stream_id, true)?;
            let (body, padding) = strip_padding(header.flags, payload)?;
            let (priority, block) = if header.flags & flag::PRIORITY != 0 {
                if body.len() < 5 {
                    return Err(H2Error::InvalidFrameSize {
                        frame_type: frame_type.as_u8(),
                        expected: ">= 5",
                        actual: body.len(),
                    });
                }
                let priority = decode_priority(&body[..5], header.stream_id)?;
                (Some(priority), &body[5..])
            } else {
                (None, body)
            };
            Ok(Frame::Headers(HeadersFrame {
                stream_id: header.stream_id,
                end_stream: header.flags & flag::END_STREAM != 0,
                end_headers: header.flags & flag::END_HEADERS != 0,
                priority,
                block: Bytes::copy_from_slice(block),
                padding,
            }))
        }
        FrameType::Priority => {
            validate_stream(header.stream_id, true)?;
            require_exact(frame_type, payload.len(), 5)?;
            let priority = decode_priority(payload, header.stream_id)?;
            Ok(Frame::Priority(PriorityFrame {
                stream_id: header.stream_id,
                priority,
            }))
        }
        FrameType::RstStream => {
            validate_stream(header.stream_id, true)?;
            require_exact(frame_type, payload.len(), 4)?;
            Ok(Frame::RstStream(RstStreamFrame {
                stream_id: header.stream_id,
                error_code: u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]),
            }))
        }
        FrameType::Settings => {
            validate_stream(header.stream_id, false)?;
            if header.flags & flag::ACK != 0 {
                if !payload.is_empty() {
                    return Err(H2Error::SettingsAckWithPayload {
                        length: payload.len(),
                    });
                }
                return Ok(Frame::Settings(SettingsFrame {
                    ack: true,
                    settings: Vec::new(),
                }));
            }
            if !payload.len().is_multiple_of(6) {
                return Err(H2Error::InvalidSettingsLength {
                    length: payload.len(),
                });
            }
            let mut settings = Vec::with_capacity(payload.len() / 6);
            for chunk in payload.as_chunks::<6>().0 {
                let setting = Setting::new(
                    u16::from_be_bytes([chunk[0], chunk[1]]),
                    u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]),
                );
                setting.validate()?;
                settings.push(setting);
            }
            Ok(Frame::Settings(SettingsFrame {
                ack: false,
                settings,
            }))
        }
        FrameType::PushPromise => {
            validate_stream(header.stream_id, true)?;
            let (body, padding) = strip_padding(header.flags, payload)?;
            if body.len() < 4 {
                return Err(H2Error::InvalidFrameSize {
                    frame_type: frame_type.as_u8(),
                    expected: ">= 4",
                    actual: body.len(),
                });
            }
            let promised_stream_id =
                u32::from_be_bytes([body[0], body[1], body[2], body[3]]) & MAX_STREAM_ID;
            if promised_stream_id == 0 {
                return Err(H2Error::StreamIdZero);
            }
            Ok(Frame::PushPromise(PushPromiseFrame {
                stream_id: header.stream_id,
                end_headers: header.flags & flag::END_HEADERS != 0,
                promised_stream_id,
                block: Bytes::copy_from_slice(&body[4..]),
                padding,
            }))
        }
        FrameType::Ping => {
            validate_stream(header.stream_id, false)?;
            require_exact(frame_type, payload.len(), 8)?;
            let mut opaque = [0u8; 8];
            opaque.copy_from_slice(payload);
            Ok(Frame::Ping(PingFrame {
                ack: header.flags & flag::ACK != 0,
                opaque,
            }))
        }
        FrameType::GoAway => {
            validate_stream(header.stream_id, false)?;
            if payload.len() < 8 {
                return Err(H2Error::InvalidFrameSize {
                    frame_type: frame_type.as_u8(),
                    expected: ">= 8",
                    actual: payload.len(),
                });
            }
            Ok(Frame::GoAway(GoAwayFrame {
                last_stream_id: u32::from_be_bytes([
                    payload[0], payload[1], payload[2], payload[3],
                ]) & MAX_STREAM_ID,
                error_code: u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]),
                debug_data: Bytes::copy_from_slice(&payload[8..]),
            }))
        }
        FrameType::WindowUpdate => {
            if header.stream_id > MAX_STREAM_ID {
                return Err(H2Error::InvalidStreamId {
                    stream_id: header.stream_id,
                });
            }
            require_exact(frame_type, payload.len(), 4)?;
            Ok(Frame::WindowUpdate(WindowUpdateFrame {
                stream_id: header.stream_id,
                increment: u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                    & MAX_STREAM_ID,
            }))
        }
        FrameType::Continuation => {
            validate_stream(header.stream_id, true)?;
            Ok(Frame::Continuation(ContinuationFrame {
                stream_id: header.stream_id,
                end_headers: header.flags & flag::END_HEADERS != 0,
                block: Bytes::copy_from_slice(payload),
            }))
        }
        FrameType::Unknown(value) => Ok(Frame::Unknown(UnknownFrame {
            frame_type: value,
            flags: header.flags,
            stream_id: header.stream_id,
            payload: Bytes::copy_from_slice(payload),
        })),
    }
}

fn strip_padding(flags: u8, payload: &[u8]) -> H2Result<(&[u8], Option<usize>)> {
    if flags & flag::PADDED == 0 {
        return Ok((payload, None));
    }
    let Some((&pad_length, _rest)) = payload.split_first() else {
        return Err(H2Error::InvalidPadding);
    };
    let padding = usize::from(pad_length);
    if padding >= payload.len() {
        return Err(H2Error::InvalidPadding);
    }
    let end = payload.len() - padding;
    Ok((&payload[1..end], Some(padding)))
}

fn decode_priority(bytes: &[u8], stream_id: u32) -> H2Result<Priority> {
    let raw = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let dependency = raw & MAX_STREAM_ID;
    if dependency == stream_id {
        return Err(H2Error::SelfDependency { stream_id });
    }
    Ok(Priority {
        dependency,
        exclusive: raw & 0x8000_0000 != 0,
        weight: u16::from(bytes[4]) + 1,
    })
}

fn encode_priority(out: &mut BytesMut, priority: Priority) {
    let raw = if priority.exclusive {
        priority.dependency | 0x8000_0000
    } else {
        priority.dependency
    };
    out.put_u32(raw);
    out.put_u8((priority.weight.saturating_sub(1)) as u8);
}

fn validate_priority(stream_id: u32, priority: Priority) -> H2Result<()> {
    if priority.dependency == stream_id {
        return Err(H2Error::SelfDependency { stream_id });
    }
    if priority.dependency > MAX_STREAM_ID {
        return Err(H2Error::InvalidStreamId {
            stream_id: priority.dependency,
        });
    }
    if priority.weight == 0 || priority.weight > 256 {
        return Err(H2Error::InvalidWeight {
            weight: priority.weight,
        });
    }
    Ok(())
}

fn validate_stream(stream_id: u32, nonzero: bool) -> H2Result<()> {
    if nonzero && stream_id == 0 {
        return Err(H2Error::StreamIdZero);
    }
    if !nonzero && stream_id != 0 {
        return Err(H2Error::InvalidStreamId { stream_id });
    }
    if stream_id > MAX_STREAM_ID {
        return Err(H2Error::InvalidStreamId { stream_id });
    }
    Ok(())
}

fn require_exact(frame_type: FrameType, actual: usize, expected: usize) -> H2Result<()> {
    if actual != expected {
        return Err(H2Error::InvalidFrameSize {
            frame_type: frame_type.as_u8(),
            expected: exact_label(expected),
            actual,
        });
    }
    Ok(())
}

fn exact_label(expected: usize) -> &'static str {
    match expected {
        4 => "4",
        5 => "5",
        8 => "8",
        _ => "exact",
    }
}

fn padding_overhead(padding: Option<usize>) -> H2Result<usize> {
    match padding {
        None => Ok(0),
        Some(padding) if padding <= 255 => Ok(1 + padding),
        Some(_) => Err(H2Error::InvalidPadding),
    }
}

fn frame_length(length: usize) -> H2Result<u32> {
    let length = u32::try_from(length).map_err(|_| H2Error::FrameTooLarge {
        length: u32::MAX,
        max: MAX_FRAME_SIZE,
    })?;
    if length > MAX_FRAME_SIZE {
        return Err(H2Error::FrameTooLarge {
            length,
            max: MAX_FRAME_SIZE,
        });
    }
    Ok(length)
}
