use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use silent_quic::cid::ConnectionId;
use silent_quic::connection::ConnectionEvent;
use silent_quic::error::{transport_error, Error};
use silent_quic::frame::{frame_type, Frame, Limits, ResetStreamAtFrame};
use silent_quic::transport_params::{self, TransportParameters};
use silent_quic::varint;
use silent_quic::Connection;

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
    (Arc::new(client), Arc::new(server))
}

fn cid(bytes: &[u8]) -> ConnectionId {
    ConnectionId::from_slice(bytes).expect("connection id")
}

fn parameters(reset_stream_at: bool) -> TransportParameters {
    TransportParameters {
        max_idle_timeout: Some(30_000),
        max_udp_payload_size: Some(1200),
        initial_max_data: Some(1_000_000),
        initial_max_stream_data_bidi_local: Some(1_000_000),
        initial_max_stream_data_bidi_remote: Some(1_000_000),
        initial_max_stream_data_uni: Some(1_000_000),
        initial_max_streams_bidi: Some(128),
        initial_max_streams_uni: Some(128),
        max_datagram_frame_size: Some(1200),
        reset_stream_at,
        ..TransportParameters::default()
    }
}

fn drive(client: &mut Connection, server: &mut Connection, rounds: usize) {
    for _ in 0..rounds {
        let mut progress = false;
        while let Some(datagram) = client.poll_transmit().expect("client tx") {
            server.receive(&datagram).expect("server rx");
            progress = true;
        }
        while let Some(datagram) = server.poll_transmit().expect("server tx") {
            client.receive(&datagram).expect("client rx");
            progress = true;
        }
        if !progress {
            break;
        }
    }
}

fn pair(
    client_parameters: TransportParameters,
    server_parameters: TransportParameters,
) -> (Connection, Connection) {
    let (client_config, server_config) = tls_configs();
    let initial_dcid = cid(&[9, 10, 11, 12]);
    let mut client = Connection::new_client(
        client_config,
        ServerName::try_from("localhost").expect("name").to_owned(),
        cid(&[1, 2, 3, 4]),
        initial_dcid,
        client_parameters,
    )
    .expect("client");
    let mut server = Connection::new_server(
        server_config,
        cid(&[5, 6, 7, 8]),
        initial_dcid,
        server_parameters,
    )
    .expect("server");
    drive(&mut client, &mut server, 40);
    assert_eq!(client.state(), silent_quic::State::Established);
    assert_eq!(server.state(), silent_quic::State::Established);
    (client, server)
}

fn has_event(connection: &mut Connection, predicate: impl Fn(&ConnectionEvent) -> bool) -> bool {
    let mut found = false;
    while let Some(event) = connection.poll_event() {
        if predicate(&event) {
            found = true;
        }
    }
    found
}

#[test]
fn frame_roundtrip_wire_and_errors() {
    let frame = Frame::ResetStreamAt(ResetStreamAtFrame {
        stream_id: 4,
        application_error_code: 7,
        final_size: 10,
        reliable_size: 3,
    });
    let encoded = frame.encode_to_vec().expect("encode");
    assert_eq!(encoded, [0x24, 4, 7, 10, 3]);
    let (decoded, consumed) = Frame::decode(&encoded, &Limits::default()).expect("decode");
    assert_eq!(consumed, encoded.len());
    assert_eq!(decoded, frame);
    assert_eq!(decoded.frame_type(), frame_type::RESET_STREAM_AT);
    assert!(decoded.is_ack_eliciting());

    for (final_size, reliable_size) in [(0, 0), (5, 5), (5, 0), (1 << 40, 1 << 39)] {
        let frame = Frame::ResetStreamAt(ResetStreamAtFrame {
            stream_id: (1 << 62) - 1,
            application_error_code: (1 << 62) - 1,
            final_size,
            reliable_size,
        });
        let encoded = frame.encode_to_vec().expect("encode");
        let (decoded, consumed) = Frame::decode(&encoded, &Limits::default()).expect("decode");
        assert_eq!(consumed, encoded.len());
        assert_eq!(decoded, frame);
    }

    let invalid = Frame::ResetStreamAt(ResetStreamAtFrame {
        stream_id: 1,
        application_error_code: 2,
        final_size: 3,
        reliable_size: 4,
    });
    assert!(invalid.encode_to_vec().is_err());

    let mut malformed = Vec::new();
    varint::encode(frame_type::RESET_STREAM_AT, &mut malformed).expect("type");
    varint::encode(1, &mut malformed).expect("stream");
    varint::encode(2, &mut malformed).expect("code");
    varint::encode(3, &mut malformed).expect("final");
    varint::encode(4, &mut malformed).expect("reliable");
    let error = Frame::decode(&malformed, &Limits::default()).unwrap_err();
    assert_eq!(
        error.transport_code(),
        transport_error::FRAME_ENCODING_ERROR
    );

    for length in 0..encoded.len() {
        assert!(Frame::decode(&encoded[..length], &Limits::default()).is_err());
    }
}

