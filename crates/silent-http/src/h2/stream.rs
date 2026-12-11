use core::fmt;

use crate::h2::error::{H2Error, H2Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamState {
    Idle,
    ReservedLocal,
    ReservedRemote,
    Open,
    HalfClosedLocal,
    HalfClosedRemote,
    Closed,
}

impl StreamState {
    pub fn is_idle(self) -> bool {
        self == Self::Idle
    }

    pub fn is_reserved(self) -> bool {
        matches!(self, Self::ReservedLocal | Self::ReservedRemote)
    }

    pub fn is_closed(self) -> bool {
        self == Self::Closed
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Open | Self::HalfClosedLocal | Self::HalfClosedRemote
        )
    }

    pub fn can_send(self) -> bool {
        matches!(self, Self::Open | Self::HalfClosedRemote)
    }

    pub fn can_receive(self) -> bool {
        matches!(self, Self::Open | Self::HalfClosedLocal)
    }

    pub fn send_headers(self, end_stream: bool) -> H2Result<Self> {
        match self {
            Self::Idle => Ok(ended(end_stream, Self::HalfClosedLocal, Self::Open)),
            Self::ReservedLocal => Ok(ended(end_stream, Self::Closed, Self::HalfClosedRemote)),
            Self::Open => Ok(ended(end_stream, Self::HalfClosedLocal, Self::Open)),
            Self::HalfClosedRemote => Ok(ended(end_stream, Self::Closed, Self::HalfClosedRemote)),
            other => Err(state_error(0, other, "HEADERS")),
        }
    }

    pub fn receive_headers(self, end_stream: bool) -> H2Result<Self> {
        match self {
            Self::Idle => Ok(ended(end_stream, Self::HalfClosedRemote, Self::Open)),
            Self::ReservedRemote => Ok(ended(end_stream, Self::Closed, Self::HalfClosedLocal)),
            Self::Open => Ok(ended(end_stream, Self::HalfClosedRemote, Self::Open)),
            Self::HalfClosedLocal => Ok(ended(end_stream, Self::Closed, Self::HalfClosedLocal)),
            other => Err(state_error(0, other, "HEADERS")),
        }
    }

    pub fn send_data(self, end_stream: bool) -> H2Result<Self> {
        match self {
            Self::Open => Ok(ended(end_stream, Self::HalfClosedLocal, Self::Open)),
            Self::HalfClosedRemote => Ok(ended(end_stream, Self::Closed, Self::HalfClosedRemote)),
            other => Err(state_error(0, other, "DATA")),
        }
    }

    pub fn receive_data(self, end_stream: bool) -> H2Result<Self> {
        match self {
            Self::Open => Ok(ended(end_stream, Self::HalfClosedRemote, Self::Open)),
            Self::HalfClosedLocal => Ok(ended(end_stream, Self::Closed, Self::HalfClosedLocal)),
            other => Err(state_error(0, other, "DATA")),
        }
    }

    pub fn send_rst_stream(self) -> H2Result<Self> {
        match self {
            Self::Idle => Err(state_error(0, self, "RST_STREAM")),
            Self::Closed => Ok(Self::Closed),
            _ => Ok(Self::Closed),
        }
    }

    pub fn receive_rst_stream(self) -> H2Result<Self> {
        match self {
            Self::Idle => Err(state_error(0, self, "RST_STREAM")),
            Self::Closed => Ok(Self::Closed),
            _ => Ok(Self::Closed),
        }
    }

    pub fn reserve_local(self) -> H2Result<Self> {
        match self {
            Self::Idle => Ok(Self::ReservedLocal),
            other => Err(state_error(0, other, "PUSH_PROMISE")),
        }
    }

    pub fn reserve_remote(self) -> H2Result<Self> {
        match self {
            Self::Idle => Ok(Self::ReservedRemote),
            other => Err(state_error(0, other, "PUSH_PROMISE")),
        }
    }
}

fn ended(end_stream: bool, when_end: StreamState, otherwise: StreamState) -> StreamState {
    if end_stream {
        when_end
    } else {
        otherwise
    }
}

fn state_error(stream_id: u32, state: StreamState, frame: &'static str) -> H2Error {
    H2Error::InvalidStreamState {
        stream_id,
        state,
        frame,
    }
}

impl fmt::Display for StreamState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Idle => "idle",
            Self::ReservedLocal => "reserved (local)",
            Self::ReservedRemote => "reserved (remote)",
            Self::Open => "open",
            Self::HalfClosedLocal => "half-closed (local)",
            Self::HalfClosedRemote => "half-closed (remote)",
            Self::Closed => "closed",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    pub(crate) id: u32,
    pub(crate) state: StreamState,
    pub(crate) send_window: i64,
    pub(crate) recv_window: i64,
}

impl Stream {
    pub fn new(id: u32, send_window: u32, recv_window: u32) -> Self {
        Self {
            id,
            state: StreamState::Idle,
            send_window: i64::from(send_window),
            recv_window: i64::from(recv_window),
        }
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn state(&self) -> StreamState {
        self.state
    }

    pub fn send_window(&self) -> i64 {
        self.send_window
    }

    pub fn recv_window(&self) -> i64 {
        self.recv_window
    }
}
