use std::fmt;
use std::net::SocketAddr;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use silent_http::Limits;
use silent_io::{Runtime, TcpListener, TcpStream};
use silent_tls::TlsAcceptor;

use crate::drain::accept_or_shutdown;
use crate::h2::{self, select_protocol, Protocol, H2_PROTOCOL, HTTP11_PROTOCOL};
use crate::service::Service;
use crate::shutdown::{ServerStats, ServerStatsSnapshot, Shutdown, ShutdownConfig, ShutdownSignal};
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
    shutdown_config: ShutdownConfig,
    stats: ServerStats,
}

impl fmt::Debug for HttpServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpServer")
            .field("local_addr", &self.listener.local_addr())
            .field("tls", &self.tls.is_some())
            .field("alpn", &self.alpn)
            .field("stats", &self.stats.snapshot())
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
            shutdown_config: ShutdownConfig::default(),
            stats: ServerStats::default(),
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
            shutdown_config: ShutdownConfig::default(),
            stats: ServerStats::default(),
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

    pub fn shutdown_config(mut self, config: ShutdownConfig) -> Self {
        self.shutdown_config = config;
        self
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listener.local_addr()
    }

    pub fn stats(&self) -> ServerStats {
        self.stats.clone()
    }

    pub fn stats_snapshot(&self) -> ServerStatsSnapshot {
        self.stats.snapshot()
    }

    pub async fn serve<S>(self, service: S) -> Result<(), ServerError>
    where
        S: Service + 'static,
    {
        self.serve_with_optional_shutdown(service, None).await
    }

    pub async fn serve_with_shutdown<S>(
        self,
        service: S,
        shutdown: Shutdown,
    ) -> Result<(), ServerError>
    where
        S: Service + 'static,
    {
        self.serve_with_optional_shutdown(service, Some(shutdown))
            .await
    }

    async fn serve_with_optional_shutdown<S>(
        self,
        service: S,
        shutdown: Option<Shutdown>,
    ) -> Result<(), ServerError>
    where
        S: Service + 'static,
    {
        let Self {
            listener,
            tls,
            alpn,
            limits,
            shutdown_config,
            stats,
            ..
        } = self;
        let tls = tls.map(|acceptor| with_alpn(acceptor, &alpn));
        serve_listener(
            listener,
            tls,
            Arc::new(service),
            limits,
            shutdown,
            shutdown_config,
            stats,
        )
        .await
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
        let service = Mutex::new(service);
        self.serve_workers_with_factory(
            move |_| match service.lock() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            },
            workers,
        )
        .await
    }

    pub async fn serve_workers_with_shutdown<S>(
        self,
        service: S,
        workers: usize,
        shutdown: Shutdown,
    ) -> Result<(), ServerError>
    where
        S: Service + Clone + Send + 'static,
    {
        let service = Mutex::new(service);
        self.serve_workers_with_factory_and_shutdown(
            move |_| match service.lock() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            },
            workers,
            shutdown,
        )
        .await
    }

    pub async fn serve_workers_signals<S>(
        self,
        service: S,
        workers: usize,
    ) -> Result<(), ServerError>
    where
        S: Service + Clone + Send + 'static,
    {
        let shutdown = Shutdown::new();
        let _guard = shutdown.on_signal(ShutdownSignal::Both)?;
        self.serve_workers_with_shutdown(service, workers, shutdown)
            .await
    }

    pub async fn serve_workers_with_factory<F, S>(
        self,
        factory: F,
        workers: usize,
    ) -> Result<(), ServerError>
    where
        F: Fn(usize) -> S + Send + Sync + 'static,
        S: Service + Send + 'static,
    {
        self.serve_workers_with_optional_shutdown_factory(factory, workers, None)
            .await
    }

    pub async fn serve_workers_with_factory_and_shutdown<F, S>(
        self,
        factory: F,
        workers: usize,
        shutdown: Shutdown,
    ) -> Result<(), ServerError>
    where
        F: Fn(usize) -> S + Send + Sync + 'static,
        S: Service + Send + 'static,
    {
        self.serve_workers_with_optional_shutdown_factory(factory, workers, Some(shutdown))
            .await
    }

    pub async fn serve_workers_with_factory_signals<F, S>(
        self,
        factory: F,
        workers: usize,
    ) -> Result<(), ServerError>
    where
        F: Fn(usize) -> S + Send + Sync + 'static,
        S: Service + Send + 'static,
    {
        let shutdown = Shutdown::new();
        let _guard = shutdown.on_signal(ShutdownSignal::Both)?;
        self.serve_workers_with_factory_and_shutdown(factory, workers, shutdown)
            .await
    }

    async fn serve_workers_with_optional_shutdown_factory<F, S>(
        self,
        factory: F,
        workers: usize,
        shutdown: Option<Shutdown>,
    ) -> Result<(), ServerError>
    where
        F: Fn(usize) -> S + Send + Sync + 'static,
        S: Service + Send + 'static,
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
            shutdown_config,
            stats,
        } = self;
        let tls = tls.map(|acceptor| with_alpn(acceptor, &alpn));
        if workers == 1 {
            let service = factory(0);
            return serve_listener(
                listener,
                tls,
                Arc::new(service),
                limits,
                shutdown,
                shutdown_config,
                stats,
            )
            .await;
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

        let factory = Arc::new(factory);
        let (sender, receiver) = mpsc::channel();
        for (index, listener) in listeners.into_iter().enumerate() {
            let worker_factory = Arc::clone(&factory);
            let worker_tls = tls.clone();
            let worker_shutdown = shutdown.clone();
            let worker_config = shutdown_config.clone();
            let worker_stats = stats.clone();
            let sender = sender.clone();
            thread::Builder::new()
                .name(format!("silent-httpd-worker-{index}"))
                .spawn(move || {
                    let result = run_worker(
                        listener,
                        worker_tls,
                        worker_factory.as_ref(),
                        index,
                        limits,
                        worker_shutdown,
                        worker_config,
                        worker_stats,
                    );
                    let _ = sender.send(result);
                })
                .map_err(|error| ServerError::Io(error.into()))?;
        }
        drop(sender);

        let mut remaining = workers;
        let mut failure: Option<ServerError> = None;
        while remaining > 0 {
            match receiver.recv() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let stopping = shutdown
                        .as_ref()
                        .is_some_and(|shutdown| shutdown.is_triggered());
                    if failure.is_none() {
                        failure = Some(error);
                    }
                    if !stopping {
                        break;
                    }
                }
                Err(_) => {
                    if failure.is_none() {
                        failure = Some(ServerError::Io(
                            std::io::Error::other("все worker'ы silent-httpd завершились паникой")
                                .into(),
                        ));
                    }
                    break;
                }
            }
            remaining -= 1;
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

