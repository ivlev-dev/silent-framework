use std::error::Error;

use bytes::Bytes;
use silent_bench::config::ServerConfig;
use silent_http::StatusCode;
use silent_httpd::{HttpServer, Request, Response, Service};
use silent_io::Runtime;

#[derive(Clone, Copy)]
struct Hello;

impl Service for Hello {
    async fn call(&self, _request: Request) -> Response {
        let mut response = Response::new(StatusCode::OK, Bytes::from_static(b"hello"));
        let _ = response.headers.append_static("content-type", "text/plain");
        response
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let config = ServerConfig::from_env(0)?;
    let runtime = Runtime::new()?;
    let address = config.endpoint.socket_addr();
    let server = if config.workers > 1 {
        HttpServer::bind_reuseport(address)?
    } else {
        HttpServer::bind(address)?
    };
    println!("listening on {}", server.local_addr());
    println!("workers={}", config.workers);
    runtime.block_on(server.serve_workers(Hello, config.workers))??;
    Ok(())
}
