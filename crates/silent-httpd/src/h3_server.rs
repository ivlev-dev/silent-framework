use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use silent_http::{Method, StatusCode, StreamHandle};
use silent_io::{EcnCodepoint as IoEcnCodepoint, UdpSocket};
use silent_quic::{
    AddressedTransmit, Connection, ConnectionConfig, ConnectionEvent, ConnectionId,
    ConnectionIdGenerator, EarlyDataPolicy, EcnCodepoint as QuicEcnCodepoint, EcnConfig,
    Error as QuicError, Header, PacketType, RetryConfig, ServerOptions, State, StreamId,
    TransportParameters,
};
use silent_tls::TlsAcceptor;

use crate::h3::{
    session_error_code, session_error_status, Http3Request, Http3Session, ServerStreams,
};
use crate::server::ServerError;
use crate::service::{Response, Service};
use crate::shutdown::{Shutdown, ShutdownConfig};
use crate::webtransport::{
    is_server_stream_token, WebTransportConfig, WebTransportService, WebTransportSetup,
};

pub const H3_PROTOCOL: &[u8] = b"h3";

const LOCAL_CID_LEN: usize = 8;
const MAX_DATAGRAM: usize = 65_535;
const READ_CHUNK: usize = 16 * 1024;
const MAX_WAIT: Duration = Duration::from_millis(50);
const DEFAULT_MAX_CONNECTIONS: usize = 256;
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TRANSMITS_PER_ROUND: usize = 256;
const GOAWAY_GRACE: Duration = Duration::from_millis(500);

pub struct Http3Server {
    socket: UdpSocket,
    tls: TlsAcceptor,
    limits: silent_http::Limits,
    max_connections: usize,
    idle_timeout: Duration,
    webtransport: Option<WebTransportSetup>,
    early_data: EarlyDataPolicy,
    retry: Option<RetryConfig>,
    ecn: EcnConfig,
    shutdown_config: ShutdownConfig,
}

impl fmt::Debug for Http3Server {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Http3Server")
            .field("local_addr", &self.socket.local_addr())
            .field("max_connections", &self.max_connections)
            .field("idle_timeout", &self.idle_timeout)
            .field("webtransport", &self.webtransport)
            .field("early_data", &self.early_data)
            .field("ecn", &self.ecn)
            .finish()
    }
}

impl Http3Server {
    pub fn bind(address: SocketAddr, tls: TlsAcceptor) -> Result<Self, ServerError> {
        Ok(Self {
            socket: UdpSocket::bind(address)?,
            tls,
            limits: silent_http::Limits::default(),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            webtransport: None,
            early_data: EarlyDataPolicy::Disabled,
            retry: None,
            ecn: EcnConfig::Disabled,
            shutdown_config: ShutdownConfig::default(),
        })
    }

    pub fn with_ecn(mut self, enabled: bool) -> Self {
        self.ecn = if enabled {
            EcnConfig::Enabled
        } else {
            EcnConfig::Disabled
        };
        self
    }

    pub fn ecn(mut self, config: EcnConfig) -> Self {
        self.ecn = config;
        self
    }

    pub fn ecn_enabled(&self) -> bool {
        self.ecn.enabled()
    }

    pub fn early_data(mut self, policy: EarlyDataPolicy) -> Self {
        self.early_data = policy;
        self
    }

    /// 0-RTT по умолчанию выключен. `SafeMethodsOnly` отвечает 425 на ранние
    /// неидемпотентные запросы; `Allow` принимает любой метод и допускает replay.
    pub fn zero_rtt(mut self, policy: EarlyDataPolicy) -> Self {
        self.early_data = policy;
        self
    }

    pub fn zero_rtt_policy(&self) -> EarlyDataPolicy {
        self.early_data
    }

    pub fn retry(mut self, config: RetryConfig) -> Self {
        self.retry = Some(config);
        self
    }

