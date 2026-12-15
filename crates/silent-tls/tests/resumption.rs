use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::client::{
    ClientSessionMemoryCache, ClientSessionStore, Tls12ClientSessionValue, Tls13ClientSessionValue,
};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::server::{ServerSessionMemoryCache, StoresServerSessions};
use rustls::{HandshakeKind, NamedGroup};
use silent_tls::{ReadOutcome, TlsAcceptor, TlsClientSession, TlsConnector, TlsError, TlsSession};
use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(10);

fn acceptor() -> (TlsAcceptor, CertificateDer<'static>) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let acceptor = TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .unwrap();
    (acceptor, cert.der().clone())
}

fn spawn_server(
    acceptor: TlsAcceptor,
    count: usize,
) -> (u16, JoinHandle<Vec<Option<HandshakeKind>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let thread = std::thread::spawn(move || {
        let mut kinds = Vec::with_capacity(count);
        for _ in 0..count {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
            stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
            let mut session = acceptor.accept().unwrap();
            server_handshake(&mut session, &mut stream).unwrap();
            kinds.push(session.handshake_kind());
            session.write_plaintext(b"ok").unwrap();
            session.close().unwrap();
            flush_server(&mut session, &mut stream).unwrap();
        }
        kinds
    });
    (port, thread)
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
        session.feed(&buffer[..read])?;
    }
}

fn read_until_closed(
    client: &mut TlsClientSession,
    stream: &mut TcpStream,
) -> Result<Vec<u8>, TlsError> {
    let mut response = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        match client.read_blocking(stream, &mut buffer)? {
            ReadOutcome::Data(read) => response.extend_from_slice(&buffer[..read]),
            ReadOutcome::Closed => return Ok(response),
            ReadOutcome::WouldBlock => panic!("read_blocking вернул WouldBlock"),
        }
    }
}

fn connect(connector: &TlsConnector, port: u16) -> Result<(TlsClientSession, TcpStream), TlsError> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut session = connector.connect("localhost")?;
    session.handshake_blocking(&mut stream)?;
    Ok((session, stream))
}

fn connect_and_read(connector: &TlsConnector, port: u16) -> Option<HandshakeKind> {
    let (mut client, mut stream) = connect(connector, port).unwrap();
    let response = read_until_closed(&mut client, &mut stream).unwrap();
    assert_eq!(response, b"ok");
    client.handshake_kind()
}

struct CountingServerStore {
    sessions: Mutex<HashMap<Vec<u8>, Vec<u8>>>,
    puts: AtomicUsize,
    gets: AtomicUsize,
    takes: AtomicUsize,
}

impl CountingServerStore {
    fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            puts: AtomicUsize::new(0),
            gets: AtomicUsize::new(0),
            takes: AtomicUsize::new(0),
        }
    }

    fn clear(&self) {
        self.sessions.lock().unwrap().clear();
    }
}

impl fmt::Debug for CountingServerStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CountingServerStore")
            .field("puts", &self.puts.load(Ordering::SeqCst))
            .field("gets", &self.gets.load(Ordering::SeqCst))
            .field("takes", &self.takes.load(Ordering::SeqCst))
            .finish()
    }
}

impl StoresServerSessions for CountingServerStore {
    fn put(&self, key: Vec<u8>, value: Vec<u8>) -> bool {
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.sessions.lock().unwrap().insert(key, value);
        true
    }

    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.sessions.lock().unwrap().get(key).cloned()
    }

    fn take(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.takes.fetch_add(1, Ordering::SeqCst);
        self.sessions.lock().unwrap().remove(key)
    }

    fn can_cache(&self) -> bool {
        true
    }
}

struct CountingClientStore {
    inner: Arc<ClientSessionMemoryCache>,
    inserts: AtomicUsize,
    takes: AtomicUsize,
}

impl CountingClientStore {
    fn new(capacity: usize) -> Self {
        Self {
            inner: Arc::new(ClientSessionMemoryCache::new(capacity)),
            inserts: AtomicUsize::new(0),
            takes: AtomicUsize::new(0),
        }
    }
}

impl fmt::Debug for CountingClientStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CountingClientStore")
            .field("inserts", &self.inserts.load(Ordering::SeqCst))
            .field("takes", &self.takes.load(Ordering::SeqCst))
            .finish()
    }
}

impl ClientSessionStore for CountingClientStore {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: NamedGroup) {
        self.inner.set_kx_hint(server_name, group);
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<NamedGroup> {
        self.inner.kx_hint(server_name)
    }

    fn set_tls12_session(&self, server_name: ServerName<'static>, value: Tls12ClientSessionValue) {
        self.inner.set_tls12_session(server_name, value);
    }

    fn tls12_session(&self, server_name: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        self.inner.tls12_session(server_name)
    }

    fn remove_tls12_session(&self, server_name: &ServerName<'static>) {
        self.inner.remove_tls12_session(server_name);
    }

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: Tls13ClientSessionValue,
    ) {
        self.inserts.fetch_add(1, Ordering::SeqCst);
        self.inner.insert_tls13_ticket(server_name, value);
    }

    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'static>,
    ) -> Option<Tls13ClientSessionValue> {
        let ticket = self.inner.take_tls13_ticket(server_name);
        if ticket.is_some() {
            self.takes.fetch_add(1, Ordering::SeqCst);
        }
        ticket
    }
}

