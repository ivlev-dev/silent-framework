use bytes::Bytes;
use silent_http::h2::{error_code, Frame, H2Error, H2Limits, HeadersFrame, Role, StreamState};

use crate::common::{frame_bytes, start_pair, start_pair_with};

#[test]
fn pure_state_machine_transitions() {
    assert_eq!(
        StreamState::Idle.send_headers(false).expect("open"),
        StreamState::Open
    );
    assert_eq!(
        StreamState::Idle.send_headers(true).expect("half closed"),
        StreamState::HalfClosedLocal
    );
    assert_eq!(
        StreamState::Idle.receive_headers(false).expect("open"),
        StreamState::Open
    );
    assert_eq!(
        StreamState::Idle
            .receive_headers(true)
            .expect("half closed"),
        StreamState::HalfClosedRemote
    );
    assert_eq!(
        StreamState::Open.send_data(true).expect("half closed"),
        StreamState::HalfClosedLocal
    );
    assert_eq!(
        StreamState::Open.receive_data(true).expect("half closed"),
        StreamState::HalfClosedRemote
    );
    assert_eq!(
        StreamState::HalfClosedLocal
            .receive_data(true)
            .expect("closed"),
        StreamState::Closed
    );
    assert_eq!(
        StreamState::HalfClosedRemote
            .send_data(true)
            .expect("closed"),
        StreamState::Closed
    );
    assert_eq!(
        StreamState::Open
            .send_rst_stream()
            .expect("reset closes stream"),
        StreamState::Closed
    );
    assert_eq!(
        StreamState::ReservedLocal
            .send_headers(false)
            .expect("reserved local"),
        StreamState::HalfClosedRemote
    );
    assert_eq!(
        StreamState::ReservedRemote
            .receive_headers(false)
            .expect("reserved remote"),
        StreamState::HalfClosedLocal
    );
}

#[test]
fn pure_state_machine_rejects_invalid_transitions() {
    assert!(StreamState::Idle.send_data(false).is_err());
    assert!(StreamState::Idle.receive_data(false).is_err());
    assert!(StreamState::Idle.send_rst_stream().is_err());
    assert!(StreamState::Idle.receive_rst_stream().is_err());
    assert!(StreamState::HalfClosedLocal.send_data(false).is_err());
    assert!(StreamState::HalfClosedRemote.receive_data(false).is_err());
    assert!(StreamState::Closed.send_headers(false).is_err());
    assert!(StreamState::Closed.receive_headers(false).is_err());
    assert!(StreamState::ReservedLocal.receive_headers(false).is_err());
}

#[test]
fn connection_opens_and_closes_streams() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"request"), false)
        .expect("request");
    assert_eq!(client.stream(1).expect("stream").state(), StreamState::Open);
    let events = server.feed(&client.take_output()).expect("request");
    assert!(matches!(
        events[0],
        silent_http::h2::Event::Headers {
            stream_id: 1,
            end_stream: false,
            ..
        }
    ));
    assert_eq!(server.stream(1).expect("stream").state(), StreamState::Open);
    assert_eq!(server.active_streams(), 1);

    server
        .send_headers(1, Bytes::from_static(b"response"), true)
        .expect("response");
    assert_eq!(
        server.stream(1).expect("stream").state(),
        StreamState::HalfClosedLocal
    );
    let events = client.feed(&server.take_output()).expect("response");
    assert!(matches!(
        events[0],
        silent_http::h2::Event::Headers {
            stream_id: 1,
            end_stream: true,
            ..
        }
    ));
    assert_eq!(
        client.stream(1).expect("stream").state(),
        StreamState::HalfClosedRemote
    );

    client
        .send_data(1, Bytes::from_static(b"body"), true)
        .expect("body");
    assert_eq!(
        client.stream(1).expect("stream").state(),
        StreamState::Closed
    );
    let events = server.feed(&client.take_output()).expect("body");
    assert!(matches!(
        events[0],
        silent_http::h2::Event::Data {
            stream_id: 1,
            end_stream: true,
            ..
        }
    ));
    assert_eq!(
        server.stream(1).expect("stream").state(),
        StreamState::Closed
    );
    assert_eq!(client.active_streams(), 0);
    assert_eq!(server.active_streams(), 0);
}

#[test]
fn rst_stream_closes_stream_and_is_reported() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"request"), false)
        .expect("request");
    server.feed(&client.take_output()).expect("request");

    client
        .send_rst_stream(1, error_code::CANCEL)
        .expect("reset");
    assert_eq!(
        client.stream(1).expect("stream").state(),
        StreamState::Closed
    );
    let events = server.feed(&client.take_output()).expect("reset");
    assert_eq!(
        events,
        vec![silent_http::h2::Event::RstStream {
            stream_id: 1,
            error_code: error_code::CANCEL,
        }]
    );
    assert_eq!(
        server.stream(1).expect("stream").state(),
        StreamState::Closed
    );
    assert_eq!(server.active_streams(), 0);
}

