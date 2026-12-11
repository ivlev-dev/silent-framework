use silent_h3::{
    Decoder, Encoder, Frame, FrameType, Http3Error, Limits, RequestEvent, RequestStream,
};

use crate::common::{frame_bytes, request_fields, trailer_fields};

fn encode_section(encoder: &mut Encoder, stream_id: u64, fields: &[silent_h3::Field]) -> Vec<u8> {
    frame_bytes(&Frame::new(
        FrameType::Headers,
        encoder.encode_field_section(stream_id, fields).unwrap(),
    ))
}

#[test]
fn request_headers_data_trailers_roundtrip() {
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096, 10);
    let fields = request_fields();
    let trailers = trailer_fields();

    let mut bytes = encode_section(&mut encoder, 0, &fields);
    bytes.extend_from_slice(&frame_bytes(&Frame::new(FrameType::Data, b"hello")));
    bytes.extend_from_slice(&frame_bytes(&Frame::new(FrameType::Data, b" world")));
    bytes.extend_from_slice(&encode_section(&mut encoder, 0, &trailers));

    let mut stream = RequestStream::new(0, Limits::default());
    let events = stream.feed(&bytes, &mut decoder).unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0], RequestEvent::Headers(fields.clone()));
    assert_eq!(events[1], RequestEvent::Data(b"hello".to_vec()));
    assert_eq!(events[2], RequestEvent::Data(b" world".to_vec()));
    assert_eq!(events[3], RequestEvent::Trailers(trailers.clone()));
    assert_eq!(stream.headers(), Some(fields.as_slice()));
    assert_eq!(stream.trailers(), Some(trailers.as_slice()));
    assert_eq!(stream.body(), b"hello world");
    stream.end_stream().unwrap();
    assert!(stream.is_finished());
}

#[test]
fn request_partial_feed_one_byte() {
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096, 10);
    let fields = request_fields();
    let mut bytes = encode_section(&mut encoder, 4, &fields);
    bytes.extend_from_slice(&frame_bytes(&Frame::new(FrameType::Data, b"payload")));

    let mut stream = RequestStream::new(4, Limits::default());
    let mut events = Vec::new();
    for byte in &bytes {
        events.extend(stream.feed(&[*byte], &mut decoder).unwrap());
    }
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], RequestEvent::Headers(fields));
    assert_eq!(stream.body(), b"payload");
    stream.end_stream().unwrap();
}

#[test]
fn request_ordering_errors() {
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096, 10);
    let fields = request_fields();
    let trailers = trailer_fields();
    let headers = encode_section(&mut encoder, 0, &fields);
    let trailer_frame = encode_section(&mut encoder, 0, &trailers);

    let mut stream = RequestStream::new(0, Limits::default());
    assert_eq!(
        stream.feed(
            &frame_bytes(&Frame::new(FrameType::Data, b"x")),
            &mut decoder
        ),
        Err(Http3Error::MissingHeaders)
    );

    let mut stream = RequestStream::new(0, Limits::default());
    stream.feed(&headers, &mut decoder).unwrap();
    stream.feed(&trailer_frame, &mut decoder).unwrap();
    assert_eq!(
        stream.feed(
            &frame_bytes(&Frame::new(FrameType::Data, b"x")),
            &mut decoder
        ),
        Err(Http3Error::DataAfterTrailers)
    );

    let mut stream = RequestStream::new(0, Limits::default());
    stream.feed(&headers, &mut decoder).unwrap();
    stream.feed(&trailer_frame, &mut decoder).unwrap();
    assert_eq!(
        stream.feed(&trailer_frame, &mut decoder),
        Err(Http3Error::HeadersAfterTrailers)
    );

    let mut stream = RequestStream::new(0, Limits::default());
    stream.feed(&headers, &mut decoder).unwrap();
    assert_eq!(
        stream.feed(
            &frame_bytes(&Frame::new(FrameType::Settings, Vec::new())),
            &mut decoder
        ),
        Err(Http3Error::FrameUnexpected {
            frame_type: FrameType::Settings.code(),
            stream_id: Some(0)
        })
    );

    let mut stream = RequestStream::new(0, Limits::default());
    assert_eq!(
        stream.feed(
            &frame_bytes(&Frame::new(FrameType::PushPromise, vec![0x01])),
            &mut decoder
        ),
        Err(Http3Error::PushFrameUnexpected)
    );
}

