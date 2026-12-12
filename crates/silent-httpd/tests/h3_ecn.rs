use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use silent_h3::{
    Connection as H3Connection, ControlStream, Encoder, Field, Frame, FrameType, Http3Event,
    Limits as H3Limits, Settings,
};
use silent_httpd::{EcnConfig, Http3Server, Request, Response, Service};
use silent_io::{EcnCodepoint as IoEcnCodepoint, Runtime, UdpSocket as IoUdpSocket};
use silent_quic::frame::Direction;
use silent_quic::{
    Connection, ConnectionConfig, ConnectionEvent, ConnectionId, EcnCodepoint, EcnState, State,
    StreamId, TransportParameters,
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

fn start_server(ecn: EcnConfig) -> (SocketAddr, CertificateDer<'static>) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let acceptor = TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .unwrap();
    let certificate = cert.der().clone();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = Runtime::new().unwrap();
        let server = Http3Server::bind("127.0.0.1:0".parse().unwrap(), acceptor)
            .unwrap()
            .ecn(ecn);
        assert_eq!(server.ecn_enabled(), ecn.enabled());
        sender.send(server.local_addr()).unwrap();
        runtime
            .block_on(async move { server.serve(TestService).await })
            .unwrap()
            .unwrap();
    });
    (receiver.recv().unwrap(), certificate)
}

#[allow(deprecated)]
fn client_config(certificate: CertificateDer<'static>) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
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
    ConnectionId::from_slice(bytes).unwrap()
}

fn to_quic_ecn(codepoint: IoEcnCodepoint) -> EcnCodepoint {
    EcnCodepoint::from_bits(codepoint.bits())
}

fn to_io_ecn(codepoint: Option<EcnCodepoint>) -> IoEcnCodepoint {
    codepoint.map_or(IoEcnCodepoint::NotEct, |codepoint| {
        IoEcnCodepoint::from_bits(codepoint.bits())
    })
}

async fn flush(connection: &mut Connection, socket: &IoUdpSocket) {
    let now = Instant::now();
    while let Some((datagram, ecn, address)) =
        connection.poll_transmit_to_ecn_at(now).expect("transmit")
    {
        socket
            .send_to_ecn(&datagram, address, to_io_ecn(ecn))
            .await
            .expect("send");
    }
}

async fn receive_one(connection: &mut Connection, socket: &IoUdpSocket, buffer: &mut [u8]) {
    match silent_io::timeout(Duration::from_millis(50), socket.recv_from_ecn(buffer)).await {
        Ok(Ok((len, peer, ecn))) => connection
            .on_datagram_from_at_with_ecn(
                Instant::now(),
                peer,
                &buffer[..len],
                ecn.map(to_quic_ecn),
            )
            .expect("receive"),
        Ok(Err(error)) => panic!("{error}"),
        Err(silent_io::Error::TimedOut) => {}
        Err(error) => panic!("{error}"),
    }
}

async fn handshake(connection: &mut Connection, socket: &IoUdpSocket) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buffer = vec![0_u8; 65_535];
    while connection.state() != State::Established {
        connection.on_timeout(Instant::now());
        flush(connection, socket).await;
        if Instant::now() > deadline {
            panic!("handshake timeout: {:?}", connection.state());
        }
        receive_one(connection, socket, &mut buffer).await;
        while connection.poll_event().is_some() {}
    }
    flush(connection, socket).await;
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

