use std::collections::HashSet;
use std::future::Future;
use std::io::{Read, Write};
use std::net::{Shutdown as StdShutdown, SocketAddr, TcpStream as StdStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use silent_io::{Runtime, Shutdown, TcpListener, TcpStream};

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn client(address: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut stream = StdStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(payload).unwrap();
    stream.shutdown(StdShutdown::Write).unwrap();
    let mut received = Vec::new();
    stream.read_to_end(&mut received).unwrap();
    received
}

async fn echo(stream: TcpStream) {
    let mut buffer = vec![0u8; 4096];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if stream.write_all(&buffer[..read]).await.is_err() {
                    break;
                }
            }
        }
    }
    let _ = stream.shutdown(Shutdown::Both).await;
}

#[test]
fn echo_single_connection() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        assert_eq!(peer.ip(), address.ip());
        echo(stream).await;
    });
    let client_thread = thread::spawn(move || client(address, b"hello silent-io"));
    runtime.block_on(server).unwrap().unwrap();
    let received = client_thread.join().unwrap();
    assert_eq!(received, b"hello silent-io");
}

#[test]
fn echo_concurrent_connections() {
    const CONNECTIONS: usize = 16;
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let mut tasks = Vec::with_capacity(CONNECTIONS);
        for _ in 0..CONNECTIONS {
            let (stream, _) = listener.accept().await.unwrap();
            tasks.push(silent_io::spawn(echo(stream)));
        }
        for task in tasks {
            task.await.unwrap();
        }
    });
    let clients: Vec<_> = (0..CONNECTIONS)
        .map(|index| {
            thread::spawn(move || {
                let payload = format!("connection-{index}").into_bytes();
                let received = client(address, &payload);
                assert_eq!(received, payload);
            })
        })
        .collect();
    runtime.block_on(server).unwrap().unwrap();
    for handle in clients {
        handle.join().unwrap();
    }
}

#[test]
fn echo_large_payload() {
    const SIZE: usize = 1 << 20;
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        echo(stream).await;
    });
    let client_thread = thread::spawn(move || {
        let stream = StdStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let writing = thread::spawn(move || {
            let payload = vec![0xa5u8; SIZE];
            writer.write_all(&payload).unwrap();
            writer.shutdown(StdShutdown::Write).unwrap();
        });
        let mut reader = stream;
        let mut received = Vec::with_capacity(SIZE);
        reader.read_to_end(&mut received).unwrap();
        writing.join().unwrap();
        received
    });
    runtime.block_on(server).unwrap().unwrap();
    let received = client_thread.join().unwrap();
    assert_eq!(received.len(), SIZE);
    assert!(received.iter().all(|byte| *byte == 0xa5));
}

#[test]
fn shutdown_write_produces_eof() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        stream.write_all(b"bye").await.unwrap();
        stream.shutdown(Shutdown::Write).await.unwrap();
        let mut buffer = [0u8; 16];
        let read = stream.read(&mut buffer).await.unwrap();
        assert_eq!(read, 0);
    });
    let client_thread = thread::spawn(move || {
        let mut stream = StdStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut received = Vec::new();
        stream.read_to_end(&mut received).unwrap();
        received
    });
    runtime.block_on(server).unwrap().unwrap();
    assert_eq!(client_thread.join().unwrap(), b"bye");
}

async fn join2<A: Future, B: Future>(first: A, second: B) -> (A::Output, B::Output) {
    let mut first = Box::pin(first);
    let mut second = Box::pin(second);
    let mut first_output = None;
    let mut second_output = None;
    std::future::poll_fn(|context| {
        if first_output.is_none() {
            if let Poll::Ready(value) = first.as_mut().poll(context) {
                first_output = Some(value);
            }
        }
        if second_output.is_none() {
            if let Poll::Ready(value) = second.as_mut().poll(context) {
                second_output = Some(value);
            }
        }
        match (first_output.take(), second_output.take()) {
            (Some(first_value), Some(second_value)) => Poll::Ready((first_value, second_value)),
            (first_value, second_value) => {
                first_output = first_value;
                second_output = second_value;
                Poll::Pending
            }
        }
    })
    .await
}