#[test]
fn data_on_closed_stream_is_rejected() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"request"), false)
        .expect("request");
    server.feed(&client.take_output()).expect("request");
    server
        .send_rst_stream(1, error_code::REFUSED_STREAM)
        .expect("reset");
    client.feed(&server.take_output()).expect("reset");

    let data = frame_bytes(&Frame::Data(silent_http::h2::DataFrame {
        stream_id: 1,
        end_stream: false,
        data: Bytes::from_static(b"late"),
        padding: None,
    }));
    let error = server.feed(&data).expect_err("closed stream");
    assert!(matches!(
        error,
        H2Error::InvalidStreamState {
            stream_id: 1,
            state: StreamState::Closed,
            ..
        }
    ));
}

#[test]
fn data_on_idle_stream_is_rejected() {
    let (_client, mut server) = start_pair();
    let data = frame_bytes(&Frame::Data(silent_http::h2::DataFrame {
        stream_id: 1,
        end_stream: false,
        data: Bytes::from_static(b"early"),
        padding: None,
    }));
    assert_eq!(
        server.feed(&data),
        Err(H2Error::UnknownStream { stream_id: 1 })
    );
}

#[test]
fn stream_identifiers_are_validated() {
    let (mut client, mut server) = start_pair();
    assert_eq!(
        client.send_headers(2, Bytes::from_static(b"block"), false),
        Err(H2Error::InvalidStreamId { stream_id: 2 })
    );
    assert_eq!(
        client.send_headers(1, Bytes::from_static(b"block"), false),
        Ok(())
    );
    server.feed(&client.take_output()).expect("stream one");
    assert_eq!(
        client.send_headers(3, Bytes::from_static(b"block"), false),
        Ok(())
    );
    server.feed(&client.take_output()).expect("stream three");

    let (mut fresh_client, _fresh_server) = start_pair();
    fresh_client
        .send_headers(5, Bytes::from_static(b"block"), false)
        .expect("stream five");
    assert_eq!(
        fresh_client.send_headers(3, Bytes::from_static(b"block"), false),
        Err(H2Error::InvalidStreamId { stream_id: 3 })
    );

    let even_peer_headers = frame_bytes(&Frame::Headers(HeadersFrame {
        stream_id: 2,
        end_stream: false,
        end_headers: true,
        priority: None,
        block: Bytes::from_static(b"block"),
        padding: None,
    }));
    assert_eq!(
        server.feed(&even_peer_headers),
        Err(H2Error::InvalidStreamId { stream_id: 2 })
    );

    let (_client, mut client_side) = start_pair();
    let new_remote = frame_bytes(&Frame::Headers(HeadersFrame {
        stream_id: 2,
        end_stream: false,
        end_headers: true,
        priority: None,
        block: Bytes::from_static(b"block"),
        padding: None,
    }));
    assert_eq!(
        client_side.feed(&new_remote),
        Err(H2Error::InvalidStreamId { stream_id: 2 })
    );
}

#[test]
fn concurrent_stream_limit_is_enforced() {
    let limits = H2Limits {
        max_concurrent_streams: 1,
        ..H2Limits::default()
    };
    let (mut client, mut server) = start_pair_with(H2Limits::default(), limits);
    let mut input = Vec::new();
    for stream_id in [1u32, 3] {
        input.extend_from_slice(
            frame_bytes(&Frame::Headers(HeadersFrame {
                stream_id,
                end_stream: false,
                end_headers: true,
                priority: None,
                block: Bytes::from_static(b"block"),
                padding: None,
            }))
            .as_ref(),
        );
    }
    let error = server.feed(&input).expect_err("limit must be enforced");
    assert_eq!(error, H2Error::TooManyStreams { limit: 1 });
    let _ = client.take_output();
}

#[test]
fn server_cannot_initiate_streams_without_push_support() {
    let mut server = silent_http::h2::Connection::server();
    assert_eq!(
        server.send_headers(2, Bytes::from_static(b"block"), false),
        Err(H2Error::PushPromiseUnsupported)
    );
}

#[test]
fn invalid_limits_are_rejected() {
    let limits = H2Limits {
        max_frame_size: 1000,
        ..H2Limits::default()
    };
    assert!(silent_http::h2::Connection::with_limits(Role::Client, limits).is_err());

    let limits = H2Limits {
        max_buffered_bytes: 100,
        ..H2Limits::default()
    };
    assert!(silent_http::h2::Connection::with_limits(Role::Server, limits).is_err());
}
