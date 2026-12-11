use std::error::Error;
use std::future::poll_fn;
use std::io;
use std::pin::Pin;

use futures_io::{AsyncRead, AsyncWrite};
use glommio::net::{TcpListener, TcpStream};
use glommio::{LocalExecutorBuilder, Placement};
use silent_bench::config::Endpoint;
use silent_bench::http::{header_end, MAX_HEADER_SIZE, RESPONSE};

async fn read_chunk(stream: &mut TcpStream, buf: &mut [u8]) -> io::Result<usize> {
    poll_fn(|context| Pin::new(&mut *stream).poll_read(context, buf)).await
}

async fn write_all(stream: &mut TcpStream, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let written = poll_fn(|context| Pin::new(&mut *stream).poll_write(context, data)).await?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "failed to write response",
            ));
        }
        data = &data[written..];
    }
    poll_fn(|context| Pin::new(&mut *stream).poll_flush(context)).await
}

async fn serve(mut stream: TcpStream) -> io::Result<()> {
    let mut chunk = vec![0u8; 4096];
    let mut pending = Vec::with_capacity(8192);
    loop {
        let read = read_chunk(&mut stream, &mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&chunk[..read]);
        let mut consumed = 0;
        while let Some(end) = header_end(&pending[consumed..]) {
            consumed += end;
            write_all(&mut stream, RESPONSE).await?;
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

async fn serve_endpoint(endpoint: Endpoint) -> Result<(), String> {
    let listener = TcpListener::bind(endpoint.socket_addr()).map_err(|error| error.to_string())?;
    let local = listener.local_addr().map_err(|error| error.to_string())?;
    println!("listening on {local}");
    loop {
        match listener.accept().await {
            Ok(stream) => {
                glommio::spawn_local(async move {
                    if let Err(error) = serve(stream).await {
                        eprintln!("connection error: {error}");
                    }
                })
                .detach();
            }
            Err(error) => eprintln!("accept error: {error}"),
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let endpoint = Endpoint::from_env(0)?;
    let handle = LocalExecutorBuilder::new(Placement::Unbound)
        .name("silent-bench-glommio")
        .spawn(move || serve_endpoint(endpoint))?;
    handle.join()??;
    Ok(())
}
