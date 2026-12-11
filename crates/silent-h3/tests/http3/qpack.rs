use silent_h3::{
    Decoder, Encoder, Error, Field, Frame, FrameType, Http3Error, Limits, QpackStreams,
    RequestEvent, RequestStream,
};

use crate::common::{frame_bytes, request_fields, response_fields};

#[test]
fn qpack_streams_roundtrip_and_acknowledgement() {
    let limits = Limits::default();
    let mut qpack = QpackStreams::new(limits);
    qpack.set_capacity(1024).unwrap();
    let index = qpack
        .encoder_mut()
        .insert_literal(b"x-custom".to_vec(), b"value".to_vec())
        .unwrap();
    assert_eq!(index, 0);
    let encoder_bytes = qpack.take_encoder_stream();
    assert_eq!(qpack.feed_encoder_stream(&encoder_bytes).unwrap(), 2);
    assert_eq!(qpack.decoder().dynamic_table().insert_count(), 1);

    let fields = vec![
        Field::new("x-custom", "value"),
        Field::new(":method", "GET"),
    ];
    let frame = qpack.encode_headers_frame(0, &fields).unwrap();
    let section = qpack.decode_headers_frame(0, &frame).unwrap();
    assert_eq!(section.fields, fields);
    assert!(section.required_insert_count > 0);
    assert_eq!(qpack.outstanding_sections(), 1);

    let acknowledgements = qpack.take_decoder_stream();
    assert_eq!(qpack.feed_decoder_stream(&acknowledgements).unwrap(), 1);
    assert_eq!(qpack.outstanding_sections(), 0);
    assert!(qpack.encoder().known_received_count() >= section.required_insert_count);
}

#[test]
fn qpack_streams_multiple_sections() {
    let mut qpack = QpackStreams::new(Limits::default());
    qpack.set_capacity(2048).unwrap();
    qpack
        .encoder_mut()
        .insert_literal(b"a".to_vec(), b"1".to_vec())
        .unwrap();
    qpack
        .encoder_mut()
        .insert_literal(b"b".to_vec(), b"2".to_vec())
        .unwrap();
    let encoder_bytes = qpack.take_encoder_stream();
    qpack.feed_encoder_stream(&encoder_bytes).unwrap();

    let first = vec![Field::new("a", "1"), Field::new(":method", "GET")];
    let second = vec![Field::new("b", "2"), Field::new(":status", "200")];
    let first_frame = qpack.encode_headers_frame(0, &first).unwrap();
    let second_frame = qpack.encode_headers_frame(4, &second).unwrap();
    assert_eq!(
        qpack.decode_headers_frame(0, &first_frame).unwrap().fields,
        first
    );
    assert_eq!(
        qpack.decode_headers_frame(4, &second_frame).unwrap().fields,
        second
    );
    assert_eq!(qpack.outstanding_sections(), 2);
    let acks = qpack.take_decoder_stream();
    assert_eq!(qpack.feed_decoder_stream(&acks).unwrap(), 2);
    assert_eq!(qpack.outstanding_sections(), 0);
}

#[test]
fn qpack_blocked_stream_unblocks_after_encoder_stream() {
    let mut qpack = QpackStreams::new(Limits::default());
    qpack.set_capacity(512).unwrap();
    qpack
        .encoder_mut()
        .insert_literal(b"a".to_vec(), b"1".to_vec())
        .unwrap();
    let frame = qpack
        .encode_headers_frame(8, &[Field::new("a", "1")])
        .unwrap();
    let encoder_bytes = qpack.take_encoder_stream();

    assert_eq!(
        qpack.decode_headers_frame(8, &frame),
        Err(Http3Error::Qpack(Error::Blocked {
            required: 1,
            available: 0
        }))
    );
    assert_eq!(qpack.blocked_streams(), 1);

    qpack.feed_encoder_stream(&encoder_bytes).unwrap();
    let section = qpack.decode_headers_frame(8, &frame).unwrap();
    assert_eq!(section.fields, vec![Field::new("a", "1")]);
    assert_eq!(qpack.blocked_streams(), 0);
}

#[test]
fn request_stream_retries_blocked_headers() {
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096, 10);
    encoder.set_capacity(512).unwrap();
    encoder
        .insert_literal(b"x-blocked".to_vec(), b"value".to_vec())
        .unwrap();
    let block = encoder
        .encode_field_section(0, &[Field::new("x-blocked", "value")])
        .unwrap();
    let headers = frame_bytes(&Frame::new(FrameType::Headers, block));
    let encoder_bytes = encoder.take_encoder_stream();

    let mut stream = RequestStream::new(0, Limits::default());
    assert_eq!(
        stream.feed(&headers, &mut decoder),
        Err(Http3Error::Qpack(Error::Blocked {
            required: 1,
            available: 0
        }))
    );
    assert_eq!(decoder.blocked_streams(), 1);

    decoder.feed_encoder_stream(&encoder_bytes).unwrap();
    let events = stream.feed(&[], &mut decoder).unwrap();
    assert_eq!(
        events,
        vec![RequestEvent::Headers(vec![Field::new(
            "x-blocked",
            "value"
        )])]
    );
    assert_eq!(decoder.blocked_streams(), 0);
    stream.end_stream().unwrap();
}

#[test]
fn decode_headers_frame_rejects_wrong_type_and_large_block() {
    let mut qpack = QpackStreams::new(Limits::default());
    assert_eq!(
        qpack.decode_headers_frame(0, &Frame::new(FrameType::Data, Vec::new())),
        Err(Http3Error::FrameUnexpected {
            frame_type: FrameType::Data.code(),
            stream_id: Some(0)
        })
    );

    let limits = Limits {
        max_header_block: 2,
        ..Limits::default()
    };
    let mut qpack = QpackStreams::new(limits);
    let block = qpack.encode_field_section(0, &response_fields()).unwrap();
    let size = block.len();
    assert!(size > 2);
    assert_eq!(
        qpack.decode_headers_frame(0, &Frame::new(FrameType::Headers, block)),
        Err(Http3Error::HeaderBlockTooLarge { size, limit: 2 })
    );
}

#[test]
fn qpack_field_section_helpers() {
    let mut qpack = QpackStreams::new(Limits::default());
    let encoded = qpack.encode_field_section(0, &request_fields()).unwrap();
    let section = qpack.decode_field_section(0, &encoded).unwrap();
    assert_eq!(section.fields, request_fields());
    assert_eq!(qpack.pending_encoder_stream_len(), 0);
    assert_eq!(qpack.pending_decoder_stream_len(), 0);
    assert_eq!(qpack.limits(), Limits::default());
}