#[test]
fn transport_parameter_encode_decode_and_errors() {
    let parameters = TransportParameters {
        reset_stream_at: true,
        ..TransportParameters::default()
    };
    let encoded = parameters.encode_to_vec().expect("encode");
    let mut expected = Vec::new();
    varint::encode(transport_params::id::RESET_STREAM_AT, &mut expected).expect("id");
    varint::encode(0, &mut expected).expect("len");
    assert_eq!(encoded, expected);
    assert_eq!(
        TransportParameters::decode(&encoded).expect("decode"),
        parameters
    );
    assert!(!TransportParameters::default().reset_stream_at);

    let mut non_empty = Vec::new();
    varint::encode(transport_params::id::RESET_STREAM_AT, &mut non_empty).expect("id");
    varint::encode(1, &mut non_empty).expect("len");
    non_empty.push(0);
    let error = TransportParameters::decode(&non_empty).unwrap_err();
    assert_eq!(error, Error::InvalidTransportParameter("reset_stream_at"));
    assert_eq!(
        error.transport_code(),
        transport_error::TRANSPORT_PARAMETER_ERROR
    );

    let mut duplicate = Vec::new();
    duplicate.extend_from_slice(&encoded);
    duplicate.extend_from_slice(&encoded);
    assert_eq!(
        TransportParameters::decode(&duplicate),
        Err(Error::DuplicateTransportParameter(
            transport_params::id::RESET_STREAM_AT
        ))
    );
}

#[test]
fn transport_parameter_is_negotiated_between_peers() {
    let (client, server) = pair(parameters(true), parameters(true));
    assert!(
        client
            .peer_parameters()
            .expect("peer parameters")
            .reset_stream_at
    );
    assert!(
        server
            .peer_parameters()
            .expect("peer parameters")
            .reset_stream_at
    );
    assert!(client.local_parameters().reset_stream_at);
    assert!(server.local_parameters().reset_stream_at);
}

#[test]
fn send_reset_stream_at_requires_negotiation() {
    let (mut client, mut server) = pair(parameters(false), parameters(false));
    let id = client.open_bidi().expect("open");
    client.write_stream(id, b"data", false).expect("write");
    assert_eq!(
        client.reset_stream_at(id, 1, 2),
        Err(Error::ProtocolViolation("reset_stream_at не согласован"))
    );
    let _ = server.accept_bidi();
}

