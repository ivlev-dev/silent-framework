use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use silent_http::StatusCode;
use silent_httpd::{
    Http3Server, HttpServer, Request, Response, Service, WebTransportConfig, WebTransportEcho,
};
use silent_io::Runtime;
use silent_quic::ZeroRttPolicy;
use silent_tls::TlsAcceptor;

#[derive(Clone, Copy)]
struct App;

impl Service for App {
    async fn call(&self, request: Request) -> Response {
        match request.path() {
            b"/" | b"/hello" => Response::text("hello"),
            b"/json" => Response::new(StatusCode::OK, Bytes::from_static(b"{\"ok\":true}"))
                .header("content-type", "application/json"),
            b"/ws" => Response::websocket(),
            _ => Response::not_found(),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tcp_addr: SocketAddr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8080".to_string())
        .parse()?;
    let udp_addr: SocketAddr = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "127.0.0.1:8443".to_string())
        .parse()?;
    let cert = std::env::var("TLS_CERT")?;
    let key = std::env::var("TLS_KEY")?;
    let acceptor = TlsAcceptor::from_pem_file(cert, key)?;
    let runtime = Runtime::new()?;
    let http = HttpServer::bind(tcp_addr)?.tls(acceptor.clone());
    let h3 = Http3Server::bind(udp_addr, acceptor)?;
    let h3 = match std::env::var("ZERO_RTT").as_deref() {
        Ok("safe") => h3.zero_rtt(ZeroRttPolicy::SafeMethodsOnly),
        Ok("allow") => h3.zero_rtt(ZeroRttPolicy::Allow),
        _ => h3,
    };
    let h3 = if std::env::var("WT").as_deref() == Ok("1") {
        let echo = Arc::new(WebTransportEcho);
        match std::env::var("WT_ORIGIN").as_deref() {
            Ok("any") => h3.webtransport_with(echo, WebTransportConfig::any_origin()),
            Ok(list) if !list.is_empty() && list != "deny" => {
                let origins: Vec<String> = list
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .collect();
                h3.webtransport_with(echo, WebTransportConfig::allow_origins(origins))
            }
            _ => h3.webtransport(echo),
        }
    } else {
        h3
    };
    println!("http/1.1 + h2: {}", http.local_addr());
    println!("http/3 + webtransport: {}", h3.local_addr());
    runtime.block_on(async move {
        silent_io::spawn(async move {
            let _ = http.serve(App).await;
        });
        silent_io::spawn(async move {
            let _ = h3.serve(App).await;
        });
        std::future::pending::<()>().await;
        Ok::<(), silent_io::Error>(())
    })??;
    Ok(())
}
