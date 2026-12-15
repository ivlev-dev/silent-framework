mod capsule;
mod control;
mod flow;
mod session;

pub use capsule::{encode_capsule, Capsule, CapsuleDecoder, CapsuleError};
pub use control::{ControlCapsule, ControlError, MAX_CLOSE_MESSAGE};
pub use flow::{
    CapsuleOutcome, DataSendOutcome, FlowControl, FlowControlConfig, FlowControlError,
    FlowControlSettings, StreamOpenOutcome, MAX_DATA_VALUE, MAX_STREAMS_VALUE,
};
pub use session::{
    decode_datagram, decode_stream_preamble, encode_datagram, encode_stream_preamble, SessionError,
    StreamKind, WebTransportRequest,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub const ALPN_H3: &[u8] = b"h3";
pub const UPGRADE_TOKEN: &str = "webtransport-h3";
pub const CONNECT_PROTOCOL: &str = "webtransport-h3";

pub const SETTINGS_WT_ENABLED: u64 = 0x20b8933b;
pub const SETTINGS_WT_INITIAL_MAX_DATA: u64 = 0x2b61;
pub const SETTINGS_WT_INITIAL_MAX_STREAMS_UNI: u64 = 0x2b64;
pub const SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI: u64 = 0x2b65;
pub const SETTINGS_ENABLE_CONNECT_PROTOCOL: u64 = 0x08;
pub const SETTINGS_H3_DATAGRAM: u64 = 0x33;

pub const STREAM_TYPE_UNI: u64 = 0x54;
pub const STREAM_SIGNAL_BIDI: u64 = 0x41;

pub const WT_CLOSE_SESSION: u64 = 0x2843;
pub const WT_DRAIN_SESSION: u64 = 0x78ae;
pub const WT_BUFFERED_STREAM_REJECTED: u64 = 0x3994bd84;
pub const WT_SESSION_GONE: u64 = 0x170d7b68;
pub const WT_FLOW_CONTROL_ERROR: u64 = 0x045d4487;
pub const WT_MAX_DATA: u64 = 0x190b4d3d;
pub const WT_MAX_STREAM_DATA: u64 = 0x190b4d3e;
pub const WT_MAX_STREAMS_BIDI: u64 = 0x190b4d3f;
pub const WT_MAX_STREAMS_UNI: u64 = 0x190b4d40;
pub const WT_DATA_BLOCKED: u64 = 0x190b4d41;
pub const WT_STREAM_DATA_BLOCKED: u64 = 0x190b4d42;
pub const WT_STREAMS_BLOCKED_BIDI: u64 = 0x190b4d43;
pub const WT_STREAMS_BLOCKED_UNI: u64 = 0x190b4d44;

pub const WT_APPLICATION_ERROR_FIRST: u64 = 0x52e4a40fa8db;
pub const WT_APPLICATION_ERROR_LAST: u64 = 0x52e5ac983162;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Connecting,
    Established,
    Draining,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionId(pub u64);

impl SessionId {
    pub fn from_stream_id(stream_id: u64) -> Option<Self> {
        if stream_id & 0b11 == 0 {
            Some(Self(stream_id))
        } else {
            None
        }
    }

    pub fn stream_id(self) -> u64 {
        self.0
    }

    pub fn datagram_quarter_id(self) -> u64 {
        self.0 / 4
    }
}

pub fn application_error_to_http3(code: u32) -> u64 {
    let code = u64::from(code);
    WT_APPLICATION_ERROR_FIRST + code + code / 0x1e
}

pub fn http3_error_to_application(code: u64) -> Option<u32> {
    if !(WT_APPLICATION_ERROR_FIRST..=WT_APPLICATION_ERROR_LAST).contains(&code) {
        return None;
    }
    if (code - 0x21).is_multiple_of(0x1f) {
        return None;
    }
    let shifted = code - WT_APPLICATION_ERROR_FIRST;
    Some((shifted - shifted / 0x1f) as u32)
}

pub fn is_webtransport_error(code: u64) -> bool {
    (WT_APPLICATION_ERROR_FIRST..=WT_APPLICATION_ERROR_LAST).contains(&code)
        && !(code - 0x21).is_multiple_of(0x1f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_requires_client_bidirectional_stream() {
        assert_eq!(SessionId::from_stream_id(0), Some(SessionId(0)));
        assert_eq!(SessionId::from_stream_id(4), Some(SessionId(4)));
        assert_eq!(SessionId::from_stream_id(1), None);
        assert_eq!(SessionId::from_stream_id(2), None);
        assert_eq!(SessionId::from_stream_id(3), None);
        assert_eq!(SessionId(8).datagram_quarter_id(), 2);
    }

    #[test]
    fn application_error_roundtrip() {
        for code in [0, 1, 0x1d, 0x1e, 0x1f, 0xffff, 0xffff_ffff] {
            let http3 = application_error_to_http3(code);
            assert!(is_webtransport_error(http3));
            assert_eq!(http3_error_to_application(http3), Some(code));
        }
    }

    #[test]
    fn application_error_range_is_bounded() {
        assert_eq!(application_error_to_http3(0), WT_APPLICATION_ERROR_FIRST);
        assert_eq!(
            http3_error_to_application(WT_APPLICATION_ERROR_FIRST - 1),
            None
        );
        assert_eq!(
            http3_error_to_application(WT_APPLICATION_ERROR_LAST + 1),
            None
        );
    }

    #[test]
    fn reserved_http3_codepoints_are_rejected() {
        let reserved = 0x21_u64;
        assert!(!is_webtransport_error(reserved));
        assert_eq!(http3_error_to_application(reserved), None);
    }
}