#[test]
fn reset_stream_at_delivers_prefix_and_discards_tail() {
    let (mut client, mut server) = pair(parameters(true), parameters(true));
    let id = client.open_bidi().expect("open");
    client
        .write_stream(id, b"abcdefghij", false)
        .expect("write");
    assert_eq!(
        client.reset_stream_at(id, 9, 11),
        Err(Error::StreamState("reliable_size больше final_size"))
    );
    client.reset_stream_at(id, 77, 4).expect("reset at");
    assert_eq!(
        client
            .stream(id)
            .expect("stream")
            .send()
            .expect("send")
            .reset_reliable_size(),
        Some(4)
    );
    drive(&mut client, &mut server, 10);
    assert!(has_event(&mut server, |event| matches!(
        event,
        ConnectionEvent::StreamResetAt {
            id: stream,
            code: 77,
            reliable_size: 4
        } if *stream == id
    )));
    let mut buf = [0u8; 16];
    let (len, fin) = server.read_stream(id, &mut buf).expect("read prefix");
    assert_eq!(len, 4);
    assert_eq!(&buf[..len], b"abcd");
    assert!(fin);
    assert_eq!(
        server.read_stream(id, &mut buf),
        Err(Error::StreamReset(77))
    );
}

#[test]
fn reset_stream_at_trims_already_received_and_reduces_limit() {
    let (mut client, mut server) = pair(parameters(true), parameters(true));
    let id = client.open_bidi().expect("open");
    client
        .write_stream(id, b"abcdefghij", false)
        .expect("write");
    drive(&mut client, &mut server, 10);
    assert_eq!(server.accept_bidi(), Some(id));
    client.reset_stream_at(id, 5, 8).expect("reset at first");
    drive(&mut client, &mut server, 10);
    client.reset_stream_at(id, 5, 3).expect("reset at lower");
    assert_eq!(
        client.reset_stream_at(id, 5, 4),
        Err(Error::StreamState("reliable_size увеличился"))
    );
    assert_eq!(
        client.reset_stream_at(id, 6, 3),
        Err(Error::StreamState("изменён код сброса потока"))
    );
    drive(&mut client, &mut server, 10);
    let mut buf = [0u8; 16];
    let (len, fin) = server.read_stream(id, &mut buf).expect("read prefix");
    assert_eq!(len, 3);
    assert_eq!(&buf[..len], b"abc");
    assert!(fin);
    assert_eq!(server.read_stream(id, &mut buf), Err(Error::StreamReset(5)));
}

#[test]
fn reset_stream_at_zero_reliable_size_is_reset() {
    let (mut client, mut server) = pair(parameters(true), parameters(true));
    let id = client.open_bidi().expect("open");
    client.write_stream(id, b"abc", false).expect("write");
    client.reset_stream_at(id, 12, 0).expect("reset at zero");
    drive(&mut client, &mut server, 10);
    assert!(has_event(&mut server, |event| matches!(
        event,
        ConnectionEvent::StreamResetAt {
            id: stream,
            code: 12,
            reliable_size: 0
        } if *stream == id
    )));
    let mut buf = [0u8; 8];
    assert_eq!(
        server.read_stream(id, &mut buf),
        Err(Error::StreamReset(12))
    );
}

#[test]
fn reset_stream_at_is_retransmitted_after_loss() {
    let (mut client, mut server) = pair(parameters(true), parameters(true));
    let id = client.open_bidi().expect("open");
    client.write_stream(id, b"abcdef", false).expect("write");
    client.reset_stream_at(id, 21, 3).expect("reset at");
    let lost = client.poll_transmit().expect("tx").expect("datagram");
    assert!(!lost.is_empty());
    let deadline = client.timeout().expect("pto armed");
    client.on_timeout(deadline);
    drive(&mut client, &mut server, 20);
    assert!(has_event(&mut server, |event| matches!(
        event,
        ConnectionEvent::StreamResetAt {
            id: stream,
            code: 21,
            reliable_size: 3
        } if *stream == id
    )));
    let mut buf = [0u8; 8];
    let (len, fin) = server.read_stream(id, &mut buf).expect("read prefix");
    assert_eq!(&buf[..len], b"abc");
    assert!(fin);
    assert_eq!(
        server.read_stream(id, &mut buf),
        Err(Error::StreamReset(21))
    );
}