    pub fn webtransport(mut self, handler: Arc<dyn WebTransportService>) -> Self {
        self.webtransport = Some(WebTransportSetup {
            handler,
            config: WebTransportConfig::default(),
        });
        self
    }

    pub fn webtransport_with(
        mut self,
        handler: Arc<dyn WebTransportService>,
        config: WebTransportConfig,
    ) -> Self {
        self.webtransport = Some(WebTransportSetup { handler, config });
        self
    }

    pub fn limits(mut self, limits: silent_http::Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn max_connections(mut self, max_connections: usize) -> Self {
        self.max_connections = max_connections;
        self
    }

    pub fn idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    pub fn shutdown_config(mut self, config: ShutdownConfig) -> Self {
        self.shutdown_config = config;
        self
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.socket.local_addr()
    }

    pub async fn serve<S>(self, service: S) -> Result<(), ServerError>
    where
        S: Service,
    {
        self.serve_with_optional_shutdown(service, None).await
    }

    pub async fn serve_with_shutdown<S>(
        self,
        service: S,
        shutdown: Shutdown,
    ) -> Result<(), ServerError>
    where
        S: Service,
    {
        self.serve_with_optional_shutdown(service, Some(shutdown))
            .await
    }

    async fn serve_with_optional_shutdown<S>(
        self,
        service: S,
        shutdown: Option<Shutdown>,
    ) -> Result<(), ServerError>
    where
        S: Service,
    {
        let Self {
            socket,
            tls,
            limits,
            max_connections,
            idle_timeout,
            webtransport,
            early_data,
            retry,
            ecn,
            shutdown_config,
        } = self;
        let tls = tls.with_alpn(&[H3_PROTOCOL]);
        let mut table = ConnectionTable::new(
            tls,
            limits,
            max_connections,
            idle_timeout,
            webtransport,
            early_data,
            retry,
            ecn,
        )?;
        let mut buffer = vec![0_u8; MAX_DATAGRAM];
        let mut draining = false;
        let mut drain_deadline: Option<Instant> = None;
        loop {
            if let Some(shutdown) = &shutdown {
                if shutdown.is_triggered() && !draining {
                    draining = true;
                    table.begin_drain();
                    drain_deadline = Some(shutdown_config.deadline());
                }
            }
            let now = Instant::now();
            if draining
                && (table.is_empty() || drain_deadline.is_some_and(|deadline| now >= deadline))
            {
                return Ok(());
            }
            let mut wait = table.wait_duration(now);
            if let Some(deadline) = drain_deadline {
                wait = wait
                    .min(deadline.saturating_duration_since(now))
                    .max(Duration::from_millis(1));
            }
            match silent_io::timeout(wait, socket.recv_from_ecn(&mut buffer)).await {
                Ok(Ok((len, peer, codepoint))) => {
                    table.receive(&buffer[..len], peer, codepoint.map(to_quic_ecn))
                }
                Ok(Err(error)) => return Err(ServerError::Io(error)),
                Err(silent_io::Error::TimedOut) => {}
                Err(error) => return Err(ServerError::Io(error)),
            }
            let now = Instant::now();
            table.on_timer(now);
            table.drive(&service).await;
            table.transmit(&socket).await?;
            table.expire(now);
            if draining && table.is_empty() {
                return Ok(());
            }
        }
    }
}

fn to_quic_ecn(codepoint: IoEcnCodepoint) -> QuicEcnCodepoint {
    QuicEcnCodepoint::from_bits(codepoint.bits())
}

fn to_io_ecn(codepoint: QuicEcnCodepoint) -> IoEcnCodepoint {
    IoEcnCodepoint::from_bits(codepoint.bits())
}

fn next_transmit(
    connection: &mut Connection,
    peer: SocketAddr,
    ecn: EcnConfig,
) -> Result<Option<AddressedTransmit>, QuicError> {
    if ecn.enabled() {
        connection.poll_transmit_to_ecn_at(Instant::now())
    } else {
        Ok(connection
            .poll_transmit()?
            .map(|datagram| (datagram, None, peer)))
    }
}

struct PendingWrite {
    data: Vec<u8>,
    fin: bool,
}

struct Entry {
    connection: Connection,
    session: Http3Session,
    peer: SocketAddr,
    routes: Vec<Vec<u8>>,
    pending: BTreeMap<u64, PendingWrite>,
    streams: BTreeMap<u64, StreamHandle>,
    ended: BTreeSet<u64>,
    last_activity: Instant,
    failed: bool,
    goaway_at: Option<Instant>,
    goaway_sent: bool,
    last_request_stream: u64,
    early_data: EarlyDataPolicy,
    pending_reads: BTreeSet<u64>,
    server_uni: BTreeMap<u64, u64>,
    failed_server_uni: BTreeSet<u64>,
}

impl Entry {
    fn new(
        connection: Connection,
        peer: SocketAddr,
        limits: silent_http::Limits,
        webtransport: Option<WebTransportSetup>,
        early_data: EarlyDataPolicy,
    ) -> Self {
        let session = match webtransport {
            Some(setup) => Http3Session::webtransport(limits, setup.handler, setup.config),
            None => Http3Session::new(limits),
        };
        Self {
            connection,
            session,
            peer,
            routes: Vec::new(),
            pending: BTreeMap::new(),
            streams: BTreeMap::new(),
            ended: BTreeSet::new(),
            last_activity: Instant::now(),
            failed: false,
            goaway_at: None,
            goaway_sent: false,
            last_request_stream: 0,
            early_data,
            pending_reads: BTreeSet::new(),
            server_uni: BTreeMap::new(),
            failed_server_uni: BTreeSet::new(),
        }
    }

