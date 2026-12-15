use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use silent_h3::Limits as H3Limits;
use silent_h3::{ControlStream, Decoder, Encoder, Field, Frame, FrameType, Settings};
use silent_http::Limits;
use silent_httpd::{
    Http3Session, OutboundFrame, ServerStreams, WebTransportConfig, WebTransportEcho,
    WebTransportLimits, WebTransportService,
};
use silent_webtransport::{
    encode_capsule, encode_datagram, encode_stream_preamble, Capsule, CapsuleDecoder,
    ControlCapsule, SessionId, StreamKind, WT_CLOSE_SESSION, WT_FLOW_CONTROL_ERROR,
    WT_SESSION_GONE,
};

#[derive(Default)]
struct Recorder {
    streams: Mutex<Vec<(u64, Vec<u8>)>>,
    datagrams: Mutex<Vec<Vec<u8>>>,
    controls: Mutex<Vec<String>>,
    closed: AtomicUsize,
}

impl WebTransportService for Recorder {
    fn on_stream(&self, _session: SessionId, stream_id: u64, data: &[u8]) -> Option<Vec<u8>> {
        self.streams
            .lock()
            .expect("lock")
            .push((stream_id, data.to_vec()));
        Some(data.to_vec())
    }

    fn on_datagram(&self, _session: SessionId, data: &[u8]) -> Option<Vec<u8>> {
        self.datagrams.lock().expect("lock").push(data.to_vec());
        Some(data.to_vec())
    }

    fn on_close(&self, _session: SessionId) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }

    fn on_control(&self, _session: SessionId, capsule: &ControlCapsule) {
        self.controls
            .lock()
            .expect("lock")
            .push(format!("{capsule:?}"));
    }
}

fn session_with(handler: Arc<dyn WebTransportService>, config: WebTransportConfig) -> Http3Session {
    let mut session = Http3Session::webtransport(Limits::default(), handler, config);
    session
        .start(ServerStreams {
            control: 3,
            qpack_encoder: 7,
            qpack_decoder: 11,
        })
        .expect("start");
    while session.poll_outbound().is_some() {}
    session
}

fn drain(session: &mut Http3Session) -> Vec<OutboundFrame> {
    std::iter::from_fn(|| session.poll_outbound()).collect()
}

fn connect_fields(origin: &str) -> Vec<Field> {
    vec![
        Field::new(":method", "CONNECT"),
        Field::new(":protocol", "webtransport-h3"),
        Field::new(":scheme", "https"),
        Field::new(":authority", "example.com"),
        Field::new(":path", "/chat"),
        Field::new("origin", origin),
        Field::new("wt-available-protocols", "\"chat\", \"chat-v2\""),
    ]
}

fn headers_frame(iterator: &mut Encoder, stream_id: u64, fields: &[Field]) -> Vec<u8> {
    let block = iterator
        .encode_field_section(stream_id, fields)
        .expect("encode");
    let mut bytes = Vec::new();
    Frame::new(FrameType::Headers, block)
        .encode(&mut bytes)
        .expect("frame");
    bytes
}

fn open_session(session: &mut Http3Session, origin: &str) -> (u16, Option<String>, bool) {
    open_session_with(session, origin, false)
}

fn open_session_with(
    session: &mut Http3Session,
    origin: &str,
    early: bool,
) -> (u16, Option<String>, bool) {
    let mut encoder = Encoder::new(0);
    let bytes = headers_frame(&mut encoder, 0, &connect_fields(origin));
    let requests = session
        .feed_stream_with(0, &bytes, false, early)
        .expect("connect");
    assert!(requests.is_empty());
    let frames = drain(session);
    let response = frames
        .iter()
        .rfind(|frame| frame.stream_id == 0)
        .expect("response");
    let fin = response.fin;
    let mut offset = 0usize;
    let mut decoder = Decoder::new(0, 0);
    let mut status = None;
    let mut protocol = None;
    while offset < response.data.len() {
        let (frame, consumed) = Frame::decode(&response.data[offset..], 1 << 20).expect("decode");
        offset += consumed;
        if frame.frame_type == FrameType::Headers {
            let section = decoder
                .decode_field_section(0, &frame.payload)
                .expect("fields");
            for field in section.fields {
                match field.name.as_slice() {
                    b":status" => {
                        status = Some(
                            String::from_utf8(field.value)
                                .expect("status")
                                .parse()
                                .expect("code"),
                        );
                    }
                    b"wt-protocol" => {
                        protocol = Some(String::from_utf8(field.value).expect("protocol"));
                    }
                    _ => {}
                }
            }
        }
    }
    (status.expect("status"), protocol, fin)
}

