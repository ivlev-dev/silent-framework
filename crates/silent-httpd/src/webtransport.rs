use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use silent_h3::{Field, Frame, FrameType, Settings};
use silent_http::StatusCode;
use silent_quic::varint;
use silent_webtransport::{
    application_error_to_http3, decode_datagram, decode_stream_preamble, encode_datagram,
    encode_stream_preamble, CapsuleDecoder, CapsuleOutcome, ControlCapsule, DataSendOutcome,
    FlowControl, FlowControlSettings, SessionId, StreamKind, StreamOpenOutcome,
    WebTransportRequest, MAX_CLOSE_MESSAGE, STREAM_SIGNAL_BIDI, STREAM_TYPE_UNI,
    WT_BUFFERED_STREAM_REJECTED, WT_FLOW_CONTROL_ERROR, WT_SESSION_GONE,
};

use crate::h3::{OutboundFrame, SessionError};

const DEFAULT_MAX_SESSIONS: usize = 16;
const DEFAULT_MAX_STREAMS_PER_SESSION: usize = 64;
const DEFAULT_MAX_DATAGRAM_SIZE: usize = 1200;
const DEFAULT_MAX_CAPSULE_SIZE: usize = 16 * 1024;
const DEFAULT_MAX_STREAM_BUFFER: usize = 64 * 1024;
const DEFAULT_MAX_QUEUED_DATAGRAMS: usize = 256;
const DEFAULT_MAX_BUFFERED_DATAGRAMS: usize = 64;
const DEFAULT_MAX_BUFFERED_STREAMS: usize = 16;
const DEFAULT_MAX_ASYNC_TASKS_PER_SESSION: usize = 64;
const DEFAULT_INITIAL_MAX_DATA: u64 = 1024 * 1024;
const DEFAULT_INITIAL_MAX_STREAMS_BIDI: u64 = 64;
const DEFAULT_INITIAL_MAX_STREAMS_UNI: u64 = 64;
const SESSION_GONE: u64 = 0x52e4a40fa8db;

type SharedFlow = Arc<Mutex<FlowControl>>;

fn lock_flow(flow: &SharedFlow) -> std::sync::MutexGuard<'_, FlowControl> {
    flow.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
pub(crate) const SERVER_STREAM_TOKEN: u64 = 1 << 63;

pub(crate) fn is_server_stream_token(stream_id: u64) -> bool {
    stream_id & SERVER_STREAM_TOKEN != 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebTransportPushError {
    SessionClosed,
    SessionDraining,
    DatagramTooLarge,
    DatagramQueueFull,
    RateLimited,
    StreamLimit,
    StreamBufferFull,
    StreamNotFound,
    StreamClosed,
    CapsuleTooLarge,
    CloseMessageTooLong,
    InvalidControl,
    FlowControlBlocked,
}

impl fmt::Display for WebTransportPushError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionClosed => formatter.write_str("WebTransport сессия закрыта"),
            Self::SessionDraining => formatter.write_str("WebTransport сессия в режиме drain"),
            Self::DatagramTooLarge => formatter.write_str("datagram слишком велик"),
            Self::DatagramQueueFull => formatter.write_str("очередь datagram переполнена"),
            Self::RateLimited => formatter.write_str("превышен лимит скорости WebTransport"),
            Self::StreamLimit => formatter.write_str("превышен лимит исходящих streams"),
            Self::StreamBufferFull => formatter.write_str("буфер stream переполнен"),
            Self::StreamNotFound => formatter.write_str("stream не найден"),
            Self::StreamClosed => formatter.write_str("stream уже закрыт"),
            Self::CapsuleTooLarge => formatter.write_str("capsule слишком велика"),
            Self::CloseMessageTooLong => formatter.write_str("close message слишком длинное"),
            Self::InvalidControl => formatter.write_str("некорректная control capsule"),
            Self::FlowControlBlocked => {
                formatter.write_str("заблокирован flow control WebTransport")
            }
        }
    }
}

impl std::error::Error for WebTransportPushError {}

#[derive(Clone)]
pub struct WebTransportSession {
    shared: Arc<SharedState>,
    id: SessionId,
}

impl fmt::Debug for WebTransportSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebTransportSession")
            .field("id", &self.id)
            .finish()
    }
}

impl WebTransportSession {
    pub fn session_id(&self) -> SessionId {
        self.id
    }

    pub fn send_datagram(&self, data: &[u8]) -> Result<(), WebTransportPushError> {
        self.shared.send_datagram(self.id, data)
    }

    pub fn open_uni_stream(&self) -> Result<u64, WebTransportPushError> {
        self.shared.open_uni_stream(self.id)
    }

    pub fn send_uni_stream(&self, data: &[u8]) -> Result<u64, WebTransportPushError> {
        self.shared.send_uni_stream(self.id, data)
    }

    pub fn write_stream(
        &self,
        stream_id: u64,
        data: &[u8],
        fin: bool,
    ) -> Result<(), WebTransportPushError> {
        self.shared.write_uni_stream(self.id, stream_id, data, fin)
    }

    pub fn send_bidi_stream(
        &self,
        stream_id: u64,
        data: &[u8],
        fin: bool,
    ) -> Result<(), WebTransportPushError> {
        self.shared.write_bidi_stream(self.id, stream_id, data, fin)
    }

    pub fn reset_stream(&self, stream_id: u64, code: u64) -> Result<(), WebTransportPushError> {
        self.shared.reset_stream(self.id, stream_id, code)
    }

    pub fn drain(&self) -> Result<(), WebTransportPushError> {
        self.shared.drain(self.id)
    }

    pub fn close_session(
        &self,
        error_code: u32,
        message: &str,
    ) -> Result<(), WebTransportPushError> {
        self.shared.close_session(self.id, error_code, message)
    }
}

pub trait WebTransportService: Send + Sync {
    fn on_stream(&self, session: SessionId, stream_id: u64, data: &[u8]) -> Option<Vec<u8>> {
        let _ = (session, stream_id);
        Some(data.to_vec())
    }

    fn on_datagram(&self, session: SessionId, data: &[u8]) -> Option<Vec<u8>> {
        let _ = (session, data);
        None
    }

    fn on_close(&self, session: SessionId) {
        let _ = session;
    }

    fn on_control(&self, session: SessionId, capsule: &ControlCapsule) {
        let _ = (session, capsule);
    }

    fn on_session(&self, session: WebTransportSession) {
        let _ = session;
    }

