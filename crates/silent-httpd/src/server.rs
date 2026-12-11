use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use silent_http::Limits;
use silent_io::{TcpListener, TcpStream};
use silent_tls::TlsAcceptor;

use crate::h2::{self, select_protocol, Protocol, H2_PROTOCOL, HTTP11_PROTOCOL};
use crate::service::Service;
use crate::transport::{TcpTransport, TlsStream, Transport};

#[derive(Debug)]
pub enum ServerError {
    Io(silent_io::Error),
    Tls(silent_tls::TlsError),
    Quic(silent_quic::Error),
    Session(crate::h3::SessionError),
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "сервер: {error}"),
            Self::Tls(error) => write!(formatter, "TLS: {error}"),
            Self::Quic(error) => write!(formatter, "QUIC: {error}"),
            Self::Session(error) => write!(formatter, "HTTP/3: {error}"),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<silent_io::Error> for ServerError {
    fn from(error: silent_io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<silent_tls::TlsError> for ServerError {
    fn from(error: silent_tls::TlsError) -> Self {
        Self::Tls(error)
    }
}

impl From<silent_quic::Error> for ServerError {
    fn from(error: silent_quic::Error) -> Self {
        Self::Quic(error)
    }
}

impl From<crate::h3::SessionError> for ServerError {
    fn from(error: crate::h3::SessionError) -> Self {
        Self::Session(error)
    }
}

pub struct HttpServer {
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    alpn: Vec<Vec<u8>>,
    limits: Limits,
}

impl fmt::Debug for HttpServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpServer")
            .field("local_addr", &self.listener.local_addr())
            .field("tls", &self.tls.is_some())
            .field("alpn", &self.alpn)
            .finish()
    }
}

impl HttpServer {
    pub fn bind(address: SocketAddr) -> Result<Self, ServerError> {
        Ok(Self {
            listener: TcpListener::bind(address)?,
            tls: None,
            alpn: vec![H2_PROTOCOL.to_vec(), HTTP11_PROTOCOL.to_vec()],
            limits: Limits::default(),
        })
    }

    pub fn tls(mut self, acceptor: TlsAcceptor) -> Self {
        self.tls = Some(acceptor);
        self
    }

    pub fn alpn(mut self, protocols: &[&[u8]]) -> Self {
        self.alpn = protocols.iter().map(|protocol| protocol.to_vec()).collect();
        self
    }

    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listener.local_addr()
    }

    pub async fn serve<S>(self, service: S) -> Result<(), ServerError>
    where
        S: Service + 'static,
    {
        let service = Arc::new(service);
        let Self {
            listener,
            tls,
            alpn,
            limits,
        } = self;
        let tls = tls.map(|acceptor| with_alpn(acceptor, &alpn));
        loop {
            let (stream, _peer) = listener.accept().await?;
            let service = Arc::clone(&service);
            let tls = tls.clone();
            silent_io::spawn(async move {
                let _ = handle_connection(stream, tls, service, limits).await;
            });
        }
    }
}

fn with_alpn(acceptor: TlsAcceptor, protocols: &[Vec<u8>]) -> TlsAcceptor {
    let protocols: Vec<&[u8]> = protocols.iter().map(Vec::as_slice).collect();
    acceptor.with_alpn(&protocols)
}

async fn handle_connection<S>(
    stream: TcpStream,
    tls: Option<TlsAcceptor>,
    service: Arc<S>,
    limits: Limits,
) -> std::io::Result<()>
where
    S: Service,
{
    match tls {
        Some(acceptor) => {
            let session = acceptor.accept().map_err(std::io::Error::other)?;
            let mut transport = TlsStream::handshake(TcpTransport::new(stream), session).await?;
            match select_protocol(transport.alpn_protocol()) {
                Protocol::Http2 => h2::serve(&mut transport, service.as_ref(), limits).await?,
                Protocol::Http11 => {
                    crate::http1::serve(&mut transport, service.as_ref(), limits).await?
                }
            }
            transport.shutdown().await
        }
        None => {
            let mut transport = TcpTransport::new(stream);
            crate::http1::serve(&mut transport, service.as_ref(), limits).await?;
            transport.shutdown().await
        }
    }
}
