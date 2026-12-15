use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use rcgen::{generate_simple_self_signed, CertifiedKey};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use silent_httpd::{HttpServer, Request, Response, Service, Shutdown};
use silent_io::Runtime;
use silent_tls::TlsAcceptor;

const TIMEOUT: Duration = Duration::from_secs(5);

struct RunningFactory {
    address: SocketAddr,
    shutdown: Shutdown,
    done: mpsc::Receiver<Result<(), String>>,
    host_thread: ThreadId,
}

impl RunningFactory {
    fn wait(self) -> Result<(), String> {
        self.done
            .recv_timeout(TIMEOUT)
            .map_err(|error| error.to_string())?
    }
}

fn spawn_factory_server<F, S>(factory: F, workers: usize) -> RunningFactory
where
    F: Fn(usize) -> S + Send + Sync + 'static,
    S: Service + Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let (done_sender, done_receiver) = mpsc::channel();
    let shutdown = Shutdown::new();
    let worker_shutdown = shutdown.clone();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = HttpServer::bind_reuseport("127.0.0.1:0".parse().expect("адрес"))
            .expect("bind_reuseport");
        sender
            .send((server.local_addr(), thread::current().id()))
            .expect("адрес не отправлен");
        let result = runtime
            .block_on(server.serve_workers_with_factory_and_shutdown(
                factory,
                workers,
                worker_shutdown,
            ))
            .expect("runtime")
            .map_err(|error| error.to_string());
        let _ = done_sender.send(result);
    });
    let (address, host_thread) = receiver.recv_timeout(TIMEOUT).expect("сервер не стартовал");
    RunningFactory {
        address,
        shutdown,
        done: done_receiver,
        host_thread,
    }
}

fn get_body(address: SocketAddr) -> String {
    let mut stream = TcpStream::connect(address).expect("подключение");
    stream
        .set_read_timeout(Some(TIMEOUT))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(TIMEOUT))
        .expect("write timeout");
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
        .expect("запрос");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("ответ");
    let position = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("граница заголовков");
    String::from_utf8(response[position + 4..].to_vec()).expect("utf8")
}

struct IndexedService {
    index: usize,
    local: Arc<AtomicUsize>,
    shared: Arc<AtomicUsize>,
}

impl Service for IndexedService {
    async fn call(&self, _request: Request) -> Response {
        let local = self.local.fetch_add(1, Ordering::SeqCst) + 1;
        let shared = self.shared.fetch_add(1, Ordering::SeqCst) + 1;
        Response::text(format!(
            "{}|{}|{}|{:?}",
            self.index,
            local,
            shared,
            thread::current().id()
        ))
    }
}

#[test]
fn factory_runs_once_per_worker_with_index_and_worker_threads() {
    const WORKERS: usize = 3;
    const CONNECTIONS: usize = 512;

    let calls: Arc<Mutex<Vec<(usize, ThreadId)>>> = Arc::new(Mutex::new(Vec::new()));
    let shared = Arc::new(AtomicUsize::new(0));
    let factory_log = Arc::clone(&calls);
    let factory_shared = Arc::clone(&shared);
    let factory = move |index: usize| {
        let thread = thread::current().id();
        factory_log
            .lock()
            .expect("журнал фабрики")
            .push((index, thread));
        IndexedService {
            index,
            local: Arc::new(AtomicUsize::new(0)),
            shared: Arc::clone(&factory_shared),
        }
    };
    let server = spawn_factory_server(factory, WORKERS);
    let test_thread = thread::current().id();
    let mut seen: HashMap<usize, usize> = HashMap::new();
    let mut total = 0_usize;
    for _ in 0..CONNECTIONS {
        total += 1;
        let body = get_body(server.address);
        let parts: Vec<&str> = body.split('|').collect();
        assert_eq!(parts.len(), 4, "{body}");
        let index: usize = parts[0].parse().expect("индекс");
        let local: usize = parts[1].parse().expect("локальный счётчик");
        let shared_value: usize = parts[2].parse().expect("общий счётчик");
        let call_thread = parts[3];
        let count = seen.entry(index).or_insert(0);
        *count += 1;
        assert_eq!(local, *count, "нарушен локальный счётчик worker {index}");
        assert_eq!(shared_value, total, "нарушен общий счётчик");
        let log = calls.lock().expect("журнал фабрики");
        let (_, factory_thread) = log
            .iter()
            .find(|(logged, _)| *logged == index)
            .expect("вызов фабрики");
        assert_eq!(
            call_thread,
            format!("{factory_thread:?}"),
            "запрос worker {index} обработан не на его потоке"
        );
    }
    assert_eq!(shared.load(Ordering::SeqCst), CONNECTIONS);

    let log = calls.lock().expect("журнал фабрики");
    assert_eq!(log.len(), WORKERS);
    let mut indices: Vec<usize> = log.iter().map(|(index, _)| *index).collect();
    indices.sort_unstable();
    assert_eq!(indices, vec![0, 1, 2]);
    let threads: HashSet<ThreadId> = log.iter().map(|(_, thread)| *thread).collect();
    assert_eq!(
        threads.len(),
        WORKERS,
        "фабрика должна идти на отдельных потоках"
    );
    assert!(!threads.contains(&server.host_thread));
    assert!(!threads.contains(&test_thread));
    assert!(!threads.contains(&thread::current().id()));
    drop(log);

    let mut seen_indices: Vec<usize> = seen.keys().copied().collect();
    seen_indices.sort_unstable();
    assert_eq!(seen_indices, vec![0, 1, 2]);
    assert_eq!(seen.values().sum::<usize>(), CONNECTIONS);

    server.shutdown.trigger();
    server.wait().expect("worker'ы остановились");
}