#[test]
fn request_limits_and_end_stream() {
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096, 10);
    let headers = encode_section(&mut encoder, 0, &request_fields());

    let limits = Limits {
        max_request_body: 4,
        ..Limits::default()
    };
    let mut stream = RequestStream::new(0, limits);
    stream.feed(&headers, &mut decoder).unwrap();
    assert_eq!(
        stream.feed(
            &frame_bytes(&Frame::new(FrameType::Data, b"12345")),
            &mut decoder
        ),
        Err(Http3Error::BodyTooLarge { limit: 4 })
    );

    let limits = Limits {
        max_header_block: 3,
        ..Limits::default()
    };
    let mut stream = RequestStream::new(0, limits);
    assert_eq!(
        stream.feed(
            &frame_bytes(&Frame::new(
                FrameType::Headers,
                vec![0x00, 0x00, 0x00, 0x00]
            )),
            &mut decoder
        ),
        Err(Http3Error::HeaderBlockTooLarge { size: 4, limit: 3 })
    );

    let mut stream = RequestStream::new(0, Limits::default());
    stream.feed(&[], &mut decoder).unwrap();
    assert_eq!(stream.end_stream(), Err(Http3Error::MissingHeaders));

    let mut stream = RequestStream::new(0, Limits::default());
    stream.feed(&headers[..1], &mut decoder).unwrap();
    assert_eq!(stream.end_stream(), Err(Http3Error::Incomplete));

    let mut stream = RequestStream::new(0, Limits::default());
    stream.feed(&headers, &mut decoder).unwrap();
    stream.end_stream().unwrap();
    assert_eq!(
        stream.feed(
            &frame_bytes(&Frame::new(FrameType::Data, b"x")),
            &mut decoder
        ),
        Err(Http3Error::StreamFinished)
    );
}

#[test]
fn request_unknown_frames_are_ignored() {
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096, 10);
    let headers = encode_section(&mut encoder, 0, &request_fields());
    let mut stream = RequestStream::new(0, Limits::default());
    stream.feed(&headers, &mut decoder).unwrap();
    let events = stream
        .feed(
            &frame_bytes(&Frame::new(FrameType::Unknown(0x55), vec![0x01])),
            &mut decoder,
        )
        .unwrap();
    assert_eq!(events, vec![RequestEvent::Ignored { frame_type: 0x55 }]);
}

#[test]
fn request_outgoing_frames() {
    let mut encoder = Encoder::new(4096);
    let mut stream = RequestStream::new(0, Limits::default());
    assert_eq!(stream.send_data(b"x"), Err(Http3Error::MissingHeaders));
    assert_eq!(
        stream.send_trailers(&mut encoder, &trailer_fields()),
        Err(Http3Error::MissingHeaders)
    );
    stream
        .send_headers(&mut encoder, &request_fields())
        .unwrap();
    assert_eq!(
        stream.send_headers(&mut encoder, &request_fields()),
        Err(Http3Error::DuplicateHeaders)
    );
    stream.send_data(b"body").unwrap();
    stream
        .send_trailers(&mut encoder, &trailer_fields())
        .unwrap();
    assert_eq!(
        stream.send_data(b"late"),
        Err(Http3Error::DataAfterTrailers)
    );

    let bytes = stream.take_outbound();
    let mut offset = 0usize;
    let (data, consumed) = Frame::decode(&bytes[offset..], 1 << 20).unwrap();
    assert_eq!(data.frame_type, FrameType::Headers);
    offset += consumed;
    let (data, consumed) = Frame::decode(&bytes[offset..], 1 << 20).unwrap();
    assert_eq!(data.frame_type, FrameType::Data);
    assert_eq!(data.payload, b"body");
    offset += consumed;
    let (data, consumed) = Frame::decode(&bytes[offset..], 1 << 20).unwrap();
    assert_eq!(data.frame_type, FrameType::Headers);
    offset += consumed;
    assert_eq!(offset, bytes.len());
}
