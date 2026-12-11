use std::net::SocketAddr;

use silent_httpd::{HttpServer, Request, Response, Service, WebSocketConfig};
use silent_io::Runtime;
use silent_ws::{Extensions, PerMessageDeflateConfig, WsConfig};

struct Echo;

impl Service for Echo {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/ws" => {
                let limits = WsConfig {
                    extensions: Extensions {
                        permessage_deflate: Some(PerMessageDeflateConfig::default()),
                    },
                    ..WsConfig::default()
                };
                Response::websocket_with(WebSocketConfig {
                    limits,
                    ..WebSocketConfig::default()
                })
            }
            _ => Response::text("websocket echo"),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address: SocketAddr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8090".to_string())
        .parse()?;
    let runtime = Runtime::new()?;
    let server = HttpServer::bind(address)?;
    println!("websocket echo: {}", server.local_addr());
    runtime.block_on(async move { server.serve(Echo).await })??;
    Ok(())
}
