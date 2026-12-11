use std::collections::HashMap;

use bytes::{Buf, Bytes, BytesMut};

use crate::h2::error::{H2Error, H2Result};
use crate::h2::flow::{self, FlowControl};
use crate::h2::frame::{
    decode, error_code, Frame, FrameHeader, FrameType, GoAwayFrame, HeadersFrame, PingFrame,
    Priority, PriorityFrame, RstStreamFrame, SettingsFrame, WindowUpdateFrame, FRAME_HEADER_LEN,
    MAX_STREAM_ID,
};
use crate::h2::limits::H2Limits;
use crate::h2::settings::{setting_id, Setting, Settings};
use crate::h2::stream::{Stream, StreamState};

pub const CLIENT_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Client,
    Server,
}

impl Role {
    pub fn preface(self) -> &'static [u8] {
        match self {
            Self::Client => CLIENT_PREFACE,
            Self::Server => &[],
        }
    }

    pub fn is_client(self) -> bool {
        self == Self::Client
    }

    pub fn is_server(self) -> bool {
        self == Self::Server
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Settings {
        settings: Vec<Setting>,
    },
    SettingsAck,
    Headers {
        stream_id: u32,
        end_stream: bool,
        header_block: Bytes,
    },
    Data {
        stream_id: u32,
        end_stream: bool,
        data: Bytes,
    },
    RstStream {
        stream_id: u32,
        error_code: u32,
    },
    Ping {
        ack: bool,
        opaque: [u8; 8],
    },
    GoAway {
        last_stream_id: u32,
        error_code: u32,
        debug_data: Bytes,
    },
    WindowUpdate {
        stream_id: u32,
        increment: u32,
    },
    Priority {
        stream_id: u32,
        priority: Priority,
    },
}

#[derive(Debug, Clone)]
struct ContinuationState {
    stream_id: u32,
    end_stream: bool,
    block: BytesMut,
    frames: usize,
}

#[derive(Debug)]
pub struct Connection {
    role: Role,
    limits: H2Limits,
    input: BytesMut,
    output: BytesMut,
    local_settings: Settings,
    peer_settings: Settings,
    flow: FlowControl,
    streams: HashMap<u32, Stream>,
    active_streams: usize,
    last_local_stream_id: u32,
    last_peer_stream_id: u32,
    last_goaway_stream_id: u32,
    peer_max_frame_size: u32,
    recv_max_frame_size: u32,
    continuation: Option<ContinuationState>,
    started: bool,
    preface_received: bool,
    first_frame_done: bool,
    goaway_received: bool,
    goaway_sent: bool,
    failed: bool,
}

impl Connection {
    pub fn new(role: Role) -> Self {
        Self::build(role, H2Limits::default())
    }

    pub fn client() -> Self {
        Self::new(Role::Client)
    }

    pub fn server() -> Self {
        Self::new(Role::Server)
    }

    pub fn with_limits(role: Role, limits: H2Limits) -> H2Result<Self> {
        limits.validate()?;
        Ok(Self::build(role, limits))
    }