fn data_bytes(kind: StreamKind, session: SessionId, payload: &[u8]) -> Vec<u8> {
    let mut wire = Vec::new();
    encode_stream_preamble(kind, session, &mut wire).expect("preamble");
    wire.extend_from_slice(payload);
    wire
}

fn feed_peer_settings(
    session: &mut Http3Session,
    max_data: u64,
    streams_bidi: u64,
    streams_uni: u64,
) {
    let mut settings = Settings::new();
    settings.set_qpack_max_table_capacity(0).expect("qpack");
    settings.set_qpack_blocked_streams(0).expect("blocked");
    settings.set_h3_datagram(true).expect("datagram");
    settings.set_enable_connect_protocol(true).expect("connect");
    settings.set_wt_enabled(true).expect("wt");
    settings
        .set_wt_initial_max_data(max_data)
        .expect("max data");
    settings
        .set_wt_initial_max_streams_bidi(streams_bidi)
        .expect("bidi");
    settings
        .set_wt_initial_max_streams_uni(streams_uni)
        .expect("uni");
    let mut control = ControlStream::new(H3Limits::default());
    control.send_settings(&settings).expect("send settings");
    let mut wire = vec![0x00_u8];
    wire.extend_from_slice(&control.take_outbound());
    session.feed_stream(2, &wire, false).expect("settings feed");
}

fn flow_config(max_data: u64, bidi: u64, uni: u64) -> WebTransportConfig {
    WebTransportConfig::any_origin().limits(WebTransportLimits {
        initial_max_data: max_data,
        initial_max_streams_bidi: bidi,
        initial_max_streams_uni: uni,
        ..WebTransportLimits::default()
    })
}

fn capsule_bytes(capsule: &ControlCapsule) -> Vec<u8> {
    let mut bytes = Vec::new();
    encode_capsule(&capsule.to_capsule(), &mut bytes).expect("capsule");
    bytes
}

fn parse_control(frame: &OutboundFrame) -> ControlCapsule {
    let (decoded, consumed) = Frame::decode(&frame.data, 1 << 20).expect("frame");
    assert_eq!(consumed, frame.data.len());
    assert_eq!(decoded.frame_type, FrameType::Data);
    let mut capsules = CapsuleDecoder::new(64 * 1024);
    let list = capsules.feed(&decoded.payload).expect("capsules");
    assert_eq!(list.len(), 1);
    ControlCapsule::parse(&list[0])
        .expect("parse")
        .expect("control")
}

fn control_capsules(frames: &[OutboundFrame]) -> Vec<ControlCapsule> {
    frames
        .iter()
        .filter(|frame| frame.stream_id == 0 && !frame.data.is_empty())
        .filter(|frame| {
            Frame::decode(&frame.data, 1 << 20)
                .ok()
                .is_some_and(|(decoded, _)| decoded.frame_type == FrameType::Data)
        })
        .map(parse_control)
        .collect()
}

fn resets(session: &mut Http3Session) -> Vec<(u64, u64)> {
    std::iter::from_fn(|| session.poll_reset())
        .map(|reset| (reset.stream_id, reset.code))
        .collect()
}

#[test]
fn extended_connect_returns_200_and_negotiates_protocol() {
    let mut session = session_with(
        Arc::new(WebTransportEcho),
        WebTransportConfig::any_origin().protocols(["chat".to_string()]),
    );
    let (status, protocol, fin) = open_session(&mut session, "https://example.com");
    assert_eq!(status, 200);
    assert_eq!(protocol.as_deref(), Some("chat"));
    assert!(!fin);
}

