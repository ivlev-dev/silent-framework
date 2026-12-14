use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream as StdStream};
use std::thread;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ring::digest;
use ring::hmac;
use silent_app_orm::postgres::{
    migration_checksum, IsolationLevel, ListenerOptions, Migration, MigrationRunner, PgClient,
    PgConfig, PgEntity, PgError, PgListener, PgParam, PgPool, PgPoolConfig, PgRepository, PgRow,
    PgType, PgValue, SqlState, SslMode, TransactionOptions, TxStatus, COPY_BINARY_SIGNATURE,
    MAX_COPY_FIELDS, MAX_NOTIFICATION_PAYLOAD, MIGRATION_LOCK_KEY,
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

    fn i16(&mut self) -> i16 {
        let value = self.take(2);
        i16::from_be_bytes([value[0], value[1]])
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

fn spawn_server_sequence<F>(mut scenario: F) -> SocketAddr
where
    F: FnMut(usize, &mut StdStream) + Send + 'static,
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let mut index = 0usize;
        while let Ok((mut stream, _)) = listener.accept() {
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            scenario(index, &mut stream);
            index += 1;
        }
    });
    address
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
    send_rows_with_status(stream, columns, rows, tag, b'I');
}

fn send_rows_with_status(
    stream: &mut StdStream,
    columns: &[(&str, i32)],
    rows: &[Vec<Option<&str>>],
    tag: &str,
    status: u8,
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
    send_ready(stream, status);
}

fn send_simple_rows(
    stream: &mut StdStream,
    columns: &[(&str, i32)],
    rows: &[Vec<Option<&str>>],
    tag: &str,
) {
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
            let client = PgClient::connect(config(address).allow_legacy_auth(true)).await?;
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
            let client = PgClient::connect(config(address).allow_legacy_auth(true)).await?;
            assert_eq!(client.parameter("server_version"), Some("16.0"));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn rejects_md5_without_opt_in() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        let mut body = Vec::new();
        put_i32(&mut body, 5);
        body.extend_from_slice(&[1, 2, 3, 4]);
        send(stream, b'R', &body);
        let _ = stream.read(&mut [0u8; 1]);
    });
    let runtime = Runtime::new().unwrap();
    let error = runtime.run(async move { PgClient::connect(config(address)).await });
    assert!(
        matches!(error, Err(PgError::Authentication(_))),
        "{error:?}"
    );
}

#[test]
fn rejects_cleartext_without_opt_in() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_auth(stream, 3);
        let _ = stream.read(&mut [0u8; 1]);
    });
    let runtime = Runtime::new().unwrap();
    let error = runtime.run(async move { PgClient::connect(config(address)).await });
    assert!(
        matches!(error, Err(PgError::Authentication(_))),
        "{error:?}"
    );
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
            let client = PgClient::connect(config(address).allow_legacy_auth(true)).await?;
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

fn copy_response_body(format: u8, columns: i16) -> Vec<u8> {
    let mut body = vec![format];
    put_i16(&mut body, columns);
    body
}

fn send_copy(stream: &mut StdStream, tag: u8, format: u8, columns: i16) {
    send(stream, tag, &copy_response_body(format, columns));
}

fn send_command(stream: &mut StdStream, tag: &str, status: u8) {
    let mut command = Vec::new();
    put_cstr(&mut command, tag);
    send(stream, b'C', &command);
    send_ready(stream, status);
}

fn expect_simple(stream: &mut StdStream) -> String {
    let (tag, body) = read_frontend(stream);
    assert_eq!(tag, b'Q');
    let mut reader = BodyReader::new(&body);
    reader.cstr()
}

fn server_error(code: &str, message: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(b'S');
    put_cstr(&mut body, "ERROR");
    body.push(b'C');
    put_cstr(&mut body, code);
    body.push(b'M');
    put_cstr(&mut body, message);
    body.push(0);
    body
}

fn notice_response(message: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(b'S');
    put_cstr(&mut body, "NOTICE");
    body.push(b'C');
    put_cstr(&mut body, "00000");
    body.push(b'M');
    put_cstr(&mut body, message);
    body.push(0);
    body
}

fn notification_body(process_id: i32, channel: &str, payload: &str) -> Vec<u8> {
    let mut body = Vec::new();
    put_i32(&mut body, process_id);
    put_cstr(&mut body, channel);
    put_cstr(&mut body, payload);
    body
}

fn row_description_format(columns: &[(&str, i32)], format: i16) -> Vec<u8> {
    let mut body = Vec::new();
    put_i16(&mut body, columns.len() as i16);
    for (name, oid) in columns {
        put_cstr(&mut body, name);
        put_i32(&mut body, 0);
        put_i16(&mut body, 0);
        put_i32(&mut body, *oid);
        put_i16(&mut body, -1);
        put_i32(&mut body, -1);
        put_i16(&mut body, format);
    }
    body
}

fn data_row_binary(values: &[Option<&[u8]>]) -> Vec<u8> {
    let mut body = Vec::new();
    put_i16(&mut body, values.len() as i16);
    for value in values {
        match value {
            Some(value) => {
                put_i32(&mut body, value.len() as i32);
                body.extend_from_slice(value);
            }
            None => put_i32(&mut body, -1),
        }
    }
    body
}

fn read_extended_params(stream: &mut StdStream) -> (String, Vec<Option<Vec<u8>>>) {
    let (tag, body) = read_frontend(stream);
    assert_eq!(tag, b'P');
    let mut reader = BodyReader::new(&body);
    let _name = reader.cstr();
    let sql = reader.cstr();
    let mut params = Vec::new();
    loop {
        let (tag, body) = read_frontend(stream);
        if tag == b'S' {
            break;
        }
        if tag == b'B' {
            let mut reader = BodyReader::new(&body);
            let _portal = reader.cstr();
            let _statement = reader.cstr();
            let format_count = reader.i16();
            for _ in 0..format_count {
                let _ = reader.i16();
            }
            let count = reader.i16();
            for _ in 0..count {
                let length = reader.i32();
                if length < 0 {
                    params.push(None);
                } else {
                    params.push(Some(reader.take(length as usize).to_vec()));
                }
            }
        }
    }
    (sql, params)
}

fn read_extended_binary(stream: &mut StdStream) -> (String, Vec<i16>) {
    let (tag, body) = read_frontend(stream);
    assert_eq!(tag, b'P');
    let mut reader = BodyReader::new(&body);
    let _name = reader.cstr();
    let sql = reader.cstr();
    let mut formats = Vec::new();
    loop {
        let (tag, body) = read_frontend(stream);
        if tag == b'S' {
            break;
        }
        if tag == b'B' {
            let mut reader = BodyReader::new(&body);
            let _portal = reader.cstr();
            let _statement = reader.cstr();
            let parameter_format_count = reader.i16();
            for _ in 0..parameter_format_count {
                let _ = reader.i16();
            }
            let count = reader.i16();
            for _ in 0..count {
                let length = reader.i32();
                if length >= 0 {
                    let _ = reader.take(length as usize);
                }
            }
            let result_format_count = reader.i16();
            for _ in 0..result_format_count {
                formats.push(reader.i16());
            }
        }
    }
    (sql, formats)
}

#[test]
fn copy_in_streams_rows_and_reports_affected() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "COPY users FROM STDIN");
        send_copy(stream, b'G', 0, 2);

        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'd');
        assert_eq!(body, b"1\talice\n");
        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'd');
        assert_eq!(body, b"2\tbob\n");
        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'c');
        assert!(body.is_empty());

        send_command(stream, "COPY 2", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client.copy_in("COPY users FROM STDIN").await?;
            copy.write(b"1\talice\n").await?;
            copy.write(b"2\tbob\n").await?;
            assert_eq!(copy.finish().await?, 2);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_reports_server_error_and_keeps_connection_usable() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "COPY users FROM STDIN");
        send_copy(stream, b'G', 0, 2);
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'c');
        send(stream, b'E', &server_error("22P02", "invalid input syntax"));
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client.copy_in("COPY users FROM STDIN").await?;
            copy.write(b"bad\n").await?;
            match copy.finish().await {
                Err(PgError::Server(error)) => {
                    assert_eq!(error.code, SqlState::parse(b"22P02").unwrap_or_default());
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            let result = client.simple_query("SELECT 1").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(1));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_abort_sends_copy_fail() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "COPY users FROM STDIN");
        send_copy(stream, b'G', 0, 1);

        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'f');
        let mut reader = BodyReader::new(&body);
        assert!(!reader.cstr().is_empty());

        send(
            stream,
            b'E',
            &server_error("57014", "COPY from stdin failed"),
        );
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client.copy_in("COPY users FROM STDIN").await?;
            copy.write(b"1\talice\n").await?;
            copy.abort().await?;
            assert_eq!(client.transaction_status(), Default::default());
            let result = client.simple_query("SELECT 1").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(1));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_rejects_binary_format() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "COPY users FROM STDIN");
        send_copy(stream, b'G', 1, 1);
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'f');
        send(
            stream,
            b'E',
            &server_error("57014", "COPY from stdin failed"),
        );
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client.copy_in("COPY users FROM STDIN").await;
            assert!(matches!(error, Err(PgError::Unsupported(_))));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn unfinished_copy_blocks_queries_until_recovery() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "COPY users FROM STDIN");
        send_copy(stream, b'G', 0, 1);
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'f');
        send(
            stream,
            b'E',
            &server_error("57014", "COPY from stdin failed"),
        );
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            {
                let _copy = client.copy_in("COPY users FROM STDIN").await?;
            }
            assert!(matches!(
                client.simple_query("SELECT 1").await,
                Err(PgError::Protocol(_))
            ));
            client.recover_copy().await?;
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_reads_chunks_until_done() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "COPY users TO STDOUT");
        send_copy(stream, b'H', 0, 1);
        send(stream, b'd', b"1\talice\n");
        send(stream, b'd', b"2\tbob\n");
        send(stream, b'c', &[]);
        send_command(stream, "COPY 2", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client.copy_out("COPY users TO STDOUT").await?;
            let mut output = Vec::new();
            while let Some(chunk) = copy.read_chunk().await? {
                output.extend_from_slice(chunk);
            }
            assert_eq!(output, b"1\talice\n2\tbob\n");
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_reports_server_error() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "COPY users TO STDOUT");
        send_copy(stream, b'H', 0, 1);
        send(stream, b'E', &server_error("42501", "permission denied"));
        send_ready(stream, b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client.copy_out("COPY users TO STDOUT").await?;
            match copy.read_chunk().await {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::parse(b"42501").unwrap_or_default());
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_rejects_binary_format() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "COPY users TO STDOUT");
        send_copy(stream, b'H', 1, 1);
        send(stream, b'd', &[0x00, 0x01]);
        send(stream, b'c', &[]);
        send_command(stream, "COPY 1", b'I');
        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client.copy_out("COPY users TO STDOUT").await;
            assert!(matches!(error, Err(PgError::Unsupported(_))));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn listen_receives_notification() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "LISTEN \"events\"");
        send_command(stream, "LISTEN", b'I');
        send(stream, b'A', &notification_body(42, "events", "hello"));
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            client.listen("events").await?;
            let notification = client
                .next_notification(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("уведомление не получено"))?;
            assert_eq!(notification.process_id, 42);
            assert_eq!(notification.channel, "events");
            assert_eq!(notification.payload, "hello");
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn next_notification_times_out_without_data() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let result = client
                .next_notification(Some(Duration::from_millis(50)))
                .await?;
            assert!(result.is_none());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn notification_arriving_during_query_is_buffered() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "LISTEN \"events\"");
        let mut status = Vec::new();
        put_cstr(&mut status, "application_name");
        put_cstr(&mut status, "silent");
        send(stream, b'S', &status);
        send(stream, b'N', &notice_response("notice"));
        send(stream, b'A', &notification_body(7, "events", "during"));
        send_command(stream, "LISTEN", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            client.listen("events").await?;
            assert_eq!(client.parameter("application_name"), Some("silent"));
            let notification = client
                .next_notification(Some(Duration::from_secs(1)))
                .await?
                .ok_or_else(|| PgError::Conversion("уведомление потеряно"))?;
            assert_eq!(notification.payload, "during");
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn repeated_listen_receives_multiple_notifications() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "LISTEN \"one\"");
        send_command(stream, "LISTEN", b'I');
        assert_eq!(expect_simple(stream), "LISTEN \"two\"");
        send_command(stream, "LISTEN", b'I');
        send(stream, b'A', &notification_body(1, "one", "first"));
        send(stream, b'A', &notification_body(2, "two", "second"));
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            client.listen("one").await?;
            client.listen("two").await?;
            let first = client
                .next_notification(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("нет первого уведомления"))?;
            let second = client
                .next_notification(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("нет второго уведомления"))?;
            assert_eq!(
                (first.channel.as_str(), first.payload.as_str()),
                ("one", "first")
            );
            assert_eq!(
                (second.channel.as_str(), second.payload.as_str()),
                ("two", "second")
            );
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn notify_and_listen_validate_arguments() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            assert!(matches!(
                client.listen("bad-name").await,
                Err(PgError::Config(_))
            ));
            assert!(matches!(client.listen("").await, Err(PgError::Config(_))));
            assert!(matches!(
                client.notify("events", "x\0y").await,
                Err(PgError::Config(_))
            ));
            let payload = "x".repeat(MAX_NOTIFICATION_PAYLOAD + 1);
            assert!(matches!(
                client.notify("events", &payload).await,
                Err(PgError::Config(_))
            ));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn notify_uses_parameterized_pg_notify() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let (sql, params) = read_extended_params(stream);
        assert_eq!(sql, "SELECT pg_notify($1, $2)");
        assert_eq!(
            params,
            vec![Some(b"events".to_vec()), Some(b"hello".to_vec())]
        );
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'n', &[]);
        send_command(stream, "SELECT 1", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            client.notify("events", "hello").await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn binary_results_decode_known_types() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let (sql, formats) = read_extended_binary(stream);
        assert_eq!(sql, "SELECT id, name FROM users");
        assert_eq!(formats, vec![1]);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(
            stream,
            b'T',
            &row_description_format(&[("id", 23), ("name", 25)], 1),
        );
        send(
            stream,
            b'D',
            &data_row_binary(&[Some(&7i32.to_be_bytes()), Some(b"alice")]),
        );
        send_command(stream, "SELECT 1", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let result = client
                .query_binary("SELECT id, name FROM users", &[])
                .await?;
            let row = result
                .first()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(row.get_binary_i32(0)?, Some(7));
            assert_eq!(row.get_binary_text(1)?, Some("alice"));
            assert_eq!(row.get_binary(0, PgType::Int4)?, Some(PgValue::Int(7)));
            assert_eq!(
                row.get_binary(1, PgType::Text)?,
                Some(PgValue::Text("alice".to_owned()))
            );
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn query_with_result_formats_rejects_unknown_code() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client
                .query_with_result_formats("SELECT 1", &[], &[2])
                .await;
            assert!(matches!(error, Err(PgError::Config(_))));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn expected_migration_select() -> &'static str {
    "SELECT version, name, checksum FROM \"_silent_migrations\" ORDER BY version"
}

fn migration_insert_sql() -> &'static str {
    "INSERT INTO \"_silent_migrations\" (version, name, checksum) VALUES ($1, $2, $3)"
}

