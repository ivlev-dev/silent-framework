use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use silent_quic::{
    ClientSessionCache, Connection, ConnectionId, ServerOptions, TransportParameters, ZeroRttPolicy,
};

#[derive(Debug)]
struct AcceptAny(rustls::crypto::CryptoProvider);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[allow(deprecated)]
fn tls_configs() -> (Arc<ClientConfig>, Arc<ServerConfig>) {
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("certificate");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let chain = vec![certified.cert.der().clone()];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let mut server = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("server versions")
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .expect("server certificate");
    server.alpn_protocols = vec![b"h3".to_vec()];
    let mut client = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("client versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny((*provider).clone())))
        .with_no_client_auth();
    client.alpn_protocols = vec![b"h3".to_vec()];
    client.enable_early_data = true;
    (Arc::new(client), Arc::new(server))
}

fn cid(bytes: &[u8]) -> ConnectionId {
    ConnectionId::from_slice(bytes).expect("connection id")
}

fn parameters() -> TransportParameters {
    TransportParameters {
        max_idle_timeout: Some(30_000),
        max_udp_payload_size: Some(1200),
        initial_max_data: Some(1_000_000),
        initial_max_stream_data_bidi_local: Some(1_000_000),
        initial_max_stream_data_bidi_remote: Some(1_000_000),
        initial_max_stream_data_uni: Some(1_000_000),
        initial_max_streams_bidi: Some(128),
        initial_max_streams_uni: Some(128),
        active_connection_id_limit: Some(4),
        max_datagram_frame_size: Some(1200),
        ..TransportParameters::default()
    }
}

fn limited_streams_parameters() -> TransportParameters {
    TransportParameters {
        initial_max_streams_bidi: Some(2),
        ..parameters()
    }
}

const CLIENT_ADDRESS: &str = "127.0.0.1:51000";
const SERVER_ADDRESS: &str = "127.0.0.1:4433";

fn addresses() -> (SocketAddr, SocketAddr) {
    (
        CLIENT_ADDRESS.parse().expect("client address"),
        SERVER_ADDRESS.parse().expect("server address"),
    )
}

fn client(
    config: &Arc<ClientConfig>,
    initial_dcid: ConnectionId,
    local_cid: ConnectionId,
) -> Connection {
    Connection::new_client(
        Arc::clone(config),
        ServerName::try_from("localhost")
            .expect("server name")
            .to_owned(),
        local_cid,
        initial_dcid,
        parameters(),
    )
    .expect("client")
}

fn server(
    config: &Arc<ServerConfig>,
    initial_dcid: ConnectionId,
    local_cid: ConnectionId,
    policy: ZeroRttPolicy,
) -> Connection {
    let (client_address, _) = addresses();
    Connection::new_server_with_options(
        Arc::clone(config),
        local_cid,
        initial_dcid,
        parameters(),
        ServerOptions::default()
            .zero_rtt(policy)
            .with_peer_address(client_address),
    )
    .expect("server")
}

fn drive(
    client: &mut Connection,
    server: &mut Connection,
    rounds: usize,
) -> silent_quic::Result<()> {
    let (client_address, server_address) = addresses();
    let start = Instant::now();
    for round in 0..rounds {
        let now = start + Duration::from_millis(round as u64 * 20);
        while let Some(datagram) = client.poll_transmit_at(now)? {
            server.receive_from_at(now, &datagram, client_address)?;
        }
        while let Some(datagram) = server.poll_transmit_at(now)? {
            client.receive_from_at(now, &datagram, server_address)?;
        }
    }
    Ok(())
}

fn handshake(
    client_config: &Arc<ClientConfig>,
    server_config: &Arc<ServerConfig>,
    policy: ZeroRttPolicy,
) -> (Connection, Connection) {
    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut client = client(client_config, initial_dcid, cid(&[1, 2, 3, 4]));
    let mut server = server(server_config, initial_dcid, cid(&[5, 6, 7, 8]), policy);
    drive(&mut client, &mut server, 80).expect("handshake");
    (client, server)
}

fn capture_first_flight(client: &mut Connection) -> Vec<Vec<u8>> {
    let mut datagrams = Vec::new();
    let now = Instant::now();
    while let Some(datagram) = client.poll_transmit_at(now).expect("transmit") {
        datagrams.push(datagram);
    }
    datagrams
}

fn feed(server: &mut Connection, datagrams: &[Vec<u8>], now: Instant) -> silent_quic::Result<()> {
    let (client_address, _) = addresses();
    for datagram in datagrams {
        server.receive_from_at(now, datagram, client_address)?;
    }
    Ok(())
}

#[test]
fn resumed_get_is_accepted_in_zero_rtt() {
    let (client_config, server_config) = tls_configs();
    let (first_client, _first_server) =
        handshake(&client_config, &server_config, ZeroRttPolicy::Allow);
    let cache = ClientSessionCache::default();
    first_client
        .save_session(&cache, b"h3")
        .expect("save session");
    assert_eq!(cache.len(), 1);

    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut resumed = client(&client_config, initial_dcid, cid(&[0x11, 0x12, 0x13, 0x14]));
    assert!(resumed.zero_rtt_capable());
    assert!(resumed
        .resume_early_data(&cache, b"h3")
        .expect("resume early data"));
    assert!(resumed.early_data_available());

    let id = resumed.open_bidi().expect("stream");
    resumed
        .write_stream(id, b"GET / HTTP/3", true)
        .expect("early write");
    let mut resumed_server = server(
        &server_config,
        initial_dcid,
        cid(&[0x31, 0x32, 0x33, 0x34]),
        ZeroRttPolicy::Allow,
    );
    drive(&mut resumed, &mut resumed_server, 80).expect("resume handshake");

    assert_eq!(resumed.early_data_accepted(), Some(true));
    assert!(resumed.early_data_sent());
    assert!(resumed_server.early_data_received());
    assert_eq!(resumed_server.accept_bidi(), Some(id));
    assert!(resumed_server.is_early_stream(id));
    let mut buffer = [0_u8; 32];
    let (len, fin) = resumed_server
        .read_stream(id, &mut buffer)
        .expect("read early stream");
    assert_eq!(&buffer[..len], b"GET / HTTP/3");
    assert!(fin);
}

#[test]
fn disabled_server_ignores_early_data_and_finishes_handshake() {
    let (client_config, server_config) = tls_configs();
    let (first_client, _first_server) =
        handshake(&client_config, &server_config, ZeroRttPolicy::Allow);
    let cache = ClientSessionCache::default();
    first_client
        .save_session(&cache, b"h3")
        .expect("save session");

    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut resumed = client(&client_config, initial_dcid, cid(&[0x11, 0x12, 0x13, 0x14]));
    assert!(resumed
        .resume_early_data(&cache, b"h3")
        .expect("resume early data"));
    let id = resumed.open_bidi().expect("stream");
    resumed
        .write_stream(id, b"early", true)
        .expect("early write");
    let mut resumed_server = server(
        &server_config,
        initial_dcid,
        cid(&[0x31, 0x32, 0x33, 0x34]),
        ZeroRttPolicy::Disabled,
    );
    drive(&mut resumed, &mut resumed_server, 160).expect("handshake");

    assert_eq!(resumed.early_data_accepted(), Some(false));
    assert!(!resumed_server.early_data_received());
    if let Some(stream) = resumed_server.accept_bidi() {
        assert_eq!(stream, id);
        assert!(!resumed_server.is_early_stream(stream));
    }
}

#[test]
fn safe_methods_only_exposes_early_streams_for_application_checks() {
    assert!(ZeroRttPolicy::SafeMethodsOnly.accepts(true));
    assert!(!ZeroRttPolicy::SafeMethodsOnly.accepts(false));
    assert!(ZeroRttPolicy::Allow.accepts(false));
    assert!(!ZeroRttPolicy::Disabled.accepts(true));

    let (client_config, server_config) = tls_configs();
    let (first_client, _first_server) = handshake(
        &client_config,
        &server_config,
        ZeroRttPolicy::SafeMethodsOnly,
    );
    let cache = ClientSessionCache::default();
    first_client
        .save_session(&cache, b"h3")
        .expect("save session");

    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut resumed = client(&client_config, initial_dcid, cid(&[0x11, 0x12, 0x13, 0x14]));
    assert!(resumed
        .resume_early_data(&cache, b"h3")
        .expect("resume early data"));
    let id = resumed.open_bidi().expect("stream");
    resumed
        .write_stream(id, b"GET /", true)
        .expect("early write");
    let mut resumed_server = server(
        &server_config,
        initial_dcid,
        cid(&[0x31, 0x32, 0x33, 0x34]),
        ZeroRttPolicy::SafeMethodsOnly,
    );
    drive(&mut resumed, &mut resumed_server, 80).expect("handshake");

    assert_eq!(resumed.early_data_accepted(), Some(true));
    assert_eq!(resumed_server.accept_bidi(), Some(id));
    assert!(resumed_server.is_early_stream(id));
    assert!(resumed_server.early_data_allowed_for(true));
    assert!(!resumed_server.early_data_allowed_for(false));
}

#[test]
fn allow_accepts_early_data_for_any_request() {
    let (client_config, server_config) = tls_configs();
    let (first_client, _first_server) =
        handshake(&client_config, &server_config, ZeroRttPolicy::Allow);
    let cache = ClientSessionCache::default();
    first_client
        .save_session(&cache, b"h3")
        .expect("save session");

    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut resumed = client(&client_config, initial_dcid, cid(&[0x11, 0x12, 0x13, 0x14]));
    assert!(resumed
        .resume_early_data(&cache, b"h3")
        .expect("resume early data"));
    let id = resumed.open_bidi().expect("stream");
    resumed
        .write_stream(id, b"POST /", true)
        .expect("early write");
    let mut resumed_server = server(
        &server_config,
        initial_dcid,
        cid(&[0x31, 0x32, 0x33, 0x34]),
        ZeroRttPolicy::Allow,
    );
    drive(&mut resumed, &mut resumed_server, 80).expect("handshake");

    assert_eq!(resumed.early_data_accepted(), Some(true));
    assert_eq!(resumed_server.accept_bidi(), Some(id));
    assert!(resumed_server.is_early_stream(id));
    assert!(resumed_server.early_data_allowed_for(false));
}

#[test]
fn replayed_ticket_is_rejected() {
    let (client_config, server_config) = tls_configs();
    let (first_client, _first_server) =
        handshake(&client_config, &server_config, ZeroRttPolicy::Allow);
    let cache = ClientSessionCache::default();
    first_client
        .save_session(&cache, b"h3")
        .expect("save session");

    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut resumed = client(&client_config, initial_dcid, cid(&[0x11, 0x12, 0x13, 0x14]));
    assert!(resumed
        .resume_early_data(&cache, b"h3")
        .expect("resume early data"));
    let id = resumed.open_bidi().expect("stream");
    resumed
        .write_stream(id, b"GET /", true)
        .expect("early write");
    let flight = capture_first_flight(&mut resumed);
    assert!(flight.len() >= 2, "ожидались Initial и 0-RTT");

    let now = Instant::now();
    let mut first_server = server(
        &server_config,
        initial_dcid,
        cid(&[0x31, 0x32, 0x33, 0x34]),
        ZeroRttPolicy::Allow,
    );
    feed(&mut first_server, &flight, now).expect("first server");
    assert!(first_server.early_data_received());
    assert!(first_server.accept_bidi().is_some());

    let mut replay_server = server(
        &server_config,
        initial_dcid,
        cid(&[0x31, 0x32, 0x33, 0x34]),
        ZeroRttPolicy::Allow,
    );
    feed(&mut replay_server, &flight, now).expect("replay server");
    assert!(!replay_server.early_data_received());
    assert_eq!(replay_server.accept_bidi(), None);
}

#[test]
fn lowered_transport_parameters_after_early_data_are_a_violation() {
    let (client_config, server_config) = tls_configs();
    let (first_client, _first_server) =
        handshake(&client_config, &server_config, ZeroRttPolicy::Allow);
    let cache = ClientSessionCache::default();
    first_client
        .save_session(&cache, b"h3")
        .expect("save session");

    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut resumed = client(&client_config, initial_dcid, cid(&[0x11, 0x12, 0x13, 0x14]));
    assert!(resumed
        .resume_early_data(&cache, b"h3")
        .expect("resume early data"));
    let id = resumed.open_bidi().expect("stream");
    resumed
        .write_stream(id, b"GET /", true)
        .expect("early write");
    let (client_address, server_address) = addresses();
    let mut resumed_server = Connection::new_server_with_options(
        Arc::clone(&server_config),
        cid(&[0x31, 0x32, 0x33, 0x34]),
        initial_dcid,
        limited_streams_parameters(),
        ServerOptions::default()
            .zero_rtt(ZeroRttPolicy::Allow)
            .with_peer_address(client_address),
    )
    .expect("server");

    let start = Instant::now();
    let mut violation = None;
    for round in 0..80 {
        let now = start + Duration::from_millis(round * 20);
        while let Some(datagram) = resumed.poll_transmit_at(now).expect("client tx") {
            if let Err(error) = resumed_server.receive_from_at(now, &datagram, client_address) {
                violation = Some(error);
                break;
            }
        }
        if violation.is_some() {
            break;
        }
        while let Some(datagram) = resumed_server.poll_transmit_at(now).expect("server tx") {
            if let Err(error) = resumed.receive_from_at(now, &datagram, server_address) {
                violation = Some(error);
                break;
            }
        }
        if violation.is_some() {
            break;
        }
    }
    assert_eq!(
        violation,
        Some(silent_quic::Error::ProtocolViolation(
            "сервер снизил transport parameter после 0-RTT"
        ))
    );
}

#[test]
fn alpn_mismatch_does_not_enable_early_data() {
    let (client_config, server_config) = tls_configs();
    let (first_client, _first_server) =
        handshake(&client_config, &server_config, ZeroRttPolicy::Allow);
    let cache = ClientSessionCache::default();
    first_client
        .save_session(&cache, b"h3")
        .expect("save session");

    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut resumed = client(&client_config, initial_dcid, cid(&[0x11, 0x12, 0x13, 0x14]));
    assert!(!resumed
        .resume_early_data(&cache, b"h3-29")
        .expect("resume with other alpn"));
    assert!(!resumed.early_data_available());
    assert_eq!(cache.len(), 1);
    assert!(cache.take("localhost", b"h3", Instant::now()).is_some());
}

#[test]
fn session_cache_is_bounded_and_single_use() {
    let cache = ClientSessionCache::new(2);
    let now = Instant::now();
    assert!(cache.insert("a.example", b"h3", parameters(), now));
    assert!(cache.insert("b.example", b"h3", parameters(), now));
    assert!(cache.insert("c.example", b"h3", parameters(), now));
    assert_eq!(cache.len(), 2);
    assert!(cache.take("a.example", b"h3", now).is_none());
    assert!(cache.take("b.example", b"h3", now).is_some());
    assert!(cache.take("b.example", b"h3", now).is_none());
}

#[test]
fn zero_rtt_keys_are_unavailable_without_a_ticket() {
    let (client_config, server_config) = tls_configs();
    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut client = client(&client_config, initial_dcid, cid(&[1, 2, 3, 4]));
    assert!(!client.zero_rtt_capable());
    let cache = ClientSessionCache::default();
    assert!(!client
        .resume_early_data(&cache, b"h3")
        .expect("no cached session"));
    let mut server = server(
        &server_config,
        initial_dcid,
        cid(&[5, 6, 7, 8]),
        ZeroRttPolicy::Allow,
    );
    drive(&mut client, &mut server, 80).expect("handshake");
    assert_eq!(client.early_data_accepted(), Some(false));
}