async fn serve_listener<S>(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    service: Arc<S>,
    limits: Limits,
    shutdown: Option<Shutdown>,
    config: ShutdownConfig,
    stats: ServerStats,
) -> Result<(), ServerError>
where
    S: Service + 'static,
{
    loop {
        if shutdown
            .as_ref()
            .is_some_and(|shutdown| shutdown.is_triggered())
        {
            break;
        }
        let (stream, _peer) = match &shutdown {
            Some(shutdown) => match accept_or_shutdown(&listener, shutdown).await {
                Ok(Some(accepted)) => accepted,
                Ok(None) => break,
                Err(error) => {
                    if shutdown.is_triggered() {
                        break;
                    }
                    return Err(ServerError::Io(error));
                }
            },
            None => listener.accept().await?,
        };
        stats.connection_started();
        let service = Arc::clone(&service);
        let tls = tls.clone();
        let worker_shutdown = shutdown.clone();
        let worker_config = config.clone();
        let worker_stats = stats.clone();
        silent_io::spawn_detached(async move {
            let mut guard = ConnectionGuard::new(worker_stats);
            let result = match tls {
                Some(acceptor) => {
                    handle_tls_connection(
                        stream,
                        acceptor,
                        &service,
                        limits,
                        worker_shutdown.as_ref(),
                        &worker_config,
                    )
                    .await
                }
                None => {
                    let mut transport = TcpTransport::new(stream);
                    let served = match worker_shutdown.as_ref() {
                        Some(shutdown) => {
                            crate::http1::serve_draining(
                                &mut transport,
                                service.as_ref(),
                                limits,
                                shutdown,
                                &worker_config,
                            )
                            .await
                        }
                        None => {
                            crate::http1::serve_inner(
                                &mut transport,
                                service.as_ref(),
                                limits,
                                None,
                                &worker_config,
                            )
                            .await
                        }
                    };
                    match served {
                        Ok(()) => transport.shutdown().await,
                        Err(error) => Err(error),
                    }
                }
            };
            guard.finish(result.is_ok());
        });
    }
    drop(listener);
    if let Some(shutdown) = &shutdown {
        drain_connections(&stats, shutdown, &config).await;
    }
    Ok(())
}

