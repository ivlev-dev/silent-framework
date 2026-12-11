use silent_h3::{
    Connection, ControlStream, Encoder, Frame, FrameType, Http3Error, Http3Event, Limits, Settings,
    UniStreamType,
};

use crate::common::{frame_bytes, request_fields, trailer_fields};

fn settings_bytes() -> Vec<u8> {
    let mut settings = Settings::new();
    settings.set_h3_datagram(true).unwrap();
    let mut sender = ControlStream::new(Limits::default());
    sender.send_settings(&settings).unwrap();
    sender.send_goaway(3).unwrap();
    sender.take_outbound()
}

#[test]
fn connection_control_stream_yields_events() {
    let mut connection = Connection::new(Limits::default());
    let mut bytes = vec![UniStreamType::Control.code() as u8];
    bytes.extend_from_slice(&settings_bytes());
    let events = connection.feed_uni_stream(2, &bytes, false).unwrap();
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], Http3Event::Settings(_)));
    assert_eq!(events[1], Http3Event::GoAway(3));
    assert_eq!(connection.control().unwrap().goaway(), Some(3));
    assert_eq!(connection.stream_count(), 1);
}

#[test]
fn connection_control_partial_type_and_critical_close() {
    let mut connection = Connection::new(Limits::default());
    let bytes = settings_bytes();
    let events = connection.feed_uni_stream(2, &[0x00], false).unwrap();
    assert!(events.is_empty());
    let mut events = Vec::new();
    for byte in &bytes {
        events.extend(connection.feed_uni_stream(2, &[*byte], false).unwrap());
    }
    assert_eq!(events.len(), 2);
    assert_eq!(
        connection.feed_uni_stream(2, &[], true),
        Err(Http3Error::ClosedCriticalStream)
    );
}

#[test]
fn connection_qpack_encoder_and_decoder_streams() {
    let mut connection = Connection::new(Limits::default());
    let mut encoder = Encoder::new(4096);
    encoder.set_capacity(512).unwrap();
    encoder
        .insert_literal(b"a".to_vec(), b"1".to_vec())
        .unwrap();
    let mut encoder_stream = vec![UniStreamType::QpackEncoder.code() as u8];
    encoder_stream.extend_from_slice(&encoder.take_encoder_stream());
    connection
        .feed_uni_stream(2, &encoder_stream, false)
        .unwrap();
    assert_eq!(
        connection.qpack().decoder().dynamic_table().insert_count(),
        1
    );

    let decoder_stream = vec![UniStreamType::QpackDecoder.code() as u8, 0x40];
    let events = connection
        .feed_uni_stream(6, &decoder_stream, false)
        .unwrap();
    assert!(events.is_empty());
    assert_eq!(
        connection.feed_uni_stream(6, &[], true),
        Err(Http3Error::ClosedCriticalStream)
    );
}

#[test]
fn connection_unknown_and_push_uni_streams() {
    let mut connection = Connection::new(Limits::default());
    let events = connection
        .feed_uni_stream(2, &[0x05, 0x01, 0x02], false)
        .unwrap();
    assert!(events.is_empty());
    let events = connection.feed_uni_stream(2, &[0x03], false).unwrap();
    assert!(events.is_empty());

    let mut connection = Connection::new(Limits::default());
    assert_eq!(
        connection.feed_uni_stream(2, &[UniStreamType::Push.code() as u8], false),
        Err(Http3Error::PushStreamNotAllowed)
    );
    assert!(connection
        .feed_uni_stream(2, &[0x01], false)
        .unwrap()
        .is_empty());
}

#[test]
fn connection_rejects_duplicate_control_stream() {
    let mut connection = Connection::new(Limits::default());
    let mut first = vec![UniStreamType::Control.code() as u8];
    first.extend_from_slice(&settings_bytes());
    connection.feed_uni_stream(2, &first, false).unwrap();
    let second = vec![UniStreamType::Control.code() as u8];
    assert_eq!(
        connection.feed_uni_stream(6, &second, false),
        Err(Http3Error::DuplicateControlStream)
    );
}