#[test]
fn full_duplex_read_and_write() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 4];
        let (read, written) = join2(stream.read(&mut buffer), stream.write(b"pong")).await;
        assert_eq!(read.unwrap(), 4);
        assert_eq!(written.unwrap(), 4);
        assert_eq!(&buffer, b"ping");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = StdStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut greeting = [0u8; 4];
        stream.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting, b"pong");
        stream.write_all(b"ping").unwrap();
    });
    runtime.block_on(server).unwrap().unwrap();
    client_thread.join().unwrap();
}

#[test]
fn dropped_read_future_cancels_operation() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 16];
        let mut pending = Box::pin(stream.read(&mut buffer));
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        assert!(pending.as_mut().poll(&mut context).is_pending());
        drop(pending);
        stream.write_all(b"ping").await.unwrap();
        let read = stream.read(&mut buffer).await.unwrap();
        assert_eq!(&buffer[..read], b"ping");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = StdStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut greeting = [0u8; 4];
        stream.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting, b"ping");
        stream.write_all(b"ping").unwrap();
        stream.shutdown(StdShutdown::Write).unwrap();
    });
    runtime.block_on(server).unwrap().unwrap();
    client_thread.join().unwrap();
}

#[test]
fn accept_future_can_be_dropped_between_polls() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let mut first = Box::pin(listener.accept());
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        assert!(first.as_mut().poll(&mut context).is_pending());
        drop(first);

        let (stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 4];
        let read = stream.read(&mut buffer).await.unwrap();
        assert_eq!(&buffer[..read], b"pong");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = StdStream::connect(address).unwrap();
        stream.write_all(b"pong").unwrap();
        stream.shutdown(StdShutdown::Write).unwrap();
    });
    runtime.block_on(server).unwrap().unwrap();
    client_thread.join().unwrap();
}

