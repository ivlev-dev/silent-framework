use std::fmt;
use std::net::SocketAddr;
use std::sync::{mpsc, Arc};
use std::thread;

use silent_http::Limits;
use silent_io::{Runtime, TcpListener, TcpStream};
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
    reuse_port: bool,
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
            reuse_port: false,
        })
    }

    /// Привязывает сервер к адресу с включённым `SO_REUSEPORT`.
    ///
    /// Такой listener можно использовать в `serve` и `serve_workers` без
    /// пересоздания сокета между потоками.
    pub fn bind_reuseport(address: SocketAddr) -> Result<Self, ServerError> {
        Ok(Self {
            listener: TcpListener::bind_reuseport(address)?,
            tls: None,
            alpn: vec![H2_PROTOCOL.to_vec(), HTTP11_PROTOCOL.to_vec()],
            limits: Limits::default(),
            reuse_port: true,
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
        let Self {
            listener,
            tls,
            alpn,
            limits,
            ..
        } = self;
        let tls = tls.map(|acceptor| with_alpn(acceptor, &alpn));
        serve_listener(listener, tls, Arc::new(service), limits).await
    }

    /// Запускает несколько worker-потоков, каждый со своим `Runtime` и listener'ом.
    ///
    /// Соединения распределяются ядром через `SO_REUSEPORT` по хешу адресов и
    /// портов. Каждый worker обслуживает HTTP/1.1, HTTP/2, WebSocket и TLS так
    /// же, как `serve`. Runtime thread-local, поэтому future из `Service::call`
    /// не обязан быть `Send`. Функция блокирует текущий поток до первой ошибки
    /// любого worker'а; отдельного graceful shutdown нет, остальные потоки
    /// работают до завершения процесса. Если сервер создан через `bind`,
    /// listener пересоздаётся на том же адресе с `SO_REUSEPORT`; для
    /// `bind_reuseport` пересоздания не происходит.
    pub async fn serve_workers<S>(self, service: S, workers: usize) -> Result<(), ServerError>
    where
        S: Service + Clone + Send + 'static,
    {
        if workers == 0 {
            return Err(ServerError::Io(silent_io::Error::InvalidInput(
                "количество worker'ов должно быть больше нуля",
            )));
        }
        let Self {
            listener,
            tls,
            alpn,
            limits,
            reuse_port,
        } = self;
        let tls = tls.map(|acceptor| with_alpn(acceptor, &alpn));
        if workers == 1 {
            return serve_listener(listener, tls, Arc::new(service), limits).await;
        }

        let address = listener.local_addr();
        let mut listeners = Vec::with_capacity(workers);
        if reuse_port {
            listeners.push(listener);
        } else {
            drop(listener);
        }
        while listeners.len() < workers {
            listeners.push(TcpListener::bind_reuseport(address)?);
        }

        let (sender, receiver) = mpsc::channel();
        for (index, listener) in listeners.into_iter().enumerate() {
            let worker_service = service.clone();
            let worker_tls = tls.clone();
            let sender = sender.clone();
            thread::Builder::new()
                .name(format!("silent-httpd-worker-{index}"))
                .spawn(move || {
                    let result = run_worker(listener, worker_tls, worker_service, limits);
                    let _ = sender.send(result);
                })
                .map_err(|error| ServerError::Io(error.into()))?;
        }
        drop(sender);
        match receiver.recv() {
            Ok(result) => result,
            Err(_) => Err(ServerError::Io(
                std::io::Error::other("все worker'ы silent-httpd завершились паникой").into(),
            )),
        }
    }
}

async fn serve_listener<S>(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    service: Arc<S>,
    limits: Limits,
) -> Result<(), ServerError>
where
    S: Service + 'static,
{
    loop {
        let (stream, _peer) = listener.accept().await?;
        let service = Arc::clone(&service);
        let tls = tls.clone();
        silent_io::spawn(async move {
            let _ = handle_connection(stream, tls, service, limits).await;
        });
    }
}

fn run_worker<S>(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    service: S,
    limits: Limits,
) -> Result<(), ServerError>
where
    S: Service + 'static,
{
    let runtime = Runtime::new()?;
    runtime.block_on(serve_listener(listener, tls, Arc::new(service), limits))?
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
