use bytes::{Bytes, BytesMut};
use silent_http::h2::{
    encode, DataFrame, Event, FlowControl, Frame, H2Error, MAX_STREAM_ID, MAX_WINDOW_SIZE,
};

use crate::common::start_pair;

#[test]
fn flow_control_consumes_and_checks_windows() {
    let mut flow = FlowControl::new();
    assert_eq!(flow.connection_send(), 65_535);
    assert_eq!(flow.connection_recv(), 65_535);

    flow.take_send(65_535).expect("consume send");
    assert_eq!(flow.connection_send(), 0);
    assert_eq!(
        flow.take_send(1),
        Err(H2Error::FlowControlExceeded {
            stream_id: None,
            window: 0,
            size: 1,
        })
    );

    flow.take_recv(10).expect("consume recv");
    assert_eq!(flow.connection_recv(), 65_525);
    assert!(flow.take_recv(usize::MAX).is_err());
}

#[test]
fn flow_control_updates_and_overflow() {
    let mut flow = FlowControl::new();
    flow.update_send(10).expect("update");
    assert_eq!(flow.connection_send(), 65_545);
    assert_eq!(flow.update_send(0), Err(H2Error::ZeroWindowUpdate));
    assert!(matches!(
        flow.update_send(MAX_WINDOW_SIZE),
        Err(H2Error::WindowOverflow {
            stream_id: None,
            ..
        })
    ));
}

#[test]
fn initial_window_setters_report_delta() {
    let mut flow = FlowControl::new();
    assert_eq!(flow.set_initial_send(100).expect("send"), -65_435);
    assert_eq!(flow.initial_send(), 100);
    assert_eq!(flow.set_initial_recv(200).expect("recv"), -65_335);
    assert_eq!(flow.initial_recv(), 200);
    assert!(flow.set_initial_send(MAX_WINDOW_SIZE).is_ok());
    assert!(flow.set_initial_send(MAX_WINDOW_SIZE + 1).is_err());
}

#[test]
fn padded_data_is_delivered_unpadded_and_charges_whole_payload() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"request"), false)
        .expect("headers");
    server.feed(&client.take_output()).expect("request");

    let send_before = server.connection_send_window();
    let recv_before = client.connection_recv_window();
    server
        .send_data_padded(1, Bytes::from_static(b"hello"), true, 3)
        .expect("data");
    assert_eq!(server.connection_send_window(), send_before - 9);

    let events = client.feed(&server.take_output()).expect("data");
    assert!(matches!(
        &events[0],
        Event::Data {
            stream_id: 1,
            end_stream: true,
            data,
        } if data.as_ref() == b"hello"
    ));
    assert_eq!(client.connection_recv_window(), recv_before - 9);
    assert_eq!(client.stream(1).expect("stream").recv_window(), 65_535 - 9);
}

#[test]
fn stream_window_can_be_exhausted_and_restored() {
    let (mut client, mut server) = start_pair();
    server
        .send_settings(&[silent_http::h2::Setting::new(
            silent_http::h2::setting_id::INITIAL_WINDOW_SIZE,
            4,
        )])
        .expect("settings");
    client.feed(&server.take_output()).expect("settings");

    client
        .send_headers(1, Bytes::from_static(b"request"), false)
        .expect("headers");
    server.feed(&client.take_output()).expect("request");
    assert_eq!(client.stream(1).expect("stream").send_window(), 4);

    let error = client
        .send_data(1, Bytes::from_static(b"hello"), false)
        .expect_err("window exceeded");
    assert!(matches!(
        error,
        H2Error::FlowControlExceeded {
            stream_id: Some(1),
            window: 4,
            size: 5,
        }
    ));

    server.send_window_update(1, 100).expect("window update");
    assert_eq!(server.stream(1).expect("stream").recv_window(), 104);
    let events = client.feed(&server.take_output()).expect("window update");
    assert_eq!(
        events[0],
        Event::WindowUpdate {
            stream_id: 1,
            increment: 100,
        }
    );
    assert_eq!(client.stream(1).expect("stream").send_window(), 104);
    client
        .send_data(1, Bytes::from_static(b"hello"), false)
        .expect("data after update");
}

#[test]
fn connection_window_update_grants_credit() {
    let (mut client, mut server) = start_pair();
    server
        .send_window_update(0, 1000)
        .expect("connection update");
    assert_eq!(server.connection_recv_window(), 66_535);
    let events = client.feed(&server.take_output()).expect("update");
    assert_eq!(
        events[0],
        Event::WindowUpdate {
            stream_id: 0,
            increment: 1000,
        }
    );
    assert_eq!(client.connection_send_window(), 66_535);
}

