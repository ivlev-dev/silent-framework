use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::{SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use silent_h3::{
    Connection as H3Connection, ControlStream, Decoder, Encoder, Field, Frame, FrameType,
    Http3Event, Limits as H3Limits, Settings,
};
use silent_http::Limits;
use silent_httpd::{
    DatagramOverflow, Http3Server, Http3Session, OutboundFrame, Request, Response, ServerStreams,
    Service, WebTransportConfig, WebTransportLimits, WebTransportPushError, WebTransportService,
    WebTransportSession,
};
use silent_io::Runtime;
use silent_quic::frame::Direction;
use silent_quic::{
    Connection, ConnectionEvent, ConnectionId, State, StreamId, TransportParameters,
};
use silent_tls::TlsAcceptor;
use silent_webtransport::{
    decode_datagram, decode_stream_preamble, encode_capsule, encode_datagram,
    encode_stream_preamble, CapsuleDecoder, ControlCapsule, SessionId, StreamKind,
};

struct Recorder {
    session: Mutex<Option<WebTransportSession>>,
}

impl Recorder {
    fn new() -> Self {
        Self {
            session: Mutex::new(None),
        }
    }

    fn handle(&self) -> WebTransportSession {
        self.session
            .lock()
            .expect("lock")
            .clone()
            .expect("session handle")
    }
}

impl WebTransportService for Recorder {
    fn on_session(&self, session: WebTransportSession) {
        *self.session.lock().expect("lock") = Some(session);
    }

    fn on_stream(&self, _session: SessionId, _stream_id: u64, _data: &[u8]) -> Option<Vec<u8>> {
        None
    }

    fn on_datagram(&self, _session: SessionId, _data: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

fn connect_fields() -> Vec<Field> {
    vec![
        Field::new(":method", "CONNECT"),
        Field::new(":protocol", "webtransport-h3"),
        Field::new(":scheme", "https"),
        Field::new(":authority", "example.com"),
        Field::new(":path", "/chat"),
        Field::new("origin", "https://example.com"),
    ]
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

fn open_session_on(session: &mut Http3Session, connect_id: u64) {
    let mut encoder = Encoder::new(0);
    let block = encoder
        .encode_field_section(connect_id, &connect_fields())
        .expect("encode");
    let mut bytes = Vec::new();
    Frame::new(FrameType::Headers, block)
        .encode(&mut bytes)
        .expect("frame");
    let requests = session
        .feed_stream_with(connect_id, &bytes, false, false)
        .expect("connect");
    assert!(requests.is_empty());
    let frames: Vec<OutboundFrame> = std::iter::from_fn(|| session.poll_outbound()).collect();
    let response = frames
        .iter()
        .rfind(|frame| frame.stream_id == connect_id)
        .expect("response");
    let mut offset = 0usize;
    let mut decoder = Decoder::new(0, 0);
    let mut status = None;
    while offset < response.data.len() {
        let (frame, consumed) = Frame::decode(&response.data[offset..], 1 << 20).expect("decode");
        offset += consumed;
        if frame.frame_type == FrameType::Headers {
            let section = decoder
                .decode_field_section(connect_id, &frame.payload)
                .expect("fields");
            for field in section.fields {
                if field.name.as_slice() == b":status" {
                    status = Some(String::from_utf8(field.value).expect("status"));
                }
            }
        }
    }
    assert_eq!(status.as_deref(), Some("200"));
}

fn drain(session: &mut Http3Session) -> Vec<OutboundFrame> {
    std::iter::from_fn(|| session.poll_outbound()).collect()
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

fn capsule_bytes(capsule: &ControlCapsule) -> Vec<u8> {
    let mut bytes = Vec::new();
    encode_capsule(&capsule.to_capsule(), &mut bytes).expect("capsule");
    bytes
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

#[test]
fn handle_sends_datagram_with_quarter_stream_id() {
    let recorder = Arc::new(Recorder::new());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    open_session_on(&mut session, 4);
    let handle = recorder.handle();
    assert_eq!(handle.session_id(), SessionId(4));
    handle.send_datagram(b"hello").expect("datagram");
    let encoded = session.poll_datagram_outbound().expect("queued datagram");
    assert_eq!(encoded.first().copied(), Some(1));
    assert_eq!(
        decode_datagram(SessionId(4), &encoded).expect("decode"),
        b"hello"
    );
}

#[test]
fn handle_opens_uni_stream_with_preamble() {
    let recorder = Arc::new(Recorder::new());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    open_session_on(&mut session, 4);
    let handle = recorder.handle();
    let token = handle.open_uni_stream().expect("open");
    handle.write_stream(token, b"part1-", false).expect("write");
    handle.write_stream(token, b"part2", true).expect("finish");
    let frames = drain(&mut session);
    let mut wire = Vec::new();
    for frame in frames.iter().filter(|frame| frame.stream_id == token) {
        wire.extend_from_slice(&frame.data);
    }
    let (kind, session_id, consumed) = decode_stream_preamble(&wire).expect("preamble");
    assert_eq!(kind, StreamKind::Unidirectional);
    assert_eq!(session_id, SessionId(4));
    assert_eq!(&wire[consumed..], b"part1-part2");

    let other = recorder.handle();
    let token = other.send_uni_stream(b"single").expect("send_uni");
    let frames = drain(&mut session);
    let mut wire = Vec::new();
    for frame in frames.iter().filter(|frame| frame.stream_id == token) {
        wire.extend_from_slice(&frame.data);
    }
    let (kind, session_id, consumed) = decode_stream_preamble(&wire).expect("preamble");
    assert_eq!(kind, StreamKind::Unidirectional);
    assert_eq!(session_id, SessionId(4));
    assert_eq!(&wire[consumed..], b"single");
}

struct PendingOnce {
    polls: Arc<AtomicUsize>,
}

impl Future for PendingOnce {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        if self.polls.fetch_add(1, Ordering::SeqCst) < 2 {
            context.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(())
    }
}

#[derive(Default)]
struct AsyncBidi {
    polls: Arc<AtomicUsize>,
}

impl WebTransportService for AsyncBidi {
    fn on_stream_async(
        &self,
        session: WebTransportSession,
        stream_id: u64,
        data: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>> {
        let polls = Arc::clone(&self.polls);
        Box::pin(async move {
            if data != b"go" {
                return None;
            }
            PendingOnce { polls }.await;
            session
                .send_bidi_stream(stream_id, b"one", false)
                .expect("one");
            session
                .send_bidi_stream(stream_id, b"two", false)
                .expect("two");
            session
                .send_bidi_stream(stream_id, b"three", true)
                .expect("three");
            Some(b"four".to_vec())
        })
    }
}

#[test]
fn async_stream_handler_waits_and_sends_multiple_replies() {
    let handler = Arc::new(AsyncBidi::default());
    let mut session = session_with(handler.clone(), WebTransportConfig::any_origin());
    open_session_on(&mut session, 0);
    let mut wire = Vec::new();
    encode_stream_preamble(StreamKind::Bidirectional, SessionId(0), &mut wire).expect("preamble");
    wire.extend_from_slice(b"go");
    session.feed_stream(8, &wire, true).expect("stream");
    assert!(drain(&mut session).is_empty());
    let frames = drain(&mut session);
    let replies: Vec<(&[u8], bool)> = frames
        .iter()
        .filter(|frame| frame.stream_id == 8)
        .map(|frame| (frame.data.as_slice(), frame.fin))
        .collect();
    assert_eq!(
        replies,
        vec![
            (b"one".as_slice(), false),
            (b"two".as_slice(), false),
            (b"three".as_slice(), true),
            (b"four".as_slice(), true),
        ]
    );
    assert!(handler.polls.load(Ordering::SeqCst) >= 3);
}

#[derive(Default)]
struct AsyncDatagramPush {
    polls: Arc<AtomicUsize>,
}

impl WebTransportService for AsyncDatagramPush {
    fn on_datagram_async(
        &self,
        session: WebTransportSession,
        data: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>> {
        let polls = Arc::clone(&self.polls);
        Box::pin(async move {
            if data != b"go" {
                return None;
            }
            PendingOnce { polls }.await;
            session.send_datagram(b"first").expect("first datagram");
            session.send_datagram(b"second").expect("second datagram");
            let token = session.open_uni_stream().expect("open uni");
            session
                .write_stream(token, b"from-async", true)
                .expect("write uni");
            None
        })
    }
}

#[test]
fn async_datagram_handler_waits_then_pushes_datagrams_and_uni_stream() {
    let handler = Arc::new(AsyncDatagramPush::default());
    let mut session = session_with(handler.clone(), WebTransportConfig::any_origin());
    open_session_on(&mut session, 0);
    let mut wire = Vec::new();
    encode_datagram(SessionId(0), b"go", &mut wire).expect("datagram");
    session.feed_datagram(&wire).expect("feed");
    assert!(session.poll_datagram_outbound().is_none());

    let first = session.poll_datagram_outbound().expect("first");
    let second = session.poll_datagram_outbound().expect("second");
    assert_eq!(
        decode_datagram(SessionId(0), &first).expect("decode"),
        b"first"
    );
    assert_eq!(
        decode_datagram(SessionId(0), &second).expect("decode"),
        b"second"
    );

    let frames = drain(&mut session);
    let mut wire = Vec::new();
    for frame in frames {
        wire.extend_from_slice(&frame.data);
    }
    let (kind, session_id, consumed) = decode_stream_preamble(&wire).expect("preamble");
    assert_eq!(kind, StreamKind::Unidirectional);
    assert_eq!(session_id, SessionId(0));
    assert_eq!(&wire[consumed..], b"from-async");
    assert!(handler.polls.load(Ordering::SeqCst) >= 3);
}

#[test]
fn push_limits_reject_excess_without_panicking() {
    let recorder = Arc::new(Recorder::new());
    let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
        max_datagram_size: 4,
        max_queued_datagrams: 1,
        datagram_overflow: DatagramOverflow::DropNewest,
        max_streams_per_session: 1,
        max_stream_buffer: 512,
        ..WebTransportLimits::default()
    });
    let mut session = session_with(recorder.clone(), config);
    open_session_on(&mut session, 0);
    let handle = recorder.handle();

    assert_eq!(
        handle.send_datagram(b"12345"),
        Err(WebTransportPushError::DatagramTooLarge)
    );
    handle.send_datagram(b"ok").expect("first datagram");
    assert_eq!(
        handle.send_datagram(b"no"),
        Err(WebTransportPushError::DatagramQueueFull)
    );
    let queued = session.poll_datagram_outbound().expect("queued");
    assert_eq!(
        decode_datagram(SessionId(0), &queued).expect("decode"),
        b"ok"
    );

    let token = handle.open_uni_stream().expect("first uni");
    assert_eq!(
        handle.open_uni_stream(),
        Err(WebTransportPushError::StreamLimit)
    );
    let oversized = vec![b'z'; 513];
    assert_eq!(
        handle.write_stream(token, &oversized, false),
        Err(WebTransportPushError::StreamBufferFull)
    );
    let first_chunk = vec![b'a'; 300];
    let second_chunk = vec![b'b'; 300];
    handle
        .write_stream(token, &first_chunk, false)
        .expect("write");
    assert_eq!(
        handle.write_stream(token, &second_chunk, false),
        Err(WebTransportPushError::StreamBufferFull)
    );
    handle.write_stream(token, b"tail", true).expect("finish");
    assert_eq!(
        handle.write_stream(token, b"y", false),
        Err(WebTransportPushError::StreamClosed)
    );
}

#[test]
fn push_flow_control_blocks_and_emits_capsules() {
    let recorder = Arc::new(Recorder::new());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    feed_peer_settings(&mut session, 3, 2, 1);
    open_session_on(&mut session, 0);
    let handle = recorder.handle();

    let token = handle.open_uni_stream().expect("first uni");
    assert_eq!(
        handle.open_uni_stream(),
        Err(WebTransportPushError::FlowControlBlocked)
    );
    let frames = drain(&mut session);
    assert!(
        control_capsules(&frames).contains(&ControlCapsule::StreamsBlocked {
            bidirectional: false,
            maximum: 1,
        })
    );

    assert_eq!(
        handle.write_stream(token, b"1234", false),
        Err(WebTransportPushError::FlowControlBlocked)
    );
    let frames = drain(&mut session);
    assert!(control_capsules(&frames).contains(&ControlCapsule::DataBlocked(3)));
    assert!(frames
        .iter()
        .all(|frame| !(frame.stream_id == token && frame.data == b"1234")));

    handle
        .write_stream(token, b"123", false)
        .expect("within credit");
    let frames = drain(&mut session);
    assert!(frames
        .iter()
        .any(|frame| frame.stream_id == token && frame.data == b"123"));

    assert_eq!(
        handle.write_stream(token, b"x", false),
        Err(WebTransportPushError::FlowControlBlocked)
    );
    let frames = drain(&mut session);
    assert!(control_capsules(&frames).contains(&ControlCapsule::DataBlocked(3)));

    let max_data = capsule_bytes(&ControlCapsule::MaxData(10));
    session
        .feed_stream(0, &max_data, false)
        .expect("max data capsule");
    handle
        .write_stream(token, b"xy", false)
        .expect("released credit");
    let frames = drain(&mut session);
    assert!(frames
        .iter()
        .any(|frame| frame.stream_id == token && frame.data == b"xy"));

    let max_streams = capsule_bytes(&ControlCapsule::MaxStreams {
        bidirectional: false,
        maximum: 2,
    });
    session
        .feed_stream(0, &max_streams, false)
        .expect("max streams capsule");
    let second = handle.open_uni_stream().expect("second uni");
    assert_ne!(second, token);
}

#[test]
fn send_uni_stream_emits_data_blocked_when_out_of_credit() {
    let recorder = Arc::new(Recorder::new());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    feed_peer_settings(&mut session, 3, 2, 4);
    open_session_on(&mut session, 0);
    let handle = recorder.handle();

    assert_eq!(
        handle.send_uni_stream(b"1234"),
        Err(WebTransportPushError::FlowControlBlocked)
    );
    let frames = drain(&mut session);
    assert!(control_capsules(&frames).contains(&ControlCapsule::DataBlocked(3)));

    let token = handle.send_uni_stream(b"123").expect("fits credit");
    let frames = drain(&mut session);
    let mut wire = Vec::new();
    for frame in frames.iter().filter(|frame| frame.stream_id == token) {
        wire.extend_from_slice(&frame.data);
    }
    let (kind, session_id, consumed) = decode_stream_preamble(&wire).expect("preamble");
    assert_eq!(kind, StreamKind::Unidirectional);
    assert_eq!(session_id, SessionId(0));
    assert_eq!(&wire[consumed..], b"123");
}

#[test]
fn push_rate_limits_are_enforced() {
    let recorder = Arc::new(Recorder::new());
    let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
        max_datagrams_per_second: 1,
        max_streams_per_second: 1,
        ..WebTransportLimits::default()
    });
    let mut session = session_with(recorder.clone(), config);
    open_session_on(&mut session, 0);
    let handle = recorder.handle();
    handle.send_datagram(b"one").expect("first datagram");
    assert_eq!(
        handle.send_datagram(b"two"),
        Err(WebTransportPushError::RateLimited)
    );
    handle.open_uni_stream().expect("first stream");
    assert_eq!(
        handle.open_uni_stream(),
        Err(WebTransportPushError::RateLimited)
    );
}

#[derive(Default)]
struct AlwaysPending {
    calls: AtomicUsize,
}

struct PendingForever;

impl Future for PendingForever {
    type Output = Option<Vec<u8>>;

    fn poll(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Self::Output> {
        Poll::Pending
    }
}

impl WebTransportService for AlwaysPending {
    fn on_datagram_async(
        &self,
        _session: WebTransportSession,
        _data: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(PendingForever)
    }
}

#[test]
fn async_tasks_are_bounded_per_session() {
    let handler = Arc::new(AlwaysPending::default());
    let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
        max_async_tasks_per_session: 1,
        ..WebTransportLimits::default()
    });
    let mut session = session_with(handler.clone(), config);
    open_session_on(&mut session, 0);
    for _ in 0..3 {
        let mut wire = Vec::new();
        encode_datagram(SessionId(0), b"x", &mut wire).expect("datagram");
        session.feed_datagram(&wire).expect("feed");
    }
    assert_eq!(handler.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn drain_and_close_reject_new_pushes_and_emit_capsules() {
    let recorder = Arc::new(Recorder::new());
    let mut session = session_with(recorder.clone(), WebTransportConfig::any_origin());
    open_session_on(&mut session, 0);
    let handle = recorder.handle();
    handle.drain().expect("drain");
    assert_eq!(
        handle.send_datagram(b"x"),
        Err(WebTransportPushError::SessionDraining)
    );
    assert_eq!(
        handle.open_uni_stream(),
        Err(WebTransportPushError::SessionDraining)
    );
    assert_eq!(handle.drain(), Err(WebTransportPushError::SessionDraining));
    let frames = drain(&mut session);
    let drain_frame = frames
        .iter()
        .find(|frame| frame.stream_id == 0)
        .expect("drain frame");
    assert_eq!(parse_control(drain_frame), ControlCapsule::DrainSession);

    let closed_recorder = Arc::new(Recorder::new());
    let mut session = session_with(closed_recorder.clone(), WebTransportConfig::any_origin());
    open_session_on(&mut session, 0);
    let handle = closed_recorder.handle();
    handle.close_session(7, "bye").expect("close");
    assert_eq!(
        handle.send_datagram(b"x"),
        Err(WebTransportPushError::SessionClosed)
    );
    assert_eq!(
        handle.open_uni_stream(),
        Err(WebTransportPushError::SessionClosed)
    );
    assert_eq!(
        handle.close_session(7, "again"),
        Err(WebTransportPushError::SessionClosed)
    );
    let frames = drain(&mut session);
    let close_frame = frames
        .iter()
        .find(|frame| frame.stream_id == 0)
        .expect("close frame");
    assert_eq!(
        parse_control(close_frame),
        ControlCapsule::CloseSession {
            error_code: 7,
            message: "bye".to_string(),
        }
    );
}

#[test]
fn control_capsules_respect_size_limits() {
    let recorder = Arc::new(Recorder::new());
    let config = WebTransportConfig::any_origin().limits(WebTransportLimits {
        max_capsule_size: 4,
        ..WebTransportLimits::default()
    });
    let mut session = session_with(recorder.clone(), config);
    open_session_on(&mut session, 0);
    let handle = recorder.handle();
    assert_eq!(
        handle.close_session(1, "x"),
        Err(WebTransportPushError::CapsuleTooLarge)
    );
    let long = "a".repeat(1025);
    assert_eq!(
        handle.close_session(1, &long),
        Err(WebTransportPushError::CloseMessageTooLong)
    );
}

struct TestService;

impl Service for TestService {
    async fn call(&self, _request: Request) -> Response {
        Response::not_found()
    }
}

#[derive(Clone, Default)]
struct NetworkPush {
    polls: Arc<AtomicUsize>,
}

struct ThreadPendingOnce {
    polls: Arc<AtomicUsize>,
}

impl Future for ThreadPendingOnce {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        if self.polls.fetch_add(1, Ordering::SeqCst) == 0 {
            let waker = context.waker().clone();
            let _ = thread::Builder::new().spawn(move || {
                thread::sleep(Duration::from_millis(5));
                waker.wake();
            });
            return Poll::Pending;
        }
        Poll::Ready(())
    }
}

impl WebTransportService for NetworkPush {
    fn on_datagram_async(
        &self,
        session: WebTransportSession,
        data: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Option<Vec<u8>>> + '_>> {
        let polls = Arc::clone(&self.polls);
        Box::pin(async move {
            if data != b"go" {
                return None;
            }
            ThreadPendingOnce { polls }.await;
            session.send_datagram(b"server-datagram").expect("datagram");
            session.send_uni_stream(b"server-uni").expect("uni stream");
            None
        })
    }
}

fn start_server(handler: Arc<dyn WebTransportService>) -> (SocketAddr, CertificateDer<'static>) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string()]).expect("cert");
    let acceptor = TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .expect("acceptor");
    let certificate = cert.der().clone();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = Http3Server::bind("127.0.0.1:0".parse().expect("addr"), acceptor)
            .expect("bind")
            .webtransport_with(handler, WebTransportConfig::any_origin());
        sender.send(server.local_addr()).expect("send");
        runtime
            .block_on(async move { server.serve(TestService).await })
            .expect("serve")
            .expect("server");
    });
    (receiver.recv().expect("addr"), certificate)
}

#[allow(deprecated)]
fn client_config(certificate: CertificateDer<'static>) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).expect("root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("tls")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h3".to_vec()];
    Arc::new(config)
}

fn client_parameters() -> TransportParameters {
    TransportParameters {
        max_idle_timeout: Some(30_000),
        max_udp_payload_size: Some(1200),
        initial_max_data: Some(1_000_000),
        initial_max_stream_data_bidi_local: Some(1_000_000),
        initial_max_stream_data_bidi_remote: Some(1_000_000),
        initial_max_stream_data_uni: Some(1_000_000),
        initial_max_streams_bidi: Some(16),
        initial_max_streams_uni: Some(16),
        active_connection_id_limit: Some(2),
        max_datagram_frame_size: Some(1200),
        ..TransportParameters::default()
    }
}

fn cid(bytes: &[u8]) -> ConnectionId {
    ConnectionId::from_slice(bytes).expect("cid")
}

fn handshake(connection: &mut Connection, socket: &UdpSocket) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buffer = [0_u8; 65_535];
    while connection.state() != State::Established {
        connection.on_timeout(Instant::now());
        while let Some(datagram) = connection.poll_transmit().expect("transmit") {
            socket.send(&datagram).expect("send");
        }
        if Instant::now() > deadline {
            panic!("handshake timeout: {:?}", connection.state());
        }
        match socket.recv(&mut buffer) {
            Ok(read) => connection.receive(&buffer[..read]).expect("receive"),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => panic!("{error}"),
        }
        while connection.poll_event().is_some() {}
    }
    while let Some(datagram) = connection.poll_transmit().expect("transmit") {
        socket.send(&datagram).expect("send");
    }
}

fn write_stream(connection: &mut Connection, stream: StreamId, data: &[u8], fin: bool) {
    let mut offset = 0usize;
    while offset < data.len() {
        let result = connection
            .write_stream(stream, &data[offset..], fin)
            .expect("write");
        offset += result.accepted;
        if result.blocked || result.accepted == 0 {
            break;
        }
    }
}

struct Driver {
    connection: Connection,
    socket: UdpSocket,
    h3: H3Connection,
    tracked: BTreeSet<u64>,
    ended: BTreeSet<u64>,
    opaque: BTreeMap<u64, Vec<u8>>,
    events: Vec<Http3Event>,
    datagrams: Vec<Vec<u8>>,
    server_uni_seen: usize,
}

impl Driver {
    fn poll(&mut self) {
        self.connection.on_timeout(Instant::now());
        while let Some(datagram) = self.connection.poll_transmit().expect("transmit") {
            self.socket.send(&datagram).expect("send");
        }
        while let Some(event) = self.connection.poll_event() {
            match event {
                ConnectionEvent::StreamOpened {
                    id,
                    direction: Direction::Uni | Direction::Bidi,
                } => {
                    if id.raw() & 0b11 == 3 {
                        self.server_uni_seen += 1;
                        if self.server_uni_seen > 3 {
                            self.opaque.entry(id.raw()).or_default();
                        }
                    }
                    self.tracked.insert(id.raw());
                }
                ConnectionEvent::StreamReadable(id) => {
                    self.tracked.insert(id.raw());
                }
                _ => {}
            }
        }
        let mut datagram_buffer = [0_u8; 65_535];
        while let Ok(Some(len)) = self.connection.recv_datagram(&mut datagram_buffer) {
            self.datagrams.push(datagram_buffer[..len].to_vec());
        }
        let mut read_buffer = [0_u8; 16 * 1024];
        let ids: Vec<u64> = self.tracked.iter().copied().collect();
        for id in ids {
            if self.ended.contains(&id) {
                continue;
            }
            loop {
                let (read, fin) = match self
                    .connection
                    .read_stream(StreamId::from_raw(id), &mut read_buffer)
                {
                    Ok(result) => result,
                    Err(silent_quic::Error::StreamReset(_)) => {
                        self.ended.insert(id);
                        break;
                    }
                    Err(silent_quic::Error::StreamNotReadable) => break,
                    Err(error) => panic!("{error}"),
                };
                if let Some(buffer) = self.opaque.get_mut(&id) {
                    buffer.extend_from_slice(&read_buffer[..read]);
                } else if read > 0 || fin {
                    let events = self
                        .h3
                        .feed_stream(id, &read_buffer[..read], fin)
                        .expect("feed h3");
                    self.events.extend(events);
                }
                if fin {
                    self.ended.insert(id);
                    break;
                }
                if read == 0 {
                    break;
                }
            }
        }
        match self.socket.recv(&mut datagram_buffer) {
            Ok(read) => self
                .connection
                .receive(&datagram_buffer[..read])
                .expect("receive"),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => panic!("{error}"),
        }
    }

    fn wait_status(&mut self, stream_id: u64, deadline: Instant) -> u16 {
        loop {
            self.poll();
            for event in &self.events {
                if let Http3Event::Headers {
                    stream_id: id,
                    fields,
                } = event
                {
                    if *id == stream_id {
                        for field in fields {
                            if field.name.as_slice() == b":status" {
                                return String::from_utf8(field.value.clone())
                                    .expect("status")
                                    .parse()
                                    .expect("code");
                            }
                        }
                    }
                }
            }
            if Instant::now() > deadline {
                panic!("status timeout");
            }
        }
    }
}

#[test]
fn server_pushes_datagram_and_uni_stream_over_udp() {
    let handler = Arc::new(NetworkPush::default());
    let (address, certificate) = start_server(handler.clone());
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind");
    socket.connect(address).expect("connect");
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("timeout");

    let mut connection = Connection::new_client(
        client_config(certificate),
        ServerName::try_from("localhost").expect("name"),
        cid(&[1, 2, 3, 4, 5, 6, 7, 8]),
        cid(&[9, 10, 11, 12, 13, 14, 15, 16]),
        client_parameters(),
    )
    .expect("client");
    handshake(&mut connection, &socket);

    let control = connection.open_uni().expect("control");
    let encoder = connection.open_uni().expect("encoder");
    let decoder = connection.open_uni().expect("decoder");
    let mut settings = Settings::new();
    settings.set_qpack_max_table_capacity(0).expect("qpack");
    settings.set_qpack_blocked_streams(0).expect("blocked");
    settings.set_h3_datagram(true).expect("datagram");
    settings.set_enable_connect_protocol(true).expect("connect");
    let mut control_stream = ControlStream::new(H3Limits::default());
    control_stream.send_settings(&settings).expect("settings");
    let mut control_data = vec![0x00_u8];
    control_data.extend_from_slice(&control_stream.take_outbound());
    write_stream(&mut connection, control, &control_data, false);
    write_stream(&mut connection, encoder, &[0x02], false);
    write_stream(&mut connection, decoder, &[0x03], false);

    let connect = connection.open_bidi().expect("connect");
    let connect_id = connect.raw();
    let mut qpack = Encoder::new(0);
    let fields = vec![
        Field::new(":method", "CONNECT"),
        Field::new(":protocol", "webtransport-h3"),
        Field::new(":scheme", "https"),
        Field::new(":authority", "localhost"),
        Field::new(":path", "/chat"),
        Field::new("origin", "https://localhost"),
    ];
    let block = qpack
        .encode_field_section(connect_id, &fields)
        .expect("encode");
    let mut request = Vec::new();
    Frame::new(FrameType::Headers, block)
        .encode(&mut request)
        .expect("frame");
    write_stream(&mut connection, connect, &request, false);

    let mut driver = Driver {
        connection,
        socket,
        h3: H3Connection::new(H3Limits::default()),
        tracked: BTreeSet::from([connect_id]),
        ended: BTreeSet::new(),
        opaque: BTreeMap::new(),
        events: Vec::new(),
        datagrams: Vec::new(),
        server_uni_seen: 0,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    assert_eq!(driver.wait_status(connect_id, deadline), 200);
    let session = SessionId::from_stream_id(connect_id).expect("session");

    let mut trigger = Vec::new();
    encode_datagram(session, b"go", &mut trigger).expect("datagram");
    driver
        .connection
        .send_datagram(&trigger)
        .expect("send trigger");

    let deadline = Instant::now() + Duration::from_secs(10);
    let received = loop {
        driver.poll();
        if let Some(value) = driver.datagrams.pop() {
            break value;
        }
        if Instant::now() > deadline {
            panic!("datagram timeout");
        }
    };
    assert_eq!(
        decode_datagram(session, &received).expect("decode"),
        b"server-datagram"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let wire = loop {
        driver.poll();
        if let Some(bytes) = driver
            .opaque
            .iter()
            .find(|(id, data)| **id & 0b11 == 3 && !data.is_empty())
            .map(|(_, data)| data.clone())
        {
            break bytes;
        }
        if Instant::now() > deadline {
            panic!("uni stream timeout");
        }
    };
    let (kind, session_id, consumed) = decode_stream_preamble(&wire).expect("preamble");
    assert_eq!(kind, StreamKind::Unidirectional);
    assert_eq!(session_id, session);
    assert_eq!(&wire[consumed..], b"server-uni");
    assert!(handler.polls.load(Ordering::SeqCst) >= 2);
}