    async fn drive<S: Service>(&mut self, service: &S) -> Result<(), DriveError> {
        if self.connection.state() == State::Established && !self.session.is_started() {
            self.start_session()?;
        }
        let requests = self.collect_requests()?;
        for request in requests {
            self.last_request_stream = self.last_request_stream.max(request.stream_id);
            if self
                .connection
                .is_early_stream(StreamId::from_raw(request.stream_id))
                && !self.early_data.accepts(request.request.method().is_safe())
            {
                let _ = self
                    .session
                    .respond(request.stream_id, &Response::empty(StatusCode::TOO_EARLY));
                continue;
            }
            let is_head = matches!(request.request.method(), Method::Head);
            let mut response = service.call(request.request).await;
            let stream = response.stream.take();
            if let Some(stream) = stream.filter(|_| !is_head && response.status.allows_body()) {
                if let Err(error) = self.session.respond_stream(
                    request.stream_id,
                    response.status,
                    &response.headers,
                ) {
                    let status = session_error_status(&error);
                    let _ = self
                        .session
                        .respond(request.stream_id, &Response::empty(status));
                } else {
                    self.streams.insert(request.stream_id, stream);
                }
            } else if let Err(error) = self.session.respond(request.stream_id, &response) {
                let status = session_error_status(&error);
                let _ = self
                    .session
                    .respond(request.stream_id, &Response::empty(status));
            }
        }
        self.pump_streams()?;
        self.flush_outbound()?;
        self.flush_resets();
        self.flush_datagrams();
        if self.session.peer_goaway().is_some() {
            let since = *self.goaway_at.get_or_insert_with(Instant::now);
            if !self.goaway_sent
                && since.elapsed() >= GOAWAY_GRACE
                && self.pending.is_empty()
                && self.streams.is_empty()
                && !self.session.has_outbound()
                && !self.session.has_pending_requests()
            {
                self.goaway_sent = true;
                self.connection.close(0, b"peer goaway".to_vec());
            }
        }
        Ok(())
    }

    fn start_session(&mut self) -> Result<(), DriveError> {
        let control = match self.connection.open_uni() {
            Ok(id) => id,
            Err(QuicError::StreamsExhausted) | Err(QuicError::InvalidState(_)) => return Ok(()),
            Err(error) => return Err(DriveError::Quic(error)),
        };
        let encoder = self.connection.open_uni()?;
        let decoder = self.connection.open_uni()?;
        self.session.start(ServerStreams {
            control: control.raw(),
            qpack_encoder: encoder.raw(),
            qpack_decoder: decoder.raw(),
        })?;
        self.flush_outbound()
    }

