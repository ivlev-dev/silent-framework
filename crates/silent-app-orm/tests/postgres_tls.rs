use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream as StdStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use rcgen::{CertificateParams, KeyPair};
use silent_app_orm::postgres::{PgClient, PgConfig, PgError, PgPool, SslMode};
use silent_io::Runtime;
use silent_tls::{ReadOutcome, TlsAcceptor, TlsSession};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

trait RuntimeExt {
    fn run<F: std::future::Future>(&self, future: F) -> F::Output;
}

impl RuntimeExt for Runtime {
    fn run<F: std::future::Future>(&self, future: F) -> F::Output {
        match self.block_on(future) {
            Ok(output) => output,
            Err(error) => panic!("runtime error: {error}"),
        }
    }
}

struct TestCertificate {
    cert_pem: String,
    key_pem: String,
}

fn certificate(names: &[&str]) -> TestCertificate {
    let key = KeyPair::generate().expect("ключ");
    let names = names
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    let params = CertificateParams::new(names).expect("параметры сертификата");
    let cert = params.self_signed(&key).expect("сертификат");
    TestCertificate {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

fn write_temp(name: &str, content: &[u8]) -> PathBuf {
    let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "silent-orm-tls-{}-{unique}-{name}",
        std::process::id()
    ));
    let mut file = std::fs::File::create(&path).expect("временный файл");
    file.write_all(content).expect("запись файла");
    path
}

fn root_file(certificate: &TestCertificate) -> PathBuf {
    write_temp("root.pem", certificate.cert_pem.as_bytes())
}

fn msg(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(body.len() + 5);
    message.push(tag);
    message.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    message.extend_from_slice(body);
    message
}

fn put_i16(buffer: &mut Vec<u8>, value: i16) {
    buffer.extend_from_slice(&value.to_be_bytes());
}

fn put_i32(buffer: &mut Vec<u8>, value: i32) {
    buffer.extend_from_slice(&value.to_be_bytes());
}

fn put_cstr(buffer: &mut Vec<u8>, value: &str) {
    buffer.extend_from_slice(value.as_bytes());
    buffer.push(0);
}

fn flush_server(session: &mut TlsSession, stream: &mut StdStream) -> io::Result<()> {
    loop {
        let output = session.take_output();
        if output.is_empty() {
            return Ok(());
        }
        stream.write_all(&output)?;
        stream.flush()?;
    }
}

fn server_handshake(session: &mut TlsSession, stream: &mut StdStream) -> io::Result<()> {
    let mut buffer = [0u8; 16 * 1024];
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
                    "TLS handshake не завершён",
                ))
            } else {
                Ok(())
            };
        }
        session.feed(&buffer[..read]).map_err(io::Error::other)?;
    }
}

fn tls_read_exact(
    session: &mut TlsSession,
    stream: &mut StdStream,
    output: &mut [u8],
) -> io::Result<()> {
    let mut filled = 0usize;
    let mut buffer = [0u8; 16 * 1024];
    while filled < output.len() {
        match session
            .read_plaintext(&mut output[filled..])
            .map_err(io::Error::other)?
        {
            ReadOutcome::Data(read) => filled += read,
            ReadOutcome::WouldBlock => {
                let read = stream.read(&mut buffer)?;
                if read == 0 {
                    session.feed_eof().map_err(io::Error::other)?;
                    flush_server(session, stream)?;
                    continue;
                }
                session.feed(&buffer[..read]).map_err(io::Error::other)?;
                flush_server(session, stream)?;
            }
            ReadOutcome::Closed => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "TLS соединение закрыто",
                ));
            }
        }
    }
    Ok(())
}

fn tls_write(session: &mut TlsSession, stream: &mut StdStream, data: &[u8]) -> io::Result<()> {
    session.write_plaintext(data).map_err(io::Error::other)?;
    flush_server(session, stream)
}

fn tls_send(
    session: &mut TlsSession,
    stream: &mut StdStream,
    tag: u8,
    body: &[u8],
) -> io::Result<()> {
    tls_write(session, stream, &msg(tag, body))
}

fn read_startup_tls(
    session: &mut TlsSession,
    stream: &mut StdStream,
) -> io::Result<Vec<(String, String)>> {
    let mut header = [0u8; 4];
    tls_read_exact(session, stream, &mut header)?;
    let length = i32::from_be_bytes(header) as usize;
    let mut body = vec![0u8; length.saturating_sub(4)];
    tls_read_exact(session, stream, &mut body)?;
    Ok(parse_startup(&body))
}