#[test]
fn incoming_window_update_overflow_is_rejected() {
    let (_client, mut server) = start_pair();
    let raw = [0, 0, 4, 8, 0, 0, 0, 0, 0, 0x7f, 0xff, 0xff, 0xff];
    assert!(matches!(
        server.feed(&raw),
        Err(H2Error::WindowOverflow {
            stream_id: None,
            ..
        })
    ));
}

#[test]
fn zero_increment_from_peer_is_rejected() {
    let (_client, mut server) = start_pair();
    let raw = [0, 0, 4, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(server.feed(&raw), Err(H2Error::ZeroWindowUpdate));
}

#[test]
fn window_update_overflow_is_rejected() {
    let (_client, mut server) = start_pair();
    assert!(matches!(
        server.send_window_update(0, MAX_STREAM_ID),
        Err(H2Error::WindowOverflow {
            stream_id: None,
            ..
        })
    ));
}

#[test]
fn connection_window_exhaustion_is_rejected() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"request"), false)
        .expect("headers");
    server.feed(&client.take_output()).expect("request");

    let payload = Bytes::from(vec![0u8; 65_536]);
    let error = client
        .send_data(1, payload, false)
        .expect_err("connection window exceeded");
    assert!(matches!(
        error,
        H2Error::FlowControlExceeded {
            stream_id: None,
            window: 65_535,
            ..
        }
    ));
}

#[test]
fn negative_window_from_settings_is_allowed_until_send() {
    let (mut client, mut server) = start_pair();
    server
        .send_settings(&[silent_http::h2::Setting::new(
            silent_http::h2::setting_id::INITIAL_WINDOW_SIZE,
            100,
        )])
        .expect("settings");
    client.feed(&server.take_output()).expect("settings");
    client
        .send_headers(1, Bytes::from_static(b"request"), false)
        .expect("headers");
    server.feed(&client.take_output()).expect("request");
    client
        .send_data(1, Bytes::from_static(&[0u8; 50]), false)
        .expect("data");
    server.feed(&client.take_output()).expect("data");
    assert_eq!(client.stream(1).expect("stream").send_window(), 50);

    server
        .send_settings(&[silent_http::h2::Setting::new(
            silent_http::h2::setting_id::INITIAL_WINDOW_SIZE,
            10,
        )])
        .expect("settings");
    client.feed(&server.take_output()).expect("settings");
    assert_eq!(client.stream(1).expect("stream").send_window(), -40);
    assert!(matches!(
        client.send_data(1, Bytes::from_static(b"x"), false),
        Err(H2Error::FlowControlExceeded {
            stream_id: Some(1),
            window: -40,
            ..
        })
    ));
}

#[test]
fn data_is_split_on_peer_max_frame_size() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"request"), true)
        .expect("headers");
    server.feed(&client.take_output()).expect("request");

    let payload = Bytes::from(vec![7u8; 40_000]);
    let send_before = server.connection_send_window();
    server.send_data(1, payload.clone(), true).expect("data");
    let bytes = server.take_output();
    let mut frames = 0;
    let mut offset = 0;
    while offset < bytes.len() {
        let (frame, consumed) = silent_http::h2::decode(&bytes[offset..], 16_384).expect("frame");
        match frame {
            Frame::Data(data) => {
                assert!(data.data.len() <= 16_384);
                frames += 1;
            }
            other => panic!("unexpected frame {other:?}"),
        }
        offset += consumed;
    }
    assert_eq!(frames, 3);
    assert_eq!(server.connection_send_window(), send_before - 40_000);

    let events = client.feed(&bytes).expect("data");
    let mut total = 0;
    for event in &events {
        match event {
            Event::Data {
                stream_id: 1,
                end_stream,
                data,
            } => {
                total += data.len();
                assert_eq!(!*end_stream, total < 40_000);
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    assert_eq!(total, payload.len());
}

#[test]
fn frame_data_flow_size_accounts_for_padded_flag_with_zero_padding() {
    let frame = Frame::Data(DataFrame {
        stream_id: 1,
        end_stream: false,
        data: Bytes::new(),
        padding: Some(0),
    });
    let mut out = BytesMut::new();
    encode(&frame, &mut out).expect("encode");
    let (decoded, _) = silent_http::h2::decode(&out, 16_384).expect("decode");
    match decoded {
        Frame::Data(data) => assert_eq!(data.flow_size(), 1),
        other => panic!("unexpected frame {other:?}"),
    }
}