    fn collect_requests(&mut self) -> Result<Vec<Http3Request>, DriveError> {
        let mut requests = Vec::new();
        if self.session.is_started() {
            let pending = std::mem::take(&mut self.pending_reads);
            for raw in pending {
                self.read_stream(raw, &mut requests)?;
            }
        }
        while let Some(event) = self.connection.poll_event() {
            match event {
                ConnectionEvent::StreamReadable(id) => {
                    if self.session.is_started() {
                        self.read_stream(id.raw(), &mut requests)?;
                    } else {
                        self.pending_reads.insert(id.raw());
                    }
                }
                ConnectionEvent::StreamReset { id, .. }
                | ConnectionEvent::StreamResetAt { id, .. } => {
                    self.session.abort(id.raw());
                    self.pending.remove(&id.raw());
                    self.streams.remove(&id.raw());
                    self.ended.insert(id.raw());
                }
                ConnectionEvent::StopSending { id, .. } => {
                    let _ = self.connection.reset_stream(id, 0x010c);
                    self.session.abort(id.raw());
                    self.pending.remove(&id.raw());
                    self.streams.remove(&id.raw());
                    self.ended.insert(id.raw());
                }
                ConnectionEvent::Datagram => self.drain_datagrams(),
                ConnectionEvent::StreamOpened { .. }
                | ConnectionEvent::StreamWritable(_)
                | ConnectionEvent::StreamFinished(_)
                | ConnectionEvent::StreamsAvailable { .. } => {}
            }
        }
        Ok(requests)
    }

    fn read_stream(
        &mut self,
        raw: u64,
        requests: &mut Vec<Http3Request>,
    ) -> Result<(), DriveError> {
        let stream_id = StreamId::from_raw(raw);
        let mut buffer = [0_u8; READ_CHUNK];
        loop {
            let (read, fin) = match self.connection.read_stream(stream_id, &mut buffer) {
                Ok(result) => result,
                Err(QuicError::StreamReset(_)) | Err(QuicError::StreamNotReadable) => {
                    self.session.abort(raw);
                    return Ok(());
                }
                Err(error) => return Err(DriveError::Quic(error)),
            };
            if read > 0 {
                if !self.feed(raw, &buffer[..read], fin, requests)? {
                    return Ok(());
                }
            } else if fin && !self.ended.contains(&raw) && !self.feed(raw, &[], true, requests)? {
                return Ok(());
            }
            if fin {
                self.ended.insert(raw);
                break;
            }
            if read == 0 {
                break;
            }
        }
        Ok(())
    }

    fn feed(
        &mut self,
        raw: u64,
        data: &[u8],
        fin: bool,
        requests: &mut Vec<Http3Request>,
    ) -> Result<bool, DriveError> {
        let early = self.connection.is_early_stream(StreamId::from_raw(raw));
        match self.session.feed_stream_with(raw, data, fin, early) {
            Ok(items) => {
                requests.extend(items);
                Ok(true)
            }
            Err(error) => {
                let _ = self
                    .connection
                    .stop_sending(StreamId::from_raw(raw), 0x010c);
                self.session.discard(raw);
                self.ended.insert(raw);
                Err(error.into())
            }
        }
    }

    fn resolve_outbound_stream(&mut self, stream_id: u64) -> Option<u64> {
        if !is_server_stream_token(stream_id) {
            return Some(stream_id);
        }
        if let Some(raw) = self.server_uni.get(&stream_id) {
            return Some(*raw);
        }
        if self.failed_server_uni.contains(&stream_id) {
            return None;
        }
        match self.connection.open_uni() {
            Ok(id) => {
                let raw = id.raw();
                self.server_uni.insert(stream_id, raw);
                Some(raw)
            }
            Err(_) => {
                self.failed_server_uni.insert(stream_id);
                None
            }
        }
    }