fn parse_startup(body: &[u8]) -> Vec<(String, String)> {
    let mut reader = BodyReader::new(body);
    let _version = reader.i32();
    let mut pairs = Vec::new();
    loop {
        let name = reader.cstr();
        if name.is_empty() {
            break;
        }
        pairs.push((name, reader.cstr()));
    }
    pairs
}

fn read_frontend_tls(
    session: &mut TlsSession,
    stream: &mut StdStream,
) -> io::Result<(u8, Vec<u8>)> {
    let mut tag = [0u8; 1];
    tls_read_exact(session, stream, &mut tag)?;
    let mut length = [0u8; 4];
    tls_read_exact(session, stream, &mut length)?;
    let length = i32::from_be_bytes(length) as usize;
    let mut body = vec![0u8; length.saturating_sub(4)];
    tls_read_exact(session, stream, &mut body)?;
    Ok((tag[0], body))
}

fn send_handshake_ok_tls(session: &mut TlsSession, stream: &mut StdStream) -> io::Result<()> {
    let mut auth = Vec::new();
    put_i32(&mut auth, 0);
    tls_send(session, stream, b'R', &auth)?;
    let mut status = Vec::new();
    put_cstr(&mut status, "server_version");
    put_cstr(&mut status, "16.0");
    tls_send(session, stream, b'S', &status)?;
    let mut key = Vec::new();
    put_i32(&mut key, 1234);
    put_i32(&mut key, 5678);
    tls_send(session, stream, b'K', &key)?;
    tls_send(session, stream, b'Z', b"I")
}

fn row_description(columns: &[(&str, i32)]) -> Vec<u8> {
    let mut body = Vec::new();
    put_i16(&mut body, columns.len() as i16);
    for (name, oid) in columns {
        put_cstr(&mut body, name);
        put_i32(&mut body, 0);
        put_i16(&mut body, 0);
        put_i32(&mut body, *oid);
        put_i16(&mut body, -1);
        put_i32(&mut body, -1);
        put_i16(&mut body, 0);
    }
    body
}

fn data_row(values: &[Option<&str>]) -> Vec<u8> {
    let mut body = Vec::new();
    put_i16(&mut body, values.len() as i16);
    for value in values {
        match value {
            Some(value) => {
                put_i32(&mut body, value.len() as i32);
                body.extend_from_slice(value.as_bytes());
            }
            None => put_i32(&mut body, -1),
        }
    }
    body
}

fn send_rows_tls(
    session: &mut TlsSession,
    stream: &mut StdStream,
    columns: &[(&str, i32)],
    rows: &[Vec<Option<&str>>],
    tag: &str,
) -> io::Result<()> {
    tls_send(session, stream, b'1', &[])?;
    tls_send(session, stream, b'2', &[])?;
    tls_send(session, stream, b'T', &row_description(columns))?;
    for row in rows {
        tls_send(session, stream, b'D', &data_row(row))?;
    }
    let mut command = Vec::new();
    put_cstr(&mut command, tag);
    tls_send(session, stream, b'C', &command)?;
    tls_send(session, stream, b'Z', b"I")
}

fn read_frontend(stream: &mut StdStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut tag = [0u8; 1];
    stream.read_exact(&mut tag)?;
    let mut length = [0u8; 4];
    stream.read_exact(&mut length)?;
    let length = i32::from_be_bytes(length) as usize;
    let mut body = vec![0u8; length.saturating_sub(4)];
    stream.read_exact(&mut body)?;
    Ok((tag[0], body))
}

fn send_handshake_ok_plain(stream: &mut StdStream) {
    let mut auth = Vec::new();
    put_i32(&mut auth, 0);
    stream.write_all(&msg(b'R', &auth)).unwrap();
    let mut status = Vec::new();
    put_cstr(&mut status, "server_version");
    put_cstr(&mut status, "16.0");
    stream.write_all(&msg(b'S', &status)).unwrap();
    let mut key = Vec::new();
    put_i32(&mut key, 1234);
    put_i32(&mut key, 5678);
    stream.write_all(&msg(b'K', &key)).unwrap();
    stream.write_all(&msg(b'Z', b"I")).unwrap();
}

fn configure(stream: &StdStream) {
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
}

