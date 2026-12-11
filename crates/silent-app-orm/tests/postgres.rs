use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream as StdStream};
use std::thread;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ring::digest;
use ring::hmac;
use silent_app_orm::postgres::{
    PgClient, PgConfig, PgEntity, PgError, PgPool, PgRepository, PgRow, PgValue, SqlState, SslMode,
};
use silent_app_orm::{Entity, Query};
use silent_io::Runtime;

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

fn send(stream: &mut StdStream, tag: u8, body: &[u8]) {
    stream.write_all(&msg(tag, body)).unwrap();
}

fn send_auth(stream: &mut StdStream, code: i32) {
    let mut body = Vec::new();
    put_i32(&mut body, code);
    send(stream, b'R', &body);
}

fn send_auth_data(stream: &mut StdStream, code: i32, data: &[u8]) {
    let mut body = Vec::new();
    put_i32(&mut body, code);
    body.extend_from_slice(data);
    send(stream, b'R', &body);
}

fn send_ready(stream: &mut StdStream, status: u8) {
    send(stream, b'Z', &[status]);
}

fn send_handshake_ok(stream: &mut StdStream) {
    send_auth(stream, 0);
    let mut status = Vec::new();
    put_cstr(&mut status, "server_version");
    put_cstr(&mut status, "16.0");
    send(stream, b'S', &status);
    let mut key = Vec::new();
    put_i32(&mut key, 1234);
    put_i32(&mut key, 5678);
    send(stream, b'K', &key);
    send_ready(stream, b'I');
}

fn read_exact(stream: &mut StdStream, buffer: &mut [u8]) {
    stream.read_exact(buffer).unwrap();
}

fn read_i32(stream: &mut StdStream) -> i32 {
    let mut buffer = [0u8; 4];
    read_exact(stream, &mut buffer);
    i32::from_be_bytes(buffer)
}

fn read_startup(stream: &mut StdStream) -> Vec<(String, String)> {
    let length = read_i32(stream) as usize;
    let mut body = vec![0u8; length - 4];
    read_exact(stream, &mut body);
    let mut reader = BodyReader::new(&body);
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

fn read_frontend(stream: &mut StdStream) -> (u8, Vec<u8>) {
    let mut tag = [0u8; 1];
    read_exact(stream, &mut tag);
    let length = read_i32(stream) as usize;
    let mut body = vec![0u8; length - 4];
    read_exact(stream, &mut body);
    (tag[0], body)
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

fn spawn_server<F>(scenario: F) -> SocketAddr
where
    F: FnOnce(&mut StdStream) + Send + 'static,
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        scenario(&mut stream);
    });
    address
}

fn config(address: SocketAddr) -> PgConfig {
    PgConfig::new("postgres", "app")
        .host(address.ip().to_string())
        .port(address.port())
        .password("secret")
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

fn send_rows(
    stream: &mut StdStream,
    columns: &[(&str, i32)],
    rows: &[Vec<Option<&str>>],
    tag: &str,
) {
    send(stream, b'1', &[]);
    send(stream, b'2', &[]);
    send(stream, b'T', &row_description(columns));
    for row in rows {
        send(stream, b'D', &data_row(row));
    }
    let mut command = Vec::new();
    put_cstr(&mut command, tag);
    send(stream, b'C', &command);
    send_ready(stream, b'I');
}

fn expect_extended(stream: &mut StdStream) -> String {
    let (tag, body) = read_frontend(stream);
    assert_eq!(tag, b'P');
    let mut reader = BodyReader::new(&body);
    let _name = reader.cstr();
    let sql = reader.cstr();
    loop {
        let (tag, _) = read_frontend(stream);
        if tag == b'S' {
            break;
        }
        assert!(matches!(tag, b'B' | b'D' | b'E' | b'H'));
    }
    sql
}

#[test]
fn connects_with_trust_authentication_and_runs_simple_query() {
    let address = spawn_server(|stream| {
        let startup = read_startup(stream);
        assert!(startup
            .iter()
            .any(|(name, value)| name == "user" && value == "postgres"));
        assert!(startup
            .iter()
            .any(|(name, value)| name == "database" && value == "app"));
        send_handshake_ok(stream);

        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'Q');
        let mut reader = BodyReader::new(&body);
        assert_eq!(reader.cstr(), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    let result = runtime.run(async move {
        let mut client = PgClient::connect(config(address)).await?;
        assert_eq!(client.parameter("server_version"), Some("16.0"));
        assert_eq!(client.backend_key(), Some((1234, 5678)));
        let result = client.simple_query("SELECT 1").await?;
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].get_i32(0)?, Some(1));
        assert_eq!(result.command_tag, "SELECT 1");
        client.terminate().await?;
        Ok::<_, PgError>(())
    });
    result.unwrap();
}

#[test]
fn authenticates_with_md5() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        let mut body = Vec::new();
        put_i32(&mut body, 5);
        body.extend_from_slice(&[1, 2, 3, 4]);
        send(stream, b'R', &body);

        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'p');
        let mut reader = BodyReader::new(&body);
        assert_eq!(reader.cstr(), "md5bb41a296aab6baccb36ff243a562abff");
        send_handshake_ok(stream);
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let client = PgClient::connect(config(address)).await?;
            assert_eq!(client.transaction_status(), Default::default());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn authenticates_with_cleartext_password() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_auth(stream, 3);
        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'p');
        let mut reader = BodyReader::new(&body);
        assert_eq!(reader.cstr(), "secret");
        send_handshake_ok(stream);
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let client = PgClient::connect(config(address)).await?;
            assert_eq!(client.parameter("server_version"), Some("16.0"));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn attribute(input: &str, key: char) -> Option<&str> {
    input.split(',').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name.len() == 1 && name.starts_with(key)).then_some(value)
    })
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
        .as_ref()
        .to_vec()
}