#[test]
fn listener_drop_cancels_accept_and_allows_rebind() {
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(async {
            let listener = TcpListener::bind(loopback(0))?;
            let address = listener.local_addr();
            let mut pending = Box::pin(listener.accept());
            let waker = Waker::noop();
            let mut context = Context::from_waker(waker);
            assert!(pending.as_mut().poll(&mut context).is_pending());
            drop(pending);
            drop(listener);

            let rebound = TcpListener::bind(address)?;
            assert_eq!(rebound.local_addr(), address);
            drop(rebound);
            Ok::<(), silent_io::Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn bind_reports_address_in_use() {
    let holder = std::net::TcpListener::bind(loopback(0)).unwrap();
    let address = holder.local_addr().unwrap();
    let error = TcpListener::bind(address).unwrap_err();
    match error {
        silent_io::Error::Io(inner) => {
            assert_eq!(inner.kind(), std::io::ErrorKind::AddrInUse);
        }
        other => panic!("неожиданная ошибка: {other:?}"),
    }
}

#[derive(Default)]
struct Signal {
    ready: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Signal {
    fn poll_ready(&self, context: &mut Context<'_>) -> bool {
        if self.ready.load(Ordering::SeqCst) {
            return true;
        }
        let mut slot = self.waker.lock().unwrap();
        *slot = Some(context.waker().clone());
        drop(slot);
        self.ready.load(Ordering::SeqCst)
    }

    fn fire(&self) {
        self.ready.store(true, Ordering::SeqCst);
        let waker = self.waker.lock().unwrap().take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

#[test]
fn detached_task_runs_without_join_handle() {
    let runtime = Runtime::new().unwrap();
    let signal = Arc::new(Signal::default());
    let trigger = Arc::clone(&signal);
    runtime.spawn_detached(async move {
        trigger.fire();
    });
    let value = runtime
        .block_on(std::future::poll_fn(|context| {
            if signal.poll_ready(context) {
                Poll::Ready(5u32)
            } else {
                Poll::Pending
            }
        }))
        .unwrap();
    assert_eq!(value, 5);
}

#[test]
fn wake_from_another_thread_unblocks_runtime() {
    let runtime = Runtime::new().unwrap();
    let signal = Arc::new(Signal::default());
    let trigger = Arc::clone(&signal);
    let thread_handle = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        trigger.fire();
    });
    let value = runtime
        .block_on(std::future::poll_fn(|context| {
            if signal.poll_ready(context) {
                Poll::Ready(7u32)
            } else {
                Poll::Pending
            }
        }))
        .unwrap();
    thread_handle.join().unwrap();
    assert_eq!(value, 7);
}

#[test]
fn runtime_drop_with_pending_accept() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let task = runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
    let signal = Arc::new(Signal::default());
    let trigger = Arc::clone(&signal);
    let client = thread::spawn(move || {
        let stream = StdStream::connect(address).unwrap();
        trigger.fire();
        thread::sleep(Duration::from_millis(50));
        drop(stream);
    });
    runtime
        .block_on(std::future::poll_fn(|context| {
            if signal.poll_ready(context) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }))
        .unwrap();
    drop(task);
    drop(runtime);
    client.join().unwrap();
}

#[test]
fn listener_drop_after_runtime_is_safe() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    drop(runtime);
    drop(listener);
    let rebound = TcpListener::bind(address).unwrap();
    assert_eq!(rebound.local_addr(), address);
}

#[test]
fn join_handle_reports_cancelled_task() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let task = runtime.spawn(async move {
        std::future::pending::<()>().await;
        drop(listener);
    });
    drop(task);
    let result = runtime.block_on(async {
        let handle = silent_io::spawn(async { 1u32 });
        handle.await
    });
    assert_eq!(result.unwrap().unwrap(), 1);
}

#[test]
fn reuseport_listeners_share_port_and_accept_connections() {
    const LISTENERS: usize = 4;
    const CONNECTIONS: usize = 256;

    let first = TcpListener::bind_reuseport(loopback(0)).unwrap();
    let address = first.local_addr();
    let mut listeners = vec![first];
    for _ in 1..LISTENERS {
        let listener = TcpListener::bind_reuseport(address).unwrap();
        assert_eq!(listener.local_addr(), address);
        listeners.push(listener);
    }

    let stop = Arc::new(AtomicBool::new(false));
    let counts = Arc::new(Mutex::new(vec![0usize; LISTENERS]));
    let mut workers = Vec::with_capacity(LISTENERS);
    for (index, listener) in listeners.into_iter().enumerate() {
        let stop = Arc::clone(&stop);
        let counts = Arc::clone(&counts);
        workers.push(thread::spawn(move || {
            let runtime = Runtime::new().unwrap();
            runtime
                .block_on(async move {
                    while !stop.load(Ordering::SeqCst) {
                        let accepted =
                            silent_io::timeout(Duration::from_millis(50), listener.accept()).await;
                        match accepted {
                            Ok(Ok((stream, _))) => {
                                if let Some(count) = counts.lock().unwrap().get_mut(index) {
                                    *count += 1;
                                }
                                let mut request = [0u8; 64];
                                loop {
                                    match stream.read(&mut request).await {
                                        Ok(0) | Err(_) => break,
                                        Ok(_) => {}
                                    }
                                }
                                let payload = format!("{index}");
                                stream.write_all(payload.as_bytes()).await.unwrap();
                                stream.shutdown(Shutdown::Write).await.unwrap();
                            }
                            Ok(Err(_)) => break,
                            Err(_) => {}
                        }
                    }
                })
                .unwrap();
        }));
    }

    let mut seen = HashSet::new();
    for _ in 0..CONNECTIONS {
        let response = client(address, b"ping");
        let index: usize = std::str::from_utf8(&response).unwrap().parse().unwrap();
        assert!(index < LISTENERS);
        seen.insert(index);
    }

    stop.store(true, Ordering::SeqCst);
    for worker in workers {
        worker.join().unwrap();
    }

    assert_eq!(
        seen.len(),
        LISTENERS,
        "соединения распределились не по всем listener'ам: {seen:?}"
    );
    let total: usize = counts.lock().unwrap().iter().sum();
    assert_eq!(total, CONNECTIONS);
}
