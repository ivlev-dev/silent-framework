use std::future::Future;
use std::net::{SocketAddr, UdpSocket as StdUdpSocket};
use std::task::{Context, Waker};
use std::time::Duration;

use silent_io::{Error, Runtime, UdpSocket};

fn loopback() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

async fn echo(socket: UdpSocket, datagrams: usize) {
    let mut buffer = vec![0u8; 2048];
    for _ in 0..datagrams {
        let (length, peer) = socket.recv_from(&mut buffer).await.unwrap();
        let written = socket.send_to(&buffer[..length], peer).await.unwrap();
        assert_eq!(written, length);
    }
}

fn client_socket() -> UdpSocket {
    UdpSocket::bind(loopback()).unwrap()
}

#[test]
fn udp_echo_single_datagram() {
    let runtime = Runtime::new().unwrap();
    let server = UdpSocket::bind(loopback()).unwrap();
    let server_address = server.local_addr();
    assert_eq!(server_address.ip().to_string(), "127.0.0.1");
    let client = client_socket();
    let task = runtime.spawn(echo(server, 1));
    runtime
        .block_on(async move {
            let sent = client.send_to(b"hello udp", server_address).await?;
            assert_eq!(sent, 9);
            let mut buffer = [0u8; 64];
            let (length, peer) = client.recv_from(&mut buffer).await?;
            assert_eq!(&buffer[..length], b"hello udp");
            assert_eq!(peer, server_address);
            task.await.unwrap();
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn udp_echo_varied_payloads() {
    const DATAGRAMS: usize = 5;
    let runtime = Runtime::new().unwrap();
    let server = UdpSocket::bind(loopback()).unwrap();
    let server_address = server.local_addr();
    let client = client_socket();
    let task = runtime.spawn(echo(server, DATAGRAMS));
    let payloads: Vec<Vec<u8>> = vec![
        b"a".to_vec(),
        Vec::new(),
        vec![0x5a; 1400],
        b"third".to_vec(),
        vec![0x00, 0xff, 0x10, 0x7f],
    ];
    runtime
        .block_on(async move {
            let mut buffer = [0u8; 2048];
            for payload in payloads {
                let sent = client.send_to(&payload, server_address).await?;
                assert_eq!(sent, payload.len());
                let (length, peer) = client.recv_from(&mut buffer).await?;
                assert_eq!(peer, server_address);
                assert_eq!(length, payload.len());
                assert_eq!(&buffer[..length], payload.as_slice());
            }
            task.await.unwrap();
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn udp_preserves_datagram_boundaries() {
    const DATAGRAMS: usize = 3;
    let runtime = Runtime::new().unwrap();
    let server = UdpSocket::bind(loopback()).unwrap();
    let server_address = server.local_addr();
    let client = client_socket();
    let task = runtime.spawn(async move {
        let mut buffer = [0u8; 64];
        let mut sizes = Vec::new();
        for _ in 0..DATAGRAMS {
            let (length, _) = server.recv_from(&mut buffer).await.unwrap();
            sizes.push(length);
        }
        sizes
    });
    runtime
        .block_on(async move {
            for payload in [b"one".as_slice(), b"two-two".as_slice(), b"".as_slice()] {
                client.send_to(payload, server_address).await?;
            }
            let sizes = task.await.unwrap();
            assert_eq!(sizes, vec![3, 7, 0]);
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn udp_recv_truncates_to_buffer_length() {
    let runtime = Runtime::new().unwrap();
    let server = UdpSocket::bind(loopback()).unwrap();
    let server_address = server.local_addr();
    let client = client_socket();
    let task = runtime.spawn(async move {
        let mut buffer = [0u8; 4];
        let (length, _) = server.recv_from(&mut buffer).await.unwrap();
        assert_eq!(length, 4);
        assert_eq!(&buffer, b"abcd");
    });
    runtime
        .block_on(async move {
            let payload: Vec<u8> = (0..32).map(|value| b'a' + (value % 26) as u8).collect();
            client.send_to(&payload, server_address).await?;
            task.await.unwrap();
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn udp_receives_from_std_socket() {
    let runtime = Runtime::new().unwrap();
    let socket = UdpSocket::bind(loopback()).unwrap();
    let address = socket.local_addr();
    let std_socket = StdUdpSocket::bind(loopback()).unwrap();
    let std_address = std_socket.local_addr().unwrap();
    std_socket.send_to(b"std", address).unwrap();
    let peer = runtime
        .block_on(async move {
            let mut buffer = [0u8; 8];
            let (length, peer) = socket.recv_from(&mut buffer).await?;
            assert_eq!(&buffer[..length], b"std");
            Ok::<SocketAddr, Error>(peer)
        })
        .unwrap()
        .unwrap();
    assert_eq!(peer, std_address);
}

#[test]
fn dropped_recv_future_cancels_operation() {
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(async {
            let receiver = UdpSocket::bind(loopback())?;
            let sender = UdpSocket::bind(loopback())?;
            let mut buffer = [0u8; 32];
            {
                let mut pending = Box::pin(receiver.recv_from(&mut buffer));
                let waker = Waker::noop();
                let mut context = Context::from_waker(waker);
                assert!(pending.as_mut().poll(&mut context).is_pending());
                drop(pending);
            }
            sender.send_to(b"after-drop", receiver.local_addr()).await?;
            let (length, peer) = receiver.recv_from(&mut buffer).await?;
            assert_eq!(&buffer[..length], b"after-drop");
            assert_eq!(peer, sender.local_addr());
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn udp_stress_many_datagrams() {
    const DATAGRAMS: usize = 128;
    let runtime = Runtime::new().unwrap();
    let server = UdpSocket::bind(loopback()).unwrap();
    let server_address = server.local_addr();
    let client = client_socket();
    let task = runtime.spawn(echo(server, DATAGRAMS));
    runtime
        .block_on(async move {
            let mut state = 0x1234_5678u32;
            let mut buffer = [0u8; 2048];
            for index in 0..DATAGRAMS {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let size = 1 + state as usize % 1200;
                let payload: Vec<u8> = (0..size)
                    .map(|offset| ((index * 31 + offset) & 0xff) as u8)
                    .collect();
                let sent = client.send_to(&payload, server_address).await?;
                assert_eq!(sent, payload.len());
                let (length, peer) = client.recv_from(&mut buffer).await?;
                assert_eq!(peer, server_address);
                assert_eq!(length, payload.len());
                assert_eq!(&buffer[..length], payload.as_slice());
            }
            task.await.unwrap();
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn udp_bind_reports_address_in_use() {
    let holder = StdUdpSocket::bind(loopback()).unwrap();
    let address = holder.local_addr().unwrap();
    let error = UdpSocket::bind(address).unwrap_err();
    match error {
        Error::Io(inner) => assert_eq!(inner.kind(), std::io::ErrorKind::AddrInUse),
        other => panic!("неожиданная ошибка: {other:?}"),
    }
}

#[test]
fn udp_send_to_invalid_target_reports_error() {
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(async {
            let socket = UdpSocket::bind(loopback())?;
            let target = SocketAddr::from(([127, 0, 0, 1], 0));
            let error = socket.send_to(b"nobody", target).await.unwrap_err();
            assert!(matches!(error, Error::Io(_)));
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn udp_timeout_does_not_consume_pending_datagram() {
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(async {
            use silent_io::timeout;
            let receiver = UdpSocket::bind(loopback())?;
            let sender = UdpSocket::bind(loopback())?;
            let mut buffer = [0u8; 32];
            let result = timeout(Duration::from_millis(20), receiver.recv_from(&mut buffer)).await;
            assert!(matches!(result, Err(Error::TimedOut)));
            sender.send_to(b"late", receiver.local_addr()).await?;
            let (length, _) = receiver.recv_from(&mut buffer).await?;
            assert_eq!(&buffer[..length], b"late");
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}
