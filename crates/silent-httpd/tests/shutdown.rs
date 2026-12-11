use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use silent_httpd::{HttpServer, Request, Response, ServerStats, Service, Shutdown, ShutdownConfig};
use silent_io::Runtime;

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
struct EchoService;

impl Service for EchoService {
    async fn call(&self, request: Request) -> Response {
        Response::text(String::from_utf8_lossy(request.path()).into_owned())
    }
}

#[derive(Clone)]
struct GateService {
    gate: Shutdown,
    started: Arc<AtomicBool>,
}

impl Service for GateService {
    async fn call(&self, _request: Request) -> Response {
        self.started.store(true, Ordering::Release);
        self.gate.wait().await;
        Response::text("drained")
    }
}

struct RunningServer {
    address: SocketAddr,
    shutdown: Shutdown,
    done: mpsc::Receiver<Result<(), String>>,
    stats: ServerStats,
}

impl RunningServer {
    fn wait(self) -> Result<(), String> {
        self.done
            .recv_timeout(TIMEOUT)
            .map_err(|error| error.to_string())?
    }

    fn wait_duration(self) -> Duration {
        let start = Instant::now();
        let result = self
            .done
            .recv_timeout(TIMEOUT)
            .expect("serve не завершился");
        result.expect("serve завершился ошибкой");
        start.elapsed()
    }
}

fn spawn_server<S>(service: S, workers: usize, config: ShutdownConfig) -> RunningServer
where
    S: Service + Clone + Send + 'static,
{
    let (address_sender, address_receiver) = mpsc::channel();
    let (done_sender, done_receiver) = mpsc::channel();
    let shutdown = Shutdown::new();
    let worker_shutdown = shutdown.clone();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server = HttpServer::bind("127.0.0.1:0".parse().expect("адрес"))
            .expect("bind")
            .shutdown_config(config);
        let stats = server.stats();
        address_sender
            .send((server.local_addr(), stats))
            .expect("адрес не отправлен");
        let result = runtime
            .block_on(server.serve_workers_with_shutdown(service, workers, worker_shutdown))
            .expect("runtime")
            .map_err(|error| error.to_string());
        let _ = done_sender.send(result);
    });
    let (address, stats) = address_receiver
        .recv_timeout(TIMEOUT)
        .expect("сервер не стартовал");
    RunningServer {
        address,
        shutdown,
        done: done_receiver,
        stats,
    }
}

fn connect(address: SocketAddr) -> TcpStream {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match TcpStream::connect(address) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(TIMEOUT))
                    .expect("read timeout");
                stream
                    .set_write_timeout(Some(TIMEOUT))
                    .expect("write timeout");
                return stream;
            }
            Err(error) => {
                assert!(
                    Instant::now() < deadline,
                    "не удалось подключиться к {address}: {error}"
                );
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn write_request(stream: &mut TcpStream, keep_alive: bool) {
    let connection = if keep_alive { "keep-alive" } else { "close" };
    let request = format!("GET / HTTP/1.1\r\nHost: test\r\nConnection: {connection}\r\n\r\n");
    stream.write_all(request.as_bytes()).expect("запрос");
}

fn read_response(reader: &mut BufReader<TcpStream>) -> (u16, HashMap<String, String>, Vec<u8>) {
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("статус");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .expect("код статуса");
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("заголовок");
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body).expect("тело");
    (status, headers, body)
}

fn wait_for_stats(stats: &ServerStats, condition: impl Fn(&ServerStats) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if condition(stats) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "статистика не достигла ожидаемого состояния: {:?}",
        stats.snapshot()
    );
}

#[test]
fn trigger_before_accept_finishes_serve() {
    let server = spawn_server(EchoService, 1, ShutdownConfig::default());
    server.shutdown.trigger();
    server.wait().expect("serve завершился");
}