#[test]
fn factory_for_single_worker_runs_on_current_thread() {
    let calls: Arc<Mutex<Vec<(usize, ThreadId)>>> = Arc::new(Mutex::new(Vec::new()));
    let shared = Arc::new(AtomicUsize::new(0));
    let factory_log = Arc::clone(&calls);
    let factory_shared = Arc::clone(&shared);
    let factory = move |index: usize| {
        factory_log
            .lock()
            .expect("журнал фабрики")
            .push((index, thread::current().id()));
        IndexedService {
            index,
            local: Arc::new(AtomicUsize::new(0)),
            shared: Arc::clone(&factory_shared),
        }
    };
    let server = spawn_factory_server(factory, 1);
    let host_thread = server.host_thread;
    for _ in 0..8 {
        let body = get_body(server.address);
        let parts: Vec<&str> = body.split('|').collect();
        assert_eq!(parts.len(), 4, "{body}");
        assert_eq!(parts[0], "0");
        assert_eq!(parts[3], format!("{host_thread:?}"));
    }
    let log = calls.lock().expect("журнал фабрики");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].0, 0);
    assert_eq!(log[0].1, host_thread);
    drop(log);

    server.shutdown.trigger();
    server.wait().expect("worker остановился");
}

#[derive(Clone, Copy)]
struct SimpleService;

impl Service for SimpleService {
    async fn call(&self, _request: Request) -> Response {
        Response::text("ok")
    }
}

