use std::collections::{BTreeMap, BTreeSet};
use std::net::{SocketAddr, UdpSocket};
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
use silent_httpd::{Http3Server, Request, Response, Service, WebTransportConfig, WebTransportEcho};
use silent_io::Runtime;
use silent_quic::frame::Direction;
use silent_quic::{
    Connection, ConnectionEvent, ConnectionId, State, StreamId, TransportParameters,
};
use silent_tls::TlsAcceptor;
use silent_webtransport::{encode_datagram, encode_stream_preamble, SessionId, StreamKind};

struct TestService;

impl Service for TestService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/hello" => Response::text("hello h3"),
            _ => Response::not_found(),
        }
    }
}

fn start_server() -> (SocketAddr, CertificateDer<'static>) {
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
            .webtransport_with(Arc::new(WebTransportEcho), WebTransportConfig::any_origin());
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

fn handshake(connection: &mut Connection, socket: &UdpSocket) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buffer = [0_u8; 65_535];
    while connection.state() != State::Established {
        connection.on_timeout(Instant::now());
        while let Some(datagram) = connection.poll_transmit().unwrap() {
            socket.send(&datagram).unwrap();
        }
        if Instant::now() > deadline {
            panic!("handshake timeout: {:?}", connection.state());
        }
        match socket.recv(&mut buffer) {
            Ok(read) => connection.receive(&buffer[..read]).unwrap(),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => panic!("{error}"),
        }
        while connection.poll_event().is_some() {}
    }
    while let Some(datagram) = connection.poll_transmit().unwrap() {
        socket.send(&datagram).unwrap();
    }
}

fn write_stream(connection: &mut Connection, stream: StreamId, data: &[u8], fin: bool) {
    let mut offset = 0usize;
    while offset < data.len() {
        let result = connection
            .write_stream(stream, &data[offset..], fin)
            .unwrap();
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
}

impl Driver {
    fn poll(&mut self) {
        self.connection.on_timeout(Instant::now());
        while let Some(datagram) = self.connection.poll_transmit().unwrap() {
            self.socket.send(&datagram).unwrap();
        }
        while let Some(event) = self.connection.poll_event() {
            match event {
                ConnectionEvent::StreamOpened {
                    id,
                    direction: Direction::Uni | Direction::Bidi,
                }
                | ConnectionEvent::StreamReadable(id) => {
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
                } else {
                    let events = if read > 0 {
                        self.h3.feed_stream(id, &read_buffer[..read], fin).unwrap()
                    } else if fin {
                        self.h3.feed_stream(id, &[], true).unwrap()
                    } else {
                        Vec::new()
                    };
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
            Ok(read) => self.connection.receive(&datagram_buffer[..read]).unwrap(),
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
                                    .unwrap()
                                    .parse()
                                    .unwrap();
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

    fn wait_bytes(&mut self, stream_id: u64, deadline: Instant) -> Vec<u8> {
        loop {
            self.poll();
            if let Some(buffer) = self.opaque.get(&stream_id) {
                if !buffer.is_empty() {
                    return buffer.clone();
                }
            }
            if Instant::now() > deadline {
                panic!("stream timeout");
            }
        }
    }
}

#[test]
fn webtransport_over_udp_echoes_stream_and_datagram() {
    let (address, certificate) = start_server();
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();

    let mut connection = Connection::new_client(
        client_config(certificate),
        ServerName::try_from("localhost").unwrap(),
        cid(&[1, 2, 3, 4, 5, 6, 7, 8]),
        cid(&[9, 10, 11, 12, 13, 14, 15, 16]),
        client_parameters(),
    )
    .unwrap();
    handshake(&mut connection, &socket);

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
    write_stream(&mut connection, control, &control_data, false);
    write_stream(&mut connection, encoder, &[0x02], false);
    write_stream(&mut connection, decoder, &[0x03], false);

    let connect = connection.open_bidi().unwrap();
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
    let block = qpack.encode_field_section(connect_id, &fields).unwrap();
    let mut request = Vec::new();
    Frame::new(FrameType::Headers, block)
        .encode(&mut request)
        .unwrap();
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
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    assert_eq!(driver.wait_status(connect_id, deadline), 200);

    let data_stream = driver.connection.open_bidi().unwrap();
    let data_id = data_stream.raw();
    let session = SessionId::from_stream_id(connect_id).unwrap();
    let mut preamble = Vec::new();
    encode_stream_preamble(StreamKind::Bidirectional, session, &mut preamble).unwrap();
    preamble.extend_from_slice(b"hello");
    driver.opaque.insert(data_id, Vec::new());
    driver.tracked.insert(data_id);
    write_stream(&mut driver.connection, data_stream, &preamble, true);
    let reply = driver.wait_bytes(data_id, Instant::now() + Duration::from_secs(10));
    assert_eq!(reply, b"hello");

    let mut datagram = Vec::new();
    encode_datagram(session, b"ping", &mut datagram).unwrap();
    driver.connection.send_datagram(&datagram).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        driver.poll();
        if let Some(reply) = driver.datagrams.pop() {
            assert_eq!(
                silent_webtransport::decode_datagram(session, &reply).unwrap(),
                b"ping"
            );
            break;
        }
        if Instant::now() > deadline {
            panic!("datagram timeout");
        }
    }
}