    fn build(role: Role, limits: H2Limits) -> Self {
        let mut local_settings = Settings::new();
        let _ = local_settings.set(Setting::new(
            setting_id::MAX_FRAME_SIZE,
            limits.max_frame_size,
        ));
        let _ = local_settings.set(Setting::new(
            setting_id::MAX_CONCURRENT_STREAMS,
            limits.max_concurrent_streams,
        ));
        if let Ok(max_header_list) = u32::try_from(limits.max_header_block_size) {
            let _ = local_settings.set(Setting::new(
                setting_id::MAX_HEADER_LIST_SIZE,
                max_header_list,
            ));
        }
        Self {
            role,
            limits,
            input: BytesMut::new(),
            output: BytesMut::new(),
            local_settings,
            peer_settings: Settings::new(),
            flow: FlowControl::new(),
            streams: HashMap::new(),
            active_streams: 0,
            last_local_stream_id: 0,
            last_peer_stream_id: 0,
            last_goaway_stream_id: MAX_STREAM_ID,
            peer_max_frame_size: crate::h2::settings::DEFAULT_MAX_FRAME_SIZE,
            recv_max_frame_size: limits.max_frame_size,
            continuation: None,
            started: false,
            preface_received: role.is_client(),
            first_frame_done: false,
            goaway_received: false,
            goaway_sent: false,
            failed: false,
        }
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn limits(&self) -> H2Limits {
        self.limits
    }

    pub fn local_settings(&self) -> &Settings {
        &self.local_settings
    }

    pub fn peer_settings(&self) -> &Settings {
        &self.peer_settings
    }

    pub fn stream(&self, stream_id: u32) -> Option<&Stream> {
        self.streams.get(&stream_id)
    }

    pub fn streams(&self) -> impl Iterator<Item = &Stream> {
        self.streams.values()
    }

    pub fn active_streams(&self) -> usize {
        self.active_streams
    }

    pub fn is_failed(&self) -> bool {
        self.failed
    }

    pub fn is_goaway_received(&self) -> bool {
        self.goaway_received
    }

    pub fn is_goaway_sent(&self) -> bool {
        self.goaway_sent
    }

    pub fn goaway_last_stream_id(&self) -> u32 {
        self.last_goaway_stream_id
    }

    pub fn last_local_stream_id(&self) -> u32 {
        self.last_local_stream_id
    }

    pub fn last_peer_stream_id(&self) -> u32 {
        self.last_peer_stream_id
    }

    pub fn buffered(&self) -> usize {
        self.input.len()
    }

    pub fn connection_send_window(&self) -> i64 {
        self.flow.connection_send()
    }

    pub fn connection_recv_window(&self) -> i64 {
        self.flow.connection_recv()
    }

    pub fn peer_max_frame_size(&self) -> u32 {
        self.peer_max_frame_size
    }

    pub fn recv_max_frame_size(&self) -> u32 {
        self.recv_max_frame_size
    }

    pub fn output_len(&self) -> usize {
        self.output.len()
    }

    pub fn take_output(&mut self) -> Bytes {
        std::mem::take(&mut self.output).freeze()
    }

    pub fn start(&mut self) -> H2Result<()> {
        if self.started {
            return Err(H2Error::AlreadyStarted);
        }
        self.started = true;
        if self.role.is_client() {
            self.output.extend_from_slice(CLIENT_PREFACE);
        }
        let settings = self.local_settings.entries().to_vec();
        self.write_settings(&settings)
    }

    pub fn send_settings(&mut self, settings: &[Setting]) -> H2Result<()> {
        let mut next = self.local_settings.clone();
        for setting in settings {
            setting.validate()?;
            next.set(*setting)?;
        }
        let old_initial = self.local_settings.initial_window_size();
        let new_initial = next.initial_window_size();
        let delta = i64::from(new_initial) - i64::from(old_initial);
        if delta != 0 {
            for stream in self.streams.values_mut() {
                stream.recv_window = flow::adjust(stream.recv_window, delta, Some(stream.id))?;
            }
        }
        if let Some(max_frame_size) = next.get(setting_id::MAX_FRAME_SIZE) {
            self.recv_max_frame_size = max_frame_size;
        }
        self.local_settings = next;
        self.write_settings(settings)
    }

    pub fn send_settings_ack(&mut self) -> H2Result<()> {
        self.write_frame(&Frame::Settings(SettingsFrame {
            ack: true,
            settings: Vec::new(),
        }))
    }

    pub fn send_headers(&mut self, stream_id: u32, block: Bytes, end_stream: bool) -> H2Result<()> {
        self.send_headers_padded(stream_id, block, end_stream, 0)
    }

    pub fn send_headers_padded(
        &mut self,
        stream_id: u32,
        block: Bytes,
        end_stream: bool,
        padding: u8,
    ) -> H2Result<()> {
        self.send_headers_with_priority(stream_id, block, end_stream, padding, None)
    }

    pub fn send_headers_with_priority(
        &mut self,
        stream_id: u32,
        block: Bytes,
        end_stream: bool,
        padding: u8,
        priority: Option<Priority>,
    ) -> H2Result<()> {
        validate_stream_id(stream_id)?;
        if block.len() > self.limits.max_header_block_size {
            return Err(H2Error::HeaderBlockTooLarge {
                size: block.len(),
                max: self.limits.max_header_block_size,
            });
        }
        let mut is_new = false;
        let current = match self.streams.get(&stream_id) {
            Some(stream) => stream.state,
            None => {
                self.validate_new_local_stream(stream_id)?;
                is_new = true;
                StreamState::Idle
            }
        };
        let next = current
            .send_headers(end_stream)
            .map_err(|error| remap_stream_error(error, stream_id))?;
        if is_new {
            if let Some(limit) = self.peer_settings.max_concurrent_streams() {
                if self.active_streams >= limit as usize {
                    return Err(H2Error::TooManyStreams { limit });
                }
            }
        }
        let max_frame = self.peer_max_frame_size as usize;
        let padding_overhead = if padding > 0 {
            1 + usize::from(padding)
        } else {
            0
        };
        let priority_overhead = if priority.is_some() { 5 } else { 0 };
        let first_overhead = padding_overhead
            .checked_add(priority_overhead)
            .ok_or(H2Error::InvalidLimits)?;
        if first_overhead > max_frame {
            return Err(H2Error::InvalidPadding);
        }
        let first_capacity = max_frame - first_overhead;
        let padding_field = (padding > 0).then_some(usize::from(padding));
        let mut scratch = BytesMut::new();
        let mut offset = 0;
        let mut first = true;
        loop {
            let remaining = block.len() - offset;
            let capacity = if first { first_capacity } else { max_frame };
            let take = remaining.min(capacity);
            if take == 0 && remaining > 0 {
                return Err(H2Error::InvalidPadding);
            }
            let last = offset + take == block.len();
            let chunk = block.slice(offset..offset + take);
            let frame = if first {
                Frame::Headers(HeadersFrame {
                    stream_id,
                    end_stream,
                    end_headers: last,
                    priority,
                    block: chunk,
                    padding: padding_field,
                })
            } else {
                Frame::Continuation(crate::h2::frame::ContinuationFrame {
                    stream_id,
                    end_headers: last,
                    block: chunk,
                })
            };
            frame.encode(&mut scratch)?;
            offset += take;
            first = false;
            if last {
                break;
            }
        }
        if is_new {
            self.create_stream(stream_id);
            self.last_local_stream_id = stream_id;
        }
        self.assign_state(stream_id, next);
        self.output.extend_from_slice(&scratch);
        Ok(())
    }

    pub fn send_data(&mut self, stream_id: u32, data: Bytes, end_stream: bool) -> H2Result<()> {
        self.send_data_padded(stream_id, data, end_stream, 0)
    }

    pub fn send_data_padded(
        &mut self,
        stream_id: u32,
        data: Bytes,
        end_stream: bool,
        padding: u8,
    ) -> H2Result<()> {
        let current = self
            .streams
            .get(&stream_id)
            .ok_or(H2Error::UnknownStream { stream_id })?
            .state;
        let next = current
            .send_data(end_stream)
            .map_err(|error| remap_stream_error(error, stream_id))?;
        let max_frame = self.peer_max_frame_size as usize;
        let padding_overhead = if padding > 0 {
            1 + usize::from(padding)
        } else {
            0
        };
        if padding_overhead > max_frame {
            return Err(H2Error::InvalidPadding);
        }
        let capacity = max_frame - padding_overhead;
        if !data.is_empty() && capacity == 0 {
            return Err(H2Error::FrameTooLarge {
                length: u32::MAX,
                max: self.peer_max_frame_size,
            });
        }
        let frame_count = if data.is_empty() {
            1
        } else {
            data.len().div_ceil(capacity)
        };
        let amount = data
            .len()
            .checked_add(padding_overhead.saturating_mul(frame_count))
            .ok_or(H2Error::InvalidLimits)?;
        let send_window = self
            .streams
            .get(&stream_id)
            .ok_or(H2Error::UnknownStream { stream_id })?
            .send_window;
        let requested = i64::try_from(amount).map_err(|_| H2Error::FlowControlExceeded {
            stream_id: Some(stream_id),
            window: send_window,
            size: amount,
        })?;
        if requested > self.flow.connection_send() {
            return Err(H2Error::FlowControlExceeded {
                stream_id: None,
                window: self.flow.connection_send(),
                size: amount,
            });
        }
        if requested > send_window {
            return Err(H2Error::FlowControlExceeded {
                stream_id: Some(stream_id),
                window: send_window,
                size: amount,
            });
        }
        let mut scratch = BytesMut::new();
        let padding_field = (padding > 0).then_some(usize::from(padding));
        if data.is_empty() {
            Frame::Data(crate::h2::frame::DataFrame {
                stream_id,
                end_stream,
                data: Bytes::new(),
                padding: padding_field,
            })
            .encode(&mut scratch)?;
        } else {
            let mut offset = 0;
            while offset < data.len() {
                let end = (offset + capacity).min(data.len());
                let last = end == data.len();
                Frame::Data(crate::h2::frame::DataFrame {
                    stream_id,
                    end_stream: end_stream && last,
                    data: data.slice(offset..end),
                    padding: padding_field,
                })
                .encode(&mut scratch)?;
                offset = end;
            }
        }
        self.flow.take_send(amount)?;
        if let Some(stream) = self.streams.get_mut(&stream_id) {
            flow::take(&mut stream.send_window, amount, Some(stream_id))?;
        }
        self.assign_state(stream_id, next);
        self.output.extend_from_slice(&scratch);
        Ok(())
    }

    pub fn send_rst_stream(&mut self, stream_id: u32, error_code: u32) -> H2Result<()> {
        let current = self
            .streams
            .get(&stream_id)
            .ok_or(H2Error::UnknownStream { stream_id })?
            .state;
        let next = current
            .send_rst_stream()
            .map_err(|error| remap_stream_error(error, stream_id))?;
        let mut scratch = BytesMut::new();
        Frame::RstStream(RstStreamFrame {
            stream_id,
            error_code,
        })
        .encode(&mut scratch)?;
        self.assign_state(stream_id, next);
        self.output.extend_from_slice(&scratch);
        Ok(())
    }

    pub fn send_ping(&mut self, opaque: [u8; 8]) -> H2Result<()> {
        self.write_frame(&Frame::Ping(PingFrame { ack: false, opaque }))
    }

    pub fn send_ping_ack(&mut self, opaque: [u8; 8]) -> H2Result<()> {
        self.write_frame(&Frame::Ping(PingFrame { ack: true, opaque }))
    }

    pub fn send_goaway(
        &mut self,
        last_stream_id: u32,
        error_code: u32,
        debug_data: Bytes,
    ) -> H2Result<()> {
        if last_stream_id > MAX_STREAM_ID {
            return Err(H2Error::InvalidStreamId {
                stream_id: last_stream_id,
            });
        }
        self.goaway_sent = true;
        self.write_frame(&Frame::GoAway(GoAwayFrame {
            last_stream_id,
            error_code,
            debug_data,
        }))
    }

    pub fn send_window_update(&mut self, stream_id: u32, increment: u32) -> H2Result<()> {
        if increment == 0 {
            return Err(H2Error::ZeroWindowUpdate);
        }
        if increment > MAX_STREAM_ID {
            return Err(H2Error::InvalidWindowUpdate { increment });
        }
        if stream_id == 0 {
            self.flow.update_recv(increment)?;
        } else {
            let stream = self
                .streams
                .get_mut(&stream_id)
                .ok_or(H2Error::UnknownStream { stream_id })?;
            flow::update(&mut stream.recv_window, increment, Some(stream_id))?;
        }
        self.write_frame(&Frame::WindowUpdate(WindowUpdateFrame {
            stream_id,
            increment,
        }))
    }

    pub fn send_priority(
        &mut self,
        stream_id: u32,
        dependency: u32,
        weight: u16,
        exclusive: bool,
    ) -> H2Result<()> {
        self.write_frame(&Frame::Priority(PriorityFrame {
            stream_id,
            priority: Priority {
                dependency,
                exclusive,
                weight,
            },
        }))
    }

    pub fn encode(&mut self, frame: &Frame) -> H2Result<()> {
        self.write_frame(frame)
    }

    pub fn feed(&mut self, input: &[u8]) -> H2Result<Vec<Event>> {
        if self.failed {
            return Err(H2Error::Failed);
        }
        let total = self
            .input
            .len()
            .checked_add(input.len())
            .ok_or(H2Error::BufferLimit {
                limit: self.limits.max_buffered_bytes,
            })?;
        if total > self.limits.max_buffered_bytes {
            self.failed = true;
            return Err(H2Error::BufferLimit {
                limit: self.limits.max_buffered_bytes,
            });
        }
        self.input.extend_from_slice(input);
        let result = self.process();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn process(&mut self) -> H2Result<Vec<Event>> {
        let mut events = Vec::new();
        if self.role.is_server() && !self.preface_received {
            if self.input.len() < CLIENT_PREFACE.len() {
                return Ok(events);
            }
            if &self.input[..CLIENT_PREFACE.len()] != CLIENT_PREFACE {
                return Err(H2Error::InvalidPreface);
            }
            self.input.advance(CLIENT_PREFACE.len());
            self.preface_received = true;
        }
        loop {
            if self.input.len() < FRAME_HEADER_LEN {
                break;
            }
            let header = FrameHeader::parse(&self.input)?;
            if header.length > self.recv_max_frame_size {
                return Err(H2Error::FrameTooLarge {
                    length: header.length,
                    max: self.recv_max_frame_size,
                });
            }
            let total = FRAME_HEADER_LEN + header.length as usize;
            if self.input.len() < total {
                break;
            }
            let (frame, consumed) = decode(&self.input, self.recv_max_frame_size)?;
            self.input.advance(consumed);
            self.handle_frame(frame, &mut events)?;
        }
        Ok(events)
    }

    fn handle_frame(&mut self, frame: Frame, events: &mut Vec<Event>) -> H2Result<()> {
        if !self.first_frame_done {
            match &frame {
                Frame::Settings(settings) if !settings.ack => {}
                _ => return Err(H2Error::MissingSettings),
            }
            self.first_frame_done = true;
        }
        if let Some(continuation) = self.continuation.take() {
            return self.handle_continuation(continuation, frame, events);
        }
        match frame {
            Frame::Data(frame) => self.handle_data(frame, events),
            Frame::Headers(frame) => self.handle_headers(frame, events),
            Frame::Priority(frame) => {
                events.push(Event::Priority {
                    stream_id: frame.stream_id,
                    priority: frame.priority,
                });
                Ok(())
            }
            Frame::RstStream(frame) => self.handle_rst_stream(frame, events),
            Frame::Settings(frame) => self.handle_settings(frame, events),
            Frame::PushPromise(_) => Err(H2Error::PushPromiseUnsupported),
            Frame::Ping(frame) => {
                events.push(Event::Ping {
                    ack: frame.ack,
                    opaque: frame.opaque,
                });
                Ok(())
            }
            Frame::GoAway(frame) => self.handle_goaway(frame, events),
            Frame::WindowUpdate(frame) => self.handle_window_update(frame, events),
            Frame::Continuation(_) => Err(H2Error::UnexpectedFrame {
                expected: "HEADERS",
                actual: FrameType::Continuation.name(),
            }),
            Frame::Unknown(_) => Ok(()),
        }
    }

    fn handle_continuation(
        &mut self,
        mut state: ContinuationState,
        frame: Frame,
        events: &mut Vec<Event>,
    ) -> H2Result<()> {
        let Frame::Continuation(continuation) = frame else {
            return Err(H2Error::UnexpectedFrame {
                expected: "CONTINUATION",
                actual: frame.frame_type().name(),
            });
        };
        if continuation.stream_id != state.stream_id {
            return Err(H2Error::UnexpectedFrame {
                expected: "CONTINUATION on the same stream",
                actual: "CONTINUATION on another stream",
            });
        }
        state.frames += 1;
        if state.frames > self.limits.max_continuations {
            return Err(H2Error::TooManyContinuations {
                limit: self.limits.max_continuations,
            });
        }
        let size = state
            .block
            .len()
            .checked_add(continuation.block.len())
            .ok_or(H2Error::HeaderBlockTooLarge {
                size: usize::MAX,
                max: self.limits.max_header_block_size,
            })?;
        if size > self.limits.max_header_block_size {
            return Err(H2Error::HeaderBlockTooLarge {
                size,
                max: self.limits.max_header_block_size,
            });
        }
        state.block.extend_from_slice(&continuation.block);
        if continuation.end_headers {
            events.push(Event::Headers {
                stream_id: state.stream_id,
                end_stream: state.end_stream,
                header_block: state.block.freeze(),
            });
        } else {
            self.continuation = Some(state);
        }
        Ok(())
    }

    fn handle_headers(&mut self, frame: HeadersFrame, events: &mut Vec<Event>) -> H2Result<()> {
        let stream_id = frame.stream_id;
        let mut is_new = false;
        let current = match self.streams.get(&stream_id) {
            Some(stream) => stream.state,
            None => {
                self.validate_new_remote_stream(stream_id)?;
                is_new = true;
                StreamState::Idle
            }
        };
        let next = current
            .receive_headers(frame.end_stream)
            .map_err(|error| remap_stream_error(error, stream_id))?;
        if is_new {
            if self.active_streams >= self.limits.max_concurrent_streams as usize {
                return Err(H2Error::TooManyStreams {
                    limit: self.limits.max_concurrent_streams,
                });
            }
            self.create_stream(stream_id);
        }
        self.assign_state(stream_id, next);
        if frame.block.len() > self.limits.max_header_block_size {
            return Err(H2Error::HeaderBlockTooLarge {
                size: frame.block.len(),
                max: self.limits.max_header_block_size,
            });
        }
        if frame.end_headers {
            events.push(Event::Headers {
                stream_id,
                end_stream: frame.end_stream,
                header_block: frame.block,
            });
        } else {
            self.continuation = Some(ContinuationState {
                stream_id,
                end_stream: frame.end_stream,
                block: BytesMut::from(frame.block.as_ref()),
                frames: 0,
            });
        }
        Ok(())
    }

    fn handle_data(
        &mut self,
        frame: crate::h2::frame::DataFrame,
        events: &mut Vec<Event>,
    ) -> H2Result<()> {
        let stream_id = frame.stream_id;
        let current = self
            .streams
            .get(&stream_id)
            .ok_or(H2Error::UnknownStream { stream_id })?
            .state;
        let next = current
            .receive_data(frame.end_stream)
            .map_err(|error| remap_stream_error(error, stream_id))?;
        let amount = frame.flow_size();
        self.flow.take_recv(amount)?;
        if let Some(stream) = self.streams.get_mut(&stream_id) {
            flow::take(&mut stream.recv_window, amount, Some(stream_id))?;
        }
        self.assign_state(stream_id, next);
        events.push(Event::Data {
            stream_id,
            end_stream: frame.end_stream,
            data: frame.data,
        });
        Ok(())
    }

    fn handle_rst_stream(
        &mut self,
        frame: RstStreamFrame,
        events: &mut Vec<Event>,
    ) -> H2Result<()> {
        let Some(stream) = self.streams.get(&frame.stream_id) else {
            if frame.stream_id > self.max_seen_stream_id() {
                return Err(H2Error::UnknownStream {
                    stream_id: frame.stream_id,
                });
            }
            events.push(Event::RstStream {
                stream_id: frame.stream_id,
                error_code: frame.error_code,
            });
            return Ok(());
        };
        let next = stream
            .state
            .receive_rst_stream()
            .map_err(|error| remap_stream_error(error, frame.stream_id))?;
        self.assign_state(frame.stream_id, next);
        events.push(Event::RstStream {
            stream_id: frame.stream_id,
            error_code: frame.error_code,
        });
        Ok(())
    }

    fn handle_settings(&mut self, frame: SettingsFrame, events: &mut Vec<Event>) -> H2Result<()> {
        if frame.ack {
            events.push(Event::SettingsAck);
            return Ok(());
        }
        self.apply_peer_settings(&frame.settings)?;
        events.push(Event::Settings {
            settings: frame.settings,
        });
        Ok(())
    }

    fn apply_peer_settings(&mut self, settings: &[Setting]) -> H2Result<()> {
        let mut next = self.peer_settings.clone();
        for setting in settings {
            setting.validate()?;
            if self.role.is_client() && setting.id == setting_id::ENABLE_PUSH {
                return Err(H2Error::InvalidSetting {
                    id: setting.id,
                    value: setting.value,
                });
            }
            next.set(*setting)?;
        }
        let old_initial = self.peer_settings.initial_window_size();
        let new_initial = next.initial_window_size();
        let delta = i64::from(new_initial) - i64::from(old_initial);
        if delta != 0 {
            for stream in self.streams.values_mut() {
                stream.send_window = flow::adjust(stream.send_window, delta, Some(stream.id))?;
            }
        }
        self.peer_max_frame_size = next.max_frame_size();
        self.peer_settings = next;
        Ok(())
    }

    fn handle_goaway(&mut self, frame: GoAwayFrame, events: &mut Vec<Event>) -> H2Result<()> {
        self.goaway_received = true;
        self.last_goaway_stream_id = frame.last_stream_id;
        let close: Vec<u32> = self
            .streams
            .iter()
            .filter(|(id, stream)| {
                stream.state.is_active()
                    && **id > frame.last_stream_id
                    && self.is_local_stream(**id)
            })
            .map(|(id, _)| *id)
            .collect();
        for stream_id in close {
            self.assign_state(stream_id, StreamState::Closed);
        }
        events.push(Event::GoAway {
            last_stream_id: frame.last_stream_id,
            error_code: frame.error_code,
            debug_data: frame.debug_data,
        });
        Ok(())
    }

    fn handle_window_update(
        &mut self,
        frame: WindowUpdateFrame,
        events: &mut Vec<Event>,
    ) -> H2Result<()> {
        if frame.increment == 0 {
            return Err(H2Error::ZeroWindowUpdate);
        }
        if frame.stream_id == 0 {
            self.flow.update_send(frame.increment)?;
        } else if let Some(stream) = self.streams.get_mut(&frame.stream_id) {
            if flow::update(
                &mut stream.send_window,
                frame.increment,
                Some(frame.stream_id),
            )
            .is_err()
            {
                self.send_rst_stream(frame.stream_id, error_code::FLOW_CONTROL_ERROR)?;
                self.assign_state(frame.stream_id, StreamState::Closed);
                return Ok(());
            }
        } else if frame.stream_id > self.max_seen_stream_id() {
            return Err(H2Error::UnknownStream {
                stream_id: frame.stream_id,
            });
        }
        events.push(Event::WindowUpdate {
            stream_id: frame.stream_id,
            increment: frame.increment,
        });
        Ok(())
    }

    fn validate_new_local_stream(&self, stream_id: u32) -> H2Result<()> {
        validate_stream_id(stream_id)?;
        if self.goaway_received {
            return Err(H2Error::GoAwayReceived);
        }
        match self.role {
            Role::Client => {
                if stream_id.is_multiple_of(2) || stream_id <= self.last_local_stream_id {
                    return Err(H2Error::InvalidStreamId { stream_id });
                }
                Ok(())
            }
            Role::Server => Err(H2Error::PushPromiseUnsupported),
        }
    }

    fn validate_new_remote_stream(&mut self, stream_id: u32) -> H2Result<()> {
        validate_stream_id(stream_id)?;
        if !self.role.is_server() {
            return Err(H2Error::InvalidStreamId { stream_id });
        }
        if self.goaway_received {
            return Err(H2Error::InvalidStreamId { stream_id });
        }
        if stream_id.is_multiple_of(2) || stream_id <= self.last_peer_stream_id {
            return Err(H2Error::InvalidStreamId { stream_id });
        }
        self.last_peer_stream_id = stream_id;
        Ok(())
    }

    fn create_stream(&mut self, stream_id: u32) {
        let send_window = self.peer_settings.initial_window_size();
        let recv_window = self.local_settings.initial_window_size();
        self.streams
            .insert(stream_id, Stream::new(stream_id, send_window, recv_window));
        self.prune_streams();
    }

    fn assign_state(&mut self, stream_id: u32, next: StreamState) {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return;
        };
        let was_active = stream.state.is_active();
        stream.state = next;
        let is_active = next.is_active();
        if was_active && !is_active {
            self.active_streams = self.active_streams.saturating_sub(1);
        } else if !was_active && is_active {
            self.active_streams = self.active_streams.saturating_add(1);
        }
        if next.is_closed() {
            self.prune_streams();
        }
    }

    fn prune_streams(&mut self) {
        let limit = (self.limits.max_concurrent_streams as usize)
            .saturating_mul(2)
            .saturating_add(32);
        while self.streams.len() > limit {
            let closed = self
                .streams
                .iter()
                .filter(|(_, stream)| stream.state.is_closed())
                .map(|(id, _)| *id)
                .min();
            match closed {
                Some(id) => {
                    self.streams.remove(&id);
                }
                None => break,
            }
        }
    }

    fn is_local_stream(&self, stream_id: u32) -> bool {
        match self.role {
            Role::Client => stream_id % 2 == 1,
            Role::Server => stream_id.is_multiple_of(2),
        }
    }

    fn max_seen_stream_id(&self) -> u32 {
        self.last_local_stream_id.max(self.last_peer_stream_id)
    }

    fn write_settings(&mut self, settings: &[Setting]) -> H2Result<()> {
        self.write_frame(&Frame::Settings(SettingsFrame {
            ack: false,
            settings: settings.to_vec(),
        }))
    }

    fn write_frame(&mut self, frame: &Frame) -> H2Result<()> {
        frame.encode(&mut self.output)
    }
}

fn validate_stream_id(stream_id: u32) -> H2Result<()> {
    if stream_id == 0 {
        return Err(H2Error::StreamIdZero);
    }
    if stream_id > MAX_STREAM_ID {
        return Err(H2Error::InvalidStreamId { stream_id });
    }
    Ok(())
}

fn remap_stream_error(error: H2Error, stream_id: u32) -> H2Error {
    match error {
        H2Error::InvalidStreamState { state, frame, .. } => H2Error::InvalidStreamState {
            stream_id,
            state,
            frame,
        },
        other => other,
    }
}