async fn send_request(
    connection: &mut Connection,
    socket: &IoUdpSocket,
    path: &str,
) -> (u16, Vec<u8>) {
    let control = connection.open_uni().unwrap();
    let encoder = connection.open_uni().unwrap();
    let decoder = connection.open_uni().unwrap();
    let mut settings = Settings::new();
    settings.set_qpack_max_table_capacity(0).unwrap();
    settings.set_qpack_blocked_streams(0).unwrap();
    settings.set_h3_datagram(true).unwrap();
    settings.set_enable_connect_protocol(true).unwrap();
    let mut control_stream = ControlStream::new(H3Limits::default());
    control_stream.send_settings(&settings).unwrap();
    let mut control_data = vec![0x00_u8];
    control_data.extend_from_slice(&control_stream.take_outbound());
    write_stream(connection, control, &control_data, false);
    write_stream(connection, encoder, &[0x02], false);
    write_stream(connection, decoder, &[0x03], false);

    let stream = connection.open_bidi().unwrap();
    let mut encoder = Encoder::new(0);
    let fields = vec![
        Field::new(":method", "GET"),
        Field::new(":scheme", "https"),
        Field::new(":authority", "localhost"),
        Field::new(":path", path),
    ];
    let block = encoder.encode_field_section(stream.raw(), &fields).unwrap();
    let mut request = Vec::new();
    Frame::new(FrameType::Headers, block)
        .encode(&mut request)
        .unwrap();
    write_stream(connection, stream, &request, true);
    let request_id = stream.raw();

    let mut h3 = H3Connection::new(H3Limits::default());
    let mut tracked = BTreeSet::from([request_id]);
    let mut ended = BTreeSet::new();
    let mut status: Option<u16> = None;
    let mut body = Vec::new();
    let mut finished = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buffer = vec![0_u8; 65_535];
    let mut read_buffer = vec![0_u8; 16 * 1024];
    while !finished {
        connection.on_timeout(Instant::now());
        flush(connection, socket).await;
        while let Some(event) = connection.poll_event() {
            if let ConnectionEvent::StreamOpened {
                id,
                direction: Direction::Uni | Direction::Bidi,
            } = event
            {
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
                    h3.feed_stream(id, &read_buffer[..read], fin).unwrap()
                } else if fin {
                    h3.feed_stream(id, &[], true).unwrap()
                } else {
                    Vec::new()
                };
                for event in events {
                    match event {
                        Http3Event::Headers { stream_id, fields } if stream_id == request_id => {
                            for field in fields {
                                if field.name.as_slice() == b":status" {
                                    status = Some(
                                        String::from_utf8(field.value).unwrap().parse().unwrap(),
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
        receive_one(connection, socket, &mut buffer).await;
    }
    (status.expect("status"), body)
}

struct Outcome {
    state: State,
    ecn_enabled: bool,
    ecn_state: EcnState,
    ecn_total: u64,
    status: u16,
    body: Vec<u8>,
}

fn run_client(
    address: SocketAddr,
    certificate: CertificateDer<'static>,
    config: ConnectionConfig,
) -> Outcome {
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(async move {
            let socket = IoUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let mut connection = Connection::new_client_with_config(
                client_config(certificate),
                ServerName::try_from("localhost").unwrap(),
                cid(&[1, 2, 3, 4, 5, 6, 7, 8]),
                cid(&[9, 10, 11, 12, 13, 14, 15, 16]),
                client_parameters(),
                config,
            )
            .unwrap();
            connection.set_peer_address(address);
            handshake(&mut connection, &socket).await;
            let state = connection.state();
            let (status, body) = if state == State::Established {
                send_request(&mut connection, &socket, "/hello").await
            } else {
                (0, Vec::new())
            };
            Outcome {
                state,
                ecn_enabled: connection.ecn_enabled(),
                ecn_state: connection.ecn_state(),
                ecn_total: connection.ecn_counts().total(),
                status,
                body,
            }
        })
        .expect("client runtime")
}

#[test]
fn ecn_enabled_end_to_end_marks_and_validates() {
    let (address, certificate) = start_server(EcnConfig::Enabled);
    let outcome = run_client(
        address,
        certificate,
        ConnectionConfig {
            ecn: EcnConfig::Enabled,
            ..ConnectionConfig::default()
        },
    );
    assert_eq!(outcome.state, State::Established);
    assert!(outcome.ecn_enabled);
    assert_eq!(outcome.ecn_state, EcnState::Capable);
    assert!(outcome.ecn_total > 0);
    assert_eq!(outcome.status, 200);
    assert_eq!(outcome.body, b"hello h3");
}

#[test]
fn ecn_disabled_keeps_legacy_behaviour() {
    let (address, certificate) = start_server(EcnConfig::Disabled);
    let outcome = run_client(address, certificate, ConnectionConfig::default());
    assert_eq!(outcome.state, State::Established);
    assert!(!outcome.ecn_enabled);
    assert_eq!(outcome.ecn_state, EcnState::Disabled);
    assert_eq!(outcome.ecn_total, 0);
    assert_eq!(outcome.status, 200);
    assert_eq!(outcome.body, b"hello h3");
}

#[test]
fn ecn_path_bleaching_keeps_connection_alive() {
    let (address, certificate) = start_server(EcnConfig::Disabled);
    let outcome = run_client(
        address,
        certificate,
        ConnectionConfig {
            ecn: EcnConfig::Enabled,
            ..ConnectionConfig::default()
        },
    );
    assert_eq!(outcome.state, State::Established);
    assert!(outcome.ecn_enabled);
    assert_eq!(outcome.ecn_state, EcnState::Failed);
    assert_eq!(outcome.ecn_total, 0);
    assert_eq!(outcome.status, 200);
    assert_eq!(outcome.body, b"hello h3");
}
