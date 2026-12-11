use std::error::Error;
use std::io;

use monoio::io::{AsyncReadRent, AsyncWriteRentExt};
use monoio::net::{TcpListener, TcpStream};
use silent_bench::config::Endpoint;
use silent_bench::http::{header_end, MAX_HEADER_SIZE, RESPONSE};

async fn serve(mut stream: TcpStream) -> io::Result<()> {
    let mut chunk = vec![0u8; 4096];
    let mut pending = Vec::with_capacity(8192);
    loop {
        let (result, returned) = stream.read(chunk).await;
        chunk = returned;
        let read = result?;
        if read == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&chunk[..read]);
        let mut consumed = 0;
        while let Some(end) = header_end(&pending[consumed..]) {
            consumed += end;
            let (write_result, _) = stream.write_all(RESPONSE).await;
            write_result?;
        }
        if consumed > 0 {
            pending.drain(..consumed);
        }
        if pending.len() > MAX_HEADER_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request header too large",
            ));
        }
    }
}

#[monoio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let endpoint = Endpoint::from_env(0)?;
    let listener = TcpListener::bind(endpoint.socket_addr())?;
    let local = listener.local_addr()?;
    println!("listening on {local}");
    loop {
        match listener.accept().await {
            Ok((stream, _peer)) => {
                monoio::spawn(async move {
                    if let Err(error) = serve(stream).await {
                        eprintln!("connection error: {error}");
                    }
                });
            }
            Err(error) => eprintln!("accept error: {error}"),
        }
    }
}
