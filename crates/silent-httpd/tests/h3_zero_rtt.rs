use std::collections::BTreeSet;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rcgen::generate_simple_self_signed;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use silent_h3::{
    Connection as H3Connection, ControlStream, Encoder, Field, Frame, FrameType, Http3Event,
    Limits as H3Limits, Settings,
};
use silent_httpd::{Http3Server, Request, Response, Service};
use silent_io::Runtime;
use silent_quic::{
    ClientSessionCache, Connection, ConnectionEvent, ConnectionId, State, StreamId,
    TransportParameters, ZeroRttPolicy,
};
use silent_tls::TlsAcceptor;

struct TestService;

impl Service for TestService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/hello" => Response::text("hello h3"),
            _ => Response::not_found(),
        }
    }
}

fn acceptor() -> (TlsAcceptor, CertificateDer<'static>) {
    let certified =
        generate_simple_self_signed(vec!["localhost".to_string()]).expect("certificate");
    let certificate = certified.cert.der().clone();
    let acceptor = TlsAcceptor::from_pem(
        certified.cert.pem().as_bytes(),
        certified.signing_key.serialize_pem().as_bytes(),
    )
    .expect("acceptor");
    (acceptor, certificate)
}

fn start_server(acceptor: TlsAcceptor, policy: ZeroRttPolicy) -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = Http3Server::bind("127.0.0.1:0".parse().expect("address"), acceptor)
            .expect("bind")
            .zero_rtt(policy);
        sender.send(server.local_addr()).expect("address");
        runtime
            .block_on(async move { server.serve(TestService).await })
            .expect("serve")
            .expect("server");
    });
    receiver.recv().expect("server address")
}

#[allow(deprecated)]
fn client_config(certificate: CertificateDer<'static>) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).expect("root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h3".to_vec()];
    config.enable_early_data = true;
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
    ConnectionId::from_slice(bytes).expect("connection id")
}

fn unique_cid() -> ConnectionId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let value = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut bytes = value.to_be_bytes();
    bytes[0] = 0x80;
    cid(&bytes)
}