#[test]
fn settings_advertise_webtransport() {
    let mut session = Http3Session::webtransport(
        Limits::default(),
        Arc::new(WebTransportEcho),
        WebTransportConfig::any_origin(),
    );
    session
        .start(ServerStreams {
            control: 3,
            qpack_encoder: 7,
            qpack_decoder: 11,
        })
        .expect("start");
    let frames = drain(&mut session);
    let control = frames
        .iter()
        .find(|frame| frame.stream_id == 3)
        .expect("control");
    assert_eq!(control.data.first().copied(), Some(0x00));
    let mut stream = ControlStream::new(H3Limits::default());
    let events = stream.feed(&control.data[1..]).expect("settings");
    let settings = events
        .iter()
        .find_map(|event| match event {
            silent_h3::ControlEvent::Settings(settings) => Some(settings),
            _ => None,
        })
        .expect("settings");
    assert_eq!(settings.wt_enabled(), Some(true));
    assert_eq!(settings.enable_connect_protocol(), Some(true));
    assert_eq!(settings.h3_datagram(), Some(true));
    let defaults = WebTransportLimits::default();
    assert_eq!(
        settings.wt_initial_max_data(),
        Some(defaults.initial_max_data)
    );
    assert_eq!(
        settings.wt_initial_max_streams_bidi(),
        Some(defaults.initial_max_streams_bidi)
    );
    assert_eq!(
        settings.wt_initial_max_streams_uni(),
        Some(defaults.initial_max_streams_uni)
    );
    assert_eq!(settings.wt_initial_max_data(), Some(1024 * 1024));
    assert_eq!(settings.wt_initial_max_streams_bidi(), Some(64));
    assert_eq!(settings.wt_initial_max_streams_uni(), Some(64));
}

#[test]
fn settings_advertise_custom_flow_control_limits() {
    let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
        initial_max_data: 4096,
        initial_max_streams_bidi: 3,
        initial_max_streams_uni: 5,
        ..WebTransportLimits::default()
    });
    let mut session =
        Http3Session::webtransport(Limits::default(), Arc::new(WebTransportEcho), config);
    session
        .start(ServerStreams {
            control: 3,
            qpack_encoder: 7,
            qpack_decoder: 11,
        })
        .expect("start");
    let frames = drain(&mut session);
    let control = frames
        .iter()
        .find(|frame| frame.stream_id == 3)
        .expect("control");
    let mut stream = ControlStream::new(H3Limits::default());
    let events = stream.feed(&control.data[1..]).expect("settings");
    let settings = events
        .iter()
        .find_map(|event| match event {
            silent_h3::ControlEvent::Settings(settings) => Some(settings),
            _ => None,
        })
        .expect("settings");
    assert_eq!(settings.wt_initial_max_data(), Some(4096));
    assert_eq!(settings.wt_initial_max_streams_bidi(), Some(3));
    assert_eq!(settings.wt_initial_max_streams_uni(), Some(5));
}

#[test]
fn bilateral_stream_is_echoed() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    let (status, _, _) = open_session(&mut session, "https://example.com");
    assert_eq!(status, 200);

    let wire = data_bytes(StreamKind::Bidirectional, SessionId(0), b"ping");
    session.feed_stream(4, &wire, true).expect("stream");
    let frames = drain(&mut session);
    let reply = frames
        .iter()
        .find(|frame| frame.stream_id == 4)
        .expect("reply");
    assert_eq!(reply.data, b"ping");
    assert!(reply.fin);
    assert_eq!(
        recorder.streams.lock().expect("lock").as_slice(),
        &[(4, b"ping".to_vec())]
    );
}

#[test]
fn unidirectional_stream_reaches_handler() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    open_session(&mut session, "https://example.com");

    let wire = data_bytes(StreamKind::Unidirectional, SessionId(0), b"uni");
    session.feed_stream(6, &wire, true).expect("stream");
    assert_eq!(
        recorder.streams.lock().expect("lock").as_slice(),
        &[(6, b"uni".to_vec())]
    );
    assert!(drain(&mut session).iter().all(|frame| frame.stream_id != 6));
}

