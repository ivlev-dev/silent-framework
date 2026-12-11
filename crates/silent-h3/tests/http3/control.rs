use silent_h3::{ControlEvent, ControlStream, Frame, FrameType, Http3Error, Limits, Settings};

use crate::common::frame_bytes;

fn settings() -> Settings {
    let mut settings = Settings::new();
    settings.set_h3_datagram(true).unwrap();
    settings.set_enable_connect_protocol(true).unwrap();
    settings
}

#[test]
fn control_roundtrip_settings_and_goaway() {
    let limits = Limits::default();
    let mut sender = ControlStream::new(limits);
    sender.send_settings(&settings()).unwrap();
    sender.send_goaway(7).unwrap();
    let bytes = sender.take_outbound();
    assert_eq!(sender.pending_outbound_len(), 0);

    let mut receiver = ControlStream::new(limits);
    let events = receiver.feed(&bytes).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(receiver.settings(), Some(&settings()));
    assert_eq!(receiver.goaway(), Some(7));
    assert!(matches!(events[0], ControlEvent::Settings(_)));
    assert_eq!(events[1], ControlEvent::GoAway(7));
}

#[test]
fn control_requires_settings_first() {
    let limits = Limits::default();
    let mut receiver = ControlStream::new(limits);
    let goaway = frame_bytes(&Frame::new(FrameType::GoAway, vec![0x01]));
    assert_eq!(receiver.feed(&goaway), Err(Http3Error::MissingSettings));

    let unknown = frame_bytes(&Frame::new(FrameType::Unknown(0x40), Vec::new()));
    assert_eq!(receiver.feed(&unknown), Err(Http3Error::MissingSettings));
}

#[test]
fn control_rejects_duplicate_settings_and_frames() {
    let limits = Limits::default();
    let settings_frame = frame_bytes(&settings().frame().unwrap());

    let mut duplicate = Vec::new();
    duplicate.extend_from_slice(&settings_frame);
    duplicate.extend_from_slice(&settings_frame);
    let mut receiver = ControlStream::new(limits);
    assert_eq!(
        receiver.feed(&duplicate),
        Err(Http3Error::DuplicateSettings)
    );

    let mut data = Vec::new();
    data.extend_from_slice(&settings_frame);
    data.extend_from_slice(&frame_bytes(&Frame::new(FrameType::Data, Vec::new())));
    let mut receiver = ControlStream::new(limits);
    assert_eq!(
        receiver.feed(&data),
        Err(Http3Error::FrameUnexpected {
            frame_type: 0x00,
            stream_id: None
        })
    );
}

#[test]
fn control_goaway_must_not_increase() {
    let limits = Limits::default();
    let settings_frame = frame_bytes(&settings().frame().unwrap());
    let mut receiver = ControlStream::new(limits);
    receiver.feed(&settings_frame).unwrap();
    receiver
        .feed(&frame_bytes(&Frame::new(FrameType::GoAway, vec![0x03])))
        .unwrap();
    assert_eq!(receiver.goaway(), Some(3));
    receiver
        .feed(&frame_bytes(&Frame::new(FrameType::GoAway, vec![0x02])))
        .unwrap();
    assert_eq!(receiver.goaway(), Some(2));
    assert_eq!(
        receiver.feed(&frame_bytes(&Frame::new(FrameType::GoAway, vec![0x04]))),
        Err(Http3Error::GoAwayIncreases { previous: 2, id: 4 })
    );
}

#[test]
fn control_invalid_payloads_and_limits() {
    let limits = Limits::default();
    let settings_frame = frame_bytes(&settings().frame().unwrap());
    let mut receiver = ControlStream::new(limits);
    receiver.feed(&settings_frame).unwrap();
    assert_eq!(
        receiver.feed(&frame_bytes(&Frame::new(
            FrameType::GoAway,
            vec![0x01, 0x02]
        ))),
        Err(Http3Error::InvalidFramePayload {
            frame_type: FrameType::GoAway.code()
        })
    );

    let tiny = Limits {
        max_control_buffer: 4,
        ..Limits::default()
    };
    let mut receiver = ControlStream::new(tiny);
    assert_eq!(
        receiver.feed(&[0x04, 0x00, 0x00, 0x00, 0x00]),
        Err(Http3Error::ControlBufferTooLarge { limit: 4 })
    );
}

