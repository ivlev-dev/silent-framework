use silent_h3::{
    decode_varint, encode_varint, encoded_varint_len, Frame, FrameType, Http3Error, MAX_VARINT,
};

#[test]
fn varint_boundaries_roundtrip() {
    let values = [
        0u64,
        1,
        0x3f,
        0x40,
        0x3fff,
        0x4000,
        0x3fff_ffff,
        0x4000_0000,
        MAX_VARINT,
    ];
    for value in values {
        let mut encoded = Vec::new();
        encode_varint(value, &mut encoded).unwrap();
        assert_eq!(decode_varint(&encoded).unwrap(), (value, encoded.len()));
        assert_eq!(encoded_varint_len(value).unwrap(), encoded.len());
    }
    assert_eq!(
        encode_varint(MAX_VARINT + 1, &mut Vec::new()),
        Err(Http3Error::VarintOverflow)
    );
    assert_eq!(decode_varint(&[]), Err(Http3Error::Incomplete));
    assert_eq!(decode_varint(&[0x40]), Err(Http3Error::Incomplete));
    assert_eq!(
        decode_varint(&[0x80, 0x00, 0x00]),
        Err(Http3Error::Incomplete)
    );
    assert_eq!(
        decode_varint(&[0xc0, 0, 0, 0, 0, 0, 0]),
        Err(Http3Error::Incomplete)
    );
}

#[test]
fn frame_roundtrip_known_and_unknown() {
    let frames = [
        Frame::new(FrameType::Data, b"body".to_vec()),
        Frame::new(FrameType::Headers, vec![0x00, 0x80]),
        Frame::new(FrameType::Settings, vec![0x08, 0x01]),
        Frame::new(FrameType::GoAway, vec![0x07]),
        Frame::new(FrameType::MaxPushId, vec![0x03]),
        Frame::new(FrameType::Unknown(0x21), vec![0xaa, 0xbb]),
    ];
    for frame in &frames {
        let mut encoded = Vec::new();
        frame.encode(&mut encoded).unwrap();
        assert_eq!(frame.encoded_len().unwrap(), encoded.len());
        let (decoded, consumed) = Frame::decode(&encoded, 1024).unwrap();
        assert_eq!(decoded, *frame);
        assert_eq!(consumed, encoded.len());
    }
}

#[test]
fn frame_incomplete_and_limits() {
    assert_eq!(Frame::decode(&[], 1024), Err(Http3Error::Incomplete));
    assert_eq!(Frame::decode(&[0x00], 1024), Err(Http3Error::Incomplete));
    assert_eq!(
        Frame::decode(&[0x00, 0x03, 0x01], 1024),
        Err(Http3Error::Incomplete)
    );
    assert_eq!(
        Frame::decode(&[0x00, 0x05], 4),
        Err(Http3Error::FrameTooLarge {
            frame_type: 0,
            size: 5,
            limit: 4
        })
    );
}

#[test]
fn reserved_and_invalid_frame_types() {
    assert_eq!(
        Frame::decode(&[0x02, 0x00], 1024),
        Err(Http3Error::ReservedFrameType(0x02))
    );
    assert_eq!(
        FrameType::from_code(0x06),
        Err(Http3Error::ReservedFrameType(0x06))
    );
    assert_eq!(
        FrameType::from_code(0x08),
        Err(Http3Error::ReservedFrameType(0x08))
    );
    assert_eq!(
        FrameType::from_code(0x09),
        Err(Http3Error::ReservedFrameType(0x09))
    );

    let reserved = Frame::new(FrameType::Unknown(0x02), Vec::new());
    assert_eq!(
        reserved.encode(&mut Vec::new()),
        Err(Http3Error::ReservedFrameType(0x02))
    );
    assert_eq!(
        reserved.encoded_len(),
        Err(Http3Error::ReservedFrameType(0x02))
    );
}

#[test]
fn frame_type_codes_are_stable() {
    let pairs = [
        (FrameType::Data, 0x00),
        (FrameType::Headers, 0x01),
        (FrameType::CancelPush, 0x03),
        (FrameType::Settings, 0x04),
        (FrameType::PushPromise, 0x05),
        (FrameType::GoAway, 0x07),
        (FrameType::MaxPushId, 0x0d),
        (FrameType::DuplicatePush, 0x0e),
        (FrameType::Unknown(0x40), 0x40),
    ];
    for (frame_type, code) in pairs {
        assert_eq!(frame_type.code(), code);
        assert_eq!(FrameType::from_code(code).unwrap(), frame_type);
    }
}