#[test]
fn connection_routes_request_streams() {
    let mut connection = Connection::new(Limits::default());
    let mut encoder = Encoder::new(4096);
    let fields = request_fields();
    let trailers = trailer_fields();
    let headers = frame_bytes(&Frame::new(
        FrameType::Headers,
        encoder.encode_field_section(0, &fields).unwrap(),
    ));
    let mut events = connection.feed_stream(0, &headers, false).unwrap();
    assert_eq!(
        events,
        vec![Http3Event::Headers {
            stream_id: 0,
            fields: fields.clone()
        }]
    );

    events = connection
        .feed_stream(0, &frame_bytes(&Frame::new(FrameType::Data, b"abc")), false)
        .unwrap();
    assert_eq!(
        events,
        vec![Http3Event::Data {
            stream_id: 0,
            data: b"abc".to_vec()
        }]
    );

    let trailer_frame = frame_bytes(&Frame::new(
        FrameType::Headers,
        encoder.encode_field_section(0, &trailers).unwrap(),
    ));
    events = connection.feed_stream(0, &trailer_frame, true).unwrap();
    assert_eq!(
        events,
        vec![
            Http3Event::Trailers {
                stream_id: 0,
                fields: trailers
            },
            Http3Event::StreamEnded { stream_id: 0 }
        ]
    );
    assert_eq!(connection.request(0).unwrap().body(), b"abc");
    assert!(connection.request(0).unwrap().is_finished());
}

#[test]
fn connection_request_blocked_with_qpack_streams() {
    let mut connection = Connection::new(Limits::default());
    let mut encoder = Encoder::new(4096);
    encoder.set_capacity(512).unwrap();
    encoder
        .insert_literal(b"x".to_vec(), b"y".to_vec())
        .unwrap();
    let block = encoder
        .encode_field_section(0, &[silent_h3::Field::new("x", "y")])
        .unwrap();
    let headers = frame_bytes(&Frame::new(FrameType::Headers, block));
    assert_eq!(
        connection.feed_stream(0, &headers, false),
        Err(Http3Error::Qpack(silent_h3::Error::Blocked {
            required: 1,
            available: 0
        }))
    );

    let mut qpack_bytes = vec![UniStreamType::QpackEncoder.code() as u8];
    qpack_bytes.extend_from_slice(&encoder.take_encoder_stream());
    connection.feed_uni_stream(2, &qpack_bytes, false).unwrap();
    let events = connection.feed_stream(0, &[], false).unwrap();
    assert_eq!(
        events,
        vec![Http3Event::Headers {
            stream_id: 0,
            fields: vec![silent_h3::Field::new("x", "y")]
        }]
    );
}

#[test]
fn connection_enforces_stream_limit() {
    let limits = Limits {
        max_streams: 1,
        ..Limits::default()
    };
    let mut connection = Connection::new(limits);
    let mut control = vec![UniStreamType::Control.code() as u8];
    control.extend_from_slice(&settings_bytes());
    connection.feed_uni_stream(2, &control, false).unwrap();
    assert_eq!(
        connection.feed_stream(0, &[], false),
        Err(Http3Error::TooManyStreams { limit: 1 })
    );
}

#[test]
fn connection_stream_type_boundaries() {
    let mut connection = Connection::new(Limits::default());
    let control = vec![UniStreamType::Control.code() as u8];
    assert!(connection
        .feed_stream(3, &control, false)
        .unwrap()
        .is_empty());
    let mut encoder = Encoder::new(4096);
    let headers = frame_bytes(&Frame::new(
        FrameType::Headers,
        encoder.encode_field_section(0, &request_fields()).unwrap(),
    ));
    assert!(connection.feed_stream(4, &headers, false).is_ok());
}