    fn flush_outbound(&mut self) -> Result<(), DriveError> {
        while let Some(frame) = self.session.poll_outbound() {
            let Some(stream_id) = self.resolve_outbound_stream(frame.stream_id) else {
                continue;
            };
            let pending = self
                .pending
                .entry(stream_id)
                .or_insert_with(|| PendingWrite {
                    data: Vec::new(),
                    fin: false,
                });
            if pending.fin {
                continue;
            }
            pending.data.extend_from_slice(&frame.data);
            pending.fin = frame.fin;
            self.flush_stream(stream_id)?;
        }
        let pending: Vec<u64> = self.pending.keys().copied().collect();
        for raw in pending {
            self.flush_stream(raw)?;
        }
        Ok(())
    }

    fn pump_streams(&mut self) -> Result<(), DriveError> {
        if self.streams.is_empty() {
            return Ok(());
        }
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        let ids: Vec<u64> = self.streams.keys().copied().collect();
        for id in ids {
            let mut produced = 0usize;
            loop {
                let buffered = self
                    .pending
                    .get(&id)
                    .map_or(0, |pending| pending.data.len())
                    .saturating_add(produced);
                if buffered >= READ_CHUNK * 4 {
                    break;
                }
                let Some(stream) = self.streams.get_mut(&id) else {
                    break;
                };
                match stream.poll_next(&mut context) {
                    Poll::Ready(Some(Ok(chunk))) => {
                        if chunk.is_empty() {
                            continue;
                        }
                        let length = chunk.len();
                        if self.session.send_stream_data(id, &chunk, false).is_err() {
                            self.streams.remove(&id);
                            break;
                        }
                        produced = produced.saturating_add(length);
                    }
                    Poll::Ready(Some(Err(_))) => {
                        let _ = self.connection.reset_stream(StreamId::from_raw(id), 0x010c);
                        self.session.abort(id);
                        self.pending.remove(&id);
                        self.streams.remove(&id);
                        break;
                    }
                    Poll::Ready(None) => {
                        let _ = self.session.send_stream_data(id, &[], true);
                        self.streams.remove(&id);
                        break;
                    }
                    Poll::Pending => break,
                }
            }
        }
        Ok(())
    }

    fn flush_stream(&mut self, raw: u64) -> Result<(), DriveError> {
        while let Some(mut pending) = self.pending.remove(&raw) {
            if pending.data.is_empty() && !pending.fin {
                break;
            }
            let result = match self.connection.write_stream(
                StreamId::from_raw(raw),
                &pending.data,
                pending.fin,
            ) {
                Ok(result) => result,
                Err(QuicError::StreamNotWritable) | Err(QuicError::InvalidStream(_)) => break,
                Err(error) => {
                    self.pending.insert(raw, pending);
                    return Err(DriveError::Quic(error));
                }
            };
            if result.accepted > 0 {
                pending.data.drain(..result.accepted);
            }
            if result.closed {
                break;
            }
            if pending.data.is_empty() {
                if !pending.fin || result.fin {
                    break;
                }
                self.pending.insert(raw, pending);
                break;
            }
            let blocked = result.blocked || result.accepted == 0;
            self.pending.insert(raw, pending);
            if blocked {
                break;
            }
        }
        Ok(())
    }

    fn drain_datagrams(&mut self) {
        let mut buffer = vec![0_u8; MAX_DATAGRAM];
        loop {
            match self.connection.recv_datagram(&mut buffer) {
                Ok(Some(len)) => {
                    let _ = self.session.feed_datagram(&buffer[..len]);
                }
                Ok(None) => break,
                Err(_) => break,
            }
        }
    }

    fn flush_datagrams(&mut self) {
        while let Some(datagram) = self.session.poll_datagram_outbound() {
            if self.connection.send_datagram(&datagram).is_err() {
                break;
            }
        }
    }

