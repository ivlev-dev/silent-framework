use std::panic::{catch_unwind, AssertUnwindSafe};

use bytes::{Bytes, BytesMut};
use silent_http::h2::{
    Connection, ContinuationFrame, DataFrame, Event, Frame, H2Limits, HeadersFrame, PingFrame,
    Priority, PriorityFrame, RstStreamFrame, Setting, SettingsFrame, UnknownFrame,
    WindowUpdateFrame, CLIENT_PREFACE,
};

use crate::common::{frame_bytes, start_pair, Rng};

fn random_bytes(rng: &mut Rng, max: usize) -> Vec<u8> {
    let length = rng.below(max + 1);
    rng.bytes(length)
}

fn feed_in_chunks(connection: &mut Connection, data: &[u8], sizes: &[usize]) {
    let mut offset = 0;
    let mut index = 0;
    while offset < data.len() {
        let take = sizes[index % sizes.len()].min(data.len() - offset);
        let _ = connection.feed(&data[offset..offset + take]);
        offset += take;
        index += 1;
    }
    let _ = connection.feed(b"");
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng::new(0x1234_5678_9abc_def0);
    for case in 0..3000 {
        let data = random_bytes(&mut rng, 299);
        let sizes: Vec<usize> = (0..6).map(|_| 1 + rng.below(23)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut client = Connection::client();
            let _ = client.start();
            feed_in_chunks(&mut client, &data, &sizes);

            let mut server = Connection::server();
            feed_in_chunks(&mut server, &data, &sizes);
        }));
        assert!(result.is_ok(), "panic on random case {case}");
    }
}

#[test]
fn random_bytes_after_valid_preface_never_panic() {
    let mut rng = Rng::new(0x0f0f_aaaa_5555_1111);
    for case in 0..1500 {
        let mut data = Vec::from(CLIENT_PREFACE);
        data.extend_from_slice(&random_bytes(&mut rng, 399));
        let sizes: Vec<usize> = (0..5).map(|_| 1 + rng.below(17)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut server = Connection::server();
            feed_in_chunks(&mut server, &data, &sizes);
        }));
        assert!(result.is_ok(), "panic on preface case {case}");
    }
}

#[test]
fn random_bytes_under_tiny_limits_never_panic() {
    let limits = H2Limits {
        max_frame_size: 16_384,
        max_header_block_size: 8,
        max_concurrent_streams: 1,
        max_continuations: 1,
        max_buffered_bytes: 16_394,
    };
    let mut rng = Rng::new(0xdead_beef_1234_5678);
    for case in 0..1500 {
        let data = random_bytes(&mut rng, 199);
        let sizes: Vec<usize> = (0..4).map(|_| 1 + rng.below(9)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut server =
                Connection::with_limits(silent_http::h2::Role::Server, limits).expect("limits");
            feed_in_chunks(&mut server, &data, &sizes);
        }));
        assert!(result.is_ok(), "panic on tiny-limit case {case}");
    }
}

#[test]
fn valid_conversation_feeds_one_byte_at_a_time() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"a"), false)
        .expect("headers one");
    client
        .send_data(1, Bytes::from_static(b"bb"), false)
        .expect("data");
    client.send_ping(*b"12345678").expect("ping");
    client.send_window_update(0, 16).expect("window update");
    client
        .send_headers(3, Bytes::from_static(b"c"), true)
        .expect("headers three");
    let output = client.take_output();

    let mut events = Vec::new();
    for byte in output.iter() {
        events.extend(server.feed(&[*byte]).expect("partial feed"));
    }
    assert_eq!(events.len(), 5);
    assert!(matches!(events[0], Event::Headers { stream_id: 1, .. }));
    assert!(matches!(events[1], Event::Data { stream_id: 1, .. }));
    assert!(matches!(events[2], Event::Ping { ack: false, .. }));
    assert!(matches!(
        events[3],
        Event::WindowUpdate {
            stream_id: 0,
            increment: 16
        }
    ));
    assert!(matches!(
        events[4],
        Event::Headers {
            stream_id: 3,
            end_stream: true,
            ..
        }
    ));
}

#[test]
fn large_header_block_feeds_one_byte_at_a_time() {
    let (mut client, mut server) = start_pair();
    let block = Bytes::from(vec![0x40u8; 20_000]);
    client
        .send_headers(1, block.clone(), false)
        .expect("headers");
    let output = client.take_output();

    let mut events = Vec::new();
    for byte in output.iter() {
        events.extend(server.feed(&[*byte]).expect("partial feed"));
    }
    assert_eq!(events.len(), 1);
    match &events[0] {
        Event::Headers { header_block, .. } => assert_eq!(header_block, &block),
        other => panic!("unexpected event {other:?}"),
    }
}

fn random_frame(rng: &mut Rng) -> Frame {
    let stream_id = 1 + rng.below(15) as u32;
    match rng.below(9) {
        0 => Frame::Data(DataFrame {
            stream_id,
            end_stream: rng.below(2) == 0,
            data: Bytes::from(random_bytes(rng, 47)),
            padding: None,
        }),
        1 => Frame::Headers(HeadersFrame {
            stream_id,
            end_stream: rng.below(2) == 0,
            end_headers: rng.below(2) == 0,
            priority: None,
            block: Bytes::from(random_bytes(rng, 23)),
            padding: None,
        }),
        2 => Frame::Priority(PriorityFrame {
            stream_id,
            priority: Priority {
                dependency: 0,
                exclusive: rng.below(2) == 0,
                weight: 1 + rng.below(256) as u16,
            },
        }),
        3 => Frame::RstStream(RstStreamFrame {
            stream_id,
            error_code: rng.below(14) as u32,
        }),
        4 => Frame::Settings(SettingsFrame {
            ack: false,
            settings: vec![Setting::new(
                [0x1u16, 0x3, 0x6][rng.below(3)],
                rng.next_u64() as u32,
            )],
        }),
        5 => Frame::Ping(PingFrame {
            ack: rng.below(2) == 0,
            opaque: rng.next_u64().to_be_bytes(),
        }),
        6 => Frame::WindowUpdate(WindowUpdateFrame {
            stream_id: if rng.below(4) == 0 { 0 } else { stream_id },
            increment: 1 + rng.below(1000) as u32,
        }),
        7 => Frame::Continuation(ContinuationFrame {
            stream_id,
            end_headers: rng.below(2) == 0,
            block: Bytes::from(random_bytes(rng, 23)),
        }),
        _ => Frame::Unknown(UnknownFrame {
            frame_type: 0xa0 + rng.below(32) as u8,
            flags: rng.below(256) as u8,
            stream_id,
            payload: Bytes::from(random_bytes(rng, 31)),
        }),
    }
}

#[test]
fn random_valid_frames_never_panic() {
    let mut rng = Rng::new(0xaaa1_bbb2_ccc3_ddd4);
    for case in 0..1200 {
        let (mut client, mut server) = start_pair();
        let mut input = BytesMut::new();
        for _ in 0..rng.below(12) {
            let frame = random_frame(&mut rng);
            let encoded = frame_bytes(&frame);
            input.extend_from_slice(&encoded);
        }
        let sizes: Vec<usize> = (0..4).map(|_| 1 + rng.below(31)).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            feed_in_chunks(&mut server, &input, &sizes);
            let _ = client.take_output();
        }));
        assert!(result.is_ok(), "panic on frame case {case}");
    }
}