fn spawn_tls_server<F>(certificate: &TestCertificate, handler: F) -> SocketAddr
where
    F: FnOnce(&mut TlsSession, &mut StdStream) + Send + 'static,
{
    let acceptor = TlsAcceptor::from_pem(
        certificate.cert_pem.as_bytes(),
        certificate.key_pem.as_bytes(),
    )
    .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        configure(&stream);
        let mut request = [0u8; 8];
        if stream.read_exact(&mut request).is_err() {
            return;
        }
        let length = i32::from_be_bytes([request[0], request[1], request[2], request[3]]);
        let code = i32::from_be_bytes([request[4], request[5], request[6], request[7]]);
        if length != 8 || code != 80877103 {
            return;
        }
        if stream.write_all(b"S").is_err() {
            return;
        }
        let mut session = match acceptor.accept() {
            Ok(session) => session,
            Err(_) => return,
        };
        if server_handshake(&mut session, &mut stream).is_err() {
            return;
        }
        handler(&mut session, &mut stream);
    });
    address
}

fn serve_simple_query(session: &mut TlsSession, stream: &mut StdStream) {
    let startup = read_startup_tls(session, stream).expect("startup");
    assert!(startup
        .iter()
        .any(|(name, value)| name == "user" && value == "postgres"));
    send_handshake_ok_tls(session, stream).expect("handshake");
    let (tag, body) = read_frontend_tls(session, stream).expect("запрос");
    assert_eq!(tag, b'Q');
    let mut reader = BodyReader::new(&body);
    assert_eq!(reader.cstr(), "SELECT 1");
    send_rows_tls(
        session,
        stream,
        &[("value", 23)],
        &[vec![Some("1")]],
        "SELECT 1",
    )
    .expect("результат");
    let _ = read_frontend_tls(session, stream);
}

fn tls_config(address: SocketAddr, mode: SslMode) -> PgConfig {
    PgConfig::new("postgres", "app")
        .host(address.ip().to_string())
        .port(address.port())
        .sslmode(mode)
}

fn connect_and_query(config: PgConfig) {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config).await?;
            let result = client.simple_query("SELECT 1").await?;
            assert_eq!(result.rows.len(), 1);
            assert_eq!(result.rows[0].get_i32(0)?, Some(1));
            assert_eq!(result.command_tag, "SELECT 1");
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn prefer_upgrades_to_tls_with_root_certificate() {
    let certificate = certificate(&["localhost", "127.0.0.1"]);
    let root = root_file(&certificate);
    let address = spawn_tls_server(&certificate, serve_simple_query);
    connect_and_query(tls_config(address, SslMode::Prefer).ssl_root_cert(root));
}

#[test]
fn require_upgrades_to_tls_with_root_certificate() {
    let certificate = certificate(&["localhost", "127.0.0.1"]);
    let root = root_file(&certificate);
    let address = spawn_tls_server(&certificate, serve_simple_query);
    connect_and_query(tls_config(address, SslMode::Require).ssl_root_cert(root));
}

#[test]
fn require_without_roots_encrypts_without_verification() {
    let certificate = certificate(&["localhost"]);
    let address = spawn_tls_server(&certificate, serve_simple_query);
    connect_and_query(tls_config(address, SslMode::Require));
}

#[test]
fn verify_ca_rejects_untrusted_certificate() {
    let server_certificate = certificate(&["localhost", "127.0.0.1"]);
    let other = certificate(&["localhost", "127.0.0.1"]);
    let root = root_file(&other);
    let address = spawn_tls_server(&server_certificate, |_, _| {});
    let runtime = Runtime::new().unwrap();
    let result = runtime.run(async move {
        PgClient::connect(tls_config(address, SslMode::VerifyCa).ssl_root_cert(root)).await
    });
    assert!(matches!(result, Err(PgError::Tls(_))));
}

#[test]
fn verify_full_rejects_untrusted_certificate() {
    let server_certificate = certificate(&["localhost", "127.0.0.1"]);
    let other = certificate(&["localhost", "127.0.0.1"]);
    let root = root_file(&other);
    let address = spawn_tls_server(&server_certificate, |_, _| {});
    let runtime = Runtime::new().unwrap();
    let result = runtime.run(async move {
        PgClient::connect(tls_config(address, SslMode::VerifyFull).ssl_root_cert(root)).await
    });
    assert!(matches!(result, Err(PgError::Tls(_))));
}

#[test]
fn verify_full_rejects_hostname_mismatch() {
    let certificate = certificate(&["localhost"]);
    let root = root_file(&certificate);
    let address = spawn_tls_server(&certificate, |_, _| {});
    let runtime = Runtime::new().unwrap();
    let result = runtime.run(async move {
        PgClient::connect(tls_config(address, SslMode::VerifyFull).ssl_root_cert(root)).await
    });
    assert!(matches!(result, Err(PgError::Tls(_))));
}

#[test]
fn verify_full_accepts_ip_san() {
    let certificate = certificate(&["127.0.0.1"]);
    let root = root_file(&certificate);
    let address = spawn_tls_server(&certificate, serve_simple_query);
    connect_and_query(tls_config(address, SslMode::VerifyFull).ssl_root_cert(root));
}

