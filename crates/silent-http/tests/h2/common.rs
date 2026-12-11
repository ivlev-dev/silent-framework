use bytes::{Bytes, BytesMut};
use silent_http::h2::{encode, Connection, Event, Frame, H2Limits, Role, CLIENT_PREFACE};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut state = self.0;
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        self.0 = state;
        state
    }

    pub fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next_u64() & 0xff) as u8).collect()
    }
}

pub fn frame_bytes(frame: &Frame) -> Bytes {
    let mut out = BytesMut::new();
    encode(frame, &mut out).expect("frame must encode");
    out.freeze()
}

pub fn start_pair() -> (Connection, Connection) {
    start_pair_with(H2Limits::default(), H2Limits::default())
}

pub fn start_pair_with(
    client_limits: H2Limits,
    server_limits: H2Limits,
) -> (Connection, Connection) {
    let mut client = Connection::with_limits(Role::Client, client_limits).expect("client limits");
    let mut server = Connection::with_limits(Role::Server, server_limits).expect("server limits");

    client.start().expect("client start");
    let output = client.take_output();
    assert!(output.starts_with(CLIENT_PREFACE));
    let events = server.feed(&output).expect("server preface");
    assert!(events
        .iter()
        .any(|event| matches!(event, Event::Settings { .. })));

    server.start().expect("server start");
    server.send_settings_ack().expect("server settings ack");
    let output = server.take_output();
    let events = client.feed(&output).expect("client settings");
    assert!(events
        .iter()
        .any(|event| matches!(event, Event::Settings { .. })));

    client.send_settings_ack().expect("client settings ack");
    let output = client.take_output();
    let events = server.feed(&output).expect("server settings ack");
    assert!(events
        .iter()
        .any(|event| matches!(event, Event::SettingsAck)));

    (client, server)
}
