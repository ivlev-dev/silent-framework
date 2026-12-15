use std::future::Future;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream as StdStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use bytes::BytesMut;
use silent_io::{Runtime, Shutdown, TcpListener, TcpStream};

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn connect(address: SocketAddr) -> StdStream {
    let stream = StdStream::connect(address).expect("подключение к тестовому серверу");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(30)))
        .expect("write timeout");
    stream.set_nodelay(true).expect("nodelay");
    stream
}

async fn echo(mut buffer: Vec<u8>, stream: TcpStream) {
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
fn read_one_byte_at_a_time_preserves_order() {
    let payload: Vec<u8> = (0..64 * 1024).map(|index| (index % 251) as u8).collect();
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server_payload = payload.clone();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut byte = [0u8; 1];
        let mut received = Vec::with_capacity(server_payload.len());
        loop {
            let read = stream.read(&mut byte).await.expect("read");
            if read == 0 {
                break;
            }
            received.push(byte[0]);
        }
        assert_eq!(received, server_payload);
        stream.write_all(b"done").await.expect("write");
        stream.shutdown(Shutdown::Both).await.expect("shutdown");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = connect(address);
        stream.write_all(&payload).expect("send payload");
        stream
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown");
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).expect("read answer");
        answer
    });
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    assert_eq!(client_thread.join().expect("client"), b"done");
}

#[test]
fn echo_ten_thousand_short_requests() {
    const REQUESTS: usize = 10_000;
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        echo(vec![0u8; 8192], stream).await;
    });
    let client_thread = thread::spawn(move || {
        let mut stream = connect(address);
        let mut reply = [0u8; 16];
        for index in 0..REQUESTS {
            let message = format!("req-{index}");
            stream.write_all(message.as_bytes()).expect("request");
            stream
                .read_exact(&mut reply[..message.len()])
                .expect("response");
            assert_eq!(&reply[..message.len()], message.as_bytes());
        }
        stream.shutdown(std::net::Shutdown::Both).expect("shutdown");
    });
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    client_thread.join().expect("client");
}

#[test]
fn many_connections_share_the_buffer_pool() {
    const CONNECTIONS: usize = 32;
    const REQUESTS: usize = 200;
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let mut tasks = Vec::with_capacity(CONNECTIONS);
        for _ in 0..CONNECTIONS {
            let (stream, _) = listener.accept().await.expect("accept");
            tasks.push(silent_io::spawn(echo(vec![0u8; 4096], stream)));
        }
        for task in tasks {
            task.await.expect("join");
        }
    });
    let clients: Vec<_> = (0..CONNECTIONS)
        .map(|connection| {
            thread::spawn(move || {
                let mut stream = connect(address);
                let mut reply = [0u8; 32];
                for index in 0..REQUESTS {
                    let message = format!("c{connection}-r{index}-{}", "x".repeat(index % 9));
                    stream.write_all(message.as_bytes()).expect("request");
                    stream
                        .read_exact(&mut reply[..message.len()])
                        .expect("response");
                    assert_eq!(&reply[..message.len()], message.as_bytes());
                }
                stream.shutdown(std::net::Shutdown::Both).expect("shutdown");
            })
        })
        .collect();
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    for client in clients {
        client.join().expect("client");
    }
}

#[test]
fn read_buf_collects_all_bytes() {
    const SIZE: usize = 512 * 1024;
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut collected = BytesMut::with_capacity(SIZE);
        while collected.len() < SIZE {
            let read = stream.read_buf(&mut collected).await.expect("read_buf");
            if read == 0 {
                break;
            }
        }
        assert_eq!(collected.len(), SIZE);
        assert!(collected.iter().all(|byte| *byte == 0x5a));
        stream.write_all(b"ok").await.expect("write");
        stream.shutdown(Shutdown::Both).await.expect("shutdown");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = connect(address);
        stream.write_all(&vec![0x5au8; SIZE]).expect("send");
        stream
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown");
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).expect("read answer");
        answer
    });
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    assert_eq!(client_thread.join().expect("client"), b"ok");
}

