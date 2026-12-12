use rcgen::{
    generate_simple_self_signed, BasicConstraints, CertificateParams, CertifiedIssuer,
    CertifiedKey, DnType, IsCa, KeyPair, KeyUsagePurpose,
};
use silent_tls::{
    ClientAuth, ReadOutcome, TlsAcceptor, TlsClientSession, TlsConnector, TlsError, TlsSession,
};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(10);

struct TestCa {
    issuer: CertifiedIssuer<'static, KeyPair>,
    pem: String,
}

impl TestCa {
    fn new(common_name: &str) -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().unwrap();
        let issuer = CertifiedIssuer::self_signed(params, key).unwrap();
        let pem = issuer.pem();
        Self { issuer, pem }
    }

    fn issue_client(&self) -> (String, String) {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params
            .distinguished_name
            .push(DnType::CommonName, "silent-tls-client");
        let key = KeyPair::generate().unwrap();
        let certificate = params.signed_by(&key, &*self.issuer).unwrap();
        (certificate.pem(), key.serialize_pem())
    }
}

fn server_acceptor() -> TlsAcceptor {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .unwrap()
}

fn client_connector(credentials: &(String, String)) -> TlsConnector {
    TlsConnector::insecure_for_tests()
        .with_client_auth(credentials.0.as_bytes(), credentials.1.as_bytes())
        .unwrap()
}

fn spawn_server(
    acceptor: TlsAcceptor,
    handler: impl FnOnce(&mut TlsSession, &mut TcpStream) + Send + 'static,
) -> (u16, JoinHandle<Option<TlsError>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let thread = std::thread::spawn(move || -> Option<TlsError> {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
        let mut session = match acceptor.accept() {
            Ok(session) => session,
            Err(error) => return Some(error),
        };
        if let Err(error) = server_handshake(&mut session, &mut stream) {
            flush_server(&mut session, &mut stream).ok();
            return Some(error);
        }
        handler(&mut session, &mut stream);
        None
    });
    (port, thread)
}

fn connect(
    connector: &TlsConnector,
    port: u16,
    server_name: &str,
) -> Result<(TlsClientSession, TcpStream), TlsError> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut session = connector.connect(server_name)?;
    session.handshake_blocking(&mut stream)?;
    Ok((session, stream))
}

fn flush_server(session: &mut TlsSession, stream: &mut TcpStream) -> io::Result<()> {
    loop {
        let output = session.take_output();
        if output.is_empty() {
            return Ok(());
        }
        stream.write_all(&output)?;
        stream.flush()?;
    }
}

fn server_handshake(session: &mut TlsSession, stream: &mut TcpStream) -> Result<(), TlsError> {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        flush_server(session, stream)?;
        if !session.is_handshaking() {
            return Ok(());
        }
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            session.feed_eof()?;
            flush_server(session, stream)?;
            return if session.is_handshaking() {
                Err(TlsError::HandshakeIncomplete)
            } else {
                Ok(())
            };
        }
        if let Err(error) = session.feed(&buffer[..read]) {
            flush_server(session, stream).ok();
            return Err(error);
        }
    }
}

fn server_read(
    session: &mut TlsSession,
    stream: &mut TcpStream,
    output: &mut [u8],
) -> Result<usize, TlsError> {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match session.read_plaintext(output)? {
            ReadOutcome::Data(read) => return Ok(read),
            ReadOutcome::Closed => return Ok(0),
            ReadOutcome::WouldBlock => {}
        }
        flush_server(session, stream)?;
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            session.feed_eof()?;
            flush_server(session, stream)?;
            return match session.read_plaintext(output)? {
                ReadOutcome::Data(read) => Ok(read),
                ReadOutcome::Closed | ReadOutcome::WouldBlock => Ok(0),
            };
        }
        session.feed(&buffer[..read])?;
    }
}

fn read_request(session: &mut TlsSession, stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = server_read(session, stream, &mut buffer).unwrap();
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
    }
    String::from_utf8(request).unwrap()
}

fn read_response(client: &mut TlsClientSession, stream: &mut TcpStream) -> Vec<u8> {
    let mut response = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        match client.read_blocking(stream, &mut buffer).unwrap() {
            ReadOutcome::Data(read) => response.extend_from_slice(&buffer[..read]),
            ReadOutcome::Closed => return response,
            ReadOutcome::WouldBlock => panic!("read_blocking вернул WouldBlock"),
        }
    }
}

