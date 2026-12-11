use silent_h3::{Connection, ControlStream, Decoder, Frame, Limits, RequestStream, Settings};

use crate::common::Rng;

#[test]
fn fuzz_like_random_frames_and_settings_do_not_panic() {
    let mut rng = Rng::new(0x9e37_79b9_7f4a_7c15);
    for _ in 0..4000 {
        let length = rng.below(96);
        let data: Vec<u8> = (0..length).map(|_| rng.byte()).collect();

        if let Ok((frame, consumed)) = Frame::decode(&data, 512) {
            assert!(consumed <= data.len());
            let mut encoded = Vec::new();
            if frame.encode(&mut encoded).is_ok() {
                let (decoded, again) = Frame::decode(&encoded, 512).unwrap();
                assert_eq!(decoded, frame);
                assert_eq!(again, encoded.len());
            }
        }

        if let Ok(settings) = Settings::decode(&data) {
            let mut encoded = Vec::new();
            settings.encode(&mut encoded).unwrap();
            assert_eq!(Settings::decode(&encoded).unwrap(), settings);
        }

        let mut control = ControlStream::new(Limits::default());
        let _ = control.feed(&data);

        let mut decoder = Decoder::new(4096, 16);
        let mut request = RequestStream::new(0, Limits::default());
        let _ = request.feed(&data, &mut decoder);
    }
}

#[test]
fn fuzz_like_chunked_streams_do_not_panic() {
    let mut rng = Rng::new(0x1234_5678_9abc_def0);
    for _ in 0..1000 {
        let length = rng.below(128);
        let data: Vec<u8> = (0..length).map(|_| rng.byte()).collect();
        let mut connection = Connection::new(Limits::default());
        let stream_id = rng.next() % 32;
        let mut offset = 0usize;
        while offset < data.len() {
            let chunk = 1 + rng.below(8);
            let end = (offset + chunk).min(data.len());
            let end_stream = end == data.len() && rng.next().is_multiple_of(2);
            let _ = connection.feed_stream(stream_id, &data[offset..end], end_stream);
            offset = end;
        }
    }
}