    fn flush_resets(&mut self) {
        while let Some(reset) = self.session.poll_reset() {
            let stream_id = if is_server_stream_token(reset.stream_id) {
                match self.server_uni.get(&reset.stream_id).copied() {
                    Some(raw) => raw,
                    None => {
                        self.failed_server_uni.insert(reset.stream_id);
                        continue;
                    }
                }
            } else {
                reset.stream_id
            };
            let id = StreamId::from_raw(stream_id);
            let _ = self.connection.reset_stream(id, reset.code);
            let _ = self.connection.stop_sending(id, reset.code);
            self.pending.remove(&stream_id);
            self.ended.insert(stream_id);
        }
    }

    fn is_done(&self) -> bool {
        self.failed || self.connection.state() == State::Draining
    }

    fn is_drain_complete(&self) -> bool {
        self.pending.is_empty()
            && self.streams.is_empty()
            && self.pending_reads.is_empty()
            && !self.session.has_outbound()
            && !self.session.has_pending_requests()
    }

    fn close_session(&mut self, error: &crate::h3::SessionError) {
        let code = session_error_code(error);
        self.connection
            .close_application(code, error.to_string().into_bytes());
    }

    fn close_quic(&mut self, error: &QuicError) {
        if error.is_ignorable() {
            return;
        }
        let code = error.transport_code();
        self.connection.close(code, error.to_string().into_bytes());
    }
}

#[derive(Debug)]
enum DriveError {
    Quic(QuicError),
    Session(crate::h3::SessionError),
}

impl fmt::Display for DriveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Quic(error) => write!(formatter, "QUIC: {error}"),
            Self::Session(error) => write!(formatter, "HTTP/3: {error}"),
        }
    }
}

impl From<QuicError> for DriveError {
    fn from(error: QuicError) -> Self {
        Self::Quic(error)
    }
}

impl From<crate::h3::SessionError> for DriveError {
    fn from(error: crate::h3::SessionError) -> Self {
        Self::Session(error)
    }
}

struct ConnectionTable {
    tls: TlsAcceptor,
    parameters: TransportParameters,
    cids: ConnectionIdGenerator,
    entries: BTreeMap<u64, Entry>,
    routes: BTreeMap<Vec<u8>, u64>,
    next_id: u64,
    limits: silent_http::Limits,
    max_connections: usize,
    idle_timeout: Duration,
    webtransport: Option<WebTransportSetup>,
    early_data: EarlyDataPolicy,
    retry: Option<RetryConfig>,
    ecn: EcnConfig,
    draining: bool,
}

fn transport_parameters(idle_millis: u64, reset_stream_at: bool) -> TransportParameters {
    TransportParameters {
        max_idle_timeout: Some(idle_millis),
        max_udp_payload_size: Some(1200),
        initial_max_data: Some(16 * 1024 * 1024),
        initial_max_stream_data_bidi_local: Some(1024 * 1024),
        initial_max_stream_data_bidi_remote: Some(1024 * 1024),
        initial_max_stream_data_uni: Some(1024 * 1024),
        initial_max_streams_bidi: Some(128),
        initial_max_streams_uni: Some(16),
        active_connection_id_limit: Some(4),
        max_datagram_frame_size: Some(1200),
        reset_stream_at,
        ..TransportParameters::default()
    }
}