#[test]
fn default_configuration_resumes_session() {
    let (acceptor, certificate) = acceptor();
    let (port, server) = spawn_server(acceptor, 2);
    let connector = TlsConnector::from_der([certificate]).unwrap();

    let first = connect_and_read(&connector, port);
    let second = connect_and_read(&connector, port);
    let server_kinds = server.join().unwrap();

    assert_eq!(first, Some(HandshakeKind::Full));
    assert_eq!(second, Some(HandshakeKind::Resumed));
    assert_eq!(server_kinds[0], Some(HandshakeKind::Full));
    assert_eq!(server_kinds[1], Some(HandshakeKind::Resumed));
}

#[test]
fn disabled_tickets_force_full_handshake() {
    let (acceptor, certificate) = acceptor();
    let acceptor = acceptor.disable_tickets();
    let (port, server) = spawn_server(acceptor, 2);
    let connector = TlsConnector::from_der([certificate]).unwrap();

    let first = connect_and_read(&connector, port);
    let second = connect_and_read(&connector, port);
    let server_kinds = server.join().unwrap();

    assert_eq!(first, Some(HandshakeKind::Full));
    assert_eq!(second, Some(HandshakeKind::Full));
    assert_eq!(server_kinds, vec![Some(HandshakeKind::Full); 2]);
}

#[test]
fn custom_stores_are_used_for_resumption() {
    let (acceptor, certificate) = acceptor();
    let server_store = Arc::new(CountingServerStore::new());
    let acceptor = acceptor.session_storage(server_store.clone());
    let (port, server) = spawn_server(acceptor, 2);

    let client_store = Arc::new(CountingClientStore::new(8));
    let connector = TlsConnector::from_der([certificate])
        .unwrap()
        .with_session_store(client_store.clone());

    let first = connect_and_read(&connector, port);
    let second = connect_and_read(&connector, port);
    let server_kinds = server.join().unwrap();

    assert_eq!(first, Some(HandshakeKind::Full));
    assert_eq!(second, Some(HandshakeKind::Resumed));
    assert_eq!(
        server_kinds,
        vec![Some(HandshakeKind::Full), Some(HandshakeKind::Resumed)]
    );
    assert!(server_store.puts.load(Ordering::SeqCst) >= 1);
    assert!(server_store.takes.load(Ordering::SeqCst) >= 1);
    assert!(client_store.inserts.load(Ordering::SeqCst) >= 1);
    assert!(client_store.takes.load(Ordering::SeqCst) >= 1);
}

#[test]
fn missing_server_session_falls_back_to_full_handshake() {
    let (acceptor, certificate) = acceptor();
    let server_store = Arc::new(CountingServerStore::new());
    let acceptor = acceptor.session_storage(server_store.clone());
    let (port, server) = spawn_server(acceptor, 2);

    let connector = TlsConnector::from_der([certificate]).unwrap();
    let first = connect_and_read(&connector, port);
    server_store.clear();
    let second = connect_and_read(&connector, port);
    let server_kinds = server.join().unwrap();

    assert_eq!(first, Some(HandshakeKind::Full));
    assert_eq!(second, Some(HandshakeKind::Full));
    assert_eq!(server_kinds, vec![Some(HandshakeKind::Full); 2]);
}

#[test]
fn missing_client_session_falls_back_to_full_handshake() {
    let (acceptor, certificate) = acceptor();
    let (port, server) = spawn_server(acceptor, 2);

    let first_connector = TlsConnector::from_der([certificate.clone()]).unwrap();
    let first = connect_and_read(&first_connector, port);
    let second_connector = TlsConnector::from_der([certificate]).unwrap();
    let second = connect_and_read(&second_connector, port);
    let server_kinds = server.join().unwrap();

    assert_eq!(first, Some(HandshakeKind::Full));
    assert_eq!(second, Some(HandshakeKind::Full));
    assert_eq!(server_kinds, vec![Some(HandshakeKind::Full); 2]);
}

#[test]
fn configured_capacity_and_ticket_count_resume_session() {
    let (acceptor, certificate) = acceptor();
    let acceptor = acceptor.tls13_tickets(2).session_cache_capacity(16);
    let (port, server) = spawn_server(acceptor, 2);
    let connector = TlsConnector::from_der([certificate])
        .unwrap()
        .session_store_capacity(4);

    let first = connect_and_read(&connector, port);
    let second = connect_and_read(&connector, port);
    let server_kinds = server.join().unwrap();

    assert_eq!(first, Some(HandshakeKind::Full));
    assert_eq!(second, Some(HandshakeKind::Resumed));
    assert_eq!(
        server_kinds,
        vec![Some(HandshakeKind::Full), Some(HandshakeKind::Resumed)]
    );
}

#[test]
fn built_in_memory_caches_are_constructible() {
    let server_cache: Arc<dyn StoresServerSessions> = ServerSessionMemoryCache::new(4);
    assert!(server_cache.can_cache());
    let client_cache: Arc<dyn ClientSessionStore> = Arc::new(ClientSessionMemoryCache::new(4));
    assert!(format!("{client_cache:?}").contains("ClientSessionMemoryCache"));
}