fn expected_advisory_lock() -> String {
    format!("SELECT pg_advisory_lock({MIGRATION_LOCK_KEY})")
}

fn expected_advisory_unlock() -> String {
    format!("SELECT pg_advisory_unlock({MIGRATION_LOCK_KEY})")
}

fn expect_alter_table(stream: &mut StdStream) {
    assert!(expect_simple(stream).starts_with("ALTER TABLE \"_silent_migrations\""));
    send_command(stream, "ALTER TABLE", b'I');
}

#[test]
fn migrations_apply_in_version_order() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), expected_advisory_lock());
        send_command(stream, "SELECT 1", b'I');
        assert!(
            expect_simple(stream).starts_with("CREATE TABLE IF NOT EXISTS \"_silent_migrations\"")
        );
        send_command(stream, "CREATE TABLE", b'I');
        expect_alter_table(stream);

        let (sql, params) = read_extended_params(stream);
        assert_eq!(sql, expected_migration_select());
        assert!(params.is_empty());
        send_rows(
            stream,
            &[("version", 20), ("name", 25), ("checksum", 25)],
            &[],
            "SELECT 0",
        );

        for (version, sql_text) in [
            (1, "CREATE TABLE one (id int)"),
            (2, "CREATE TABLE two (id int)"),
        ] {
            assert_eq!(expect_simple(stream), "BEGIN");
            send_command(stream, "BEGIN", b'T');
            assert_eq!(expect_simple(stream), sql_text);
            send_command(stream, "CREATE TABLE", b'T');
            let (sql, params) = read_extended_params(stream);
            assert_eq!(sql, migration_insert_sql());
            let version_text = version.to_string();
            assert_eq!(params[0].as_deref(), Some(version_text.as_bytes()));
            assert_eq!(
                params[2].as_deref(),
                Some(migration_checksum(sql_text).as_bytes())
            );
            send(stream, b'1', &[]);
            send(stream, b'2', &[]);
            send(stream, b'n', &[]);
            send_command(stream, "INSERT 0 1", b'T');
            assert_eq!(expect_simple(stream), "COMMIT");
            send_command(stream, "COMMIT", b'I');
        }
        assert_eq!(expect_simple(stream), expected_advisory_unlock());
        send_command(stream, "SELECT 1", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let migrations = vec![
                Migration::new(2, "two", "CREATE TABLE two (id int)"),
                Migration::new(1, "one", "CREATE TABLE one (id int)"),
            ];
            let mut runner = MigrationRunner::new(&mut client);
            let report = runner.apply(&migrations).await?;
            assert_eq!(report.applied, vec![1, 2]);
            assert!(report.skipped.is_empty());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn migrations_second_run_is_idempotent() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), expected_advisory_lock());
        send_command(stream, "SELECT 1", b'I');
        assert!(
            expect_simple(stream).starts_with("CREATE TABLE IF NOT EXISTS \"_silent_migrations\"")
        );
        send_command(stream, "CREATE TABLE", b'I');
        expect_alter_table(stream);
        let (sql, _) = read_extended_params(stream);
        assert_eq!(sql, expected_migration_select());
        let checksum_one = migration_checksum("SELECT 1");
        let checksum_two = migration_checksum("SELECT 2");
        send_rows(
            stream,
            &[("version", 20), ("name", 25), ("checksum", 25)],
            &[
                vec![Some("1"), Some("one"), Some(checksum_one.as_str())],
                vec![Some("2"), Some("two"), Some(checksum_two.as_str())],
            ],
            "SELECT 2",
        );
        assert_eq!(expect_simple(stream), expected_advisory_unlock());
        send_command(stream, "SELECT 1", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let migrations = vec![
                Migration::new(1, "one", "SELECT 1"),
                Migration::new(2, "two", "SELECT 2"),
            ];
            let mut runner = MigrationRunner::new(&mut client);
            let report = runner.apply(&migrations).await?;
            assert!(report.applied.is_empty());
            assert_eq!(report.skipped, vec![1, 2]);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn migrations_roll_back_on_sql_error() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), expected_advisory_lock());
        send_command(stream, "SELECT 1", b'I');
        assert!(
            expect_simple(stream).starts_with("CREATE TABLE IF NOT EXISTS \"_silent_migrations\"")
        );
        send_command(stream, "CREATE TABLE", b'I');
        expect_alter_table(stream);
        let (_, _) = read_extended_params(stream);
        send_rows(
            stream,
            &[("version", 20), ("name", 25), ("checksum", 25)],
            &[],
            "SELECT 0",
        );

        assert_eq!(expect_simple(stream), "BEGIN");
        send_command(stream, "BEGIN", b'T');
        assert_eq!(expect_simple(stream), "SELECT * FROM missing");
        send(
            stream,
            b'E',
            &server_error("42P01", "relation does not exist"),
        );
        send_ready(stream, b'E');
        assert_eq!(expect_simple(stream), "ROLLBACK");
        send_command(stream, "ROLLBACK", b'I');
        assert_eq!(expect_simple(stream), expected_advisory_unlock());
        send_command(stream, "SELECT 1", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let migrations = vec![Migration::new(1, "broken", "SELECT * FROM missing")];
            let mut runner = MigrationRunner::new(&mut client);
            let error = runner.apply(&migrations).await;
            match error {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::UNDEFINED_TABLE);
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn migration_status_lists_applied_and_pending() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert!(
            expect_simple(stream).starts_with("CREATE TABLE IF NOT EXISTS \"_silent_migrations\"")
        );
        send_command(stream, "CREATE TABLE", b'I');
        expect_alter_table(stream);
        let (_, _) = read_extended_params(stream);
        send_rows(
            stream,
            &[("version", 20), ("name", 25), ("checksum", 25)],
            &[vec![Some("1"), Some("one"), Some("stored-checksum")]],
            "SELECT 1",
        );
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let migrations = vec![
                Migration::new(1, "one", "SELECT 1"),
                Migration::new(2, "two", "SELECT 2"),
            ];
            let mut runner = MigrationRunner::new(&mut client);
            let status = runner.status(&migrations).await?;
            assert_eq!(status.applied.len(), 1);
            assert_eq!(status.applied[0].version, 1);
            assert_eq!(status.applied[0].checksum, "stored-checksum");
            assert_eq!(status.pending.len(), 1);
            assert_eq!(status.pending[0].version, 2);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_copy_notify_migrations() {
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

            client
                .simple_query("DROP TABLE IF EXISTS silent_copy_demo")
                .await?;
            client
                .simple_query("CREATE TABLE silent_copy_demo (id int, name text)")
                .await?;
            let mut copy = client.copy_in("COPY silent_copy_demo FROM STDIN").await?;
            copy.write(b"1\tone\n2\ttwo\n").await?;
            assert_eq!(copy.finish().await?, 2);

            let mut output = Vec::new();
            {
                let mut copy = client.copy_out("COPY silent_copy_demo TO STDOUT").await?;
                while let Some(chunk) = copy.read_chunk().await? {
                    output.extend_from_slice(chunk);
                }
            }
            assert_eq!(output, b"1\tone\n2\ttwo\n");

            client.listen("silent_events").await?;
            client.notify("silent_events", "hello").await?;
            let notification = client
                .next_notification(Some(Duration::from_secs(5)))
                .await?
                .ok_or_else(|| PgError::Conversion("уведомление не получено"))?;
            assert_eq!(notification.channel, "silent_events");
            assert_eq!(notification.payload, "hello");
            client.unlisten("silent_events").await?;

            let version = 9_000_000_001i64;
            let migrations = vec![Migration::new(
                version,
                "silent_copy_demo",
                "CREATE TABLE IF NOT EXISTS silent_copy_demo (id int, name text)",
            )];
            {
                let mut runner = MigrationRunner::new(&mut client);
                runner.ensure_table().await?;
                let report = runner.apply(&migrations).await?;
                assert_eq!(report.applied, vec![version]);
                let status = runner.status(&migrations).await?;
                assert!(status.pending.is_empty());
            }
            client
                .simple_query(&format!(
                    "DELETE FROM \"_silent_migrations\" WHERE version = {version}"
                ))
                .await?;
            client
                .simple_query("DROP TABLE IF EXISTS silent_copy_demo")
                .await?;
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn unlisten_and_unlisten_all_build_expected_sql() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "UNLISTEN \"events\"");
        send_command(stream, "UNLISTEN", b'I');
        assert_eq!(expect_simple(stream), "UNLISTEN *");
        send_command(stream, "UNLISTEN", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            client.unlisten("events").await?;
            client.unlisten_all().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn listener_receives_multiple_channels_after_timeout() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "LISTEN \"alpha\"");
        send_command(stream, "LISTEN", b'I');
        assert_eq!(expect_simple(stream), "LISTEN \"beta\"");
        send_command(stream, "LISTEN", b'I');
        thread::sleep(Duration::from_millis(80));
        send(stream, b'A', &notification_body(1, "alpha", "first"));
        send(stream, b'A', &notification_body(2, "beta", "second"));
        assert_eq!(expect_simple(stream), "UNLISTEN \"alpha\"");
        send_command(stream, "UNLISTEN", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut listener = PgListener::connect(config(address)).await?;
            listener.listen_many(&["alpha", "beta"]).await?;
            assert_eq!(
                listener
                    .channels()
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                vec!["alpha", "beta"]
            );
            assert!(listener
                .next(Some(Duration::from_millis(20)))
                .await?
                .is_none());
            assert!(listener.is_connected());

            let first = listener
                .next(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("нет первого уведомления"))?;
            assert_eq!(
                (first.channel.as_str(), first.payload.as_str()),
                ("alpha", "first")
            );
            let second = listener
                .next(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("нет второго уведомления"))?;
            assert_eq!(
                (second.channel.as_str(), second.payload.as_str()),
                ("beta", "second")
            );

            listener.unlisten("alpha").await?;
            assert_eq!(
                listener
                    .channels()
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                vec!["beta"]
            );
            listener.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn listener_buffers_notifications_and_drops_oldest_beyond_queue_limit() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "LISTEN \"alpha\"");
        send_command(stream, "LISTEN", b'I');
        assert_eq!(expect_simple(stream), "LISTEN \"beta\"");
        send(stream, b'A', &notification_body(1, "alpha", "one"));
        send(stream, b'A', &notification_body(2, "beta", "two"));
        send(stream, b'A', &notification_body(3, "alpha", "three"));
        send(stream, b'A', &notification_body(4, "beta", "four"));
        send_command(stream, "LISTEN", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let options = ListenerOptions::default()
                .max_queued(2)
                .auto_reconnect(false);
            let mut listener = PgListener::connect_with_options(config(address), options).await?;
            listener.listen_many(&["alpha", "beta"]).await?;
            assert_eq!(listener.queued(), 0);

            let first = listener
                .next(None)
                .await?
                .ok_or_else(|| PgError::Conversion("нет первого уведомления"))?;
            assert_eq!(first.payload, "one");
            assert_eq!(listener.queued(), 2);
            assert_eq!(listener.dropped(), 1);

            let third = listener
                .next(None)
                .await?
                .ok_or_else(|| PgError::Conversion("нет третьего уведомления"))?;
            let fourth = listener
                .next(None)
                .await?
                .ok_or_else(|| PgError::Conversion("нет четвёртого уведомления"))?;
            assert_eq!(
                (third.channel.as_str(), third.payload.as_str()),
                ("alpha", "three")
            );
            assert_eq!(
                (fourth.channel.as_str(), fourth.payload.as_str()),
                ("beta", "four")
            );
            assert!(listener
                .next(Some(Duration::from_millis(50)))
                .await?
                .is_none());
            listener.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn listener_reconnects_and_restores_channels_after_disconnect() {
    let address = spawn_server_sequence(|index, stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "LISTEN \"events\"");
        send_command(stream, "LISTEN", b'I');
        if index == 0 {
            send(stream, b'A', &notification_body(1, "events", "first"));
        } else {
            send(stream, b'A', &notification_body(2, "events", "second"));
            let _ = stream.read(&mut [0u8; 1]);
        }
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let options = ListenerOptions::default()
                .auto_reconnect(false)
                .reconnect_attempts(3)
                .reconnect_delay(Duration::from_millis(1), Duration::from_millis(5));
            let mut listener = PgListener::connect_with_options(config(address), options).await?;
            listener.listen("events").await?;
            let first = listener
                .next(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("нет первого уведомления"))?;
            assert_eq!(first.payload, "first");

            let error = listener.next(Some(Duration::from_secs(2))).await;
            assert!(matches!(error, Err(PgError::Closed) | Err(PgError::Io(_))));
            assert!(!listener.is_connected());

            listener.reconnect().await?;
            assert!(listener.is_connected());
            assert_eq!(
                listener
                    .channels()
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                vec!["events"]
            );
            let second = listener
                .next(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("нет второго уведомления"))?;
            assert_eq!(second.payload, "second");
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn listener_auto_reconnects_when_option_enabled() {
    let address = spawn_server_sequence(|index, stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "LISTEN \"events\"");
        send_command(stream, "LISTEN", b'I');
        if index == 0 {
            send(stream, b'A', &notification_body(1, "events", "first"));
        } else {
            send(stream, b'A', &notification_body(2, "events", "second"));
            let _ = stream.read(&mut [0u8; 1]);
        }
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let options = ListenerOptions::default()
                .auto_reconnect(true)
                .reconnect_attempts(2)
                .reconnect_delay(Duration::from_millis(1), Duration::from_millis(2));
            let mut listener = PgListener::connect_with_options(config(address), options).await?;
            listener.listen("events").await?;
            let first = listener
                .next(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("нет первого уведомления"))?;
            assert_eq!(first.payload, "first");
            let second = listener
                .next(Some(Duration::from_secs(2)))
                .await?
                .ok_or_else(|| PgError::Conversion("автопереподключение не сработало"))?;
            assert_eq!(second.payload, "second");
            assert!(listener.is_connected());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

struct ExtendedRequest {
    sql: String,
    parameter_oids: Vec<i32>,
    parameter_formats: Vec<i16>,
    parameters: Vec<Option<Vec<u8>>>,
    result_formats: Vec<i16>,
}

fn read_extended_request(stream: &mut StdStream) -> ExtendedRequest {
    let (tag, body) = read_frontend(stream);
    assert_eq!(tag, b'P');
    let mut reader = BodyReader::new(&body);
    let _name = reader.cstr();
    let sql = reader.cstr();
    let oid_count = reader.i16();
    let mut parameter_oids = Vec::new();
    for _ in 0..oid_count {
        parameter_oids.push(reader.i32());
    }
    let mut request = ExtendedRequest {
        sql,
        parameter_oids,
        parameter_formats: Vec::new(),
        parameters: Vec::new(),
        result_formats: Vec::new(),
    };
    loop {
        let (tag, body) = read_frontend(stream);
        match tag {
            b'S' => break,
            b'B' => {
                let mut reader = BodyReader::new(&body);
                let _portal = reader.cstr();
                let _statement = reader.cstr();
                let format_count = reader.i16();
                for _ in 0..format_count {
                    request.parameter_formats.push(reader.i16());
                }
                let count = reader.i16();
                for _ in 0..count {
                    let length = reader.i32();
                    if length < 0 {
                        request.parameters.push(None);
                    } else {
                        request
                            .parameters
                            .push(Some(reader.take(length as usize).to_vec()));
                    }
                }
                let result_count = reader.i16();
                for _ in 0..result_count {
                    request.result_formats.push(reader.i16());
                }
            }
            _ => {}
        }
    }
    request
}

fn send_binary_result(
    stream: &mut StdStream,
    columns: &[(&str, i32)],
    rows: &[Vec<Option<Vec<u8>>>],
    tag: &str,
    status: u8,
) {
    send(stream, b'1', &[]);
    send(stream, b'2', &[]);
    send(stream, b'T', &row_description_format(columns, 1));
    for row in rows {
        let values: Vec<Option<&[u8]>> = row.iter().map(|value| value.as_deref()).collect();
        send(stream, b'D', &data_row_binary(&values));
    }
    send_command(stream, tag, status);
}

#[test]
fn binary_params_round_trip_all_supported_types() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9");
        assert_eq!(
            request.parameter_oids,
            vec![21, 23, 20, 700, 701, 16, 25, 17, 23]
        );
        assert_eq!(request.parameter_formats, vec![1, 1, 1, 1, 1, 1, 0, 1, 0]);
        assert_eq!(request.parameters[0], Some((-2i16).to_be_bytes().to_vec()));
        assert_eq!(request.parameters[1], Some(7i32.to_be_bytes().to_vec()));
        assert_eq!(request.parameters[2], Some((-3i64).to_be_bytes().to_vec()));
        assert_eq!(request.parameters[3], Some(1.5f32.to_be_bytes().to_vec()));
        assert_eq!(
            request.parameters[4],
            Some((-2.25f64).to_be_bytes().to_vec())
        );
        assert_eq!(request.parameters[5], Some(vec![1]));
        assert_eq!(request.parameters[6], Some(b"hi".to_vec()));
        assert_eq!(request.parameters[7], Some(vec![0xde, 0xad]));
        assert_eq!(request.parameters[8], None);
        assert_eq!(request.result_formats, vec![1]);

        send_binary_result(
            stream,
            &[
                ("a", 21),
                ("b", 23),
                ("c", 20),
                ("d", 700),
                ("e", 701),
                ("f", 16),
                ("g", 25),
                ("h", 17),
                ("i", 23),
            ],
            &[vec![
                Some(5i16.to_be_bytes().to_vec()),
                Some(7i32.to_be_bytes().to_vec()),
                Some((-9i64).to_be_bytes().to_vec()),
                Some(1.5f32.to_be_bytes().to_vec()),
                Some((-2.25f64).to_be_bytes().to_vec()),
                Some(vec![1]),
                Some(b"hi".to_vec()),
                Some(vec![0xaa, 0xbb]),
                None,
            ]],
            "SELECT 1",
            b'I',
        );

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let result = client
                .query_params_binary(
                    "SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9",
                    &[
                        PgParam::i16(-2),
                        PgParam::i32(7),
                        PgParam::i64(-3),
                        PgParam::f32(1.5),
                        PgParam::f64(-2.25),
                        PgParam::bool(true),
                        PgParam::text("hi"),
                        PgParam::bytea([0xde, 0xad]),
                        PgParam::null(23),
                    ],
                )
                .await?;
            let row = result
                .first()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(row.get_binary_i16(0)?, Some(5));
            assert_eq!(row.get_binary_i32(1)?, Some(7));
            assert_eq!(row.get_binary_i64(2)?, Some(-9));
            assert_eq!(row.get_binary_f32(3)?, Some(1.5));
            assert_eq!(row.get_binary_f64(4)?, Some(-2.25));
            assert_eq!(row.get_binary_bool(5)?, Some(true));
            assert_eq!(row.get_binary_text(6)?, Some("hi"));
            assert_eq!(row.get_binary_bytes(7)?, Some(&[0xaa, 0xbb][..]));
            assert_eq!(row.get_binary(8, PgType::Int4)?, None);
            assert_eq!(result.command_tag, "SELECT 1");
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn mixed_text_and_binary_params_use_per_parameter_formats() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT $1, $2, $3");
        assert_eq!(request.parameter_oids, vec![25, 23, 25]);
        assert_eq!(request.parameter_formats, vec![0, 1, 0]);
        assert_eq!(request.parameters[0], Some(b"hello".to_vec()));
        assert_eq!(request.parameters[1], Some((-7i32).to_be_bytes().to_vec()));
        assert_eq!(request.parameters[2], None);
        send_binary_result(
            stream,
            &[("a", 25), ("b", 23), ("c", 25)],
            &[vec![
                Some(b"hello".to_vec()),
                Some((-7i32).to_be_bytes().to_vec()),
                None,
            ]],
            "SELECT 1",
            b'I',
        );
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let result = client
                .query_params_binary(
                    "SELECT $1, $2, $3",
                    &[PgParam::text("hello"), PgParam::i32(-7), PgParam::null(25)],
                )
                .await?;
            let row = result
                .first()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(row.get_binary_text(0)?, Some("hello"));
            assert_eq!(row.get_binary_i32(1)?, Some(-7));
            assert_eq!(row.get_binary_text(2)?, None);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn binary_params_server_error_keeps_connection_usable() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(
            stream,
            b'E',
            &server_error("23505", "duplicate key value violates unique constraint"),
        );
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client
                .query_params_binary("INSERT INTO users VALUES ($1)", &[PgParam::i32(1)])
                .await;
            match error {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::UNIQUE_VIOLATION);
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn execute_binary_returns_affected_rows() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'n', &[]);
        send_command(stream, "UPDATE 3", b'I');
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let affected = client
                .execute_binary("UPDATE users SET name = $1", &[PgParam::text("x")])
                .await?;
            assert_eq!(affected, 3);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn binary_params_encode_integer_bounds_and_null_bytea() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let request = read_extended_request(stream);
        assert_eq!(request.parameter_oids, vec![23, 23, 20, 20, 17]);
        assert_eq!(request.parameter_formats, vec![1, 1, 1, 1, 0]);
        assert_eq!(request.parameters[0], Some(i32::MIN.to_be_bytes().to_vec()));
        assert_eq!(request.parameters[1], Some(i32::MAX.to_be_bytes().to_vec()));
        assert_eq!(request.parameters[2], Some(i64::MIN.to_be_bytes().to_vec()));
        assert_eq!(request.parameters[3], Some(i64::MAX.to_be_bytes().to_vec()));
        assert_eq!(request.parameters[4], None);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'n', &[]);
        send_command(stream, "SELECT 0", b'I');
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let result = client
                .query_params_binary(
                    "SELECT $1, $2, $3, $4, $5",
                    &[
                        PgParam::i32(i32::MIN),
                        PgParam::i32(i32::MAX),
                        PgParam::i64(i64::MIN),
                        PgParam::i64(i64::MAX),
                        PgParam::null(17),
                    ],
                )
                .await?;
            assert!(result.rows.is_empty());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn binary_array_and_json_params_round_trip() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9");
        assert_eq!(
            request.parameter_oids,
            vec![1007, 1016, 1009, 1022, 1000, 114, 3802, 1007, 1007]
        );
        assert_eq!(request.parameter_formats, vec![1]);

        let ints = array_payload(
            23,
            &[(3, 1)],
            &[
                Some(&1i32.to_be_bytes()),
                None,
                Some(&(-7i32).to_be_bytes()),
            ],
        );
        let longs = array_payload(20, &[(1, 1)], &[Some(&5i64.to_be_bytes())]);
        let texts = array_payload(25, &[(3, 1)], &[Some("a".as_bytes()), None, Some(b"")]);
        let floats = array_payload(701, &[(1, 1)], &[Some(&1.5f64.to_be_bytes())]);
        let bools = array_payload(16, &[(2, 1)], &[Some(&[1]), Some(&[0])]);
        let empty = array_payload(23, &[], &[]);
        let nested = array_payload(
            23,
            &[(2, 1), (2, 1)],
            &[
                Some(&1i32.to_be_bytes()),
                Some(&2i32.to_be_bytes()),
                Some(&3i32.to_be_bytes()),
                Some(&4i32.to_be_bytes()),
            ],
        );

        assert_eq!(request.parameters[0], Some(ints.clone()));
        assert_eq!(request.parameters[1], Some(longs.clone()));
        assert_eq!(request.parameters[2], Some(texts.clone()));
        assert_eq!(request.parameters[3], Some(floats.clone()));
        assert_eq!(request.parameters[4], Some(bools.clone()));
        assert_eq!(request.parameters[5], Some(b"{\"x\":1}".to_vec()));
        let mut jsonb = vec![1u8];
        jsonb.extend_from_slice(b"[1,2]");
        assert_eq!(request.parameters[6], Some(jsonb.clone()));
        assert_eq!(request.parameters[7], Some(empty.clone()));
        assert_eq!(request.parameters[8], Some(nested.clone()));

        send_binary_result(
            stream,
            &[
                ("a", 1007),
                ("b", 1016),
                ("c", 1009),
                ("d", 1022),
                ("e", 1000),
                ("f", 114),
                ("g", 3802),
                ("h", 1007),
                ("i", 1007),
            ],
            &[vec![
                Some(ints),
                Some(longs),
                Some(texts),
                Some(floats),
                Some(bools),
                Some(b"{\"x\":1}".to_vec()),
                Some(jsonb),
                Some(empty),
                Some(nested),
            ]],
            "SELECT 1",
            b'I',
        );
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let result = client
                .query_params_binary(
                    "SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9",
                    &[
                        PgParam::int4_array(&[Some(1), None, Some(-7)]),
                        PgParam::int8_array(&[Some(5)]),
                        PgParam::text_array(&[Some("a"), None, Some("")]),
                        PgParam::float8_array(&[Some(1.5)]),
                        PgParam::bool_array(&[Some(true), Some(false)]),
                        PgParam::json(&serde_json::json!({"x": 1})),
                        PgParam::jsonb(&serde_json::json!([1, 2])),
                        PgParam::int4_array(&[]),
                        PgParam::array_nd(
                            1007,
                            23,
                            &[2, 2],
                            &[
                                Some(1i32.to_be_bytes().to_vec()),
                                Some(2i32.to_be_bytes().to_vec()),
                                Some(3i32.to_be_bytes().to_vec()),
                                Some(4i32.to_be_bytes().to_vec()),
                            ],
                        )?,
                    ],
                )
                .await?;
            let row = result
                .first()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(
                row.get_binary_array_i32(0)?,
                Some(vec![Some(1), None, Some(-7)])
            );
            assert_eq!(row.get_binary_array_i64(1)?, Some(vec![Some(5)]));
            assert_eq!(
                row.get_binary_array_text(2)?,
                Some(vec![Some("a"), None, Some("")])
            );
            assert_eq!(row.get_binary_array_f64(3)?, Some(vec![Some(1.5)]));
            assert_eq!(
                row.get_binary_array_bool(4)?,
                Some(vec![Some(true), Some(false)])
            );
            assert_eq!(row.get_json(5)?, Some(serde_json::json!({"x": 1})));
            assert_eq!(row.get_jsonb(6)?, Some(serde_json::json!([1, 2])));
            assert_eq!(
                row.get_binary_array_i32(7)?,
                Some(Vec::<Option<i32>>::new())
            );
            assert_eq!(
                row.get_binary_array_i32(8)?,
                Some(vec![Some(1), Some(2), Some(3), Some(4)])
            );
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn binary_array_decode_rejects_wrong_oid_and_truncated_payload() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        let wrong_oid = array_payload(20, &[(1, 1)], &[Some(&1i64.to_be_bytes())]);
        let mut truncated = array_payload(23, &[(2, 1)], &[Some(&1i32.to_be_bytes())]);
        truncated.truncate(truncated.len() - 2);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(
            stream,
            b'T',
            &row_description_format(&[("a", 1007), ("b", 1007)], 1),
        );
        send(
            stream,
            b'D',
            &data_row_binary(&[Some(&wrong_oid), Some(&truncated)]),
        );
        send_command(stream, "SELECT 1", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let result = client
                .query_params_binary("SELECT a, b FROM arrays", &[])
                .await?;
            let row = result
                .first()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert!(matches!(
                row.get_binary_array_i32(0),
                Err(PgError::Conversion(_))
            ));
            assert!(matches!(
                row.get_binary_array_i32(1),
                Err(PgError::Protocol(_)) | Err(PgError::Conversion(_))
            ));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_reads_thousand_rows_one_by_one() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT value FROM numbers");
        assert_eq!(request.result_formats, vec![1]);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description_format(&[("value", 23)], 1));
        for index in 0..1000i32 {
            send(
                stream,
                b'D',
                &data_row_binary(&[Some(&index.to_be_bytes())]),
            );
        }
        send_command(stream, "SELECT 1000", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_stream("SELECT value FROM numbers", &[])
                .await?;
            assert_eq!(stream.columns().len(), 1);
            assert_eq!(stream.column_types(), vec![Some(PgType::Int4)]);
            let mut count = 0i32;
            let mut last = None;
            while let Some(row) = stream.next_row().await? {
                assert_eq!(row.get_binary_i32(0)?, Some(count));
                last = row.get_binary_i32(0)?;
                count += 1;
            }
            assert_eq!(count, 1000);
            assert_eq!(last, Some(999));
            assert_eq!(stream.command_tag(), Some("SELECT 1000"));
            assert_eq!(stream.affected(), 1000);
            assert!(stream.is_finished());
            assert!(stream.next_row().await?.is_none());
            drop(stream);
            assert!(!client.is_stream_active());
            let result = client.simple_query("SELECT 1").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(1));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_early_exit_close_drains_and_reuses_connection() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description_format(&[("value", 23)], 1));
        for index in 0..5i32 {
            send(
                stream,
                b'D',
                &data_row_binary(&[Some(&index.to_be_bytes())]),
            );
        }
        send_command(stream, "SELECT 5", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("7")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_stream("SELECT value FROM numbers", &[])
                .await?;
            let first = stream
                .next_row()
                .await?
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(first.get_binary_i32(0)?, Some(0));
            let second = stream
                .next_row()
                .await?
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(second.get_binary_i32(0)?, Some(1));
            stream.close().await?;
            assert!(!client.is_stream_active());
            let result = client.simple_query("SELECT 1").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(7));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_drop_requires_recover_before_next_query() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description_format(&[("value", 23)], 1));
        for index in 0..3i32 {
            send(
                stream,
                b'D',
                &data_row_binary(&[Some(&index.to_be_bytes())]),
            );
        }
        send_command(stream, "SELECT 3", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            {
                let mut stream = client
                    .query_stream("SELECT value FROM numbers", &[])
                    .await?;
                assert!(stream.next_row().await?.is_some());
            }
            assert!(client.is_stream_active());
            assert!(matches!(
                client.simple_query("SELECT 1").await,
                Err(PgError::Protocol(_))
            ));
            client.recover().await?;
            assert!(!client.is_stream_active());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_server_error_mid_result_keeps_connection_usable() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description_format(&[("value", 23)], 1));
        for index in 0..2i32 {
            send(
                stream,
                b'D',
                &data_row_binary(&[Some(&index.to_be_bytes())]),
            );
        }
        send(stream, b'E', &server_error("57014", "canceling statement"));
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_stream("SELECT value FROM numbers", &[])
                .await?;
            assert!(stream.next_row().await?.is_some());
            assert!(stream.next_row().await?.is_some());
            match stream.next_row().await {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::parse(b"57014").unwrap_or_default());
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_empty_result_reports_command_tag() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(
            stream,
            b'T',
            &row_description_format(&[("id", 23), ("name", 25)], 1),
        );
        send_command(stream, "SELECT 0", b'I');
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_stream("SELECT id, name FROM users WHERE false", &[])
                .await?;
            assert_eq!(
                stream.column_types(),
                vec![Some(PgType::Int4), Some(PgType::Text)]
            );
            assert!(stream.next_row().await?.is_none());
            assert_eq!(stream.command_tag(), Some("SELECT 0"));
            assert_eq!(stream.affected(), 0);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_text_format_uses_text_decoder() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let request = read_extended_request(stream);
        assert_eq!(request.result_formats, vec![0]);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description(&[("value", 23)]));
        send(stream, b'D', &data_row(&[Some("42")]));
        send_command(stream, "SELECT 1", b'I');
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client.query_stream_text("SELECT 42", &[]).await?;
            let row = stream
                .next_row()
                .await?
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(row.get_i32(0)?, Some(42));
            assert!(stream.next_row().await?.is_none());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_reports_broken_data_row_and_reuses_connection() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description_format(&[("value", 25)], 1));
        let mut broken = Vec::new();
        put_i16(&mut broken, 1);
        put_i32(&mut broken, 5);
        broken.push(b'x');
        send(stream, b'D', &broken);
        send_command(stream, "SELECT 1", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client.query_stream("SELECT value FROM broken", &[]).await?;
            assert!(matches!(stream.next_row().await, Err(PgError::Protocol(_))));
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_row_limit_stops_oversized_row() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description_format(&[("value", 25)], 1));
        send(stream, b'D', &data_row_binary(&[Some(&1i32.to_be_bytes())]));
        let large = vec![b'x'; 64];
        send(stream, b'D', &data_row_binary(&[Some(&large)]));
        send_command(stream, "SELECT 2", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_stream("SELECT value FROM numbers", &[])
                .await?
                .with_max_row_bytes(16);
            assert!(stream.next_row().await?.is_some());
            assert!(matches!(
                stream.next_row().await,
                Err(PgError::Conversion(_))
            ));
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_total_limit_stops_long_result() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description_format(&[("value", 23)], 1));
        for index in 0..10i32 {
            send(
                stream,
                b'D',
                &data_row_binary(&[Some(&index.to_be_bytes())]),
            );
        }
        send_command(stream, "SELECT 10", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_stream("SELECT value FROM numbers", &[])
                .await?
                .with_max_total_bytes(20);
            assert!(stream.next_row().await?.is_some());
            assert!(matches!(
                stream.next_row().await,
                Err(PgError::Conversion(_))
            ));
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_rejects_portal_suspend() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(stream, b'T', &row_description_format(&[("value", 23)], 1));
        send(stream, b's', &[]);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_stream("SELECT value FROM numbers", &[])
                .await?;
            assert!(matches!(
                stream.next_row().await,
                Err(PgError::Unsupported(_))
            ));
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn stream_rejects_copy_out() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_extended_request(stream);
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send_copy(stream, b'H', 0, 1);
        send(stream, b'c', &[]);
        send_command(stream, "COPY 0", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            match client.query_stream("COPY users TO STDOUT", &[]).await {
                Err(PgError::Unsupported(_)) => {}
                other => panic!("неожиданный результат: {other:?}"),
            }
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_binary_params_and_stream() {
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
            let result = client
                .query_params_binary(
                    "SELECT $1::int4, $2::int8, $3::float8, $4::bool, $5::text, $6::bytea, $7::int4",
                    &[
                        PgParam::i32(-7),
                        PgParam::i64(9_007_199_254_740_993),
                        PgParam::f64(-2.25),
                        PgParam::bool(true),
                        PgParam::text("привет"),
                        PgParam::bytea([0xde, 0xad, 0xbe, 0xef]),
                        PgParam::null(23),
                    ],
                )
                .await?;
            let row = result
                .first()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(row.get_binary_i32(0)?, Some(-7));
            assert_eq!(row.get_binary_i64(1)?, Some(9_007_199_254_740_993));
            assert_eq!(row.get_binary_f64(2)?, Some(-2.25));
            assert_eq!(row.get_binary_bool(3)?, Some(true));
            assert_eq!(row.get_binary_text(4)?, Some("привет"));
            assert_eq!(
                row.get_binary_bytes(5)?,
                Some(&[0xde, 0xad, 0xbe, 0xef][..])
            );
            assert_eq!(row.get_binary(6, PgType::Int4)?, None);

            let affected = client
                .execute_binary("SELECT $1::int4", &[PgParam::i32(1)])
                .await?;
            assert_eq!(affected, 1);

            let mut stream = client
                .query_stream("SELECT generate_series(1, $1::int4)", &[PgParam::i32(1000)])
                .await?;
            let mut count = 0i32;
            while let Some(row) = stream.next_row().await? {
                count += 1;
                assert_eq!(row.get_binary_i32(0)?, Some(count));
            }
            assert_eq!(count, 1000);
            assert_eq!(stream.command_tag(), Some("SELECT 1000"));
            drop(stream);

            let mut stream = client
                .query_stream("SELECT generate_series(1, $1::int4)", &[PgParam::i32(10)])
                .await?;
            assert!(stream.next_row().await?.is_some());
            stream.close().await?;
            assert_eq!(client.simple_query("SELECT 1").await?.rows.len(), 1);
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

struct PortalStart {
    sql: String,
    parameter_oids: Vec<i32>,
    parameters: Vec<Option<Vec<u8>>>,
    result_formats: Vec<i16>,
    max_rows: i32,
}

fn read_portal_start(stream: &mut StdStream) -> PortalStart {
    let (tag, body) = read_frontend(stream);
    assert_eq!(tag, b'P');
    let mut reader = BodyReader::new(&body);
    let _name = reader.cstr();
    let sql = reader.cstr();
    let oid_count = reader.i16();
    let mut parameter_oids = Vec::new();
    for _ in 0..oid_count {
        parameter_oids.push(reader.i32());
    }
    let mut start = PortalStart {
        sql,
        parameter_oids,
        parameters: Vec::new(),
        result_formats: Vec::new(),
        max_rows: 0,
    };
    loop {
        let (tag, body) = read_frontend(stream);
        match tag {
            b'B' => {
                let mut reader = BodyReader::new(&body);
                let _portal = reader.cstr();
                let _statement = reader.cstr();
                let format_count = reader.i16();
                for _ in 0..format_count {
                    let _ = reader.i16();
                }
                let count = reader.i16();
                for _ in 0..count {
                    let length = reader.i32();
                    if length < 0 {
                        start.parameters.push(None);
                    } else {
                        start
                            .parameters
                            .push(Some(reader.take(length as usize).to_vec()));
                    }
                }
                let result_count = reader.i16();
                for _ in 0..result_count {
                    start.result_formats.push(reader.i16());
                }
            }
            b'D' => {}
            b'E' => {
                let mut reader = BodyReader::new(&body);
                let _portal = reader.cstr();
                start.max_rows = reader.i32();
                break;
            }
            other => panic!("неожиданное сообщение portal: {other}"),
        }
    }
    expect_flush(stream);
    start
}

fn expect_flush(stream: &mut StdStream) {
    let (tag, _) = read_frontend(stream);
    assert_eq!(tag, b'H');
}

fn read_execute_max_rows(stream: &mut StdStream) -> i32 {
    let (tag, body) = read_frontend(stream);
    assert_eq!(tag, b'E');
    let mut reader = BodyReader::new(&body);
    let _portal = reader.cstr();
    let max_rows = reader.i32();
    expect_flush(stream);
    max_rows
}

fn expect_sync(stream: &mut StdStream) {
    let (tag, _) = read_frontend(stream);
    assert_eq!(tag, b'S');
}

fn send_binary_rows(stream: &mut StdStream, values: &[i32]) {
    for value in values {
        send(
            stream,
            b'D',
            &data_row_binary(&[Some(&value.to_be_bytes())]),
        );
    }
}

fn send_portal_head(stream: &mut StdStream) {
    send(stream, b'1', &[]);
    send(stream, b'2', &[]);
    send(stream, b'T', &row_description_format(&[("value", 23)], 1));
}

#[test]
fn portal_batches_of_ten_read_all_rows_without_intermediate_sync() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let start = read_portal_start(stream);
        assert_eq!(start.sql, "SELECT value FROM numbers");
        assert_eq!(start.max_rows, 10);
        assert_eq!(start.result_formats, vec![1]);
        send_portal_head(stream);
        let mut delivered = 0i32;
        let mut batch = 0;
        while delivered < 25 {
            if batch > 0 {
                assert_eq!(read_execute_max_rows(stream), 10);
            }
            let take = (25 - delivered).min(10);
            let values: Vec<i32> = (delivered..delivered + take).collect();
            send_binary_rows(stream, &values);
            delivered += take;
            if delivered < 25 {
                send(stream, b's', &[]);
            } else {
                let mut command = Vec::new();
                put_cstr(&mut command, "SELECT 25");
                send(stream, b'C', &command);
            }
            batch += 1;
        }
        expect_sync(stream);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_portal("SELECT value FROM numbers", &[], 10)
                .await?;
            assert_eq!(stream.batch_size(), 10);
            assert_eq!(stream.column_types(), vec![Some(PgType::Int4)]);
            let mut sizes = Vec::new();
            let mut values = Vec::new();
            while let Some(batch) = stream.next_batch().await? {
                sizes.push(batch.len());
                for row in &batch {
                    values.push(row.get_binary_i32(0)?);
                }
            }
            assert_eq!(sizes, vec![10, 10, 5]);
            assert_eq!(values.len(), 25);
            assert_eq!(values[0], Some(0));
            assert_eq!(values[24], Some(24));
            assert_eq!(stream.command_tag(), Some("SELECT 25"));
            assert_eq!(stream.affected(), 25);
            assert_eq!(stream.total_rows(), 25);
            assert!(stream.is_finished());
            assert!(stream.next_batch().await?.is_none());
            drop(stream);
            assert!(!client.is_stream_active());
            assert!(!client.is_portal_active());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_batch_size_one_autofetches_with_next_row() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let start = read_portal_start(stream);
        assert_eq!(start.max_rows, 1);
        assert_eq!(start.parameter_oids, vec![23]);
        assert_eq!(start.parameters[0], Some(5i32.to_be_bytes().to_vec()));
        send_portal_head(stream);
        for value in 0..5i32 {
            if value > 0 {
                assert_eq!(read_execute_max_rows(stream), 1);
            }
            send_binary_rows(stream, &[value]);
            if value < 4 {
                send(stream, b's', &[]);
            }
        }
        let mut command = Vec::new();
        put_cstr(&mut command, "SELECT 5");
        send(stream, b'C', &command);
        expect_sync(stream);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_portal(
                    "SELECT value FROM numbers WHERE start = $1",
                    &[PgParam::i32(5)],
                    1,
                )
                .await?;
            let mut seen = Vec::new();
            while let Some(row) = stream.next_row().await? {
                seen.push(row.get_binary_i32(0)?);
            }
            assert_eq!(seen, vec![Some(0), Some(1), Some(2), Some(3), Some(4)]);
            assert_eq!(stream.command_tag(), Some("SELECT 5"));
            assert!(stream.is_finished());
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_streams_thousand_rows_in_batches_of_ten() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let start = read_portal_start(stream);
        assert_eq!(start.max_rows, 10);
        send_portal_head(stream);
        let mut delivered = 0i32;
        while delivered < 1000 {
            if delivered > 0 {
                assert_eq!(read_execute_max_rows(stream), 10);
            }
            let values: Vec<i32> = (delivered..delivered + 10).collect();
            send_binary_rows(stream, &values);
            delivered += 10;
            if delivered < 1000 {
                send(stream, b's', &[]);
            }
        }
        let mut command = Vec::new();
        put_cstr(&mut command, "SELECT 1000");
        send(stream, b'C', &command);
        expect_sync(stream);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_portal("SELECT value FROM numbers", &[], 10)
                .await?;
            let mut count = 0;
            while stream.next_batch().await?.is_some() {
                count += 1;
            }
            assert_eq!(count, 100);
            assert_eq!(stream.total_rows(), 1000);
            assert_eq!(stream.affected(), 1000);
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_early_exit_closes_portal_and_reuses_connection() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let start = read_portal_start(stream);
        assert_eq!(start.max_rows, 5);
        send_portal_head(stream);
        send_binary_rows(stream, &[0, 1, 2, 3, 4]);
        send(stream, b's', &[]);

        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'C');
        let mut reader = BodyReader::new(&body);
        assert_eq!(reader.take(1), b"P");
        assert_eq!(reader.cstr(), "");
        expect_sync(stream);
        send(stream, b'3', &[]);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("7")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_portal("SELECT value FROM numbers", &[], 5)
                .await?;
            assert_eq!(
                stream
                    .next_row()
                    .await?
                    .and_then(|row| row.get_binary_i32(0).ok().flatten()),
                Some(0)
            );
            assert_eq!(
                stream
                    .next_row()
                    .await?
                    .and_then(|row| row.get_binary_i32(0).ok().flatten()),
                Some(1)
            );
            stream.close().await?;
            assert!(!client.is_stream_active());
            assert!(!client.is_portal_active());
            let result = client.simple_query("SELECT 1").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(7));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_server_error_between_batches_keeps_connection_usable() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_portal_start(stream);
        send_portal_head(stream);
        send_binary_rows(stream, &[0, 1, 2]);
        send(stream, b's', &[]);

        assert_eq!(read_execute_max_rows(stream), 3);
        send(stream, b'E', &server_error("57014", "canceling statement"));
        expect_sync(stream);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_portal("SELECT value FROM numbers", &[], 3)
                .await?;
            let batch = stream
                .next_batch()
                .await?
                .ok_or_else(|| PgError::Conversion("нет батча"))?;
            assert_eq!(batch.len(), 3);
            match stream.next_batch().await {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::parse(b"57014").unwrap_or_default());
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            assert!(stream.is_finished());
            drop(stream);
            assert!(!client.is_stream_active());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_drop_requires_recover_and_resumes_sync() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_portal_start(stream);
        send_portal_head(stream);
        send_binary_rows(stream, &[0, 1]);
        send(stream, b's', &[]);

        expect_sync(stream);
        send_binary_rows(stream, &[2, 3]);
        let mut command = Vec::new();
        put_cstr(&mut command, "SELECT 4");
        send(stream, b'C', &command);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            {
                let mut stream = client
                    .query_portal("SELECT value FROM numbers", &[], 2)
                    .await?;
                assert!(stream.next_batch().await?.is_some());
            }
            assert!(client.is_stream_active());
            assert!(client.is_portal_active());
            assert!(matches!(
                client.simple_query("SELECT 1").await,
                Err(PgError::Protocol(_))
            ));
            client.recover().await?;
            assert!(!client.is_stream_active());
            assert!(!client.is_portal_active());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_finish_drains_all_batches() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_portal_start(stream);
        send_portal_head(stream);
        send_binary_rows(stream, &[0, 1]);
        send(stream, b's', &[]);
        assert_eq!(read_execute_max_rows(stream), 2);
        send_binary_rows(stream, &[2, 3]);
        let mut command = Vec::new();
        put_cstr(&mut command, "SELECT 4");
        send(stream, b'C', &command);
        expect_sync(stream);
        send_ready(stream, b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_portal("SELECT value FROM numbers", &[], 2)
                .await?;
            stream.finish().await?;
            assert!(stream.is_finished());
            assert_eq!(stream.command_tag(), Some("SELECT 4"));
            assert_eq!(stream.affected(), 4);
            assert_eq!(stream.total_rows(), 4);
            drop(stream);
            assert!(!client.is_portal_active());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_rejects_zero_batch_size_and_keeps_connection() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            assert!(matches!(
                client.query_portal("SELECT 1", &[], 0).await,
                Err(PgError::Config(_))
            ));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_row_limit_rejects_oversized_row_and_keeps_connection() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_portal_start(stream);
        send_portal_head(stream);
        let large = vec![b'x'; 64];
        send(stream, b'D', &data_row_binary(&[Some(&large)]));
        send(stream, b's', &[]);
        expect_sync(stream);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_portal("SELECT value FROM numbers", &[], 4)
                .await?
                .with_max_row_bytes(16);
            assert!(matches!(
                stream.next_batch().await,
                Err(PgError::Conversion(_))
            ));
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_total_row_limit_stops_long_result() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_portal_start(stream);
        send_portal_head(stream);
        send_binary_rows(stream, &[0, 1, 2]);
        send(stream, b's', &[]);
        expect_sync(stream);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut stream = client
                .query_portal("SELECT value FROM numbers", &[], 4)
                .await?
                .with_max_total_rows(2);
            assert!(matches!(
                stream.next_batch().await,
                Err(PgError::Conversion(_))
            ));
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn portal_server_error_in_first_batch_keeps_connection_usable() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let _ = read_portal_start(stream);
        send(
            stream,
            b'E',
            &server_error("42P01", "relation does not exist"),
        );
        expect_sync(stream);
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            match client.query_portal("SELECT * FROM missing", &[], 5).await {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::UNDEFINED_TABLE);
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            assert!(!client.is_portal_active());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn send_text_scalar(stream: &mut StdStream, oid: i32, value: &str) {
    send(stream, b'1', &[]);
    send(stream, b'2', &[]);
    send(stream, b'T', &row_description(&[("result", oid)]));
    send(stream, b'D', &data_row(&[Some(value)]));
    send_command(stream, "SELECT 1", b'I');
}

#[test]
fn advisory_locks_use_expected_sql_and_release_on_drop() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_advisory_lock($1)");
        assert_eq!(request.parameters[0], Some(b"7".to_vec()));
        send_text_scalar(stream, 16, "t");

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_advisory_unlock($1)");
        assert_eq!(request.parameters[0], Some(b"7".to_vec()));
        send_text_scalar(stream, 16, "t");

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_try_advisory_lock($1)");
        send_text_scalar(stream, 16, "t");

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_advisory_unlock($1)");
        assert_eq!(request.parameters[0], Some(b"7".to_vec()));
        send_text_scalar(stream, 16, "t");

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_try_advisory_lock($1)");
        send_text_scalar(stream, 16, "f");

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_advisory_xact_lock($1)");
        assert_eq!(request.parameters[0], Some(b"9".to_vec()));
        send_text_scalar(stream, 16, "t");

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_advisory_unlock_all()");
        assert!(request.parameters.is_empty());
        send_text_scalar(stream, 16, "t");

        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let guard = client.pg_advisory_lock(7).await?;
            assert_eq!(guard.key(), 7);
            assert!(guard.is_held());
            drop(guard);
            assert!(client.has_pending_advisory_unlocks());

            let guard = client
                .pg_try_advisory_lock(7)
                .await?
                .ok_or_else(|| PgError::Conversion("блокировка не получена"))?;
            assert!(guard.release().await?);

            assert!(client.pg_try_advisory_lock(7).await?.is_none());
            client.pg_advisory_xact_lock(9).await?;
            client.pg_advisory_unlock_all().await?;
            assert!(!client.has_pending_advisory_unlocks());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn advisory_unlock_reports_false_and_errors_keep_connection_usable() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_advisory_unlock($1)");
        send_text_scalar(stream, 16, "f");

        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT pg_advisory_lock($1)");
        send(stream, b'E', &server_error("57014", "canceling statement"));
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            assert!(!client.pg_advisory_unlock(11).await?);
            assert!(client.pg_advisory_lock(11).await.is_err());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn array_payload(element_oid: i32, dims: &[(i32, i32)], elements: &[Option<&[u8]>]) -> Vec<u8> {
    let mut body = Vec::new();
    put_i32(&mut body, dims.len() as i32);
    put_i32(&mut body, i32::from(elements.iter().any(Option::is_none)));
    put_i32(&mut body, element_oid);
    for (length, lower) in dims {
        put_i32(&mut body, *length);
        put_i32(&mut body, *lower);
    }
    for element in elements {
        match element {
            Some(value) => {
                put_i32(&mut body, value.len() as i32);
                body.extend_from_slice(value);
            }
            None => put_i32(&mut body, -1),
        }
    }
    body
}

#[test]
fn binary_arrays_and_json_decode_over_wire() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        let request = read_extended_request(stream);
        assert_eq!(request.sql, "SELECT arrays, document, documentb");
        assert_eq!(request.result_formats, vec![1]);

        let ints = array_payload(
            23,
            &[(3, 1)],
            &[Some(&1i32.to_be_bytes()), None, Some(&3i32.to_be_bytes())],
        );
        let longs = array_payload(
            20,
            &[(2, 1)],
            &[Some(&5i64.to_be_bytes()), Some(&(-5i64).to_be_bytes())],
        );
        let texts = array_payload(25, &[(2, 1)], &[Some("a".as_bytes()), None]);
        let floats = array_payload(
            701,
            &[(2, 1)],
            &[Some(&1.5f64.to_be_bytes()), Some(&(-2.25f64).to_be_bytes())],
        );
        let bools = array_payload(16, &[(2, 1)], &[Some(&[1]), Some(&[0])]);
        let mut jsonb = vec![1u8];
        jsonb.extend_from_slice(b"{\"a\":1}");
        send(stream, b'1', &[]);
        send(stream, b'2', &[]);
        send(
            stream,
            b'T',
            &row_description_format(
                &[
                    ("ints", 1007),
                    ("longs", 1016),
                    ("texts", 1009),
                    ("floats", 1022),
                    ("bools", 1000),
                    ("document", 114),
                    ("documentb", 3802),
                ],
                1,
            ),
        );
        send(
            stream,
            b'D',
            &data_row_binary(&[
                Some(&ints),
                Some(&longs),
                Some(&texts),
                Some(&floats),
                Some(&bools),
                Some(b"{\"x\":[1,2]}"),
                Some(&jsonb),
            ]),
        );
        send(
            stream,
            b'D',
            &data_row_binary(&[None, None, None, None, None, None, None]),
        );
        send_command(stream, "SELECT 2", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let result = client
                .query_params_binary("SELECT arrays, document, documentb", &[])
                .await?;
            assert_eq!(result.rows.len(), 2);
            let row = &result.rows[0];
            assert_eq!(
                row.get_binary_array_i32(0)?,
                Some(vec![Some(1), None, Some(3)])
            );
            assert_eq!(row.get_binary_array_i64(1)?, Some(vec![Some(5), Some(-5)]));
            assert_eq!(row.get_binary_array_text(2)?, Some(vec![Some("a"), None]));
            assert_eq!(
                row.get_binary_array_f64(3)?,
                Some(vec![Some(1.5), Some(-2.25)])
            );
            assert_eq!(
                row.get_binary_array_bool(4)?,
                Some(vec![Some(true), Some(false)])
            );
            assert_eq!(row.get_json(5)?, Some(serde_json::json!({"x": [1, 2]})));
            assert_eq!(row.get_jsonb(6)?, Some(serde_json::json!({"a": 1})));
            let nulls = &result.rows[1];
            assert_eq!(nulls.get_binary_array_i32(0)?, None);
            assert_eq!(nulls.get_json(5)?, None);
            assert_eq!(nulls.get_jsonb(6)?, None);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn real_pg_config() -> PgConfig {
    let host = std::env::var("SILENT_PG_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let port = std::env::var("SILENT_PG_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(5432);
    let user = std::env::var("SILENT_PG_USER").unwrap_or_else(|_| "postgres".to_owned());
    let password = std::env::var("SILENT_PG_PASSWORD").unwrap_or_default();
    let database = std::env::var("SILENT_PG_DATABASE").unwrap_or_else(|_| "postgres".to_owned());
    PgConfig::new(user, database)
        .host(host)
        .port(port)
        .password(password)
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_portal() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let mut client = PgClient::connect(real_pg_config()).await?;
            let mut stream = client
                .query_portal(
                    "SELECT generate_series(1, $1::int4)",
                    &[PgParam::i32(1000)],
                    10,
                )
                .await?;
            let mut count = 0i32;
            while let Some(batch) = stream.next_batch().await? {
                for row in &batch {
                    count += 1;
                    assert_eq!(row.get_binary_i32(0)?, Some(count));
                }
            }
            assert_eq!(count, 1000);
            assert_eq!(stream.total_rows(), 1000);
            assert!(stream.command_tag().is_some());
            drop(stream);

            let mut stream = client
                .query_portal(
                    "SELECT generate_series(1, $1::int4)",
                    &[PgParam::i32(10)],
                    3,
                )
                .await?;
            assert!(stream.next_row().await?.is_some());
            stream.close().await?;
            assert!(client.simple_query("SELECT 1").await.is_ok());

            let mut stream = client
                .query_portal("SELECT value FROM (VALUES (1), (2)) AS t(value)", &[], 1)
                .await?;
            let mut values = Vec::new();
            while let Some(row) = stream.next_row().await? {
                values.push(row.get_binary_i32(0)?);
            }
            assert_eq!(values, vec![Some(1), Some(2)]);
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());

            let mut stream = client
                .query_portal("SELECT generate_series(1, $1::int4)", &[PgParam::i32(7)], 2)
                .await?;
            stream.finish().await?;
            assert_eq!(stream.total_rows(), 7);
            assert!(stream.is_finished());
            drop(stream);
            assert!(client.simple_query("SELECT 1").await.is_ok());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_advisory() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let mut client = PgClient::connect(real_pg_config()).await?;
            let guard = client.pg_advisory_lock(4242).await?;
            assert!(guard.release().await?);
            assert!(!client.pg_advisory_unlock(4242).await?);
            {
                let guard = client
                    .pg_try_advisory_lock(4243)
                    .await?
                    .ok_or_else(|| PgError::Conversion("блокировка не получена"))?;
                assert_eq!(guard.key(), 4243);
                drop(guard);
            }
            assert!(client.simple_query("SELECT 1").await.is_ok());
            assert!(!client.pg_advisory_unlock(4243).await?);
            client.pg_advisory_xact_lock(4244).await?;
            client.pg_advisory_unlock_all().await?;
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_binary_arrays_and_json() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let mut client = PgClient::connect(real_pg_config()).await?;
            let row = client
                .query_params_binary(
                    "SELECT ARRAY[1, NULL, 3]::int4[], ARRAY['a', NULL]::text[], \
                     ARRAY[1.5, -2.25]::float8[], ARRAY[true, false]::bool[], \
                     ARRAY[1, 2]::int8[], '{\"x\":1}'::json, '{\"y\":[1,2]}'::jsonb",
                    &[],
                )
                .await?
                .rows
                .into_iter()
                .next()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(
                row.get_binary_array_i32(0)?,
                Some(vec![Some(1), None, Some(3)])
            );
            assert_eq!(row.get_binary_array_text(1)?, Some(vec![Some("a"), None]));
            assert_eq!(
                row.get_binary_array_f64(2)?,
                Some(vec![Some(1.5), Some(-2.25)])
            );
            assert_eq!(
                row.get_binary_array_bool(3)?,
                Some(vec![Some(true), Some(false)])
            );
            assert_eq!(row.get_binary_array_i64(4)?, Some(vec![Some(1), Some(2)]));
            assert_eq!(row.get_json(5)?, Some(serde_json::json!({"x": 1})));
            assert_eq!(row.get_jsonb(6)?, Some(serde_json::json!({"y": [1, 2]})));

            let nested = client
                .query_params_binary("SELECT '{{1,2},{3,4}}'::int4[]", &[])
                .await?
                .rows
                .into_iter()
                .next()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(
                nested.get_binary_array_i32(0)?,
                Some(vec![Some(1), Some(2), Some(3), Some(4)])
            );
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_binary_array_params() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let mut client = PgClient::connect(real_pg_config()).await?;
            let result = client
                .query_params_binary(
                    "SELECT $1::int4[], $2::int8[], $3::text[], $4::float8[], \
                     $5::bool[], $6::jsonb, $7::json",
                    &[
                        PgParam::int4_array(&[Some(1), None, Some(-7)]),
                        PgParam::int8_array(&[Some(5), Some(-5)]),
                        PgParam::text_array(&[Some("a"), None, Some("")]),
                        PgParam::float8_array(&[Some(1.5), None]),
                        PgParam::bool_array(&[Some(true), Some(false), None]),
                        PgParam::jsonb(&serde_json::json!({"a": [1, 2]})),
                        PgParam::json(&serde_json::json!({"b": true})),
                    ],
                )
                .await?;
            let row = result
                .first()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(
                row.get_binary_array_i32(0)?,
                Some(vec![Some(1), None, Some(-7)])
            );
            assert_eq!(row.get_binary_array_i64(1)?, Some(vec![Some(5), Some(-5)]));
            assert_eq!(
                row.get_binary_array_text(2)?,
                Some(vec![Some("a"), None, Some("")])
            );
            assert_eq!(row.get_binary_array_f64(3)?, Some(vec![Some(1.5), None]));
            assert_eq!(
                row.get_binary_array_bool(4)?,
                Some(vec![Some(true), Some(false), None])
            );
            assert_eq!(row.get_jsonb(5)?, Some(serde_json::json!({"a": [1, 2]})));
            assert_eq!(row.get_json(6)?, Some(serde_json::json!({"b": true})));

            let empty = client
                .query_params_binary("SELECT $1::int4[]", &[PgParam::int4_array(&[])])
                .await?
                .rows
                .into_iter()
                .next()
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(empty.get_binary_array_i32(0)?, Some(Vec::new()));
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_listener_receives_notify() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let mut listener = PgListener::connect(real_pg_config()).await?;
            listener.listen("silent_events_listener").await?;
            let mut notifier = PgClient::connect(real_pg_config()).await?;
            notifier.notify("silent_events_listener", "payload").await?;
            let notification = listener
                .next(Some(Duration::from_secs(5)))
                .await?
                .ok_or_else(|| PgError::Conversion("уведомление не получено"))?;
            assert_eq!(notification.channel, "silent_events_listener");
            assert_eq!(notification.payload, "payload");
            listener.unlisten_all().await?;
            listener.terminate().await?;
            notifier.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn copy_binary_header() -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&COPY_BINARY_SIGNATURE);
    data.extend_from_slice(&0i32.to_be_bytes());
    data.extend_from_slice(&0i32.to_be_bytes());
    data
}

fn copy_binary_row(fields: &[Option<&[u8]>]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&(fields.len() as i16).to_be_bytes());
    for field in fields {
        match field {
            Some(value) => {
                data.extend_from_slice(&(value.len() as i32).to_be_bytes());
                data.extend_from_slice(value);
            }
            None => data.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    data
}

#[test]
fn copy_in_binary_sends_header_rows_and_trailer() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users FROM STDIN WITH (FORMAT binary)"
        );
        send_copy(stream, b'G', 1, 2);

        let (tag, header) = read_frontend(stream);
        assert_eq!(tag, b'd');
        assert_eq!(header, copy_binary_header());

        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let mut expected = copy_binary_row(&[Some(&7i32.to_be_bytes()), Some(b"alice")]);
        expected.extend_from_slice(&copy_binary_row(&[None, Some(b"bob")]));
        expected.extend_from_slice(&(-1i16).to_be_bytes());
        assert_eq!(body, expected);

        let (tag, empty) = read_frontend(stream);
        assert_eq!(tag, b'c');
        assert!(empty.is_empty());
        send_command(stream, "COPY 2", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_in_binary("COPY users FROM STDIN WITH (FORMAT binary)")
                .await?;
            copy.write_row(&[Some(&7i32.to_be_bytes()), Some(b"alice")])
                .await?;
            copy.write_row(&[None, Some(b"bob")]).await?;
            assert_eq!(copy.rows_written(), 2);
            assert_eq!(copy.finish().await?, 2);
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_binary_encodes_typed_values_and_params() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY typed FROM STDIN WITH (FORMAT binary)"
        );
        send_copy(stream, b'G', 1, 9);
        let (tag, header) = read_frontend(stream);
        assert_eq!(tag, b'd');
        assert_eq!(header, copy_binary_header());

        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let mut expected = copy_binary_row(&[
            Some(&7i64.to_be_bytes()),
            Some(b"hi"),
            Some(&[1]),
            Some(&[0xde, 0xad]),
            None,
        ]);
        expected.extend_from_slice(&copy_binary_row(&[
            Some(&(-2i16).to_be_bytes()),
            Some(&7i32.to_be_bytes()),
            Some(&(-3i64).to_be_bytes()),
            Some(&1.5f32.to_be_bytes()),
            Some(&(-2.25f64).to_be_bytes()),
            Some(&[1]),
            Some(b"hi"),
            Some(&[0xaa]),
            None,
        ]));
        expected.extend_from_slice(&(-1i16).to_be_bytes());
        assert_eq!(body, expected);

        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'c');
        send_command(stream, "COPY 2", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_in_binary("COPY typed FROM STDIN WITH (FORMAT binary)")
                .await?;
            copy.write_row_values(&[
                PgValue::Int(7),
                PgValue::Text("hi".to_owned()),
                PgValue::Bool(true),
                PgValue::Bytes(vec![0xde, 0xad]),
                PgValue::Null,
            ])
            .await?;
            copy.write_row_params(&[
                PgParam::i16(-2),
                PgParam::i32(7),
                PgParam::i64(-3),
                PgParam::f32(1.5),
                PgParam::f64(-2.25),
                PgParam::bool(true),
                PgParam::text("hi"),
                PgParam::bytea([0xaa]),
                PgParam::null(23),
            ])
            .await?;
            assert_eq!(copy.finish().await?, 2);
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_binary_requires_binary_format() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users FROM STDIN WITH (FORMAT binary)"
        );
        send_copy(stream, b'G', 0, 1);
        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'f');
        let mut reader = BodyReader::new(&body);
        assert!(!reader.cstr().is_empty());
        send(
            stream,
            b'E',
            &server_error("57014", "COPY from stdin failed"),
        );
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client
                .copy_in_binary("COPY users FROM STDIN WITH (FORMAT binary)")
                .await;
            assert!(matches!(error, Err(PgError::Config(_))));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_binary_abort_sends_copy_fail() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users FROM STDIN WITH (FORMAT binary)"
        );
        send_copy(stream, b'G', 1, 1);
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let (tag, body) = read_frontend(stream);
        assert_eq!(tag, b'f');
        let mut reader = BodyReader::new(&body);
        assert!(!reader.cstr().is_empty());
        send(
            stream,
            b'E',
            &server_error("57014", "COPY from stdin failed"),
        );
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_in_binary("COPY users FROM STDIN WITH (FORMAT binary)")
                .await?;
            copy.write_row(&[Some(b"x")]).await?;
            copy.abort().await?;
            assert_eq!(client.transaction_status(), Default::default());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_binary_server_error_keeps_connection_usable() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users FROM STDIN WITH (FORMAT binary)"
        );
        send_copy(stream, b'G', 1, 1);
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'c');
        send(stream, b'E', &server_error("22P02", "invalid input syntax"));
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_in_binary("COPY users FROM STDIN WITH (FORMAT binary)")
                .await?;
            copy.write_row(&[Some(b"bad")]).await?;
            match copy.finish().await {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::parse(b"22P02").unwrap_or_default());
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_binary_rejects_oversized_row_before_sending() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users FROM STDIN WITH (FORMAT binary)"
        );
        send_copy(stream, b'G', 1, 2);
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'f');
        send(
            stream,
            b'E',
            &server_error("57014", "COPY from stdin failed"),
        );
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_in_binary("COPY users FROM STDIN WITH (FORMAT binary)")
                .await?
                .with_max_row_bytes(8);
            assert!(matches!(
                copy.write_row(&[Some(&7i32.to_be_bytes()), Some(b"abc")])
                    .await,
                Err(PgError::Conversion(_))
            ));
            copy.abort().await?;
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_in_binary_rejects_too_many_fields() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users FROM STDIN WITH (FORMAT binary)"
        );
        send_copy(stream, b'G', 1, 1);
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'd');
        let (tag, _) = read_frontend(stream);
        assert_eq!(tag, b'f');
        send(
            stream,
            b'E',
            &server_error("57014", "COPY from stdin failed"),
        );
        send_ready(stream, b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_in_binary("COPY users FROM STDIN WITH (FORMAT binary)")
                .await?;
            let fields = vec![None; MAX_COPY_FIELDS + 1];
            assert!(matches!(
                copy.write_row(&fields).await,
                Err(PgError::Config(_))
            ));
            copy.abort().await?;
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn sample_copy_out_data() -> Vec<u8> {
    let mut data = copy_binary_header();
    data.extend_from_slice(&copy_binary_row(&[
        Some(&7i32.to_be_bytes()),
        Some(b"alice"),
        Some(&[1]),
        Some(&[0xde, 0xad]),
        None,
    ]));
    data.extend_from_slice(&copy_binary_row(&[
        Some(&8i32.to_be_bytes()),
        None,
        Some(&[0]),
        None,
        Some(&(-9i32).to_be_bytes()),
    ]));
    data.extend_from_slice(&(-1i16).to_be_bytes());
    data
}

#[test]
fn copy_out_binary_reads_header_rows_and_trailer() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        send_copy(stream, b'H', 1, 5);
        send(stream, b'd', &sample_copy_out_data());
        send(stream, b'c', &[]);
        send_command(stream, "COPY 2", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await?;
            let first = copy
                .next_row()
                .await?
                .ok_or_else(|| PgError::Conversion("нет первой строки"))?;
            assert_eq!(first.len(), 5);
            assert_eq!(first[0], Some(7i32.to_be_bytes().to_vec()));
            assert_eq!(first[1], Some(b"alice".to_vec()));
            assert_eq!(first[2], Some(vec![1]));
            assert_eq!(first[3], Some(vec![0xde, 0xad]));
            assert_eq!(first[4], None);
            let second = copy
                .next_row()
                .await?
                .ok_or_else(|| PgError::Conversion("нет второй строки"))?;
            assert_eq!(second[0], Some(8i32.to_be_bytes().to_vec()));
            assert_eq!(second[1], None);
            assert_eq!(second[2], Some(vec![0]));
            assert_eq!(second[3], None);
            assert_eq!(second[4], Some((-9i32).to_be_bytes().to_vec()));
            assert!(copy.next_row().await?.is_none());
            assert_eq!(copy.rows_read(), 2);
            assert!(copy.is_finished());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_binary_reads_rows_split_across_chunks() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        send_copy(stream, b'H', 1, 5);
        let data = sample_copy_out_data();
        send(stream, b'd', &data[..7]);
        send(stream, b'd', &data[7..30]);
        send(stream, b'd', &data[30..]);
        send(stream, b'c', &[]);
        send_command(stream, "COPY 2", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await?;
            let first = copy
                .next_row()
                .await?
                .ok_or_else(|| PgError::Conversion("нет первой строки"))?;
            assert_eq!(first[1], Some(b"alice".to_vec()));
            let second = copy
                .next_row()
                .await?
                .ok_or_else(|| PgError::Conversion("нет второй строки"))?;
            assert_eq!(second[4], Some((-9i32).to_be_bytes().to_vec()));
            assert!(copy.next_row().await?.is_none());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_binary_decodes_configured_types_and_raw_fallback() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        send_copy(stream, b'H', 1, 5);
        send(stream, b'd', &sample_copy_out_data());
        send(stream, b'c', &[]);
        send_command(stream, "COPY 2", b'I');

        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        send_copy(stream, b'H', 1, 5);
        send(stream, b'd', &sample_copy_out_data());
        send(stream, b'c', &[]);
        send_command(stream, "COPY 2", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await?
                .with_column_types(&[
                    PgType::Int4,
                    PgType::Text,
                    PgType::Bool,
                    PgType::Bytea,
                    PgType::Int4,
                ]);
            let first = copy
                .next_values()
                .await?
                .ok_or_else(|| PgError::Conversion("нет первой строки"))?;
            assert_eq!(
                first,
                vec![
                    PgValue::Int(7),
                    PgValue::Text("alice".to_owned()),
                    PgValue::Bool(true),
                    PgValue::Bytes(vec![0xde, 0xad]),
                    PgValue::Null,
                ]
            );
            let second = copy
                .next_values()
                .await?
                .ok_or_else(|| PgError::Conversion("нет второй строки"))?;
            assert_eq!(second[0], PgValue::Int(8));
            assert_eq!(second[1], PgValue::Null);
            assert_eq!(second[2], PgValue::Bool(false));
            assert_eq!(second[3], PgValue::Null);
            assert_eq!(second[4], PgValue::Int(-9));
            assert!(copy.next_values().await?.is_none());

            let mut raw = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await?;
            let row = raw
                .next_values()
                .await?
                .ok_or_else(|| PgError::Conversion("нет строки"))?;
            assert_eq!(row[0], PgValue::Bytes(7i32.to_be_bytes().to_vec()));
            assert_eq!(row[1], PgValue::Bytes(b"alice".to_vec()));
            assert_eq!(row[4], PgValue::Null);
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn send_broken_header(stream: &mut StdStream, data: &[u8]) {
    send_copy(stream, b'H', 1, 1);
    send(stream, b'd', data);
    send(stream, b'c', &[]);
    send_command(stream, "COPY 0", b'I');
    assert_eq!(expect_simple(stream), "SELECT 1");
    send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
    let _ = stream.read(&mut [0u8; 1]);
}

#[test]
fn copy_out_binary_rejects_bad_signature() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        let mut data = vec![b'X'; 11];
        data.extend_from_slice(&0i32.to_be_bytes());
        data.extend_from_slice(&0i32.to_be_bytes());
        send_broken_header(stream, &data);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await;
            assert!(matches!(error, Err(PgError::Protocol(_))));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_binary_rejects_bad_flags() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        let mut data = Vec::new();
        data.extend_from_slice(&COPY_BINARY_SIGNATURE);
        data.extend_from_slice(&1i32.to_be_bytes());
        data.extend_from_slice(&0i32.to_be_bytes());
        send_broken_header(stream, &data);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await;
            assert!(matches!(error, Err(PgError::Protocol(_))));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_binary_reports_truncated_row_and_keeps_connection() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        send_copy(stream, b'H', 1, 2);
        let mut data = copy_binary_header();
        data.extend_from_slice(&2i16.to_be_bytes());
        data.extend_from_slice(&4i32.to_be_bytes());
        data.extend_from_slice(&7i32.to_be_bytes());
        send(stream, b'd', &data);
        send(stream, b'c', &[]);
        send_command(stream, "COPY 1", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await?;
            assert!(matches!(copy.next_row().await, Err(PgError::Protocol(_))));
            assert!(copy.is_finished());
            assert!(client.simple_query("SELECT 1").await.is_ok());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_binary_rejects_oversized_field() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        send_copy(stream, b'H', 1, 1);
        let mut data = copy_binary_header();
        data.extend_from_slice(&1i16.to_be_bytes());
        data.extend_from_slice(&64i32.to_be_bytes());
        data.extend_from_slice(&[b'x'; 64]);
        data.extend_from_slice(&(-1i16).to_be_bytes());
        send(stream, b'd', &data);
        send(stream, b'c', &[]);
        send_command(stream, "COPY 1", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut copy = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await?
                .with_max_row_bytes(16);
            assert!(matches!(copy.next_row().await, Err(PgError::Conversion(_))));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_binary_reports_server_error_and_keeps_connection() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        send_copy(stream, b'H', 1, 1);
        send(stream, b'E', &server_error("42501", "permission denied"));
        send_ready(stream, b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            match client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await
            {
                Err(PgError::Server(server)) => {
                    assert_eq!(server.code, SqlState::parse(b"42501").unwrap_or_default());
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            assert!(client.simple_query("SELECT 1").await.is_ok());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn copy_out_binary_reports_truncation_before_header() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "COPY users TO STDOUT (FORMAT binary)"
        );
        send_copy(stream, b'H', 1, 1);
        send(stream, b'c', &[]);
        send_command(stream, "COPY 0", b'I');

        assert_eq!(expect_simple(stream), "SELECT 1");
        send_rows(stream, &[("value", 23)], &[vec![Some("1")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let error = client
                .copy_out_binary("COPY users TO STDOUT (FORMAT binary)")
                .await;
            assert!(matches!(error, Err(PgError::Protocol(_))));
            assert!(client.simple_query("SELECT 1").await.is_ok());
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

async fn binary_copy_prepare(client: &mut PgClient) -> Result<(), PgError> {
    client
        .simple_query("DROP TABLE IF EXISTS silent_binary_copy")
        .await?;
    client
        .simple_query(
            "CREATE TABLE silent_binary_copy (id int4, name text, active bool, payload bytea)",
        )
        .await?;
    Ok(())
}

async fn binary_copy_insert(client: &mut PgClient) -> Result<(), PgError> {
    let mut copy = client
        .copy_in_binary("COPY silent_binary_copy FROM STDIN WITH (FORMAT binary)")
        .await?;
    copy.write_row_params(&[
        PgParam::i32(1),
        PgParam::text("alice"),
        PgParam::bool(true),
        PgParam::bytea([0xde, 0xad, 0xbe, 0xef]),
    ])
    .await?;
    copy.write_row_params(&[
        PgParam::i32(2),
        PgParam::null(25),
        PgParam::bool(false),
        PgParam::null(17),
    ])
    .await?;
    copy.write_row_params(&[
        PgParam::i32(3),
        PgParam::text("carol"),
        PgParam::bool(true),
        PgParam::bytea([0x00, 0xff]),
    ])
    .await?;
    assert_eq!(copy.finish().await?, 3);
    let count = client
        .simple_query("SELECT count(*) FROM silent_binary_copy")
        .await?
        .rows
        .into_iter()
        .next()
        .ok_or_else(|| PgError::Conversion("нет строки"))?;
    assert_eq!(count.get_i32(0)?, Some(3));
    Ok(())
}

async fn binary_copy_read_raw(client: &mut PgClient) -> Result<(), PgError> {
    let mut out = client
        .copy_out_binary(
            "COPY (SELECT id, name, active, payload FROM silent_binary_copy ORDER BY id) \
             TO STDOUT (FORMAT binary)",
        )
        .await?;
    let first = out
        .next_row()
        .await?
        .ok_or_else(|| PgError::Conversion("нет строки"))?;
    assert_eq!(first.len(), 4);
    assert_eq!(first[0].as_deref(), Some(&1i32.to_be_bytes()[..]));
    assert_eq!(first[1].as_deref(), Some(b"alice".as_slice()));
    assert_eq!(first[2].as_deref(), Some(&[1u8][..]));
    assert_eq!(first[3].as_deref(), Some(&[0xde, 0xad, 0xbe, 0xef][..]));
    let second = out
        .next_row()
        .await?
        .ok_or_else(|| PgError::Conversion("нет строки"))?;
    assert_eq!(second[0].as_deref(), Some(&2i32.to_be_bytes()[..]));
    assert_eq!(second[1], None);
    assert_eq!(second[2].as_deref(), Some(&[0u8][..]));
    assert_eq!(second[3], None);
    let third = out
        .next_row()
        .await?
        .ok_or_else(|| PgError::Conversion("нет строки"))?;
    assert_eq!(third[0].as_deref(), Some(&3i32.to_be_bytes()[..]));
    assert_eq!(third[1].as_deref(), Some(b"carol".as_slice()));
    assert_eq!(third[3].as_deref(), Some(&[0x00, 0xff][..]));
    assert!(out.next_row().await?.is_none());
    assert_eq!(out.rows_read(), 3);
    Ok(())
}

async fn binary_copy_read_decoded(client: &mut PgClient) -> Result<(), PgError> {
    let mut decoded = client
        .copy_out_binary(
            "COPY (SELECT id, name, active, payload FROM silent_binary_copy ORDER BY id) \
             TO STDOUT (FORMAT binary)",
        )
        .await?
        .with_column_types(&[PgType::Int4, PgType::Text, PgType::Bool, PgType::Bytea]);
    assert_eq!(
        decoded.next_values().await?,
        Some(vec![
            PgValue::Int(1),
            PgValue::Text("alice".to_owned()),
            PgValue::Bool(true),
            PgValue::Bytes(vec![0xde, 0xad, 0xbe, 0xef]),
        ])
    );
    assert_eq!(
        decoded.next_values().await?,
        Some(vec![
            PgValue::Int(2),
            PgValue::Null,
            PgValue::Bool(false),
            PgValue::Null,
        ])
    );
    assert!(decoded.next_values().await?.is_some());
    assert!(decoded.next_values().await?.is_none());
    Ok(())
}

async fn binary_copy_cleanup(client: &mut PgClient) -> Result<(), PgError> {
    assert!(client.simple_query("SELECT 1").await.is_ok());
    client
        .simple_query("DROP TABLE IF EXISTS silent_binary_copy")
        .await?;
    Ok(())
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_binary_copy_round_trip() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let mut client = PgClient::connect(real_pg_config()).await?;
            binary_copy_prepare(&mut client).await?;
            binary_copy_insert(&mut client).await?;
            binary_copy_read_raw(&mut client).await?;
            binary_copy_read_decoded(&mut client).await?;
            binary_copy_cleanup(&mut client).await?;
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_binary_copy_values() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let mut client = PgClient::connect(real_pg_config()).await?;
            client
                .simple_query("DROP TABLE IF EXISTS silent_binary_values")
                .await?;
            client
                .simple_query(
                    "CREATE TABLE silent_binary_values (id int8, name text, active bool, payload bytea)",
                )
                .await?;
            let mut values = client
                .copy_in_binary("COPY silent_binary_values FROM STDIN WITH (FORMAT binary)")
                .await?;
            values
                .write_row_values(&[
                    PgValue::Int(9),
                    PgValue::Text("dave".to_owned()),
                    PgValue::Bool(false),
                    PgValue::Bytes(vec![0x01, 0x02]),
                ])
                .await?;
            assert_eq!(values.finish().await?, 1);
            let mut values_out = client
                .copy_out_binary(
                    "COPY (SELECT id, name, active, payload FROM silent_binary_values) \
                     TO STDOUT (FORMAT binary)",
                )
                .await?
                .with_column_types(&[
                    PgType::Int8,
                    PgType::Text,
                    PgType::Bool,
                    PgType::Bytea,
                ]);
            assert_eq!(
                values_out.next_values().await?,
                Some(vec![
                    PgValue::Int(9),
                    PgValue::Text("dave".to_owned()),
                    PgValue::Bool(false),
                    PgValue::Bytes(vec![0x01, 0x02]),
                ])
            );
            assert!(values_out.next_values().await?.is_none());
            drop(values_out);
            client
                .simple_query("DROP TABLE IF EXISTS silent_binary_values")
                .await?;
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn transaction_begin_query_commit() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "BEGIN");
        send_command(stream, "BEGIN", b'T');
        let (sql, params) = read_extended_params(stream);
        assert_eq!(sql, "SELECT 1");
        assert!(params.is_empty());
        send_rows_with_status(
            stream,
            &[("value", 23)],
            &[vec![Some("1")]],
            "SELECT 1",
            b'T',
        );
        assert_eq!(expect_simple(stream), "COMMIT");
        send_command(stream, "COMMIT", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut transaction = client.begin().await?;
            assert_eq!(transaction.transaction_status(), TxStatus::InTransaction);
            assert_eq!(transaction.client().transaction_depth(), 1);
            let result = transaction.query_params("SELECT 1", &[]).await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(1));
            transaction.commit().await?;
            assert_eq!(client.transaction_status(), TxStatus::Idle);
            assert_eq!(client.transaction_depth(), 0);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn transaction_isolation_options_and_savepoints() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(
            expect_simple(stream),
            "BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY, DEFERRABLE"
        );
        send_command(stream, "BEGIN", b'T');
        assert_eq!(expect_simple(stream), "SAVEPOINT \"sp1\"");
        send_command(stream, "SAVEPOINT", b'T');
        assert_eq!(expect_simple(stream), "ROLLBACK TO SAVEPOINT \"sp1\"");
        send_command(stream, "ROLLBACK", b'T');
        assert_eq!(expect_simple(stream), "RELEASE SAVEPOINT \"sp1\"");
        send_command(stream, "RELEASE", b'T');
        assert_eq!(expect_simple(stream), "COMMIT");
        send_command(stream, "COMMIT", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut transaction = client
                .begin_with_options(
                    TransactionOptions::new()
                        .isolation(IsolationLevel::RepeatableRead)
                        .read_only(true)
                        .deferrable(true),
                )
                .await?;
            assert!(transaction.savepoint("bad name").await.is_err());
            transaction.savepoint("sp1").await?;
            assert_eq!(transaction.savepoint_depth(), 1);
            transaction.rollback_to("sp1").await?;
            transaction.release_savepoint("sp1").await?;
            assert_eq!(transaction.savepoint_depth(), 0);
            transaction.commit().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn transaction_failed_commit_defers_rollback_to_next_command() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "BEGIN");
        send_command(stream, "BEGIN", b'T');
        assert_eq!(expect_simple(stream), "SELECT * FROM missing");
        send(
            stream,
            b'E',
            &server_error("42P01", "relation does not exist"),
        );
        send_ready(stream, b'E');
        assert_eq!(expect_simple(stream), "ROLLBACK");
        send_command(stream, "ROLLBACK", b'I');
        assert_eq!(expect_simple(stream), "SELECT 2");
        send_rows(stream, &[("value", 23)], &[vec![Some("2")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut transaction = client.begin().await?;
            let error = transaction.simple_query("SELECT * FROM missing").await;
            assert!(matches!(error, Err(PgError::Server(_))));
            assert_eq!(transaction.transaction_status(), TxStatus::Failed);
            let error = transaction.commit().await;
            assert!(matches!(error, Err(PgError::Transaction(_))));
            assert!(client.has_pending_rollback());
            let result = client.simple_query("SELECT 2").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(2));
            assert!(!client.has_pending_rollback());
            assert_eq!(client.transaction_status(), TxStatus::Idle);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn transaction_rollback_after_failure_restores_connection() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "BEGIN");
        send_command(stream, "BEGIN", b'T');
        assert_eq!(expect_simple(stream), "SELECT * FROM missing");
        send(
            stream,
            b'E',
            &server_error("42P01", "relation does not exist"),
        );
        send_ready(stream, b'E');
        assert_eq!(expect_simple(stream), "ROLLBACK");
        send_command(stream, "ROLLBACK", b'I');
        assert_eq!(expect_simple(stream), "SELECT 3");
        send_rows(stream, &[("value", 23)], &[vec![Some("3")]], "SELECT 1");
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut transaction = client.begin().await?;
            assert!(transaction
                .simple_query("SELECT * FROM missing")
                .await
                .is_err());
            transaction.rollback().await?;
            assert_eq!(client.transaction_status(), TxStatus::Idle);
            let result = client.simple_query("SELECT 3").await?;
            assert_eq!(result.rows[0].get_i32(0)?, Some(3));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn transaction_drop_rolls_back_on_recover() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "BEGIN");
        send_command(stream, "BEGIN", b'T');
        assert_eq!(expect_simple(stream), "ROLLBACK");
        send_command(stream, "ROLLBACK", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            {
                let _transaction = client.begin().await?;
            }
            assert!(client.has_pending_rollback());
            client.recover().await?;
            assert!(!client.has_pending_rollback());
            assert_eq!(client.transaction_status(), TxStatus::Idle);
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn transaction_nested_begin_is_rejected() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "BEGIN");
        send_command(stream, "BEGIN", b'T');
        assert_eq!(expect_simple(stream), "ROLLBACK");
        send_command(stream, "ROLLBACK", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut transaction = client.begin().await?;
            {
                let nested = transaction.client().begin().await;
                assert!(matches!(nested, Err(PgError::Transaction(_))));
            }
            transaction.rollback().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn pool_with_config_reports_stats_and_closes_idle() {
    let address = spawn_pool_server(2);

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let pool =
                PgPool::with_config(config(address), PgPoolConfig::new(2).min_idle(2)).await?;
            let stats = pool.stats();
            assert_eq!(stats.size, 2);
            assert_eq!(stats.idle, 2);
            assert_eq!(stats.active, 0);
            assert_eq!(stats.created, 2);
            assert_eq!(stats.closed, 0);
            assert_eq!(stats.errors, 0);
            let connection = pool.acquire().await?;
            assert_eq!(pool.stats().active, 1);
            assert_eq!(pool.active(), 1);
            drop(connection);
            assert_eq!(pool.idle(), 2);
            let closed = pool.close_idle();
            assert_eq!(closed, 2);
            assert_eq!(pool.size(), 0);
            assert_eq!(pool.stats().closed, 2);
            assert!(!pool.is_closed());
            pool.close();
            assert!(pool.is_closed());
            assert!(matches!(pool.acquire().await, Err(PgError::PoolClosed)));
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn pool_acquire_timeout_returns_timeout() {
    let address = spawn_pool_server(1);

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let pool = PgPool::with_config(
                config(address),
                PgPoolConfig::new(1).acquire_timeout(Duration::from_millis(100)),
            )
            .await?;
            let connection = pool.acquire().await?;
            let error = pool.acquire().await;
            assert!(matches!(error, Err(PgError::Timeout)));
            assert_eq!(pool.stats().active, 1);
            drop(connection);
            pool.close();
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn pool_health_check_discards_dead_connection_and_reconnects() {
    let address = spawn_server_sequence(|index, stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        if index == 0 {
            return;
        }
        loop {
            let mut tag = [0u8; 1];
            match stream.read(&mut tag) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let length = read_i32(stream) as usize;
            let mut body = vec![0u8; length.saturating_sub(4)];
            read_exact(stream, &mut body);
            match tag[0] {
                b'Q' => {
                    let mut reader = BodyReader::new(&body);
                    assert_eq!(reader.cstr(), "SELECT 1");
                    send_simple_rows(stream, &[("?column?", 23)], &[vec![Some("1")]], "SELECT 1");
                }
                _ => return,
            }
        }
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let pool = PgPool::with_config(
                config(address),
                PgPoolConfig::new(1).min_idle(1).health_check(true),
            )
            .await?;
            let mut connection = pool.acquire().await?;
            connection.client()?.simple_query("SELECT 1").await?;
            let stats = pool.stats();
            assert_eq!(stats.size, 1);
            assert_eq!(stats.created, 2);
            assert_eq!(stats.closed, 1);
            assert_eq!(stats.errors, 1);
            drop(connection);
            pool.close();
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn migrations_checksum_mismatch_reports_version_and_releases_lock() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), expected_advisory_lock());
        send_command(stream, "SELECT 1", b'I');
        assert!(
            expect_simple(stream).starts_with("CREATE TABLE IF NOT EXISTS \"_silent_migrations\"")
        );
        send_command(stream, "CREATE TABLE", b'I');
        expect_alter_table(stream);
        let (sql, _) = read_extended_params(stream);
        assert_eq!(sql, expected_migration_select());
        send_rows(
            stream,
            &[("version", 20), ("name", 25), ("checksum", 25)],
            &[vec![Some("1"), Some("one"), Some("deadbeef")]],
            "SELECT 1",
        );
        assert_eq!(expect_simple(stream), expected_advisory_unlock());
        send_command(stream, "SELECT 1", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let migrations = vec![Migration::new(1, "one", "SELECT 1")];
            let mut runner = MigrationRunner::new(&mut client);
            let error = runner.apply(&migrations).await;
            match error {
                Err(PgError::ChecksumMismatch {
                    version,
                    expected,
                    actual,
                }) => {
                    assert_eq!(version, 1);
                    assert_eq!(expected, migration_checksum("SELECT 1"));
                    assert_eq!(actual, "deadbeef");
                }
                other => panic!("неожиданный результат: {other:?}"),
            }
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_transactions_savepoints_and_rollback() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let config = real_pg_config();
            let mut admin = PgClient::connect(config.clone()).await?;
            admin
                .simple_query("DROP TABLE IF EXISTS silent_tx_demo")
                .await?;
            admin
                .simple_query("CREATE TABLE silent_tx_demo (id int PRIMARY KEY, value text)")
                .await?;
            admin
                .simple_query("INSERT INTO silent_tx_demo VALUES (1, 'a')")
                .await?;

            let mut client = PgClient::connect(config.clone()).await?;
            {
                let mut transaction = client.begin().await?;
                transaction
                    .execute("UPDATE silent_tx_demo SET value = 'b' WHERE id = 1", &[])
                    .await?;
                transaction.savepoint("sp1").await?;
                transaction
                    .execute("UPDATE silent_tx_demo SET value = 'c' WHERE id = 1", &[])
                    .await?;
                transaction.rollback_to("sp1").await?;
                transaction.release_savepoint("sp1").await?;
                let value = transaction
                    .query_params("SELECT value FROM silent_tx_demo WHERE id = 1", &[])
                    .await?;
                assert_eq!(
                    value
                        .first()
                        .ok_or(PgError::Conversion("нет строки"))?
                        .get_str(0)?,
                    "b"
                );
                transaction.commit().await?;
            }

            {
                let mut transaction = client.begin().await?;
                transaction
                    .execute("UPDATE silent_tx_demo SET value = 'd' WHERE id = 1", &[])
                    .await?;
                transaction.rollback().await?;
            }
            let value = client
                .query_params("SELECT value FROM silent_tx_demo WHERE id = 1", &[])
                .await?;
            assert_eq!(
                value
                    .first()
                    .ok_or(PgError::Conversion("нет строки"))?
                    .get_str(0)?,
                "b"
            );

            {
                let mut transaction = client.begin().await?;
                transaction
                    .execute("UPDATE silent_tx_demo SET value = 'e' WHERE id = 1", &[])
                    .await?;
            }
            let value = client
                .query_params("SELECT value FROM silent_tx_demo WHERE id = 1", &[])
                .await?;
            assert_eq!(
                value
                    .first()
                    .ok_or(PgError::Conversion("нет строки"))?
                    .get_str(0)?,
                "b"
            );

            {
                let mut transaction = client.begin().await?;
                let error = transaction
                    .simple_query("SELECT * FROM silent_missing_table")
                    .await;
                assert!(matches!(error, Err(PgError::Server(_))));
                let error = transaction.commit().await;
                assert!(matches!(error, Err(PgError::Transaction(_))));
            }
            let value = client
                .query_params("SELECT value FROM silent_tx_demo WHERE id = 1", &[])
                .await?;
            assert_eq!(
                value
                    .first()
                    .ok_or(PgError::Conversion("нет строки"))?
                    .get_str(0)?,
                "b"
            );

            client
                .simple_query("DROP TABLE IF EXISTS silent_tx_demo")
                .await?;
            client.terminate().await?;
            admin.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_serializable_conflict_between_connections() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let config = real_pg_config();
            let mut admin = PgClient::connect(config.clone()).await?;
            admin
                .simple_query("DROP TABLE IF EXISTS silent_serializable_demo")
                .await?;
            admin
                .simple_query(
                    "CREATE TABLE silent_serializable_demo (id int PRIMARY KEY, value int)",
                )
                .await?;
            admin
                .simple_query("INSERT INTO silent_serializable_demo VALUES (1, 10)")
                .await?;

            let mut first = PgClient::connect(config.clone()).await?;
            let mut second = PgClient::connect(config.clone()).await?;
            let mut first_tx = first.begin_with(IsolationLevel::Serializable).await?;
            let mut second_tx = second.begin_with(IsolationLevel::Serializable).await?;
            first_tx
                .query_params(
                    "SELECT value FROM silent_serializable_demo WHERE id = 1",
                    &[],
                )
                .await?;
            second_tx
                .query_params(
                    "SELECT value FROM silent_serializable_demo WHERE id = 1",
                    &[],
                )
                .await?;
            first_tx
                .execute(
                    "UPDATE silent_serializable_demo SET value = value + 1 WHERE id = 1",
                    &[],
                )
                .await?;
            first_tx.commit().await?;

            let mut conflict = false;
            match second_tx
                .execute(
                    "UPDATE silent_serializable_demo SET value = value + 1 WHERE id = 1",
                    &[],
                )
                .await
            {
                Ok(_) => {
                    if let Err(error) = second_tx.commit().await {
                        conflict = error.sql_state() == Some(SqlState::SERIALIZATION_FAILURE);
                    }
                }
                Err(error) => {
                    conflict = error.sql_state() == Some(SqlState::SERIALIZATION_FAILURE);
                    let _ = second_tx.rollback().await;
                }
            }
            assert!(conflict, "ожидалась ошибка сериализации");

            let result = first
                .query_params(
                    "SELECT value FROM silent_serializable_demo WHERE id = 1",
                    &[],
                )
                .await?;
            assert_eq!(
                result
                    .first()
                    .ok_or(PgError::Conversion("нет строки"))?
                    .get_i32(0)?,
                Some(11)
            );
            first
                .simple_query("DROP TABLE IF EXISTS silent_serializable_demo")
                .await?;
            first.terminate().await?;
            second.terminate().await?;
            admin.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_pool_health_check_after_terminate_backend() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let config = real_pg_config();
            let pool = PgPool::with_config(
                config.clone(),
                PgPoolConfig::new(2)
                    .min_idle(1)
                    .health_check(true)
                    .acquire_timeout(Duration::from_secs(5)),
            )
            .await?;
            let process_id = {
                let mut connection = pool.acquire().await?;
                let client = connection.client()?;
                client
                    .backend_key()
                    .map(|(process_id, _)| process_id)
                    .ok_or(PgError::Conversion("нет BackendKeyData"))?
            };
            let mut killer = PgClient::connect(config.clone()).await?;
            killer
                .query_params(
                    "SELECT pg_terminate_backend($1)",
                    &[PgValue::Int(i64::from(process_id))],
                )
                .await?;
            let _ = silent_io::sleep(Duration::from_millis(200)).await;

            let mut connection = pool.acquire().await?;
            connection.client()?.simple_query("SELECT 1").await?;
            let stats = pool.stats();
            assert!(stats.created >= 2, "ожидалось переподключение: {stats:?}");
            assert!(
                stats.closed >= 1,
                "ожидалось закрытие мёртвого соединения: {stats:?}"
            );

            drop(connection);
            pool.close();
            killer.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_migrations_checksum_and_concurrent_apply() {
    let runtime = Runtime::new().unwrap();
    let config = real_pg_config();
    let version = 9_200_000_001i64;
    let sql = "CREATE TABLE IF NOT EXISTS silent_migration_concurrent (id int)";

    {
        let config = config.clone();
        runtime
            .run(async move {
                let mut client = PgClient::connect(config).await?;
                {
                    let mut runner = MigrationRunner::new(&mut client);
                    runner.ensure_table().await?;
                }
                client
                    .simple_query(&format!(
                        "DELETE FROM \"_silent_migrations\" WHERE version = {version}"
                    ))
                    .await?;
                client
                    .simple_query("DROP TABLE IF EXISTS silent_migration_concurrent")
                    .await?;
                client.terminate().await?;
                Ok::<_, PgError>(())
            })
            .unwrap();
    }

    let reports: Vec<(Vec<i64>, Vec<i64>)> = std::thread::scope(|scope| {
        (0..2)
            .map(|_| {
                let config = config.clone();
                scope.spawn(move || {
                    let runtime = Runtime::new().unwrap();
                    runtime
                        .run(async move {
                            let mut client = PgClient::connect(config).await?;
                            let mut runner = MigrationRunner::new(&mut client);
                            let report = runner
                                .apply(&[Migration::new(version, "concurrent", sql)])
                                .await?;
                            client.terminate().await?;
                            Ok::<_, PgError>((report.applied, report.skipped))
                        })
                        .unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });

    let applied: usize = reports.iter().map(|(applied, _)| applied.len()).sum();
    let skipped: usize = reports.iter().map(|(_, skipped)| skipped.len()).sum();
    assert_eq!(applied, 1);
    assert_eq!(skipped, 1);

    runtime
        .run(async move {
            let mut client = PgClient::connect(config).await?;
            let mut runner = MigrationRunner::new(&mut client);
            let status = runner
                .status(&[Migration::new(version, "concurrent", sql)])
                .await?;
            assert_eq!(status.applied.len(), 1);
            assert_eq!(status.applied[0].checksum, migration_checksum(sql));

            let changed = Migration::new(version, "concurrent", "SELECT 1");
            match runner.apply(&[changed]).await {
                Err(PgError::ChecksumMismatch {
                    version: mismatch, ..
                }) => assert_eq!(mismatch, version),
                other => panic!("неожиданный результат: {other:?}"),
            }

            let report = runner
                .apply(&[Migration::new(version, "concurrent", sql)])
                .await?;
            assert!(report.applied.is_empty());
            assert_eq!(report.skipped, vec![version]);

            client
                .simple_query(&format!(
                    "DELETE FROM \"_silent_migrations\" WHERE version = {version}"
                ))
                .await?;
            client
                .simple_query("DROP TABLE IF EXISTS silent_migration_concurrent")
                .await?;
            client.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn address_skips_dns_resolution() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
    });
    let config = PgConfig::new("postgres", "app")
        .host("unresolvable.invalid")
        .password("secret")
        .address(address)
        .sslmode(SslMode::Disable);

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            PgClient::connect(config).await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn pool_uses_preconfigured_address_without_dns() {
    let address = spawn_pool_server(1);
    let config = PgConfig::new("postgres", "app")
        .host("unresolvable.invalid")
        .password("secret")
        .address(address)
        .sslmode(SslMode::Disable);

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let pool = PgPool::with_config(config, PgPoolConfig::new(1)).await?;
            let connection = pool.acquire().await?;
            drop(connection);
            pool.close();
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
fn startup_timeout_reports_timeout_for_silent_server() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            thread::sleep(Duration::from_secs(2));
            drop(stream);
        }
    });
    let config = config(address).startup_timeout(Duration::from_millis(100));

    let runtime = Runtime::new().unwrap();
    let error = runtime.run(async move { PgClient::connect(config).await });
    assert!(matches!(error, Err(PgError::Timeout)), "{error:?}");
}

#[test]
fn statement_timeout_is_sent_as_startup_option() {
    let (sender, receiver) = std::sync::mpsc::channel();
    let address = spawn_server(move |stream| {
        let params = read_startup(stream);
        sender.send(params).unwrap();
        send_handshake_ok(stream);
    });
    let config = config(address).statement_timeout(Duration::from_millis(1500));

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            PgClient::connect(config).await?;
            Ok::<_, PgError>(())
        })
        .unwrap();

    let params = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("параметры startup");
    let options = params
        .iter()
        .find(|(name, _)| name == "options")
        .map(|(_, value)| value.as_str());
    assert_eq!(options, Some("-c statement_timeout=1500"));
}

#[test]
fn ensure_table_tolerates_concurrent_create() {
    let address = spawn_server(|stream| {
        let _ = read_startup(stream);
        send_handshake_ok(stream);
        assert!(
            expect_simple(stream).starts_with("CREATE TABLE IF NOT EXISTS \"_silent_migrations\"")
        );
        send(
            stream,
            b'E',
            &server_error(
                "23505",
                "duplicate key value violates unique constraint \"pg_type_typname_nsp_index\"",
            ),
        );
        send_ready(stream, b'I');
        assert!(expect_simple(stream).starts_with("ALTER TABLE \"_silent_migrations\""));
        send_command(stream, "ALTER TABLE", b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut client = PgClient::connect(config(address)).await?;
            let mut runner = MigrationRunner::new(&mut client);
            runner.ensure_table().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}
