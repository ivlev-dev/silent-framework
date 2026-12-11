use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::CertificateDer;
use rustls::ProtocolVersion;
use silent_tls::{ReadOutcome, TlsAcceptor, TlsClientSession, TlsConnector, TlsError, TlsSession};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(10);

fn acceptor(host: &str) -> (TlsAcceptor, CertificateDer<'static>) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec![host.to_string()]).unwrap();
    let acceptor = TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .unwrap();
    (acceptor, cert.der().clone())
}

fn spawn_server(
    acceptor: TlsAcceptor,
    handler: impl FnOnce(&mut TlsSession, &mut TcpStream) + Send + 'static,
) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
        let mut session = acceptor.accept().unwrap();
        if server_handshake(&mut session, &mut stream).is_err() {
            return;
        }
        handler(&mut session, &mut stream);
    });
    (port, thread)
}

fn connect(
    connector: &TlsConnector,
    port: u16,
    server_name: &str,
) -> (TlsClientSession, TcpStream) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
    let mut session = connector.connect(server_name).unwrap();
    session.handshake_blocking(&mut stream).unwrap();
    (session, stream)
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

fn server_handshake(session: &mut TlsSession, stream: &mut TcpStream) -> io::Result<()> {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        flush_server(session, stream)?;
        if !session.is_handshaking() {
            return Ok(());
        }
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            session.feed_eof().map_err(io::Error::other)?;
            flush_server(session, stream)?;
            return if session.is_handshaking() {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "server handshake incomplete",
                ))
            } else {
                Ok(())
            };
        }
        session.feed(&buffer[..read]).map_err(io::Error::other)?;
    }
}

fn server_read(
    session: &mut TlsSession,
    stream: &mut TcpStream,
    output: &mut [u8],
) -> io::Result<usize> {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match session.read_plaintext(output).map_err(io::Error::other)? {
            ReadOutcome::Data(read) => return Ok(read),
            ReadOutcome::Closed => return Ok(0),
            ReadOutcome::WouldBlock => {}
        }
        flush_server(session, stream)?;
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            session.feed_eof().map_err(io::Error::other)?;
            flush_server(session, stream)?;
            return match session.read_plaintext(output).map_err(io::Error::other)? {
                ReadOutcome::Data(read) => Ok(read),
                ReadOutcome::Closed | ReadOutcome::WouldBlock => Ok(0),
            };
        }
        session.feed(&buffer[..read]).map_err(io::Error::other)?;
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

fn errors_are_certificate(error: &TlsError) -> bool {
    matches!(
        error,
        TlsError::Rustls(rustls::Error::InvalidCertificate(_))
    )
}