#[test]
fn verify_full_uses_server_name_override() {
    let certificate = certificate(&["localhost"]);
    let root = root_file(&certificate);
    let address = spawn_tls_server(&certificate, serve_simple_query);
    let config = tls_config(address, SslMode::VerifyFull)
        .ssl_root_cert(root)
        .ssl_server_name("localhost");
    connect_and_query(config);
}

#[test]
fn disable_does_not_send_ssl_request() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        configure(&stream);
        let mut header = [0u8; 4];
        stream.read_exact(&mut header).unwrap();
        let length = i32::from_be_bytes(header);
        let mut body = vec![0u8; length as usize - 4];
        stream.read_exact(&mut body).unwrap();
        let version = i32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        assert_eq!(version, 196608);
        send_handshake_ok_plain(&mut stream);
        let (tag, _) = read_frontend(&mut stream).unwrap();
        assert_eq!(tag, b'Q');
        let mut rows = Vec::new();
        rows.extend_from_slice(&msg(b'1', &[]));
        rows.extend_from_slice(&msg(b'2', &[]));
        rows.extend_from_slice(&msg(b'T', &row_description(&[("value", 23)])));
        rows.extend_from_slice(&msg(b'D', &data_row(&[Some("1")])));
        let mut command = Vec::new();
        put_cstr(&mut command, "SELECT 1");
        rows.extend_from_slice(&msg(b'C', &command));
        rows.extend_from_slice(&msg(b'Z', b"I"));
        stream.write_all(&rows).unwrap();
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(tls_config(address, SslMode::Disable)).await?;
            let result = client.simple_query("SELECT 1").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(1));
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn pool_over_tls_reuses_connections() {
    let certificate = certificate(&["localhost", "127.0.0.1"]);
    let root = root_file(&certificate);
    let acceptor = TlsAcceptor::from_pem(
        certificate.cert_pem.as_bytes(),
        certificate.key_pem.as_bytes(),
    )
    .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let mut streams = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            configure(&stream);
            let mut request = [0u8; 8];
            stream.read_exact(&mut request).unwrap();
            stream.write_all(b"S").unwrap();
            let mut session = acceptor.accept().unwrap();
            server_handshake(&mut session, &mut stream).unwrap();
            let _ = read_startup_tls(&mut session, &mut stream);
            send_handshake_ok_tls(&mut session, &mut stream).unwrap();
            streams.push((session, stream));
        }
        thread::sleep(Duration::from_millis(500));
        drop(streams);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let pool =
                PgPool::connect(tls_config(address, SslMode::Require).ssl_root_cert(root), 2)
                    .await?;
            assert_eq!(pool.size(), 2);
            assert_eq!(pool.idle(), 2);
            {
                let mut connection = pool.acquire().await?;
                connection.client()?;
            }
            assert_eq!(pool.idle(), 2);
            pool.close();
            assert!(pool.is_closed());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres с TLS и переменные окружения SILENT_PG_*"]
fn integration_with_real_postgres_over_tls() {
    let host = std::env::var("SILENT_PG_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let port = std::env::var("SILENT_PG_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(5432);
    let user = std::env::var("SILENT_PG_USER").unwrap_or_else(|_| "postgres".to_owned());
    let password = std::env::var("SILENT_PG_PASSWORD").unwrap_or_default();
    let database = std::env::var("SILENT_PG_DATABASE").unwrap_or_else(|_| "postgres".to_owned());
    let mode = std::env::var("SILENT_PG_SSLMODE")
        .ok()
        .and_then(|value| SslMode::parse(&value).ok())
        .unwrap_or(SslMode::Require);
    let mut config = PgConfig::new(user, database)
        .host(host)
        .port(port)
        .password(password)
        .sslmode(mode);
    if let Ok(root) = std::env::var("SILENT_PG_SSLROOTCERT") {
        config = config.ssl_root_cert(root);
    }
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config).await?;
            let result = client.simple_query("SELECT 40 + 2").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(42));
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

struct BodyReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> BodyReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn take(&mut self, len: usize) -> &'a [u8] {
        let value = &self.data[self.position..self.position + len];
        self.position += len;
        value
    }

    fn i32(&mut self) -> i32 {
        let value = self.take(4);
        i32::from_be_bytes([value[0], value[1], value[2], value[3]])
    }

    fn cstr(&mut self) -> String {
        let start = self.position;
        while self.data[self.position] != 0 {
            self.position += 1;
        }
        let value = String::from_utf8(self.data[start..self.position].to_vec()).unwrap();
        self.position += 1;
        value
    }
}