#[test]
fn datagram_is_echoed() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    open_session(&mut session, "https://example.com");

    let mut wire = Vec::new();
    encode_datagram(SessionId(0), b"dgram", &mut wire).expect("datagram");
    session.feed_datagram(&wire).expect("feed datagram");
    assert_eq!(
        recorder.datagrams.lock().expect("lock").as_slice(),
        &[b"dgram".to_vec()]
    );
    let reply = session.poll_datagram_outbound().expect("reply");
    assert_eq!(
        silent_webtransport::decode_datagram(SessionId(0), &reply).expect("decode"),
        b"dgram"
    );
}

#[test]
fn close_capsule_ends_session_and_resets_streams() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    open_session(&mut session, "https://example.com");

    let wire = data_bytes(StreamKind::Bidirectional, SessionId(0), b"open");
    session.feed_stream(8, &wire, false).expect("stream");
    drain(&mut session);

    let mut payload = Vec::new();
    payload.extend_from_slice(&7_u32.to_be_bytes());
    payload.extend_from_slice(b"bye");
    let capsule = Capsule::new(WT_CLOSE_SESSION, payload);
    let mut bytes = Vec::new();
    encode_capsule(&capsule, &mut bytes).expect("capsule");
    session.feed_stream(0, &bytes, false).expect("close");

    assert_eq!(recorder.closed.load(Ordering::SeqCst), 1);
    let resets: Vec<_> = std::iter::from_fn(|| session.poll_reset()).collect();
    assert!(resets.iter().any(|reset| reset.stream_id == 8));
    assert!(resets.iter().any(|reset| reset.stream_id == 0));

    let mut wire = Vec::new();
    encode_datagram(SessionId(0), b"after", &mut wire).expect("datagram");
    session.feed_datagram(&wire).expect("dropped");
    assert!(session.poll_datagram_outbound().is_none());
}

#[test]
fn drain_capsule_is_acknowledged() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    open_session(&mut session, "https://example.com");

    let mut bytes = Vec::new();
    encode_capsule(&ControlCapsule::DrainSession.to_capsule(), &mut bytes).expect("capsule");
    session.feed_stream(0, &bytes, false).expect("drain");
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 0);

    let wire = data_bytes(StreamKind::Bidirectional, SessionId(0), b"late");
    session.feed_stream(12, &wire, true).expect("rejected");
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 0);
    assert!(recorder.streams.lock().expect("lock").is_empty());
    assert!(std::iter::from_fn(|| session.poll_reset()).any(|reset| reset.stream_id == 12));
    assert!(recorder
        .controls
        .lock()
        .expect("lock")
        .iter()
        .any(|capsule| capsule.contains("DrainSession")));
}

#[test]
fn origin_is_denied_by_default() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::default());
    let (status, protocol, fin) = open_session(&mut session, "https://example.com");
    assert_eq!(status, 403);
    assert_eq!(protocol, None);
    assert!(fin);
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 0);
}

#[test]
fn early_connect_is_rejected() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    let (status, protocol, fin) = open_session_with(&mut session, "https://example.com", true);
    assert_eq!(status, 425);
    assert_eq!(protocol, None);
    assert!(fin);
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 0);
}

#[test]
fn forbidden_origin_is_rejected() {
    let recorder = Arc::new(Recorder::default());
    let config = WebTransportConfig::allow_origins(["https://trusted.example".to_string()]);
    let mut session = session_with(recorder.clone(), config);
    let (status, protocol, fin) = open_session(&mut session, "https://evil.example");
    assert_eq!(status, 403);
    assert_eq!(protocol, None);
    assert!(fin);
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 0);

    let wire = data_bytes(StreamKind::Bidirectional, SessionId(0), b"ping");
    session.feed_stream(4, &wire, true).expect("rejected");
    assert!(recorder.streams.lock().expect("lock").is_empty());
}

