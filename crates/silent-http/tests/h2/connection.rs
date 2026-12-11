use bytes::{Bytes, BytesMut};
use silent_http::h2::{
    decode_header_block, encode, Connection, Event, Frame, GoAwayFrame, H2Error, H2Limits,
    HeaderDecoder, HeaderField, PingFrame, PushPromiseFrame, Role, UnknownFrame, CLIENT_PREFACE,
};

use crate::common::{frame_bytes, start_pair};

struct FakeDecoder;

impl HeaderDecoder for FakeDecoder {
    type Error = ();

    fn decode(&mut self, block: &[u8]) -> Result<Vec<HeaderField>, Self::Error> {
        Ok(vec![HeaderField::new(
            Bytes::from_static(b"x-block"),
            Bytes::copy_from_slice(block),
        )])
    }
}

#[test]
fn client_starts_with_preface_and_settings() {
    let mut client = Connection::client();
    client.start().expect("start");
    let output = client.take_output();
    assert!(output.starts_with(CLIENT_PREFACE));
    let (frame, consumed) = silent_http::h2::decode(
        &output[CLIENT_PREFACE.len()..],
        silent_http::h2::MAX_FRAME_SIZE,
    )
    .expect("settings frame");
    assert!(matches!(frame, Frame::Settings(settings) if !settings.ack));
    assert_eq!(consumed, output.len() - CLIENT_PREFACE.len());
    assert_eq!(client.start(), Err(H2Error::AlreadyStarted));
}

#[test]
fn padded_and_prioritized_headers_are_encoded() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers_padded(1, Bytes::from_static(b"block"), false, 5)
        .expect("padded headers");
    let events = server.feed(&client.take_output()).expect("padded headers");
    match &events[0] {
        Event::Headers { header_block, .. } => assert_eq!(header_block.as_ref(), b"block"),
        other => panic!("unexpected event {other:?}"),
    }

    client
        .send_headers_with_priority(
            3,
            Bytes::from_static(b"priority"),
            false,
            0,
            Some(silent_http::h2::Priority {
                dependency: 1,
                exclusive: true,
                weight: 32,
            }),
        )
        .expect("priority headers");
    let events = server
        .feed(&client.take_output())
        .expect("priority headers");
    match &events[0] {
        Event::Headers { stream_id: 3, .. } => {}
        other => panic!("unexpected event {other:?}"),
    }
}

#[test]
fn raw_frame_encoding_is_available_on_connection() {
    let mut client = Connection::client();
    client
        .encode(&Frame::Ping(PingFrame {
            ack: false,
            opaque: *b"rawframe",
        }))
        .expect("encode");
    let output = client.take_output();
    let (frame, consumed) =
        silent_http::h2::decode(&output, silent_http::h2::MAX_FRAME_SIZE).expect("decode");
    assert!(matches!(
        frame,
        Frame::Ping(PingFrame {
            ack: false,
            opaque,
        }) if opaque == *b"rawframe"
    ));
    assert_eq!(consumed, output.len());
}

#[test]
fn roles_expose_the_client_preface() {
    assert_eq!(silent_http::h2::Role::Client.preface(), CLIENT_PREFACE);
    assert!(silent_http::h2::Role::Server.preface().is_empty());
}

#[test]
fn server_start_does_not_emit_preface() {
    let mut server = Connection::server();
    server.start().expect("start");
    let output = server.take_output();
    let (frame, _) =
        silent_http::h2::decode(&output, silent_http::h2::MAX_FRAME_SIZE).expect("settings");
    assert!(matches!(frame, Frame::Settings(settings) if !settings.ack));
}

#[test]
fn invalid_server_preface_is_rejected() {
    let mut server = Connection::server();
    assert_eq!(server.feed(&[b'X'; 24]), Err(H2Error::InvalidPreface));
    assert!(server.is_failed());
    assert_eq!(server.feed(b""), Err(H2Error::Failed));
}

#[test]
fn server_preface_accepts_any_chunking() {
    let mut client = Connection::client();
    client.start().expect("start");
    let output = client.take_output();
    let mut server = Connection::server();
    let mut events = Vec::new();
    for byte in output.iter() {
        events.extend(server.feed(&[*byte]).expect("partial feed"));
    }
    assert!(events
        .iter()
        .any(|event| matches!(event, Event::Settings { .. })));
}

