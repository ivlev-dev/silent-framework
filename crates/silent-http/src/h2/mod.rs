mod connection;
mod error;
mod flow;
mod frame;
mod header;
mod limits;
mod settings;
mod stream;

pub use connection::{Connection, Event, Role, CLIENT_PREFACE};
pub type ConnectionState = Connection;
pub use error::{H2Error, H2Result};
pub use flow::FlowControl;
pub use frame::{
    decode, encode, error_code, error_code_name, flag, ContinuationFrame, DataFrame, Frame,
    FrameHeader, FrameType, GoAwayFrame, HeadersFrame, PingFrame, Priority, PriorityFrame,
    PushPromiseFrame, RstStreamFrame, SettingsFrame, UnknownFrame, WindowUpdateFrame,
    FRAME_HEADER_LEN, MAX_FRAME_SIZE, MAX_STREAM_ID,
};
pub use header::{
    decode_header_block, encode_header_block, HeaderDecoder, HeaderEncoder, HeaderField,
};
pub use limits::H2Limits;
pub use settings::{
    setting_id, Setting, Settings, DEFAULT_HEADER_TABLE_SIZE, DEFAULT_INITIAL_WINDOW_SIZE,
    DEFAULT_MAX_FRAME_SIZE, MAX_MAX_FRAME_SIZE, MAX_WINDOW_SIZE, MIN_MAX_FRAME_SIZE,
};
pub use stream::{Stream, StreamState};