    fn on_stream_async(
        &self,
        session: WebTransportSession,
        stream_id: u64,
        data: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>> {
        Box::pin(async move {
            let _ = &session;
            self.on_stream(session.session_id(), stream_id, &data)
        })
    }

    fn on_datagram_async(
        &self,
        session: WebTransportSession,
        data: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>> {
        Box::pin(async move {
            let _ = &session;
            self.on_datagram(session.session_id(), &data)
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebTransportEcho;

impl WebTransportService for WebTransportEcho {
    fn on_datagram(&self, _session: SessionId, data: &[u8]) -> Option<Vec<u8>> {
        Some(data.to_vec())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OriginPolicy {
    #[default]
    Deny,
    Any,
    AllowList(Vec<String>),
}

impl OriginPolicy {
    pub fn allows(&self, origin: Option<&str>) -> bool {
        match self {
            Self::Deny => false,
            Self::Any => true,
            Self::AllowList(origins) => {
                origin.is_some_and(|value| origins.iter().any(|allowed| allowed == value))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebTransportLimits {
    pub max_sessions: usize,
    pub max_streams_per_session: usize,
    pub max_datagram_size: usize,
    pub max_capsule_size: usize,
    pub max_stream_buffer: usize,
    pub max_queued_datagrams: usize,
    pub max_buffered_datagrams: usize,
    pub max_buffered_streams: usize,
    pub datagram_overflow: DatagramOverflow,
    pub max_sessions_per_second: u32,
    pub max_streams_per_second: u32,
    pub max_datagrams_per_second: u32,
    pub max_async_tasks_per_session: usize,
    pub initial_max_data: u64,
    pub initial_max_streams_bidi: u64,
    pub initial_max_streams_uni: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DatagramOverflow {
    #[default]
    DropOldest,
    DropNewest,
}

impl Default for WebTransportLimits {
    fn default() -> Self {
        Self {
            max_sessions: DEFAULT_MAX_SESSIONS,
            max_streams_per_session: DEFAULT_MAX_STREAMS_PER_SESSION,
            max_datagram_size: DEFAULT_MAX_DATAGRAM_SIZE,
            max_capsule_size: DEFAULT_MAX_CAPSULE_SIZE,
            max_stream_buffer: DEFAULT_MAX_STREAM_BUFFER,
            max_queued_datagrams: DEFAULT_MAX_QUEUED_DATAGRAMS,
            max_buffered_datagrams: DEFAULT_MAX_BUFFERED_DATAGRAMS,
            max_buffered_streams: DEFAULT_MAX_BUFFERED_STREAMS,
            datagram_overflow: DatagramOverflow::DropOldest,
            max_sessions_per_second: 0,
            max_streams_per_second: 0,
            max_datagrams_per_second: 0,
            max_async_tasks_per_session: DEFAULT_MAX_ASYNC_TASKS_PER_SESSION,
            initial_max_data: DEFAULT_INITIAL_MAX_DATA,
            initial_max_streams_bidi: DEFAULT_INITIAL_MAX_STREAMS_BIDI,
            initial_max_streams_uni: DEFAULT_INITIAL_MAX_STREAMS_UNI,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebTransportConfig {
    pub origins: OriginPolicy,
    pub protocols: Vec<String>,
    pub limits: WebTransportLimits,
}

impl WebTransportConfig {
    pub fn any_origin() -> Self {
        Self {
            origins: OriginPolicy::Any,
            ..Self::default()
        }
    }

    pub fn allow_origins(origins: impl IntoIterator<Item = String>) -> Self {
        Self {
            origins: OriginPolicy::AllowList(origins.into_iter().collect()),
            ..Self::default()
        }
    }

    pub fn protocols(mut self, protocols: impl IntoIterator<Item = String>) -> Self {
        self.protocols = protocols.into_iter().collect();
        self
    }

    pub fn limits(mut self, limits: WebTransportLimits) -> Self {
        self.limits = limits;
        self
    }
}

#[derive(Clone)]
pub(crate) struct WebTransportSetup {
    pub handler: Arc<dyn WebTransportService>,
    pub config: WebTransportConfig,
}

impl fmt::Debug for WebTransportSetup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebTransportSetup")
            .field("config", &self.config)
            .field("handler", &"<dyn WebTransportService>")
            .finish()
    }
}

pub(crate) enum ConnectDecision {
    Accepted(Vec<Field>),
    Rejected(StatusCode),
}

pub(crate) enum Route {
    Http(Option<Vec<u8>>),
    Pending,
    Handled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamReset {
    pub stream_id: u64,
    pub code: u64,
}

struct WtSession {
    id: SessionId,
    capsules: CapsuleDecoder,
    streams: BTreeSet<u64>,
    draining: bool,
    stream_bucket: TokenBucket,
    datagram_bucket: TokenBucket,
    flow: SharedFlow,
}

struct PendingStream {
    session: SessionId,
    kind: StreamKind,
    data: Vec<u8>,
    end_stream: bool,
}

struct TokenBucket {
    tokens: u32,
    last: Instant,
}

impl TokenBucket {
    fn new(capacity: u32) -> Self {
        Self {
            tokens: capacity,
            last: Instant::now(),
        }
    }

    fn allow(&mut self, rate: u32) -> bool {
        if rate == 0 {
            return true;
        }
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        let refill = (elapsed * f64::from(rate)).floor();
        if refill >= 1.0 {
            let refill = u32::try_from(refill as u64).unwrap_or(u32::MAX);
            self.tokens = self.tokens.saturating_add(refill).min(rate);
            self.last = now;
        }
        if self.tokens == 0 {
            return false;
        }
        self.tokens -= 1;
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushState {
    Active,
    Draining,
    Closed,
}

struct PushStream {
    buffered: usize,
    fin_sent: bool,
}

struct PushSession {
    state: PushState,
    queued_datagrams: usize,
    uni_streams: BTreeMap<u64, PushStream>,
    bidi_streams: BTreeSet<u64>,
    bidi_buffered: BTreeMap<u64, usize>,
    stream_bucket: TokenBucket,
    datagram_bucket: TokenBucket,
    flow: SharedFlow,
}

impl PushSession {
    fn new(limits: &WebTransportLimits, flow: SharedFlow) -> Self {
        Self {
            state: PushState::Active,
            queued_datagrams: 0,
            uni_streams: BTreeMap::new(),
            bidi_streams: BTreeSet::new(),
            bidi_buffered: BTreeMap::new(),
            stream_bucket: TokenBucket::new(limits.max_streams_per_second),
            datagram_bucket: TokenBucket::new(limits.max_datagrams_per_second),
            flow,
        }
    }
}

enum PushCommand {
    Datagram {
        session: SessionId,
        encoded: Vec<u8>,
    },
    OpenUni {
        session: SessionId,
        token: u64,
    },
    WriteUni {
        session: SessionId,
        stream_id: u64,
        data: Vec<u8>,
        fin: bool,
    },
    WriteBidi {
        session: SessionId,
        stream_id: u64,
        data: Vec<u8>,
        fin: bool,
    },
    Reset {
        session: SessionId,
        stream_id: u64,
        code: u64,
    },
    Drain {
        session: SessionId,
        capsule: Vec<u8>,
    },
    Close {
        session: SessionId,
        capsule: Vec<u8>,
    },
    Control {
        session: SessionId,
        capsule: Vec<u8>,
    },
}

struct SharedInner {
    limits: WebTransportLimits,
    sessions: BTreeMap<u64, PushSession>,
    commands: VecDeque<PushCommand>,
    next_token: u64,
    dropped_datagrams: u64,
}

struct SharedState {
    inner: Mutex<SharedInner>,
}

impl SharedState {
    fn new(limits: WebTransportLimits) -> Self {
        Self {
            inner: Mutex::new(SharedInner {
                limits,
                sessions: BTreeMap::new(),
                commands: VecDeque::new(),
                next_token: SERVER_STREAM_TOKEN | 1,
                dropped_datagrams: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SharedInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn register(&self, id: SessionId, flow: SharedFlow) {
        let mut guard = self.lock();
        let session = PushSession::new(&guard.limits, flow);
        guard.sessions.insert(id.0, session);
    }

    fn close_session_internal(&self, id: SessionId) {
        self.lock().sessions.remove(&id.0);
    }

    fn close_all(&self) {
        self.lock().sessions.clear();
        self.lock().commands.clear();
    }

    #[cfg(test)]
    fn dropped(&self) -> u64 {
        self.lock().dropped_datagrams
    }

    fn has_commands(&self) -> bool {
        !self.lock().commands.is_empty()
    }

    fn register_bidi(&self, id: SessionId, stream_id: u64) {
        if let Some(session) = self.lock().sessions.get_mut(&id.0) {
            session.bidi_streams.insert(stream_id);
            session.bidi_buffered.entry(stream_id).or_insert(0);
        }
    }

    fn unregister_bidi(&self, id: SessionId, stream_id: u64) {
        if let Some(session) = self.lock().sessions.get_mut(&id.0) {
            session.bidi_streams.remove(&stream_id);
            session.bidi_buffered.remove(&stream_id);
        }
    }

    fn ensure_active(session: &mut PushSession) -> Result<&mut PushSession, WebTransportPushError> {
        match session.state {
            PushState::Active => Ok(session),
            PushState::Draining => Err(WebTransportPushError::SessionDraining),
            PushState::Closed => Err(WebTransportPushError::SessionClosed),
        }
    }

    fn send_datagram(&self, id: SessionId, data: &[u8]) -> Result<(), WebTransportPushError> {
        let mut guard = self.lock();
        let limits = guard.limits.clone();
        if data.len() > limits.max_datagram_size {
            return Err(WebTransportPushError::DatagramTooLarge);
        }
        let rate_limited = {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            let session = Self::ensure_active(session)?;
            limits.max_datagrams_per_second > 0
                && !session
                    .datagram_bucket
                    .allow(limits.max_datagrams_per_second)
        };
        if rate_limited {
            guard.dropped_datagrams = guard.dropped_datagrams.saturating_add(1);
            return Err(WebTransportPushError::RateLimited);
        }
        let mut encoded = Vec::with_capacity(data.len() + 8);
        encode_datagram(id, data, &mut encoded)
            .map_err(|_| WebTransportPushError::DatagramTooLarge)?;
        let queue_limit = limits.max_queued_datagrams.max(1);
        let queued = guard
            .sessions
            .get(&id.0)
            .map_or(0, |session| session.queued_datagrams);
        if queued >= queue_limit {
            guard.dropped_datagrams = guard.dropped_datagrams.saturating_add(1);
            match limits.datagram_overflow {
                DatagramOverflow::DropOldest => {
                    if let Some(position) = guard.commands.iter().position(|command| {
                        matches!(command, PushCommand::Datagram { session, .. } if *session == id)
                    }) {
                        guard.commands.remove(position);
                    } else {
                        return Err(WebTransportPushError::DatagramQueueFull);
                    }
                }
                DatagramOverflow::DropNewest => {
                    return Err(WebTransportPushError::DatagramQueueFull);
                }
            }
        } else if let Some(session) = guard.sessions.get_mut(&id.0) {
            session.queued_datagrams = session.queued_datagrams.saturating_add(1);
        }
        guard.commands.push_back(PushCommand::Datagram {
            session: id,
            encoded,
        });
        Ok(())
    }

    fn queue_control(
        limits: &WebTransportLimits,
        commands: &mut VecDeque<PushCommand>,
        session: SessionId,
        capsule: &ControlCapsule,
    ) -> Result<(), WebTransportPushError> {
        let bytes = Self::encode_control(limits, capsule)?;
        commands.push_back(PushCommand::Control {
            session,
            capsule: bytes,
        });
        Ok(())
    }

    fn open_uni_stream(&self, id: SessionId) -> Result<u64, WebTransportPushError> {
        let mut guard = self.lock();
        let limits = guard.limits.clone();
        let flow = {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            let session = Self::ensure_active(session)?;
            if limits.max_streams_per_second > 0
                && !session.stream_bucket.allow(limits.max_streams_per_second)
            {
                return Err(WebTransportPushError::RateLimited);
            }
            if session.uni_streams.len() >= limits.max_streams_per_session {
                return Err(WebTransportPushError::StreamLimit);
            }
            Arc::clone(&session.flow)
        };
        let token = guard.next_token;
        let outcome = lock_flow(&flow)
            .open_stream(StreamKind::Unidirectional, token)
            .map_err(|_| WebTransportPushError::FlowControlBlocked)?;
        match outcome {
            StreamOpenOutcome::Opened => {}
            StreamOpenOutcome::Blocked { capsule } => {
                let _ = Self::queue_control(&limits, &mut guard.commands, id, &capsule);
                return Err(WebTransportPushError::FlowControlBlocked);
            }
        }
        guard.next_token = guard
            .next_token
            .checked_add(1)
            .filter(|next| is_server_stream_token(*next))
            .unwrap_or(SERVER_STREAM_TOKEN | 1);
        if let Some(session) = guard.sessions.get_mut(&id.0) {
            session.uni_streams.insert(
                token,
                PushStream {
                    buffered: 0,
                    fin_sent: false,
                },
            );
        }
        guard
            .commands
            .push_back(PushCommand::OpenUni { session: id, token });
        Ok(token)
    }

    fn send_uni_stream(&self, id: SessionId, data: &[u8]) -> Result<u64, WebTransportPushError> {
        let limit = self.lock().limits.max_stream_buffer;
        if data.len() > limit {
            return Err(WebTransportPushError::StreamBufferFull);
        }
        let token = self.open_uni_stream(id)?;
        self.write_uni_stream(id, token, data, true)?;
        Ok(token)
    }

    fn write_uni_stream(
        &self,
        id: SessionId,
        stream_id: u64,
        data: &[u8],
        fin: bool,
    ) -> Result<(), WebTransportPushError> {
        if !is_server_stream_token(stream_id) {
            return Err(WebTransportPushError::StreamNotFound);
        }
        let mut guard = self.lock();
        let limits = guard.limits.clone();
        let flow = {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            let session = Self::ensure_active(session)?;
            let stream = session
                .uni_streams
                .get_mut(&stream_id)
                .ok_or(WebTransportPushError::StreamNotFound)?;
            if stream.fin_sent {
                return Err(WebTransportPushError::StreamClosed);
            }
            if data.len() > limits.max_stream_buffer
                || stream.buffered.saturating_add(data.len()) > limits.max_stream_buffer
            {
                return Err(WebTransportPushError::StreamBufferFull);
            }
            Arc::clone(&session.flow)
        };
        let outcome = lock_flow(&flow)
            .send_data(data.len() as u64)
            .map_err(|_| WebTransportPushError::FlowControlBlocked)?;
        match outcome {
            DataSendOutcome::Blocked { capsule, .. } => {
                let _ = Self::queue_control(&limits, &mut guard.commands, id, &capsule);
                return Err(WebTransportPushError::FlowControlBlocked);
            }
            DataSendOutcome::Granted(_) => {
                if fin {
                    let _ = lock_flow(&flow).close_stream(StreamKind::Unidirectional, stream_id);
                }
            }
        }
        {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            let stream = session
                .uni_streams
                .get_mut(&stream_id)
                .ok_or(WebTransportPushError::StreamNotFound)?;
            stream.buffered = stream.buffered.saturating_add(data.len());
            stream.fin_sent = fin;
        }
        guard.commands.push_back(PushCommand::WriteUni {
            session: id,
            stream_id,
            data: data.to_vec(),
            fin,
        });
        Ok(())
    }

    fn write_bidi_stream(
        &self,
        id: SessionId,
        stream_id: u64,
        data: &[u8],
        fin: bool,
    ) -> Result<(), WebTransportPushError> {
        let mut guard = self.lock();
        let limits = guard.limits.clone();
        let flow = {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            let session = Self::ensure_active(session)?;
            if !session.bidi_streams.contains(&stream_id) {
                return Err(WebTransportPushError::StreamNotFound);
            }
            let buffered = session.bidi_buffered.get(&stream_id).copied().unwrap_or(0);
            if data.len() > limits.max_stream_buffer
                || buffered.saturating_add(data.len()) > limits.max_stream_buffer
            {
                return Err(WebTransportPushError::StreamBufferFull);
            }
            Arc::clone(&session.flow)
        };
        let outcome = lock_flow(&flow)
            .send_data(data.len() as u64)
            .map_err(|_| WebTransportPushError::FlowControlBlocked)?;
        if let DataSendOutcome::Blocked { capsule, .. } = outcome {
            let _ = Self::queue_control(&limits, &mut guard.commands, id, &capsule);
            return Err(WebTransportPushError::FlowControlBlocked);
        }
        {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            let buffered = session.bidi_buffered.get(&stream_id).copied().unwrap_or(0);
            session
                .bidi_buffered
                .insert(stream_id, buffered.saturating_add(data.len()));
        }
        guard.commands.push_back(PushCommand::WriteBidi {
            session: id,
            stream_id,
            data: data.to_vec(),
            fin,
        });
        Ok(())
    }

    fn reset_stream(
        &self,
        id: SessionId,
        stream_id: u64,
        code: u64,
    ) -> Result<(), WebTransportPushError> {
        let mut guard = self.lock();
        {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            let session = Self::ensure_active(session)?;
            if is_server_stream_token(stream_id) {
                let existed = session.uni_streams.remove(&stream_id).is_some();
                if !existed && !session.bidi_streams.contains(&stream_id) {
                    return Err(WebTransportPushError::StreamNotFound);
                }
                if existed {
                    let flow = Arc::clone(&session.flow);
                    let _ = lock_flow(&flow).close_stream(StreamKind::Unidirectional, stream_id);
                }
            } else {
                if !session.bidi_streams.remove(&stream_id) {
                    return Err(WebTransportPushError::StreamNotFound);
                }
                session.bidi_buffered.remove(&stream_id);
            }
        }
        guard.commands.push_back(PushCommand::Reset {
            session: id,
            stream_id,
            code,
        });
        Ok(())
    }

    fn encode_control(
        limits: &WebTransportLimits,
        capsule: &ControlCapsule,
    ) -> Result<Vec<u8>, WebTransportPushError> {
        let mut bytes = Vec::new();
        capsule
            .encode(&mut bytes)
            .map_err(|_| WebTransportPushError::InvalidControl)?;
        if bytes.len() > limits.max_capsule_size {
            return Err(WebTransportPushError::CapsuleTooLarge);
        }
        Ok(bytes)
    }

    fn drain(&self, id: SessionId) -> Result<(), WebTransportPushError> {
        let mut guard = self.lock();
        let limits = guard.limits.clone();
        let capsule_bytes = Self::encode_control(&limits, &ControlCapsule::DrainSession)?;
        {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            let session = Self::ensure_active(session)?;
            session.state = PushState::Draining;
        }
        guard.commands.push_back(PushCommand::Drain {
            session: id,
            capsule: capsule_bytes,
        });
        Ok(())
    }

    fn close_session(
        &self,
        id: SessionId,
        error_code: u32,
        message: &str,
    ) -> Result<(), WebTransportPushError> {
        if message.len() > MAX_CLOSE_MESSAGE {
            return Err(WebTransportPushError::CloseMessageTooLong);
        }
        let mut guard = self.lock();
        let limits = guard.limits.clone();
        let capsule = ControlCapsule::CloseSession {
            error_code,
            message: message.to_string(),
        };
        let capsule_bytes = Self::encode_control(&limits, &capsule)?;
        {
            let session = guard
                .sessions
                .get_mut(&id.0)
                .ok_or(WebTransportPushError::SessionClosed)?;
            match session.state {
                PushState::Active | PushState::Draining => {}
                PushState::Closed => return Err(WebTransportPushError::SessionClosed),
            }
            session.state = PushState::Closed;
        }
        guard.commands.push_back(PushCommand::Close {
            session: id,
            capsule: capsule_bytes,
        });
        Ok(())
    }

    fn take_commands(&self) -> Vec<PushCommand> {
        let mut guard = self.lock();
        let commands: Vec<PushCommand> = guard.commands.drain(..).collect();
        for command in &commands {
            match command {
                PushCommand::Datagram { session, .. } => {
                    if let Some(entry) = guard.sessions.get_mut(&session.0) {
                        entry.queued_datagrams = entry.queued_datagrams.saturating_sub(1);
                    }
                }
                PushCommand::WriteUni {
                    session,
                    stream_id,
                    data,
                    fin,
                } => {
                    if let Some(entry) = guard.sessions.get_mut(&session.0) {
                        if let Some(stream) = entry.uni_streams.get_mut(stream_id) {
                            stream.buffered = stream.buffered.saturating_sub(data.len());
                        }
                        if *fin {
                            entry.uni_streams.remove(stream_id);
                        }
                    }
                }
                PushCommand::WriteBidi {
                    session,
                    stream_id,
                    data,
                    fin,
                } => {
                    if let Some(entry) = guard.sessions.get_mut(&session.0) {
                        let buffered = entry.bidi_buffered.get(stream_id).copied().unwrap_or(0);
                        let remaining = buffered.saturating_sub(data.len());
                        if *fin {
                            entry.bidi_buffered.remove(stream_id);
                        } else {
                            entry.bidi_buffered.insert(*stream_id, remaining);
                        }
                    }
                }
                PushCommand::Reset {
                    session, stream_id, ..
                } => {
                    if let Some(entry) = guard.sessions.get_mut(&session.0) {
                        entry.uni_streams.remove(stream_id);
                        entry.bidi_buffered.remove(stream_id);
                    }
                }
                PushCommand::OpenUni { .. }
                | PushCommand::Drain { .. }
                | PushCommand::Close { .. }
                | PushCommand::Control { .. } => {}
            }
        }
        commands
    }
}

enum AsyncOutcome {
    Stream {
        session: SessionId,
        stream_id: u64,
        kind: StreamKind,
        end_stream: bool,
        reply: Option<Vec<u8>>,
    },
    Datagram {
        session: SessionId,
        reply: Option<Vec<u8>>,
    },
}

struct AsyncTask {
    session: SessionId,
    stream_id: Option<u64>,
    future: Pin<Box<dyn Future<Output = AsyncOutcome>>>,
}

struct WtStream {
    session: SessionId,
    kind: StreamKind,
}

pub(crate) struct WebTransportSessions {
    setup: WebTransportSetup,
    shared: Arc<SharedState>,
    local_flow: FlowControlSettings,
    peer_flow: FlowControlSettings,
    sessions: BTreeMap<u64, WtSession>,
    quarters: BTreeMap<u64, u64>,
    streams: BTreeMap<u64, WtStream>,
    http_streams: BTreeSet<u64>,
    pending: BTreeMap<u64, Vec<u8>>,
    pending_streams: BTreeMap<u64, PendingStream>,
    pending_datagrams: VecDeque<Vec<u8>>,
    outbound: VecDeque<OutboundFrame>,
    datagrams: VecDeque<Vec<u8>>,
    resets: VecDeque<StreamReset>,
    tasks: Vec<AsyncTask>,
    session_bucket: TokenBucket,
    dropped_datagrams: u64,
    rejected_streams: u64,
    rate_limited_sessions: u64,
}

impl Drop for WebTransportSessions {
    fn drop(&mut self) {
        self.shared.close_all();
    }
}

impl WebTransportSessions {
    pub(crate) fn new(setup: WebTransportSetup) -> Self {
        let session_capacity = setup.config.limits.max_sessions_per_second;
        let local_flow = FlowControlSettings::new(
            setup.config.limits.initial_max_data,
            setup.config.limits.initial_max_streams_bidi,
            setup.config.limits.initial_max_streams_uni,
        );
        let shared = Arc::new(SharedState::new(setup.config.limits.clone()));
        Self {
            setup,
            shared,
            local_flow,
            peer_flow: FlowControlSettings::default(),
            sessions: BTreeMap::new(),
            quarters: BTreeMap::new(),
            streams: BTreeMap::new(),
            http_streams: BTreeSet::new(),
            pending: BTreeMap::new(),
            pending_streams: BTreeMap::new(),
            pending_datagrams: VecDeque::new(),
            outbound: VecDeque::new(),
            datagrams: VecDeque::new(),
            resets: VecDeque::new(),
            tasks: Vec::new(),
            session_bucket: TokenBucket::new(session_capacity),
            dropped_datagrams: 0,
            rejected_streams: 0,
            rate_limited_sessions: 0,
        }
    }

    pub(crate) fn local_flow_settings(&self) -> FlowControlSettings {
        self.local_flow
    }

    pub(crate) fn set_peer_settings(&mut self, settings: &Settings) {
        self.peer_flow = FlowControlSettings::from_h3_settings(settings);
    }

    pub(crate) fn start_session(
        &mut self,
        stream_id: u64,
        request: &WebTransportRequest,
    ) -> ConnectDecision {
        let limits = self.setup.config.limits.clone();
        if !self.setup.config.origins.allows(request.origin.as_deref()) {
            return ConnectDecision::Rejected(StatusCode::FORBIDDEN);
        }
        if self.sessions.len() >= limits.max_sessions {
            return ConnectDecision::Rejected(StatusCode::TOO_MANY_REQUESTS);
        }
        if limits.max_sessions_per_second > 0
            && !self.session_bucket.allow(limits.max_sessions_per_second)
        {
            self.rate_limited_sessions += 1;
            return ConnectDecision::Rejected(StatusCode::TOO_MANY_REQUESTS);
        }
        let protocol = if self.setup.config.protocols.is_empty() {
            None
        } else {
            match self.setup.config.protocols.iter().find(|candidate| {
                request
                    .available_protocols
                    .iter()
                    .any(|offered| offered == *candidate)
            }) {
                Some(protocol) => Some(protocol.clone()),
                None => return ConnectDecision::Rejected(StatusCode::BAD_REQUEST),
            }
        };
        let flow = match FlowControl::new(self.local_flow, self.peer_flow) {
            Ok(flow) => Arc::new(Mutex::new(flow)),
            Err(_) => return ConnectDecision::Rejected(StatusCode::BAD_REQUEST),
        };
        let id = SessionId(stream_id);
        self.sessions.insert(
            stream_id,
            WtSession {
                id,
                capsules: CapsuleDecoder::new(limits.max_capsule_size),
                streams: BTreeSet::new(),
                draining: false,
                stream_bucket: TokenBucket::new(limits.max_streams_per_second),
                datagram_bucket: TokenBucket::new(limits.max_datagrams_per_second),
                flow: Arc::clone(&flow),
            },
        );
        self.quarters.insert(id.datagram_quarter_id(), stream_id);
        self.shared.register(id, flow);
        let handle = self.session_handle(id);
        self.setup.handler.on_session(handle);
        self.attach_pending(stream_id, id);
        ConnectDecision::Accepted(request.response(protocol.as_deref()))
    }

    fn attach_pending(&mut self, stream_id: u64, id: SessionId) {
        let pending: Vec<u64> = self
            .pending_streams
            .iter()
            .filter(|(_, stream)| stream.session == id)
            .map(|(stream, _)| *stream)
            .collect();
        for pending_id in pending {
            let Some(stream) = self.pending_streams.remove(&pending_id) else {
                continue;
            };
            let limit = self.setup.config.limits.max_streams_per_session;
            let count = self
                .streams
                .values()
                .filter(|existing| existing.session == id)
                .count();
            if count >= limit {
                self.rejected_streams += 1;
                self.reset_stream(pending_id, WT_BUFFERED_STREAM_REJECTED);
                continue;
            }
            if !self.open_incoming_stream(id, stream.kind, pending_id) {
                break;
            }
            self.streams.insert(
                pending_id,
                WtStream {
                    session: id,
                    kind: stream.kind,
                },
            );
            if stream.kind == StreamKind::Bidirectional {
                self.shared.register_bidi(id, pending_id);
            }
            if let Some(entry) = self.sessions.get_mut(&stream_id) {
                entry.streams.insert(pending_id);
            }
            let _ =
                self.feed_wt_stream(pending_id, id, stream.kind, &stream.data, stream.end_stream);
        }
        let datagrams = std::mem::take(&mut self.pending_datagrams);
        for data in datagrams {
            if self.quarters.contains_key(&(id.datagram_quarter_id())) {
                let _ = self.feed_datagram(&data);
            } else {
                self.pending_datagrams.push_back(data);
            }
        }
    }

    pub(crate) fn feed_stream(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
        early: bool,
    ) -> Result<Route, SessionError> {
        if let Some(stream) = self.pending_streams.get_mut(&stream_id) {
            let limit = self.setup.config.limits.max_stream_buffer;
            stream.data.extend_from_slice(data);
            if stream.data.len() > limit {
                self.pending_streams.remove(&stream_id);
                self.rejected_streams += 1;
                self.reset_stream(stream_id, WT_BUFFERED_STREAM_REJECTED);
                return Ok(Route::Handled);
            }
            stream.end_stream |= end_stream;
            return Ok(Route::Handled);
        }
        if let Some(stream) = self.streams.get(&stream_id) {
            let session = stream.session;
            let kind = stream.kind;
            self.feed_wt_stream(stream_id, session, kind, data, end_stream)?;
            return Ok(Route::Handled);
        }
        if self.sessions.contains_key(&stream_id) {
            self.feed_connect(stream_id, data, end_stream)?;
            return Ok(Route::Handled);
        }
        if self.http_streams.contains(&stream_id) {
            return Ok(Route::Http(None));
        }
        if !is_client_bidi(stream_id) && !is_client_uni(stream_id) {
            return Ok(Route::Http(None));
        }
        self.classify(stream_id, data, end_stream, early)
    }

    fn classify(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
        early: bool,
    ) -> Result<Route, SessionError> {
        let mut buffer = self.pending.remove(&stream_id).unwrap_or_default();
        buffer.extend_from_slice(data);
        if u64::try_from(buffer.len()).unwrap_or(u64::MAX)
            > u64::try_from(self.setup.config.limits.max_stream_buffer).unwrap_or(u64::MAX)
        {
            self.reset_stream(stream_id, WT_BUFFERED_STREAM_REJECTED);
            return Ok(Route::Handled);
        }
        let value = match varint::decode(&buffer) {
            Ok((value, _)) => value,
            Err(silent_quic::Error::UnexpectedEnd) => {
                if end_stream {
                    self.http_streams.insert(stream_id);
                    return Ok(Route::Http(Some(buffer)));
                }
                self.pending.insert(stream_id, buffer);
                return Ok(Route::Pending);
            }
            Err(_) => {
                self.http_streams.insert(stream_id);
                return Ok(Route::Http(Some(buffer)));
            }
        };
        let candidate = (is_client_bidi(stream_id) && value == STREAM_SIGNAL_BIDI)
            || (is_client_uni(stream_id) && value == STREAM_TYPE_UNI);
        if !candidate {
            self.http_streams.insert(stream_id);
            return Ok(Route::Http(Some(buffer)));
        }
        let (kind, session, consumed) = match decode_stream_preamble(&buffer) {
            Ok(result) => result,
            Err(silent_webtransport::SessionError::Incomplete) if !end_stream => {
                self.pending.insert(stream_id, buffer);
                return Ok(Route::Pending);
            }
            Err(_) => {
                self.reset_stream(stream_id, SESSION_GONE);
                return Ok(Route::Handled);
            }
        };
        if early {
            self.rejected_streams += 1;
            self.reset_stream(stream_id, WT_BUFFERED_STREAM_REJECTED);
            return Ok(Route::Handled);
        }
        let Some(entry) = self.sessions.get(&session.0) else {
            self.buffer_pending_stream(
                stream_id,
                session,
                kind,
                buffer[consumed..].to_vec(),
                end_stream,
            );
            return Ok(Route::Handled);
        };
        if entry.draining {
            self.reset_stream(stream_id, SESSION_GONE);
            return Ok(Route::Handled);
        }
        let rate = self.setup.config.limits.max_streams_per_second;
        if rate > 0 {
            let limited = match self.sessions.get_mut(&session.0) {
                Some(entry) => !entry.stream_bucket.allow(rate),
                None => false,
            };
            if limited {
                self.rejected_streams += 1;
                self.reset_stream(stream_id, WT_BUFFERED_STREAM_REJECTED);
                return Ok(Route::Handled);
            }
        }
        let limit = self.setup.config.limits.max_streams_per_session;
        let count = self
            .streams
            .values()
            .filter(|stream| stream.session == session)
            .count();
        if count >= limit {
            self.reset_stream(stream_id, SESSION_GONE);
            return Ok(Route::Handled);
        }
        if !self.open_incoming_stream(session, kind, stream_id) {
            return Ok(Route::Handled);
        }
        self.streams.insert(stream_id, WtStream { session, kind });
        if kind == StreamKind::Bidirectional {
            self.shared.register_bidi(session, stream_id);
        }
        if let Some(entry) = self.sessions.get_mut(&session.0) {
            entry.streams.insert(stream_id);
        }
        self.feed_wt_stream(stream_id, session, kind, &buffer[consumed..], end_stream)?;
        Ok(Route::Handled)
    }

    fn buffer_pending_stream(
        &mut self,
        stream_id: u64,
        session: SessionId,
        kind: StreamKind,
        data: Vec<u8>,
        end_stream: bool,
    ) {
        let limit = self.setup.config.limits.max_buffered_streams;
        if self.pending_streams.len() >= limit {
            if let Some((oldest, _)) = self.pending_streams.pop_first() {
                self.rejected_streams += 1;
                self.reset_stream(oldest, WT_BUFFERED_STREAM_REJECTED);
            }
        }
        self.pending_streams.insert(
            stream_id,
            PendingStream {
                session,
                kind,
                data,
                end_stream,
            },
        );
    }

    fn open_incoming_stream(
        &mut self,
        session: SessionId,
        kind: StreamKind,
        stream_id: u64,
    ) -> bool {
        let outcome = self
            .sessions
            .get_mut(&session.0)
            .map(|entry| lock_flow(&entry.flow).stream_opened_by_peer(kind, stream_id));
        match outcome {
            Some(Ok(())) => true,
            Some(Err(_)) => {
                self.close_session_flow_error(session.0);
                false
            }
            None => false,
        }
    }

    fn consume_incoming_data(&mut self, session: SessionId, len: u64) -> bool {
        let outcome = self
            .sessions
            .get_mut(&session.0)
            .map(|entry| lock_flow(&entry.flow).consume_data(len));
        match outcome {
            Some(Ok(capsule)) => {
                if let Some(capsule) = capsule {
                    self.enqueue_control_capsule(session, &capsule);
                }
                true
            }
            Some(Err(_)) => {
                self.close_session_flow_error(session.0);
                false
            }
            None => false,
        }
    }

    fn close_incoming_stream(&mut self, session: SessionId, kind: StreamKind, stream_id: u64) {
        let outcome = self
            .sessions
            .get_mut(&session.0)
            .map(|entry| lock_flow(&entry.flow).stream_closed(kind, stream_id));
        if let Some(Ok(Some(capsule))) = outcome {
            self.enqueue_control_capsule(session, &capsule);
        }
    }

    fn feed_wt_stream(
        &mut self,
        stream_id: u64,
        session: SessionId,
        kind: StreamKind,
        data: &[u8],
        end_stream: bool,
    ) -> Result<(), SessionError> {
        if !self.consume_incoming_data(session, data.len() as u64) {
            return Ok(());
        }
        if !data.is_empty() {
            self.spawn_stream_handler(session, stream_id, kind, data.to_vec(), end_stream);
        }
        if end_stream && self.streams.remove(&stream_id).is_some() {
            if let Some(entry) = self.sessions.get_mut(&session.0) {
                entry.streams.remove(&stream_id);
            }
            self.close_incoming_stream(session, kind, stream_id);
            self.maybe_unregister_bidi(session, stream_id);
        }
        Ok(())
    }

    fn session_handle(&self, id: SessionId) -> WebTransportSession {
        WebTransportSession {
            shared: Arc::clone(&self.shared),
            id,
        }
    }

    fn can_spawn_task(&self, session: SessionId) -> bool {
        let limit = self.setup.config.limits.max_async_tasks_per_session;
        let count = self
            .tasks
            .iter()
            .filter(|task| task.session == session)
            .count();
        count < limit
    }

    fn spawn_stream_handler(
        &mut self,
        session: SessionId,
        stream_id: u64,
        kind: StreamKind,
        data: Vec<u8>,
        end_stream: bool,
    ) {
        if !self.can_spawn_task(session) {
            return;
        }
        let handler = Arc::clone(&self.setup.handler);
        let handle = self.session_handle(session);
        let future = async move {
            let reply = handler.on_stream_async(handle, stream_id, data).await;
            AsyncOutcome::Stream {
                session,
                stream_id,
                kind,
                end_stream,
                reply,
            }
        };
        self.tasks.push(AsyncTask {
            session,
            stream_id: Some(stream_id),
            future: Box::pin(future),
        });
        self.pump();
    }

    fn spawn_datagram_handler(&mut self, session: SessionId, data: Vec<u8>) {
        if !self.can_spawn_task(session) {
            return;
        }
        let handler = Arc::clone(&self.setup.handler);
        let handle = self.session_handle(session);
        let future = async move {
            let reply = handler.on_datagram_async(handle, data).await;
            AsyncOutcome::Datagram { session, reply }
        };
        self.tasks.push(AsyncTask {
            session,
            stream_id: None,
            future: Box::pin(future),
        });
        self.pump();
    }

    fn pump(&mut self) {
        self.poll_tasks();
        self.drain_commands();
    }

    fn poll_tasks(&mut self) {
        let mut index = 0usize;
        while index < self.tasks.len() {
            let waker = Waker::noop();
            let mut context = Context::from_waker(waker);
            let ready = {
                let task = &mut self.tasks[index];
                task.future.as_mut().poll(&mut context)
            };
            match ready {
                Poll::Ready(outcome) => {
                    let task = self.tasks.swap_remove(index);
                    let _ = task.session;
                    self.drain_commands();
                    self.apply_outcome(outcome);
                }
                Poll::Pending => {
                    index += 1;
                }
            }
        }
    }

    fn apply_outcome(&mut self, outcome: AsyncOutcome) {
        match outcome {
            AsyncOutcome::Stream {
                session,
                stream_id,
                kind,
                end_stream,
                reply,
            } => {
                if let Some(reply) = reply {
                    if kind == StreamKind::Bidirectional && self.sessions.contains_key(&session.0) {
                        let outcome = self
                            .sessions
                            .get(&session.0)
                            .map(|entry| lock_flow(&entry.flow).send_data(reply.len() as u64));
                        let allowed = match outcome {
                            Some(Ok(DataSendOutcome::Granted(_))) => true,
                            Some(Ok(DataSendOutcome::Blocked { capsule, .. })) => {
                                self.enqueue_control_capsule(session, &capsule);
                                false
                            }
                            _ => false,
                        };
                        if allowed {
                            self.outbound.push_back(OutboundFrame {
                                stream_id,
                                data: reply,
                                fin: end_stream,
                            });
                        }
                    }
                }
                self.maybe_unregister_bidi(session, stream_id);
            }
            AsyncOutcome::Datagram { session, reply } => {
                let Some(reply) = reply else {
                    return;
                };
                if !self.sessions.contains_key(&session.0) {
                    return;
                }
                if reply.len() > self.setup.config.limits.max_datagram_size {
                    return;
                }
                let mut encoded = Vec::with_capacity(reply.len() + 8);
                if encode_datagram(session, &reply, &mut encoded).is_ok() {
                    self.push_datagram(encoded);
                }
            }
        }
    }

    fn maybe_unregister_bidi(&mut self, session: SessionId, stream_id: u64) {
        if self.streams.contains_key(&stream_id) {
            return;
        }
        let pending = self
            .tasks
            .iter()
            .any(|task| task.session == session && task.stream_id == Some(stream_id));
        if !pending {
            self.shared.unregister_bidi(session, stream_id);
        }
    }

    fn drain_commands(&mut self) {
        let commands = self.shared.take_commands();
        for command in commands {
            match command {
                PushCommand::Datagram { session, encoded } => {
                    if self.sessions.contains_key(&session.0) {
                        self.push_datagram(encoded);
                    }
                }
                PushCommand::OpenUni { session, token } => {
                    if !self.sessions.contains_key(&session.0) {
                        continue;
                    }
                    let mut preamble = Vec::new();
                    if encode_stream_preamble(StreamKind::Unidirectional, session, &mut preamble)
                        .is_ok()
                    {
                        self.outbound.push_back(OutboundFrame {
                            stream_id: token,
                            data: preamble,
                            fin: false,
                        });
                    }
                }
                PushCommand::WriteUni {
                    session,
                    stream_id,
                    data,
                    fin,
                }
                | PushCommand::WriteBidi {
                    session,
                    stream_id,
                    data,
                    fin,
                } => {
                    if self.sessions.contains_key(&session.0) {
                        self.outbound.push_back(OutboundFrame {
                            stream_id,
                            data,
                            fin,
                        });
                    }
                }
                PushCommand::Reset {
                    session,
                    stream_id,
                    code,
                } => {
                    if self.sessions.contains_key(&session.0) {
                        self.resets.push_back(StreamReset { stream_id, code });
                    }
                }
                PushCommand::Drain { session, capsule } => {
                    self.enqueue_control(session, capsule);
                }
                PushCommand::Close { session, capsule } => {
                    self.enqueue_control(session, capsule);
                }
                PushCommand::Control { session, capsule } => {
                    self.enqueue_control_bytes(session, capsule);
                }
            }
        }
    }

    fn enqueue_control_capsule(&mut self, session: SessionId, capsule: &ControlCapsule) {
        let mut bytes = Vec::new();
        if capsule.encode(&mut bytes).is_err() {
            return;
        }
        if bytes.len() > self.setup.config.limits.max_capsule_size {
            return;
        }
        self.enqueue_control_bytes(session, bytes);
    }

    fn enqueue_control_bytes(&mut self, session: SessionId, capsule: Vec<u8>) {
        if !self.sessions.contains_key(&session.0) {
            return;
        }
        let mut data = Vec::new();
        if Frame::new(FrameType::Data, capsule)
            .encode(&mut data)
            .is_ok()
        {
            self.outbound.push_back(OutboundFrame {
                stream_id: session.stream_id(),
                data,
                fin: false,
            });
        }
    }

    fn enqueue_control(&mut self, session: SessionId, capsule: Vec<u8>) {
        if !self.sessions.contains_key(&session.0) {
            return;
        }
        self.enqueue_control_bytes(session, capsule);
        if let Some(entry) = self.sessions.get_mut(&session.0) {
            entry.draining = true;
        }
    }

    pub(crate) fn is_connect_stream(&self, stream_id: u64) -> bool {
        self.sessions.contains_key(&stream_id)
    }

    pub(crate) fn feed_connect(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
    ) -> Result<(), SessionError> {
        let Some(id) = self.sessions.get(&stream_id).map(|entry| entry.id) else {
            return Ok(());
        };
        let draining = match self.sessions.get_mut(&stream_id) {
            Some(session) => std::mem::take(&mut session.draining),
            None => return Ok(()),
        };
        if draining {
            if end_stream {
                self.close_session(stream_id, 0);
            }
            return Ok(());
        }
        let capsules = {
            let Some(session) = self.sessions.get_mut(&stream_id) else {
                return Ok(());
            };
            session
                .capsules
                .feed(data)
                .map_err(|_| SessionError::WebTransport("некорректная capsule"))?
        };
        let mut close = None;
        let mut drain = false;
        let mut flow_failed = false;
        for capsule in capsules {
            if let Ok(Some(control)) = ControlCapsule::parse(&capsule) {
                let outcome = match self.sessions.get(&stream_id) {
                    Some(entry) => lock_flow(&entry.flow).on_capsule(&control),
                    None => return Ok(()),
                };
                if matches!(outcome, CapsuleOutcome::Error(_)) {
                    flow_failed = true;
                    break;
                }
                self.setup.handler.on_control(id, &control);
                match control {
                    ControlCapsule::CloseSession { error_code, .. } => close = Some(error_code),
                    ControlCapsule::DrainSession => drain = true,
                    _ => {}
                }
            }
        }
        if flow_failed {
            self.close_session_flow_error(stream_id);
            return Ok(());
        }
        if let Some(code) = close {
            self.close_session(stream_id, code);
        } else if drain {
            if let Some(entry) = self.sessions.get_mut(&stream_id) {
                entry.draining = true;
            }
        } else if end_stream {
            self.close_session(id.0, 0);
        }
        Ok(())
    }

    fn close_session(&mut self, stream_id: u64, code: u32) {
        let reset_code = application_error_to_http3(code);
        self.close_session_codes(stream_id, reset_code, reset_code);
    }

    fn close_session_flow_error(&mut self, stream_id: u64) {
        self.close_session_codes(stream_id, WT_FLOW_CONTROL_ERROR, WT_SESSION_GONE);
    }

    fn close_session_codes(&mut self, stream_id: u64, connect_code: u64, child_code: u64) {
        let Some(session) = self.sessions.remove(&stream_id) else {
            return;
        };
        self.shared.close_session_internal(session.id);
        self.tasks.retain(|task| task.session != session.id);
        self.setup.handler.on_close(session.id);
        self.quarters.remove(&session.id.datagram_quarter_id());
        for child in session.streams {
            self.streams.remove(&child);
            self.resets.push_back(StreamReset {
                stream_id: child,
                code: child_code,
            });
        }
        self.pending.remove(&stream_id);
        self.http_streams.remove(&stream_id);
        self.pending_streams
            .retain(|_, stream| stream.session != session.id);
        self.resets.push_back(StreamReset {
            stream_id,
            code: connect_code,
        });
    }

    pub(crate) fn feed_datagram(&mut self, data: &[u8]) -> Result<(), SessionError> {
        let (quarter, _) = varint::decode(data)
            .map_err(|_| SessionError::WebTransport("некорректный quarter stream id"))?;
        let Some(stream_id) = self.quarters.get(&quarter).copied() else {
            self.buffer_pending_datagram(data);
            return Ok(());
        };
        let rate = self.setup.config.limits.max_datagrams_per_second;
        if rate > 0 {
            let allowed = match self.sessions.get_mut(&stream_id) {
                Some(session) => session.datagram_bucket.allow(rate),
                None => false,
            };
            if !allowed {
                self.dropped_datagrams += 1;
                return Ok(());
            }
        }
        let Some(session) = self.sessions.get(&stream_id) else {
            return Ok(());
        };
        let id = session.id;
        let payload = decode_datagram(id, data)
            .map_err(|_| SessionError::WebTransport("datagram другой сессии"))?;
        if payload.len() > self.setup.config.limits.max_datagram_size {
            return Ok(());
        }
        self.spawn_datagram_handler(id, payload.to_vec());
        Ok(())
    }

    fn buffer_pending_datagram(&mut self, data: &[u8]) {
        let limit = self.setup.config.limits.max_buffered_datagrams.max(1);
        if self.pending_datagrams.len() >= limit {
            self.dropped_datagrams += 1;
            match self.setup.config.limits.datagram_overflow {
                DatagramOverflow::DropOldest => {
                    self.pending_datagrams.pop_front();
                }
                DatagramOverflow::DropNewest => return,
            }
        }
        self.pending_datagrams.push_back(data.to_vec());
    }

    fn push_datagram(&mut self, encoded: Vec<u8>) {
        let limit = self.setup.config.limits.max_queued_datagrams.max(1);
        if self.datagrams.len() >= limit {
            self.dropped_datagrams += 1;
            match self.setup.config.limits.datagram_overflow {
                DatagramOverflow::DropOldest => {
                    self.datagrams.pop_front();
                }
                DatagramOverflow::DropNewest => return,
            }
        }
        self.datagrams.push_back(encoded);
    }

    pub(crate) fn on_stream_reset(&mut self, stream_id: u64) {
        if let Some(stream) = self.streams.remove(&stream_id) {
            if let Some(entry) = self.sessions.get_mut(&stream.session.0) {
                entry.streams.remove(&stream_id);
            }
            self.close_incoming_stream(stream.session, stream.kind, stream_id);
            if stream.kind == StreamKind::Bidirectional {
                self.shared.unregister_bidi(stream.session, stream_id);
            }
            return;
        }
        if self.sessions.contains_key(&stream_id) {
            self.close_session(stream_id, 0);
        }
        self.pending.remove(&stream_id);
    }

    fn reset_stream(&mut self, stream_id: u64, code: u64) {
        self.pending.remove(&stream_id);
        self.resets.push_back(StreamReset { stream_id, code });
    }

    pub(crate) fn max_datagram_size(&self) -> usize {
        self.setup.config.limits.max_datagram_size
    }

    pub(crate) fn poll_outbound(&mut self) -> Option<OutboundFrame> {
        self.pump();
        self.outbound.pop_front()
    }

    pub(crate) fn has_outbound(&self) -> bool {
        !self.outbound.is_empty() || !self.tasks.is_empty() || self.shared.has_commands()
    }

    pub(crate) fn poll_datagram(&mut self) -> Option<Vec<u8>> {
        self.pump();
        self.datagrams.pop_front()
    }

    pub(crate) fn poll_reset(&mut self) -> Option<StreamReset> {
        self.pump();
        self.resets.pop_front()
    }

    #[cfg(test)]
    pub(crate) fn dropped_datagrams(&self) -> u64 {
        self.dropped_datagrams.saturating_add(self.shared.dropped())
    }

    #[cfg(test)]
    pub(crate) fn rejected_streams(&self) -> u64 {
        self.rejected_streams
    }

    #[cfg(test)]
    pub(crate) fn rate_limited_sessions(&self) -> u64 {
        self.rate_limited_sessions
    }

    #[cfg(test)]
    pub(crate) fn queued_datagrams(&self) -> usize {
        self.datagrams.len()
    }
}

fn is_client_bidi(stream_id: u64) -> bool {
    stream_id & 0b11 == 0
}

fn is_client_uni(stream_id: u64) -> bool {
    stream_id & 0b11 == 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use silent_webtransport::encode_stream_preamble;

    fn request(origin: Option<&str>) -> WebTransportRequest {
        WebTransportRequest {
            authority: "example.com".to_owned(),
            path: "/chat".to_owned(),
            origin: origin.map(str::to_owned),
            available_protocols: Vec::new(),
        }
    }

    fn sessions(config: WebTransportConfig) -> WebTransportSessions {
        WebTransportSessions::new(WebTransportSetup {
            handler: Arc::new(WebTransportEcho),
            config,
        })
    }

    #[test]
    fn origin_is_denied_by_default() {
        let mut sessions = sessions(WebTransportConfig::default());
        assert!(matches!(
            sessions.start_session(0, &request(Some("https://example.com"))),
            ConnectDecision::Rejected(StatusCode::FORBIDDEN)
        ));
    }

    #[test]
    fn any_origin_accepts_missing_origin() {
        let mut sessions = sessions(WebTransportConfig::any_origin());
        assert!(matches!(
            sessions.start_session(0, &request(None)),
            ConnectDecision::Accepted(_)
        ));
    }

    #[test]
    fn session_rate_limit_rejects_excess_sessions() {
        let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
            max_sessions_per_second: 1,
            ..WebTransportLimits::default()
        });
        let mut sessions = sessions(config);
        assert!(matches!(
            sessions.start_session(0, &request(None)),
            ConnectDecision::Accepted(_)
        ));
        assert!(matches!(
            sessions.start_session(4, &request(None)),
            ConnectDecision::Rejected(StatusCode::TOO_MANY_REQUESTS)
        ));
        assert_eq!(sessions.rate_limited_sessions(), 1);
    }

    #[test]
    fn datagram_queue_drops_newest_when_full() {
        let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
            max_queued_datagrams: 1,
            datagram_overflow: DatagramOverflow::DropNewest,
            ..WebTransportLimits::default()
        });
        let mut sessions = sessions(config);
        let _ = sessions.start_session(0, &request(None));
        let mut first = Vec::new();
        encode_datagram(SessionId(0), b"one", &mut first).expect("encode");
        let mut second = Vec::new();
        encode_datagram(SessionId(0), b"two", &mut second).expect("encode");
        sessions.feed_datagram(&first).expect("datagram");
        sessions.feed_datagram(&second).expect("datagram");
        assert_eq!(sessions.queued_datagrams(), 1);
        assert_eq!(sessions.dropped_datagrams(), 1);
        let queued = sessions.poll_datagram().expect("queued datagram");
        let payload = decode_datagram(SessionId(0), &queued).expect("decode");
        assert_eq!(payload, b"one");
    }

    #[test]
    fn datagram_rate_limit_drops_excess() {
        let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
            max_datagrams_per_second: 1,
            ..WebTransportLimits::default()
        });
        let mut sessions = sessions(config);
        let _ = sessions.start_session(0, &request(None));
        for _ in 0..2 {
            let mut data = Vec::new();
            encode_datagram(SessionId(0), b"ping", &mut data).expect("encode");
            sessions.feed_datagram(&data).expect("datagram");
        }
        assert_eq!(sessions.queued_datagrams(), 1);
        assert_eq!(sessions.dropped_datagrams(), 1);
    }

    #[test]
    fn stream_before_session_is_buffered_and_replayed() {
        let mut sessions = sessions(WebTransportConfig::any_origin());
        let mut stream = Vec::new();
        encode_stream_preamble(StreamKind::Bidirectional, SessionId(0), &mut stream)
            .expect("preamble");
        stream.extend_from_slice(b"early");
        let route = sessions
            .feed_stream(4, &stream, false, false)
            .expect("feed");
        assert!(matches!(route, Route::Handled));
        let _ = sessions.start_session(0, &request(None));
        let frame = sessions.poll_outbound().expect("echo");
        assert_eq!(frame.stream_id, 4);
        assert_eq!(frame.data, b"early");
    }

    #[test]
    fn pending_streams_are_bounded() {
        let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
            max_buffered_streams: 1,
            ..WebTransportLimits::default()
        });
        let mut sessions = sessions(config);
        for stream_id in [4u64, 8] {
            let mut stream = Vec::new();
            encode_stream_preamble(StreamKind::Bidirectional, SessionId(0), &mut stream)
                .expect("preamble");
            stream.extend_from_slice(b"x");
            sessions
                .feed_stream(stream_id, &stream, false, false)
                .expect("feed");
        }
        assert_eq!(sessions.pending_streams.len(), 1);
        assert_eq!(sessions.rejected_streams(), 1);
    }
}
