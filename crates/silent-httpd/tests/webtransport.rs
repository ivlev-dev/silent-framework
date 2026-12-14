use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use silent_h3::Limits as H3Limits;
use silent_h3::{ControlStream, Decoder, Encoder, Field, Frame, FrameType};
use silent_http::Limits;
use silent_httpd::{
    Http3Session, OutboundFrame, ServerStreams, WebTransportConfig, WebTransportEcho,
    WebTransportService,
};
use silent_webtransport::{
    encode_capsule, encode_datagram, encode_stream_preamble, Capsule, CapsuleDecoder,
    ControlCapsule, SessionId, StreamKind, WT_CLOSE_SESSION,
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
