#![forbid(unsafe_code)]

pub mod codec;
#[cfg(feature = "permessage-deflate")]
mod compression;
pub mod error;
pub mod extensions;
pub mod frame;
pub mod handshake;

pub use codec::{Event, Message, MessageKind, Role, WsCodec, WsConfig};
pub use error::{HandshakeRejection, HttpStatus, ProtocolError, WsError};
pub use extensions::{Extensions, PerMessageDeflateConfig, MAX_WINDOW_BITS, MIN_WINDOW_BITS};
pub use frame::{apply_mask, parse_header, CloseCode, CloseFrame, Frame, FrameHeader, OpCode};
pub use handshake::{
    accept_key, ExtensionOffer, ExtensionParameter, HandshakeOptions, HandshakeRequest,
    HandshakeResponse, Headers, WEBSOCKET_GUID,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