#[test]
fn short_writes_and_vectored_writes_preserve_order() {
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        stream
            .write_all_vectored(&[b"alpha", b"", b"-beta"])
            .await
            .expect("vectored write");
        stream.write_all(b"-gamma").await.expect("write");
        stream
            .write_all(b"-delta-epsilon-zeta-eta-theta")
            .await
            .expect("write");
        stream.shutdown(Shutdown::Write).await.expect("shutdown");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = connect(address);
        let mut received = Vec::new();
        stream.read_to_end(&mut received).expect("read");
        received
    });
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    assert_eq!(
        client_thread.join().expect("client"),
        b"alpha-beta-gamma-delta-epsilon-zeta-eta-theta"
    );
}

#[test]
fn write_all_zero_copy_sends_large_response() {
    const SIZE: usize = 1 << 20;
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut trigger = [0u8; 1];
        stream.read(&mut trigger).await.expect("trigger");
        let payload = vec![0x3cu8; SIZE];
        stream
            .write_all_zero_copy(&payload)
            .await
            .expect("zero copy write");
        stream.shutdown(Shutdown::Write).await.expect("shutdown");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = connect(address);
        stream.write_all(b"go").expect("trigger");
        let mut received = Vec::with_capacity(SIZE);
        stream.read_to_end(&mut received).expect("read response");
        received
    });
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    let received = client_thread.join().expect("client");
    assert_eq!(received.len(), SIZE);
    assert!(received.iter().all(|byte| *byte == 0x3c));
}

#[test]
fn write_all_registered_sends_large_response() {
    const SIZE: usize = 1 << 20;
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let payload: Vec<u8> = (0..SIZE).map(|index| (index % 253) as u8).collect();
        stream
            .write_all_registered(&payload)
            .await
            .expect("registered write");
        stream.shutdown(Shutdown::Write).await.expect("shutdown");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = connect(address);
        let mut received = Vec::with_capacity(SIZE);
        stream.read_to_end(&mut received).expect("read response");
        received
    });
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    let received = client_thread.join().expect("client");
    assert_eq!(received.len(), SIZE);
    assert!(received
        .iter()
        .enumerate()
        .all(|(index, byte)| *byte == (index % 253) as u8));
}

#[test]
fn cancelled_reads_do_not_block_following_reads() {
    const ROUNDS: usize = 500;
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut buffer = [0u8; 64];
        let mut seen = 0usize;
        while seen < ROUNDS {
            {
                let mut pending = Box::pin(stream.read(&mut buffer));
                let waker = std::task::Waker::noop();
                let mut context = std::task::Context::from_waker(waker);
                let _ = pending.as_mut().poll(&mut context);
            }
            let read = stream.read(&mut buffer).await.expect("read after cancel");
            if read == 0 {
                continue;
            }
            seen += read;
        }
        stream.shutdown(Shutdown::Both).await.expect("shutdown");
    });
    let client_thread = thread::spawn(move || {
        let mut stream = connect(address);
        for _ in 0..ROUNDS {
            stream.write_all(b"x").expect("write");
            thread::sleep(Duration::from_micros(50));
        }
        stream.shutdown(std::net::Shutdown::Both).expect("shutdown");
    });
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    client_thread.join().expect("client");
}

#[test]
fn concurrent_reads_are_rejected() {
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut first = [0u8; 8];
        let mut second = [0u8; 8];
        let mut first = Box::pin(stream.read(&mut first));
        let mut second = Box::pin(stream.read(&mut second));
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        assert!(first.as_mut().poll(&mut context).is_pending());
        match second.as_mut().poll(&mut context) {
            std::task::Poll::Ready(Err(silent_io::Error::InvalidInput(_))) => {}
            other => panic!("ожидалась ошибка параллельного чтения: {other:?}"),
        }
    });
    let client_thread = thread::spawn(move || {
        let mut stream = connect(address);
        stream.write_all(b"ping").expect("write");
        thread::sleep(Duration::from_millis(50));
        stream.shutdown(std::net::Shutdown::Both).expect("shutdown");
    });
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    client_thread.join().expect("client");
}

