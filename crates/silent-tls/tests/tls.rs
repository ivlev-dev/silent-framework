use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use silent_tls::{ReadOutcome, TlsAcceptor};
use std::io::{Cursor, Read, Write};
use std::sync::Arc;

fn acceptor() -> (TlsAcceptor, rustls::pki_types::CertificateDer<'static>) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let acceptor = TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .unwrap();
    (acceptor, cert.der().clone())
}

fn client(
    certificate: rustls::pki_types::CertificateDer<'static>,
    alpn: &[&[u8]],
) -> ClientConnection {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    let mut config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|value| value.to_vec()).collect();
    ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").unwrap()).unwrap()
}

fn drain_client(client: &mut ClientConnection) -> Vec<u8> {
    let mut output = Vec::new();
    loop {
        let written = client.write_tls(&mut output).unwrap();
        if written == 0 {
            break;
        }
    }
    output
}

fn handshake(server: &mut silent_tls::TlsSession, client: &mut ClientConnection) {
    for _ in 0..32 {
        let server_output = server.take_output();
        if !server_output.is_empty() {
            client
                .read_tls(&mut Cursor::new(server_output.as_ref()))
                .unwrap();
            client.process_new_packets().unwrap();
        }
        let client_output = drain_client(client);
        if !client_output.is_empty() {
            server.feed(&client_output).unwrap();
        }
        if !server.is_handshaking() && !client.is_handshaking() {
            return;
        }
    }
    panic!("TLS handshake did not complete");
}

#[test]
fn handshake_and_echo() {
    let (acceptor, certificate) = acceptor();
    let mut server = acceptor.accept().unwrap();
    let mut client = client(certificate, &[]);
    handshake(&mut server, &mut client);

    server.write_plaintext(b"hello").unwrap();
    let output = server.take_output();
    client.read_tls(&mut Cursor::new(output.as_ref())).unwrap();
    client.process_new_packets().unwrap();
    let mut buffer = [0_u8; 16];
    let read = client.reader().read(&mut buffer).unwrap();
    assert_eq!(&buffer[..read], b"hello");

    client.writer().write_all(b"world").unwrap();
    let output = drain_client(&mut client);
    server.feed(&output).unwrap();
    let read = server.read_plaintext(&mut buffer).unwrap();
    assert_eq!(read, ReadOutcome::Data(5));
    assert_eq!(&buffer[..5], b"world");
}

#[test]
fn alpn_protocol_is_selected() {
    let (acceptor, certificate) = acceptor();
    let mut server = acceptor.with_alpn(&[b"h2", b"http/1.1"]).accept().unwrap();
    let mut client = client(certificate, &[b"h2"]);
    handshake(&mut server, &mut client);
    assert_eq!(client.alpn_protocol(), Some(&b"h2"[..]));
    assert_eq!(server.alpn_protocol(), Some(&b"h2"[..]));
}

#[test]
fn missing_private_key_is_reported() {
    let CertifiedKey { cert, .. } =
        generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let error = TlsAcceptor::from_pem(cert.pem().as_bytes(), b"").unwrap_err();
    assert!(matches!(error, silent_tls::TlsError::NoPrivateKey));
}

#[test]
fn read_without_data_is_would_block() {
    let (acceptor, certificate) = acceptor();
    let mut server = acceptor.accept().unwrap();
    let mut client = client(certificate, &[]);
    handshake(&mut server, &mut client);
    let mut buffer = [0_u8; 16];
    assert_eq!(
        server.read_plaintext(&mut buffer).unwrap(),
        ReadOutcome::WouldBlock
    );
}
