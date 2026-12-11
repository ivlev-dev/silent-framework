use std::error::Error;

use bytes::Bytes;
use silent_bench::config::Endpoint;
use silent_http::StatusCode;
use silent_httpd::{HttpServer, Request, Response, Service};
use silent_io::Runtime;

struct Hello;

impl Service for Hello {
    async fn call(&self, _request: Request) -> Response {
        let mut response = Response::new(StatusCode::OK, Bytes::from_static(b"hello"));
        let _ = response.headers.append_str("content-type", "text/plain");
        response
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let endpoint = Endpoint::from_env(0)?;
    let runtime = Runtime::new()?;
    let server = HttpServer::bind(endpoint.socket_addr())?;
    println!("listening on {}", server.local_addr());
    runtime.block_on(async move { server.serve(Hello).await })??;
    Ok(())
}