#[test]
fn stress_many_connections_one_mebibyte_each() {
    const CONNECTIONS: usize = 8;
    const SIZE: usize = 1 << 20;
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();
    let served = Arc::new(AtomicUsize::new(0));
    let server_served = Arc::clone(&served);
    let server = runtime.spawn(async move {
        let served = server_served;
        let mut tasks = Vec::with_capacity(CONNECTIONS);
        for _ in 0..CONNECTIONS {
            let (stream, _) = listener.accept().await.expect("accept");
            let served = Arc::clone(&served);
            tasks.push(silent_io::spawn(async move {
                let mut buffer = vec![0u8; 64 * 1024];
                let mut total = 0usize;
                loop {
                    let read = stream.read(&mut buffer).await.expect("read");
                    if read == 0 {
                        break;
                    }
                    total += read;
                    stream.write_all(&buffer[..read]).await.expect("echo");
                }
                stream.shutdown(Shutdown::Both).await.expect("shutdown");
                assert_eq!(total, SIZE);
                served.fetch_add(1, Ordering::Relaxed);
            }));
        }
        for task in tasks {
            task.await.expect("join");
        }
    });
    let clients: Vec<_> = (0..CONNECTIONS)
        .map(|_| {
            thread::spawn(move || {
                let mut stream = connect(address);
                let payload: Vec<u8> = (0..SIZE).map(|index| (index % 241) as u8).collect();
                let mut writer = stream.try_clone().expect("clone");
                let expected = payload.clone();
                let writing = thread::spawn(move || {
                    writer.write_all(&payload).expect("send");
                    writer
                        .shutdown(std::net::Shutdown::Write)
                        .expect("shutdown write");
                });
                let mut received = Vec::with_capacity(SIZE);
                stream.read_to_end(&mut received).expect("read echo");
                writing.join().expect("writer");
                assert_eq!(received.len(), expected.len());
                assert_eq!(received, expected);
            })
        })
        .collect();
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    for client in clients {
        client.join().expect("client");
    }
    assert_eq!(served.load(Ordering::Relaxed), CONNECTIONS);
}

#[test]
fn pool_contention_between_slow_and_fast_readers_makes_progress() {
    const HOLDERS: usize = 40;
    const PAYLOAD: usize = 128 * 1024;
    let runtime = Runtime::new().expect("runtime");
    let listener = TcpListener::bind(loopback(0)).expect("listener");
    let address = listener.local_addr();

    let server = runtime.spawn(async move {
        let mut tasks = Vec::with_capacity(HOLDERS + 1);
        for index in 0..=HOLDERS {
            let (stream, _) = listener.accept().await.expect("accept");
            tasks.push(silent_io::spawn(async move {
                let mut buffer = [0u8; 4096];
                if index < HOLDERS {
                    let mut slow = [0u8; 1];
                    let read = stream.read(&mut slow).await.expect("slow byte");
                    assert_eq!(read, 1);
                    silent_io::sleep(Duration::from_millis(100))
                        .await
                        .expect("sleep");
                }
                let mut total = 0usize;
                loop {
                    let read = stream.read(&mut buffer).await.expect("drain");
                    if read == 0 {
                        break;
                    }
                    total += read;
                }
                total
            }));
        }
        let mut totals = Vec::with_capacity(HOLDERS + 1);
        for task in tasks {
            totals.push(task.await.expect("join"));
        }
        assert!(totals.iter().all(|total| *total > 0));
    });

    let clients: Vec<_> = (0..=HOLDERS)
        .map(|_| {
            thread::spawn(move || {
                let mut stream = connect(address);
                stream.write_all(&vec![0x5au8; PAYLOAD]).expect("send");
                stream
                    .shutdown(std::net::Shutdown::Write)
                    .expect("shutdown write");
                let mut received = Vec::new();
                stream.read_to_end(&mut received).expect("read response");
            })
        })
        .collect();
    runtime
        .block_on(server)
        .expect("block_on")
        .expect("server task");
    for client in clients {
        client.join().expect("client");
    }
}