#[test]
fn incoming_data_over_limit_closes_session_with_flow_error() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), flow_config(4, 4, 4));
    feed_peer_settings(&mut session, 1024, 8, 8);
    let (status, _, _) = open_session(&mut session, "https://example.com");
    assert_eq!(status, 200);

    let wire = data_bytes(StreamKind::Bidirectional, SessionId(0), b"12345");
    session.feed_stream(4, &wire, true).expect("feed");
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 1);
    assert!(recorder.streams.lock().expect("lock").is_empty());
    assert!(drain(&mut session).iter().all(|frame| frame.stream_id != 4));
    let resets = resets(&mut session);
    assert!(resets.contains(&(0, WT_FLOW_CONTROL_ERROR)));
    assert!(resets.contains(&(4, WT_SESSION_GONE)));
}

#[test]
fn incoming_stream_over_limit_closes_session_with_flow_error() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), flow_config(1024, 1, 1));
    feed_peer_settings(&mut session, 1024, 8, 8);
    let (status, _, _) = open_session(&mut session, "https://example.com");
    assert_eq!(status, 200);

    let first = data_bytes(StreamKind::Bidirectional, SessionId(0), b"a");
    session.feed_stream(4, &first, false).expect("first");
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 0);
    let second = data_bytes(StreamKind::Bidirectional, SessionId(0), b"b");
    session.feed_stream(8, &second, false).expect("second");
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 1);
    assert_eq!(
        recorder.streams.lock().expect("lock").as_slice(),
        &[(4, b"a".to_vec())]
    );
    let resets = resets(&mut session);
    assert!(resets.contains(&(0, WT_FLOW_CONTROL_ERROR)));
    assert!(resets.contains(&(4, WT_SESSION_GONE)));
    assert!(!resets.iter().any(|(stream_id, _)| *stream_id == 8));
}

#[test]
fn closed_incoming_stream_grants_max_streams_and_allows_new_stream() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), flow_config(1024, 1, 1));
    feed_peer_settings(&mut session, 1024, 8, 8);
    let (status, _, _) = open_session(&mut session, "https://example.com");
    assert_eq!(status, 200);

    let first = data_bytes(StreamKind::Bidirectional, SessionId(0), b"a");
    session.feed_stream(4, &first, true).expect("first");
    let frames = drain(&mut session);
    let capsules = control_capsules(&frames);
    assert!(capsules.contains(&ControlCapsule::MaxStreams {
        bidirectional: true,
        maximum: 2,
    }));

    let second = data_bytes(StreamKind::Bidirectional, SessionId(0), b"b");
    session.feed_stream(8, &second, true).expect("second");
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 0);
    let received = recorder.streams.lock().expect("lock").clone();
    assert!(received.contains(&(8, b"b".to_vec())));
    drain(&mut session);
    assert!(resets(&mut session).is_empty());
}

#[test]
fn peer_capsules_update_send_credit_and_block_with_data_blocked() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    feed_peer_settings(&mut session, 4, 8, 8);
    let (status, _, _) = open_session(&mut session, "https://example.com");
    assert_eq!(status, 200);

    let first = data_bytes(StreamKind::Bidirectional, SessionId(0), b"ab");
    session.feed_stream(4, &first, true).expect("first");
    let frames = drain(&mut session);
    assert!(frames
        .iter()
        .any(|frame| frame.stream_id == 4 && frame.data == b"ab"));

    let second = data_bytes(StreamKind::Bidirectional, SessionId(0), b"cde");
    session.feed_stream(8, &second, true).expect("second");
    let frames = drain(&mut session);
    assert!(frames.iter().all(|frame| frame.stream_id != 8));
    assert!(control_capsules(&frames).contains(&ControlCapsule::DataBlocked(4)));

    let max_data = capsule_bytes(&ControlCapsule::MaxData(10));
    session.feed_stream(0, &max_data, false).expect("max data");
    assert!(recorder
        .controls
        .lock()
        .expect("lock")
        .iter()
        .any(|capsule| capsule.contains("MaxData(10)")));

    let third = data_bytes(StreamKind::Bidirectional, SessionId(0), b"cde");
    session.feed_stream(12, &third, true).expect("third");
    let frames = drain(&mut session);
    assert!(frames
        .iter()
        .any(|frame| frame.stream_id == 12 && frame.data == b"cde"));
}