#[test]
fn first_frame_must_be_settings() {
    let mut client = Connection::client();
    let ping = frame_bytes(&Frame::Ping(PingFrame {
        ack: false,
        opaque: *b"12345678",
    }));
    assert_eq!(client.feed(&ping), Err(H2Error::MissingSettings));

    let mut server = Connection::server();
    let mut input = Vec::from(CLIENT_PREFACE);
    input.extend_from_slice(&ping);
    assert_eq!(server.feed(&input), Err(H2Error::MissingSettings));
}

#[test]
fn settings_ack_as_first_frame_is_rejected() {
    let mut client = Connection::client();
    let mut out = BytesMut::new();
    encode(
        &Frame::Settings(silent_http::h2::SettingsFrame {
            ack: true,
            settings: Vec::new(),
        }),
        &mut out,
    )
    .expect("ack");
    assert_eq!(client.feed(&out), Err(H2Error::MissingSettings));
}

#[test]
fn ping_is_reported_and_acknowledged() {
    let (mut client, mut server) = start_pair();
    client.send_ping(*b"pingpong").expect("ping");
    let events = server.feed(&client.take_output()).expect("ping");
    assert_eq!(
        events,
        vec![Event::Ping {
            ack: false,
            opaque: *b"pingpong",
        }]
    );
    server.send_ping_ack(*b"pingpong").expect("ack");
    let events = client.feed(&server.take_output()).expect("ack");
    assert_eq!(
        events,
        vec![Event::Ping {
            ack: true,
            opaque: *b"pingpong",
        }]
    );
}

#[test]
fn push_promise_is_detected_and_rejected() {
    let (_client, mut client_side) = start_pair();
    let frame = Frame::PushPromise(PushPromiseFrame {
        stream_id: 1,
        end_headers: true,
        promised_stream_id: 2,
        block: Bytes::from_static(b"\x82"),
        padding: None,
    });
    assert_eq!(
        client_side.feed(&frame_bytes(&frame)),
        Err(H2Error::PushPromiseUnsupported)
    );
}

#[test]
fn unknown_frame_types_are_ignored() {
    let (_client, mut server) = start_pair();
    let frame = Frame::Unknown(UnknownFrame {
        frame_type: 0x42,
        flags: 0xff,
        stream_id: 3,
        payload: Bytes::from_static(b"extension"),
    });
    assert_eq!(server.feed(&frame_bytes(&frame)), Ok(Vec::new()));
}

#[test]
fn goaway_stops_new_streams_and_closes_unprocessed_ones() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"one"), false)
        .expect("one");
    server.feed(&client.take_output()).expect("one");
    client
        .send_headers(3, Bytes::from_static(b"two"), false)
        .expect("two");
    server.feed(&client.take_output()).expect("two");

    server
        .send_goaway(1, 0, Bytes::from_static(b"bye"))
        .expect("goaway");
    let events = client.feed(&server.take_output()).expect("goaway");
    assert_eq!(
        events,
        vec![Event::GoAway {
            last_stream_id: 1,
            error_code: 0,
            debug_data: Bytes::from_static(b"bye"),
        }]
    );
    assert!(client.is_goaway_received());
    assert_eq!(client.goaway_last_stream_id(), 1);
    assert_eq!(
        client.stream(3).expect("stream three").state(),
        silent_http::h2::StreamState::Closed
    );
    assert_eq!(
        client.stream(1).expect("stream one").state(),
        silent_http::h2::StreamState::Open
    );
    assert_eq!(
        client.send_headers(5, Bytes::from_static(b"three"), false),
        Err(H2Error::GoAwayReceived)
    );
    client
        .send_data(1, Bytes::from_static(b"still alive"), false)
        .expect("existing stream remains usable");
    let events = server
        .feed(&client.take_output())
        .expect("data after goaway");
    assert!(matches!(events[0], Event::Data { stream_id: 1, .. }));
}

