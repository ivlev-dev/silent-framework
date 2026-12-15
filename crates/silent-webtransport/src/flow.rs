use std::collections::BTreeSet;
use std::fmt;

use crate::{ControlCapsule, StreamKind, WT_FLOW_CONTROL_ERROR};

pub const MAX_STREAMS_VALUE: u64 = 1 << 60;
pub const MAX_DATA_VALUE: u64 = (1 << 62) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FlowControlSettings {
    pub initial_max_data: u64,
    pub initial_max_streams_bidi: u64,
    pub initial_max_streams_uni: u64,
}

impl FlowControlSettings {
    pub const fn new(
        initial_max_data: u64,
        initial_max_streams_bidi: u64,
        initial_max_streams_uni: u64,
    ) -> Self {
        Self {
            initial_max_data,
            initial_max_streams_bidi,
            initial_max_streams_uni,
        }
    }

    pub const fn declares_flow_control(&self) -> bool {
        self.initial_max_data != 0
            || self.initial_max_streams_bidi != 0
            || self.initial_max_streams_uni != 0
    }

    pub fn from_h3_settings(settings: &silent_h3::Settings) -> Self {
        Self {
            initial_max_data: settings.wt_initial_max_data().unwrap_or(0),
            initial_max_streams_bidi: settings.wt_initial_max_streams_bidi().unwrap_or(0),
            initial_max_streams_uni: settings.wt_initial_max_streams_uni().unwrap_or(0),
        }
    }

