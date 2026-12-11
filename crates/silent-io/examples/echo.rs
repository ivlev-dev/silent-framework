use std::net::SocketAddr;

use silent_io::{Runtime, Shutdown, TcpListener, TcpStream};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address: SocketAddr = match std::env::args().nth(1) {
        Some(value) => value.parse()?,
        None => "127.0.0.1:8080".parse()?,
    };

    let runtime = Runtime::new()?;
    let listener = TcpListener::bind(address)?;
    println!("echo-сервер слушает {}", listener.local_addr());

    runtime.block_on(async move {
        loop {
            let (stream, peer) = listener.accept().await?;
            println!("подключение {peer}");
            silent_io::spawn(async move {
                if let Err(error) = echo(stream).await {
                    eprintln!("соединение {peer} завершилось ошибкой: {error}");
                }
            });
        }
        #[allow(unreachable_code)]
        Ok::<(), silent_io::Error>(())
    })??;

    Ok(())
}

async fn echo(stream: TcpStream) -> Result<(), silent_io::Error> {
    let mut buffer = vec![0u8; 8192];
    loop {
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        stream.write_all(&buffer[..read]).await?;
    }
    stream.shutdown(Shutdown::Both).await?;
    Ok(())
}