async fn drain_connections(stats: &ServerStats, shutdown: &Shutdown, config: &ShutdownConfig) {
    if !shutdown.is_triggered() {
        return;
    }
    let deadline = config.deadline();
    let interval = config.poll_interval.max(Duration::from_millis(1));
    loop {
        if stats.active() == 0 {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let remaining = deadline.saturating_duration_since(now);
        if silent_io::sleep(interval.min(remaining)).await.is_err() {
            return;
        }
    }
}

struct ConnectionGuard {
    stats: ServerStats,
    done: bool,
}

impl ConnectionGuard {
    fn new(stats: ServerStats) -> Self {
        Self { stats, done: false }
    }

    fn finish(&mut self, completed: bool) {
        if self.done {
            return;
        }
        self.done = true;
        self.stats.connection_finished(completed);
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        self.stats.connection_finished(false);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_worker<F, S>(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    factory: &F,
    index: usize,
    limits: Limits,
    shutdown: Option<Shutdown>,
    config: ShutdownConfig,
    stats: ServerStats,
) -> Result<(), ServerError>
where
    F: Fn(usize) -> S,
    S: Service + 'static,
{
    let runtime = Runtime::new()?;
    let service = factory(index);
    runtime.block_on(serve_listener(
        listener,
        tls,
        Arc::new(service),
        limits,
        shutdown,
        config,
        stats,
    ))?
}

fn with_alpn(acceptor: TlsAcceptor, protocols: &[Vec<u8>]) -> TlsAcceptor {
    let protocols: Vec<&[u8]> = protocols.iter().map(Vec::as_slice).collect();
    acceptor.with_alpn(&protocols)
}

async fn handle_tls_connection<S>(
    stream: TcpStream,
    acceptor: TlsAcceptor,
    service: &Arc<S>,
    limits: Limits,
    shutdown: Option<&Shutdown>,
    config: &ShutdownConfig,
) -> std::io::Result<()>
where
    S: Service,
{
    let session = acceptor.accept().map_err(std::io::Error::other)?;
    let mut transport = TlsStream::handshake(TcpTransport::new(stream), session).await?;
    match select_protocol(transport.alpn_protocol()) {
        Protocol::Http2 => match shutdown {
            Some(shutdown) => {
                h2::serve_draining(&mut transport, service.as_ref(), limits, shutdown, config)
                    .await?
            }
            None => h2::serve(&mut transport, service.as_ref(), limits).await?,
        },
        Protocol::Http11 => match shutdown {
            Some(shutdown) => {
                crate::http1::serve_draining(
                    &mut transport,
                    service.as_ref(),
                    limits,
                    shutdown,
                    config,
                )
                .await?
            }
            None => crate::http1::serve(&mut transport, service.as_ref(), limits).await?,
        },
    }
    transport.shutdown().await
}