#[test]
fn factory_with_graceful_shutdown_stops_all_workers() {
    const WORKERS: usize = 4;
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let factory = move |_index: usize| {
        factory_calls.fetch_add(1, Ordering::SeqCst);
        SimpleService
    };
    let server = spawn_factory_server(factory, WORKERS);
    let deadline = Instant::now() + TIMEOUT;
    while calls.load(Ordering::SeqCst) < WORKERS {
        assert!(
            Instant::now() < deadline,
            "фабрика не вызвана для всех worker'ов"
        );
        thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..8 {
        let body = get_body(server.address);
        assert_eq!(body, "ok");
    }
    assert_eq!(calls.load(Ordering::SeqCst), WORKERS);
    server.shutdown.trigger();
    server.wait().expect("все worker'ы остановились");
    assert_eq!(calls.load(Ordering::SeqCst), WORKERS);
}

#[test]
fn factory_rejects_zero_workers_without_calling_factory() {
    let calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::clone(&calls);
    let factory = move |_index: usize| {
        factory_calls.fetch_add(1, Ordering::SeqCst);
        SimpleService
    };
    let runtime = Runtime::new().expect("runtime");
    let server = HttpServer::bind_reuseport("127.0.0.1:0".parse().expect("адрес")).expect("bind");
    let result = runtime
        .block_on(server.serve_workers_with_factory(factory, 0))
        .expect("runtime");
    assert!(result.is_err());

    let factory_calls = Arc::clone(&calls);
    let factory = move |_index: usize| {
        factory_calls.fetch_add(1, Ordering::SeqCst);
        SimpleService
    };
    let server = HttpServer::bind_reuseport("127.0.0.1:0".parse().expect("адрес")).expect("bind");
    let shutdown = Shutdown::new();
    let result = runtime
        .block_on(server.serve_workers_with_factory_and_shutdown(factory, 0, shutdown))
        .expect("runtime");
    assert!(result.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

struct TlsFactoryService {
    index: usize,
}

impl Service for TlsFactoryService {
    async fn call(&self, _request: Request) -> Response {
        Response::text(format!("tls factory {}", self.index))
    }
}

fn tls_client(
    address: SocketAddr,
    certificate: CertificateDer<'static>,
) -> (TcpStream, ClientConnection) {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).expect("корневой сертификат");
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut connection = ClientConnection::new(
        Arc::new(config),
        ServerName::try_from("localhost").expect("имя"),
    )
    .expect("соединение");
    let mut stream = TcpStream::connect(address).expect("подключение");
    stream
        .set_read_timeout(Some(TIMEOUT))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(TIMEOUT))
        .expect("write timeout");
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let mut output = Vec::new();
        while connection.write_tls(&mut output).expect("write_tls") > 0 {}
        if !output.is_empty() {
            stream.write_all(&output).expect("отправка");
        }
        if !connection.is_handshaking() {
            break;
        }
        let read = stream.read(&mut buffer).expect("чтение");
        assert!(read > 0, "TLS server closed during handshake");
        connection
            .read_tls(&mut Cursor::new(&buffer[..read]))
            .expect("read_tls");
        connection.process_new_packets().expect("пакеты");
    }
    (stream, connection)
}

fn tls_http1(address: SocketAddr, certificate: CertificateDer<'static>) -> String {
    let (mut stream, mut connection) = tls_client(address, certificate);
    connection
        .writer()
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .expect("запрос");
    let mut output = Vec::new();
    while connection.write_tls(&mut output).expect("write_tls") > 0 {}
    stream.write_all(&output).expect("отправка");
    let mut response = Vec::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let read = stream.read(&mut buffer).expect("чтение");
        if read == 0 {
            break;
        }
        connection
            .read_tls(&mut Cursor::new(&buffer[..read]))
            .expect("read_tls");
        connection.process_new_packets().expect("пакеты");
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
    String::from_utf8(response).expect("utf8")
}

#[test]
fn factory_serves_tls_over_workers() {
    const WORKERS: usize = 2;
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string()]).expect("сертификат");
    let acceptor = TlsAcceptor::from_pem(
        cert.pem().as_bytes(),
        signing_key.serialize_pem().as_bytes(),
    )
    .expect("acceptor");
    let certificate = cert.der().clone();
    let (sender, receiver) = mpsc::channel();
    let (done_sender, done_receiver) = mpsc::channel();
    let shutdown = Shutdown::new();
    let worker_shutdown = shutdown.clone();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = HttpServer::bind_reuseport("127.0.0.1:0".parse().expect("адрес"))
            .expect("bind_reuseport")
            .tls(acceptor);
        sender
            .send((server.local_addr(), thread::current().id()))
            .expect("адрес не отправлен");
        let result = runtime
            .block_on(server.serve_workers_with_factory_and_shutdown(
                |index: usize| TlsFactoryService { index },
                WORKERS,
                worker_shutdown,
            ))
            .expect("runtime")
            .map_err(|error| error.to_string());
        let _ = done_sender.send(result);
    });
    let (address, _) = receiver.recv_timeout(TIMEOUT).expect("сервер не стартовал");
    let mut seen = HashSet::new();
    for _ in 0..32 {
        let response = tls_http1(address, certificate.clone());
        assert!(response.contains("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("tls factory "), "{response}");
        for index in 0..WORKERS {
            if response.ends_with(&format!("tls factory {index}")) {
                seen.insert(index);
            }
        }
    }
    assert_eq!(seen.len(), WORKERS);
    shutdown.trigger();
    done_receiver
        .recv_timeout(TIMEOUT)
        .expect("serve не завершился")
        .expect("serve завершился ошибкой");
}