#[test]
fn invalid_and_forbidden_peer_flow_control_capsules_close_session() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    feed_peer_settings(&mut session, 4, 2, 2);
    open_session(&mut session, "https://example.com");
    let decrease = capsule_bytes(&ControlCapsule::MaxData(4));
    session.feed_stream(0, &decrease, false).expect("decrease");
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 1);
    assert!(resets(&mut session).contains(&(0, WT_FLOW_CONTROL_ERROR)));
    assert!(recorder.controls.lock().expect("lock").is_empty());

    let forbidden_recorder = Arc::new(Recorder::default());
    let mut forbidden = session_with(forbidden_recorder.clone(), WebTransportConfig::any_origin());
    feed_peer_settings(&mut forbidden, 1024, 2, 2);
    open_session(&mut forbidden, "https://example.com");
    let forbidden_bytes = capsule_bytes(&ControlCapsule::MaxStreamData(1));
    forbidden
        .feed_stream(0, &forbidden_bytes, false)
        .expect("forbidden");
    assert_eq!(forbidden_recorder.closed.load(Ordering::SeqCst), 1);
    assert!(resets(&mut forbidden).contains(&(0, WT_FLOW_CONTROL_ERROR)));
    assert!(forbidden_recorder.controls.lock().expect("lock").is_empty());

    let blocked_recorder = Arc::new(Recorder::default());
    let mut blocked = session_with(blocked_recorder.clone(), WebTransportConfig::any_origin());
    feed_peer_settings(&mut blocked, 1024, 2, 2);
    open_session(&mut blocked, "https://example.com");
    let blocked_bytes = capsule_bytes(&ControlCapsule::StreamDataBlocked(1));
    blocked
        .feed_stream(0, &blocked_bytes, false)
        .expect("blocked");
    assert_eq!(blocked_recorder.closed.load(Ordering::SeqCst), 1);
    assert!(resets(&mut blocked).contains(&(0, WT_FLOW_CONTROL_ERROR)));
    assert!(blocked_recorder.controls.lock().expect("lock").is_empty());
}

#[test]
fn flow_control_is_disabled_without_peer_settings() {
    let recorder = Arc::new(Recorder::default());
    let mut session = session_with(recorder.clone(), flow_config(2, 1, 1));
    let (status, _, _) = open_session(&mut session, "https://example.com");
    assert_eq!(status, 200);

    let wire = data_bytes(StreamKind::Bidirectional, SessionId(0), b"abc");
    session.feed_stream(4, &wire, true).expect("stream");
    assert_eq!(
        recorder.streams.lock().expect("lock").as_slice(),
        &[(4, b"abc".to_vec())]
    );
    drain(&mut session);

    let max_data = capsule_bytes(&ControlCapsule::MaxData(100));
    session.feed_stream(0, &max_data, false).expect("capsule");
    assert_eq!(recorder.closed.load(Ordering::SeqCst), 0);
    assert!(recorder
        .controls
        .lock()
        .expect("lock")
        .iter()
        .any(|capsule| capsule.contains("MaxData(100)")));
    let second = data_bytes(StreamKind::Bidirectional, SessionId(0), b"def");
    session.feed_stream(8, &second, true).expect("stream");
    assert!(recorder
        .streams
        .lock()
        .expect("lock")
        .contains(&(8, b"def".to_vec())));
}

#[test]
fn capsule_decoder_roundtrips_close_payload() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&9_u32.to_be_bytes());
    let capsule = ControlCapsule::CloseSession {
        error_code: 9,
        message: "x".to_string(),
    };
    let mut bytes = Vec::new();
    encode_capsule(&capsule.to_capsule(), &mut bytes).expect("capsule");
    let mut decoder = CapsuleDecoder::new(1024);
    let decoded = decoder.feed(&bytes).expect("decode");
    assert_eq!(decoded.len(), 1);
    assert_eq!(
        ControlCapsule::parse(&decoded[0]).expect("parse"),
        Some(capsule)
    );
}