#[test]
fn control_push_frames_are_rejected_when_disabled() {
    let limits = Limits::default();
    let settings_frame = frame_bytes(&settings().frame().unwrap());
    let mut receiver = ControlStream::new(limits);
    receiver.feed(&settings_frame).unwrap();
    assert_eq!(
        receiver.feed(&frame_bytes(&Frame::new(FrameType::MaxPushId, vec![0x01]))),
        Err(Http3Error::PushNotAllowed)
    );
    assert_eq!(
        receiver.feed(&frame_bytes(&Frame::new(FrameType::CancelPush, vec![0x01]))),
        Err(Http3Error::PushNotAllowed)
    );
}

#[test]
fn control_push_frames_with_push_enabled() {
    let limits = Limits::default();
    let mut receiver = ControlStream::new(limits).with_push_enabled(true);
    receiver
        .feed(&frame_bytes(&settings().frame().unwrap()))
        .unwrap();
    let events = receiver
        .feed(&frame_bytes(&Frame::new(FrameType::MaxPushId, vec![0x05])))
        .unwrap();
    assert_eq!(events, vec![ControlEvent::MaxPushId(5)]);
    assert_eq!(receiver.max_push_id(), Some(5));
    assert_eq!(
        receiver.feed(&frame_bytes(&Frame::new(FrameType::MaxPushId, vec![0x04]))),
        Err(Http3Error::MaxPushIdDecreases { previous: 5, id: 4 })
    );

    let cancel = frame_bytes(&Frame::new(FrameType::CancelPush, vec![0x01]));
    assert_eq!(
        receiver.feed(&cancel).unwrap(),
        vec![ControlEvent::CancelPush(1)]
    );
    assert_eq!(
        receiver.feed(&cancel),
        Err(Http3Error::DuplicateCancelPush(1))
    );
    assert!(receiver.cancelled_push_ids().contains(&1));
}

#[test]
fn control_unknown_frames_are_ignored_and_partial_feed_works() {
    let limits = Limits::default();
    let mut sender = ControlStream::new(limits);
    sender.send_settings(&settings()).unwrap();
    sender.send_goaway(9).unwrap();
    let mut bytes = sender.take_outbound();
    bytes.extend_from_slice(&frame_bytes(&Frame::new(
        FrameType::Unknown(0x42),
        vec![0x01],
    )));

    let mut receiver = ControlStream::new(limits);
    let mut events = Vec::new();
    for byte in &bytes {
        events.extend(receiver.feed(&[*byte]).unwrap());
    }
    assert_eq!(events.len(), 3);
    assert_eq!(events[2], ControlEvent::Ignored { frame_type: 0x42 });
    assert_eq!(receiver.goaway(), Some(9));
}

#[test]
fn control_local_order_is_validated() {
    let limits = Limits::default();
    let mut sender = ControlStream::new(limits);
    assert_eq!(sender.send_goaway(0), Err(Http3Error::MissingSettings));
    sender.send_settings(&settings()).unwrap();
    assert_eq!(
        sender.send_settings(&settings()),
        Err(Http3Error::DuplicateSettings)
    );
    sender.send_goaway(3).unwrap();
    assert_eq!(
        sender.send_goaway(4),
        Err(Http3Error::GoAwayIncreases { previous: 3, id: 4 })
    );
    sender.send_max_push_id(1).unwrap();
    sender.send_cancel_push(2).unwrap();
    assert_eq!(
        sender.send_cancel_push(2),
        Err(Http3Error::DuplicateCancelPush(2))
    );
}
