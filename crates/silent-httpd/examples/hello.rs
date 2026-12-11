use std::net::SocketAddr;

use silent_httpd::{HttpServer, Request, Response, Service};
use silent_io::Runtime;
use silent_tls::TlsAcceptor;

struct Hello;

impl Service for Hello {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/" | b"/hello" => Response::text("hello"),
            b"/json" => Response::new(
                silent_http::StatusCode::OK,
                bytes::Bytes::from_static(b"{\"ok\":true}"),
            )
            .header("content-type", "application/json"),
            _ => Response::not_found(),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address: SocketAddr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8080".to_string())
        .parse()?;
    let runtime = Runtime::new()?;
    let mut server = HttpServer::bind(address)?;
    if let (Ok(cert), Ok(key)) = (std::env::var("TLS_CERT"), std::env::var("TLS_KEY")) {
        server = server.tls(TlsAcceptor::from_pem_file(cert, key)?);
    }
    println!("silent-httpd слушает {}", server.local_addr());
    runtime.block_on(async move { server.serve(Hello).await })??;
    Ok(())
}
