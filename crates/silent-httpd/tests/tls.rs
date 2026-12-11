use std::io::{Cursor, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use silent_httpd::{HttpServer, Request, Response, Service};
use silent_io::Runtime;
use silent_tls::TlsAcceptor;
use silent_ws::{Event, Role, WsCodec, WsConfig};

#[derive(Clone, Copy)]
struct TestService;

impl Service for TestService {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/ws" => Response::websocket(),
            _ => Response::text("secure hello"),
        }
    }
}

fn start_tls_server() -> (SocketAddr, CertificateDer<'static>) {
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
        let server = HttpServer::bind("127.0.0.1:0".parse().unwrap())
            .unwrap()
            .tls(acceptor);
        sender.send(server.local_addr()).unwrap();
        runtime
            .block_on(async move { server.serve(TestService).await })
            .unwrap()
            .unwrap();
    });
    (receiver.recv().unwrap(), certificate)
}

fn start_tls_workers(workers: usize) -> (SocketAddr, CertificateDer<'static>) {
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
        let server = HttpServer::bind_reuseport("127.0.0.1:0".parse().unwrap())
            .unwrap()
            .tls(acceptor);
        sender.send(server.local_addr()).unwrap();
        runtime
            .block_on(async move { server.serve_workers(TestService, workers).await })
            .unwrap()
            .unwrap();
    });
    (receiver.recv().unwrap(), certificate)
}

fn tls_client(
    address: SocketAddr,
    certificate: CertificateDer<'static>,
) -> (TcpStream, ClientConnection) {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut connection =
        ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").unwrap())
            .unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let mut output = Vec::new();
        while connection.write_tls(&mut output).unwrap() > 0 {}
        if !output.is_empty() {
            stream.write_all(&output).unwrap();
        }
        if !connection.is_handshaking() {
            break;
        }
        let read = stream.read(&mut buffer).unwrap();
        assert!(read > 0, "TLS server closed during handshake");
        connection
            .read_tls(&mut Cursor::new(&buffer[..read]))
            .unwrap();
        connection.process_new_packets().unwrap();
    }
    (stream, connection)
}

fn tls_write(stream: &mut TcpStream, connection: &mut ClientConnection, data: &[u8]) {
    connection.writer().write_all(data).unwrap();
    let mut output = Vec::new();
    while connection.write_tls(&mut output).unwrap() > 0 {}
    stream.write_all(&output).unwrap();
}

fn tls_read(stream: &mut TcpStream, connection: &mut ClientConnection) -> Option<Vec<u8>> {
    let mut buffer = [0_u8; 16 * 1024];
    let read = stream.read(&mut buffer).unwrap();
    if read == 0 {
        return None;
    }
    connection
        .read_tls(&mut Cursor::new(&buffer[..read]))
        .unwrap();
    connection.process_new_packets().unwrap();
    let mut output = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match connection.reader().read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => output.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("TLS read error: {error}"),
        }
    }
    Some(output)
}

#[test]
fn serves_http1_over_tls() {
    let (address, certificate) = start_tls_server();
    let (mut stream, mut connection) = tls_client(address, certificate);
    connection
        .writer()
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut output = Vec::new();
    while connection.write_tls(&mut output).unwrap() > 0 {}
    stream.write_all(&output).unwrap();

    let mut response = Vec::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let read = stream.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        connection
            .read_tls(&mut Cursor::new(&buffer[..read]))
            .unwrap();
        connection.process_new_packets().unwrap();
        loop {
            let mut chunk = [0_u8; 4096];
            match connection.reader().read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => response.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("TLS read error: {error}"),
            }
        }
    }
    let text = String::from_utf8(response).unwrap();
    assert!(text.contains("HTTP/1.1 200 OK"), "{text}");
    assert!(text.ends_with("secure hello"), "{text}");
}

#[test]
fn serves_websocket_over_tls() {
    let (address, certificate) = start_tls_server();
    let (mut stream, mut connection) = tls_client(address, certificate);

    let request = "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
    tls_write(&mut stream, &mut connection, request.as_bytes());

    let mut response = Vec::new();
    while !response.windows(4).any(|window| window == b"\r\n\r\n") {
        let chunk = tls_read(&mut stream, &mut connection)
            .expect("TLS server closed during websocket handshake");
        response.extend_from_slice(&chunk);
    }
    let head = String::from_utf8(response).unwrap();
    assert!(
        head.starts_with("HTTP/1.1 101 Switching Protocols"),
        "{head}"
    );
    assert!(
        head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        "{head}"
    );

    let mut codec = WsCodec::new(Role::Client, WsConfig::default()).unwrap();
    let frame = codec.encode_text("secure echo").unwrap();
    tls_write(&mut stream, &mut connection, &frame);

    let mut events = Vec::new();
    while events.is_empty() {
        let chunk = tls_read(&mut stream, &mut connection)
            .expect("TLS server closed before websocket echo");
        events.extend(codec.feed(&chunk).unwrap());
    }
    assert_eq!(events, vec![Event::Text("secure echo".to_string())]);
}

fn tls_http1(address: SocketAddr, certificate: CertificateDer<'static>) -> String {
    let (mut stream, mut connection) = tls_client(address, certificate);
    tls_write(
        &mut stream,
        &mut connection,
        b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    let mut response = Vec::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let read = stream.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        connection
            .read_tls(&mut Cursor::new(&buffer[..read]))
            .unwrap();
        connection.process_new_packets().unwrap();
        loop {
            let mut chunk = [0_u8; 4096];
            match connection.reader().read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => response.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("TLS read error: {error}"),
            }
        }
    }
    String::from_utf8(response).unwrap()
}

#[test]
fn serve_workers_serves_tls_http1_and_websocket() {
    let (address, certificate) = start_tls_workers(4);
    for _ in 0..16 {
        let response = tls_http1(address, certificate.clone());
        assert!(response.contains("HTTP/1.1 200 OK"), "{response}");
        assert!(response.ends_with("secure hello"), "{response}");
    }

    for index in 0..8 {
        let (mut stream, mut connection) = tls_client(address, certificate.clone());
        let request = "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
        tls_write(&mut stream, &mut connection, request.as_bytes());

        let mut response = Vec::new();
        while !response.windows(4).any(|window| window == b"\r\n\r\n") {
            let chunk = tls_read(&mut stream, &mut connection)
                .expect("TLS server closed during websocket handshake");
            response.extend_from_slice(&chunk);
        }
        let head = String::from_utf8(response).unwrap();
        assert!(
            head.starts_with("HTTP/1.1 101 Switching Protocols"),
            "{head}"
        );

        let mut codec = WsCodec::new(Role::Client, WsConfig::default()).unwrap();
        let message = format!("worker tls echo {index}");
        let frame = codec.encode_text(&message).unwrap();
        tls_write(&mut stream, &mut connection, &frame);

        let mut events = Vec::new();
        while events.is_empty() {
            let chunk = tls_read(&mut stream, &mut connection)
                .expect("TLS server closed before websocket echo");
            events.extend(codec.feed(&chunk).unwrap());
        }
        assert_eq!(events, vec![Event::Text(message)]);
    }
}
