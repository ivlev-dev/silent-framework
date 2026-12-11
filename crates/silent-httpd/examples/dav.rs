use std::net::SocketAddr;

use silent_httpd::{DavHttpService, HttpServer};
use silent_io::Runtime;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address: SocketAddr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8080".to_string())
        .parse()?;
    let runtime = Runtime::new()?;
    let server = HttpServer::bind(address)?;
    println!("DAV-сервер слушает http://{}", server.local_addr());
    runtime.block_on(async move { server.serve(DavHttpService::memory()).await })??;
    Ok(())
}
