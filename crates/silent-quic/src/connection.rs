//! Sans-io QUIC connection и handshake (RFC 9000, RFC 9001).

use crate::cid::{ConnectionId, ConnectionIdGenerator};
use crate::congestion::{CongestionController, CongestionControllerKind, CongestionStats};
use crate::crypto::{retry_tag, verify_retry_tag};
use crate::crypto::{InitialKeys, PacketProtector, Side};
use crate::ecn::{EcnCodepoint, EcnConfig, EcnState, EcnValidation};
use crate::error::{Error, Result};
use crate::frame::{
    AckFrame, AckRange, ConnectionCloseFrame, CryptoFrame, Direction, EcnCounts, Frame, Limits,
    MaxStreamDataFrame, MaxStreamsFrame, NewConnectionIdFrame, ResetStreamAtFrame,
    ResetStreamFrame, StopSendingFrame, StreamDataBlockedFrame, StreamFrame, StreamsBlockedFrame,
};
use crate::header::{
    Header, LongHeader, LongHeaderKind, PacketLayout, PacketType, RetryHeader, ShortHeader,
    QUIC_VERSION_1,
};
use crate::packet_number;
use crate::path::{NetworkPath, PathState, PATH_CHALLENGE_LEN};
use crate::recovery::{LossRecovery, SentFrame, SentPacket, TimeoutEvent};
use crate::retry::{RetryConfig, RetryTokenManager};
use crate::session::ClientSessionCache;
use crate::stream::{Stream, StreamId, StreamWrite, MAX_SEND_BUFFER};
use crate::tls::{self, Level};
use crate::transport_params::{PreferredAddress, TransportParameters};
use crate::varint;
use bytes::Bytes;
use rustls::pki_types::ServerName;
use rustls::quic::{self, HeaderProtectionKey, PacketKey};
use rustls::{ClientConfig, ServerConfig};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::{SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

pub const MAX_DATAGRAM_SIZE: usize = 1200;
pub const MAX_CRYPTO_CHUNK: usize = 1000;
pub const DEFAULT_PTO: Duration = Duration::from_millis(300);
const TAG_LEN: usize = 16;
const MAX_BUFFERED_CRYPTO: usize = 1024;
const MAX_CRYPTO_BUFFER_BYTES: usize = 256 * 1024;
const MAX_CRYPTO_GAP: u64 = 64 * 1024;
const MIN_ONE_RTT_PAYLOAD: usize = 32;
const AMPLIFICATION_FACTOR: u64 = 3;
const MAX_PENDING_PATH_RESPONSES: usize = 8;

pub type AddressedTransmit = (Vec<u8>, Option<EcnCodepoint>, SocketAddr);
type InnerTransmit = (Vec<u8>, Option<EcnCodepoint>, Option<SocketAddr>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathAdmission {
    Active,
    Adopt,
    Probe,
    Reject,
}

#[derive(Clone, Copy, Debug)]
enum PathFrame {
    Challenge([u8; PATH_CHALLENGE_LEN]),
    Response([u8; PATH_CHALLENGE_LEN]),
}
#[cfg(feature = "datagram")]
const MAX_DATAGRAM_QUEUE: usize = 64;
#[cfg(feature = "datagram")]
const MAX_DATAGRAM_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Client,
    Server,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Initial,
    Handshake,
    Established,
    Closing,
    Draining,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZeroRttPolicy {
    #[default]
    Disabled,
    SafeMethodsOnly,
    Allow,
}

pub type EarlyDataPolicy = ZeroRttPolicy;

impl ZeroRttPolicy {
    pub const fn enabled(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    /// RFC 9001 §4.6.1 допускает для QUIC только 0 или 2^32-1.
    pub const fn max_early_data_size(self) -> u32 {
        if self.enabled() {
            u32::MAX
        } else {
            0
        }
    }

    /// Транспорт не разбирает HTTP-метод; решение принимает прикладной слой.
    pub const fn accepts(self, safe_method: bool) -> bool {
        match self {
            Self::Disabled => false,
            Self::SafeMethodsOnly => safe_method,
            Self::Allow => true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServerOptions {
    pub early_data: ZeroRttPolicy,
    pub retry: Option<RetryConfig>,
    pub peer_address: Option<SocketAddr>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            early_data: ZeroRttPolicy::Disabled,
            retry: None,
            peer_address: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServerOptionsWithPreferredAddress {
    options: ServerOptions,
    preferred_address: Option<PreferredAddress>,
}

impl From<ServerOptions> for ServerOptionsWithPreferredAddress {
    fn from(options: ServerOptions) -> Self {
        Self {
            options,
            preferred_address: None,
        }
    }
}

impl ServerOptions {
    pub const fn zero_rtt(mut self, policy: ZeroRttPolicy) -> Self {
        self.early_data = policy;
        self
    }
    pub const fn zero_rtt_policy(&self) -> ZeroRttPolicy {
        self.early_data
    }

    pub const fn with_peer_address(mut self, address: SocketAddr) -> Self {
        self.peer_address = Some(address);
        self
    }

    pub fn with_preferred_address(
        self,
        ipv4: Option<SocketAddrV4>,
        ipv6: Option<SocketAddrV6>,
        connection_id: ConnectionId,
        stateless_reset_token: [u8; 16],
    ) -> ServerOptionsWithPreferredAddress {
        ServerOptionsWithPreferredAddress {
            options: self,
            preferred_address: Some(PreferredAddress::new(
                ipv4,
                ipv6,
                connection_id,
                stateless_reset_token,
            )),
        }
    }
}

struct ServerRetryState {
    manager: RetryTokenManager,
    original_dcid: ConnectionId,
    processed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionConfig {
    pub congestion_controller: CongestionControllerKind,
    pub ecn: EcnConfig,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            congestion_controller: CongestionControllerKind::NewReno,
            ecn: EcnConfig::Disabled,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionEvent {
    StreamOpened {
        id: StreamId,
        direction: Direction,
    },
    StreamReadable(StreamId),
    StreamWritable(StreamId),
    StreamFinished(StreamId),
    StreamReset {
        id: StreamId,
        code: u64,
    },
    StreamResetAt {
        id: StreamId,
        code: u64,
        reliable_size: u64,
    },
    StopSending {
        id: StreamId,
        code: u64,
    },
    StreamsAvailable {
        direction: Direction,
    },
    Datagram,
}

pub struct Connection {
    role: Role,
    state: State,
    local_cid: ConnectionId,
    remote_cid: Option<ConnectionId>,
    local_parameters: TransportParameters,
    peer_parameters: Option<TransportParameters>,
    tls: tls::Session,
    initial_local: PacketProtector,
    initial_remote: PacketProtector,
    handshake_keys: Option<quic::Keys>,
    one_rtt_keys: Option<quic::Keys>,
    packet_number: [u64; 3],
    largest_sent: [Option<u64>; 3],
    largest_acked: [Option<u64>; 3],
    largest_received: [Option<u64>; 3],
    largest_received_time: [Option<Instant>; 3],
    received: [BTreeSet<u64>; 3],
    ack_pending: [bool; 3],
    crypto_send: [Vec<u8>; 3],
    crypto_sent: [usize; 3],
    crypto_recv: [CryptoStream; 3],
    handshake_done_pending: bool,
    client_hello_checked: bool,
    pending_close: Option<(Level, ConnectionCloseFrame)>,
    peer_close: Option<ConnectionCloseFrame>,
    probe_pending: [usize; 3],
    retransmit: VecDeque<(usize, SentFrame)>,
    recovery: LossRecovery,
    congestion: CongestionController,
    ecn: EcnValidation,
    ecn_received: [EcnCounts; 3],
    ecn_feedback: bool,
    clock: Instant,
    pacing_deadline: Option<Instant>,
    address_validated: bool,
    bytes_received: u64,
    bytes_sent: u64,
    streams: BTreeMap<StreamId, Stream>,
    next_bidi: u64,
    next_uni: u64,
    peer_max_streams_bidi: u64,
    peer_max_streams_uni: u64,
    local_max_streams_bidi: u64,
    local_max_streams_uni: u64,
    send_max_data: u64,
    send_offset_total: u64,
    recv_max_data: u64,
    recv_data_total: u64,
    recv_read_total: u64,
    recv_window: u64,
    pending_max_data: Option<u64>,
    pending_max_streams: [Option<u64>; 2],
    pending_max_stream_data: BTreeMap<StreamId, u64>,
    pending_data_blocked: Option<u64>,
    pending_stream_data_blocked: BTreeMap<StreamId, u64>,
    pending_streams_blocked: [Option<u64>; 2],
    events: VecDeque<ConnectionEvent>,
    accept_bidi: VecDeque<StreamId>,
    accept_uni: VecDeque<StreamId>,
    send_datagrams: VecDeque<Vec<u8>>,
    #[cfg(feature = "datagram")]
    recv_datagrams: VecDeque<Vec<u8>>,
    dropped_datagrams: u64,
    cids_issued: u64,
    original_dcid: ConnectionId,
    initial_token: Bytes,
    retry_source_cid: Option<ConnectionId>,
    retry_count: u32,
    server_retry: Option<ServerRetryState>,
    pending_retry: Option<Vec<u8>>,
    peer_address: Option<SocketAddr>,
    active_path: Option<PathState>,
    probing_path: Option<PathState>,
    pending_path_responses: VecDeque<([u8; PATH_CHALLENGE_LEN], SocketAddr)>,
    preferred_probe_attempted: bool,
    local_cids: BTreeMap<u64, ConnectionId>,
    retired_local_cids: BTreeSet<u64>,
    peer_cids: BTreeMap<u64, ConnectionId>,
    peer_retire_prior_to: u64,
    pending_new_cids: VecDeque<NewConnectionIdFrame>,
    pending_retire_cids: VecDeque<u64>,
    current_cid_sequence: u64,
    remote_cid_sequence: u64,
    cid_generator: Option<ConnectionIdGenerator>,
    spare_cid_issued: bool,
    tls_server_config: Option<Arc<ServerConfig>>,
    early_data_policy: EarlyDataPolicy,
    zero_rtt_keys: Option<quic::DirectionalKeys>,
    early_peer_parameters: Option<TransportParameters>,
    early_active: bool,
    early_accepted: Option<bool>,
    early_streams: BTreeSet<StreamId>,
    early_data_sent: bool,
    early_data_received: bool,
    server_name: Option<String>,
    key_phase: bool,
    next_rtt_secrets: Option<quic::Secrets>,
    next_rtt_packet_keys: Option<quic::PacketKeySet>,
    prev_rtt_packet_keys: Option<(bool, quic::PacketKeySet)>,
    key_update_allowed: bool,
    key_update_remote: bool,
    key_update_first_pn: u64,
    key_update_count: u64,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("role", &self.role)
            .field("state", &self.state)
            .field("alpn", &self.alpn_protocol())
            .finish_non_exhaustive()
    }
}

impl Connection {
    pub fn new_client(
        config: Arc<ClientConfig>,
        server_name: ServerName<'static>,
        local_cid: ConnectionId,
        initial_dcid: ConnectionId,
        parameters: TransportParameters,
    ) -> Result<Self> {
        Self::new_client_with_config(
            config,
            server_name,
            local_cid,
            initial_dcid,
            parameters,
            ConnectionConfig::default(),
        )
    }

    pub fn new_client_with_config(
        config: Arc<ClientConfig>,
        server_name: ServerName<'static>,
        local_cid: ConnectionId,
        initial_dcid: ConnectionId,
        mut parameters: TransportParameters,
        connection_config: ConnectionConfig,
    ) -> Result<Self> {
        if parameters.preferred_address.is_some() {
            return Err(Error::InvalidTransportParameter(
                "client не должен присылать preferred_address",
            ));
        }
        parameters.initial_source_connection_id = Some(local_cid);
        let server_name_text = server_name.to_str().into_owned();
        let tls = tls::Session::client(config, server_name, &parameters)?;
        let mut connection = Self::new(
            Role::Client,
            tls,
            local_cid,
            Some(initial_dcid),
            initial_dcid,
            parameters,
            connection_config,
        )?;
        connection.server_name = Some(server_name_text);
        connection.pump_tls()?;
        connection.zero_rtt_keys = connection.tls.zero_rtt_keys();
        Ok(connection)
    }

    pub fn new_server(
        config: Arc<ServerConfig>,
        local_cid: ConnectionId,
        initial_dcid: ConnectionId,
        parameters: TransportParameters,
    ) -> Result<Self> {
        Self::new_server_with_config(
            config,
            local_cid,
            initial_dcid,
            parameters,
            ServerOptions::default(),
            ConnectionConfig::default(),
        )
    }

    pub fn new_server_with_options<O>(
        config: Arc<ServerConfig>,
        local_cid: ConnectionId,
        initial_dcid: ConnectionId,
        parameters: TransportParameters,
        options: O,
    ) -> Result<Self>
    where
        O: Into<ServerOptionsWithPreferredAddress>,
    {
        Self::new_server_with_config(
            config,
            local_cid,
            initial_dcid,
            parameters,
            options.into(),
            ConnectionConfig::default(),
        )
    }

    pub fn new_server_with_config<O>(
        config: Arc<ServerConfig>,
        local_cid: ConnectionId,
        initial_dcid: ConnectionId,
        mut parameters: TransportParameters,
        options: O,
        connection_config: ConnectionConfig,
    ) -> Result<Self>
    where
        O: Into<ServerOptionsWithPreferredAddress>,
    {
        let ServerOptionsWithPreferredAddress {
            options,
            preferred_address,
        } = options.into();
        let ServerOptions {
            early_data,
            retry,
            peer_address,
        } = options;
        let mut server_config = (*config).clone();
        server_config.max_early_data_size = early_data.max_early_data_size();
        let config = Arc::new(server_config);
        if let Some(preferred_address) = preferred_address {
            parameters.preferred_address = Some(preferred_address);
        }
        parameters.initial_source_connection_id = Some(local_cid);
        parameters.original_destination_connection_id = Some(initial_dcid);
        let tls = tls::Session::server(Arc::clone(&config), &parameters)?;
        let mut connection = Self::new(
            Role::Server,
            tls,
            local_cid,
            None,
            initial_dcid,
            parameters,
            connection_config,
        )?;
        connection.tls_server_config = Some(config);
        connection.early_data_policy = early_data;
        if let Some(address) = peer_address {
            connection.set_peer_address(address);
        }
        if let Some(retry) = retry {
            connection.server_retry = Some(ServerRetryState {
                manager: retry.manager(),
                original_dcid: initial_dcid,
                processed: false,
            });
        }
        Ok(connection)
    }

    fn new(
        role: Role,
        tls: tls::Session,
        local_cid: ConnectionId,
        remote_cid: Option<ConnectionId>,
        initial_dcid: ConnectionId,
        parameters: TransportParameters,
        connection_config: ConnectionConfig,
    ) -> Result<Self> {
        let keys = InitialKeys::derive(initial_dcid.as_slice())?;
        let (local_side, remote_side) = match role {
            Role::Client => (Side::Client, Side::Server),
            Role::Server => (Side::Server, Side::Client),
        };
        let local_max_streams_bidi = parameters.initial_max_streams_bidi.unwrap_or(0);
        let local_max_streams_uni = parameters.initial_max_streams_uni.unwrap_or(0);
        let recv_max_data = parameters.initial_max_data.unwrap_or(0);
        let cid_generator = if local_cid.is_empty() {
            None
        } else {
            ConnectionIdGenerator::new(cid_seed(&local_cid), local_cid.len()).ok()
        };
        Ok(Self {
            role,
            state: State::Initial,
            local_cid,
            remote_cid,
            local_parameters: parameters,
            peer_parameters: None,
            tls,
            initial_local: PacketProtector::new(keys.get(local_side))?,
            initial_remote: PacketProtector::new(keys.get(remote_side))?,
            handshake_keys: None,
            one_rtt_keys: None,
            packet_number: [0; 3],
            largest_sent: [None; 3],
            largest_acked: [None; 3],
            largest_received: [None; 3],
            largest_received_time: [None; 3],
            received: [BTreeSet::new(), BTreeSet::new(), BTreeSet::new()],
            ack_pending: [false; 3],
            crypto_send: [Vec::new(), Vec::new(), Vec::new()],
            crypto_sent: [0; 3],
            crypto_recv: [
                CryptoStream::default(),
                CryptoStream::default(),
                CryptoStream::default(),
            ],
            handshake_done_pending: false,
            client_hello_checked: role != Role::Server,
            pending_close: None,
            peer_close: None,
            probe_pending: [0; 3],
            retransmit: VecDeque::new(),
            recovery: LossRecovery::new(),
            congestion: CongestionController::new_with_kind(
                connection_config.congestion_controller,
                MAX_DATAGRAM_SIZE,
            ),
            ecn: EcnValidation::new(connection_config.ecn),
            ecn_received: [EcnCounts::ZERO; 3],
            ecn_feedback: false,
            clock: Instant::now(),
            pacing_deadline: None,
            address_validated: role == Role::Client,
            bytes_received: 0,
            bytes_sent: 0,
            streams: BTreeMap::new(),
            next_bidi: 0,
            next_uni: 0,
            peer_max_streams_bidi: 0,
            peer_max_streams_uni: 0,
            local_max_streams_bidi,
            local_max_streams_uni,
            send_max_data: 0,
            send_offset_total: 0,
            recv_max_data,
            recv_data_total: 0,
            recv_read_total: 0,
            recv_window: recv_max_data,
            pending_max_data: None,
            pending_max_streams: [None, None],
            pending_max_stream_data: BTreeMap::new(),
            pending_data_blocked: None,
            pending_stream_data_blocked: BTreeMap::new(),
            pending_streams_blocked: [None, None],
            events: VecDeque::new(),
            accept_bidi: VecDeque::new(),
            accept_uni: VecDeque::new(),
            send_datagrams: VecDeque::new(),
            #[cfg(feature = "datagram")]
            recv_datagrams: VecDeque::new(),
            dropped_datagrams: 0,
            cids_issued: 1,
            original_dcid: initial_dcid,
            initial_token: Bytes::new(),
            retry_source_cid: None,
            retry_count: 0,
            server_retry: None,
            pending_retry: None,
            peer_address: None,
            active_path: None,
            probing_path: None,
            pending_path_responses: VecDeque::new(),
            preferred_probe_attempted: false,
            local_cids: BTreeMap::from([(0, local_cid)]),
            retired_local_cids: BTreeSet::new(),
            peer_cids: BTreeMap::new(),
            peer_retire_prior_to: 0,
            pending_new_cids: VecDeque::new(),
            pending_retire_cids: VecDeque::new(),
            current_cid_sequence: 0,
            remote_cid_sequence: 0,
            cid_generator,
            spare_cid_issued: false,
            tls_server_config: None,
            early_data_policy: EarlyDataPolicy::Disabled,
            zero_rtt_keys: None,
            early_peer_parameters: None,
            early_active: false,
            early_accepted: None,
            early_streams: BTreeSet::new(),
            early_data_sent: false,
            early_data_received: false,
            server_name: None,
            key_phase: false,
            next_rtt_secrets: None,
            next_rtt_packet_keys: None,
            prev_rtt_packet_keys: None,
            key_update_allowed: true,
            key_update_remote: false,
            key_update_first_pn: 0,
            key_update_count: 0,
        })
    }

    pub const fn role(&self) -> Role {
        self.role
    }

    pub const fn state(&self) -> State {
        self.state
    }

    pub const fn local_cid(&self) -> ConnectionId {
        self.local_cid
    }

    pub const fn remote_cid(&self) -> Option<ConnectionId> {
        self.remote_cid
    }

    pub const fn local_parameters(&self) -> &TransportParameters {
        &self.local_parameters
    }

    pub const fn peer_parameters(&self) -> Option<&TransportParameters> {
        self.peer_parameters.as_ref()
    }

    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.tls.alpn_protocol()
    }

    pub const fn peer_close(&self) -> Option<&ConnectionCloseFrame> {
        self.peer_close.as_ref()
    }

    pub fn poll_event(&mut self) -> Option<ConnectionEvent> {
        self.events.pop_front()
    }

    pub fn open_bidi(&mut self) -> Result<StreamId> {
        self.open_stream(Direction::Bidi)
    }

    pub fn open_uni(&mut self) -> Result<StreamId> {
        self.open_stream(Direction::Uni)
    }

    pub fn accept_bidi(&mut self) -> Option<StreamId> {
        self.accept_bidi.pop_front()
    }

    pub fn accept_uni(&mut self) -> Option<StreamId> {
        self.accept_uni.pop_front()
    }

    pub fn stream(&self, id: StreamId) -> Option<&Stream> {
        self.streams.get(&id)
    }

    pub fn stream_count(&self) -> usize {
        self.streams.len()
    }

    pub const fn send_window(&self) -> u64 {
        self.send_max_data.saturating_sub(self.send_offset_total)
    }

    pub const fn recv_window(&self) -> u64 {
        self.recv_max_data.saturating_sub(self.recv_data_total)
    }

    pub const fn dropped_datagrams(&self) -> u64 {
        self.dropped_datagrams
    }

    pub const fn bytes_sent(&self) -> u64 {
        self.bytes_sent
    }

    pub const fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    pub const fn address_validated(&self) -> bool {
        self.address_validated
    }

    pub const fn retry_count(&self) -> u32 {
        self.retry_count
    }

    pub const fn key_phase(&self) -> bool {
        self.key_phase
    }

    pub const fn key_update_count(&self) -> u64 {
        self.key_update_count
    }

    pub const fn zero_rtt_policy(&self) -> ZeroRttPolicy {
        self.early_data_policy
    }

    pub fn zero_rtt_capable(&self) -> bool {
        self.role == Role::Client && self.zero_rtt_keys.is_some() && self.one_rtt_keys.is_none()
    }

    pub fn early_data_allowed_for(&self, safe_method: bool) -> bool {
        self.early_data_policy.accepts(safe_method)
    }

    pub fn early_data_available(&self) -> bool {
        self.role == Role::Client
            && self.zero_rtt_keys.is_some()
            && self.one_rtt_keys.is_none()
            && self.early_active
    }

    pub const fn early_data_accepted(&self) -> Option<bool> {
        self.early_accepted
    }

    pub const fn early_data_sent(&self) -> bool {
        self.early_data_sent
    }

    pub const fn early_data_received(&self) -> bool {
        self.early_data_received
    }

    pub fn is_early_stream(&self, id: StreamId) -> bool {
        self.early_streams.contains(&id)
    }

    pub fn reject_early_data(&mut self) {
        if self.role == Role::Server {
            self.tls.reject_early_data();
            self.zero_rtt_keys = None;
        }
    }

    pub fn save_session(&self, cache: &ClientSessionCache, alpn: &[u8]) -> Result<()> {
        if self.role != Role::Client || self.state != State::Established {
            return Err(Error::InvalidState(
                "сессию можно сохранить только после handshake",
            ));
        }
        let server_name = self
            .server_name
            .as_deref()
            .ok_or(Error::InvalidState("неизвестно имя сервера"))?;
        let parameters = self
            .peer_parameters
            .clone()
            .ok_or(Error::InvalidState("нет transport parameters сервера"))?;
        if self
            .alpn_protocol()
            .is_some_and(|negotiated| negotiated != alpn)
        {
            return Err(Error::InvalidState("ALPN сессии не совпадает"));
        }
        cache.insert(server_name, alpn, parameters, Instant::now());
        Ok(())
    }

    pub fn resume_early_data(&mut self, cache: &ClientSessionCache, alpn: &[u8]) -> Result<bool> {
        if self.role != Role::Client || self.state == State::Established {
            return Err(Error::InvalidState("0-RTT доступен только клиенту"));
        }
        if self.zero_rtt_keys.is_none() {
            return Ok(false);
        }
        let Some(server_name) = self.server_name.clone() else {
            return Ok(false);
        };
        let Some(session) = cache.take(&server_name, alpn, Instant::now()) else {
            return Ok(false);
        };
        self.enable_early_data(session.parameters())?;
        Ok(true)
    }

    pub fn enable_early_data(&mut self, remembered: &TransportParameters) -> Result<()> {
        if self.role != Role::Client {
            return Err(Error::InvalidState("0-RTT доступен только клиенту"));
        }
        if self.state == State::Established || self.one_rtt_keys.is_some() {
            return Err(Error::InvalidState("рукопожатие уже завершено"));
        }
        if self.zero_rtt_keys.is_none() {
            return Err(Error::InvalidState("нет 0-RTT ключей"));
        }
        self.send_max_data = remembered.initial_max_data.unwrap_or(0);
        self.peer_max_streams_bidi = remembered.initial_max_streams_bidi.unwrap_or(0);
        self.peer_max_streams_uni = remembered.initial_max_streams_uni.unwrap_or(0);
        self.early_peer_parameters = Some(remembered.clone());
        self.early_active = true;
        Ok(())
    }

    /// Явно задаёт активный адрес пира без PATH_CHALLENGE (single-path режим).
    pub fn set_peer_address(&mut self, address: SocketAddr) {
        self.peer_address = Some(address);
        let validated = self.address_validated;
        let now = self.clock;
        match self.active_path.as_mut() {
            Some(path) if path.remote() == address => {}
            Some(_) => {
                self.active_path = Some(PathState::new(NetworkPath::new(address), validated, now));
                self.probing_path = None;
                self.pending_path_responses
                    .retain(|(_, peer)| *peer == address);
            }
            None => {
                self.active_path = Some(PathState::new(NetworkPath::new(address), validated, now));
            }
        }
    }

    pub fn peer_address(&self) -> Option<SocketAddr> {
        self.active_path
            .as_ref()
            .map(PathState::remote)
            .or(self.peer_address)
    }

    pub fn set_local_address(&mut self, address: SocketAddr) {
        if let Some(path) = self.active_path.as_mut() {
            path.set_local(Some(address));
        }
        if let Some(path) = self.probing_path.as_mut() {
            path.set_local(Some(address));
        }
    }

    pub fn active_path(&self) -> Option<&PathState> {
        self.active_path.as_ref()
    }

    pub fn probing_path(&self) -> Option<&PathState> {
        self.probing_path.as_ref()
    }

    /// Пакеты с нового адреса отбрасываются при `disable_active_migration`,
    /// включая NAT rebinding (консервативная политика безопасности).
    pub fn path_migration_disabled(&self) -> bool {
        self.peer_parameters
            .as_ref()
            .is_some_and(|parameters| parameters.disable_active_migration)
    }

    pub fn peer_preferred_address(&self) -> Option<&crate::transport_params::PreferredAddress> {
        self.peer_parameters.as_ref()?.preferred_address.as_ref()
    }

    pub fn preferred_address(&self) -> Option<SocketAddr> {
        self.peer_preferred_address()?.socket_address()
    }

    pub fn is_migrating_to_preferred(&self) -> bool {
        let Some(preferred) = self.preferred_address() else {
            return false;
        };
        self.probing_path
            .as_ref()
            .is_some_and(|path| path.remote() == preferred)
    }

    pub const fn cids_issued(&self) -> u64 {
        self.cids_issued
    }

    pub const fn local_cid_sequence(&self) -> u64 {
        self.current_cid_sequence
    }

    pub const fn remote_cid_sequence(&self) -> u64 {
        self.remote_cid_sequence
    }

    pub fn retired_local_cids(&self) -> impl Iterator<Item = u64> + '_ {
        self.retired_local_cids.iter().copied()
    }

    /// Явно запускает probe нового адреса в Established (RFC 9000 §9).
    pub fn probe_path(&mut self, address: SocketAddr) -> Result<()> {
        self.probe_path_inner(address, false)
    }

    fn probe_path_inner(&mut self, address: SocketAddr, preferred: bool) -> Result<()> {
        if self.state != State::Established || self.one_rtt_keys.is_none() {
            return Err(Error::InvalidState("миграция доступна в Established"));
        }
        if !preferred && self.path_migration_disabled() {
            return Err(Error::InvalidState("peer запретил активную миграцию"));
        }
        if self
            .active_path
            .as_ref()
            .is_some_and(|path| path.remote() == address)
        {
            return Ok(());
        }
        if self.probing_path.is_some() {
            return Ok(());
        }
        let data = random_path_challenge()?;
        let now = self.clock;
        let mut path = PathState::new(NetworkPath::new(address), false, now);
        path.set_challenge(now, data);
        self.probing_path = Some(path);
        Ok(())
    }

    fn maybe_probe_preferred_address(&mut self) -> Result<()> {
        if self.role != Role::Client
            || self.state != State::Established
            || self.one_rtt_keys.is_none()
            || self.preferred_probe_attempted
        {
            return Ok(());
        }
        let Some(preferred) = self.preferred_address() else {
            return Ok(());
        };
        self.preferred_probe_attempted = true;
        self.probe_path_inner(preferred, true)
    }

    pub fn initiate_key_update(&mut self) -> Result<()> {
        if self.state != State::Established || self.one_rtt_keys.is_none() {
            return Err(Error::InvalidState("Key Update доступен в Established"));
        }
        if !self.key_update_allowed {
            return Err(Error::KeyUpdate("предыдущий Key Update не подтверждён"));
        }
        let phase = !self.key_phase;
        self.perform_key_update(phase, false)
    }

    pub const fn congestion_controller_kind(&self) -> CongestionControllerKind {
        self.congestion.kind()
    }

    pub fn congestion_stats(&self) -> CongestionStats {
        self.congestion.stats()
    }

    pub const fn ecn_state(&self) -> EcnState {
        self.ecn.state()
    }

    pub const fn ecn_enabled(&self) -> bool {
        self.ecn.config().enabled()
    }

    pub fn ecn_counts(&self) -> EcnCounts {
        self.ecn_received
            .iter()
            .copied()
            .fold(EcnCounts::ZERO, EcnCounts::saturating_add)
    }

    pub fn ecn_counts_for(&self, level: Level) -> EcnCounts {
        self.ecn_received
            .get(level.index())
            .copied()
            .unwrap_or(EcnCounts::ZERO)
    }

    pub const fn congestion_window(&self) -> u64 {
        self.congestion.cwnd()
    }

    pub const fn slow_start_threshold(&self) -> u64 {
        self.congestion.ssthresh()
    }

    pub const fn bytes_in_flight(&self) -> u64 {
        self.congestion.bytes_in_flight()
    }

    pub const fn pto_count(&self) -> u32 {
        self.recovery.pto_count()
    }

    pub fn latest_rtt(&self) -> Option<Duration> {
        self.recovery.rtt().latest_rtt()
    }

    pub fn min_rtt(&self) -> Option<Duration> {
        self.recovery.rtt().min_rtt()
    }

    pub fn smoothed_rtt(&self) -> Duration {
        self.recovery.rtt().smoothed_rtt()
    }

    pub fn rttvar(&self) -> Duration {
        self.recovery.rtt().rttvar()
    }

    pub fn write_stream(&mut self, id: StreamId, data: &[u8], fin: bool) -> Result<StreamWrite> {
        let connection_credit = self.send_window();
        let stream = self
            .streams
            .get_mut(&id)
            .ok_or(Error::InvalidStream(id.raw()))?;
        let send = stream.send.as_mut().ok_or(Error::StreamNotWritable)?;
        let result = send.write(data, fin, connection_credit);
        self.send_offset_total += result.accepted as u64;
        if result.blocked {
            if send.max_data <= send.offset {
                self.pending_stream_data_blocked.insert(id, send.max_data);
            }
            if connection_credit == 0 {
                self.pending_data_blocked = Some(self.send_max_data);
            }
        }
        Ok(result)
    }

    pub fn read_stream(&mut self, id: StreamId, buf: &mut [u8]) -> Result<(usize, bool)> {
        let (len, finished) = {
            let stream = self
                .streams
                .get_mut(&id)
                .ok_or(Error::InvalidStream(id.raw()))?;
            let recv = stream.recv.as_mut().ok_or(Error::StreamNotReadable)?;
            if let Some(code) = recv.reset {
                if let Some(limit) = recv.reset_reliable_size {
                    if recv.read_offset >= limit
                        || (recv.available() == 0 && recv.received >= limit)
                    {
                        return Err(Error::StreamReset(code));
                    }
                    if recv.available() == 0 {
                        return Ok((0, false));
                    }
                } else {
                    return Err(Error::StreamReset(code));
                }
            }
            let len = recv.read(buf);
            (len, recv.is_finished() || recv.reliable_reset_complete())
        };
        if len == 0 && !finished {
            return Ok((0, false));
        }
        self.recv_read_total += len as u64;
        if self.recv_max_data.saturating_sub(self.recv_data_total) < self.recv_window / 2 {
            let limit = self
                .recv_data_total
                .max(self.recv_read_total.saturating_add(self.recv_window));
            if limit > self.recv_max_data {
                self.recv_max_data = limit;
                self.pending_max_data = Some(limit);
            }
        }
        let mut readable_left = false;
        if let Some(stream) = self.streams.get_mut(&id) {
            if let Some(recv) = stream.recv.as_mut() {
                if let Some(limit) = recv.grant() {
                    self.pending_max_stream_data.insert(id, limit);
                }
                readable_left = recv.available() > 0;
                if finished && !recv.fin_emitted {
                    recv.fin_emitted = true;
                    self.events.push_back(ConnectionEvent::StreamFinished(id));
                }
            }
        }
        if readable_left {
            self.events.push_back(ConnectionEvent::StreamReadable(id));
        }
        if finished {
            self.maybe_release_stream_credit(id);
        }
        Ok((len, finished))
    }

    pub fn reset_stream(&mut self, id: StreamId, code: u64) -> Result<()> {
        let stream = self
            .streams
            .get_mut(&id)
            .ok_or(Error::InvalidStream(id.raw()))?;
        let send = stream.send.as_mut().ok_or(Error::StreamNotWritable)?;
        if send.fin_sent || send.reset_sent {
            return Ok(());
        }
        send.reset = Some(code);
        send.reset_reliable_size = None;
        send.reset_sent = false;
        send.buffer.clear();
        Ok(())
    }

    pub fn reset_stream_at(&mut self, id: StreamId, code: u64, reliable_size: u64) -> Result<()> {
        if !self
            .peer_parameters
            .as_ref()
            .is_some_and(|parameters| parameters.reset_stream_at)
        {
            return Err(Error::ProtocolViolation("reset_stream_at не согласован"));
        }
        let stream = self
            .streams
            .get_mut(&id)
            .ok_or(Error::InvalidStream(id.raw()))?;
        let send = stream.send.as_mut().ok_or(Error::StreamNotWritable)?;
        if send.fin_sent {
            return Err(Error::StreamState("поток уже завершён"));
        }
        let final_size = send.offset;
        if reliable_size > final_size {
            return Err(Error::StreamState("reliable_size больше final_size"));
        }
        if let Some(existing_code) = send.reset {
            if existing_code != code {
                return Err(Error::StreamState("изменён код сброса потока"));
            }
            if let Some(existing_limit) = send.reset_reliable_size {
                if reliable_size > existing_limit {
                    return Err(Error::StreamState("reliable_size увеличился"));
                }
            } else {
                return Ok(());
            }
        }
        send.reset = Some(code);
        send.reset_reliable_size = Some(reliable_size);
        send.reset_sent = false;
        send.fin = false;
        let keep = usize::try_from(reliable_size.saturating_sub(send.sent)).unwrap_or(usize::MAX);
        send.buffer.truncate(keep);
        Ok(())
    }

    pub fn stop_sending(&mut self, id: StreamId, code: u64) -> Result<()> {
        let stream = self
            .streams
            .get_mut(&id)
            .ok_or(Error::InvalidStream(id.raw()))?;
        let recv = stream.recv.as_mut().ok_or(Error::StreamNotReadable)?;
        if recv.reset.is_some() || recv.is_finished() {
            return Ok(());
        }
        recv.stop(code);
        self.maybe_release_stream_credit(id);
        Ok(())
    }

    #[cfg(feature = "datagram")]
    pub fn send_datagram(&mut self, data: &[u8]) -> Result<()> {
        if self.state != State::Established {
            return Err(Error::InvalidState("датаграммы доступны в Established"));
        }
        let max_frame_size = self
            .peer_parameters
            .as_ref()
            .and_then(|parameters| parameters.max_datagram_frame_size)
            .unwrap_or(0);
        let encoded = 1 + varint::encoded_len(data.len() as u64) + data.len();
        if max_frame_size == 0 {
            return Err(Error::DatagramNotSupported);
        }
        if encoded as u64 > max_frame_size || encoded > self.max_payload_size() {
            return Err(Error::DatagramTooLarge);
        }
        let queued: usize = self.send_datagrams.iter().map(Vec::len).sum();
        if self.send_datagrams.len() >= MAX_DATAGRAM_QUEUE
            || queued.saturating_add(data.len()) > MAX_DATAGRAM_BYTES
        {
            return Err(Error::DatagramQueueFull);
        }
        self.send_datagrams.push_back(data.to_vec());
        Ok(())
    }

    #[cfg(not(feature = "datagram"))]
    pub fn send_datagram(&mut self, _data: &[u8]) -> Result<()> {
        Err(Error::DatagramNotSupported)
    }

    #[cfg(feature = "datagram")]
    pub fn recv_datagram(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        let Some(datagram) = self.recv_datagrams.pop_front() else {
            return Ok(None);
        };
        if datagram.len() > buf.len() {
            return Err(Error::DatagramTooLarge);
        }
        buf[..datagram.len()].copy_from_slice(&datagram);
        Ok(Some(datagram.len()))
    }

    #[cfg(not(feature = "datagram"))]
    pub fn recv_datagram(&mut self, _buf: &mut [u8]) -> Result<Option<usize>> {
        Ok(None)
    }

    pub fn receive(&mut self, datagram: &[u8]) -> Result<()> {
        self.receive_at(Instant::now(), datagram)
    }

    pub fn receive_from(&mut self, datagram: &[u8], peer: SocketAddr) -> Result<()> {
        self.on_datagram_from_at(Instant::now(), peer, datagram)
    }

    pub fn receive_from_at(
        &mut self,
        now: Instant,
        datagram: &[u8],
        peer: SocketAddr,
    ) -> Result<()> {
        self.on_datagram_from_at(now, peer, datagram)
    }

    pub fn on_datagram_from(&mut self, peer: SocketAddr, datagram: &[u8]) -> Result<()> {
        self.on_datagram_from_at(Instant::now(), peer, datagram)
    }

    /// Приём датаграммы с адресом источника: новый адрес валидируется через
    /// PATH_CHALLENGE, активный путь меняется только после PATH_RESPONSE.
    pub fn on_datagram_from_at(
        &mut self,
        now: Instant,
        peer: SocketAddr,
        datagram: &[u8],
    ) -> Result<()> {
        self.receive_datagram(now, Some(peer), datagram, None)
    }

    pub fn on_datagram_from_at_with_ecn(
        &mut self,
        now: Instant,
        peer: SocketAddr,
        datagram: &[u8],
        ecn: Option<EcnCodepoint>,
    ) -> Result<()> {
        self.receive_datagram(now, Some(peer), datagram, ecn)
    }

    pub fn on_datagram_received(
        &mut self,
        datagram: &[u8],
        ecn: Option<EcnCodepoint>,
    ) -> Result<()> {
        self.receive_at_with_ecn(Instant::now(), datagram, ecn)
    }

    pub fn on_datagram_received_at(
        &mut self,
        now: Instant,
        datagram: &[u8],
        ecn: Option<EcnCodepoint>,
    ) -> Result<()> {
        self.receive_at_with_ecn(now, datagram, ecn)
    }

    pub fn receive_at(&mut self, now: Instant, datagram: &[u8]) -> Result<()> {
        self.receive_at_with_ecn(now, datagram, None)
    }

    pub fn receive_at_with_ecn(
        &mut self,
        now: Instant,
        datagram: &[u8],
        ecn: Option<EcnCodepoint>,
    ) -> Result<()> {
        self.receive_datagram(now, None, datagram, ecn)
    }

    fn receive_datagram(
        &mut self,
        now: Instant,
        source: Option<SocketAddr>,
        datagram: &[u8],
        ecn: Option<EcnCodepoint>,
    ) -> Result<()> {
        if now > self.clock {
            self.clock = now;
        }
        if self.state == State::Draining {
            return Ok(());
        }
        let received_len = datagram.len() as u64;
        let admission = match source {
            Some(address) => self.path_admission(address),
            None => PathAdmission::Active,
        };
        if admission == PathAdmission::Reject {
            return Ok(());
        }
        if admission == PathAdmission::Adopt {
            if let Some(address) = source {
                self.adopt_path(now, address);
            }
        }
        let outcome = self.process_datagram(datagram, ecn, source);
        if outcome.is_ok() {
            self.finish_receive_path(now, source, received_len, admission)?;
        }
        outcome
    }

    fn process_datagram(
        &mut self,
        datagram: &[u8],
        ecn: Option<EcnCodepoint>,
        source: Option<SocketAddr>,
    ) -> Result<()> {
        let mut datagram = datagram.to_vec();
        let mut offset = 0;
        while offset < datagram.len() {
            let decoded = Header::decode(&datagram[offset..], self.local_cid.len())?;
            if let Header::Retry(retry) = &decoded.header {
                self.handle_retry(&datagram[offset..], retry)?;
                break;
            }
            if matches!(decoded.header, Header::VersionNegotiation(_)) {
                break;
            }
            if self.should_send_retry(&decoded.header) {
                self.send_retry(&decoded.header)?;
                break;
            }
            self.validate_retry_token(&decoded.header)?;
            let Some(packet_len) = decoded_packet_length(&decoded, datagram.len() - offset)? else {
                break;
            };
            let end = offset
                .checked_add(packet_len)
                .ok_or(Error::LengthExceedsPacket)?;
            if packet_len == 0 || end > datagram.len() {
                return Err(Error::LengthExceedsPacket);
            }
            self.process_packet(&mut datagram[offset..end], ecn, source)?;
            offset = end;
            if self.state == State::Draining {
                break;
            }
        }
        Ok(())
    }

    fn path_admission(&self, source: SocketAddr) -> PathAdmission {
        let Some(active) = self.active_path.as_ref() else {
            return PathAdmission::Adopt;
        };
        if active.remote() == source {
            return PathAdmission::Active;
        }
        if self
            .probing_path
            .as_ref()
            .is_some_and(|path| path.remote() == source)
        {
            return PathAdmission::Active;
        }
        if self.probing_path.is_some() {
            return PathAdmission::Reject;
        }
        if self.state != State::Established || self.path_migration_disabled() {
            return PathAdmission::Reject;
        }
        PathAdmission::Probe
    }

    fn adopt_path(&mut self, now: Instant, source: SocketAddr) {
        self.peer_address = Some(source);
        let validated = self.address_validated;
        self.active_path = Some(PathState::new(NetworkPath::new(source), validated, now));
    }

    fn finish_receive_path(
        &mut self,
        now: Instant,
        source: Option<SocketAddr>,
        received_len: u64,
        admission: PathAdmission,
    ) -> Result<()> {
        if let Some(address) = source {
            match admission {
                PathAdmission::Probe => self.start_probe(now, address, received_len)?,
                PathAdmission::Active | PathAdmission::Adopt => {
                    if let Some(path) = self.path_mut(address) {
                        path.record_received(received_len);
                    }
                }
                PathAdmission::Reject => {}
            }
        }
        if self.role == Role::Server && !self.address_validated {
            self.bytes_received = self.bytes_received.saturating_add(received_len);
        }
        Ok(())
    }

    fn start_probe(&mut self, now: Instant, address: SocketAddr, received_len: u64) -> Result<()> {
        if self.probing_path.is_some() {
            return Ok(());
        }
        let data = random_path_challenge()?;
        let mut path = PathState::new(NetworkPath::new(address), false, now);
        path.record_received(received_len);
        path.set_challenge(now, data);
        self.probing_path = Some(path);
        Ok(())
    }

    fn path_mut(&mut self, address: SocketAddr) -> Option<&mut PathState> {
        if self
            .active_path
            .as_ref()
            .is_some_and(|path| path.remote() == address)
        {
            return self.active_path.as_mut();
        }
        if self
            .probing_path
            .as_ref()
            .is_some_and(|path| path.remote() == address)
        {
            return self.probing_path.as_mut();
        }
        None
    }

    fn should_send_retry(&self, header: &Header) -> bool {
        if self.role != Role::Server || self.state != State::Initial {
            return false;
        }
        let Some(state) = self.server_retry.as_ref() else {
            return false;
        };
        if state.processed {
            return false;
        }
        match header {
            Header::Long(header) => {
                header.kind == LongHeaderKind::Initial && header.token.is_empty()
            }
            _ => false,
        }
    }

    fn send_retry(&mut self, header: &Header) -> Result<()> {
        let Header::Long(initial) = header else {
            return Ok(());
        };
        let Some(state) = self.server_retry.as_ref() else {
            return Ok(());
        };
        let token = state.manager.generate(
            &state.original_dcid,
            self.peer_address.as_ref(),
            SystemTime::now(),
        )?;
        let retry_header = RetryHeader {
            version: QUIC_VERSION_1,
            dcid: initial.scid,
            scid: self.local_cid,
            token: Bytes::from(token),
            integrity_tag: [0_u8; 16],
        };
        let mut packet = Vec::new();
        retry_header.encode(&mut packet)?;
        packet.truncate(
            packet
                .len()
                .saturating_sub(crate::header::RETRY_INTEGRITY_TAG_LEN),
        );
        let tag = retry_tag(state.original_dcid.as_slice(), &packet)?;
        packet.extend_from_slice(&tag);
        self.pending_retry = Some(packet);
        self.retry_source_cid = Some(self.local_cid);
        self.rederive_initial_keys(self.local_cid)?;
        self.local_parameters.retry_source_connection_id = Some(self.local_cid);
        self.rebuild_server_tls()?;
        Ok(())
    }

    fn validate_retry_token(&mut self, header: &Header) -> Result<()> {
        let Some(state) = self.server_retry.as_ref() else {
            return Ok(());
        };
        if state.processed {
            return Ok(());
        }
        let Header::Long(initial) = header else {
            return Ok(());
        };
        if initial.kind != LongHeaderKind::Initial || initial.token.is_empty() {
            return Ok(());
        }
        let odcid = state.manager.validate(
            &initial.token,
            self.peer_address.as_ref(),
            SystemTime::now(),
        )?;
        if odcid != state.original_dcid {
            return Err(Error::InvalidToken);
        }
        if initial.dcid != self.local_cid {
            return Err(Error::InvalidToken);
        }
        let Some(state) = self.server_retry.as_mut() else {
            return Ok(());
        };
        state.processed = true;
        self.address_validated = true;
        self.validate_active_path();
        Ok(())
    }

    fn rederive_initial_keys(&mut self, dcid: ConnectionId) -> Result<()> {
        let keys = InitialKeys::derive(dcid.as_slice())?;
        let (local_side, remote_side) = match self.role {
            Role::Client => (Side::Client, Side::Server),
            Role::Server => (Side::Server, Side::Client),
        };
        self.initial_local = PacketProtector::new(keys.get(local_side))?;
        self.initial_remote = PacketProtector::new(keys.get(remote_side))?;
        Ok(())
    }

    fn rebuild_server_tls(&mut self) -> Result<()> {
        let Some(config) = self.tls_server_config.as_ref() else {
            return Ok(());
        };
        self.tls = tls::Session::server(Arc::clone(config), &self.local_parameters)?;
        self.crypto_send = [Vec::new(), Vec::new(), Vec::new()];
        self.crypto_sent = [0; 3];
        self.crypto_recv = [
            CryptoStream::default(),
            CryptoStream::default(),
            CryptoStream::default(),
        ];
        self.client_hello_checked = false;
        Ok(())
    }

    fn handle_retry(&mut self, packet: &[u8], retry: &RetryHeader) -> Result<()> {
        if self.role != Role::Client || self.state != State::Initial {
            return Ok(());
        }
        if self.retry_count > 0 || retry.token.is_empty() {
            return Ok(());
        }
        if retry.scid.is_empty() {
            return Err(Error::InvalidRetryPacket);
        }
        verify_retry_tag(self.original_dcid.as_slice(), packet)?;
        self.remote_cid = Some(retry.scid);
        self.retry_source_cid = Some(retry.scid);
        self.initial_token = retry.token.clone();
        self.retry_count = self.retry_count.saturating_add(1);
        self.rederive_initial_keys(retry.scid)?;
        self.reset_initial_space();
        self.zero_rtt_keys = None;
        self.early_active = false;
        Ok(())
    }

    fn reset_initial_space(&mut self) {
        let space = Level::Initial.index();
        self.packet_number[space] = 0;
        self.largest_sent[space] = None;
        self.largest_acked[space] = None;
        self.largest_received[space] = None;
        self.largest_received_time[space] = None;
        self.received[space].clear();
        self.ack_pending[space] = false;
        self.crypto_sent[space] = 0;
        self.probe_pending[space] = 0;
        self.retransmit.retain(|(entry, _)| *entry != space);
    }

    pub fn poll_transmit(&mut self) -> Result<Option<Vec<u8>>> {
        self.poll_transmit_at(Instant::now())
    }

    pub fn poll_transmit_at(&mut self, now: Instant) -> Result<Option<Vec<u8>>> {
        Ok(self
            .poll_transmit_inner(now, false)?
            .map(|(datagram, _, _)| datagram))
    }

    /// Возвращает датаграмму и адрес получателя (активный или probing путь).
    pub fn poll_transmit_to(&mut self) -> Result<Option<(Vec<u8>, SocketAddr)>> {
        self.poll_transmit_to_at(Instant::now())
    }

    pub fn poll_transmit_to_at(&mut self, now: Instant) -> Result<Option<(Vec<u8>, SocketAddr)>> {
        if self.next_transmit_address().is_none() {
            if now > self.clock {
                self.clock = now;
            }
            return Ok(None);
        }
        Ok(self
            .poll_transmit_inner(now, false)?
            .and_then(|(datagram, _, address)| address.map(|address| (datagram, address))))
    }

    pub fn poll_transmit_ecn(&mut self) -> Result<Option<(Vec<u8>, Option<EcnCodepoint>)>> {
        self.poll_transmit_ecn_at(Instant::now())
    }

    pub fn poll_transmit_ecn_at(
        &mut self,
        now: Instant,
    ) -> Result<Option<(Vec<u8>, Option<EcnCodepoint>)>> {
        Ok(self
            .poll_transmit_inner(now, true)?
            .map(|(datagram, ecn, _)| (datagram, ecn)))
    }

    pub fn poll_transmit_to_ecn_at(&mut self, now: Instant) -> Result<Option<AddressedTransmit>> {
        if self.next_transmit_address().is_none() {
            if now > self.clock {
                self.clock = now;
            }
            return Ok(None);
        }
        Ok(self
            .poll_transmit_inner(now, true)?
            .and_then(|(datagram, ecn, address)| address.map(|address| (datagram, ecn, address))))
    }

    fn next_transmit_address(&self) -> Option<SocketAddr> {
        if let Some((_, address)) = self.pending_path_responses.front() {
            return Some(*address);
        }
        if let Some(probe) = self.probing_path.as_ref() {
            if probe.pending_challenge().is_some() {
                return Some(probe.remote());
            }
        }
        self.active_path.as_ref().map(PathState::remote)
    }

    fn next_path_work(&self) -> Option<(SocketAddr, PathFrame)> {
        if let Some((data, address)) = self.pending_path_responses.front() {
            return Some((*address, PathFrame::Response(*data)));
        }
        let probe = self.probing_path.as_ref()?;
        let data = probe.pending_challenge()?;
        Some((probe.remote(), PathFrame::Challenge(data)))
    }

    fn has_path_work(&self) -> bool {
        self.next_path_work().is_some()
    }

    fn record_path_sent(&mut self, address: SocketAddr, bytes: u64) {
        if let Some(path) = self.path_mut(address) {
            path.record_sent(bytes);
        }
    }

    fn path_frame_sent(&mut self, frame: Option<PathFrame>) {
        let now = self.clock;
        match frame {
            Some(PathFrame::Challenge(data)) => {
                if let Some(probe) = self.probing_path.as_mut() {
                    if probe.challenge() == Some(data) {
                        probe.mark_challenge_sent(now);
                    }
                }
            }
            Some(PathFrame::Response(_)) => {
                self.pending_path_responses.pop_front();
            }
            None => {}
        }
    }

    fn probe_deadline(&self) -> Option<Instant> {
        let probe = self.probing_path.as_ref()?;
        let pto = self
            .recovery
            .rtt()
            .pto_duration(self.recovery.pto_count(), true);
        probe.deadline(pto)
    }

    fn poll_transmit_inner(
        &mut self,
        now: Instant,
        mark_ecn: bool,
    ) -> Result<Option<InnerTransmit>> {
        if now > self.clock {
            self.clock = now;
        }
        let now = self.clock;
        if self.state == State::Draining {
            return Ok(None);
        }
        if let Some(packet) = self.pending_retry.take() {
            let size = packet.len() as u64;
            let destination = self.active_path.as_ref().map(PathState::remote);
            self.bytes_sent = self.bytes_sent.saturating_add(size);
            if let Some(address) = destination {
                self.record_path_sent(address, size);
            }
            let (datagram, ecn) = self.finish_transmit(packet, mark_ecn);
            return Ok(Some((datagram, ecn, destination)));
        }
        let minimum_packet =
            (MIN_ONE_RTT_PAYLOAD as u64).saturating_add(self.packet_overhead() as u64);
        let mut path_work = self.next_path_work();
        if path_work.is_some_and(|(address, _)| {
            self.path_allowance(Some(address))
                .is_some_and(|allowance| allowance < minimum_packet)
        }) {
            path_work = None;
        }
        let destination = match path_work {
            Some((address, _)) => Some(address),
            None => self.active_path.as_ref().map(PathState::remote),
        };
        if self.amplification_blocked_for(destination) {
            return Ok(None);
        }
        let allowance = self.path_allowance(destination);
        if allowance.is_some_and(|allowance| allowance < minimum_packet) {
            return Ok(None);
        }
        let level = if path_work.is_some() && self.one_rtt_keys.is_some() {
            Level::OneRtt
        } else {
            match self.next_level() {
                Some(level) => level,
                None => return Ok(None),
            }
        };
        let space = level.index();
        let probe = self.probe_pending[space] > 0;
        let path_only =
            path_work.is_some() && destination != self.active_path.as_ref().map(PathState::remote);
        let ack_only = path_work.is_none() && self.is_ack_only(level);
        if !path_only && path_work.is_none() && !ack_only && level.is_application() && !probe {
            let minimum = MIN_ONE_RTT_PAYLOAD as u64;
            if !self.congestion.can_send(minimum) {
                return Ok(None);
            }
            let delay =
                self.congestion
                    .pacing_delay(now, minimum, self.recovery.rtt().smoothed_rtt());
            if !delay.is_zero() {
                self.pacing_deadline = Some(now + delay);
                return Ok(None);
            }
        }
        let budget = if path_work.is_some() || path_only {
            self.max_payload_size()
        } else {
            self.payload_budget(level, ack_only)
        };
        let budget = match allowance {
            Some(allowance) => {
                let capped = allowance.saturating_sub(self.packet_overhead() as u64);
                budget.min(usize::try_from(capped).unwrap_or(usize::MAX))
            }
            None => budget,
        };
        if !ack_only && !path_only && budget < MIN_ONE_RTT_PAYLOAD.min(self.max_payload_size()) {
            return Ok(None);
        }
        let path_frame = path_work.map(|(_, frame)| frame);
        let (payload, ack_eliciting, frames, path_sent) =
            self.build_payload(level, budget, path_frame, path_only)?;
        if payload.is_empty() {
            return Ok(None);
        }
        let closing = self.state == State::Closing;
        let (packet, number) = self.build_packet(level, payload)?;
        let size = packet.len();
        self.bytes_sent = self.bytes_sent.saturating_add(size as u64);
        if let Some(address) = destination {
            self.record_path_sent(address, size as u64);
        }
        if path_sent {
            self.path_frame_sent(path_frame);
        }
        if closing && self.pending_close.is_none() {
            self.state = State::Draining;
        }
        if ack_eliciting {
            self.recovery
                .on_packet_sent(space, SentPacket::new(number, now, size, true, frames));
            self.congestion.on_packet_sent(size);
        }
        self.pacing_deadline = self.next_pacing_deadline(now);
        let (datagram, ecn) = self.finish_transmit(packet, mark_ecn);
        Ok(Some((datagram, ecn, destination)))
    }

    fn finish_transmit(
        &mut self,
        packet: Vec<u8>,
        mark_ecn: bool,
    ) -> (Vec<u8>, Option<EcnCodepoint>) {
        let codepoint = if mark_ecn {
            self.ecn.mark_outgoing()
        } else {
            None
        };
        (packet, codepoint)
    }

    pub fn timeout(&self) -> Option<Instant> {
        if self.state == State::Draining {
            return None;
        }
        let mut deadline = self.recovery.timer();
        if let Some(pacing) = self.pacing_deadline {
            deadline = Some(deadline.map_or(pacing, |value| value.min(pacing)));
        }
        if let Some(probe) = self.probe_deadline() {
            deadline = Some(deadline.map_or(probe, |value| value.min(probe)));
        }
        deadline
    }

    pub fn on_timeout(&mut self, now: Instant) {
        if now > self.clock {
            self.clock = now;
        }
        let now = self.clock;
        if matches!(self.state, State::Closing | State::Draining) {
            return;
        }
        self.pacing_deadline = None;
        let probe_deadline = self.probe_deadline();
        match self.recovery.on_timeout(now) {
            Some(TimeoutEvent::Loss { space, lost }) => {
                self.handle_lost(space, &lost);
            }
            Some(TimeoutEvent::Probe {
                space,
                count,
                frames,
            }) => {
                self.probe_pending[space] = self.probe_pending[space].max(count);
                for frame in frames {
                    self.retransmit.push_back((space, frame));
                }
            }
            None => {}
        }
        if probe_deadline.is_some_and(|deadline| now >= deadline) {
            let Some(probe) = self.probing_path.take() else {
                return;
            };
            self.pending_path_responses
                .retain(|(_, address)| *address != probe.remote());
        }
        self.pacing_deadline = self.next_pacing_deadline(now);
    }

    pub fn close(&mut self, error_code: u64, reason: impl Into<Vec<u8>>) {
        self.close_with(Some(0), error_code, reason);
    }

    pub fn close_application(&mut self, error_code: u64, reason: impl Into<Vec<u8>>) {
        self.close_with(None, error_code, reason);
    }

    fn close_with(&mut self, frame_type: Option<u64>, error_code: u64, reason: impl Into<Vec<u8>>) {
        let initial_unsent = self.crypto_sent[Level::Initial.index()] == 0;
        let level = if initial_unsent {
            Level::Initial
        } else if self.one_rtt_keys.is_some() {
            Level::OneRtt
        } else if self.handshake_keys.is_some() {
            Level::Handshake
        } else {
            Level::Initial
        };
        self.pending_close = Some((
            level,
            ConnectionCloseFrame {
                error_code,
                frame_type,
                reason: Bytes::from(reason.into()),
            },
        ));
        self.state = State::Closing;
    }

    fn handle_lost(&mut self, space: usize, lost: &[crate::recovery::LostPacket]) {
        let now = self.clock;
        for packet in lost {
            self.congestion
                .on_packet_lost(packet.size, packet.time_sent, now);
            for frame in &packet.frames {
                self.retransmit.push_back((space, frame.clone()));
            }
        }
    }

    fn amplification_blocked_for(&self, destination: Option<SocketAddr>) -> bool {
        if self.role != Role::Server {
            return false;
        }
        let path = destination.and_then(|address| {
            self.active_path
                .as_ref()
                .filter(|path| path.remote() == address)
                .or_else(|| {
                    self.probing_path
                        .as_ref()
                        .filter(|path| path.remote() == address)
                })
        });
        match path {
            Some(_) => false,
            None => {
                !self.address_validated
                    && self.bytes_sent.saturating_add(MAX_DATAGRAM_SIZE as u64)
                        > self.bytes_received.saturating_mul(AMPLIFICATION_FACTOR)
            }
        }
    }

    fn path_allowance(&self, destination: Option<SocketAddr>) -> Option<u64> {
        if self.role != Role::Server {
            return None;
        }
        let address = destination?;
        let path = self
            .active_path
            .as_ref()
            .filter(|path| path.remote() == address)
            .or_else(|| {
                self.probing_path
                    .as_ref()
                    .filter(|path| path.remote() == address)
            })?;
        if path.validated() {
            return None;
        }
        Some(
            path.bytes_received()
                .saturating_mul(AMPLIFICATION_FACTOR)
                .saturating_sub(path.bytes_sent()),
        )
    }

    fn payload_budget(&self, level: Level, ack_only: bool) -> usize {
        let base = self.max_payload_size();
        if !level.is_application() || ack_only || self.probe_pending[level.index()] > 0 {
            return base;
        }
        let allowance = usize::try_from(self.congestion.send_allowance()).unwrap_or(usize::MAX);
        allowance.saturating_sub(self.packet_overhead()).min(base)
    }

    fn packet_overhead(&self) -> usize {
        1 + self.remote_cid.map_or(0, |cid| cid.len()) + 4 + TAG_LEN
    }

    fn next_pacing_deadline(&mut self, now: Instant) -> Option<Instant> {
        if !matches!(self.next_level(), Some(Level::OneRtt | Level::ZeroRtt)) {
            return None;
        }
        let delay = self.congestion.pacing_delay(
            now,
            MIN_ONE_RTT_PAYLOAD as u64,
            self.recovery.rtt().smoothed_rtt(),
        );
        (!delay.is_zero()).then_some(now + delay)
    }

    fn is_ack_only(&self, level: Level) -> bool {
        let space = level.index();
        if self.has_path_work() {
            return false;
        }
        if !self.ack_pending[space] {
            return false;
        }
        if self.probe_pending[space] > 0 || self.retransmit_has(space) {
            return false;
        }
        if level == Level::OneRtt {
            !self.handshake_done_pending && !self.has_one_rtt_work()
        } else if level == Level::ZeroRtt {
            !self.has_one_rtt_work()
        } else {
            self.crypto_send[space].len() <= self.crypto_sent[space]
        }
    }

    fn retransmit_has(&self, space: usize) -> bool {
        self.retransmit.iter().any(|(entry, _)| *entry == space)
    }

    fn open_stream(&mut self, direction: Direction) -> Result<StreamId> {
        if !self.can_open_streams() {
            return Err(Error::InvalidState("потоки доступны только в Established"));
        }
        let limit = match direction {
            Direction::Bidi => self.peer_max_streams_bidi,
            Direction::Uni => self.peer_max_streams_uni,
        };
        let next = match direction {
            Direction::Bidi => self.next_bidi,
            Direction::Uni => self.next_uni,
        };
        if next >= limit {
            self.pending_streams_blocked[direction_index(direction)] = Some(limit);
            return Err(Error::StreamsExhausted);
        }
        let index = next;
        match direction {
            Direction::Bidi => self.next_bidi = index + 1,
            Direction::Uni => self.next_uni = index + 1,
        }
        let id = StreamId::new(self.role, direction, index)?;
        let send_limit = Some(self.send_stream_limit(id));
        let recv_limit = match direction {
            Direction::Bidi => Some(self.recv_stream_limit(id)),
            Direction::Uni => None,
        };
        self.streams
            .insert(id, Stream::new(id, send_limit, recv_limit));
        Ok(id)
    }

    fn can_open_streams(&self) -> bool {
        self.state == State::Established
            || (self.role == Role::Client
                && self.early_active
                && self.zero_rtt_keys.is_some()
                && self.one_rtt_keys.is_none()
                && !matches!(self.state, State::Closing | State::Draining))
    }

    fn send_parameters(&self) -> Option<&TransportParameters> {
        self.peer_parameters
            .as_ref()
            .or(self.early_peer_parameters.as_ref())
    }

    fn send_stream_limit(&self, id: StreamId) -> u64 {
        let Some(parameters) = self.send_parameters() else {
            return 0;
        };
        match (id.direction(), id.is_local(self.role)) {
            (Direction::Uni, _) => parameters.initial_max_stream_data_uni.unwrap_or(0),
            (Direction::Bidi, true) => parameters.initial_max_stream_data_bidi_remote.unwrap_or(0),
            (Direction::Bidi, false) => parameters.initial_max_stream_data_bidi_local.unwrap_or(0),
        }
    }

    fn recv_stream_limit(&self, id: StreamId) -> u64 {
        match (id.direction(), id.is_local(self.role)) {
            (Direction::Uni, _) => self
                .local_parameters
                .initial_max_stream_data_uni
                .unwrap_or(0),
            (Direction::Bidi, true) => self
                .local_parameters
                .initial_max_stream_data_bidi_local
                .unwrap_or(0),
            (Direction::Bidi, false) => self
                .local_parameters
                .initial_max_stream_data_bidi_remote
                .unwrap_or(0),
        }
    }

    fn ensure_stream(&mut self, id: StreamId) -> Result<()> {
        if self.streams.contains_key(&id) {
            return Ok(());
        }
        if id.initiator() == self.role {
            return Err(Error::StreamState("поток инициирован локально"));
        }
        let index = id.index();
        let (send, recv) = match id.direction() {
            Direction::Bidi => {
                if index >= self.local_max_streams_bidi {
                    return Err(Error::StreamsExhausted);
                }
                (
                    Some(self.send_stream_limit(id)),
                    Some(self.recv_stream_limit(id)),
                )
            }
            Direction::Uni => {
                if index >= self.local_max_streams_uni {
                    return Err(Error::StreamsExhausted);
                }
                (None, Some(self.recv_stream_limit(id)))
            }
        };
        self.streams.insert(id, Stream::new(id, send, recv));
        let direction = id.direction();
        match direction {
            Direction::Bidi => self.accept_bidi.push_back(id),
            Direction::Uni => self.accept_uni.push_back(id),
        }
        self.events
            .push_back(ConnectionEvent::StreamOpened { id, direction });
        Ok(())
    }

    fn maybe_release_stream_credit(&mut self, id: StreamId) {
        let peer = match self.role {
            Role::Client => Role::Server,
            Role::Server => Role::Client,
        };
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        if id.initiator() != peer || stream.credit_granted || !stream.is_closed() {
            return;
        }
        stream.credit_granted = true;
        match id.direction() {
            Direction::Bidi => {
                self.local_max_streams_bidi = self.local_max_streams_bidi.saturating_add(1);
                self.pending_max_streams[0] = Some(self.local_max_streams_bidi);
            }
            Direction::Uni => {
                self.local_max_streams_uni = self.local_max_streams_uni.saturating_add(1);
                self.pending_max_streams[1] = Some(self.local_max_streams_uni);
            }
        }
    }

    fn notify_writable(&mut self) {
        let connection_credit = self.send_window();
        let ids: Vec<StreamId> = self
            .streams
            .iter()
            .filter(|(_, stream)| {
                stream
                    .send
                    .as_ref()
                    .is_some_and(|send| send.write_blocked && send.can_write(connection_credit))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(send) = self
                .streams
                .get_mut(&id)
                .and_then(|stream| stream.send.as_mut())
            {
                send.write_blocked = false;
            }
            self.events.push_back(ConnectionEvent::StreamWritable(id));
        }
    }

    fn on_stream_frame(&mut self, frame: StreamFrame) -> Result<()> {
        let id = StreamId::from_raw(frame.stream_id);
        if id.direction() == Direction::Uni && id.is_local(self.role) {
            return Err(Error::StreamState("STREAM на локальном uni-потоке"));
        }
        self.ensure_stream(id)?;
        let (readable, finished) = {
            let stream = self
                .streams
                .get_mut(&id)
                .ok_or(Error::InvalidStream(id.raw()))?;
            let recv = stream.recv.as_mut().ok_or(Error::StreamNotReadable)?;
            if recv.stop_sent || (recv.reset.is_some() && recv.reset_reliable_size.is_none()) {
                return Ok(());
            }
            let old_highest = recv.highest;
            let outcome = recv.receive(frame.offset, &frame.data, frame.fin)?;
            let delta = outcome.highest.saturating_sub(old_highest);
            let total = self
                .recv_data_total
                .checked_add(delta)
                .ok_or(Error::FlowControl("переполнение MAX_DATA"))?;
            if total > self.recv_max_data {
                return Err(Error::FlowControl("превышен MAX_DATA"));
            }
            self.recv_data_total = total;
            let finished = recv.is_finished() && !recv.fin_emitted;
            if finished {
                recv.fin_emitted = true;
            }
            (outcome.readable, finished)
        };
        if readable {
            self.events.push_back(ConnectionEvent::StreamReadable(id));
        }
        if finished {
            self.events.push_back(ConnectionEvent::StreamFinished(id));
            self.maybe_release_stream_credit(id);
        }
        Ok(())
    }

    fn on_max_data(&mut self, value: u64) {
        if value <= self.send_max_data {
            return;
        }
        self.send_max_data = value;
        self.notify_writable();
    }

    fn on_max_stream_data(&mut self, frame: MaxStreamDataFrame) -> Result<()> {
        let id = StreamId::from_raw(frame.stream_id);
        self.ensure_stream(id)?;
        let connection_credit = self.send_window();
        let stream = self
            .streams
            .get_mut(&id)
            .ok_or(Error::InvalidStream(id.raw()))?;
        let send = stream.send.as_mut().ok_or(Error::StreamNotWritable)?;
        if frame.maximum_data > send.max_data {
            send.max_data = frame.maximum_data;
        }
        if send.write_blocked && send.can_write(connection_credit) {
            send.write_blocked = false;
            self.events.push_back(ConnectionEvent::StreamWritable(id));
        }
        Ok(())
    }

    fn on_max_streams(&mut self, frame: MaxStreamsFrame) {
        let slot = match frame.direction {
            Direction::Bidi => &mut self.peer_max_streams_bidi,
            Direction::Uni => &mut self.peer_max_streams_uni,
        };
        if frame.maximum_streams > *slot {
            *slot = frame.maximum_streams;
        }
        self.events.push_back(ConnectionEvent::StreamsAvailable {
            direction: frame.direction,
        });
    }

    fn on_reset_stream(&mut self, frame: ResetStreamFrame) -> Result<()> {
        let id = StreamId::from_raw(frame.stream_id);
        if id.direction() == Direction::Uni && id.is_local(self.role) {
            return Err(Error::StreamState("RESET_STREAM на локальном uni-потоке"));
        }
        self.ensure_stream(id)?;
        let (delta, changed) = {
            let stream = self
                .streams
                .get_mut(&id)
                .ok_or(Error::InvalidStream(id.raw()))?;
            let recv = stream.recv.as_mut().ok_or(Error::StreamNotReadable)?;
            let old_highest = recv.highest;
            let changed = recv.reset_received(frame.application_error_code, frame.final_size)?;
            (recv.highest.saturating_sub(old_highest), changed)
        };
        if !changed {
            return Ok(());
        }
        let total = self
            .recv_data_total
            .checked_add(delta)
            .ok_or(Error::FlowControl("переполнение MAX_DATA"))?;
        if total > self.recv_max_data {
            return Err(Error::FlowControl("превышен MAX_DATA"));
        }
        self.recv_data_total = total;
        self.events.push_back(ConnectionEvent::StreamReset {
            id,
            code: frame.application_error_code,
        });
        self.maybe_release_stream_credit(id);
        Ok(())
    }

    fn on_reset_stream_at(&mut self, frame: ResetStreamAtFrame) -> Result<()> {
        if !self.local_parameters.reset_stream_at {
            return Err(Error::ProtocolViolation(
                "RESET_STREAM_AT без transport parameter",
            ));
        }
        if frame.reliable_size > frame.final_size {
            return Err(Error::MalformedFrame("reliable_size больше final_size"));
        }
        let id = StreamId::from_raw(frame.stream_id);
        if id.direction() == Direction::Uni && id.is_local(self.role) {
            return Err(Error::StreamState(
                "RESET_STREAM_AT на локальном uni-потоке",
            ));
        }
        self.ensure_stream(id)?;
        let (delta, outcome) = {
            let stream = self
                .streams
                .get_mut(&id)
                .ok_or(Error::InvalidStream(id.raw()))?;
            let recv = stream.recv.as_mut().ok_or(Error::StreamNotReadable)?;
            let old_highest = recv.highest;
            let outcome = recv.reset_at_received(
                frame.application_error_code,
                frame.final_size,
                frame.reliable_size,
            )?;
            (recv.highest.saturating_sub(old_highest), outcome)
        };
        if !outcome.changed {
            return Ok(());
        }
        let total = self
            .recv_data_total
            .checked_add(delta)
            .ok_or(Error::FlowControl("переполнение MAX_DATA"))?;
        if total > self.recv_max_data {
            return Err(Error::FlowControl("превышен MAX_DATA"));
        }
        self.recv_data_total = total;
        self.events.push_back(ConnectionEvent::StreamResetAt {
            id,
            code: frame.application_error_code,
            reliable_size: frame.reliable_size,
        });
        if outcome.readable {
            self.events.push_back(ConnectionEvent::StreamReadable(id));
        }
        self.maybe_release_stream_credit(id);
        Ok(())
    }

    fn on_stop_sending(&mut self, frame: StopSendingFrame) -> Result<()> {
        let id = StreamId::from_raw(frame.stream_id);
        if id.direction() == Direction::Uni && !id.is_local(self.role) {
            return Err(Error::StreamState("STOP_SENDING на чужом uni-потоке"));
        }
        self.ensure_stream(id)?;
        let stream = self
            .streams
            .get_mut(&id)
            .ok_or(Error::InvalidStream(id.raw()))?;
        let send = stream.send.as_mut().ok_or(Error::StreamNotWritable)?;
        if send.stop.is_some() {
            return Ok(());
        }
        send.stop = Some(frame.application_error_code);
        if !send.fin_sent {
            send.reset = Some(frame.application_error_code);
            send.reset_sent = false;
            send.buffer.clear();
        }
        self.events.push_back(ConnectionEvent::StopSending {
            id,
            code: frame.application_error_code,
        });
        Ok(())
    }

    #[cfg(feature = "datagram")]
    fn on_datagram(&mut self, frame: crate::frame::DatagramFrame) -> Result<()> {
        let limit = self.local_parameters.max_datagram_frame_size.unwrap_or(0);
        let encoded =
            1 + if frame.has_length {
                varint::encoded_len(frame.data.len() as u64)
            } else {
                0
            } + frame.data.len();
        if limit == 0 || encoded as u64 > limit {
            return Err(Error::DatagramTooLarge);
        }
        if self.recv_datagrams.len() >= MAX_DATAGRAM_QUEUE {
            self.recv_datagrams.pop_front();
            self.dropped_datagrams = self.dropped_datagrams.saturating_add(1);
        }
        self.recv_datagrams.push_back(frame.data.to_vec());
        self.events.push_back(ConnectionEvent::Datagram);
        Ok(())
    }

    fn max_payload_size(&self) -> usize {
        let mtu = self
            .send_parameters()
            .and_then(|parameters| parameters.max_udp_payload_size)
            .unwrap_or(MAX_DATAGRAM_SIZE as u64);
        let mtu = usize::try_from(mtu).unwrap_or(MAX_DATAGRAM_SIZE);
        mtu.saturating_sub(self.packet_overhead()).max(64)
    }

    fn has_one_rtt_work(&self) -> bool {
        self.pending_max_data.is_some()
            || self.pending_max_streams.iter().any(Option::is_some)
            || !self.pending_max_stream_data.is_empty()
            || self.pending_data_blocked.is_some()
            || !self.pending_stream_data_blocked.is_empty()
            || self.pending_streams_blocked.iter().any(Option::is_some)
            || !self.send_datagrams.is_empty()
            || !self.pending_new_cids.is_empty()
            || !self.pending_retire_cids.is_empty()
            || self.streams.values().any(Stream::has_send_work)
    }

    fn build_one_rtt_frames(
        &mut self,
        payload: &mut Vec<u8>,
        budget: usize,
        ack_eliciting: &mut bool,
        frames: &mut Vec<SentFrame>,
    ) -> Result<()> {
        self.build_flow_control(payload, budget, ack_eliciting, frames)?;
        let ids: Vec<StreamId> = self.streams.keys().copied().collect();
        for id in &ids {
            if payload.len() >= budget {
                break;
            }
            self.build_stream_control(*id, payload, budget, ack_eliciting, frames)?;
        }
        for id in &ids {
            if payload.len() >= budget {
                break;
            }
            self.build_stream_data(*id, payload, budget, ack_eliciting, frames)?;
        }
        #[cfg(feature = "datagram")]
        self.build_datagrams(payload, budget, ack_eliciting)?;
        Ok(())
    }

    fn build_flow_control(
        &mut self,
        payload: &mut Vec<u8>,
        budget: usize,
        ack_eliciting: &mut bool,
        frames: &mut Vec<SentFrame>,
    ) -> Result<()> {
        if let Some(value) = self.pending_max_data {
            if append_frame(payload, budget, &Frame::MaxData(value))? {
                self.pending_max_data = None;
                *ack_eliciting = true;
                frames.push(SentFrame::MaxData(value));
            }
        }
        for direction in [Direction::Bidi, Direction::Uni] {
            let index = direction_index(direction);
            if let Some(value) = self.pending_max_streams[index] {
                let frame = Frame::MaxStreams(MaxStreamsFrame {
                    direction,
                    maximum_streams: value,
                });
                if append_frame(payload, budget, &frame)? {
                    self.pending_max_streams[index] = None;
                    *ack_eliciting = true;
                    frames.push(SentFrame::MaxStreams {
                        direction,
                        maximum_streams: value,
                    });
                }
            }
        }
        let limits: Vec<(StreamId, u64)> = self
            .pending_max_stream_data
            .iter()
            .map(|(id, value)| (*id, *value))
            .collect();
        for (id, value) in limits {
            let frame = Frame::MaxStreamData(MaxStreamDataFrame {
                stream_id: id.raw(),
                maximum_data: value,
            });
            if !append_frame(payload, budget, &frame)? {
                break;
            }
            self.pending_max_stream_data.remove(&id);
            *ack_eliciting = true;
            frames.push(SentFrame::MaxStreamData {
                stream_id: id.raw(),
                maximum_data: value,
            });
        }
        if let Some(limit) = self.pending_data_blocked {
            if append_frame(payload, budget, &Frame::DataBlocked(limit))? {
                self.pending_data_blocked = None;
                *ack_eliciting = true;
                frames.push(SentFrame::DataBlocked(limit));
            }
        }
        let blocked: Vec<(StreamId, u64)> = self
            .pending_stream_data_blocked
            .iter()
            .map(|(id, limit)| (*id, *limit))
            .collect();
        for (id, limit) in blocked {
            let frame = Frame::StreamDataBlocked(StreamDataBlockedFrame {
                stream_id: id.raw(),
                stream_data_limit: limit,
            });
            if !append_frame(payload, budget, &frame)? {
                break;
            }
            self.pending_stream_data_blocked.remove(&id);
            *ack_eliciting = true;
            frames.push(SentFrame::StreamDataBlocked {
                stream_id: id.raw(),
                stream_data_limit: limit,
            });
        }
        for direction in [Direction::Bidi, Direction::Uni] {
            let index = direction_index(direction);
            if let Some(limit) = self.pending_streams_blocked[index] {
                let frame = Frame::StreamsBlocked(StreamsBlockedFrame {
                    direction,
                    stream_limit: limit,
                });
                if append_frame(payload, budget, &frame)? {
                    self.pending_streams_blocked[index] = None;
                    *ack_eliciting = true;
                    frames.push(SentFrame::StreamsBlocked {
                        direction,
                        stream_limit: limit,
                    });
                }
            }
        }
        Ok(())
    }

    fn build_stream_control(
        &mut self,
        id: StreamId,
        payload: &mut Vec<u8>,
        budget: usize,
        ack_eliciting: &mut bool,
        frames: &mut Vec<SentFrame>,
    ) -> Result<()> {
        let mut send_closed = false;
        {
            let Some(stream) = self.streams.get_mut(&id) else {
                return Ok(());
            };
            if let Some(send) = stream.send.as_mut() {
                if let Some(code) = send.reset {
                    if !send.reset_sent {
                        if let Some(reliable_size) = send.reset_reliable_size {
                            let frame = Frame::ResetStreamAt(ResetStreamAtFrame {
                                stream_id: id.raw(),
                                application_error_code: code,
                                final_size: send.offset,
                                reliable_size,
                            });
                            if append_frame(payload, budget, &frame)? {
                                send.reset_sent = true;
                                send_closed = send.is_closed();
                                *ack_eliciting = true;
                                frames.push(SentFrame::ResetStreamAt {
                                    stream_id: id.raw(),
                                    application_error_code: code,
                                    final_size: send.offset,
                                    reliable_size,
                                });
                            }
                        } else {
                            let frame = Frame::ResetStream(ResetStreamFrame {
                                stream_id: id.raw(),
                                application_error_code: code,
                                final_size: send.offset,
                            });
                            if append_frame(payload, budget, &frame)? {
                                send.reset_sent = true;
                                send_closed = send.is_closed();
                                *ack_eliciting = true;
                                frames.push(SentFrame::ResetStream {
                                    stream_id: id.raw(),
                                    application_error_code: code,
                                    final_size: send.offset,
                                });
                            }
                        }
                    }
                }
            }
            if let Some(recv) = stream.recv.as_mut() {
                if recv.stop_pending {
                    let code = recv.stop_code;
                    let frame = Frame::StopSending(StopSendingFrame {
                        stream_id: id.raw(),
                        application_error_code: code,
                    });
                    if append_frame(payload, budget, &frame)? {
                        recv.stop_pending = false;
                        *ack_eliciting = true;
                        frames.push(SentFrame::StopSending {
                            stream_id: id.raw(),
                            application_error_code: code,
                        });
                    }
                }
            }
        }
        if send_closed {
            self.maybe_release_stream_credit(id);
        }
        Ok(())
    }

    fn build_stream_data(
        &mut self,
        id: StreamId,
        payload: &mut Vec<u8>,
        budget: usize,
        ack_eliciting: &mut bool,
        frames: &mut Vec<SentFrame>,
    ) -> Result<()> {
        let Some(stream) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        let Some(send) = stream.send.as_mut() else {
            return Ok(());
        };
        let reliable_reset = send.reset_reliable_size.filter(|_| send.reset.is_some());
        if (send.reset.is_some() && reliable_reset.is_none())
            || send.stop.is_some()
            || send.fin_sent
        {
            return Ok(());
        }
        let pending_total = send.buffer.len();
        let pending = match reliable_reset {
            Some(limit) => pending_total
                .min(usize::try_from(limit.saturating_sub(send.sent)).unwrap_or(usize::MAX)),
            None => pending_total,
        };
        if pending == 0 && !send.fin {
            return Ok(());
        }
        if reliable_reset.is_some() && pending == 0 {
            return Ok(());
        }
        let available = budget.saturating_sub(payload.len());
        let offset = send.sent;
        let id_len = varint::encoded_len(id.raw());
        let offset_len = if offset > 0 {
            varint::encoded_len(offset)
        } else {
            0
        };
        let base = 1 + id_len + offset_len;
        let mut chunk = pending.min(available.saturating_sub(base + 1));
        while base + varint::encoded_len(chunk as u64) + chunk > available {
            if chunk == 0 {
                return Ok(());
            }
            chunk -= 1;
        }
        let fin = reliable_reset.is_none() && send.fin && chunk == pending;
        let data = Bytes::copy_from_slice(&send.buffer[..chunk]);
        let frame = Frame::Stream(StreamFrame {
            stream_id: id.raw(),
            offset,
            data: data.clone(),
            fin,
            has_length: true,
        });
        let encoded = frame.encode_to_vec()?;
        if payload.len() + encoded.len() > budget {
            return Ok(());
        }
        payload.extend_from_slice(&encoded);
        frames.push(SentFrame::Stream {
            stream_id: id.raw(),
            offset,
            data,
            fin,
        });
        send.advance(chunk, fin);
        *ack_eliciting = true;
        let writable =
            reliable_reset.is_none() && send.write_blocked && send.buffer.len() < MAX_SEND_BUFFER;
        if writable {
            send.write_blocked = false;
        }
        let finished = send.is_closed();
        if writable {
            self.events.push_back(ConnectionEvent::StreamWritable(id));
        }
        if finished {
            self.maybe_release_stream_credit(id);
        }
        Ok(())
    }

    #[cfg(feature = "datagram")]
    fn build_datagrams(
        &mut self,
        payload: &mut Vec<u8>,
        budget: usize,
        ack_eliciting: &mut bool,
    ) -> Result<()> {
        while let Some(front) = self.send_datagrams.front() {
            let len = front.len();
            let total = 1 + varint::encoded_len(len as u64) + len;
            if payload.len() + total > budget {
                break;
            }
            let Some(data) = self.send_datagrams.pop_front() else {
                break;
            };
            let frame = Frame::Datagram(crate::frame::DatagramFrame {
                data: Bytes::from(data),
                has_length: true,
            });
            frame.encode(payload)?;
            *ack_eliciting = true;
        }
        Ok(())
    }

    fn next_level(&self) -> Option<Level> {
        if self.state == State::Closing {
            return self.pending_close.as_ref().map(|(level, _)| *level);
        }
        for level in [Level::Initial, Level::Handshake] {
            let space = level.index();
            let keys_ready = level == Level::Initial || self.handshake_keys.is_some();
            if keys_ready
                && (self.crypto_send[space].len() > self.crypto_sent[space]
                    || self.ack_pending[space]
                    || self.probe_pending[space] > 0
                    || self.retransmit_has(space))
            {
                return Some(level);
            }
        }
        if self.one_rtt_keys.is_some()
            && (self.ack_pending[Level::OneRtt.index()]
                || self.handshake_done_pending
                || self.has_one_rtt_work()
                || self.has_path_work()
                || self.probe_pending[Level::OneRtt.index()] > 0
                || self.retransmit_has(Level::OneRtt.index()))
        {
            return Some(Level::OneRtt);
        }
        if self.role == Role::Client
            && self.early_active
            && self.zero_rtt_keys.is_some()
            && self.one_rtt_keys.is_none()
            && (self.ack_pending[Level::ZeroRtt.index()]
                || self.has_one_rtt_work()
                || self.probe_pending[Level::ZeroRtt.index()] > 0
                || self.retransmit_has(Level::ZeroRtt.index()))
        {
            return Some(Level::ZeroRtt);
        }
        None
    }

    fn build_payload(
        &mut self,
        level: Level,
        budget: usize,
        path_frame: Option<PathFrame>,
        path_only: bool,
    ) -> Result<(Vec<u8>, bool, Vec<SentFrame>, bool)> {
        let mut payload = Vec::new();
        let mut ack_eliciting = false;
        let mut frames = Vec::new();
        let space = level.index();
        if self.ack_pending[space] {
            if let Some(ack) = self.ack_frame_for(level) {
                Frame::Ack(ack).encode(&mut payload)?;
            }
            self.ack_pending[space] = false;
        }
        let mut path_sent = false;
        if level == Level::OneRtt {
            if let Some(frame) = path_frame {
                let frame = match frame {
                    PathFrame::Challenge(data) => Frame::PathChallenge(data),
                    PathFrame::Response(data) => Frame::PathResponse(data),
                };
                let encoded = frame.encode_to_vec()?;
                if payload.len() + encoded.len() <= budget {
                    payload.extend_from_slice(&encoded);
                    ack_eliciting = true;
                    path_sent = true;
                }
            }
        }
        if !path_only {
            let queue = std::mem::take(&mut self.retransmit);
            let mut deferred = VecDeque::new();
            let mut blocked = false;
            for (frame_space, frame) in queue {
                if frame_space != space || blocked {
                    deferred.push_back((frame_space, frame));
                    continue;
                }
                let frame = match frame {
                    SentFrame::ResetStreamAt {
                        stream_id,
                        application_error_code,
                        final_size,
                        reliable_size,
                    } => {
                        let current = self
                            .streams
                            .get(&StreamId::from_raw(stream_id))
                            .and_then(|stream| stream.send.as_ref())
                            .and_then(|send| send.reset_reliable_size)
                            .map_or(reliable_size, |value| value.min(reliable_size));
                        SentFrame::ResetStreamAt {
                            stream_id,
                            application_error_code,
                            final_size,
                            reliable_size: current,
                        }
                    }
                    other => other,
                };
                let encoded = frame.to_frame().encode_to_vec()?;
                if payload.len() + encoded.len() > budget {
                    blocked = true;
                    deferred.push_back((frame_space, frame));
                    continue;
                }
                payload.extend_from_slice(&encoded);
                frames.push(frame);
                ack_eliciting = true;
            }
            self.retransmit = deferred;
            let pending = self.crypto_send[space]
                .len()
                .saturating_sub(self.crypto_sent[space]);
            if pending > 0 && level != Level::ZeroRtt {
                let start = self.crypto_sent[space];
                let end = start + MAX_CRYPTO_CHUNK.min(pending);
                let data = Bytes::copy_from_slice(&self.crypto_send[space][start..end]);
                Frame::Crypto(CryptoFrame {
                    offset: start as u64,
                    data: data.clone(),
                })
                .encode(&mut payload)?;
                self.crypto_sent[space] = end;
                ack_eliciting = true;
                frames.push(SentFrame::Crypto {
                    offset: start as u64,
                    data,
                });
            }
            if level == Level::OneRtt && self.handshake_done_pending {
                Frame::HandshakeDone.encode(&mut payload)?;
                self.handshake_done_pending = false;
                ack_eliciting = true;
                frames.push(SentFrame::HandshakeDone);
            }
            if level == Level::OneRtt {
                self.build_cid_control(&mut payload, budget, &mut ack_eliciting, &mut frames)?;
            }
            if level.is_application() && self.state != State::Closing {
                self.build_one_rtt_frames(&mut payload, budget, &mut ack_eliciting, &mut frames)?;
            }
            if self.probe_pending[space] > 0 {
                self.probe_pending[space] = self.probe_pending[space].saturating_sub(1);
                if !ack_eliciting {
                    Frame::Ping.encode(&mut payload)?;
                    ack_eliciting = true;
                    frames.push(SentFrame::Ping);
                }
            }
            if let Some((close_level, frame)) = &self.pending_close {
                if *close_level == level {
                    Frame::ConnectionClose(frame.clone()).encode(&mut payload)?;
                    self.pending_close = None;
                }
            }
        }
        Ok((payload, ack_eliciting, frames, path_sent))
    }

    fn build_cid_control(
        &mut self,
        payload: &mut Vec<u8>,
        budget: usize,
        ack_eliciting: &mut bool,
        frames: &mut Vec<SentFrame>,
    ) -> Result<()> {
        while let Some(frame) = self.pending_new_cids.front().cloned() {
            let encoded = Frame::NewConnectionId(frame.clone()).encode_to_vec()?;
            if payload.len() + encoded.len() > budget {
                break;
            }
            payload.extend_from_slice(&encoded);
            *ack_eliciting = true;
            frames.push(SentFrame::NewConnectionId(frame));
            self.pending_new_cids.pop_front();
        }
        while let Some(sequence) = self.pending_retire_cids.front().copied() {
            let encoded = Frame::RetireConnectionId(sequence).encode_to_vec()?;
            if payload.len() + encoded.len() > budget {
                break;
            }
            payload.extend_from_slice(&encoded);
            *ack_eliciting = true;
            frames.push(SentFrame::RetireConnectionId(sequence));
            self.pending_retire_cids.pop_front();
        }
        Ok(())
    }

    fn ack_frame_for(&self, level: Level) -> Option<AckFrame> {
        let space = level.index();
        let delay = if level.is_application() {
            let exponent = self
                .local_parameters
                .ack_delay_exponent
                .unwrap_or(3)
                .min(20);
            let elapsed = self.largest_received_time[space].map_or(Duration::ZERO, |time| {
                self.clock.saturating_duration_since(time)
            });
            let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
            micros >> u32::from(exponent)
        } else {
            0
        };
        let ecn =
            (self.ecn.config().enabled() && self.ecn_feedback).then_some(self.ecn_received[space]);
        ack_frame(&self.received[space], delay, ecn)
    }

    fn build_packet(&mut self, level: Level, mut payload: Vec<u8>) -> Result<(Vec<u8>, u64)> {
        if payload.len() < MIN_ONE_RTT_PAYLOAD {
            payload.resize(MIN_ONE_RTT_PAYLOAD, 0);
        }
        if level == Level::ZeroRtt {
            self.early_data_sent = true;
        }
        let space = level.index();
        let number = self.packet_number[space];
        self.packet_number[space] = number.checked_add(1).ok_or(Error::PacketNumberTooLarge)?;
        self.largest_sent[space] = Some(number);
        let (truncated, number_len) = packet_number::encode(number, self.largest_acked[space])?;
        let remote = self
            .remote_cid
            .ok_or(Error::InvalidState("неизвестен remote Connection ID"))?;
        let mut packet = Vec::new();
        let layout = match level {
            Level::OneRtt => ShortHeader {
                dcid: remote,
                spin: false,
                reserved_bits: 0,
                key_phase: self.key_phase,
                packet_number_len: number_len,
                truncated_packet_number: truncated,
                payload_len: payload.len() + TAG_LEN,
            }
            .encode(&mut packet)?,
            Level::Initial | Level::Handshake | Level::ZeroRtt => {
                if level == Level::Initial {
                    pad_initial(&mut payload, remote.len(), self.local_cid.len(), number_len);
                }
                let kind = match level {
                    Level::Initial => LongHeaderKind::Initial,
                    Level::ZeroRtt => LongHeaderKind::ZeroRtt,
                    _ => LongHeaderKind::Handshake,
                };
                let token = if level == Level::Initial {
                    self.initial_token.clone()
                } else {
                    Bytes::new()
                };
                LongHeader {
                    kind,
                    version: QUIC_VERSION_1,
                    dcid: remote,
                    scid: self.local_cid,
                    token,
                    reserved_bits: 0,
                    packet_number_len: number_len,
                    truncated_packet_number: truncated,
                    payload_len: payload.len() + TAG_LEN,
                }
                .encode(&mut packet)?
            }
        };
        packet.extend_from_slice(&payload);
        self.protect(level, &mut packet, layout, number)?;
        Ok((packet, number))
    }

    fn protect(
        &self,
        level: Level,
        packet: &mut Vec<u8>,
        layout: PacketLayout,
        number: u64,
    ) -> Result<()> {
        match level {
            Level::Initial => self.initial_local.protect(packet, layout, number),
            Level::Handshake => {
                let keys = self
                    .handshake_keys
                    .as_ref()
                    .ok_or(Error::InvalidState("нет handshake ключей"))?;
                protect_rustls(
                    &*keys.local.header,
                    &*keys.local.packet,
                    packet,
                    layout,
                    number,
                )
            }
            Level::ZeroRtt => {
                let keys = self
                    .zero_rtt_keys
                    .as_ref()
                    .ok_or(Error::InvalidState("нет 0-RTT ключей"))?;
                protect_rustls(&*keys.header, &*keys.packet, packet, layout, number)
            }
            Level::OneRtt => {
                let keys = self
                    .one_rtt_keys
                    .as_ref()
                    .ok_or(Error::InvalidState("нет 1-RTT ключей"))?;
                protect_rustls(
                    &*keys.local.header,
                    &*keys.local.packet,
                    packet,
                    layout,
                    number,
                )
            }
        }
    }

    fn unprotect_zero_rtt(
        &mut self,
        packet: &mut [u8],
        layout: PacketLayout,
        largest: u64,
    ) -> Result<(u64, Vec<u8>)> {
        let keys = self.zero_rtt_keys.as_ref().ok_or(Error::DecryptionFailed)?;
        unprotect_rustls(&*keys.header, &*keys.packet, packet, layout, largest)
    }

    fn unprotect_one_rtt(
        &mut self,
        packet: &mut [u8],
        layout: PacketLayout,
        largest: u64,
    ) -> Result<(u64, Vec<u8>, bool)> {
        let header = &*self
            .one_rtt_keys
            .as_ref()
            .ok_or(Error::InvalidState("нет 1-RTT ключей"))?
            .remote
            .header;
        let layout = remove_header_protection_rustls(header, packet, layout)?;
        let first_byte = *packet.first().ok_or(Error::UnexpectedEnd)?;
        let phase = first_byte & 0x04 != 0;
        if phase == self.key_phase {
            let keys = self
                .one_rtt_keys
                .as_ref()
                .ok_or(Error::InvalidState("нет 1-RTT ключей"))?;
            let (number, plaintext) =
                decrypt_rustls(&*keys.remote.packet, packet, layout, largest)?;
            if !self.key_update_allowed && self.key_update_remote {
                self.key_update_allowed = true;
                self.prev_rtt_packet_keys = None;
            }
            return Ok((number, plaintext, false));
        }
        if let Some((previous_phase, keys)) = self.prev_rtt_packet_keys.as_ref() {
            if *previous_phase == phase {
                let (number, plaintext) = decrypt_rustls(&*keys.remote, packet, layout, largest)?;
                return Ok((number, plaintext, false));
            }
        }
        let keys = self
            .next_rtt_packet_keys
            .as_ref()
            .ok_or(Error::KeyUpdate("нет следующих 1-RTT ключей"))?;
        let (number, plaintext) = decrypt_rustls(&*keys.remote, packet, layout, largest)?;
        Ok((number, plaintext, true))
    }

    fn perform_key_update(&mut self, phase: bool, remote: bool) -> Result<()> {
        if !self.key_update_allowed {
            return Err(Error::KeyUpdate("слишком частый KeyUpdate"));
        }
        if phase == self.key_phase {
            return Ok(());
        }
        let next = self
            .next_rtt_packet_keys
            .take()
            .ok_or(Error::KeyUpdate("нет следующих 1-RTT ключей"))?;
        let previous_phase = self.key_phase;
        {
            let keys = self
                .one_rtt_keys
                .as_mut()
                .ok_or(Error::InvalidState("нет 1-RTT ключей"))?;
            let old_local = std::mem::replace(&mut keys.local.packet, next.local);
            let old_remote = std::mem::replace(&mut keys.remote.packet, next.remote);
            self.prev_rtt_packet_keys = Some((
                previous_phase,
                quic::PacketKeySet {
                    local: old_local,
                    remote: old_remote,
                },
            ));
        }
        self.key_phase = phase;
        self.key_update_remote = remote;
        self.key_update_allowed = false;
        self.key_update_first_pn = self.packet_number[Level::OneRtt.index()];
        self.key_update_count = self.key_update_count.saturating_add(1);
        self.next_rtt_packet_keys = self
            .next_rtt_secrets
            .as_mut()
            .map(quic::Secrets::next_packet_keys);
        Ok(())
    }

    fn process_packet(
        &mut self,
        packet: &mut [u8],
        ecn: Option<EcnCodepoint>,
        source: Option<SocketAddr>,
    ) -> Result<()> {
        let decoded = Header::decode(packet, self.local_cid.len())?;
        let level = match decoded.header.packet_type() {
            PacketType::Initial => Level::Initial,
            PacketType::Handshake => Level::Handshake,
            PacketType::ZeroRtt => Level::ZeroRtt,
            PacketType::Short => Level::OneRtt,
            PacketType::Retry | PacketType::VersionNegotiation => {
                return Ok(());
            }
        };
        if level == Level::ZeroRtt {
            if self.role != Role::Server || !self.early_data_policy.enabled() {
                return Ok(());
            }
            if self.zero_rtt_keys.is_none() {
                self.zero_rtt_keys = self.tls.zero_rtt_keys();
            }
            if self.zero_rtt_keys.is_none() {
                return Ok(());
            }
        }
        let layout = decoded.layout.ok_or(Error::UnexpectedEnd)?;
        if let Header::Long(header) = &decoded.header {
            if self.role == Role::Client || self.remote_cid.is_none() {
                self.remote_cid = Some(header.scid);
            }
        }
        let space = level.index();
        let largest = self.largest_received[space].unwrap_or(0);
        let (number, plaintext, changed_phase) = match level {
            Level::Initial => {
                let unprotected = self.initial_remote.unprotect(packet, layout, largest)?;
                (
                    unprotected.packet_number,
                    unprotected.plaintext(packet)?.to_vec(),
                    false,
                )
            }
            Level::Handshake => {
                let keys = self
                    .handshake_keys
                    .as_ref()
                    .ok_or(Error::InvalidState("нет handshake ключей"))?;
                let (number, plaintext) = unprotect_rustls(
                    &*keys.remote.header,
                    &*keys.remote.packet,
                    packet,
                    layout,
                    largest,
                )?;
                (number, plaintext, false)
            }
            Level::ZeroRtt => {
                let Ok((number, plaintext)) = self.unprotect_zero_rtt(packet, layout, largest)
                else {
                    return Ok(());
                };
                self.early_data_received = true;
                (number, plaintext, false)
            }
            Level::OneRtt => {
                let (number, plaintext, changed_phase) =
                    self.unprotect_one_rtt(packet, layout, largest)?;
                (number, plaintext, changed_phase)
            }
        };
        let first_byte = *packet.first().ok_or(Error::UnexpectedEnd)?;
        match level {
            Level::OneRtt => {
                if first_byte & 0x18 != 0 {
                    return Err(Error::ProtocolViolation("reserved bits в Short-пакете"));
                }
            }
            Level::Initial | Level::Handshake | Level::ZeroRtt => {
                if first_byte & 0x0c != 0 {
                    return Err(Error::ProtocolViolation("reserved bits в Long-пакете"));
                }
            }
        }
        if !self.received[space].insert(number) {
            return Ok(());
        }
        if changed_phase {
            self.perform_key_update(!self.key_phase, true)?;
        }
        if self.role == Role::Server && matches!(level, Level::Handshake | Level::OneRtt) {
            self.address_validated = true;
            self.validate_active_path();
        }
        if self.largest_received[space].is_none_or(|value| number > value) {
            self.largest_received[space] = Some(number);
            self.largest_received_time[space] = Some(self.clock);
        }
        let result = self.process_frames(level, &plaintext, source);
        if result.is_ok() {
            self.record_ecn(level, ecn);
        }
        result
    }

    fn record_ecn(&mut self, level: Level, ecn: Option<EcnCodepoint>) {
        if !self.ecn.config().enabled() {
            return;
        }
        let Some(codepoint) = ecn else {
            return;
        };
        self.ecn_feedback = true;
        if let Some(counts) = self.ecn_received.get_mut(level.index()) {
            counts.record(codepoint);
        }
    }

    fn mark_early(&mut self, level: Level, stream_id: u64) {
        if level == Level::ZeroRtt {
            self.early_streams.insert(StreamId::from_raw(stream_id));
        }
    }

    fn process_frames(
        &mut self,
        level: Level,
        plaintext: &[u8],
        source: Option<SocketAddr>,
    ) -> Result<()> {
        if plaintext.is_empty() {
            return Err(Error::ProtocolViolation("пакет не содержит фреймов"));
        }
        let frames = Frame::decode_all(plaintext, &Limits::default()).map_err(|error| {
            if error == Error::UnexpectedEnd {
                Error::MalformedFrame("фрейм обрезан")
            } else {
                error
            }
        })?;
        let space = level.index();
        let mut ack_eliciting = false;
        let mut crypto_received = false;
        for frame in frames {
            match frame {
                Frame::Padding => {}
                Frame::Ack(ack) => self.on_ack(level, &ack)?,
                Frame::Crypto(frame) => {
                    if level == Level::ZeroRtt {
                        return Err(Error::ProtocolViolation("CRYPTO в 0-RTT"));
                    }
                    if level == Level::OneRtt && self.role == Role::Server {
                        return Err(Error::TlsHandshakeFailed);
                    }
                    ack_eliciting = true;
                    let data = self.crypto_recv[space].insert(frame.offset, &frame.data)?;
                    if !data.is_empty() {
                        if !self.client_hello_checked {
                            self.client_hello_checked = true;
                            if client_hello_uses_only_draft_transport_parameters(&data) {
                                return Err(Error::TlsHandshakeFailed);
                            }
                        }
                        self.tls.read_handshake(&data, level)?;
                        crypto_received = true;
                    }
                }
                Frame::Ping => ack_eliciting = true,
                Frame::HandshakeDone => {
                    require_one_rtt(level, "HANDSHAKE_DONE")?;
                    if self.role == Role::Server {
                        return Err(Error::ProtocolViolation("HANDSHAKE_DONE получен сервером"));
                    }
                    ack_eliciting = true;
                    self.state = State::Established;
                }
                Frame::NewToken(_) => {
                    require_one_rtt(level, "NEW_TOKEN")?;
                    if self.role == Role::Server {
                        return Err(Error::ProtocolViolation("NEW_TOKEN получен сервером"));
                    }
                    ack_eliciting = true;
                }
                Frame::ConnectionClose(frame) => {
                    self.peer_close = Some(frame);
                    self.state = State::Draining;
                    return Ok(());
                }
                Frame::Stream(frame) => {
                    require_application(level, "STREAM")?;
                    self.mark_early(level, frame.stream_id);
                    ack_eliciting = true;
                    self.on_stream_frame(frame)?;
                }
                Frame::ResetStream(frame) => {
                    require_application(level, "RESET_STREAM")?;
                    self.mark_early(level, frame.stream_id);
                    ack_eliciting = true;
                    self.on_reset_stream(frame)?;
                }
                Frame::ResetStreamAt(frame) => {
                    require_application(level, "RESET_STREAM_AT")?;
                    self.mark_early(level, frame.stream_id);
                    ack_eliciting = true;
                    self.on_reset_stream_at(frame)?;
                }
                Frame::StopSending(frame) => {
                    require_application(level, "STOP_SENDING")?;
                    self.mark_early(level, frame.stream_id);
                    ack_eliciting = true;
                    self.on_stop_sending(frame)?;
                }
                Frame::MaxData(value) => {
                    require_application(level, "MAX_DATA")?;
                    ack_eliciting = true;
                    self.on_max_data(value);
                }
                Frame::MaxStreamData(frame) => {
                    require_application(level, "MAX_STREAM_DATA")?;
                    ack_eliciting = true;
                    self.on_max_stream_data(frame)?;
                }
                Frame::MaxStreams(frame) => {
                    require_application(level, "MAX_STREAMS")?;
                    if frame.maximum_streams > crate::transport_params::MAX_STREAMS_LIMIT {
                        return Err(Error::MalformedFrame("MAX_STREAMS > 2^60"));
                    }
                    ack_eliciting = true;
                    self.on_max_streams(frame);
                }
                Frame::DataBlocked(_) => {
                    require_application(level, "DATA_BLOCKED")?;
                    ack_eliciting = true;
                }
                Frame::StreamDataBlocked(_) => {
                    require_application(level, "STREAM_DATA_BLOCKED")?;
                    ack_eliciting = true;
                }
                Frame::StreamsBlocked(frame) => {
                    require_application(level, "STREAMS_BLOCKED")?;
                    if frame.stream_limit > crate::transport_params::MAX_STREAMS_LIMIT {
                        return Err(Error::MalformedFrame("STREAMS_BLOCKED > 2^60"));
                    }
                    ack_eliciting = true;
                }
                Frame::RetireConnectionId(sequence) => {
                    require_one_rtt(level, "RETIRE_CONNECTION_ID")?;
                    if sequence >= self.cids_issued {
                        return Err(Error::ProtocolViolation(
                            "RETIRE_CONNECTION_ID для невыданного CID",
                        ));
                    }
                    ack_eliciting = true;
                    self.retire_local_cid(sequence);
                }
                Frame::NewConnectionId(frame) => {
                    require_one_rtt(level, "NEW_CONNECTION_ID")?;
                    ack_eliciting = true;
                    self.on_new_connection_id(frame)?;
                }
                Frame::PathChallenge(data) => {
                    require_one_rtt(level, "PATH_CHALLENGE")?;
                    ack_eliciting = true;
                    self.on_path_challenge(data, source);
                }
                Frame::PathResponse(data) => {
                    require_one_rtt(level, "PATH_RESPONSE")?;
                    ack_eliciting = true;
                    self.on_path_response(data, source);
                }
                #[cfg(feature = "datagram")]
                Frame::Datagram(frame) => {
                    require_application(level, "DATAGRAM")?;
                    ack_eliciting = true;
                    self.on_datagram(frame)?;
                }
            }
        }
        if ack_eliciting {
            self.ack_pending[space] = true;
        }
        if crypto_received {
            self.pump_tls()?;
        }
        self.maybe_probe_preferred_address()?;
        Ok(())
    }

    fn validate_active_path(&mut self) {
        if let Some(path) = self.active_path.as_mut() {
            path.set_validated();
        }
    }

    fn on_new_connection_id(&mut self, frame: NewConnectionIdFrame) -> Result<()> {
        if frame.retire_prior_to > frame.sequence_number {
            return Err(Error::ProtocolViolation(
                "retire_prior_to больше sequence_number",
            ));
        }
        if frame.connection_id.is_empty() {
            return Err(Error::ProtocolViolation("пустой NEW_CONNECTION_ID"));
        }
        if let Some(existing) = self.peer_cids.get(&frame.sequence_number) {
            if *existing != frame.connection_id {
                return Err(Error::ProtocolViolation(
                    "повторный NEW_CONNECTION_ID с другим CID",
                ));
            }
            return Ok(());
        }
        if frame.retire_prior_to > self.peer_retire_prior_to {
            self.peer_retire_prior_to = frame.retire_prior_to;
            let retired: Vec<u64> = self
                .peer_cids
                .range(..frame.retire_prior_to)
                .map(|(sequence, _)| *sequence)
                .collect();
            for sequence in retired {
                self.peer_cids.remove(&sequence);
                if sequence != self.remote_cid_sequence {
                    self.pending_retire_cids.push_back(sequence);
                }
            }
            if self.remote_cid_sequence < frame.retire_prior_to {
                let previous = self.remote_cid_sequence;
                self.remote_cid = Some(frame.connection_id);
                self.remote_cid_sequence = frame.sequence_number;
                self.pending_retire_cids.push_back(previous);
            }
        }
        self.peer_cids
            .insert(frame.sequence_number, frame.connection_id);
        Ok(())
    }

    fn retire_local_cid(&mut self, sequence: u64) {
        if self.local_cids.remove(&sequence).is_some() || sequence < self.cids_issued {
            self.retired_local_cids.insert(sequence);
        }
        if self.current_cid_sequence == sequence {
            if let Some((&next_sequence, &next_cid)) = self.local_cids.iter().next() {
                self.local_cid = next_cid;
                self.current_cid_sequence = next_sequence;
            }
        }
        self.pending_new_cids
            .retain(|frame| frame.sequence_number != sequence);
    }

    fn on_path_challenge(&mut self, data: [u8; PATH_CHALLENGE_LEN], source: Option<SocketAddr>) {
        let address = source.or_else(|| self.active_path.as_ref().map(PathState::remote));
        let Some(address) = address else {
            return;
        };
        if self.pending_path_responses.len() >= MAX_PENDING_PATH_RESPONSES {
            return;
        }
        if !self.pending_path_responses.contains(&(data, address)) {
            self.pending_path_responses.push_back((data, address));
        }
    }

    fn on_path_response(&mut self, data: [u8; PATH_CHALLENGE_LEN], source: Option<SocketAddr>) {
        let Some(probe) = self.probing_path.as_ref() else {
            return;
        };
        if probe.challenge() != Some(data) {
            return;
        }
        if source.is_some_and(|address| address != probe.remote()) {
            return;
        }
        self.complete_migration();
    }

    fn complete_migration(&mut self) {
        let Some(mut path) = self.probing_path.take() else {
            return;
        };
        let remote = path.remote();
        path.set_validated();
        self.active_path = Some(path);
        self.peer_address = Some(remote);
        self.address_validated = true;
        self.pending_path_responses
            .retain(|(_, address)| *address == remote);
        self.congestion.reset();
        self.recovery.reset_rtt();
        self.ecn.reset();
        self.ecn_feedback = false;
        self.pacing_deadline = None;
        self.rotate_local_cid();
        self.rotate_remote_cid();
    }

    fn rotate_local_cid(&mut self) {
        let sequence = self.cids_issued;
        let Some(generator) = self.cid_generator.as_mut() else {
            return;
        };
        let connection_id = generator.generate();
        self.cids_issued = self.cids_issued.saturating_add(1);
        let previous = self.current_cid_sequence;
        self.local_cid = connection_id;
        self.current_cid_sequence = sequence;
        self.local_cids.clear();
        self.local_cids.insert(sequence, connection_id);
        if previous != sequence {
            self.retired_local_cids.insert(previous);
        }
        self.pending_new_cids
            .retain(|frame| frame.sequence_number >= sequence);
        self.pending_new_cids.push_back(NewConnectionIdFrame {
            sequence_number: sequence,
            retire_prior_to: sequence,
            connection_id,
            stateless_reset_token: stateless_reset_token(&connection_id, sequence),
        });
    }

    fn rotate_remote_cid(&mut self) {
        let Some((&sequence, &connection_id)) = self
            .peer_cids
            .iter()
            .find(|(sequence, _)| **sequence > self.remote_cid_sequence)
        else {
            return;
        };
        self.peer_cids.remove(&sequence);
        let previous = self.remote_cid_sequence;
        self.remote_cid = Some(connection_id);
        self.remote_cid_sequence = sequence;
        if previous != sequence {
            self.pending_retire_cids.push_back(previous);
        }
    }

    fn ensure_spare_cid(&mut self) {
        if self.spare_cid_issued || self.local_cid.is_empty() {
            return;
        }
        let limit = self
            .peer_parameters
            .as_ref()
            .and_then(|parameters| parameters.active_connection_id_limit)
            .unwrap_or(2);
        if limit <= self.local_cids.len() as u64 {
            return;
        }
        self.spare_cid_issued = true;
        let sequence = self.cids_issued;
        let Some(generator) = self.cid_generator.as_mut() else {
            return;
        };
        let connection_id = generator.generate();
        self.cids_issued = self.cids_issued.saturating_add(1);
        self.local_cids.insert(sequence, connection_id);
        self.pending_new_cids.push_back(NewConnectionIdFrame {
            sequence_number: sequence,
            retire_prior_to: 0,
            connection_id,
            stateless_reset_token: stateless_reset_token(&connection_id, sequence),
        });
    }

    fn on_ack(&mut self, level: Level, ack: &AckFrame) -> Result<()> {
        let space = level.index();
        match self.largest_sent[space] {
            Some(largest) if ack.largest_acknowledged <= largest => {}
            _ => {
                return Err(Error::ProtocolViolation(
                    "ACK подтверждает неотправленный пакет",
                ))
            }
        }
        let now = self.clock;
        let exponent = self
            .peer_parameters
            .as_ref()
            .and_then(|parameters| parameters.ack_delay_exponent)
            .unwrap_or(3);
        let apply_ack_delay = level == Level::OneRtt;
        let outcome = self
            .recovery
            .on_ack(space, ack, now, apply_ack_delay, exponent);
        let rtt = self.recovery.rtt().smoothed_rtt();
        for packet in &outcome.acked {
            self.congestion
                .on_packet_acked(packet.size, packet.time_sent, now, rtt);
        }
        for packet in &outcome.lost {
            self.congestion
                .on_packet_lost(packet.size, packet.time_sent, now);
            for frame in &packet.frames {
                self.retransmit.push_back((space, frame.clone()));
            }
        }
        let newly_acked_ect0 = outcome.acked.len() as u64;
        let largest_acked_time = outcome
            .acked
            .iter()
            .max_by_key(|packet| packet.number)
            .map(|packet| packet.time_sent);
        let ecn = self.ecn.on_ack(
            space,
            ack.ecn,
            newly_acked_ect0,
            0,
            ack.largest_acknowledged,
        );
        if ecn.ce_increase > 0 {
            if let Some(sent_time) = largest_acked_time {
                self.congestion.on_ecn_ce(sent_time, now);
            }
        }
        if self.largest_acked[space].is_none_or(|current| ack.largest_acknowledged > current) {
            self.largest_acked[space] = Some(ack.largest_acknowledged);
        }
        if level == Level::OneRtt
            && !self.key_update_allowed
            && ack.largest_acknowledged >= self.key_update_first_pn
        {
            self.key_update_allowed = true;
            self.prev_rtt_packet_keys = None;
        }
        Ok(())
    }

    fn pump_tls(&mut self) -> Result<()> {
        loop {
            let mut output = Vec::new();
            let change = self.tls.write_handshake(&mut output);
            if !output.is_empty() {
                let level = if self.handshake_keys.is_none() {
                    Level::Initial
                } else if self.one_rtt_keys.is_none() {
                    Level::Handshake
                } else {
                    Level::OneRtt
                };
                self.crypto_send[level.index()].extend_from_slice(&output);
            }
            let changed = match change {
                Some(quic::KeyChange::Handshake { keys }) => {
                    self.handshake_keys = Some(keys);
                    true
                }
                Some(quic::KeyChange::OneRtt { keys, next }) => {
                    self.one_rtt_keys = Some(keys);
                    self.next_rtt_secrets = Some(next);
                    self.next_rtt_packet_keys = self
                        .next_rtt_secrets
                        .as_mut()
                        .map(quic::Secrets::next_packet_keys);
                    self.key_update_allowed = true;
                    self.key_update_first_pn = self.packet_number[Level::OneRtt.index()];
                    if self.role == Role::Client {
                        self.early_accepted = self.tls.early_data_accepted();
                        self.early_active = false;
                        self.zero_rtt_keys = None;
                    }
                    true
                }
                None => false,
            };
            if !changed && output.is_empty() {
                break;
            }
        }
        self.refresh_state()
    }

    fn refresh_state(&mut self) -> Result<()> {
        if matches!(self.state, State::Closing | State::Draining) {
            return Ok(());
        }
        let was_established = self.state == State::Established;
        if self.tls.is_handshaking() {
            self.state = if self.handshake_keys.is_some() {
                State::Handshake
            } else {
                State::Initial
            };
        } else {
            self.state = State::Established;
            if self.role == Role::Server && !was_established {
                self.handshake_done_pending = true;
            }
            if self.role == Role::Client {
                self.early_accepted = self.tls.early_data_accepted();
                self.early_active = false;
            }
        }
        if self.peer_parameters.is_none() {
            match self.tls.peer_transport_parameters()? {
                Some(parameters) => {
                    if self.role == Role::Client && self.tls.is_handshaking() {
                        if self.early_peer_parameters.is_none() {
                            self.early_peer_parameters = Some(parameters);
                        }
                    } else {
                        if self.role == Role::Server {
                            parameters.validate_client(self.remote_cid.as_ref())?;
                        } else {
                            parameters.validate_server(
                                &self.original_dcid,
                                self.retry_source_cid.as_ref(),
                            )?;
                        }
                        self.send_max_data = parameters.initial_max_data.unwrap_or(0);
                        self.peer_max_streams_bidi =
                            parameters.initial_max_streams_bidi.unwrap_or(0);
                        self.peer_max_streams_uni = parameters.initial_max_streams_uni.unwrap_or(0);
                        if let Some(max_ack_delay) = parameters.max_ack_delay {
                            self.recovery
                                .rtt_mut()
                                .set_max_ack_delay(Duration::from_millis(max_ack_delay));
                        }
                        if self.role == Role::Client {
                            self.validate_early_parameters(&parameters)?;
                        }
                        self.peer_parameters = Some(parameters);
                    }
                }
                None => {
                    if self.role == Role::Server && !self.tls.is_handshaking() {
                        return Err(Error::TlsHandshakeFailed);
                    }
                }
            }
        }
        if self.state == State::Established && !was_established {
            self.ensure_spare_cid();
        }
        self.maybe_probe_preferred_address()?;
        Ok(())
    }

    fn validate_early_parameters(&self, parameters: &TransportParameters) -> Result<()> {
        if !self.early_data_sent || self.early_accepted != Some(true) {
            return Ok(());
        }
        let Some(remembered) = self.early_peer_parameters.as_ref() else {
            return Ok(());
        };
        let limits = [
            (
                remembered.initial_max_data,
                parameters.initial_max_data,
                "initial_max_data",
            ),
            (
                remembered.initial_max_stream_data_bidi_local,
                parameters.initial_max_stream_data_bidi_local,
                "initial_max_stream_data_bidi_local",
            ),
            (
                remembered.initial_max_stream_data_bidi_remote,
                parameters.initial_max_stream_data_bidi_remote,
                "initial_max_stream_data_bidi_remote",
            ),
            (
                remembered.initial_max_stream_data_uni,
                parameters.initial_max_stream_data_uni,
                "initial_max_stream_data_uni",
            ),
            (
                remembered.initial_max_streams_bidi,
                parameters.initial_max_streams_bidi,
                "initial_max_streams_bidi",
            ),
            (
                remembered.initial_max_streams_uni,
                parameters.initial_max_streams_uni,
                "initial_max_streams_uni",
            ),
            (
                remembered.max_datagram_frame_size,
                parameters.max_datagram_frame_size,
                "max_datagram_frame_size",
            ),
            (
                remembered.active_connection_id_limit,
                parameters.active_connection_id_limit,
                "active_connection_id_limit",
            ),
        ];
        for (remembered, current, _name) in limits {
            if current.unwrap_or(0) < remembered.unwrap_or(0) {
                return Err(Error::ProtocolViolation(
                    "сервер снизил transport parameter после 0-RTT",
                ));
            }
        }
        if remembered.reset_stream_at && !parameters.reset_stream_at {
            return Err(Error::ProtocolViolation(
                "сервер отключил reset_stream_at после 0-RTT",
            ));
        }
        Ok(())
    }
}

fn cid_seed(cid: &ConnectionId) -> [u8; 32] {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(cid.as_slice());
    context.update(b"silent-quic cid");
    let digest = context.finish();
    let mut seed = [0_u8; 32];
    seed.copy_from_slice(digest.as_ref());
    seed
}

fn stateless_reset_token(cid: &ConnectionId, sequence: u64) -> [u8; 16] {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(cid.as_slice());
    context.update(&sequence.to_le_bytes());
    context.update(b"silent-quic reset");
    let digest = context.finish();
    let mut token = [0_u8; 16];
    token.copy_from_slice(&digest.as_ref()[..16]);
    token
}

fn random_path_challenge() -> Result<[u8; PATH_CHALLENGE_LEN]> {
    use ring::rand::SecureRandom;
    let mut data = [0_u8; PATH_CHALLENGE_LEN];
    ring::rand::SystemRandom::new()
        .fill(&mut data)
        .map_err(|_| Error::InvalidCryptoKey("не удалось получить PATH_CHALLENGE"))?;
    Ok(data)
}

#[derive(Default)]
struct CryptoStream {
    next: u64,
    buffered: BTreeMap<u64, Vec<u8>>,
}

impl CryptoStream {
    fn insert(&mut self, offset: u64, data: &[u8]) -> Result<Vec<u8>> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(Error::MalformedFrame("переполнение offset CRYPTO"))?;
        if end <= self.next {
            return Ok(Vec::new());
        }
        if offset > self.next {
            if offset - self.next > MAX_CRYPTO_GAP {
                return Err(Error::CryptoBufferExceeded);
            }
            let buffered: usize = self.buffered.values().map(Vec::len).sum();
            if buffered.saturating_add(data.len()) > MAX_CRYPTO_BUFFER_BYTES {
                return Err(Error::CryptoBufferExceeded);
            }
            self.buffered.entry(offset).or_insert_with(|| data.to_vec());
            if self.buffered.len() > MAX_BUFFERED_CRYPTO {
                return Err(Error::CryptoBufferExceeded);
            }
            return Ok(Vec::new());
        }
        let skip = (self.next - offset) as usize;
        let mut contiguous = data[skip..].to_vec();
        self.next = end;
        while let Some((&buffered_offset, _)) = self.buffered.iter().next() {
            if buffered_offset > self.next {
                break;
            }
            let Some(entry) = self.buffered.remove(&buffered_offset) else {
                break;
            };
            let entry_end = buffered_offset
                .checked_add(entry.len() as u64)
                .ok_or(Error::MalformedFrame("переполнение offset CRYPTO"))?;
            if entry_end <= self.next {
                continue;
            }
            let skip = (self.next - buffered_offset) as usize;
            contiguous.extend_from_slice(&entry[skip..]);
            self.next = entry_end;
        }
        Ok(contiguous)
    }
}

fn client_hello_uses_only_draft_transport_parameters(data: &[u8]) -> bool {
    let Some(body) = client_hello_body(data) else {
        return false;
    };
    let Some(extensions) = client_hello_extensions(body) else {
        return false;
    };
    let mut position = 0usize;
    let mut has_rfc = false;
    let mut has_draft = false;
    while position < extensions.len() {
        let Some(header) = extensions.get(position..position + 4) else {
            return false;
        };
        let extension_type = u16::from_be_bytes([header[0], header[1]]);
        let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
        position += 4;
        if extensions.get(position..position + length).is_none() {
            return false;
        }
        position += length;
        match extension_type {
            0x0039 => has_rfc = true,
            0xffa5 => has_draft = true,
            _ => {}
        }
    }
    has_draft && !has_rfc
}

fn client_hello_body(data: &[u8]) -> Option<&[u8]> {
    if data.first() != Some(&0x01) {
        return None;
    }
    let length_bytes = data.get(1..4)?;
    let length = (usize::from(length_bytes[0]) << 16)
        | (usize::from(length_bytes[1]) << 8)
        | usize::from(length_bytes[2]);
    data.get(4..4 + length)
}

fn client_hello_extensions(body: &[u8]) -> Option<&[u8]> {
    let mut position = 2 + 32;
    let session_id_len = usize::from(*body.get(position)?);
    position += 1 + session_id_len;
    let cipher_suites_len = usize::from(read_u16(body, position)?);
    position += 2 + cipher_suites_len;
    let compression_len = usize::from(*body.get(position)?);
    position += 1 + compression_len;
    let extensions_len = usize::from(read_u16(body, position)?);
    position += 2;
    body.get(position..position + extensions_len)
}

fn read_u16(data: &[u8], position: usize) -> Option<u16> {
    let bytes = data.get(position..position + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn require_one_rtt(level: Level, name: &'static str) -> Result<()> {
    if level == Level::OneRtt {
        Ok(())
    } else {
        Err(Error::ProtocolViolation(name))
    }
}

fn require_application(level: Level, name: &'static str) -> Result<()> {
    if level.is_application() {
        Ok(())
    } else {
        Err(Error::ProtocolViolation(name))
    }
}

fn direction_index(direction: Direction) -> usize {
    match direction {
        Direction::Bidi => 0,
        Direction::Uni => 1,
    }
}

fn append_frame(payload: &mut Vec<u8>, budget: usize, frame: &Frame) -> Result<bool> {
    let encoded = frame.encode_to_vec()?;
    if payload.len() + encoded.len() > budget {
        return Ok(false);
    }
    payload.extend_from_slice(&encoded);
    Ok(true)
}

fn ack_frame(received: &BTreeSet<u64>, ack_delay: u64, ecn: Option<EcnCounts>) -> Option<AckFrame> {
    let mut numbers = received.iter().rev();
    let mut largest = *numbers.next()?;
    let mut smallest = largest;
    let mut ranges = Vec::new();
    for &number in numbers {
        if number + 1 == smallest {
            smallest = number;
        } else {
            ranges.push(AckRange { smallest, largest });
            largest = number;
            smallest = number;
        }
    }
    ranges.push(AckRange { smallest, largest });
    Some(AckFrame {
        largest_acknowledged: ranges.first().map_or(0, |range| range.largest),
        ack_delay,
        ranges,
        ecn,
    })
}

fn decoded_packet_length(
    decoded: &crate::header::DecodedHeader,
    remaining: usize,
) -> Result<Option<usize>> {
    match decoded.header {
        Header::Long(_) => {
            let layout = decoded.layout.ok_or(Error::UnexpectedEnd)?;
            let length = usize::from(layout.packet_number_len)
                .checked_add(layout.payload_len.ok_or(Error::UnexpectedEnd)?)
                .ok_or(Error::LengthExceedsPacket)?;
            Ok(Some(
                layout
                    .packet_number_offset
                    .checked_add(length)
                    .ok_or(Error::LengthExceedsPacket)?,
            ))
        }
        Header::Short(_) => Ok(decoded.layout.map(|_| remaining)),
        Header::Retry(_) | Header::VersionNegotiation(_) => Ok(None),
    }
}

fn pad_initial(payload: &mut Vec<u8>, dcid_len: usize, scid_len: usize, number_len: u8) {
    for _ in 0..4 {
        let length = payload.len() + TAG_LEN + usize::from(number_len);
        let header = 1
            + 4
            + 1
            + dcid_len
            + 1
            + scid_len
            + 1
            + crate::varint::encoded_len(length as u64)
            + usize::from(number_len);
        let total = header + payload.len() + TAG_LEN;
        if total >= MAX_DATAGRAM_SIZE {
            break;
        }
        payload.resize(payload.len() + (MAX_DATAGRAM_SIZE - total), 0);
    }
}

fn protect_rustls(
    header: &dyn HeaderProtectionKey,
    packet_key: &dyn PacketKey,
    packet: &mut Vec<u8>,
    layout: PacketLayout,
    number: u64,
) -> Result<()> {
    let payload_offset = layout.payload_offset;
    let (packet_header, payload) = packet.split_at_mut(payload_offset);
    let tag = packet_key
        .encrypt_in_place(number, packet_header, payload)
        .map_err(|_| Error::EncryptionFailed)?;
    packet.extend_from_slice(tag.as_ref());
    let sample_start = layout.header_protection_sample_offset();
    let sample_end = sample_start
        .checked_add(header.sample_len())
        .ok_or(Error::LengthExceedsPacket)?;
    let sample = packet
        .get(sample_start..sample_end)
        .ok_or(Error::UnexpectedEnd)?
        .to_vec();
    let number_offset = layout.packet_number_offset;
    let number_len = usize::from(layout.packet_number_len);
    let start = number_offset
        .checked_sub(1)
        .ok_or(Error::LengthExceedsPacket)?;
    let end = start
        .checked_add(number_len)
        .ok_or(Error::LengthExceedsPacket)?;
    let (first_part, rest) = packet.split_at_mut(1);
    let first = first_part.first_mut().ok_or(Error::UnexpectedEnd)?;
    let number_bytes = rest.get_mut(start..end).ok_or(Error::LengthExceedsPacket)?;
    header
        .encrypt_in_place(&sample, first, number_bytes)
        .map_err(|_| Error::EncryptionFailed)
}

fn remove_header_protection_rustls(
    header: &dyn HeaderProtectionKey,
    packet: &mut [u8],
    layout: PacketLayout,
) -> Result<PacketLayout> {
    let number_offset = layout.packet_number_offset;
    let sample_start = layout.header_protection_sample_offset();
    let sample_end = sample_start
        .checked_add(header.sample_len())
        .ok_or(Error::LengthExceedsPacket)?;
    let sample = packet
        .get(sample_start..sample_end)
        .ok_or(Error::UnexpectedEnd)?
        .to_vec();
    {
        let start = number_offset
            .checked_sub(1)
            .ok_or(Error::LengthExceedsPacket)?;
        let end = start.checked_add(4).ok_or(Error::LengthExceedsPacket)?;
        let (first_part, rest) = packet.split_at_mut(1);
        let first = first_part.first_mut().ok_or(Error::UnexpectedEnd)?;
        let number_bytes = rest.get_mut(start..end).ok_or(Error::UnexpectedEnd)?;
        header
            .decrypt_in_place(&sample, first, number_bytes)
            .map_err(|_| Error::DecryptionFailed)?;
    }
    let first_byte = *packet.first().ok_or(Error::UnexpectedEnd)?;
    let number_len = (first_byte & 0x03) + 1;
    let number_end = number_offset
        .checked_add(usize::from(number_len))
        .ok_or(Error::LengthExceedsPacket)?;
    let protected_len = if first_byte & 0x80 != 0 {
        usize::from(layout.packet_number_len)
            .checked_add(layout.payload_len.ok_or(Error::UnexpectedEnd)?)
            .and_then(|declared| declared.checked_sub(usize::from(number_len)))
            .ok_or(Error::LengthExceedsPacket)?
    } else {
        packet
            .len()
            .checked_sub(number_end)
            .ok_or(Error::LengthExceedsPacket)?
    };
    if protected_len < TAG_LEN {
        return Err(Error::InvalidPacketLength("payload короче AEAD-тега"));
    }
    if number_end
        .checked_add(protected_len)
        .is_none_or(|total| total > packet.len())
    {
        return Err(Error::LengthExceedsPacket);
    }
    Ok(PacketLayout {
        packet_number_offset: number_offset,
        packet_number_len: number_len,
        payload_offset: number_end,
        payload_len: Some(protected_len),
    })
}

fn decrypt_rustls(
    packet_key: &dyn PacketKey,
    packet: &mut [u8],
    layout: PacketLayout,
    largest: u64,
) -> Result<(u64, Vec<u8>)> {
    let number_offset = layout.packet_number_offset;
    let truncated = packet_number::read(
        packet.get(number_offset..).ok_or(Error::UnexpectedEnd)?,
        layout.packet_number_len,
    )?;
    let number = packet_number::decode(largest, truncated, layout.packet_number_len)?;
    let header_end = layout.payload_offset;
    let protected_len = layout
        .payload_len
        .ok_or(Error::InvalidPacketLength("у layout нет длины payload"))?;
    let (header, payload) = packet.split_at_mut(header_end);
    let payload = payload
        .get_mut(..protected_len)
        .ok_or(Error::LengthExceedsPacket)?;
    let plaintext = packet_key
        .decrypt_in_place(number, header, payload)
        .map_err(|_| Error::DecryptionFailed)?;
    Ok((number, plaintext.to_vec()))
}

fn unprotect_rustls(
    header: &dyn HeaderProtectionKey,
    packet_key: &dyn PacketKey,
    packet: &mut [u8],
    layout: PacketLayout,
    largest: u64,
) -> Result<(u64, Vec<u8>)> {
    let layout = remove_header_protection_rustls(header, packet, layout)?;
    decrypt_rustls(packet_key, packet, layout, largest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::CertifiedKey;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::crypto::CryptoProvider;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use std::net::Ipv4Addr;

    #[derive(Debug)]
    struct AcceptAny(Arc<CryptoProvider>);

    impl ServerCertVerifier for AcceptAny {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> std::result::Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    fn certified() -> CertifiedKey<rcgen::KeyPair> {
        rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("cert")
    }

    #[allow(deprecated)]
    fn configs_with_alpn(
        client_alpn: &[&[u8]],
        server_alpn: &[&[u8]],
    ) -> (Arc<ClientConfig>, Arc<ServerConfig>) {
        configs_with_early_data(client_alpn, server_alpn, false)
    }

    #[allow(deprecated)]
    fn configs_with_early_data(
        client_alpn: &[&[u8]],
        server_alpn: &[&[u8]],
        enable_early_data: bool,
    ) -> (Arc<ClientConfig>, Arc<ServerConfig>) {
        let certified = certified();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let chain = vec![certified.cert.der().clone()];
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let mut server = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("server versions")
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .expect("server cert");
        server.alpn_protocols = server_alpn.iter().map(|value| value.to_vec()).collect();
        let mut client = ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("client versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
            .with_no_client_auth();
        client.alpn_protocols = client_alpn.iter().map(|value| value.to_vec()).collect();
        client.enable_early_data = enable_early_data;
        (Arc::new(client), Arc::new(server))
    }

    fn cid(bytes: &[u8]) -> ConnectionId {
        ConnectionId::from_slice(bytes).expect("cid")
    }

    fn transport_parameters() -> TransportParameters {
        TransportParameters {
            max_idle_timeout: Some(30_000),
            max_udp_payload_size: Some(1200),
            initial_max_data: Some(1_000_000),
            initial_max_stream_data_bidi_local: Some(1_000_000),
            initial_max_stream_data_bidi_remote: Some(1_000_000),
            initial_max_stream_data_uni: Some(1_000_000),
            initial_max_streams_bidi: Some(128),
            initial_max_streams_uni: Some(128),
            max_datagram_frame_size: Some(1200),
            ..TransportParameters::default()
        }
    }

    fn small_parameters() -> TransportParameters {
        TransportParameters {
            max_idle_timeout: Some(30_000),
            max_udp_payload_size: Some(1200),
            initial_max_data: Some(16),
            initial_max_stream_data_bidi_local: Some(8),
            initial_max_stream_data_bidi_remote: Some(8),
            initial_max_stream_data_uni: Some(8),
            initial_max_streams_bidi: Some(8),
            initial_max_streams_uni: Some(8),
            max_datagram_frame_size: Some(1200),
            ..TransportParameters::default()
        }
    }

    fn new_pair_with_parameters(
        client_parameters: TransportParameters,
        server_parameters: TransportParameters,
    ) -> (Connection, Connection) {
        let (client_config, server_config) = configs_with_alpn(&[b"h3"], &[b"h3"]);
        let client_cid = cid(&[1, 2, 3, 4]);
        let server_cid = cid(&[5, 6, 7, 8]);
        let initial_dcid = cid(&[9, 10, 11, 12]);
        let client = Connection::new_client(
            client_config,
            ServerName::try_from("localhost").expect("name").to_owned(),
            client_cid,
            initial_dcid,
            client_parameters,
        )
        .expect("client");
        let server =
            Connection::new_server(server_config, server_cid, initial_dcid, server_parameters)
                .expect("server");
        (client, server)
    }

    fn new_pair_with_alpn(
        client_alpn: &[&[u8]],
        server_alpn: &[&[u8]],
    ) -> (Connection, Connection) {
        let (client_config, server_config) = configs_with_alpn(client_alpn, server_alpn);
        let client_cid = cid(&[1, 2, 3, 4]);
        let server_cid = cid(&[5, 6, 7, 8]);
        let initial_dcid = cid(&[9, 10, 11, 12]);
        let client = Connection::new_client(
            client_config,
            ServerName::try_from("localhost").expect("name").to_owned(),
            client_cid,
            initial_dcid,
            transport_parameters(),
        )
        .expect("client");
        let server = Connection::new_server(
            server_config,
            server_cid,
            initial_dcid,
            transport_parameters(),
        )
        .expect("server");
        (client, server)
    }

    fn new_pair() -> (Connection, Connection) {
        new_pair_with_alpn(&[b"h3", b"http/1.1"], &[b"h3", b"http/1.1"])
    }

    fn drive(client: &mut Connection, server: &mut Connection, max_rounds: usize) {
        for _ in 0..max_rounds {
            let mut progress = false;
            while let Some(datagram) = client.poll_transmit().expect("client tx") {
                server.receive(&datagram).expect("server rx");
                progress = true;
            }
            while let Some(datagram) = server.poll_transmit().expect("server tx") {
                client.receive(&datagram).expect("client rx");
                progress = true;
            }
            if !progress {
                break;
            }
        }
    }

    fn drive_with_peer(
        client: &mut Connection,
        server: &mut Connection,
        peer: SocketAddr,
        max_rounds: usize,
    ) {
        for _ in 0..max_rounds {
            let mut progress = false;
            while let Some(datagram) = client.poll_transmit().expect("client tx") {
                server
                    .receive_from(&datagram, peer)
                    .expect("server rx via peer");
                progress = true;
            }
            while let Some(datagram) = server.poll_transmit().expect("server tx") {
                client.receive(&datagram).expect("client rx");
                progress = true;
            }
            if !progress {
                break;
            }
        }
    }

    fn addressed_pair(
        client_parameters: TransportParameters,
        server_parameters: TransportParameters,
        client_config: ConnectionConfig,
        server_config: ConnectionConfig,
    ) -> (Connection, Connection, SocketAddr, SocketAddr) {
        addressed_pair_with_options(
            client_parameters,
            server_parameters,
            client_config,
            server_config,
            ServerOptions::default(),
        )
    }

    fn addressed_pair_with_options(
        client_parameters: TransportParameters,
        server_parameters: TransportParameters,
        client_config: ConnectionConfig,
        server_config: ConnectionConfig,
        server_options: impl Into<ServerOptionsWithPreferredAddress>,
    ) -> (Connection, Connection, SocketAddr, SocketAddr) {
        let (client_tls, server_tls) = configs_with_alpn(&[b"h3"], &[b"h3"]);
        let initial_dcid = cid(&[9, 10, 11, 12]);
        let client_address: SocketAddr = "127.0.0.1:51000".parse().expect("client addr");
        let server_address: SocketAddr = "127.0.0.1:4433".parse().expect("server addr");
        let mut client = Connection::new_client_with_config(
            client_tls,
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[1, 2, 3, 4]),
            initial_dcid,
            client_parameters,
            client_config,
        )
        .expect("client");
        let mut server = Connection::new_server_with_config(
            server_tls,
            cid(&[5, 6, 7, 8]),
            initial_dcid,
            server_parameters,
            server_options,
            server_config,
        )
        .expect("server");
        client.set_peer_address(server_address);
        server.set_peer_address(client_address);
        drive_addressed(&mut client, &mut server, client_address, server_address, 80);
        (client, server, client_address, server_address)
    }

    fn drive_addressed(
        client: &mut Connection,
        server: &mut Connection,
        client_address: SocketAddr,
        server_address: SocketAddr,
        max_rounds: usize,
    ) {
        let start = Instant::now();
        for round in 0..max_rounds {
            let now = start + Duration::from_millis(round as u64);
            let mut progress = false;
            while let Some((datagram, ecn, address)) =
                client.poll_transmit_to_ecn_at(now).expect("tx")
            {
                assert_eq!(address, server_address);
                server
                    .on_datagram_from_at_with_ecn(
                        now,
                        client_address,
                        &datagram,
                        ecn.or(Some(EcnCodepoint::NotEct)),
                    )
                    .expect("server rx");
                progress = true;
            }
            while let Some((datagram, ecn, address)) =
                server.poll_transmit_to_ecn_at(now).expect("tx")
            {
                assert_eq!(address, client_address);
                client
                    .on_datagram_from_at_with_ecn(now, server_address, &datagram, ecn)
                    .expect("client rx");
                progress = true;
            }
            if !progress {
                break;
            }
        }
    }

    fn pair(max_rounds: usize) -> (Connection, Connection) {
        let (mut client, mut server) = new_pair();
        drive(&mut client, &mut server, max_rounds);
        (client, server)
    }

    fn retry_pair(
        initial_dcid: ConnectionId,
        server_cid: ConnectionId,
        peer: SocketAddr,
        early_data: EarlyDataPolicy,
    ) -> (Connection, Connection, Arc<ClientConfig>, Arc<ServerConfig>) {
        let (client_config, server_config) = configs_with_early_data(&[b"h3"], &[b"h3"], true);
        let client = Connection::new_client(
            Arc::clone(&client_config),
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[1, 2, 3, 4]),
            initial_dcid,
            transport_parameters(),
        )
        .expect("client");
        let server = Connection::new_server_with_options(
            Arc::clone(&server_config),
            server_cid,
            initial_dcid,
            transport_parameters(),
            ServerOptions {
                early_data,
                retry: Some(RetryConfig::new([0x42; 32], Duration::from_secs(10))),
                peer_address: Some(peer),
            },
        )
        .expect("server");
        (client, server, client_config, server_config)
    }

    #[test]
    fn client_server_handshake_reaches_established() {
        let (client, server) = pair(20);
        assert_eq!(client.state(), State::Established);
        assert_eq!(server.state(), State::Established);
        assert_eq!(client.alpn_protocol(), Some(b"h3".as_slice()));
        assert_eq!(server.alpn_protocol(), Some(b"h3".as_slice()));
    }

    #[test]
    fn retry_handshake_switches_cids_and_validates_address() {
        let peer: SocketAddr = "127.0.0.1:4433".parse().expect("peer");
        let initial_dcid = cid(&[9, 10, 11, 12]);
        let server_cid = cid(&[5, 6, 7, 8]);
        let (mut client, mut server, _, _) =
            retry_pair(initial_dcid, server_cid, peer, EarlyDataPolicy::Disabled);
        let initial = client
            .poll_transmit()
            .expect("tx")
            .expect("initial datagram");
        server.receive_from(&initial, peer).expect("server rx");
        let retry = server
            .poll_transmit()
            .expect("retry tx")
            .expect("retry datagram");
        let decoded = Header::decode(&retry, 0).expect("decode retry");
        assert_eq!(decoded.header.packet_type(), PacketType::Retry);
        client.receive(&retry).expect("client rx retry");
        assert_eq!(client.retry_count(), 1);
        assert_eq!(client.remote_cid(), Some(server_cid));
        drive_with_peer(&mut client, &mut server, peer, 40);
        assert_eq!(client.state(), State::Established);
        assert_eq!(server.state(), State::Established);
        assert!(server.address_validated());
        let params = client.peer_parameters().expect("client params");
        assert_eq!(
            params.original_destination_connection_id,
            Some(initial_dcid)
        );
        assert_eq!(params.retry_source_connection_id, Some(server_cid));
    }

    #[test]
    fn retry_token_is_required_after_retry() {
        let peer: SocketAddr = "127.0.0.1:4434".parse().expect("peer");
        let initial_dcid = cid(&[0x21, 0x22]);
        let (mut client, mut server, _, _) = retry_pair(
            initial_dcid,
            cid(&[0x31, 0x32]),
            peer,
            EarlyDataPolicy::Disabled,
        );
        let initial = client
            .poll_transmit()
            .expect("tx")
            .expect("initial datagram");
        server.receive_from(&initial, peer).expect("server rx");
        let retry = server
            .poll_transmit()
            .expect("retry tx")
            .expect("retry datagram");
        client.receive(&retry).expect("client rx retry");
        client.initial_token = Bytes::from_static(b"bogus-token");
        let tampered = client
            .poll_transmit()
            .expect("tx")
            .expect("initial datagram");
        assert_eq!(
            server.receive_from(&tampered, peer),
            Err(Error::InvalidToken)
        );
    }

    #[test]
    fn zero_rtt_stream_is_delivered_when_allowed() {
        let peer: SocketAddr = "127.0.0.1:4435".parse().expect("peer");
        let (client_config, server_config) = configs_with_early_data(&[b"h3"], &[b"h3"], true);
        let params = transport_parameters();
        let mut client = Connection::new_client(
            Arc::clone(&client_config),
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[1, 2, 3, 4]),
            cid(&[9, 10, 11, 12]),
            params.clone(),
        )
        .expect("client");
        let mut server = Connection::new_server_with_options(
            Arc::clone(&server_config),
            cid(&[5, 6, 7, 8]),
            cid(&[9, 10, 11, 12]),
            params.clone(),
            ServerOptions {
                early_data: EarlyDataPolicy::Allow,
                retry: None,
                peer_address: Some(peer),
            },
        )
        .expect("server");
        drive_with_peer(&mut client, &mut server, peer, 40);
        assert_eq!(client.state(), State::Established);
        let remembered = client.peer_parameters().cloned().expect("remembered");

        let mut client = Connection::new_client(
            client_config,
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[0x11, 0x12, 0x13, 0x14]),
            cid(&[0x21, 0x22, 0x23, 0x24]),
            params.clone(),
        )
        .expect("resumed client");
        assert!(client.zero_rtt_keys.is_some());
        client.enable_early_data(&remembered).expect("enable 0-rtt");
        let id = client.open_bidi().expect("early stream");
        client
            .write_stream(id, b"early-data", true)
            .expect("early write");
        let mut server = Connection::new_server_with_options(
            server_config,
            cid(&[0x31, 0x32, 0x33, 0x34]),
            cid(&[0x21, 0x22, 0x23, 0x24]),
            params,
            ServerOptions {
                early_data: EarlyDataPolicy::Allow,
                retry: None,
                peer_address: Some(peer),
            },
        )
        .expect("resumed server");
        drive_with_peer(&mut client, &mut server, peer, 40);
        assert_eq!(client.state(), State::Established);
        assert_eq!(client.early_data_accepted(), Some(true));
        assert_eq!(server.accept_bidi(), Some(id));
        assert!(server.is_early_stream(id));
        let mut buffer = [0_u8; 16];
        let (len, fin) = server.read_stream(id, &mut buffer).expect("read early");
        assert_eq!(&buffer[..len], b"early-data");
        assert!(fin);
    }

    #[test]
    fn zero_rtt_stream_is_rejected_when_disabled() {
        let peer: SocketAddr = "127.0.0.1:4436".parse().expect("peer");
        let (client_config, server_config) = configs_with_early_data(&[b"h3"], &[b"h3"], true);
        let params = transport_parameters();
        let mut client = Connection::new_client(
            Arc::clone(&client_config),
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[1, 2, 3, 4]),
            cid(&[9, 10, 11, 12]),
            params.clone(),
        )
        .expect("client");
        let mut server = Connection::new_server_with_options(
            Arc::clone(&server_config),
            cid(&[5, 6, 7, 8]),
            cid(&[9, 10, 11, 12]),
            params.clone(),
            ServerOptions {
                early_data: EarlyDataPolicy::Allow,
                retry: None,
                peer_address: Some(peer),
            },
        )
        .expect("server");
        drive_with_peer(&mut client, &mut server, peer, 40);
        let remembered = client.peer_parameters().cloned().expect("remembered");

        let mut client = Connection::new_client(
            client_config,
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[0x11, 0x12, 0x13, 0x14]),
            cid(&[0x21, 0x22, 0x23, 0x24]),
            params.clone(),
        )
        .expect("resumed client");
        client.enable_early_data(&remembered).expect("enable 0-rtt");
        let id = client.open_bidi().expect("early stream");
        client
            .write_stream(id, b"early-data", true)
            .expect("early write");
        let mut server = Connection::new_server_with_options(
            server_config,
            cid(&[0x31, 0x32, 0x33, 0x34]),
            cid(&[0x21, 0x22, 0x23, 0x24]),
            params,
            ServerOptions {
                early_data: EarlyDataPolicy::Disabled,
                retry: None,
                peer_address: Some(peer),
            },
        )
        .expect("resumed server");
        drive_with_peer(&mut client, &mut server, peer, 40);
        assert_eq!(client.state(), State::Established);
        assert_eq!(client.early_data_accepted(), Some(false));
        assert_eq!(server.accept_bidi(), None);
    }

    #[test]
    fn crypto_frame_in_zero_rtt_is_a_protocol_violation() {
        let (_client, mut server) = pair(20);
        let frame = Frame::Crypto(CryptoFrame {
            offset: 0,
            data: Bytes::from_static(b"tls"),
        })
        .encode_to_vec()
        .expect("encode");
        assert_eq!(
            server.process_frames(Level::ZeroRtt, &frame, None),
            Err(Error::ProtocolViolation("CRYPTO в 0-RTT"))
        );
    }

    #[test]
    fn key_update_rotates_keys_and_keeps_streams_working() {
        let (mut client, mut server) = pair(20);
        assert!(!client.key_phase());
        client.initiate_key_update().expect("key update");
        assert!(client.key_phase());
        assert_eq!(client.key_update_count(), 1);
        let id = client.open_bidi().expect("open");
        client
            .write_stream(id, b"after-update", true)
            .expect("write");
        drive(&mut client, &mut server, 20);
        assert!(server.key_phase());
        assert_eq!(server.key_update_count(), 1);
        assert_eq!(server.accept_bidi(), Some(id));
        let mut buffer = [0_u8; 16];
        let (len, fin) = server.read_stream(id, &mut buffer).expect("read");
        assert_eq!(&buffer[..len], b"after-update");
        assert!(fin);
        assert!(client.key_update_allowed);
        client.initiate_key_update().expect("second key update");
        assert!(!client.key_phase());
    }

    #[test]
    fn key_update_is_rate_limited_before_ack() {
        let (mut client, mut server) = pair(20);
        client.initiate_key_update().expect("key update");
        assert_eq!(
            client.initiate_key_update(),
            Err(Error::KeyUpdate("предыдущий Key Update не подтверждён"))
        );
        drive(&mut client, &mut server, 10);
    }

    fn client_hello_with_extensions(extensions: &[(u16, &[u8])]) -> Vec<u8> {
        let mut encoded = Vec::new();
        for (id, data) in extensions {
            encoded.extend_from_slice(&id.to_be_bytes());
            encoded.extend_from_slice(&(data.len() as u16).to_be_bytes());
            encoded.extend_from_slice(data);
        }
        let mut body = Vec::new();
        body.extend_from_slice(&[0x03, 0x03]);
        body.extend_from_slice(&[0u8; 32]);
        body.push(0);
        body.extend_from_slice(&2u16.to_be_bytes());
        body.extend_from_slice(&[0x13, 0x01]);
        body.push(1);
        body.push(0);
        body.extend_from_slice(&(encoded.len() as u16).to_be_bytes());
        body.extend_from_slice(&encoded);
        let mut message = vec![0x01];
        message.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        message.extend_from_slice(&body);
        message
    }

    #[test]
    fn draft_only_transport_parameters_are_detected() {
        assert!(client_hello_uses_only_draft_transport_parameters(
            &client_hello_with_extensions(&[(0xffa5, b"draft")])
        ));
        assert!(!client_hello_uses_only_draft_transport_parameters(
            &client_hello_with_extensions(&[(0x0039, b"rfc")])
        ));
        assert!(!client_hello_uses_only_draft_transport_parameters(
            &client_hello_with_extensions(&[(0x0039, b"rfc"), (0xffa5, b"draft")])
        ));
        assert!(!client_hello_uses_only_draft_transport_parameters(&[
            0x02, 0, 0, 0
        ]));
        assert!(!client_hello_uses_only_draft_transport_parameters(&[
            0x01, 0, 0, 9, 0
        ]));
    }

    #[test]
    fn alpn_negotiates_http11_when_offered() {
        let (mut client, mut server) = new_pair_with_alpn(&[b"http/1.1"], &[b"h3", b"http/1.1"]);
        drive(&mut client, &mut server, 20);
        assert_eq!(client.state(), State::Established);
        assert_eq!(client.alpn_protocol(), Some(b"http/1.1".as_slice()));
        assert_eq!(server.alpn_protocol(), Some(b"http/1.1".as_slice()));
    }

    #[test]
    fn negotiated_transport_parameters_are_exposed() {
        let (client, server) = pair(20);
        let client_peer = client.peer_parameters().expect("client peer params");
        assert_eq!(client_peer.max_idle_timeout, Some(30_000));
        assert_eq!(client_peer.max_datagram_frame_size, Some(1200));
        assert_eq!(
            client_peer.initial_source_connection_id,
            Some(cid(&[5, 6, 7, 8]))
        );
        assert_eq!(
            client_peer.original_destination_connection_id,
            Some(cid(&[9, 10, 11, 12]))
        );
        let server_peer = server.peer_parameters().expect("server peer params");
        assert_eq!(server_peer.initial_max_data, Some(1_000_000));
        assert_eq!(
            server_peer.initial_source_connection_id,
            Some(cid(&[1, 2, 3, 4]))
        );
        assert_eq!(server_peer.original_destination_connection_id, None);
    }

    #[test]
    fn duplicate_and_corrupted_datagrams_do_not_panic() {
        let (mut client, mut server) = new_pair();
        let first = client
            .poll_transmit()
            .expect("tx")
            .expect("initial datagram");
        server.receive(&first).expect("first rx");
        server.receive(&first).expect("duplicate rx");
        let mut corrupted = first.clone();
        if let Some(byte) = corrupted.last_mut() {
            *byte ^= 0xff;
        }
        assert!(server.receive(&corrupted).is_err());
        assert!(server.receive(&[0xc0, 0x00]).is_err());
        assert!(server.receive(&[]).is_ok());
        assert_eq!(server.received[0].len(), 1);
    }

    #[test]
    fn connection_close_transitions_to_draining() {
        let (mut client, mut server) = pair(20);
        client.close(0x1234, b"bye".to_vec());
        let datagram = client.poll_transmit().expect("tx").expect("close packet");
        server.receive(&datagram).expect("rx close");
        assert_eq!(client.state(), State::Draining);
        assert_eq!(server.state(), State::Draining);
        let frame = server.peer_close().expect("peer close");
        assert_eq!(frame.error_code, 0x1234);
    }

    #[test]
    fn pto_timeout_queues_probe() {
        let (mut client, _server) = new_pair();
        let _ = client.poll_transmit().expect("tx").expect("initial");
        let deadline = client.timeout().expect("pto armed");
        client.on_timeout(deadline);
        assert!(client.poll_transmit().expect("probe tx").is_some());
    }

    #[test]
    fn crypto_stream_reassembles_and_ignores_duplicates() {
        let mut stream = CryptoStream::default();
        assert_eq!(stream.insert(3, b"def").expect("buffer"), Vec::<u8>::new());
        assert_eq!(
            stream.insert(0, b"abc").expect("append"),
            b"abcdef".to_vec()
        );
        assert_eq!(
            stream.insert(0, b"abc").expect("duplicate"),
            Vec::<u8>::new()
        );
        assert_eq!(stream.insert(5, b"efgh").expect("overlap"), b"fgh".to_vec());
    }

    #[test]
    fn ack_frame_compresses_ranges() {
        let mut received = BTreeSet::new();
        for number in [1, 2, 3, 7, 9, 10] {
            received.insert(number);
        }
        let ack = ack_frame(&received, 0, None).expect("ack");
        assert_eq!(ack.largest_acknowledged, 10);
        assert_eq!(
            ack.ranges,
            vec![
                AckRange {
                    smallest: 9,
                    largest: 10
                },
                AckRange {
                    smallest: 7,
                    largest: 7
                },
                AckRange {
                    smallest: 1,
                    largest: 3
                },
            ]
        );
        assert!(ack_frame(&BTreeSet::new(), 0, None).is_none());
    }

    #[test]
    fn initial_packets_are_padded() {
        let (mut client, _server) = new_pair();
        let datagram = client.poll_transmit().expect("tx").expect("initial");
        assert!(datagram.len() >= MAX_DATAGRAM_SIZE);
        let decoded = Header::decode(&datagram, 0).expect("decode");
        assert_eq!(decoded.header.packet_type(), PacketType::Initial);
    }

    fn has_event(
        connection: &mut Connection,
        predicate: impl Fn(&ConnectionEvent) -> bool,
    ) -> bool {
        let mut found = false;
        while let Some(event) = connection.poll_event() {
            if predicate(&event) {
                found = true;
            }
        }
        found
    }

    #[test]
    fn bidi_stream_roundtrip_in_both_directions() {
        let (mut client, mut server) = pair(20);
        let id = client.open_bidi().expect("open bidi");
        assert_eq!(id.raw(), 0);
        let written = client.write_stream(id, b"ping", true).expect("write");
        assert_eq!(written.accepted, 4);
        assert!(written.fin);
        assert!(!written.blocked);
        drive(&mut client, &mut server, 10);
        assert_eq!(server.accept_bidi(), Some(id));
        assert!(has_event(&mut server, |event| matches!(
            event,
            ConnectionEvent::StreamOpened {
                id: opened,
                direction: Direction::Bidi
            } if *opened == id
        )));
        let mut buf = [0u8; 16];
        let (len, fin) = server.read_stream(id, &mut buf).expect("read");
        assert_eq!(&buf[..len], b"ping");
        assert!(fin);
        assert!(has_event(&mut server, |event| matches!(
            event,
            ConnectionEvent::StreamFinished(stream) if *stream == id
        )));
        let written = server.write_stream(id, b"pong", true).expect("write back");
        assert_eq!(written.accepted, 4);
        drive(&mut client, &mut server, 10);
        let (len, fin) = client.read_stream(id, &mut buf).expect("read back");
        assert_eq!(&buf[..len], b"pong");
        assert!(fin);
    }

    #[test]
    fn uni_streams_are_unidirectional() {
        let (mut client, mut server) = pair(20);
        let id = client.open_uni().expect("open uni");
        assert_eq!(id.raw(), 2);
        assert!(client.stream(id).expect("stream").recv().is_none());
        client.write_stream(id, b"hello", true).expect("write");
        drive(&mut client, &mut server, 10);
        assert_eq!(server.accept_uni(), Some(id));
        let mut buf = [0u8; 8];
        let (len, fin) = server.read_stream(id, &mut buf).expect("read");
        assert_eq!(&buf[..len], b"hello");
        assert!(fin);
        assert_eq!(
            server.write_stream(id, b"x", false),
            Err(Error::StreamNotWritable)
        );
        assert_eq!(
            client.read_stream(id, &mut buf),
            Err(Error::StreamNotReadable)
        );

        let reverse = server.open_uni().expect("server uni");
        assert_eq!(reverse.raw(), 3);
        server.write_stream(reverse, b"back", true).expect("write");
        drive(&mut client, &mut server, 10);
        assert_eq!(client.accept_uni(), Some(reverse));
        let (len, fin) = client.read_stream(reverse, &mut buf).expect("read");
        assert_eq!(&buf[..len], b"back");
        assert!(fin);
    }

    #[test]
    fn stream_fin_preserves_order_across_writes() {
        let (mut client, mut server) = pair(20);
        let id = client.open_bidi().expect("open");
        client.write_stream(id, b"one", false).expect("first");
        client.write_stream(id, b"two", false).expect("second");
        client.write_stream(id, b"", true).expect("fin");
        drive(&mut client, &mut server, 10);
        assert_eq!(server.accept_bidi(), Some(id));
        let mut out = Vec::new();
        let mut buf = [0u8; 3];
        loop {
            let (len, fin) = server.read_stream(id, &mut buf).expect("read");
            out.extend_from_slice(&buf[..len]);
            if fin {
                break;
            }
            assert!(len > 0);
        }
        assert_eq!(out, b"onetwo");
    }

    #[test]
    fn stream_reassembles_out_of_order_frames() {
        let (mut client, mut server) = pair(20);
        let id = client.open_bidi().expect("open");
        let frame = |offset: u64, data: &[u8], fin: bool| StreamFrame {
            stream_id: id.raw(),
            offset,
            data: Bytes::copy_from_slice(data),
            fin,
            has_length: true,
        };
        server
            .on_stream_frame(frame(3, b"def", false))
            .expect("fragment");
        server
            .on_stream_frame(frame(0, b"abc", false))
            .expect("prefix");
        server.on_stream_frame(frame(6, b"", true)).expect("fin");
        let mut buf = [0u8; 16];
        let (len, fin) = server.read_stream(id, &mut buf).expect("read");
        assert_eq!(&buf[..len], b"abcdef");
        assert!(fin);
    }

    #[test]
    fn flow_control_blocks_and_resumes_write() {
        let (mut client, mut server) =
            new_pair_with_parameters(small_parameters(), small_parameters());
        drive(&mut client, &mut server, 20);
        assert_eq!(client.state(), State::Established);
        let id = client.open_bidi().expect("open");
        let first = client.write_stream(id, b"12345678", false).expect("write");
        assert_eq!(first.accepted, 8);
        assert!(!first.blocked);
        let blocked = client
            .write_stream(id, b"abcdefgh", false)
            .expect("write blocked");
        assert_eq!(blocked.accepted, 0);
        assert!(blocked.blocked);
        assert_eq!(client.send_window(), 8);
        drive(&mut client, &mut server, 10);
        let mut buf = [0u8; 8];
        let (len, _) = server.read_stream(id, &mut buf).expect("read");
        assert_eq!(&buf[..len], b"12345678");
        drive(&mut client, &mut server, 10);
        assert!(has_event(&mut client, |event| matches!(
            event,
            ConnectionEvent::StreamWritable(stream) if *stream == id
        )));
        let resumed = client
            .write_stream(id, b"abcdefgh", false)
            .expect("resumed");
        assert_eq!(resumed.accepted, 8);
        assert!(!resumed.blocked);
        drive(&mut client, &mut server, 10);
        let (len, _) = server.read_stream(id, &mut buf).expect("read");
        assert_eq!(&buf[..len], b"abcdefgh");
    }

    #[test]
    fn stream_limits_and_max_streams_credit() {
        let parameters = TransportParameters {
            max_udp_payload_size: Some(1200),
            initial_max_data: Some(1024),
            initial_max_stream_data_uni: Some(64),
            initial_max_streams_uni: Some(2),
            max_datagram_frame_size: Some(1200),
            ..TransportParameters::default()
        };
        let (mut client, mut server) = new_pair_with_parameters(parameters.clone(), parameters);
        drive(&mut client, &mut server, 20);
        let first = client.open_uni().expect("first");
        let second = client.open_uni().expect("second");
        assert_eq!(client.open_uni(), Err(Error::StreamsExhausted));
        for id in [first, second] {
            client.write_stream(id, b"x", true).expect("write");
        }
        drive(&mut client, &mut server, 10);
        for _ in 0..2 {
            let id = server.accept_uni().expect("accept");
            let mut buf = [0u8; 4];
            let (len, fin) = server.read_stream(id, &mut buf).expect("read");
            assert_eq!(len, 1);
            assert!(fin);
        }
        drive(&mut client, &mut server, 10);
        assert!(has_event(&mut client, |event| matches!(
            event,
            ConnectionEvent::StreamsAvailable {
                direction: Direction::Uni
            }
        )));
        let third = client.open_uni().expect("credit granted");
        assert_eq!(third.index(), 2);
    }

    #[test]
    fn connection_flow_control_blocks_across_streams() {
        let (mut client, mut server) =
            new_pair_with_parameters(small_parameters(), small_parameters());
        drive(&mut client, &mut server, 20);
        let first = client.open_bidi().expect("first");
        let second = client.open_bidi().expect("second");
        assert_eq!(
            client
                .write_stream(first, b"12345678", false)
                .expect("first write")
                .accepted,
            8
        );
        assert_eq!(
            client
                .write_stream(second, b"12345678", false)
                .expect("second write")
                .accepted,
            8
        );
        assert_eq!(client.send_window(), 0);
        let blocked = client
            .write_stream(first, b"x", false)
            .expect("blocked write");
        assert_eq!(blocked.accepted, 0);
        assert!(blocked.blocked);
        drive(&mut client, &mut server, 10);
        let mut buf = [0u8; 8];
        let (len, _) = server.read_stream(first, &mut buf).expect("read first");
        assert_eq!(len, 8);
        let (len, _) = server.read_stream(second, &mut buf).expect("read second");
        assert_eq!(len, 8);
        drive(&mut client, &mut server, 10);
        assert!(has_event(&mut client, |event| matches!(
            event,
            ConnectionEvent::StreamWritable(_)
        )));
        let resumed = client
            .write_stream(second, b"x", false)
            .expect("resumed write");
        assert_eq!(resumed.accepted, 1);
    }

    #[test]
    fn receive_rejects_connection_flow_control_violation() {
        let parameters = TransportParameters {
            max_udp_payload_size: Some(1200),
            initial_max_data: Some(1024),
            initial_max_stream_data_bidi_local: Some(4096),
            initial_max_stream_data_bidi_remote: Some(4096),
            initial_max_streams_bidi: Some(8),
            ..TransportParameters::default()
        };
        let (mut client, mut server) = new_pair_with_parameters(parameters.clone(), parameters);
        drive(&mut client, &mut server, 20);
        let id = client.open_bidi().expect("open");
        let frame = StreamFrame {
            stream_id: id.raw(),
            offset: 2000,
            data: Bytes::from_static(b"x"),
            fin: false,
            has_length: true,
        };
        assert!(matches!(
            server.on_stream_frame(frame),
            Err(Error::FlowControl(_))
        ));
    }

    #[test]
    fn many_streams_exchange_and_close() {
        let (mut client, mut server) = pair(20);
        let mut ids = Vec::new();
        for _ in 0..120 {
            let id = client.open_bidi().expect("open");
            client.write_stream(id, b"x", true).expect("write");
            ids.push(id);
        }
        drive(&mut client, &mut server, 50);
        assert_eq!(server.stream_count(), 120);
        let mut accepted = Vec::new();
        while let Some(id) = server.accept_bidi() {
            accepted.push(id);
        }
        assert_eq!(accepted, ids);
        for id in &ids {
            let mut buf = [0u8; 4];
            let (len, fin) = server.read_stream(*id, &mut buf).expect("read");
            assert_eq!(len, 1);
            assert_eq!(&buf[..len], b"x");
            assert!(fin);
        }
    }

    #[test]
    fn reset_stream_at_receive_requires_local_parameter() {
        let (mut client, mut server) = pair(20);
        let frame = ResetStreamAtFrame {
            stream_id: 0,
            application_error_code: 1,
            final_size: 0,
            reliable_size: 0,
        };
        assert_eq!(
            server.on_reset_stream_at(frame),
            Err(Error::ProtocolViolation(
                "RESET_STREAM_AT без transport parameter"
            ))
        );
        let _ = client.open_bidi();
    }

    #[test]
    fn reset_stream_at_rejects_reliable_size_above_final_size() {
        let parameters = TransportParameters {
            reset_stream_at: true,
            ..transport_parameters()
        };
        let (mut client, mut server) = new_pair_with_parameters(parameters.clone(), parameters);
        drive(&mut client, &mut server, 20);
        let frame = ResetStreamAtFrame {
            stream_id: 0,
            application_error_code: 1,
            final_size: 3,
            reliable_size: 4,
        };
        assert_eq!(
            server.on_reset_stream_at(frame),
            Err(Error::MalformedFrame("reliable_size больше final_size"))
        );
    }

    #[test]
    fn reset_stream_and_stop_sending() {
        let (mut client, mut server) = pair(20);
        let id = client.open_bidi().expect("open");
        client.write_stream(id, b"hello", false).expect("write");
        drive(&mut client, &mut server, 10);
        client.reset_stream(id, 42).expect("reset");
        drive(&mut client, &mut server, 10);
        assert!(has_event(&mut server, |event| matches!(
            event,
            ConnectionEvent::StreamReset { id: stream, code: 42 } if *stream == id
        )));
        let mut buf = [0u8; 8];
        assert_eq!(
            server.read_stream(id, &mut buf),
            Err(Error::StreamReset(42))
        );

        let second = client.open_bidi().expect("open second");
        client.write_stream(second, b"data", false).expect("write");
        drive(&mut client, &mut server, 10);
        server.stop_sending(second, 9).expect("stop");
        drive(&mut client, &mut server, 10);
        assert!(has_event(&mut client, |event| matches!(
            event,
            ConnectionEvent::StopSending { id: stream, code: 9 } if *stream == second
        )));
        assert_eq!(
            client
                .stream(second)
                .expect("stream")
                .send()
                .expect("send")
                .reset_code(),
            Some(9)
        );
        assert!(has_event(&mut server, |event| matches!(
            event,
            ConnectionEvent::StreamReset { id: stream, code: 9 } if *stream == second
        )));
    }

    #[cfg(feature = "datagram")]
    #[test]
    fn datagrams_roundtrip_and_limits() {
        let (mut client, mut server) = pair(20);
        client.send_datagram(b"hello").expect("send");
        drive(&mut client, &mut server, 10);
        let mut buf = [0u8; 32];
        assert_eq!(server.recv_datagram(&mut buf).expect("recv"), Some(5));
        assert_eq!(&buf[..5], b"hello");
        assert!(has_event(&mut server, |event| matches!(
            event,
            ConnectionEvent::Datagram
        )));
        assert_eq!(
            client.send_datagram(&[0u8; 2000]),
            Err(Error::DatagramTooLarge)
        );
        let mut sent = 0u32;
        while client.send_datagram(&sent.to_be_bytes()).is_ok() {
            sent += 1;
        }
        assert_eq!(sent, MAX_DATAGRAM_QUEUE as u32);
    }

    #[cfg(feature = "datagram")]
    #[test]
    fn datagram_receive_queue_drops_oldest() {
        let (mut client, mut server) = pair(20);
        for round in 0..2u8 {
            for index in 0..MAX_DATAGRAM_QUEUE {
                let value = (round as usize * MAX_DATAGRAM_QUEUE + index) as u8;
                client.send_datagram(&[value]).expect("queue");
            }
            drive(&mut client, &mut server, 10);
        }
        assert_eq!(server.dropped_datagrams(), MAX_DATAGRAM_QUEUE as u64);
        let mut buf = [0u8; 8];
        let mut received = Vec::new();
        while let Some(len) = server.recv_datagram(&mut buf).expect("recv") {
            assert_eq!(len, 1);
            received.push(buf[0]);
        }
        assert_eq!(received.len(), MAX_DATAGRAM_QUEUE);
        assert_eq!(received[0], MAX_DATAGRAM_QUEUE as u8);
    }

    #[cfg(feature = "datagram")]
    #[test]
    fn datagram_requires_negotiation() {
        let parameters = TransportParameters {
            max_udp_payload_size: Some(1200),
            initial_max_data: Some(1024),
            initial_max_stream_data_bidi_local: Some(64),
            initial_max_stream_data_bidi_remote: Some(64),
            initial_max_streams_bidi: Some(8),
            ..TransportParameters::default()
        };
        let (mut client, mut server) = new_pair_with_parameters(parameters.clone(), parameters);
        drive(&mut client, &mut server, 20);
        assert_eq!(client.send_datagram(b"x"), Err(Error::DatagramNotSupported));
        let mut buf = [0u8; 8];
        assert_eq!(server.recv_datagram(&mut buf).expect("empty"), None);
    }

    #[test]
    fn unknown_stream_is_rejected() {
        let (mut client, _server) = pair(20);
        let missing = StreamId::from_raw(0);
        assert_eq!(
            client.write_stream(missing, b"x", false),
            Err(Error::InvalidStream(0))
        );
        assert_eq!(
            client.read_stream(missing, &mut [0u8; 1]),
            Err(Error::InvalidStream(0))
        );
        assert!(client.open_bidi().is_ok());
    }

    #[test]
    fn streams_are_unavailable_before_handshake() {
        let (mut client, _server) = new_pair();
        assert_eq!(
            client.open_bidi(),
            Err(Error::InvalidState("потоки доступны только в Established"))
        );
    }

    #[test]
    fn handshake_recovers_after_lost_initial() {
        let (mut client, mut server) = new_pair();
        let lost = client
            .poll_transmit()
            .expect("client tx")
            .expect("initial datagram");
        assert!(lost.len() >= MAX_DATAGRAM_SIZE);
        let deadline = client.timeout().expect("pto armed");
        client.on_timeout(deadline);
        drive(&mut client, &mut server, 40);
        assert_eq!(client.state(), State::Established);
        assert_eq!(server.state(), State::Established);
    }

    #[test]
    fn stream_data_is_retransmitted_after_loss() {
        let (mut client, mut server) = pair(20);
        let id = client.open_bidi().expect("open");
        client.write_stream(id, b"payload", true).expect("write");
        let lost = client
            .poll_transmit()
            .expect("tx")
            .expect("stream datagram");
        assert!(!lost.is_empty());
        let deadline = client.timeout().expect("pto armed");
        client.on_timeout(deadline);
        drive(&mut client, &mut server, 20);
        assert_eq!(server.accept_bidi(), Some(id));
        let mut buffer = [0u8; 16];
        let (len, fin) = server.read_stream(id, &mut buffer).expect("read");
        assert_eq!(&buffer[..len], b"payload");
        assert!(fin);
    }

    #[test]
    fn pto_backoff_doubles_connection_timer() {
        let (mut client, _server) = new_pair();
        let _ = client
            .poll_transmit()
            .expect("tx")
            .expect("initial datagram");
        let first = client.timeout().expect("first pto");
        let sent_at = client.clock;
        client.on_timeout(first);
        let second = client.timeout().expect("second pto");
        let first_delay = first.saturating_duration_since(sent_at);
        assert!(first_delay > Duration::ZERO);
        assert_eq!(second.saturating_duration_since(first), first_delay * 2);
        assert_eq!(client.pto_count(), 1);
    }

    #[test]
    fn anti_amplification_limits_server_before_validation() {
        let (mut client, mut server) = new_pair();
        let initial = client
            .poll_transmit()
            .expect("tx")
            .expect("initial datagram");
        server.receive(&initial).expect("rx initial");
        assert!(!server.address_validated());
        let mut sent = 0u64;
        while let Some(datagram) = server.poll_transmit().expect("server tx") {
            sent += datagram.len() as u64;
            client.receive(&datagram).expect("client rx");
        }
        assert!(sent > 0);
        assert_eq!(sent, server.bytes_sent());
        assert!(sent <= server.bytes_received() * 3);
        drive(&mut client, &mut server, 30);
        assert!(server.address_validated());
        assert_eq!(client.state(), State::Established);
        assert_eq!(server.state(), State::Established);
    }

    #[test]
    fn established_connection_tracks_rtt_and_congestion() {
        let (client, _server) = pair(20);
        assert!(client.latest_rtt().is_some());
        assert!(client.min_rtt().is_some());
        assert!(client.smoothed_rtt() > Duration::ZERO);
        assert!(client.rttvar() > Duration::ZERO);
        assert!(client.congestion_window() >= 12_000);
        assert_eq!(client.bytes_in_flight(), 0);
    }

    fn pair_with_configs(
        client_config: ConnectionConfig,
        server_config: ConnectionConfig,
    ) -> (Connection, Connection) {
        let (client_tls, server_tls) = configs_with_alpn(&[b"h3"], &[b"h3"]);
        let initial_dcid = cid(&[9, 10, 11, 12]);
        let client = Connection::new_client_with_config(
            client_tls,
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[1, 2, 3, 4]),
            initial_dcid,
            transport_parameters(),
            client_config,
        )
        .expect("client");
        let server = Connection::new_server_with_config(
            server_tls,
            cid(&[5, 6, 7, 8]),
            initial_dcid,
            transport_parameters(),
            ServerOptions::default(),
            server_config,
        )
        .expect("server");
        (client, server)
    }

    fn drive_ecn(client: &mut Connection, server: &mut Connection, max_rounds: usize) {
        let start = Instant::now();
        for round in 0..max_rounds {
            let now = start + Duration::from_millis(round as u64);
            let mut progress = false;
            while let Some((datagram, ecn)) = client.poll_transmit_ecn_at(now).expect("client tx") {
                server
                    .on_datagram_received_at(now, &datagram, ecn.or(Some(EcnCodepoint::NotEct)))
                    .expect("server rx");
                progress = true;
            }
            while let Some((datagram, ecn)) = server.poll_transmit_ecn_at(now).expect("server tx") {
                client
                    .on_datagram_received_at(now, &datagram, ecn.or(Some(EcnCodepoint::NotEct)))
                    .expect("client rx");
                progress = true;
            }
            if !progress {
                break;
            }
        }
    }

    #[test]
    fn congestion_controller_defaults_to_new_reno_without_ecn() {
        let (client, _server) = pair(20);
        assert_eq!(
            client.congestion_controller_kind(),
            CongestionControllerKind::NewReno
        );
        assert_eq!(
            client.congestion_stats().kind,
            CongestionControllerKind::NewReno
        );
        assert_eq!(client.ecn_state(), EcnState::Disabled);
        assert!(!client.ecn_enabled());
        assert_eq!(client.ecn_counts(), EcnCounts::ZERO);
    }

    #[test]
    fn cubic_controller_is_selected_by_config() {
        let (mut client, mut server) = pair_with_configs(
            ConnectionConfig {
                congestion_controller: CongestionControllerKind::Cubic,
                ecn: EcnConfig::Disabled,
            },
            ConnectionConfig::default(),
        );
        drive(&mut client, &mut server, 20);
        assert_eq!(client.state(), State::Established);
        assert_eq!(server.state(), State::Established);
        assert_eq!(
            client.congestion_controller_kind(),
            CongestionControllerKind::Cubic
        );
        assert_eq!(
            client.congestion_stats().kind,
            CongestionControllerKind::Cubic
        );
        assert!(client.congestion_window() >= 12_000);
    }

    #[test]
    fn disabled_ecn_never_marks_or_counts() {
        let (mut client, mut server) = new_pair();
        let mut marked = false;
        let start = Instant::now();
        for round in 0..20u64 {
            let now = start + Duration::from_millis(round);
            while let Some((datagram, ecn)) = client.poll_transmit_ecn_at(now).expect("client tx") {
                marked |= ecn.is_some();
                server
                    .on_datagram_received_at(now, &datagram, Some(EcnCodepoint::Ect0))
                    .expect("server rx");
            }
            while let Some((datagram, ecn)) = server.poll_transmit_ecn_at(now).expect("server tx") {
                marked |= ecn.is_some();
                client
                    .on_datagram_received_at(now, &datagram, Some(EcnCodepoint::Ect0))
                    .expect("client rx");
            }
        }
        assert!(!marked);
        assert_eq!(client.state(), State::Established);
        assert_eq!(server.state(), State::Established);
        assert_eq!(client.ecn_counts(), EcnCounts::ZERO);
        assert_eq!(server.ecn_counts(), EcnCounts::ZERO);
        assert_eq!(client.ecn_state(), EcnState::Disabled);
    }

    #[test]
    fn enabled_ecn_marks_and_validates_counts() {
        let config = ConnectionConfig {
            congestion_controller: CongestionControllerKind::NewReno,
            ecn: EcnConfig::Enabled,
        };
        let (mut client, mut server) = pair_with_configs(config, config);
        drive_ecn(&mut client, &mut server, 30);
        assert_eq!(client.state(), State::Established);
        assert_eq!(server.state(), State::Established);
        assert_eq!(client.ecn_state(), EcnState::Capable);
        assert_eq!(server.ecn_state(), EcnState::Capable);
        assert!(client.ecn_counts().total() > 0);
        assert!(server.ecn_counts().total() > 0);
        assert!(client.ecn_counts_for(Level::Initial).total() > 0);
    }

    #[test]
    fn ecn_failure_disables_marking_without_closing() {
        let (mut client, mut server) = pair_with_configs(
            ConnectionConfig {
                congestion_controller: CongestionControllerKind::NewReno,
                ecn: EcnConfig::Enabled,
            },
            ConnectionConfig::default(),
        );
        drive_ecn(&mut client, &mut server, 30);
        assert_eq!(client.state(), State::Established);
        assert_eq!(server.state(), State::Established);
        assert_eq!(client.ecn_state(), EcnState::Failed);
        assert_eq!(client.ecn_counts(), EcnCounts::ZERO);
        assert_eq!(server.ecn_state(), EcnState::Disabled);
    }

    #[test]
    fn ecn_counts_are_reported_per_space() {
        let config = ConnectionConfig {
            congestion_controller: CongestionControllerKind::Cubic,
            ecn: EcnConfig::Enabled,
        };
        let (mut client, mut server) = pair_with_configs(config, config);
        drive_ecn(&mut client, &mut server, 30);
        let initial = server.ecn_counts_for(Level::Initial);
        assert!(initial.total() > 0);
        assert_eq!(
            server.ecn_counts(),
            server
                .ecn_counts_for(Level::Initial)
                .saturating_add(server.ecn_counts_for(Level::Handshake))
                .saturating_add(server.ecn_counts_for(Level::OneRtt))
        );
    }

    #[test]
    fn ce_marking_reduces_sender_window() {
        let config = ConnectionConfig {
            congestion_controller: CongestionControllerKind::NewReno,
            ecn: EcnConfig::Enabled,
        };
        let (mut client, mut server) = pair_with_configs(config, config);
        drive_ecn(&mut client, &mut server, 30);
        assert_eq!(client.state(), State::Established);
        let before = client.congestion_window();
        let id = client.open_bidi().expect("open");
        client.write_stream(id, b"ce", false).expect("write");
        let start = Instant::now() + Duration::from_secs(1);
        let (datagram, ecn) = client
            .poll_transmit_ecn_at(start)
            .expect("client tx")
            .expect("datagram");
        assert_eq!(ecn, Some(EcnCodepoint::Ect0));
        server
            .on_datagram_received_at(start, &datagram, Some(EcnCodepoint::Ce))
            .expect("server rx");
        for round in 0..10u64 {
            let now = start + Duration::from_millis(round + 1);
            while let Some((reply, reply_ecn)) =
                server.poll_transmit_ecn_at(now).expect("server tx")
            {
                client
                    .on_datagram_received_at(now, &reply, reply_ecn)
                    .expect("client rx");
            }
        }
        assert_eq!(client.ecn_state(), EcnState::Capable);
        assert!(server.ecn_counts().ce >= 1);
        assert!(client.congestion_window() < before);
        assert_eq!(client.congestion_window(), client.slow_start_threshold());
    }

    fn new_client_address(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    fn start_migration(
        client: &mut Connection,
        server: &mut Connection,
        server_address: SocketAddr,
        new_client: SocketAddr,
        now: Instant,
        data: &[u8],
    ) -> Vec<u8> {
        let id = client.open_bidi().expect("open");
        client.write_stream(id, data, false).expect("write");
        let (packet, address) = client
            .poll_transmit_to_at(now)
            .expect("tx")
            .expect("datagram");
        assert_eq!(address, server_address);
        let received = packet.len() as u64;
        server
            .on_datagram_from_at(now, new_client, &packet)
            .expect("server rx");
        assert_eq!(
            server.probing_path().expect("probe").bytes_received(),
            received
        );
        packet
    }

    fn complete_migration(
        client: &mut Connection,
        server: &mut Connection,
        server_address: SocketAddr,
        new_client: SocketAddr,
        now: Instant,
    ) {
        let (challenge, address) = server
            .poll_transmit_to_at(now)
            .expect("tx")
            .expect("challenge");
        assert_eq!(address, new_client);
        client
            .on_datagram_from_at(now, server_address, &challenge)
            .expect("client rx challenge");
        let (response, address) = client
            .poll_transmit_to_at(now + Duration::from_millis(1))
            .expect("tx")
            .expect("response");
        assert_eq!(address, server_address);
        server
            .on_datagram_from_at(now + Duration::from_millis(1), new_client, &response)
            .expect("server rx response");
    }

    #[test]
    fn nat_rebinding_keeps_cid_and_validates_new_address() {
        let (mut client, mut server, _old_client, server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        let client_cid = client.local_cid();
        assert_eq!(server.remote_cid(), Some(client_cid));
        let new_client = new_client_address(51008);
        let now = Instant::now() + Duration::from_secs(1);
        let packet = start_migration(
            &mut client,
            &mut server,
            server_address,
            new_client,
            now,
            b"rebinding",
        );
        assert_eq!(client.local_cid(), client_cid);
        assert_eq!(server.remote_cid(), Some(client_cid));
        assert_eq!(server.probing_path().expect("probe").remote(), new_client);
        assert!(!packet.is_empty());
        complete_migration(
            &mut client,
            &mut server,
            server_address,
            new_client,
            now + Duration::from_millis(1),
        );
        assert_eq!(server.active_path().expect("active").remote(), new_client);
        assert!(server.active_path().expect("active").validated());
    }

    fn drain_addressed(
        client: &mut Connection,
        server: &mut Connection,
        client_address: SocketAddr,
        server_address: SocketAddr,
        now: Instant,
    ) {
        for _ in 0..10 {
            let mut progress = false;
            while let Some((datagram, address)) =
                server.poll_transmit_to_at(now).expect("server tx")
            {
                assert_eq!(address, client_address);
                client
                    .on_datagram_from_at(now, server_address, &datagram)
                    .expect("client rx");
                progress = true;
            }
            while let Some((datagram, address)) =
                client.poll_transmit_to_at(now).expect("client tx")
            {
                assert_eq!(address, server_address);
                server
                    .on_datagram_from_at(now, client_address, &datagram)
                    .expect("server rx");
                progress = true;
            }
            if !progress {
                break;
            }
        }
    }

    #[test]
    fn path_migration_validates_new_address_and_resets_path_state() {
        let (mut client, mut server, old_client, server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig {
                congestion_controller: CongestionControllerKind::NewReno,
                ecn: EcnConfig::Enabled,
            },
            ConnectionConfig {
                congestion_controller: CongestionControllerKind::NewReno,
                ecn: EcnConfig::Enabled,
            },
        );
        let new_client = new_client_address(51001);
        let old_local_cid = server.local_cid();
        let old_remote_cid = server.remote_cid();
        let old_sequence = server.local_cid_sequence();
        let old_remote_sequence = server.remote_cid_sequence();
        assert!(server.ecn_state().is_active());
        let now = Instant::now() + Duration::from_secs(1);
        let packet = start_migration(
            &mut client,
            &mut server,
            server_address,
            new_client,
            now,
            b"migration",
        );
        assert_eq!(server.active_path().expect("active").remote(), old_client);
        assert_eq!(server.peer_address(), Some(old_client));
        assert!(!packet.is_empty());
        complete_migration(
            &mut client,
            &mut server,
            server_address,
            new_client,
            now + Duration::from_millis(1),
        );
        let path = server.active_path().expect("active");
        assert_eq!(path.remote(), new_client);
        assert!(path.validated());
        assert!(server.probing_path().is_none());
        assert_eq!(server.peer_address(), Some(new_client));
        assert_eq!(server.congestion_window(), 12_000);
        assert_eq!(server.slow_start_threshold(), u64::MAX);
        assert_eq!(server.bytes_in_flight(), 0);
        assert!(server.latest_rtt().is_none());
        assert!(server.min_rtt().is_none());
        assert_eq!(server.ecn_state(), EcnState::Testing);
        assert_ne!(server.local_cid(), old_local_cid);
        assert!(server.local_cid_sequence() > old_sequence);
        assert_ne!(server.remote_cid(), old_remote_cid);
        assert!(server.remote_cid_sequence() > old_remote_sequence);
        assert!(server
            .retired_local_cids()
            .any(|sequence| sequence == old_sequence));
        drain_addressed(
            &mut client,
            &mut server,
            new_client,
            server_address,
            now + Duration::from_millis(2),
        );
        assert!(client.retired_local_cids().any(|sequence| sequence == 0));
        assert_eq!(client.local_cid_sequence(), 1);
        assert_eq!(server.remote_cid_sequence(), 1);
    }

    #[test]
    fn path_challenge_from_peer_is_echoed_without_migration() {
        let (_client, mut server, client_address, _server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        let data = [11, 22, 33, 44, 55, 66, 77, 88];
        let active = server.active_path().expect("active").remote();
        let frame = Frame::PathChallenge(data).encode_to_vec().expect("frame");
        server
            .process_frames(Level::OneRtt, &frame, Some(client_address))
            .expect("challenge");
        assert_eq!(
            server.pending_path_responses.front(),
            Some(&(data, client_address))
        );
        assert_eq!(server.active_path().expect("active").remote(), active);
        assert!(server.probing_path().is_none());
    }

    #[test]
    fn path_response_with_wrong_data_does_not_validate_probe() {
        let (mut client, mut server, old_client, server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        let new_client = new_client_address(51002);
        let now = Instant::now() + Duration::from_secs(1);
        start_migration(
            &mut client,
            &mut server,
            server_address,
            new_client,
            now,
            b"probe",
        );
        let frame = Frame::PathResponse([0; 8]).encode_to_vec().expect("frame");
        server
            .process_frames(Level::OneRtt, &frame, Some(new_client))
            .expect("response");
        assert_eq!(server.active_path().expect("active").remote(), old_client);
        assert!(server.probing_path().is_some());
    }

    #[test]
    fn probe_timeout_abandons_migration() {
        let (mut client, mut server, old_client, server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        let new_client = new_client_address(51003);
        let now = Instant::now() + Duration::from_secs(1);
        start_migration(
            &mut client,
            &mut server,
            server_address,
            new_client,
            now,
            b"timeout",
        );
        let (_, address) = server
            .poll_transmit_to_at(now)
            .expect("tx")
            .expect("challenge");
        assert_eq!(address, new_client);
        server.on_timeout(now + Duration::from_secs(10));
        assert!(server.probing_path().is_none());
        assert_eq!(server.active_path().expect("active").remote(), old_client);
        assert_eq!(server.peer_address(), Some(old_client));
    }

    #[test]
    fn disable_active_migration_rejects_new_address() {
        let mut client_parameters = transport_parameters();
        client_parameters.disable_active_migration = true;
        let (mut client, mut server, old_client, server_address) = addressed_pair(
            client_parameters,
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        assert!(server.path_migration_disabled());
        let new_client = new_client_address(51004);
        let now = Instant::now() + Duration::from_secs(1);
        let id = client.open_bidi().expect("open");
        client.write_stream(id, b"disabled", false).expect("write");
        let (packet, address) = client
            .poll_transmit_to_at(now)
            .expect("tx")
            .expect("datagram");
        assert_eq!(address, server_address);
        server
            .on_datagram_from_at(now, new_client, &packet)
            .expect("rejected path");
        assert!(server.probing_path().is_none());
        assert_eq!(server.active_path().expect("active").remote(), old_client);
        server
            .on_datagram_from_at(now + Duration::from_millis(1), old_client, &packet)
            .expect("old path rx");
        let mut buffer = [0_u8; 16];
        let (length, _) = server
            .read_stream(cid_stream(&server), &mut buffer)
            .expect("read");
        assert_eq!(&buffer[..length], b"disabled");
    }

    fn cid_stream(server: &Connection) -> StreamId {
        let mut ids: Vec<StreamId> = server.streams.keys().copied().collect();
        ids.sort();
        *ids.first().expect("stream")
    }

    #[test]
    fn anti_amplification_limits_new_path_until_validation() {
        let (mut client, mut server, _old_client, server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        let new_client = new_client_address(51005);
        let now = Instant::now() + Duration::from_secs(1);
        start_migration(
            &mut client,
            &mut server,
            server_address,
            new_client,
            now,
            b"amplify",
        );
        let received = server.probing_path().expect("probe").bytes_received();
        let mut sent = 0_u64;
        for round in 0..10u64 {
            let Some((datagram, address)) = server
                .poll_transmit_to_at(now + Duration::from_millis(round))
                .expect("tx")
            else {
                break;
            };
            if address == new_client {
                sent += datagram.len() as u64;
            }
        }
        assert!(sent > 0);
        assert!(sent <= received * 3);
    }

    #[test]
    fn second_probe_is_ignored_while_one_is_pending() {
        let (mut client, mut server, _old_client, server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        let first = new_client_address(51006);
        let second = new_client_address(51007);
        let now = Instant::now() + Duration::from_secs(1);
        let packet = start_migration(
            &mut client,
            &mut server,
            server_address,
            first,
            now,
            b"first",
        );
        assert_eq!(server.probing_path().expect("probe").remote(), first);
        server
            .on_datagram_from_at(now + Duration::from_millis(1), second, &packet)
            .expect("second address");
        assert_eq!(server.probing_path().expect("probe").remote(), first);
    }

    #[test]
    fn garbage_path_frames_do_not_panic() {
        let (_client, mut server, client_address, _server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        let active = server.active_path().expect("active").remote();
        for data in [[0_u8; 8], [0xff; 8], [1, 2, 3, 4, 5, 6, 7, 8]] {
            let response = Frame::PathResponse(data).encode_to_vec().expect("frame");
            server
                .process_frames(Level::OneRtt, &response, Some(client_address))
                .expect("response");
            let challenge = Frame::PathChallenge(data).encode_to_vec().expect("frame");
            server
                .process_frames(Level::OneRtt, &challenge, Some(client_address))
                .expect("challenge");
        }
        assert_eq!(server.active_path().expect("active").remote(), active);
        assert!(server.probing_path().is_none());
        assert!(server.pending_path_responses.len() <= MAX_PENDING_PATH_RESPONSES);
    }

    fn preferred_address_value(
        ipv4: Option<SocketAddrV4>,
        ipv6: Option<SocketAddrV6>,
    ) -> PreferredAddress {
        PreferredAddress::new(
            ipv4,
            ipv6,
            cid(&[0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48]),
            [0x55; 16],
        )
    }

    fn preferred_options(
        ipv4: Option<SocketAddrV4>,
        ipv6: Option<SocketAddrV6>,
    ) -> ServerOptionsWithPreferredAddress {
        ServerOptions::default().with_preferred_address(
            ipv4,
            ipv6,
            cid(&[0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48]),
            [0x55; 16],
        )
    }

    fn drive_preferred_handshake(
        client: &mut Connection,
        server: &mut Connection,
        client_address: SocketAddr,
        server_address: SocketAddr,
        max_rounds: usize,
    ) {
        let start = Instant::now();
        for round in 0..max_rounds {
            if client.state() == State::Established && client.probing_path().is_some() {
                break;
            }
            let now = start + Duration::from_millis(round as u64);
            let mut progress = false;
            while let Some((datagram, ecn, address)) =
                client.poll_transmit_to_ecn_at(now).expect("client tx")
            {
                assert_eq!(address, server_address);
                server
                    .on_datagram_from_at_with_ecn(
                        now,
                        client_address,
                        &datagram,
                        ecn.or(Some(EcnCodepoint::NotEct)),
                    )
                    .expect("server rx");
                progress = true;
            }
            while let Some((datagram, ecn, address)) =
                server.poll_transmit_to_ecn_at(now).expect("server tx")
            {
                assert_eq!(address, client_address);
                client
                    .on_datagram_from_at_with_ecn(now, server_address, &datagram, ecn)
                    .expect("client rx");
                progress = true;
            }
            if !progress {
                break;
            }
        }
    }

    fn preferred_pair(
        client_parameters: TransportParameters,
        server_parameters: TransportParameters,
        ipv4: Option<SocketAddrV4>,
        ipv6: Option<SocketAddrV6>,
    ) -> (
        Connection,
        Connection,
        SocketAddr,
        SocketAddr,
        PreferredAddress,
    ) {
        let (client_tls, server_tls) = configs_with_alpn(&[b"h3"], &[b"h3"]);
        let initial_dcid = cid(&[9, 10, 11, 12]);
        let client_address: SocketAddr = "127.0.0.1:51000".parse().expect("client addr");
        let server_address: SocketAddr = "127.0.0.1:4433".parse().expect("server addr");
        let preferred = preferred_address_value(ipv4, ipv6);
        let mut client = Connection::new_client_with_config(
            client_tls,
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[1, 2, 3, 4]),
            initial_dcid,
            client_parameters,
            ConnectionConfig::default(),
        )
        .expect("client");
        let mut server = Connection::new_server_with_config(
            server_tls,
            cid(&[5, 6, 7, 8]),
            initial_dcid,
            server_parameters,
            preferred_options(ipv4, ipv6),
            ConnectionConfig::default(),
        )
        .expect("server");
        client.set_peer_address(server_address);
        server.set_peer_address(client_address);
        drive_preferred_handshake(&mut client, &mut server, client_address, server_address, 80);
        (client, server, client_address, server_address, preferred)
    }

    fn preferred_ipv4(port: u16) -> Option<SocketAddrV4> {
        Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    }

    #[test]
    fn preferred_address_is_advertised_and_client_probes() {
        let (mut client, server, _client_address, server_address, preferred) = preferred_pair(
            transport_parameters(),
            transport_parameters(),
            preferred_ipv4(4444),
            None,
        );
        assert_eq!(client.state(), State::Established);
        assert_eq!(
            server.local_parameters().preferred_address,
            Some(preferred.clone())
        );
        assert_eq!(client.peer_preferred_address(), Some(&preferred));
        let expected = preferred.socket_address().expect("preferred socket");
        assert_eq!(client.preferred_address(), Some(expected));
        assert!(client.is_migrating_to_preferred());
        let probe = client.probing_path().expect("probe");
        assert_eq!(probe.remote(), expected);
        assert!(probe.challenge().is_some());

        let now = Instant::now() + Duration::from_secs(1);
        let (challenge, address) = client
            .poll_transmit_to_at(now)
            .expect("tx")
            .expect("challenge");
        assert_eq!(address, expected);
        assert!(!challenge.is_empty());
        assert_eq!(
            client.active_path().expect("active").remote(),
            server_address
        );
        assert!(client.is_migrating_to_preferred());
    }

    #[test]
    fn preferred_path_response_completes_migration() {
        let (mut client, mut server, client_address, server_address, preferred) = preferred_pair(
            transport_parameters(),
            transport_parameters(),
            preferred_ipv4(4445),
            None,
        );
        let expected = preferred.socket_address().expect("preferred socket");
        let now = Instant::now() + Duration::from_secs(1);
        let (challenge, address) = client
            .poll_transmit_to_at(now)
            .expect("tx")
            .expect("challenge");
        assert_eq!(address, expected);
        server
            .on_datagram_from_at(now, client_address, &challenge)
            .expect("server rx challenge");
        assert_eq!(
            server.active_path().expect("active").remote(),
            client_address
        );
        assert!(server.probing_path().is_none());

        let (response, address) = server
            .poll_transmit_to_at(now)
            .expect("tx")
            .expect("response");
        assert_eq!(address, client_address);
        client
            .on_datagram_from_at(now + Duration::from_millis(1), expected, &response)
            .expect("client rx response");

        let path = client.active_path().expect("active");
        assert_eq!(path.remote(), expected);
        assert!(path.validated());
        assert!(client.probing_path().is_none());
        assert!(!client.is_migrating_to_preferred());
        assert_eq!(client.peer_address(), Some(expected));
        assert_eq!(client.congestion_window(), 12_000);
        assert_eq!(client.slow_start_threshold(), u64::MAX);
        assert_eq!(client.bytes_in_flight(), 0);
        assert!(client.latest_rtt().is_none());
        assert_ne!(
            client.active_path().expect("active").remote(),
            server_address
        );
    }

    #[test]
    fn preferred_probe_timeout_keeps_original_path() {
        let (mut client, _server, _client_address, server_address, preferred) = preferred_pair(
            transport_parameters(),
            transport_parameters(),
            preferred_ipv4(4446),
            None,
        );
        let expected = preferred.socket_address().expect("preferred socket");
        let now = Instant::now() + Duration::from_secs(1);
        let (challenge, address) = client
            .poll_transmit_to_at(now)
            .expect("tx")
            .expect("challenge");
        assert_eq!(address, expected);
        assert!(!challenge.is_empty());
        client.on_timeout(now + Duration::from_secs(10));
        assert!(client.probing_path().is_none());
        assert!(!client.is_migrating_to_preferred());
        assert_eq!(
            client.active_path().expect("active").remote(),
            server_address
        );
        assert_eq!(client.peer_address(), Some(server_address));
    }

    #[test]
    fn disable_active_migration_does_not_block_preferred_address() {
        let mut server_parameters = transport_parameters();
        server_parameters.disable_active_migration = true;
        let (client, _server, _client_address, _server_address, preferred) = preferred_pair(
            transport_parameters(),
            server_parameters,
            preferred_ipv4(4447),
            None,
        );
        assert!(client.path_migration_disabled());
        assert_eq!(
            client.probing_path().expect("probe").remote(),
            preferred.socket_address().expect("preferred socket")
        );
        assert!(client.is_migrating_to_preferred());
    }

    #[test]
    fn preferred_address_equal_to_active_path_does_not_probe() {
        let (client, _server, _client_address, server_address, preferred) = preferred_pair(
            transport_parameters(),
            transport_parameters(),
            Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4433)),
            None,
        );
        assert_eq!(preferred.socket_address(), Some(server_address));
        assert_eq!(
            client.active_path().expect("active").remote(),
            server_address
        );
        assert!(client.probing_path().is_none());
        assert!(!client.is_migrating_to_preferred());
    }

    #[test]
    fn no_preferred_address_does_not_probe() {
        let (client, _server, _client_address, _server_address) = addressed_pair(
            transport_parameters(),
            transport_parameters(),
            ConnectionConfig::default(),
            ConnectionConfig::default(),
        );
        assert!(client.peer_preferred_address().is_none());
        assert!(client.preferred_address().is_none());
        assert!(client.probing_path().is_none());
        assert!(!client.is_migrating_to_preferred());
    }

    #[test]
    fn client_rejects_own_preferred_address_parameter() {
        let (client_config, _) = configs_with_alpn(&[b"h3"], &[b"h3"]);
        let mut parameters = transport_parameters();
        parameters.preferred_address = Some(preferred_address_value(preferred_ipv4(4448), None));
        let error = Connection::new_client(
            client_config,
            ServerName::try_from("localhost").expect("name").to_owned(),
            cid(&[1, 2, 3, 4]),
            cid(&[9, 10, 11, 12]),
            parameters,
        )
        .expect_err("client preferred address rejected");
        assert_eq!(
            error,
            Error::InvalidTransportParameter("client не должен присылать preferred_address")
        );
    }
}
