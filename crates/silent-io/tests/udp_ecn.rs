use std::future::Future;
use std::net::{Ipv6Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::task::{Context, Waker};

use silent_io::{EcnCodepoint, Error, Runtime, UdpSocket};

fn loopback() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

fn loopback_v6() -> SocketAddr {
    SocketAddr::from((Ipv6Addr::LOCALHOST, 0))
}

fn assert_ecn(actual: Option<EcnCodepoint>, expected: EcnCodepoint) {
    match expected {
        EcnCodepoint::NotEct => {
            assert!(
                matches!(actual, None | Some(EcnCodepoint::NotEct)),
                "ожидался NotEct или отсутствие cmsg, получено {actual:?}"
            );
        }
        _ => assert_eq!(
            actual,
            Some(expected),
            "ожидался {expected:?}, получено {actual:?}"
        ),
    }
}

fn roundtrip(address: SocketAddr) {
    let runtime = Runtime::new().expect("runtime");
    let receiver = UdpSocket::bind(address).expect("приёмный сокет");
    let sender = UdpSocket::bind(address).expect("передающий сокет");
    let target = receiver.local_addr();
    let source = sender.local_addr();
    runtime
        .block_on(async move {
            let cases: [(EcnCodepoint, &[u8]); 4] = [
                (EcnCodepoint::NotEct, b"not-ect"),
                (EcnCodepoint::Ect1, b"ect-1"),
                (EcnCodepoint::Ect0, b"ect-0"),
                (EcnCodepoint::Ce, b"ce"),
            ];
            let mut buffer = [0u8; 64];
            for (codepoint, payload) in cases {
                let sent = sender.send_to_ecn(payload, target, codepoint).await?;
                assert_eq!(sent, payload.len());
                let (length, peer, ecn) = receiver.recv_from_ecn(&mut buffer).await?;
                assert_eq!(peer, source);
                assert_eq!(&buffer[..length], payload);
                assert_ecn(ecn, codepoint);
            }
            Ok::<(), Error>(())
        })
        .expect("block_on")
        .expect("roundtrip");
}

#[test]
fn ecn_roundtrip_over_loopback() {
    roundtrip(loopback());
}

#[test]
fn ecn_roundtrip_over_loopback_ipv6() {
    roundtrip(loopback_v6());
}

#[test]
fn legacy_methods_still_work_with_ecn_support() {
    let runtime = Runtime::new().expect("runtime");
    let receiver = UdpSocket::bind(loopback()).expect("приёмный сокет");
    let sender = UdpSocket::bind(loopback()).expect("передающий сокет");
    let target = receiver.local_addr();
    runtime
        .block_on(async move {
            let mut buffer = [0u8; 64];
            sender.send_to(b"legacy", target).await?;
            let (length, peer, ecn) = receiver.recv_from_ecn(&mut buffer).await?;
            assert_eq!(&buffer[..length], b"legacy");
            assert_eq!(peer, sender.local_addr());
            assert_ecn(ecn, EcnCodepoint::NotEct);

            sender
                .send_to_ecn(b"legacy-recv", target, EcnCodepoint::Ect1)
                .await?;
            let (length, peer) = receiver.recv_from(&mut buffer).await?;
            assert_eq!(&buffer[..length], b"legacy-recv");
            assert_eq!(peer, sender.local_addr());
            Ok::<(), Error>(())
        })
        .expect("block_on")
        .expect("legacy");
}

#[test]
fn std_sender_is_reported_as_not_ect() {
    let runtime = Runtime::new().expect("runtime");
    let receiver = UdpSocket::bind(loopback()).expect("приёмный сокет");
    let sender = StdUdpSocket::bind(loopback()).expect("std сокет");
    sender
        .send_to(b"std", receiver.local_addr())
        .expect("отправка std");
    runtime
        .block_on(async move {
            let mut buffer = [0u8; 16];
            let (length, _, ecn) = receiver.recv_from_ecn(&mut buffer).await?;
            assert_eq!(&buffer[..length], b"std");
            assert_ecn(ecn, EcnCodepoint::NotEct);
            Ok::<(), Error>(())
        })
        .expect("block_on")
        .expect("std");
}

#[test]
fn empty_and_large_datagrams_preserve_ecn() {
    let runtime = Runtime::new().expect("runtime");
    let receiver = UdpSocket::bind(loopback()).expect("приёмный сокет");
    let sender = UdpSocket::bind(loopback()).expect("передающий сокет");
    let target = receiver.local_addr();
    runtime
        .block_on(async move {
            let mut buffer = vec![0u8; 65_536];
            let sent = sender.send_to_ecn(&[], target, EcnCodepoint::Ce).await?;
            assert_eq!(sent, 0);
            let (length, _, ecn) = receiver.recv_from_ecn(&mut buffer).await?;
            assert_eq!(length, 0);
            assert_ecn(ecn, EcnCodepoint::Ce);

            let payload: Vec<u8> = (0..60_000).map(|offset| (offset % 251) as u8).collect();
            let sent = sender
                .send_to_ecn(&payload, target, EcnCodepoint::Ect0)
                .await?;
            assert_eq!(sent, payload.len());
            let (length, _, ecn) = receiver.recv_from_ecn(&mut buffer).await?;
            assert_eq!(length, payload.len());
            assert_eq!(&buffer[..length], payload.as_slice());
            assert_ecn(ecn, EcnCodepoint::Ect0);
            Ok::<(), Error>(())
        })
        .expect("block_on")
        .expect("datagrams");
}

#[test]
fn truncated_receive_keeps_ecn() {
    let runtime = Runtime::new().expect("runtime");
    let receiver = UdpSocket::bind(loopback()).expect("приёмный сокет");
    let sender = UdpSocket::bind(loopback()).expect("передающий сокет");
    let target = receiver.local_addr();
    runtime
        .block_on(async move {
            let payload = [0xabu8; 32];
            sender
                .send_to_ecn(&payload, target, EcnCodepoint::Ect1)
                .await?;
            let mut buffer = [0u8; 4];
            let (length, _, ecn) = receiver.recv_from_ecn(&mut buffer).await?;
            assert_eq!(length, 4);
            assert_eq!(&buffer, &payload[..4]);
            assert_ecn(ecn, EcnCodepoint::Ect1);
            Ok::<(), Error>(())
        })
        .expect("block_on")
        .expect("truncated");
}

#[test]
fn dropped_ecn_recv_future_cancels_operation() {
    let runtime = Runtime::new().expect("runtime");
    runtime
        .block_on(async {
            let receiver = UdpSocket::bind(loopback())?;
            let sender = UdpSocket::bind(loopback())?;
            let mut buffer = [0u8; 32];
            {
                let mut pending = Box::pin(receiver.recv_from_ecn(&mut buffer));
                let waker = Waker::noop();
                let mut context = Context::from_waker(waker);
                assert!(pending.as_mut().poll(&mut context).is_pending());
                drop(pending);
            }
            sender
                .send_to_ecn(b"after-drop", receiver.local_addr(), EcnCodepoint::Ect0)
                .await?;
            let (length, peer, ecn) = receiver.recv_from_ecn(&mut buffer).await?;
            assert_eq!(&buffer[..length], b"after-drop");
            assert_eq!(peer, sender.local_addr());
            assert_ecn(ecn, EcnCodepoint::Ect0);
            Ok::<(), Error>(())
        })
        .expect("block_on")
        .expect("cancelled");
}