fn client_socket() -> UdpSocket {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let value = NEXT.fetch_add(1, Ordering::Relaxed);
    let port = 30_000 + (value % 20_000) as u16;
    UdpSocket::bind(("127.0.0.1", port))
        .or_else(|_| UdpSocket::bind("127.0.0.1:0"))
        .expect("client socket")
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

fn open_h3(connection: &mut Connection) {
    let control = connection.open_uni().expect("control");
    let encoder = connection.open_uni().expect("encoder");
    let decoder = connection.open_uni().expect("decoder");
    let mut settings = Settings::new();
    settings.set_qpack_max_table_capacity(0).expect("capacity");
    settings.set_qpack_blocked_streams(0).expect("blocked");
    settings.set_h3_datagram(true).expect("datagram");
    settings.set_enable_connect_protocol(true).expect("connect");
    let mut control_stream = ControlStream::new(H3Limits::default());
    control_stream.send_settings(&settings).expect("settings");
    let mut control_data = vec![0x00_u8];
    control_data.extend_from_slice(&control_stream.take_outbound());
    write_stream(connection, control, &control_data, false);
    write_stream(connection, encoder, &[0x02], false);
    write_stream(connection, decoder, &[0x03], false);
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

fn queue_request(connection: &mut Connection, method: &str, path: &str) -> u64 {
    let stream = connection.open_bidi().expect("request stream");
    let mut encoder = Encoder::new(0);
    let fields = vec![
        Field::new(":method", method),
        Field::new(":scheme", "https"),
        Field::new(":authority", "localhost"),
        Field::new(":path", path),
    ];
    let block = encoder
        .encode_field_section(stream.raw(), &fields)
        .expect("encode");
    let mut request = Vec::new();
    Frame::new(FrameType::Headers, block)
        .encode(&mut request)
        .expect("frame");
    write_stream(connection, stream, &request, true);
    stream.raw()
}

fn await_response(
    connection: &mut Connection,
    socket: &UdpSocket,
    request_id: u64,
) -> (u16, Vec<u8>) {
    let mut h3 = H3Connection::new(H3Limits::default());
    let mut tracked = BTreeSet::from([request_id]);
    let mut ended = BTreeSet::new();
    let mut status: Option<u16> = None;
    let mut body = Vec::new();
    let mut finished = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buffer = [0_u8; 65_535];
    let mut read_buffer = [0_u8; 16 * 1024];
    while !finished {
        connection.on_timeout(Instant::now());
        while let Some(datagram) = connection.poll_transmit().expect("transmit") {
            socket.send(&datagram).expect("send");
        }
        while let Some(event) = connection.poll_event() {
            if let ConnectionEvent::StreamOpened { id, .. } = event {
                tracked.insert(id.raw());
            }
        }
        for id in tracked.clone() {
            if ended.contains(&id) {
                continue;
            }
            loop {
                let (read, fin) =
                    match connection.read_stream(StreamId::from_raw(id), &mut read_buffer) {
                        Ok(result) => result,
                        Err(silent_quic::Error::StreamReset(_)) => {
                            ended.insert(id);
                            if id == request_id {
                                finished = true;
                            }
                            break;
                        }
                        Err(error) => panic!("{error}"),
                    };
                let events = if read > 0 {
                    h3.feed_stream(id, &read_buffer[..read], fin).expect("feed")
                } else if fin {
                    h3.feed_stream(id, &[], true).expect("feed")
                } else {
                    Vec::new()
                };
                for event in events {
                    match event {
                        Http3Event::Headers { stream_id, fields } if stream_id == request_id => {
                            for field in fields {
                                if field.name.as_slice() == b":status" {
                                    status = Some(
                                        String::from_utf8(field.value)
                                            .expect("status")
                                            .parse()
                                            .expect("code"),
                                    );
                                }
                            }
                        }
                        Http3Event::Data { stream_id, data } if stream_id == request_id => {
                            body.extend_from_slice(&data);
                        }
                        Http3Event::StreamEnded { stream_id } if stream_id == request_id => {
                            finished = true;
                        }
                        _ => {}
                    }
                }
                if fin {
                    ended.insert(id);
                    break;
                }
                if read == 0 {
                    break;
                }
            }
        }
        if finished {
            break;
        }
        if Instant::now() > deadline {
            panic!("response timeout: status={status:?} body={body:?}");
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
    }
    (status.expect("status"), body)
}

fn exchange(
    address: SocketAddr,
    config: &Arc<ClientConfig>,
    method: &str,
    path: &str,
    resume: Option<&ClientSessionCache>,
    save: Option<&ClientSessionCache>,
) -> (u16, Vec<u8>, Option<bool>, State) {
    let socket = client_socket();
    socket.connect(address).expect("connect");
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("timeout");
    let mut connection = Connection::new_client(
        Arc::clone(config),
        ServerName::try_from("localhost").expect("name"),
        unique_cid(),
        unique_cid(),
        client_parameters(),
    )
    .expect("client");
    let early = resume.is_some();
    if let Some(cache) = resume {
        let resumed = connection.resume_early_data(cache, b"h3").expect("resume");
        assert!(resumed, "ожидалась 0-RTT сессия");
    }
    if early {
        open_h3(&mut connection);
    } else {
        handshake(&mut connection, &socket);
        open_h3(&mut connection);
    }
    let request_id = queue_request(&mut connection, method, path);
    let (status, body) = await_response(&mut connection, &socket, request_id);
    let accepted = connection.early_data_accepted();
    let state = connection.state();
    if state == State::Established {
        let mut buffer = [0_u8; 65_535];
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            match socket.recv(&mut buffer) {
                Ok(read) => connection.receive(&buffer[..read]).expect("drain"),
                Err(_) => break,
            }
        }
        if let Some(cache) = save {
            connection.save_session(cache, b"h3").expect("save session");
        }
        connection.close(0, b"done".to_vec());
        for _ in 0..3 {
            while let Some(datagram) = connection.poll_transmit().expect("close transmit") {
                socket.send(&datagram).expect("close send");
            }
        }
    }
    (status, body, accepted, state)
}

#[test]
fn safe_methods_get_is_served_from_zero_rtt() {
    let (acceptor, certificate) = acceptor();
    let address = start_server(acceptor, ZeroRttPolicy::SafeMethodsOnly);
    let config = client_config(certificate);
    let cache = ClientSessionCache::default();
    let (status, body, _, state) = exchange(address, &config, "GET", "/hello", None, Some(&cache));
    assert_eq!(state, State::Established);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello h3");

    let (status, body, accepted, state) =
        exchange(address, &config, "GET", "/hello", Some(&cache), None);
    assert_eq!(state, State::Established);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello h3");
    assert_eq!(accepted, Some(true));
}

#[test]
fn safe_methods_post_over_zero_rtt_gets_425() {
    let (acceptor, certificate) = acceptor();
    let address = start_server(acceptor, ZeroRttPolicy::SafeMethodsOnly);
    let config = client_config(certificate);
    let cache = ClientSessionCache::default();
    let (status, body, _, _) = exchange(address, &config, "GET", "/hello", None, Some(&cache));
    assert_eq!(status, 200);
    assert_eq!(body, b"hello h3");

    let (status, _, accepted, state) =
        exchange(address, &config, "POST", "/hello", Some(&cache), None);
    assert_eq!(state, State::Established);
    assert_eq!(status, 425);
    assert_eq!(accepted, Some(true));
}

#[test]
fn disabled_server_rejects_early_data_and_serves_after_handshake() {
    let (acceptor, certificate) = acceptor();
    let enabled = start_server(acceptor.clone(), ZeroRttPolicy::SafeMethodsOnly);
    let disabled = start_server(acceptor, ZeroRttPolicy::Disabled);
    let config = client_config(certificate);
    let cache = ClientSessionCache::default();
    let (status, body, _, _) = exchange(enabled, &config, "GET", "/hello", None, Some(&cache));
    assert_eq!(status, 200);
    assert_eq!(body, b"hello h3");

    let (status, body, accepted, state) =
        exchange(disabled, &config, "GET", "/hello", Some(&cache), None);
    assert_eq!(state, State::Established);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello h3");
    assert_eq!(accepted, Some(false));
}

#[test]
fn allow_serves_post_over_zero_rtt() {
    let (acceptor, certificate) = acceptor();
    let address = start_server(acceptor, ZeroRttPolicy::Allow);
    let config = client_config(certificate);
    let cache = ClientSessionCache::default();
    let (status, body, _, _) = exchange(address, &config, "GET", "/hello", None, Some(&cache));
    assert_eq!(status, 200);
    assert_eq!(body, b"hello h3");

    let (status, body, accepted, state) =
        exchange(address, &config, "POST", "/hello", Some(&cache), None);
    assert_eq!(state, State::Established);
    assert_eq!(status, 200);
    assert_eq!(body, b"hello h3");
    assert_eq!(accepted, Some(true));
}