#[test]
fn required_accepts_valid_client_certificate() {
    let ca = TestCa::new("silent-tls-test-ca");
    let acceptor = server_acceptor()
        .with_client_auth(ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap();
    let (port, server) = spawn_server(acceptor, |session, stream| {
        assert_eq!(session.client_auth_mode(), ClientAuth::Required);
        assert!(session.peer_verified());
        assert!(session.peer_certificates().is_some());
        assert!(session
            .peer_certificate_der()
            .is_some_and(|certificate| !certificate.is_empty()));

        let request = read_request(session, stream);
        assert!(request.starts_with("GET / HTTP/1.1\r\n"));
        assert!(request.contains("Host: localhost\r\n"));

        session
            .write_plaintext(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
        session.close().unwrap();
        flush_server(session, stream).unwrap();
    });

    let credentials = ca.issue_client();
    let connector = client_connector(&credentials);
    let (mut client, mut stream) = connect(&connector, port, "localhost").unwrap();

    client
        .write_blocking(
            &mut stream,
            b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .unwrap();

    let response = read_response(&mut client, &mut stream);
    assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
    assert!(response.ends_with(b"\r\n\r\nok"));
    assert!(server.join().unwrap().is_none());
}

#[test]
fn required_rejects_client_without_certificate() {
    let ca = TestCa::new("silent-tls-test-ca");
    let acceptor = server_acceptor()
        .with_client_auth(ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap();
    let (port, server) = spawn_server(acceptor, |_, _| panic!("handler не должен вызываться"));

    let connector = TlsConnector::insecure_for_tests();
    let (mut client, mut stream) = connect(&connector, port, "localhost")
        .expect("клиентская часть TLS 1.3 handshake завершается до ответа сервера");
    let mut buffer = [0_u8; 16];
    let error = client
        .read_blocking(&mut stream, &mut buffer)
        .expect_err("сервер должен прислать alert об отсутствии сертификата");
    assert!(
        matches!(error, TlsError::Rustls(_)),
        "неожиданная ошибка: {error:?}"
    );

    let server_error = server
        .join()
        .unwrap()
        .expect("сервер должен сообщить об ошибке");
    assert!(
        matches!(server_error, TlsError::ClientCertificateRequired),
        "неожиданная ошибка сервера: {server_error:?}"
    );
}

#[test]
fn required_rejects_certificate_from_foreign_ca() {
    let trusted = TestCa::new("silent-tls-trusted-ca");
    let foreign = TestCa::new("silent-tls-foreign-ca");
    let acceptor = server_acceptor()
        .with_client_auth(trusted.pem.as_bytes(), ClientAuth::Required)
        .unwrap();
    let (port, server) = spawn_server(acceptor, |_, _| panic!("handler не должен вызываться"));

    let credentials = foreign.issue_client();
    let connector = client_connector(&credentials);
    let (mut client, mut stream) = connect(&connector, port, "localhost")
        .expect("клиентская часть TLS 1.3 handshake завершается до ответа сервера");
    let mut buffer = [0_u8; 16];
    let error = client
        .read_blocking(&mut stream, &mut buffer)
        .expect_err("сервер должен отклонить сертификат чужого CA");
    assert!(
        matches!(error, TlsError::Rustls(_)),
        "неожиданная ошибка: {error:?}"
    );

    let server_error = server
        .join()
        .unwrap()
        .expect("сервер должен сообщить об ошибке");
    assert!(
        matches!(server_error, TlsError::ClientCertificate(_)),
        "неожиданная ошибка сервера: {server_error:?}"
    );
}

#[test]
fn optional_allows_client_without_certificate() {
    let ca = TestCa::new("silent-tls-test-ca");
    let acceptor = server_acceptor().with_client_ca(ca.pem.as_bytes()).unwrap();
    let (port, server) = spawn_server(acceptor, |session, _| {
        assert_eq!(session.client_auth_mode(), ClientAuth::Optional);
        assert!(session.peer_certificates().is_none());
        assert!(session.peer_certificate_der().is_none());
        assert!(!session.peer_verified());
    });

    let connector = TlsConnector::insecure_for_tests();
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server.join().unwrap().is_none());
}

#[test]
fn optional_accepts_client_certificate() {
    let ca = TestCa::new("silent-tls-test-ca");
    let acceptor = server_acceptor()
        .with_client_auth(ca.pem.as_bytes(), ClientAuth::Optional)
        .unwrap();
    let (port, server) = spawn_server(acceptor, |session, _| {
        assert_eq!(session.client_auth_mode(), ClientAuth::Optional);
        assert!(session.peer_verified());
        assert!(session
            .peer_certificate_der()
            .is_some_and(|certificate| !certificate.is_empty()));
    });

    let credentials = ca.issue_client();
    let connector = client_connector(&credentials);
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server.join().unwrap().is_none());
}

#[test]
fn none_does_not_request_client_certificate() {
    let ca = TestCa::new("silent-tls-test-ca");
    let (port, server) = spawn_server(server_acceptor(), |session, _| {
        assert_eq!(session.client_auth_mode(), ClientAuth::None);
        assert!(session.peer_certificates().is_none());
        assert!(session.peer_certificate_der().is_none());
        assert!(!session.peer_verified());
    });

    let credentials = ca.issue_client();
    let connector = client_connector(&credentials);
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server.join().unwrap().is_none());
}

#[test]
fn invalid_client_ca_is_reported() {
    let error = server_acceptor()
        .with_client_auth(b"", ClientAuth::Required)
        .unwrap_err();
    assert!(matches!(error, TlsError::InvalidClientCa(_)));

    let error = server_acceptor()
        .with_client_auth(b"not a certificate", ClientAuth::Required)
        .unwrap_err();
    assert!(matches!(error, TlsError::InvalidClientCa(_)));

    let error = server_acceptor()
        .with_client_ca(b"-----BEGIN CERTIFICATE-----\ninvalid\n-----END CERTIFICATE-----\n")
        .unwrap_err();
    assert!(matches!(error, TlsError::InvalidClientCa(_)));

    let error = server_acceptor().require_client_cert(true).unwrap_err();
    assert!(matches!(error, TlsError::InvalidClientCa(_)));
}

#[test]
fn alpn_is_preserved_with_mtls() {
    let ca = TestCa::new("silent-tls-test-ca");
    let acceptor = server_acceptor()
        .with_client_auth(ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_alpn(&[b"h2", b"http/1.1"]);
    let (port, server) = spawn_server(acceptor, |session, _| {
        assert_eq!(session.alpn_protocol(), Some(&b"h2"[..]));
        assert!(session.peer_verified());
    });

    let credentials = ca.issue_client();
    let connector = client_connector(&credentials).with_alpn(&[b"http/1.1", b"h2"]);
    let (client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert_eq!(client.alpn_protocol(), Some(&b"h2"[..]));
    assert!(server.join().unwrap().is_none());
}
