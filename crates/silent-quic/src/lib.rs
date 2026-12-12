#![forbid(unsafe_code)]

//! Sans-io слой QUIC (RFC 9000) без сокетов и Tokio.
//!
//! Крейт покрывает wire-формат: varint, Connection ID, заголовки пакетов,
//! Packet Number, transport parameters и фреймы, а также криптослой QUIC v1:
//! HKDF-Expand-Label, Initial secrets, AEAD и Retry integrity tag (RFC 9001).
//! [`crypto`] работает с [`PacketLayout`], который указывает границы
//! защищённой части.
//!
//! [`connection::Connection`] добавляет sans-io состояние соединения:
//! Initial-ключи выводятся из DCID, Handshake и 1-RTT ключи приходят из
//! [`tls`] (rustls QUIC), пакеты собираются и разбираются поверх UDP-datagram.
//!
//! # Порядок обработки пакета
//!
//! Отправка:
//! 1. [`Frame`] кодируются в буфер payload.
//! 2. [`Header::encode`] пишет незащищённый заголовок и возвращает
//!    [`PacketLayout`].
//! 3. Криптослой применяет AEAD к payload, затем header protection
//!    к первому байту и Packet Number.
//!
//! Приём:
//! 1. [`Header::decode`] разбирает заголовок без снятия защиты и возвращает
//!    [`PacketLayout`].
//! 2. Криптослой снимает header protection и AEAD.
//! 3. Packet Number восстанавливается через
//!    [`decode`](packet_number::decode), payload разбирается на [`Frame`].
//!
//! # Пример
//!
//! ```
//! use silent_quic::cid::ConnectionId;
//! use silent_quic::header::{Header, LongHeader, LongHeaderKind, QUIC_VERSION_1};
//! use silent_quic::frame::{Frame, Limits};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let header = Header::Long(LongHeader {
//!     kind: LongHeaderKind::Handshake,
//!     version: QUIC_VERSION_1,
//!     dcid: ConnectionId::from_slice(&[1, 2, 3, 4])?,
//!     scid: ConnectionId::from_slice(&[5, 6, 7, 8])?,
//!     token: bytes::Bytes::new(),
//!     reserved_bits: 0,
//!     packet_number_len: 2,
//!     truncated_packet_number: 7,
//!     payload_len: 1,
//! });
//!
//! let mut packet = Vec::new();
//! let layout = header.encode(&mut packet)?.ok_or("защищённый заголовок")?;
//! Frame::Ping.encode(&mut packet)?;
//!
//! let decoded = Header::decode(&packet, 0)?;
//! assert_eq!(decoded.header, header);
//! let frames = Frame::decode_all(&packet[layout.payload_offset..], &Limits::default())?;
//! assert_eq!(frames, vec![Frame::Ping]);
//! # Ok(())
//! # }
//! ```

pub mod cid;
pub mod congestion;
pub mod connection;
pub mod crypto;
pub mod ecn;
pub mod error;
pub mod frame;
pub mod header;
pub mod packet_number;
pub mod path;
pub mod protection;
pub mod recovery;
pub mod retry;
pub mod session;
pub mod stream;
pub mod tls;
pub mod transport_params;
pub mod varint;

pub use cid::{ConnectionId, ConnectionIdGenerator, MAX_CONNECTION_ID_LEN};
pub use congestion::{
    CongestionControl, CongestionController, CongestionControllerKind, CongestionStats, Cubic,
    NewReno, Pacer, MAX_CONGESTION_WINDOW,
};
pub use connection::{
    AddressedTransmit, Connection, ConnectionConfig, ConnectionEvent, EarlyDataPolicy, Role,
    ServerOptions, ServerOptionsWithPreferredAddress, State, ZeroRttPolicy,
};
pub use crypto::{
    client_initial_secret, derive_initial, hkdf_expand, hkdf_expand_label, hkdf_extract,
    initial_secret, retry_tag, server_initial_secret, verify_retry_tag, AeadKey, HashAlgorithm,
    InitialKeys, PacketKeys, PacketProtector, Side, Unprotected,
};
pub use ecn::{EcnAckOutcome, EcnCodepoint, EcnConfig, EcnState, EcnValidation};
pub use error::{Error, Result};
pub use frame::{DatagramFrame, EcnCounts, Frame, Limits};
pub use header::{
    DecodedHeader, Header, LongHeader, LongHeaderKind, PacketLayout, PacketType, RetryHeader,
    ShortHeader, VersionNegotiationHeader, QUIC_VERSION_1, RETRY_INTEGRITY_TAG_LEN,
};
pub use path::{NetworkPath, PathState};
pub use protection::{Algorithm, HeaderProtectionKey};
pub use recovery::{
    AckOutcome, AckedPacket, LossRecovery, LostPacket, RttEstimator, SentFrame, SentPacket,
    TimeoutEvent,
};
pub use retry::{RetryConfig, RetryTokenManager};
pub use session::{
    ClientSession, ClientSessionCache, DEFAULT_MAX_SESSION_AGE, DEFAULT_SESSION_CACHE_CAPACITY,
    MAX_SESSION_CACHE_CAPACITY,
};
pub use stream::{Stream, StreamId, StreamWrite};
pub use tls::Level;
pub use transport_params::{PreferredAddress, TransportParameters, UnknownTransportParameter};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