impl ConnectionTable {
    #[allow(clippy::too_many_arguments)]
    fn new(
        tls: TlsAcceptor,
        limits: silent_http::Limits,
        max_connections: usize,
        idle_timeout: Duration,
        webtransport: Option<WebTransportSetup>,
        early_data: EarlyDataPolicy,
        retry: Option<RetryConfig>,
        ecn: EcnConfig,
    ) -> Result<Self, ServerError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let seed = nanos ^ u64::from(std::process::id());
        let cids =
            ConnectionIdGenerator::from_u64_seed(seed, LOCAL_CID_LEN).map_err(ServerError::Quic)?;
        let idle_millis = u64::try_from(idle_timeout.as_millis())
            .unwrap_or(u64::MAX)
            .min(1 << 62);
        let reset_stream_at = webtransport.is_some();
        let parameters = transport_parameters(idle_millis, reset_stream_at);
        Ok(Self {
            tls,
            parameters,
            cids,
            entries: BTreeMap::new(),
            routes: BTreeMap::new(),
            next_id: 0,
            limits,
            max_connections,
            idle_timeout,
            webtransport,
            early_data,
            retry,
            ecn,
            draining: false,
        })
    }

    fn receive(&mut self, datagram: &[u8], peer: SocketAddr, ecn: Option<QuicEcnCodepoint>) {
        let Ok(decoded) = Header::decode(datagram, LOCAL_CID_LEN) else {
            return;
        };
        let dcid = decoded.header.dcid().as_slice().to_vec();
        let id = match self.routes.get(&dcid).copied() {
            Some(id) => id,
            None => {
                if self.draining
                    || decoded.header.packet_type() != PacketType::Initial
                    || self.entries.len() >= self.max_connections
                {
                    return;
                }
                match self.create(&dcid, peer) {
                    Some(id) => id,
                    None => return,
                }
            }
        };
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        let now = Instant::now();
        entry.last_activity = now;
        let received = match ecn {
            Some(ecn) => {
                entry
                    .connection
                    .on_datagram_from_at_with_ecn(now, peer, datagram, Some(ecn))
            }
            None => entry.connection.receive_from_at(now, datagram, peer),
        };
        if let Err(error) = received {
            entry.close_quic(&error);
        }
    }

    fn create(&mut self, initial_dcid: &[u8], peer: SocketAddr) -> Option<u64> {
        let initial = ConnectionId::from_slice(initial_dcid).ok()?;
        let mut local = None;
        for _ in 0..8 {
            let candidate = self.cids.generate();
            if candidate.as_slice() == initial_dcid {
                continue;
            }
            if !self.routes.contains_key(candidate.as_slice()) {
                local = Some(candidate);
                break;
            }
        }
        let local = local?;
        let options = ServerOptions {
            early_data: self.early_data,
            retry: self.retry.clone(),
            peer_address: Some(peer),
        };
        let connection = if self.ecn.enabled() {
            Connection::new_server_with_config(
                Arc::clone(self.tls.config()),
                local,
                initial,
                self.parameters.clone(),
                options,
                ConnectionConfig {
                    ecn: EcnConfig::Enabled,
                    ..ConnectionConfig::default()
                },
            )
            .ok()?
        } else {
            Connection::new_server_with_options(
                Arc::clone(self.tls.config()),
                local,
                initial,
                self.parameters.clone(),
                options,
            )
            .ok()?
        };
        let id = self.next_id;
        self.next_id += 1;
        let mut entry = Entry::new(
            connection,
            peer,
            self.limits,
            self.webtransport.clone(),
            self.early_data,
        );
        let mut routes = vec![local.as_slice().to_vec()];
        if local.as_slice() != initial_dcid {
            routes.push(initial_dcid.to_vec());
        }
        for route in &routes {
            self.routes.insert(route.clone(), id);
        }
        entry.routes = routes;
        self.entries.insert(id, entry);
        Some(id)
    }

    fn begin_drain(&mut self) {
        self.draining = true;
        for entry in self.entries.values_mut() {
            let last_stream = entry.last_request_stream;
            let _ = entry.session.send_goaway(last_stream);
        }
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    async fn drive<S: Service>(&mut self, service: &S) {
        let draining = self.draining;
        let ids: Vec<u64> = self.entries.keys().copied().collect();
        for id in ids {
            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            if let Err(error) = entry.drive(service).await {
                match error {
                    DriveError::Quic(error) => entry.close_quic(&error),
                    DriveError::Session(error) => entry.close_session(&error),
                }
            }
            if draining && entry.connection.state() != State::Draining && entry.is_drain_complete()
            {
                entry.connection.close(0, b"graceful shutdown".to_vec());
            }
        }
    }

    async fn transmit(&mut self, socket: &UdpSocket) -> Result<(), ServerError> {
        let ecn = self.ecn;
        for entry in self.entries.values_mut() {
            let peer = entry.peer;
            for _ in 0..MAX_TRANSMITS_PER_ROUND {
                match next_transmit(&mut entry.connection, peer, ecn) {
                    Ok(Some((datagram, codepoint, address))) => {
                        let sent = match codepoint {
                            Some(codepoint) => {
                                socket
                                    .send_to_ecn(&datagram, address, to_io_ecn(codepoint))
                                    .await
                            }
                            None => socket.send_to(&datagram, address).await,
                        };
                        if sent.is_err() {
                            entry.failed = true;
                            break;
                        }
                        entry.last_activity = Instant::now();
                    }
                    Ok(None) => break,
                    Err(_) => {
                        entry.failed = true;
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn on_timer(&mut self, now: Instant) {
        for entry in self.entries.values_mut() {
            if entry.connection.state() != State::Draining {
                entry.connection.on_timeout(now);
            }
        }
    }

    fn wait_duration(&self, now: Instant) -> Duration {
        let mut deadline = now + MAX_WAIT;
        for entry in self.entries.values() {
            if let Some(timeout) = entry.connection.timeout() {
                deadline = deadline.min(timeout);
            }
            deadline = deadline.min(entry.last_activity + self.idle_timeout);
        }
        deadline
            .saturating_duration_since(now)
            .max(Duration::from_millis(1))
    }

    fn expire(&mut self, now: Instant) {
        for entry in self.entries.values_mut() {
            if entry.connection.state() == State::Draining {
                continue;
            }
            if now.duration_since(entry.last_activity) >= self.idle_timeout {
                entry.connection.close(0, b"idle timeout".to_vec());
            }
        }
        let finished: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.is_done())
            .map(|(id, _)| *id)
            .collect();
        for id in finished {
            if let Some(entry) = self.entries.remove(&id) {
                for route in entry.routes {
                    self.routes.remove(&route);
                }
            }
        }
    }
}

impl fmt::Debug for ConnectionTable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConnectionTable")
            .field("connections", &self.entries.len())
            .field("max_connections", &self.max_connections)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use silent_quic::EcnState;

    #[test]
    fn ecn_codepoints_roundtrip_between_crates() {
        let cases = [
            (0b00, IoEcnCodepoint::NotEct, QuicEcnCodepoint::NotEct),
            (0b01, IoEcnCodepoint::Ect1, QuicEcnCodepoint::Ect1),
            (0b10, IoEcnCodepoint::Ect0, QuicEcnCodepoint::Ect0),
            (0b11, IoEcnCodepoint::Ce, QuicEcnCodepoint::Ce),
        ];
        for (bits, io, quic) in cases {
            assert_eq!(io.bits(), bits);
            assert_eq!(quic.bits(), bits);
            assert_eq!(to_quic_ecn(io), quic);
            assert_eq!(to_io_ecn(quic), io);
        }
    }

    #[test]
    fn ecn_codepoints_ignore_upper_bits() {
        assert_eq!(
            to_quic_ecn(IoEcnCodepoint::from_bits(0b1111_0110)),
            QuicEcnCodepoint::Ect0
        );
        assert_eq!(
            to_io_ecn(QuicEcnCodepoint::from_bits(0b1111_1011)),
            IoEcnCodepoint::Ce
        );
    }

    #[test]
    fn disabled_ecn_config_marks_nothing() {
        let config = EcnConfig::Disabled;
        assert!(!config.enabled());
        let validation = silent_quic::EcnValidation::new(config);
        assert_eq!(validation.state(), EcnState::Disabled);
    }

    #[test]
    fn webtransport_enables_reset_stream_at_parameter() {
        assert!(transport_parameters(30_000, true).reset_stream_at);
        assert!(!transport_parameters(30_000, false).reset_stream_at);
    }
}