#[test]
fn handshake_and_http_exchange() {
    let (acceptor, certificate) = acceptor("localhost");
    let (port, server) = spawn_server(acceptor, |session, stream| {
        assert_eq!(session.server_name(), Some("localhost"));

        let request = read_request(session, stream);
        assert!(request.starts_with("GET / HTTP/1.1\r\n"));
        assert!(request.contains("Host: localhost\r\n"));

        session
            .write_plaintext(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
        session.close().unwrap();
        flush_server(session, stream).unwrap();
    });

    let connector = TlsConnector::from_der([certificate]).unwrap();
    let (mut client, mut stream) = connect(&connector, port, "localhost");

    assert_eq!(client.server_name(), "localhost");
    assert_eq!(client.protocol_version(), Some(ProtocolVersion::TLSv1_3));
    assert!(client.negotiated_cipher_suite().is_some());

    client
        .write_blocking(
            &mut stream,
            b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .unwrap();

    let mut response = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        match client.read_blocking(&mut stream, &mut buffer).unwrap() {
            ReadOutcome::Data(read) => response.extend_from_slice(&buffer[..read]),
            ReadOutcome::Closed => break,
            ReadOutcome::WouldBlock => panic!("read_blocking вернул WouldBlock"),
        }
    }

    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(response.ends_with("\r\n\r\nok"));
    server.join().unwrap();
}

#[test]
fn wrong_server_name_is_certificate_error() {
    let (acceptor, certificate) = acceptor("localhost");
    let (port, server) = spawn_server(acceptor, |_, _| {});

    let connector = TlsConnector::from_der([certificate]).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
    let mut client = connector.connect("wrong.example").unwrap();
    let error = client.handshake_blocking(&mut stream).unwrap_err();

    assert!(
        errors_are_certificate(&error),
        "неожиданная ошибка: {error:?}"
    );
    drop(stream);
    server.join().unwrap();
}

#[test]
fn unknown_root_is_certificate_error() {
    let (server_acceptor, _) = acceptor("localhost");
    let (_, unrelated) = acceptor("localhost");
    let (port, server) = spawn_server(server_acceptor, |_, _| {});

    let connector = TlsConnector::from_der([unrelated]).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
    let mut client = connector.connect("localhost").unwrap();
    let error = client.handshake_blocking(&mut stream).unwrap_err();

    assert!(
        errors_are_certificate(&error),
        "неожиданная ошибка: {error:?}"
    );
    drop(stream);
    server.join().unwrap();
}

#[test]
fn alpn_is_negotiated() {
    let (acceptor, certificate) = acceptor("localhost");
    let acceptor = acceptor.with_alpn(&[b"h2", b"http/1.1"]);
    let (port, server) = spawn_server(acceptor, |session, _| {
        assert_eq!(session.alpn_protocol(), Some(&b"h2"[..]));
    });

    let connector = TlsConnector::from_der([certificate])
        .unwrap()
        .with_alpn(&[b"http/1.1", b"h2"]);
    let (client, _stream) = connect(&connector, port, "localhost");

    assert_eq!(client.alpn_protocol(), Some(&b"h2"[..]));
    server.join().unwrap();
}

#[test]
fn close_notify_is_reported() {
    let (acceptor, certificate) = acceptor("localhost");
    let (port, server) = spawn_server(acceptor, |session, stream| {
        let mut buffer = [0_u8; 16];
        assert_eq!(server_read(session, stream, &mut buffer).unwrap(), 0);
        assert!(session.peer_has_closed());
        session.close().unwrap();
        flush_server(session, stream).unwrap();
    });

    let connector = TlsConnector::from_der([certificate]).unwrap();
    let (mut client, mut stream) = connect(&connector, port, "localhost");

    client.close().unwrap();
    stream.write_all(&client.take_output()).unwrap();
    stream.flush().unwrap();

    let mut buffer = [0_u8; 16];
    assert_eq!(
        client.read_blocking(&mut stream, &mut buffer).unwrap(),
        ReadOutcome::Closed
    );
    assert!(client.peer_has_closed());
    server.join().unwrap();
}

#[test]
fn insecure_connector_accepts_self_signed_certificate() {
    let (acceptor, _) = acceptor("localhost");
    let (port, server) = spawn_server(acceptor, |session, stream| {
        assert_eq!(read_request(session, stream), "GET / HTTP/1.1\r\n\r\n");
    });

    let connector = TlsConnector::insecure_for_tests();
    let (mut client, mut stream) = connect(&connector, port, "localhost");

    client
        .write_blocking(&mut stream, b"GET / HTTP/1.1\r\n\r\n")
        .unwrap();
    server.join().unwrap();
}

#[test]
fn invalid_server_name_and_empty_roots_are_errors() {
    let error = TlsConnector::insecure_for_tests()
        .connect("bad name!")
        .unwrap_err();
    assert!(matches!(error, TlsError::InvalidServerName));

    let error = TlsConnector::from_der(Vec::new()).unwrap_err();
    assert!(matches!(error, TlsError::NoRoots));
}

#[test]
fn client_auth_requires_certificate_and_key() {
    let error = TlsConnector::insecure_for_tests()
        .with_client_auth(b"", b"")
        .unwrap_err();
    assert!(matches!(error, TlsError::NoCertificates));
}
