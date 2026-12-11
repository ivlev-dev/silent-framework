use std::net::SocketAddr;

use silent_io::{Runtime, TcpListener, TcpStream};

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

#[test]
fn connect_to_local_listener() {
    let runtime = Runtime::new().unwrap();
    let listener = TcpListener::bind(loopback(0)).unwrap();
    let address = listener.local_addr();
    let server = runtime.spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        assert_eq!(peer.ip(), address.ip());
        let mut buffer = [0u8; 4];
        let mut filled = 0usize;
        while filled < buffer.len() {
            let read = stream.read(&mut buffer[filled..]).await.unwrap();
            if read == 0 {
                break;
            }
            filled += read;
        }
        stream.write_all(&buffer[..filled]).await.unwrap();
    });

    let received = runtime
        .block_on(async move {
            let stream = TcpStream::connect(address).await?;
            assert_eq!(stream.peer_addr()?, address);
            stream.write_all(b"ping").await?;
            let mut buffer = [0u8; 4];
            let mut filled = 0usize;
            while filled < buffer.len() {
                let read = stream.read(&mut buffer[filled..]).await?;
                if read == 0 {
                    break;
                }
                filled += read;
            }
            Ok::<_, silent_io::Error>(buffer)
        })
        .unwrap()
        .unwrap();
    runtime.block_on(server).unwrap().unwrap();
    assert_eq!(&received[..], b"ping");
}

#[test]
fn connect_reports_closed_port() {
    let runtime = Runtime::new().unwrap();
    let holder = std::net::TcpListener::bind(loopback(0)).unwrap();
    let address = holder.local_addr().unwrap();
    drop(holder);

    let result = runtime
        .block_on(async move { TcpStream::connect(address).await })
        .unwrap();
    match result {
        Err(silent_io::Error::Io(error)) => {
            assert!(matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::AddrNotAvailable
            ));
        }
        other => panic!("ожидалась ошибка соединения, получено {other:?}"),
    }
}
