use std::error::Error;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use silent_bench::config::LoadConfig;
use silent_bench::http::{content_length, header_end, is_ok_status, REQUEST};

struct Client {
    stream: TcpStream,
    pending: Vec<u8>,
}

impl Client {
    fn connect(addr: SocketAddr) -> io::Result<Self> {
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            pending: Vec::with_capacity(8192),
        })
    }

    fn request(&mut self) -> io::Result<()> {
        self.stream.write_all(REQUEST)?;
        loop {
            if let Some(end) = header_end(&self.pending) {
                let head = &self.pending[..end];
                if !is_ok_status(head) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected status line",
                    ));
                }
                let length = content_length(head).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "missing content-length")
                })?;
                let total = end + length;
                if self.pending.len() >= total {
                    self.pending.drain(..total);
                    return Ok(());
                }
            }
            let mut chunk = [0u8; 4096];
            let read = self.stream.read(&mut chunk)?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "server closed the connection",
                ));
            }
            self.pending.extend_from_slice(&chunk[..read]);
            if self.pending.len() > 64 * 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "response too large",
                ));
            }
        }
    }
}

struct WorkerResult {
    ok: u64,
    errors: u64,
    latencies: Vec<u64>,
}

fn ensure_client(addr: SocketAddr, client: &mut Option<Client>) -> Option<&mut Client> {
    if client.is_none() {
        *client = Client::connect(addr).ok();
    }
    client.as_mut()
}

fn worker(
    addr: SocketAddr,
    warmup: u64,
    requests: u64,
    duration: Option<Duration>,
    ready: Arc<Barrier>,
    go: Arc<Barrier>,
) -> WorkerResult {
    let mut result = WorkerResult {
        ok: 0,
        errors: 0,
        latencies: Vec::with_capacity(requests.min(1_000_000) as usize),
    };
    let mut client = Client::connect(addr).ok();
    for _ in 0..warmup {
        match ensure_client(addr, &mut client) {
            Some(connection) => {
                if connection.request().is_err() {
                    client = None;
                }
            }
            None => break,
        }
    }
    ready.wait();
    go.wait();
    let deadline = duration.map(|limit| Instant::now() + limit);
    let mut issued = 0u64;
    loop {
        if let Some(deadline) = deadline {
            if Instant::now() >= deadline {
                break;
            }
        } else if issued >= requests {
            break;
        }
        issued += 1;
        let Some(connection) = ensure_client(addr, &mut client) else {
            result.errors += 1;
            continue;
        };
        let started = Instant::now();
        match connection.request() {
            Ok(()) => {
                result.ok += 1;
                result.latencies.push(started.elapsed().as_nanos() as u64);
            }
            Err(_) => {
                result.errors += 1;
                client = None;
            }
        }
    }
    result
}

fn percentile(sorted: &[u64], quantile: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() as f64 - 1.0) * quantile).round() as usize;
    sorted[index.min(sorted.len() - 1)] as f64
}

fn main() -> Result<(), Box<dyn Error>> {
    let config = LoadConfig::from_env()?;
    let addr = config.endpoint.socket_addr();
    let ready = Arc::new(Barrier::new(config.connections + 1));
    let go = Arc::new(Barrier::new(config.connections + 1));
    let base_requests = config.requests / config.connections as u64;
    let extra_requests = config.requests % config.connections as u64;
    let base_warmup = config.warmup / config.connections as u64;
    let extra_warmup = config.warmup % config.connections as u64;
    let duration = config.duration.map(Duration::from_secs_f64);
    let mut handles = Vec::with_capacity(config.connections);
    for index in 0..config.connections {
        let position = index as u64;
        let requests = base_requests + u64::from(position < extra_requests);
        let warmup = base_warmup + u64::from(position < extra_warmup);
        let ready = Arc::clone(&ready);
        let go = Arc::clone(&go);
        let handle = thread::Builder::new()
            .name(format!("loadgen-{index}"))
            .spawn(move || worker(addr, warmup, requests, duration, ready, go))?;
        handles.push(handle);
    }
    ready.wait();
    let started = Instant::now();
    go.wait();
    let mut ok = 0u64;
    let mut errors = 0u64;
    let mut latencies = Vec::new();
    for handle in handles {
        let result = handle
            .join()
            .map_err(|_| io::Error::other("loadgen worker panicked"))?;
        ok += result.ok;
        errors += result.errors;
        latencies.extend(result.latencies);
    }
    let elapsed = started.elapsed();
    latencies.sort_unstable();
    let seconds = elapsed.as_secs_f64();
    let rps = if seconds > 0.0 {
        ok as f64 / seconds
    } else {
        0.0
    };
    println!("addr={addr}");
    println!(
        "connections={} requests={} warmup={}",
        config.connections, config.requests, config.warmup
    );
    println!(
        "ok={ok} errors={errors} duration_ms={:.2}",
        seconds * 1000.0
    );
    println!("rps={rps:.0}");
    println!(
        "latency_us p50={:.2} p99={:.2} p999={:.2}",
        percentile(&latencies, 0.50) / 1000.0,
        percentile(&latencies, 0.99) / 1000.0,
        percentile(&latencies, 0.999) / 1000.0,
    );
    if ok == 0 {
        return Err(io::Error::other("no successful requests").into());
    }
    Ok(())
}