#[test]
fn in_flight_request_gets_connection_close() {
    let gate = Shutdown::new();
    let started = Arc::new(AtomicBool::new(false));
    let service = GateService {
        gate: gate.clone(),
        started: Arc::clone(&started),
    };
    let server = spawn_server(service, 1, ShutdownConfig::default());
    let mut stream = connect(server.address);
    write_request(&mut stream, true);

    let deadline = Instant::now() + TIMEOUT;
    while !started.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "service не вызван");
        thread::sleep(Duration::from_millis(5));
    }

    server.shutdown.trigger();
    gate.trigger();

    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let (status, headers, body) = read_response(&mut reader);
    assert_eq!(status, 200);
    assert_eq!(body, b"drained");
    assert_eq!(headers.get("connection").map(String::as_str), Some("close"));

    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).expect("чтение до EOF");
    assert!(rest.is_empty(), "после ответа не должно быть данных");
    server.wait().expect("serve завершился");
}

#[test]
fn idle_keep_alive_connection_closes_immediately() {
    let server = spawn_server(EchoService, 1, ShutdownConfig::default());
    let mut stream = connect(server.address);
    write_request(&mut stream, true);
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let (status, headers, _) = read_response(&mut reader);
    assert_eq!(status, 200);
    assert_ne!(headers.get("connection").map(String::as_str), Some("close"));

    server.shutdown.trigger();
    let mut rest = Vec::new();
    stream
        .read_to_end(&mut rest)
        .expect("idle-соединение закрыто");
    assert!(rest.is_empty());
    server.wait().expect("serve завершился");
}

#[test]
fn new_connection_after_trigger_is_rejected() {
    let server = spawn_server(EchoService, 1, ShutdownConfig::default());
    let address = server.address;
    server.shutdown.trigger();
    server.wait().expect("serve завершился");
    assert!(
        TcpStream::connect(address).is_err(),
        "listener должен быть закрыт после shutdown"
    );
}

#[test]
fn multi_worker_stops_after_single_trigger() {
    let server = spawn_server(EchoService, 4, ShutdownConfig::default());
    for _ in 0..4 {
        let mut stream = connect(server.address);
        write_request(&mut stream, false);
        let mut response = Vec::new();
        stream.read_to_end(&mut response).expect("ответ");
        assert!(response.starts_with(b"HTTP/1.1 200"));
    }
    server.shutdown.trigger();
    server.wait().expect("все worker'ы завершились");
}

#[test]
fn grace_deadline_limits_stalled_request() {
    let config = ShutdownConfig {
        grace: Duration::from_millis(100),
        poll_interval: Duration::from_millis(5),
    };
    let server = spawn_server(EchoService, 1, config);
    let mut stream = connect(server.address);
    stream
        .write_all(b"POST / HTTP/1.1\r\nHost: test\r\nContent-Length: 32\r\n\r\npartial")
        .expect("неполный запрос");
    thread::sleep(Duration::from_millis(50));
    server.shutdown.trigger();
    let elapsed = server.wait_duration();
    assert!(
        elapsed < Duration::from_secs(2),
        "grace не ограничил завершение: {elapsed:?}"
    );
}

#[test]
fn shutdown_waiters_survive_clones_and_repeat() {
    let runtime = Runtime::new().expect("runtime");
    let shutdown = Shutdown::new();
    let trigger = shutdown.clone();
    let worker = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        trigger.trigger();
        trigger.trigger();
    });
    runtime
        .block_on(async {
            shutdown.wait().await;
            shutdown.clone().wait().await;
            shutdown.wait().await;
        })
        .expect("runtime");
    worker.join().expect("trigger thread");
    assert!(shutdown.is_triggered());
}

#[test]
fn stats_track_accepted_and_completed_connections() {
    let server = spawn_server(EchoService, 1, ShutdownConfig::default());
    let stats = server.stats.clone();
    let mut stream = connect(server.address);
    write_request(&mut stream, false);
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let (status, _, _) = read_response(&mut reader);
    assert_eq!(status, 200);
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).expect("EOF");

    wait_for_stats(&stats, |stats| stats.completed() >= 1);
    let snapshot = stats.snapshot();
    assert!(snapshot.accepted >= 1, "{snapshot:?}");
    assert_eq!(snapshot.active, 0, "{snapshot:?}");
    assert!(snapshot.completed >= 1, "{snapshot:?}");
    assert_eq!(snapshot.dropped, 0, "{snapshot:?}");

    server.shutdown.trigger();
    server.wait().expect("serve завершился");
}
