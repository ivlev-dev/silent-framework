use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use silent_h3::Field;
use silent_http::StatusCode;
use silent_quic::varint;
use silent_webtransport::{
    application_error_to_http3, decode_datagram, decode_stream_preamble, encode_datagram,
    CapsuleDecoder, ControlCapsule, SessionId, StreamKind, WebTransportRequest, STREAM_SIGNAL_BIDI,
    STREAM_TYPE_UNI,
};

use crate::h3::{OutboundFrame, SessionError};

const DEFAULT_MAX_SESSIONS: usize = 16;
const DEFAULT_MAX_STREAMS_PER_SESSION: usize = 64;
const DEFAULT_MAX_DATAGRAM_SIZE: usize = 1200;
const DEFAULT_MAX_CAPSULE_SIZE: usize = 16 * 1024;
const DEFAULT_MAX_STREAM_BUFFER: usize = 64 * 1024;
const SESSION_GONE: u64 = 0x52e4a40fa8db;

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
    Any,
    AllowList(Vec<String>),
}

impl OriginPolicy {
    pub fn allows(&self, origin: Option<&str>) -> bool {
        match self {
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
}

impl Default for WebTransportLimits {
    fn default() -> Self {
        Self {
            max_sessions: DEFAULT_MAX_SESSIONS,
            max_streams_per_session: DEFAULT_MAX_STREAMS_PER_SESSION,
            max_datagram_size: DEFAULT_MAX_DATAGRAM_SIZE,
            max_capsule_size: DEFAULT_MAX_CAPSULE_SIZE,
            max_stream_buffer: DEFAULT_MAX_STREAM_BUFFER,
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
        Self::default()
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
}

struct WtStream {
    session: SessionId,
    kind: StreamKind,
}

pub(crate) struct WebTransportSessions {
    setup: WebTransportSetup,
    sessions: BTreeMap<u64, WtSession>,
    quarters: BTreeMap<u64, u64>,
    streams: BTreeMap<u64, WtStream>,
    http_streams: BTreeSet<u64>,
    pending: BTreeMap<u64, Vec<u8>>,
    outbound: VecDeque<OutboundFrame>,
    datagrams: VecDeque<Vec<u8>>,
    resets: VecDeque<StreamReset>,
}

impl WebTransportSessions {
    pub(crate) fn new(setup: WebTransportSetup) -> Self {
        Self {
            setup,
            sessions: BTreeMap::new(),
            quarters: BTreeMap::new(),
            streams: BTreeMap::new(),
            http_streams: BTreeSet::new(),
            pending: BTreeMap::new(),
            outbound: VecDeque::new(),
            datagrams: VecDeque::new(),
            resets: VecDeque::new(),
        }
    }

    pub(crate) fn start_session(
        &mut self,
        stream_id: u64,
        request: &WebTransportRequest,
    ) -> ConnectDecision {
        let limits = &self.setup.config.limits;
        if !self.setup.config.origins.allows(request.origin.as_deref()) {
            return ConnectDecision::Rejected(StatusCode::FORBIDDEN);
        }
        if self.sessions.len() >= limits.max_sessions {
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
                Some(protocol) => Some(protocol.as_str()),
                None => return ConnectDecision::Rejected(StatusCode::BAD_REQUEST),
            }
        };
        let id = SessionId(stream_id);
        self.sessions.insert(
            stream_id,
            WtSession {
                id,
                capsules: CapsuleDecoder::new(limits.max_capsule_size),
                streams: BTreeSet::new(),
                draining: false,
            },
        );
        self.quarters.insert(id.datagram_quarter_id(), stream_id);
        ConnectDecision::Accepted(request.response(protocol))
    }

    pub(crate) fn feed_stream(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
    ) -> Result<Route, SessionError> {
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
        self.classify(stream_id, data, end_stream)
    }

    fn classify(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
    ) -> Result<Route, SessionError> {
        let mut buffer = self.pending.remove(&stream_id).unwrap_or_default();
        buffer.extend_from_slice(data);
        if u64::try_from(buffer.len()).unwrap_or(u64::MAX)
            > u64::try_from(self.setup.config.limits.max_stream_buffer).unwrap_or(u64::MAX)
        {
            self.reset_stream(stream_id, SESSION_GONE);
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
        let Some(entry) = self.sessions.get(&session.0) else {
            self.reset_stream(stream_id, SESSION_GONE);
            return Ok(Route::Handled);
        };
        if entry.draining {
            self.reset_stream(stream_id, SESSION_GONE);
            return Ok(Route::Handled);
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
        self.streams.insert(stream_id, WtStream { session, kind });
        if let Some(entry) = self.sessions.get_mut(&session.0) {
            entry.streams.insert(stream_id);
        }
        self.feed_wt_stream(stream_id, session, kind, &buffer[consumed..], end_stream)?;
        Ok(Route::Handled)
    }

    fn feed_wt_stream(
        &mut self,
        stream_id: u64,
        session: SessionId,
        kind: StreamKind,
        data: &[u8],
        end_stream: bool,
    ) -> Result<(), SessionError> {
        if !data.is_empty() {
            if let Some(reply) = self.setup.handler.on_stream(session, stream_id, data) {
                if kind == StreamKind::Bidirectional {
                    self.outbound.push_back(OutboundFrame {
                        stream_id,
                        data: reply,
                        fin: end_stream,
                    });
                }
            }
        }
        if end_stream {
            self.streams.remove(&stream_id);
            if let Some(entry) = self.sessions.get_mut(&session.0) {
                entry.streams.remove(&stream_id);
            }
        }
        Ok(())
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
        for capsule in capsules {
            match ControlCapsule::parse(&capsule) {
                Ok(Some(ControlCapsule::CloseSession { error_code, .. })) => {
                    close = Some(error_code);
                }
                Ok(Some(ControlCapsule::DrainSession)) => drain = true,
                Ok(Some(_)) | Ok(None) | Err(_) => {}
            }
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
        let Some(session) = self.sessions.remove(&stream_id) else {
            return;
        };
        self.setup.handler.on_close(session.id);
        self.quarters.remove(&session.id.datagram_quarter_id());
        let reset_code = application_error_to_http3(code);
        for child in session.streams {
            self.streams.remove(&child);
            self.resets.push_back(StreamReset {
                stream_id: child,
                code: reset_code,
            });
        }
        self.pending.remove(&stream_id);
        self.http_streams.remove(&stream_id);
        self.resets.push_back(StreamReset {
            stream_id,
            code: reset_code,
        });
    }

    pub(crate) fn feed_datagram(&mut self, data: &[u8]) -> Result<(), SessionError> {
        let (quarter, _) = varint::decode(data)
            .map_err(|_| SessionError::WebTransport("некорректный quarter stream id"))?;
        let Some(stream_id) = self.quarters.get(&quarter).copied() else {
            return Ok(());
        };
        let Some(session) = self.sessions.get(&stream_id) else {
            return Ok(());
        };
        let id = session.id;
        let payload = decode_datagram(id, data)
            .map_err(|_| SessionError::WebTransport("datagram другой сессии"))?;
        if payload.len() > self.setup.config.limits.max_datagram_size {
            return Ok(());
        }
        let Some(reply) = self.setup.handler.on_datagram(id, payload) else {
            return Ok(());
        };
        if reply.len() > self.setup.config.limits.max_datagram_size {
            return Ok(());
        }
        let mut encoded = Vec::with_capacity(reply.len() + 8);
        if encode_datagram(id, &reply, &mut encoded).is_ok() {
            self.datagrams.push_back(encoded);
        }
        Ok(())
    }

    pub(crate) fn on_stream_reset(&mut self, stream_id: u64) {
        if let Some(stream) = self.streams.remove(&stream_id) {
            if let Some(entry) = self.sessions.get_mut(&stream.session.0) {
                entry.streams.remove(&stream_id);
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
        self.outbound.pop_front()
    }

    pub(crate) fn has_outbound(&self) -> bool {
        !self.outbound.is_empty()
    }

    pub(crate) fn poll_datagram(&mut self) -> Option<Vec<u8>> {
        self.datagrams.pop_front()
    }

    pub(crate) fn poll_reset(&mut self) -> Option<StreamReset> {
        self.resets.pop_front()
    }
}

fn is_client_bidi(stream_id: u64) -> bool {
    stream_id & 0b11 == 0
}

fn is_client_uni(stream_id: u64) -> bool {
    stream_id & 0b11 == 2
}
