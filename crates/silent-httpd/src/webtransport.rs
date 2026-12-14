use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use silent_h3::Field;
use silent_http::StatusCode;
use silent_quic::varint;
use silent_webtransport::{
    application_error_to_http3, decode_datagram, decode_stream_preamble, encode_datagram,
    CapsuleDecoder, ControlCapsule, SessionId, StreamKind, WebTransportRequest, STREAM_SIGNAL_BIDI,
    STREAM_TYPE_UNI, WT_BUFFERED_STREAM_REJECTED,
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

    fn on_control(&self, session: SessionId, capsule: &ControlCapsule) {
        let _ = (session, capsule);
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
    pending_streams: BTreeMap<u64, PendingStream>,
    pending_datagrams: VecDeque<Vec<u8>>,
    outbound: VecDeque<OutboundFrame>,
    datagrams: VecDeque<Vec<u8>>,
    resets: VecDeque<StreamReset>,
    session_bucket: TokenBucket,
    dropped_datagrams: u64,
    rejected_streams: u64,
    rate_limited_sessions: u64,
}

impl WebTransportSessions {
    pub(crate) fn new(setup: WebTransportSetup) -> Self {
        let session_capacity = setup.config.limits.max_sessions_per_second;
        Self {
            setup,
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
            session_bucket: TokenBucket::new(session_capacity),
            dropped_datagrams: 0,
            rejected_streams: 0,
            rate_limited_sessions: 0,
        }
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
            },
        );
        self.quarters.insert(id.datagram_quarter_id(), stream_id);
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
            self.streams.insert(
                pending_id,
                WtStream {
                    session: id,
                    kind: stream.kind,
                },
            );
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
        self.streams.insert(stream_id, WtStream { session, kind });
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
            if let Ok(Some(control)) = ControlCapsule::parse(&capsule) {
                self.setup.handler.on_control(id, &control);
                match control {
                    ControlCapsule::CloseSession { error_code, .. } => close = Some(error_code),
                    ControlCapsule::DrainSession => drain = true,
                    _ => {}
                }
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
        self.pending_streams
            .retain(|_, stream| stream.session != session.id);
        self.resets.push_back(StreamReset {
            stream_id,
            code: reset_code,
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
        let Some(reply) = self.setup.handler.on_datagram(id, payload) else {
            return Ok(());
        };
        if reply.len() > self.setup.config.limits.max_datagram_size {
            return Ok(());
        }
        let mut encoded = Vec::with_capacity(reply.len() + 8);
        if encode_datagram(id, &reply, &mut encoded).is_ok() {
            self.push_datagram(encoded);
        }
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

    #[cfg(test)]
    pub(crate) fn dropped_datagrams(&self) -> u64 {
        self.dropped_datagrams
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
