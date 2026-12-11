use bytes::{Bytes, BytesMut};
use silent_http::h2::{
    decode, encode, flag, ContinuationFrame, DataFrame, Frame, FrameHeader, FrameType, GoAwayFrame,
    H2Error, HeadersFrame, PingFrame, Priority, PriorityFrame, PushPromiseFrame, RstStreamFrame,
    Setting, SettingsFrame, UnknownFrame, WindowUpdateFrame, FRAME_HEADER_LEN, MAX_FRAME_SIZE,
};

fn roundtrip(frame: Frame) {
    let bytes = super::common::frame_bytes(&frame);
    let (decoded, consumed) = decode(&bytes, MAX_FRAME_SIZE).expect("decode");
    assert_eq!(consumed, bytes.len());
    assert_eq!(decoded, frame);
}

#[test]
fn data_roundtrip_with_and_without_padding() {
    roundtrip(Frame::Data(DataFrame {
        stream_id: 1,
        end_stream: false,
        data: Bytes::from_static(b"hello"),
        padding: None,
    }));
    roundtrip(Frame::Data(DataFrame {
        stream_id: 7,
        end_stream: true,
        data: Bytes::from_static(b"payload"),
        padding: Some(9),
    }));
    roundtrip(Frame::Data(DataFrame {
        stream_id: 3,
        end_stream: true,
        data: Bytes::new(),
        padding: Some(255),
    }));
}

#[test]
fn headers_roundtrip_with_priority_and_padding() {
    let priority = Priority {
        dependency: 3,
        exclusive: true,
        weight: 256,
    };
    roundtrip(Frame::Headers(HeadersFrame {
        stream_id: 5,
        end_stream: true,
        end_headers: false,
        priority: Some(priority),
        block: Bytes::from_static(b"\x82\x84\x86"),
        padding: Some(4),
    }));
    roundtrip(Frame::Headers(HeadersFrame {
        stream_id: 1,
        end_stream: false,
        end_headers: true,
        priority: None,
        block: Bytes::from_static(b"x"),
        padding: Some(0),
    }));
    roundtrip(Frame::Headers(HeadersFrame {
        stream_id: 1,
        end_stream: false,
        end_headers: true,
        priority: None,
        block: Bytes::new(),
        padding: None,
    }));
}

#[test]
fn control_frames_roundtrip() {
    roundtrip(Frame::Priority(PriorityFrame {
        stream_id: 9,
        priority: Priority {
            dependency: 1,
            exclusive: false,
            weight: 16,
        },
    }));
    roundtrip(Frame::RstStream(RstStreamFrame {
        stream_id: 11,
        error_code: 8,
    }));
    roundtrip(Frame::Settings(SettingsFrame {
        ack: false,
        settings: vec![
            Setting::new(0x1, 4096),
            Setting::new(0x4, 65535),
            Setting::new(0x99, 7),
        ],
    }));
    roundtrip(Frame::Settings(SettingsFrame {
        ack: true,
        settings: Vec::new(),
    }));
    roundtrip(Frame::Ping(PingFrame {
        ack: false,
        opaque: *b"12345678",
    }));
    roundtrip(Frame::Ping(PingFrame {
        ack: true,
        opaque: *b"abcdefgh",
    }));
    roundtrip(Frame::GoAway(GoAwayFrame {
        last_stream_id: 5,
        error_code: 1,
        debug_data: Bytes::from_static(b"debug"),
    }));
    roundtrip(Frame::WindowUpdate(WindowUpdateFrame {
        stream_id: 0,
        increment: 1024,
    }));
    roundtrip(Frame::WindowUpdate(WindowUpdateFrame {
        stream_id: 5,
        increment: 1,
    }));
    roundtrip(Frame::Continuation(ContinuationFrame {
        stream_id: 13,
        end_headers: true,
        block: Bytes::from_static(b"fragment"),
    }));
}

#[test]
fn push_promise_and_unknown_roundtrip() {
    roundtrip(Frame::PushPromise(PushPromiseFrame {
        stream_id: 1,
        end_headers: true,
        promised_stream_id: 2,
        block: Bytes::from_static(b"\x82"),
        padding: Some(3),
    }));
    roundtrip(Frame::Unknown(UnknownFrame {
        frame_type: 0xf0,
        flags: 0xa5,
        stream_id: 17,
        payload: Bytes::from_static(b"extension"),
    }));
}

