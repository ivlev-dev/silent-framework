#![forbid(unsafe_code)]
#![allow(async_fn_in_trait)]

pub mod cache_service;
pub mod content_negotiation;
mod dav;
mod drain;
pub mod h2;
mod h3;
mod h3_server;
mod http1;
pub mod response_semantics;
mod server;
mod service;
mod shutdown;
mod transport;
mod websocket;
mod webtransport;

pub use dav::DavHttpService;
pub use h2::{select_protocol, Protocol};
pub use h3::{Http3Request, Http3Session, OutboundFrame, ServerStreams, SessionError};
pub use h3_server::{Http3Server, H3_PROTOCOL};
pub use server::{HttpServer, ServerError};
pub use service::{Request, Response, Service, WebSocketConfig, WebSocketUpgrade};
pub use shutdown::{
    ServerStats, ServerStatsSnapshot, Shutdown, ShutdownConfig, ShutdownSignal, SignalGuard,
};
pub use silent_quic::EcnConfig;
pub use silent_webtransport::FlowControlSettings;
pub use silent_ws::{CloseFrame, Message, WsConfig};
pub use transport::{TcpTransport, TlsStream, Transport};
pub use websocket::{
    EchoService, WebSocketService, DEFAULT_MAX_MESSAGES_PER_EVENT,
    DEFAULT_MAX_RESPONSE_BYTES_PER_EVENT,
};
pub use webtransport::{
    DatagramOverflow, OriginPolicy, StreamReset, WebTransportConfig, WebTransportEcho,
    WebTransportLimits, WebTransportPushError, WebTransportService, WebTransportSession,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