#[test]
fn request_response_exchange_through_both_roles() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"request"), true)
        .expect("request");
    let events = server.feed(&client.take_output()).expect("request");
    assert!(matches!(
        events[0],
        Event::Headers {
            stream_id: 1,
            end_stream: true,
            ..
        }
    ));

    server
        .send_headers(1, Bytes::from_static(b"response"), false)
        .expect("response");
    server
        .send_data(1, Bytes::from_static(b"body"), true)
        .expect("body");
    let events = client.feed(&server.take_output()).expect("response");
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        Event::Headers {
            stream_id: 1,
            end_stream: false,
            ..
        }
    ));
    assert!(matches!(
        events[1],
        Event::Data {
            stream_id: 1,
            end_stream: true,
            ..
        }
    ));
    assert_eq!(
        client.stream(1).expect("client stream").state(),
        silent_http::h2::StreamState::Closed
    );
    assert_eq!(
        server.stream(1).expect("server stream").state(),
        silent_http::h2::StreamState::Closed
    );
}

#[test]
fn zero_stream_data_is_rejected_before_state_changes() {
    let (_client, mut server) = start_pair();
    let raw = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(server.feed(&raw), Err(H2Error::StreamIdZero));
}

#[test]
fn header_decoder_integration_point_is_usable() {
    let mut decoder = FakeDecoder;
    let fields = decode_header_block(&mut decoder, b"\x82\x84").expect("decode");
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].name.as_ref(), b"x-block");
    assert_eq!(fields[0].value.as_ref(), b"\x82\x84");

    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"\x82\x84"), false)
        .expect("headers");
    let events = server.feed(&client.take_output()).expect("headers");
    match &events[0] {
        Event::Headers { header_block, .. } => {
            let fields = decode_header_block(&mut decoder, header_block).expect("decoded");
            assert_eq!(fields[0].value.as_ref(), b"\x82\x84");
        }
        other => panic!("unexpected event {other:?}"),
    }
}

#[test]
fn oversized_frame_is_rejected_from_header_alone() {
    let limits = H2Limits {
        max_frame_size: 16_384,
        ..H2Limits::default()
    };
    let mut server = Connection::with_limits(Role::Server, limits).expect("server");
    let mut input = Vec::from(CLIENT_PREFACE);
    input.extend_from_slice(&[0, 0x40, 0x01, 1, 0, 0, 0, 0, 1]);
    assert_eq!(
        server.feed(&input),
        Err(H2Error::FrameTooLarge {
            length: 16_385,
            max: 16_384,
        })
    );
}

#[test]
fn buffer_limit_is_enforced() {
    let limits = H2Limits {
        max_buffered_bytes: 16_394,
        ..H2Limits::default()
    };
    let mut server = Connection::with_limits(Role::Server, limits).expect("server");
    assert_eq!(
        server.feed(&vec![0u8; 16_395]),
        Err(H2Error::BufferLimit { limit: 16_394 })
    );
}

#[test]
fn server_can_be_constructed_with_explicit_limits() {
    let limits = H2Limits {
        max_concurrent_streams: 7,
        max_header_block_size: 1024,
        ..H2Limits::default()
    };
    let server = Connection::with_limits(Role::Server, limits).expect("server");
    assert_eq!(server.role(), Role::Server);
    assert_eq!(server.limits(), limits);
    assert_eq!(server.active_streams(), 0);
}

#[test]
fn goaway_debug_data_may_be_empty() {
    let mut client = Connection::client();
    let mut out = BytesMut::new();
    encode(
        &Frame::GoAway(GoAwayFrame {
            last_stream_id: 0,
            error_code: 0,
            debug_data: Bytes::new(),
        }),
        &mut out,
    )
    .expect("goaway");
    let mut input = BytesMut::new();
    encode(
        &Frame::Settings(silent_http::h2::SettingsFrame {
            ack: false,
            settings: Vec::new(),
        }),
        &mut input,
    )
    .expect("settings");
    input.extend_from_slice(&out);
    let events = client.feed(&input).expect("feed");
    assert_eq!(
        events[1],
        Event::GoAway {
            last_stream_id: 0,
            error_code: 0,
            debug_data: Bytes::new(),
        }
    );
}