#[test]
fn frame_header_masks_reserved_bit() {
    let raw = [0, 0, 0, 0, 0, 0x80, 0, 0, 1];
    let header = FrameHeader::parse(&raw).expect("header");
    assert_eq!(header.length, 0);
    assert_eq!(header.frame_type, FrameType::Data);
    assert_eq!(header.stream_id, 1);

    let mut out = BytesMut::new();
    header.encode(&mut out).expect("encode");
    assert_eq!(out.freeze().as_ref(), &[0, 0, 0, 0, 0, 0, 0, 0, 1]);
}

#[test]
fn incomplete_input_is_reported() {
    assert_eq!(decode(&[], MAX_FRAME_SIZE), Err(H2Error::Incomplete));
    assert_eq!(
        decode(&[0, 0, 5, 0, 0, 0, 0, 0, 1], MAX_FRAME_SIZE),
        Err(H2Error::Incomplete)
    );
}

#[test]
fn frame_larger_than_local_limit_is_rejected() {
    let raw = [0, 0, 10, 0, 0, 0, 0, 0, 1];
    assert_eq!(
        decode(&raw, 9),
        Err(H2Error::FrameTooLarge { length: 10, max: 9 })
    );
}

#[test]
fn invalid_padding_is_rejected() {
    let raw = [0, 0, 3, 0, flag::PADDED, 0, 0, 0, 1, 5, 0, 0];
    assert_eq!(decode(&raw, MAX_FRAME_SIZE), Err(H2Error::InvalidPadding));

    let empty_padded = [0, 0, 1, 0, flag::PADDED, 0, 0, 0, 1, 0];
    let (frame, _) = decode(&empty_padded, MAX_FRAME_SIZE).expect("zero padding");
    match frame {
        Frame::Data(data) => {
            assert!(data.data.is_empty());
            assert_eq!(data.padding, Some(0));
            assert_eq!(data.flow_size(), 1);
        }
        other => panic!("unexpected frame: {other:?}"),
    }
}

#[test]
fn stream_id_rules_are_enforced() {
    let raw = [0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(decode(&raw, MAX_FRAME_SIZE), Err(H2Error::StreamIdZero));

    let settings_on_stream = [0, 0, 0, 4, 0, 0, 0, 0, 1];
    assert_eq!(
        decode(&settings_on_stream, MAX_FRAME_SIZE),
        Err(H2Error::InvalidStreamId { stream_id: 1 })
    );
}

#[test]
fn invalid_setting_value_is_rejected_on_decode() {
    let raw = [0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 2];
    assert_eq!(
        decode(&raw, MAX_FRAME_SIZE),
        Err(H2Error::InvalidSetting { id: 2, value: 2 })
    );
}

#[test]
fn settings_ack_with_payload_is_rejected() {
    let raw = [0, 0, 6, 4, flag::ACK, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1];
    assert_eq!(
        decode(&raw, MAX_FRAME_SIZE),
        Err(H2Error::SettingsAckWithPayload { length: 6 })
    );
}

#[test]
fn settings_length_must_be_multiple_of_six() {
    let raw = [0, 0, 5, 4, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5];
    assert_eq!(
        decode(&raw, MAX_FRAME_SIZE),
        Err(H2Error::InvalidSettingsLength { length: 5 })
    );
}

#[test]
fn self_dependency_is_rejected() {
    let frame = Frame::Priority(PriorityFrame {
        stream_id: 3,
        priority: Priority {
            dependency: 3,
            exclusive: false,
            weight: 1,
        },
    });
    let mut out = BytesMut::new();
    assert_eq!(
        encode(&frame, &mut out),
        Err(H2Error::SelfDependency { stream_id: 3 })
    );
}

#[test]
fn zero_window_update_is_rejected_on_encode() {
    let frame = Frame::WindowUpdate(WindowUpdateFrame {
        stream_id: 0,
        increment: 0,
    });
    let mut out = BytesMut::new();
    assert_eq!(
        encode(&frame, &mut out),
        Err(H2Error::InvalidWindowUpdate { increment: 0 })
    );
}

#[test]
fn invalid_weight_is_rejected() {
    let frame = Frame::Priority(PriorityFrame {
        stream_id: 1,
        priority: Priority {
            dependency: 0,
            exclusive: false,
            weight: 0,
        },
    });
    let mut out = BytesMut::new();
    assert_eq!(
        encode(&frame, &mut out),
        Err(H2Error::InvalidWeight { weight: 0 })
    );
}

#[test]
fn frame_header_length_is_nine() {
    assert_eq!(FRAME_HEADER_LEN, 9);
}
