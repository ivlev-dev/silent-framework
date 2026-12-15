use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use silent_http::StatusCode;
use silent_httpd::{HttpServer, Request, Response, Service, Shutdown};
use silent_io::Runtime;

struct CountingAllocator;

static ARMED: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy)]
struct Hello;

impl Service for Hello {
    async fn call(&self, _request: Request) -> Response {
        let mut response = Response::new(StatusCode::OK, Bytes::from_static(b"hello"));
        let _ = response.headers.append_static("content-type", "text/plain");
        response
    }
}

const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: keep-alive\r\n\r\n";
const RESPONSE: &[u8] =
    b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\n\r\nhello";

fn exchange(stream: &mut TcpStream, request: &[u8], reply: &mut [u8]) {
    stream.write_all(request).expect("запрос");
    stream.read_exact(reply).expect("ответ");
    assert_eq!(reply, RESPONSE);
}

#[test]
fn established_keep_alive_request_path_does_not_allocate() {
    let (address_sender, address_receiver) = mpsc::channel();
    let (done_sender, done_receiver) = mpsc::channel();
    let shutdown = Shutdown::new();
    let worker_shutdown = shutdown.clone();
    thread::spawn(move || {
        let runtime = Runtime::new().expect("runtime");
        let server =
            HttpServer::bind("127.0.0.1:0".parse::<SocketAddr>().expect("адрес")).expect("bind");
        address_sender
            .send(server.local_addr())
            .expect("адрес не отправлен");
        let result = runtime
            .block_on(server.serve_with_shutdown(Hello, worker_shutdown))
            .expect("runtime")
            .map_err(|error| error.to_string());
        let _ = done_sender.send(result);
    });
    let address = address_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("сервер не стартовал");
    let mut stream = TcpStream::connect(address).expect("подключение");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .expect("write timeout");
    stream.set_nodelay(true).expect("nodelay");
    let mut reply = [0u8; RESPONSE.len()];
    for _ in 0..1000 {
        exchange(&mut stream, REQUEST, &mut reply);
    }
    ALLOCATIONS.store(0, Ordering::SeqCst);
    ARMED.store(true, Ordering::SeqCst);
    for _ in 0..1000 {
        exchange(&mut stream, REQUEST, &mut reply);
    }
    ARMED.store(false, Ordering::SeqCst);
    let allocations = ALLOCATIONS.load(Ordering::SeqCst);
    shutdown.trigger();
    let _ = stream.shutdown(std::net::Shutdown::Both);
    done_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("serve не завершился")
        .expect("serve завершился ошибкой");
    assert_eq!(
        allocations, 0,
        "аллокаций на keep-alive запрос: {allocations}"
    );
}