    pub const fn max_streams(&self, kind: StreamKind) -> u64 {
        match kind {
            StreamKind::Bidirectional => self.initial_max_streams_bidi,
            StreamKind::Unidirectional => self.initial_max_streams_uni,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FlowControlConfig {
    pub data_window: u64,
    pub data_watermark: u64,
    pub streams_watermark: u64,
}

impl FlowControlConfig {
    pub const fn new(data_window: u64, data_watermark: u64, streams_watermark: u64) -> Self {
        Self {
            data_window,
            data_watermark,
            streams_watermark,
        }
    }

    pub fn for_settings(local: FlowControlSettings) -> Self {
        let data_window = local.initial_max_data;
        let data_watermark = if data_window == 0 {
            0
        } else {
            (data_window / 2).max(1)
        };
        Self {
            data_window,
            data_watermark,
            streams_watermark: 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowControlError {
    Session(&'static str),
    InvalidStream(&'static str),
    InvalidLimit(&'static str),
}

impl FlowControlError {
    pub const fn error_code(&self) -> u64 {
        WT_FLOW_CONTROL_ERROR
    }
}

impl fmt::Display for FlowControlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(reason) => write!(formatter, "ошибка flow control сессии: {reason}"),
            Self::InvalidStream(reason) => write!(formatter, "некорректный поток: {reason}"),
            Self::InvalidLimit(reason) => write!(formatter, "некорректный лимит: {reason}"),
        }
    }
}

impl std::error::Error for FlowControlError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataSendOutcome {
    Granted(u64),
    Blocked {
        available: u64,
        capsule: ControlCapsule,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamOpenOutcome {
    Opened,
    Blocked { capsule: ControlCapsule },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapsuleOutcome {
    Ignored,
    Applied,
    Error(FlowControlError),
}

#[derive(Debug, Clone, Default)]
struct StreamState {
    max: u64,
    opened: u64,
    active: BTreeSet<u64>,
    closed_since_update: u64,
}

#[derive(Debug, Clone)]
struct SendFlow {
    max_data: u64,
    consumed_data: u64,
    bidi: StreamState,
    uni: StreamState,
}

impl SendFlow {
    fn new(remote: FlowControlSettings) -> Self {
        Self {
            max_data: remote.initial_max_data,
            consumed_data: 0,
            bidi: StreamState {
                max: remote.initial_max_streams_bidi,
                ..StreamState::default()
            },
            uni: StreamState {
                max: remote.initial_max_streams_uni,
                ..StreamState::default()
            },
        }
    }

    fn streams(&self, kind: StreamKind) -> &StreamState {
        match kind {
            StreamKind::Bidirectional => &self.bidi,
            StreamKind::Unidirectional => &self.uni,
        }
    }

    fn streams_mut(&mut self, kind: StreamKind) -> &mut StreamState {
        match kind {
            StreamKind::Bidirectional => &mut self.bidi,
            StreamKind::Unidirectional => &mut self.uni,
        }
    }
}

#[derive(Debug, Clone)]
struct RecvFlow {
    max_data: u64,
    consumed_data: u64,
    consumed_since_update: u64,
    bidi: StreamState,
    uni: StreamState,
}

impl RecvFlow {
    fn new(local: FlowControlSettings) -> Self {
        Self {
            max_data: local.initial_max_data,
            consumed_data: 0,
            consumed_since_update: 0,
            bidi: StreamState {
                max: local.initial_max_streams_bidi,
                ..StreamState::default()
            },
            uni: StreamState {
                max: local.initial_max_streams_uni,
                ..StreamState::default()
            },
        }
    }

    fn streams(&self, kind: StreamKind) -> &StreamState {
        match kind {
            StreamKind::Bidirectional => &self.bidi,
            StreamKind::Unidirectional => &self.uni,
        }
    }

    fn streams_mut(&mut self, kind: StreamKind) -> &mut StreamState {
        match kind {
            StreamKind::Bidirectional => &mut self.bidi,
            StreamKind::Unidirectional => &mut self.uni,
        }
    }

    fn next_data_limit(&self, window: u64) -> Option<u64> {
        let target = self
            .consumed_data
            .saturating_add(window)
            .min(MAX_DATA_VALUE);
        if target > self.max_data {
            Some(target)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct FlowControl {
    enabled: bool,
    config: FlowControlConfig,
    send: SendFlow,
    recv: RecvFlow,
}

impl FlowControl {
    pub fn new(
        local: FlowControlSettings,
        remote: FlowControlSettings,
    ) -> Result<Self, FlowControlError> {
        let config = FlowControlConfig::for_settings(local);
        Self::with_config(local, remote, config)
    }

    pub fn with_config(
        local: FlowControlSettings,
        remote: FlowControlSettings,
        config: FlowControlConfig,
    ) -> Result<Self, FlowControlError> {
        validate_limits(&local)?;
        validate_limits(&remote)?;
        let enabled = local.declares_flow_control() && remote.declares_flow_control();
        Ok(Self {
            enabled,
            config,
            send: SendFlow::new(remote),
            recv: RecvFlow::new(local),
        })
    }

    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn send_max_data(&self) -> u64 {
        self.send.max_data
    }

    pub fn send_consumed_data(&self) -> u64 {
        self.send.consumed_data
    }

    pub fn send_available_data(&self) -> u64 {
        self.send.max_data.saturating_sub(self.send.consumed_data)
    }

    pub fn send_max_streams(&self, kind: StreamKind) -> u64 {
        self.send.streams(kind).max
    }

    pub fn send_opened_streams(&self, kind: StreamKind) -> u64 {
        self.send.streams(kind).opened
    }

    pub fn send_active_streams(&self, kind: StreamKind) -> usize {
        self.send.streams(kind).active.len()
    }

    pub fn recv_max_data(&self) -> u64 {
        self.recv.max_data
    }

    pub fn recv_consumed_data(&self) -> u64 {
        self.recv.consumed_data
    }

    pub fn recv_available_data(&self) -> u64 {
        self.recv.max_data.saturating_sub(self.recv.consumed_data)
    }

    pub fn recv_max_streams(&self, kind: StreamKind) -> u64 {
        self.recv.streams(kind).max
    }

    pub fn recv_opened_streams(&self, kind: StreamKind) -> u64 {
        self.recv.streams(kind).opened
    }

    pub fn recv_active_streams(&self, kind: StreamKind) -> usize {
        self.recv.streams(kind).active.len()
    }

    pub fn send_data(&mut self, len: u64) -> Result<DataSendOutcome, FlowControlError> {
        if !self.enabled {
            return Ok(DataSendOutcome::Granted(len));
        }
        let remaining = self.send.max_data.saturating_sub(self.send.consumed_data);
        if len > remaining {
            return Ok(DataSendOutcome::Blocked {
                available: remaining,
                capsule: ControlCapsule::DataBlocked(self.send.max_data),
            });
        }
        self.send.consumed_data += len;
        Ok(DataSendOutcome::Granted(len))
    }

    pub fn consume_data(&mut self, len: u64) -> Result<Option<ControlCapsule>, FlowControlError> {
        if !self.enabled {
            return Ok(None);
        }
        let remaining = self.recv.max_data.saturating_sub(self.recv.consumed_data);
        if len > remaining {
            return Err(FlowControlError::Session(
                "входящие данные превышают WT_MAX_DATA",
            ));
        }
        self.recv.consumed_data += len;
        self.recv.consumed_since_update = self.recv.consumed_since_update.saturating_add(len);
        if self.config.data_watermark == 0
            || self.recv.consumed_since_update < self.config.data_watermark
        {
            return Ok(None);
        }
        let Some(new_max) = self.recv.next_data_limit(self.config.data_window) else {
            self.recv.consumed_since_update = 0;
            return Ok(None);
        };
        self.recv.max_data = new_max;
        self.recv.consumed_since_update = 0;
        Ok(Some(ControlCapsule::MaxData(new_max)))
    }

    pub fn grant_max_data(&mut self, maximum: u64) -> Result<ControlCapsule, FlowControlError> {
        if !self.enabled {
            return Err(FlowControlError::InvalidLimit("flow control отключён"));
        }
        if maximum > MAX_DATA_VALUE {
            return Err(FlowControlError::InvalidLimit(
                "WT_MAX_DATA превышает varint",
            ));
        }
        if maximum <= self.recv.max_data {
            return Err(FlowControlError::InvalidLimit(
                "WT_MAX_DATA должен увеличивать лимит",
            ));
        }
        self.recv.max_data = maximum;
        self.recv.consumed_since_update = 0;
        Ok(ControlCapsule::MaxData(maximum))
    }

    pub fn grant_max_streams(
        &mut self,
        kind: StreamKind,
        maximum: u64,
    ) -> Result<ControlCapsule, FlowControlError> {
        if !self.enabled {
            return Err(FlowControlError::InvalidLimit("flow control отключён"));
        }
        if maximum > MAX_STREAMS_VALUE {
            return Err(FlowControlError::InvalidLimit(
                "WT_MAX_STREAMS превышает 2^60",
            ));
        }
        let state = self.recv.streams_mut(kind);
        if maximum <= state.max {
            return Err(FlowControlError::InvalidLimit(
                "WT_MAX_STREAMS должен увеличивать лимит",
            ));
        }
        state.max = maximum;
        state.closed_since_update = 0;
        Ok(ControlCapsule::MaxStreams {
            bidirectional: kind == StreamKind::Bidirectional,
            maximum,
        })
    }

    pub fn open_stream(
        &mut self,
        kind: StreamKind,
        stream_id: u64,
    ) -> Result<StreamOpenOutcome, FlowControlError> {
        if !self.enabled {
            return Ok(StreamOpenOutcome::Opened);
        }
        let state = self.send.streams_mut(kind);
        if state.active.contains(&stream_id) {
            return Err(FlowControlError::InvalidStream("поток уже открыт"));
        }
        if state.opened >= state.max {
            return Ok(StreamOpenOutcome::Blocked {
                capsule: ControlCapsule::StreamsBlocked {
                    bidirectional: kind == StreamKind::Bidirectional,
                    maximum: state.max,
                },
            });
        }
        state.opened += 1;
        state.active.insert(stream_id);
        Ok(StreamOpenOutcome::Opened)
    }

    pub fn close_stream(
        &mut self,
        kind: StreamKind,
        stream_id: u64,
    ) -> Result<(), FlowControlError> {
        if !self.enabled {
            return Ok(());
        }
        let state = self.send.streams_mut(kind);
        if state.active.remove(&stream_id) {
            Ok(())
        } else {
            Err(FlowControlError::InvalidStream(
                "неизвестный открытый поток",
            ))
        }
    }

    pub fn stream_opened_by_peer(
        &mut self,
        kind: StreamKind,
        stream_id: u64,
    ) -> Result<(), FlowControlError> {
        if !self.enabled {
            return Ok(());
        }
        let state = self.recv.streams_mut(kind);
        if state.active.contains(&stream_id) {
            return Err(FlowControlError::InvalidStream("поток уже открыт"));
        }
        if state.opened >= state.max {
            return Err(FlowControlError::Session(
                "входящий поток превышает WT_MAX_STREAMS",
            ));
        }
        state.opened += 1;
        state.active.insert(stream_id);
        Ok(())
    }

    pub fn stream_closed(
        &mut self,
        kind: StreamKind,
        stream_id: u64,
    ) -> Result<Option<ControlCapsule>, FlowControlError> {
        if !self.enabled {
            return Ok(None);
        }
        let watermark = self.config.streams_watermark;
        let state = self.recv.streams_mut(kind);
        if !state.active.remove(&stream_id) {
            return Err(FlowControlError::InvalidStream(
                "неизвестный входящий поток",
            ));
        }
        state.closed_since_update = state.closed_since_update.saturating_add(1);
        if watermark == 0 || state.closed_since_update < watermark {
            return Ok(None);
        }
        let closed = state.closed_since_update;
        state.closed_since_update = 0;
        let new_max = state.max.saturating_add(closed).min(MAX_STREAMS_VALUE);
        if new_max <= state.max {
            return Ok(None);
        }
        state.max = new_max;
        Ok(Some(ControlCapsule::MaxStreams {
            bidirectional: kind == StreamKind::Bidirectional,
            maximum: new_max,
        }))
    }

    pub fn on_capsule(&mut self, capsule: &ControlCapsule) -> CapsuleOutcome {
        match capsule {
            ControlCapsule::MaxStreamData(_) | ControlCapsule::StreamDataBlocked(_) => {
                return CapsuleOutcome::Error(FlowControlError::Session(
                    "WT_MAX_STREAM_DATA и WT_STREAM_DATA_BLOCKED запрещены",
                ));
            }
            _ => {}
        }
        if !self.enabled {
            return CapsuleOutcome::Ignored;
        }
        match capsule {
            ControlCapsule::MaxData(maximum) => {
                if *maximum > MAX_DATA_VALUE {
                    return CapsuleOutcome::Error(FlowControlError::Session(
                        "WT_MAX_DATA превышает varint",
                    ));
                }
                if *maximum <= self.send.max_data {
                    return CapsuleOutcome::Error(FlowControlError::Session(
                        "WT_MAX_DATA не увеличивает лимит",
                    ));
                }
                self.send.max_data = *maximum;
                CapsuleOutcome::Applied
            }
            ControlCapsule::MaxStreams {
                bidirectional,
                maximum,
            } => {
                if *maximum > MAX_STREAMS_VALUE {
                    return CapsuleOutcome::Error(FlowControlError::Session(
                        "WT_MAX_STREAMS превышает 2^60",
                    ));
                }
                let state = self.send.streams_mut(stream_kind(*bidirectional));
                if *maximum <= state.max {
                    return CapsuleOutcome::Error(FlowControlError::Session(
                        "WT_MAX_STREAMS не увеличивает лимит",
                    ));
                }
                state.max = *maximum;
                CapsuleOutcome::Applied
            }
            ControlCapsule::DataBlocked(maximum) => {
                if *maximum > MAX_DATA_VALUE {
                    return CapsuleOutcome::Error(FlowControlError::Session(
                        "WT_DATA_BLOCKED превышает varint",
                    ));
                }
                CapsuleOutcome::Applied
            }
            ControlCapsule::StreamsBlocked { maximum, .. } => {
                if *maximum > MAX_STREAMS_VALUE {
                    return CapsuleOutcome::Error(FlowControlError::Session(
                        "WT_STREAMS_BLOCKED превышает 2^60",
                    ));
                }
                CapsuleOutcome::Applied
            }
            _ => CapsuleOutcome::Ignored,
        }
    }
}

fn stream_kind(bidirectional: bool) -> StreamKind {
    if bidirectional {
        StreamKind::Bidirectional
    } else {
        StreamKind::Unidirectional
    }
}

fn validate_limits(limits: &FlowControlSettings) -> Result<(), FlowControlError> {
    if limits.initial_max_data > MAX_DATA_VALUE {
        return Err(FlowControlError::InvalidLimit(
            "initial_max_data превышает varint",
        ));
    }
    if limits.initial_max_streams_bidi > MAX_STREAMS_VALUE {
        return Err(FlowControlError::InvalidLimit(
            "initial_max_streams_bidi превышает 2^60",
        ));
    }
    if limits.initial_max_streams_uni > MAX_STREAMS_VALUE {
        return Err(FlowControlError::InvalidLimit(
            "initial_max_streams_uni превышает 2^60",
        ));
    }
    Ok(())
}
