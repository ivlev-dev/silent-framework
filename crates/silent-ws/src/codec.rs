#[cfg(feature = "permessage-deflate")]
use crate::compression::{Deflater, Inflater};
use crate::error::{ProtocolError, WsError};
use crate::extensions::Extensions;
use crate::frame::{apply_mask, parse_header, CloseFrame, Frame, FrameHeader, OpCode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Client,
    Server,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsConfig {
    pub max_frame_size: usize,
    pub max_message_size: usize,
    pub fragment_size: usize,
    pub mask_seed: u64,
    pub extensions: Extensions,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            max_frame_size: 16 * 1024 * 1024,
            max_message_size: 64 * 1024 * 1024,
            fragment_size: 0,
            mask_seed: 0x9E37_79B9_7F4A_7C15,
            extensions: Extensions::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    Text,
    Binary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
}

impl Message {
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    pub fn binary(value: impl Into<Vec<u8>>) -> Self {
        Self::Binary(value.into())
    }

    pub fn kind(&self) -> MessageKind {
        match self {
            Self::Text(_) => MessageKind::Text,
            Self::Binary(_) => MessageKind::Binary,
        }
    }

    pub fn payload(&self) -> &[u8] {
        match self {
            Self::Text(value) => value.as_bytes(),
            Self::Binary(value) => value,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(CloseFrame),
}

#[derive(Debug)]
struct Fragment {
    kind: MessageKind,
    data: Vec<u8>,
    compressed: bool,
}

#[cfg(feature = "permessage-deflate")]
#[derive(Debug)]
struct DeflateState {
    outbound: Deflater,
    inbound: Inflater,
}

#[derive(Debug)]
pub struct WsCodec {
    role: Role,
    config: WsConfig,
    buffer: Vec<u8>,
    incoming: Option<Fragment>,
    close_received: bool,
    failure: Option<WsError>,
    mask_state: u64,
    #[cfg(feature = "permessage-deflate")]
    deflate: Option<DeflateState>,
}

impl WsCodec {
    pub fn new(role: Role, config: WsConfig) -> Result<Self, WsError> {
        if config.max_frame_size < 125 {
            return Err(WsError::InvalidConfig(
                "max_frame_size must be at least 125 bytes",
            ));
        }
        if config.max_message_size == 0 {
            return Err(WsError::InvalidConfig(
                "max_message_size must be greater than zero",
            ));
        }
        if config.fragment_size > config.max_frame_size {
            return Err(WsError::InvalidConfig(
                "fragment_size must not exceed max_frame_size",
            ));
        }
        #[cfg(feature = "permessage-deflate")]
        let deflate = match config.extensions.permessage_deflate {
            Some(pmd) => {
                pmd.validate()?;
                let (out_bits, in_bits, out_takeover, in_takeover) = match role {
                    Role::Server => (
                        pmd.server_window_bits(),
                        pmd.client_window_bits(),
                        !pmd.server_no_context_takeover,
                        !pmd.client_no_context_takeover,
                    ),
                    Role::Client => (
                        pmd.client_window_bits(),
                        pmd.server_window_bits(),
                        !pmd.client_no_context_takeover,
                        !pmd.server_no_context_takeover,
                    ),
                };
                Some(DeflateState {
                    outbound: Deflater::new(out_bits, out_takeover),
                    inbound: Inflater::new(in_bits, in_takeover),
                })
            }
            None => None,
        };
        #[cfg(not(feature = "permessage-deflate"))]
        if config.extensions.permessage_deflate.is_some() {
            return Err(WsError::UnsupportedExtension);
        }
        let mask_state = config.mask_seed;
        Ok(Self {
            role,
            config,
            buffer: Vec::new(),
            incoming: None,
            close_received: false,
            failure: None,
            mask_state,
            #[cfg(feature = "permessage-deflate")]
            deflate,
        })
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn config(&self) -> &WsConfig {
        &self.config
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buffer.len()
    }

    pub fn is_closed(&self) -> bool {
        self.close_received
    }

    pub fn is_failed(&self) -> bool {
        self.failure.is_some()
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Event>, WsError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.close_received {
            return Err(WsError::Closed);
        }
        self.buffer.extend_from_slice(bytes);

        let mut events = Vec::new();
        loop {
            let (header, header_len) = match parse_header(&self.buffer) {
                Ok(parsed) => parsed,
                Err(WsError::Incomplete) => break,
                Err(error) => return Err(self.record_failure(error)),
            };

            if let Err(error) = self.validate_header(&header) {
                return Err(self.record_failure(error));
            }

            let payload_len = match usize::try_from(header.payload_len) {
                Ok(value) => value,
                Err(_) => {
                    return Err(self.record_failure(WsError::FrameTooLarge {
                        limit: self.config.max_frame_size,
                        actual: header.payload_len,
                    }))
                }
            };
            let end = match header_len.checked_add(payload_len) {
                Some(value) => value,
                None => {
                    return Err(self.record_failure(WsError::FrameTooLarge {
                        limit: self.config.max_frame_size,
                        actual: header.payload_len,
                    }))
                }
            };
            if end > self.buffer.len() {
                break;
            }

            let mut payload = match self.buffer.get(header_len..end) {
                Some(value) => value.to_vec(),
                None => break,
            };
            if let Some(mask) = header.mask {
                apply_mask(&mut payload, mask);
            }
            self.buffer.drain(..end);

            match self.process_frame(&header, &payload) {
                Ok(Some(event)) => {
                    events.push(event);
                    if self.close_received {
                        self.buffer.clear();
                        break;
                    }
                }
                Ok(None) => {}
                Err(error) => return Err(self.record_failure(error)),
            }
        }
        Ok(events)
    }

    pub fn encode_message(&mut self, message: &Message) -> Result<Vec<u8>, WsError> {
        match message {
            Message::Text(value) => self.encode_data(OpCode::Text, value.as_bytes()),
            Message::Binary(value) => self.encode_data(OpCode::Binary, value),
        }
    }

    pub fn encode(&mut self, message: &Message) -> Result<Vec<u8>, WsError> {
        self.encode_message(message)
    }

    pub fn encode_text(&mut self, value: &str) -> Result<Vec<u8>, WsError> {
        self.encode_data(OpCode::Text, value.as_bytes())
    }

    pub fn encode_binary(&mut self, value: &[u8]) -> Result<Vec<u8>, WsError> {
        self.encode_data(OpCode::Binary, value)
    }

    pub fn encode_ping(&mut self, payload: &[u8]) -> Result<Vec<u8>, WsError> {
        self.encode_control(OpCode::Ping, payload)
    }

    pub fn encode_pong(&mut self, payload: &[u8]) -> Result<Vec<u8>, WsError> {
        self.encode_control(OpCode::Pong, payload)
    }

    pub fn encode_close(&mut self, close: &CloseFrame) -> Result<Vec<u8>, WsError> {
        let payload = close.encode()?;
        self.encode_control(OpCode::Close, &payload)
    }

    pub fn encode_frame(&self, frame: &Frame) -> Result<Vec<u8>, WsError> {
        if frame.opcode.is_control() {
            if !frame.fin {
                return Err(ProtocolError::FragmentedControlFrame.into());
            }
            if frame.payload.len() > 125 {
                return Err(ProtocolError::ControlPayloadTooLarge.into());
            }
        }
        if frame.payload.len() > self.config.max_frame_size {
            return Err(WsError::FrameTooLarge {
                limit: self.config.max_frame_size,
                actual: u64::try_from(frame.payload.len()).unwrap_or(u64::MAX),
            });
        }
        match (self.role, frame.mask) {
            (Role::Server, Some(_)) => return Err(WsError::MaskForbidden),
            (Role::Client, None) => return Err(WsError::MaskRequired),
            _ => {}
        }
        encode_frame_bytes(frame.fin, false, frame.opcode, &frame.payload, frame.mask)
    }

    fn encode_frame_with_rsv1(&self, frame: &Frame, rsv1: bool) -> Result<Vec<u8>, WsError> {
        if frame.opcode.is_control() {
            if !frame.fin {
                return Err(ProtocolError::FragmentedControlFrame.into());
            }
            if frame.payload.len() > 125 {
                return Err(ProtocolError::ControlPayloadTooLarge.into());
            }
        }
        if frame.payload.len() > self.config.max_frame_size {
            return Err(WsError::FrameTooLarge {
                limit: self.config.max_frame_size,
                actual: u64::try_from(frame.payload.len()).unwrap_or(u64::MAX),
            });
        }
        match (self.role, frame.mask) {
            (Role::Server, Some(_)) => return Err(WsError::MaskForbidden),
            (Role::Client, None) => return Err(WsError::MaskRequired),
            _ => {}
        }
        let rsv1 = rsv1 && matches!(frame.opcode, OpCode::Text | OpCode::Binary);
        encode_frame_bytes(frame.fin, rsv1, frame.opcode, &frame.payload, frame.mask)
    }

    fn validate_header(&self, header: &FrameHeader) -> Result<(), WsError> {
        if header.rsv2 || header.rsv3 {
            return Err(ProtocolError::ReservedBits.into());
        }
        if header.rsv1
            && (!self.permessage_deflate_enabled()
                || !matches!(header.opcode, OpCode::Text | OpCode::Binary))
        {
            return Err(ProtocolError::ReservedBits.into());
        }
        if header.opcode.is_control() {
            if !header.fin {
                return Err(ProtocolError::FragmentedControlFrame.into());
            }
            if header.payload_len > 125 {
                return Err(ProtocolError::ControlPayloadTooLarge.into());
            }
        } else {
            match header.opcode {
                OpCode::Continuation if self.incoming.is_none() => {
                    return Err(ProtocolError::UnexpectedContinuation.into());
                }
                OpCode::Text | OpCode::Binary if self.incoming.is_some() => {
                    return Err(ProtocolError::DataFrameDuringFragmentation.into());
                }
                _ => {}
            }
        }
        match self.role {
            Role::Server if !header.masked => {
                return Err(ProtocolError::UnmaskedClientFrame.into());
            }
            Role::Client if header.masked => {
                return Err(ProtocolError::MaskedServerFrame.into());
            }
            _ => {}
        }
        match usize::try_from(header.payload_len) {
            Ok(length) if length <= self.config.max_frame_size => Ok(()),
            _ => Err(WsError::FrameTooLarge {
                limit: self.config.max_frame_size,
                actual: header.payload_len,
            }),
        }
    }

    fn process_frame(
        &mut self,
        header: &FrameHeader,
        payload: &[u8],
    ) -> Result<Option<Event>, WsError> {
        match header.opcode {
            OpCode::Continuation => self.process_continuation(header.fin, payload),
            OpCode::Text | OpCode::Binary => {
                self.process_data(header.opcode, header.fin, header.rsv1, payload)
            }
            OpCode::Ping => Ok(Some(Event::Ping(payload.to_vec()))),
            OpCode::Pong => Ok(Some(Event::Pong(payload.to_vec()))),
            OpCode::Close => {
                let close = CloseFrame::parse(payload)?;
                self.close_received = true;
                Ok(Some(Event::Close(close)))
            }
        }
    }

    fn process_data(
        &mut self,
        opcode: OpCode,
        fin: bool,
        compressed: bool,
        payload: &[u8],
    ) -> Result<Option<Event>, WsError> {
        if self.incoming.is_some() {
            return Err(ProtocolError::DataFrameDuringFragmentation.into());
        }
        self.ensure_incoming_size(payload.len(), compressed)?;
        let kind = match opcode {
            OpCode::Text => MessageKind::Text,
            OpCode::Binary => MessageKind::Binary,
            other => return Err(ProtocolError::InvalidOpcode(other.as_u8()).into()),
        };
        let data = payload.to_vec();
        if fin {
            Ok(Some(self.finish_message(Fragment {
                kind,
                data,
                compressed,
            })?))
        } else {
            self.incoming = Some(Fragment {
                kind,
                data,
                compressed,
            });
            Ok(None)
        }
    }

    fn process_continuation(
        &mut self,
        fin: bool,
        payload: &[u8],
    ) -> Result<Option<Event>, WsError> {
        let (current_len, compressed) = match &self.incoming {
            Some(fragment) => (fragment.data.len(), fragment.compressed),
            None => return Err(ProtocolError::UnexpectedContinuation.into()),
        };
        let total = current_len
            .checked_add(payload.len())
            .ok_or(WsError::MessageTooLarge {
                limit: self.config.max_message_size,
            })?;
        self.ensure_incoming_size(total, compressed)?;

        let fragment = self
            .incoming
            .as_mut()
            .ok_or(ProtocolError::UnexpectedContinuation)?;
        fragment.data.extend_from_slice(payload);

        if !fin {
            return Ok(None);
        }
        let fragment = self
            .incoming
            .take()
            .ok_or(ProtocolError::UnexpectedContinuation)?;
        Ok(Some(self.finish_message(fragment)?))
    }

    fn finish_message(&mut self, fragment: Fragment) -> Result<Event, WsError> {
        let data = if fragment.compressed {
            #[cfg(feature = "permessage-deflate")]
            {
                match &mut self.deflate {
                    Some(state) => state
                        .inbound
                        .decompress(&fragment.data, self.config.max_message_size)?,
                    None => return Err(ProtocolError::ReservedBits.into()),
                }
            }
            #[cfg(not(feature = "permessage-deflate"))]
            {
                return Err(ProtocolError::ReservedBits.into());
            }
        } else {
            fragment.data
        };
        match fragment.kind {
            MessageKind::Text => String::from_utf8(data)
                .map(Event::Text)
                .map_err(|error| WsError::Utf8(error.utf8_error())),
            MessageKind::Binary => Ok(Event::Binary(data)),
        }
    }

    fn ensure_incoming_size(&self, length: usize, compressed: bool) -> Result<(), WsError> {
        if compressed {
            let limit = self.compressed_input_limit();
            if length > limit {
                Err(WsError::MessageTooLarge { limit })
            } else {
                Ok(())
            }
        } else {
            self.ensure_message_size(length)
        }
    }

    fn compressed_input_limit(&self) -> usize {
        self.config
            .max_message_size
            .saturating_add(self.config.max_message_size / 8)
            .saturating_add(1024)
    }

    fn permessage_deflate_enabled(&self) -> bool {
        #[cfg(feature = "permessage-deflate")]
        {
            self.deflate.is_some()
        }
        #[cfg(not(feature = "permessage-deflate"))]
        {
            false
        }
    }

    fn ensure_message_size(&self, length: usize) -> Result<(), WsError> {
        if length > self.config.max_message_size {
            Err(WsError::MessageTooLarge {
                limit: self.config.max_message_size,
            })
        } else {
            Ok(())
        }
    }

    fn encode_data(&mut self, opcode: OpCode, data: &[u8]) -> Result<Vec<u8>, WsError> {
        let (payload, compressed) = self.prepare_outgoing(data)?;
        let chunk = self.chunk_size(payload.len());
        if payload.len() <= chunk {
            let mask = self.outbound_mask();
            return self.encode_frame_with_rsv1(
                &Frame {
                    fin: true,
                    opcode,
                    payload,
                    mask,
                },
                compressed,
            );
        }
        if chunk == 0 {
            return Err(WsError::InvalidConfig("fragment size resolves to zero"));
        }

        let mut output = Vec::new();
        let mut offset = 0;
        let mut first = true;
        while offset < payload.len() {
            let end = offset.saturating_add(chunk).min(payload.len());
            let fin = end == payload.len();
            let frame_opcode = if first { opcode } else { OpCode::Continuation };
            let slice = match payload.get(offset..end) {
                Some(slice) => slice.to_vec(),
                None => return Err(WsError::InvalidConfig("invalid fragment range")),
            };
            let mask = self.outbound_mask();
            output.extend_from_slice(&self.encode_frame_with_rsv1(
                &Frame {
                    fin,
                    opcode: frame_opcode,
                    payload: slice,
                    mask,
                },
                first && compressed,
            )?);
            offset = end;
            first = false;
        }
        Ok(output)
    }

    fn prepare_outgoing(&mut self, data: &[u8]) -> Result<(Vec<u8>, bool), WsError> {
        #[cfg(feature = "permessage-deflate")]
        {
            if data.is_empty() {
                return Ok((Vec::new(), false));
            }
            if let Some(state) = &mut self.deflate {
                return Ok((state.outbound.compress(data)?, true));
            }
        }
        Ok((data.to_vec(), false))
    }

    fn encode_control(&mut self, opcode: OpCode, payload: &[u8]) -> Result<Vec<u8>, WsError> {
        let mask = self.outbound_mask();
        self.encode_frame(&Frame {
            fin: true,
            opcode,
            payload: payload.to_vec(),
            mask,
        })
    }

    fn chunk_size(&self, length: usize) -> usize {
        if self.config.fragment_size > 0 {
            self.config.fragment_size.min(self.config.max_frame_size)
        } else if length > self.config.max_frame_size {
            self.config.max_frame_size
        } else {
            length
        }
    }

    fn outbound_mask(&mut self) -> Option<[u8; 4]> {
        match self.role {
            Role::Server => None,
            Role::Client => Some(self.next_mask()),
        }
    }

    fn next_mask(&mut self) -> [u8; 4] {
        self.mask_state = self.mask_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.mask_state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^= value >> 31;
        let bytes = value.to_le_bytes();
        [bytes[0], bytes[1], bytes[2], bytes[3]]
    }

    fn record_failure(&mut self, error: WsError) -> WsError {
        self.failure = Some(error.clone());
        error
    }
}

fn encode_frame_bytes(
    fin: bool,
    rsv1: bool,
    opcode: OpCode,
    payload: &[u8],
    mask: Option<[u8; 4]>,
) -> Result<Vec<u8>, WsError> {
    let payload_len = u64::try_from(payload.len()).map_err(|_| WsError::FrameTooLarge {
        limit: usize::MAX,
        actual: u64::MAX,
    })?;

    let mut header = Vec::with_capacity(14);
    let mut first = opcode.as_u8();
    if fin {
        first |= 0x80;
    }
    if rsv1 {
        first |= 0x40;
    }
    header.push(first);
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };

    if payload_len <= 125 {
        header.push(
            mask_bit
                | u8::try_from(payload_len).map_err(|_| WsError::FrameTooLarge {
                    limit: usize::MAX,
                    actual: payload_len,
                })?,
        );
    } else if payload_len <= u64::from(u16::MAX) {
        header.push(mask_bit | 126);
        let extended = u16::try_from(payload_len).map_err(|_| WsError::FrameTooLarge {
            limit: usize::MAX,
            actual: payload_len,
        })?;
        header.extend_from_slice(&extended.to_be_bytes());
    } else {
        header.push(mask_bit | 127);
        header.extend_from_slice(&payload_len.to_be_bytes());
    }

    if let Some(key) = mask {
        header.extend_from_slice(&key);
    }

    let capacity = header
        .len()
        .checked_add(payload.len())
        .ok_or(WsError::FrameTooLarge {
            limit: usize::MAX,
            actual: u64::MAX,
        })?;
    let mut output = Vec::with_capacity(capacity);
    output.extend_from_slice(&header);
    let payload_start = output.len();
    output.extend_from_slice(payload);
    if let Some(key) = mask {
        if let Some(slice) = output.get_mut(payload_start..) {
            apply_mask(slice, key);
        }
    }
    Ok(output)
}