fn sha256(data: &[u8]) -> Vec<u8> {
    digest::digest(&digest::SHA256, data).as_ref().to_vec()
}

fn pbkdf2(password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, password);
    let mut input = salt.to_vec();
    input.extend_from_slice(&1i32.to_be_bytes());
    let mut current = hmac::sign(&key, &input).as_ref().to_vec();
    let mut result = current.clone();
    for _ in 1..iterations {
        current = hmac::sign(&key, &current).as_ref().to_vec();
        for (slot, value) in result.iter_mut().zip(current.iter()) {
            *slot ^= value;
        }
    }
    result
}

#[test]
fn authenticates_with_scram_sha_256() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        let mut mechanisms = Vec::new();
        put_i32(&mut mechanisms, 10);
        put_cstr(&mut mechanisms, "SCRAM-SHA-256");
        mechanisms.push(0);
        send(stream, b'R', &mechanisms);

        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'p');
        let mut reader = BodyReader::new(&body);
        assert_eq!(reader.cstr(), "SCRAM-SHA-256");
        let length = reader.i32() as usize;
        let client_first = String::from_utf8(reader.take(length).to_vec()).unwrap();
        let client_nonce = attribute(&client_first, 'r').unwrap().to_owned();

        let salt = b"0123456789abcdef";
        let server_first = format!("r={client_nonce}server,s={},i=4096", BASE64.encode(salt));
        send_auth_data(stream, 11, server_first.as_bytes());

        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'p');
        let client_final = String::from_utf8(body).unwrap();
        let (without_proof, proof) = client_final.rsplit_once(",p=").unwrap();
        let proof = BASE64.decode(proof).unwrap();
        let client_first_bare = client_first.strip_prefix("n,,").unwrap();
        let auth_message = format!("{client_first_bare},{server_first},{without_proof}");
        let salted = pbkdf2(b"secret", salt, 4096);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = sha256(&client_key);
        let client_signature = hmac_sha256(&stored_key, auth_message.as_bytes());
        let recovered: Vec<u8> = proof
            .iter()
            .zip(client_signature.iter())
            .map(|(a, b)| a ^ b)
            .collect();
        assert_eq!(recovered, client_key);

        let server_key = hmac_sha256(&salted, b"Server Key");
        let signature = hmac_sha256(&server_key, auth_message.as_bytes());
        send_auth_data(
            stream,
            12,
            format!("v={}", BASE64.encode(signature)).as_bytes(),
        );
        send_handshake_ok(stream);
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let client = PgClient::connect(config(address)).await?;
            assert_eq!(client.parameter("server_version"), Some("16.0"));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn reports_server_error_with_sqlstate_and_keeps_connection_usable() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);

        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'Q');
        let mut error = Vec::new();
        error.push(b'S');
        put_cstr(&mut error, "ERROR");
        error.push(b'C');
        put_cstr(&mut error, "42P01");
        error.push(b'M');
        put_cstr(&mut error, "relation \"missing\" does not exist");
        error.push(0);
        send(stream, b'E', &error);
        send_ready(stream, b'I');

        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'Q');
        send_rows(stream, &[("value", 23)], &[vec![Some("2")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client.simple_query("SELECT * FROM missing").await;
            match error {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::UNDEFINED_TABLE);
                    assert_eq!(server.severity, "ERROR");
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            let result = client.simple_query("SELECT 2").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(2));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn ssl_prefer_falls_back_to_plaintext() {
    let address = spawn_server(|stream| {
        let mut request = [0u8; 8];
        read_exact(stream, &mut request);
        assert_eq!(
            i32::from_be_bytes([request[0], request[1], request[2], request[3]]),
            8
        );
        stream.write_all(b"N").unwrap();
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    let mut settings = config(address);
    settings.sslmode = SslMode::Prefer;
    runtime
        .run(async move {
            let client = PgClient::connect(settings).await?;
            assert_eq!(client.parameter("server_version"), Some("16.0"));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn ssl_require_reports_unsupported_when_server_declines() {
    let address = spawn_server(|stream| {
        let mut request = [0u8; 8];
        read_exact(stream, &mut request);
        stream.write_all(b"N").unwrap();
    });

    let runtime = Runtime::new().unwrap();
    let mut settings = config(address);
    settings.sslmode = SslMode::Require;
    let error = runtime.run(async move { PgClient::connect(settings).await });
    assert!(matches!(error, Err(PgError::TlsUnsupported)));
}

fn spawn_pool_server(size: usize) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let mut streams = Vec::with_capacity(size);
        for _ in 0..size {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let _ = read_startup(&mut stream);
            send_handshake_ok(&mut stream);
            streams.push(stream);
        }
        thread::sleep(Duration::from_secs(1));
        drop(streams);
    });
    address
}

#[test]
fn pool_reuses_connections() {
    let address = spawn_pool_server(2);

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let pool = PgPool::connect(config(address), 2).await?;
            assert_eq!(pool.size(), 2);
            assert_eq!(pool.idle(), 2);
            {
                let mut connection = pool.acquire().await?;
                assert!(connection.client().is_ok());
            }
            assert_eq!(pool.idle(), 2);
            let second = pool.acquire().await?;
            drop(second);
            assert_eq!(pool.idle(), 2);
            pool.close();
            assert!(pool.is_closed());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct User {
    id: i32,
    name: String,
    active: bool,
}

impl Entity for User {
    type Id = i32;

    fn id(&self) -> &Self::Id {
        &self.id
    }
}

impl PgEntity for User {
    const TABLE: &'static str = "users";
    const ID_COLUMN: &'static str = "id";
    const COLUMNS: &'static [&'static str] = &["id", "name", "active"];

    fn encode(&self) -> Result<Vec<PgValue>, PgError> {
        Ok(vec![
            PgValue::Int(self.id as i64),
            PgValue::Text(self.name.clone()),
            PgValue::Bool(self.active),
        ])
    }

    fn decode(row: &PgRow) -> Result<Self, PgError> {
        Ok(Self {
            id: row
                .get_i32(0)?
                .ok_or(PgError::Conversion("id равен NULL"))?,
            name: row.get_str(1)?.to_owned(),
            active: row
                .get_bool(2)?
                .ok_or(PgError::Conversion("active равен NULL"))?,
        })
    }

    fn encode_id(id: &Self::Id) -> Result<PgValue, PgError> {
        Ok(PgValue::Int(*id as i64))
    }
}

#[test]
fn repository_round_trip_uses_extended_protocol() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);

        let sql = expect_extended(stream);
        assert!(sql.starts_with("INSERT INTO \"users\""));
        assert!(sql.contains("VALUES ($1, $2, $3)"));
        send_rows(
            stream,
            &[("id", 23), ("name", 25), ("active", 16)],
            &[vec![Some("1"), Some("alice"), Some("t")]],
            "INSERT 0 1",
        );

        let sql = expect_extended(stream);
        assert!(sql.starts_with("SELECT \"id\", \"name\", \"active\" FROM \"users\""));
        send_rows(
            stream,
            &[("id", 23), ("name", 25), ("active", 16)],
            &[vec![Some("1"), Some("alice"), Some("t")]],
            "SELECT 1",
        );

        let sql = expect_extended(stream);
        assert!(sql.starts_with("UPDATE \"users\" SET"));
        assert!(sql.contains("WHERE \"id\" = $1"));
        send_rows(
            stream,
            &[("id", 23), ("name", 25), ("active", 16)],
            &[vec![Some("1"), Some("alice2"), Some("f")]],
            "UPDATE 1",
        );

        let sql = expect_extended(stream);
        assert_eq!(sql, "SELECT count(*) FROM \"users\"");
        send_rows(stream, &[("count", 20)], &[vec![Some("1")]], "SELECT 1");

        let sql = expect_extended(stream);
        assert_eq!(sql, "DELETE FROM \"users\" WHERE \"id\" = $1");
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'n', &[]);
        let mut command = Vec::new();
        put_cstr(&mut command, "DELETE 1");
        send(stream, b'C', &command);
        send_ready(stream, b'I');

        let sql = expect_extended(stream);
        assert!(sql.ends_with("LIMIT $1 OFFSET $2"));
        send_rows(
            stream,
            &[("id", 23), ("name", 25), ("active", 16)],
            &[],
            "SELECT 0",
        );
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut repository = PgRepository::<User>::new(&mut client)?;
            let user = User {
                id: 1,
                name: "alice".to_owned(),
                active: true,
            };
            assert_eq!(repository.insert(user.clone()).await?, user);
            assert_eq!(repository.find(&1).await?, Some(user.clone()));
            let updated = User {
                id: 1,
                name: "alice2".to_owned(),
                active: false,
            };
            assert_eq!(repository.update(updated.clone()).await?, Some(updated));
            assert_eq!(repository.count().await?, 1);
            assert!(repository.delete(&1).await?);
            assert!(repository.list_page(Query::page(0, 10)).await?.is_empty());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_with_real_postgres() {
    let host = std::env::var("SILENT_PG_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let port = std::env::var("SILENT_PG_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(5432);
    let user = std::env::var("SILENT_PG_USER").unwrap_or_else(|_| "postgres".to_owned());
    let password = std::env::var("SILENT_PG_PASSWORD").unwrap_or_default();
    let database = std::env::var("SILENT_PG_DATABASE").unwrap_or_else(|_| "postgres".to_owned());
    let config = PgConfig::new(user, database)
        .host(host)
        .port(port)
        .password(password);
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
