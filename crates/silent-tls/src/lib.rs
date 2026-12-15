use bytes::Bytes;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{
    ClientConfig, ClientConnection, ClientSessionStore, Resumption, WebPkiServerVerifier,
};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{
    CertificateDer, CertificateRevocationListDer, PrivateKeyDer, ServerName, UnixTime,
};
use rustls::server::{
    NoServerSessionStorage, ServerSessionMemoryCache, StoresServerSessions, WebPkiClientVerifier,
};
use rustls::{
    DigitallySignedStruct, HandshakeKind, ProtocolVersion, RootCertStore, ServerConfig,
    ServerConnection, SignatureScheme, SupportedCipherSuite,
};
use std::fmt;
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug)]
pub enum TlsError {
    Io(io::Error),
    Rustls(rustls::Error),
    NoCertificates,
    NoPrivateKey,
    InvalidServerName,
    NoRoots,
    HandshakeIncomplete,
    Certificate(String),
    InvalidClientCa(String),
    ClientCertificateRequired,
    ClientCertificate(String),
    Revocation(String),
}

impl fmt::Display for TlsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "TLS I/O: {error}"),
            Self::Rustls(error) => write!(formatter, "TLS: {error}"),
            Self::NoCertificates => formatter.write_str("в PEM нет сертификатов"),
            Self::NoPrivateKey => formatter.write_str("в PEM нет приватного ключа"),
            Self::InvalidServerName => formatter.write_str("некорректное имя сервера"),
            Self::NoRoots => formatter.write_str("нет доверенных корневых сертификатов"),
            Self::HandshakeIncomplete => formatter.write_str("TLS handshake не завершён"),
            Self::Certificate(message) => write!(formatter, "TLS сертификат: {message}"),
            Self::InvalidClientCa(message) => {
                write!(formatter, "TLS клиентский CA: {message}")
            }
            Self::ClientCertificateRequired => {
                formatter.write_str("клиент не предоставил обязательный сертификат")
            }
            Self::ClientCertificate(message) => {
                write!(formatter, "TLS клиентский сертификат: {message}")
            }
            Self::Revocation(message) => {
                write!(formatter, "TLS отзыв сертификатов: {message}")
            }
        }
    }
}

impl std::error::Error for TlsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Rustls(error) => Some(error),
            Self::NoCertificates
            | Self::NoPrivateKey
            | Self::InvalidServerName
            | Self::NoRoots
            | Self::HandshakeIncomplete
            | Self::Certificate(_)
            | Self::InvalidClientCa(_)
            | Self::ClientCertificateRequired
            | Self::ClientCertificate(_)
            | Self::Revocation(_) => None,
        }
    }
}

impl From<io::Error> for TlsError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rustls::Error> for TlsError {
    fn from(error: rustls::Error) -> Self {
        Self::Rustls(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOutcome {
    Data(usize),
    WouldBlock,
    Closed,
}

/// Политика запроса клиентского сертификата на сервере.
///
/// `Optional` запрашивает сертификат, но разрешает подключение без него;
/// `Required` прерывает handshake, если клиент не прислал сертификат.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClientAuth {
    #[default]
    None,
    Optional,
    Required,
}

/// Политика проверки отзыва сертификатов.
///
/// `Unchecked` — значение по умолчанию: отзыв не проверяется, ни CRL, ни OCSP
/// не загружаются. `RequireCrl` требует непустой набор CRL и завершает
/// handshake ошибкой при отозванном сертификате, отсутствии подходящего CRL,
/// просроченном `nextUpdate` или неизвестном статусе. `RequireOcsp`
/// зарезервирован, но не поддерживается: попытка включить его возвращает
/// ошибку конфигурации и никогда не проходит как «проверено».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RevocationPolicy {
    #[default]
    Unchecked,
    RequireCrl,
    RequireOcsp,
}

/// Источник DER-кодированных CRL для динамического обновления.
///
/// Метод вызывается при построении конфигурации для handshake, поэтому
/// замена списка внутри реализации подхватывается следующими handshake.
pub trait CrlStore: fmt::Debug + Send + Sync {
    fn crls(&self) -> Vec<CertificateRevocationListDer<'static>>;
}

/// Потокобезопасное хранилище CRL в памяти с возможностью замены списка.
#[derive(Debug)]
pub struct MemoryCrlStore {
    crls: RwLock<Vec<CertificateRevocationListDer<'static>>>,
}

impl MemoryCrlStore {
    pub fn new(crls: impl IntoIterator<Item = CertificateRevocationListDer<'static>>) -> Self {
        Self {
            crls: RwLock::new(crls.into_iter().collect()),
        }
    }

    pub fn replace(&self, crls: impl IntoIterator<Item = CertificateRevocationListDer<'static>>) {
        let mut guard = self
            .crls
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = crls.into_iter().collect();
    }

    pub fn is_empty(&self) -> bool {
        self.crls
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }
}

impl Default for MemoryCrlStore {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl CrlStore for MemoryCrlStore {
    fn crls(&self) -> Vec<CertificateRevocationListDer<'static>> {
        self.crls
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// Разбирает PEM-файл с одной или несколькими CRL (`X509 CRL`).
pub fn load_crls_pem(pem: &[u8]) -> Result<Vec<CertificateRevocationListDer<'static>>, TlsError> {
    let crls = rustls_pemfile::crls(&mut Cursor::new(pem))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| TlsError::Revocation(error.to_string()))?;
    if crls.is_empty() {
        return Err(TlsError::Revocation("в PEM нет CRL".to_owned()));
    }
    Ok(crls)
}

const DEFAULT_SERVER_SESSION_CAPACITY: usize = 256;
const DEFAULT_TLS13_TICKETS: usize = 4;
const DEFAULT_CLIENT_SESSION_CAPACITY: usize = 256;

struct AcceptorState {
    certificates: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    alpn: Vec<Vec<u8>>,
    client_ca: Option<RootCertStore>,
    client_auth: ClientAuth,
    session_storage: Option<Arc<dyn StoresServerSessions>>,
    session_cache_capacity: usize,
    tls13_tickets: usize,
    tickets_enabled: bool,
    revocation: RevocationPolicy,
    crl_store: Option<Arc<dyn CrlStore>>,
}

impl AcceptorState {
    #[allow(deprecated)]
    fn build(&self) -> Result<Arc<ServerConfig>, TlsError> {
        if self.revocation != RevocationPolicy::Unchecked && self.client_auth == ClientAuth::None {
            return Err(TlsError::Revocation(
                "проверка отзыва клиентских сертификатов требует mTLS".to_owned(),
            ));
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()?;
        let builder = match self.client_auth {
            ClientAuth::None => builder.with_no_client_auth(),
            mode => {
                let roots = self.client_ca.as_ref().ok_or_else(|| {
                    TlsError::InvalidClientCa("корневой CA клиента не задан".to_owned())
                })?;
                let mut verifier =
                    WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider);
                match self.revocation {
                    RevocationPolicy::Unchecked => {}
                    RevocationPolicy::RequireCrl => {
                        let crls = self
                            .crl_store
                            .as_ref()
                            .map(|store| store.crls())
                            .unwrap_or_default();
                        if crls.is_empty() {
                            return Err(TlsError::Revocation(
                                "политика RequireCrl требует непустой набор CRL".to_owned(),
                            ));
                        }
                        verifier = verifier.with_crls(crls).enforce_revocation_expiration();
                    }
                    RevocationPolicy::RequireOcsp => {
                        return Err(TlsError::Revocation(
                            "OCSP не поддерживается; используйте RequireCrl или Unchecked"
                                .to_owned(),
                        ));
                    }
                }
                if mode == ClientAuth::Optional {
                    verifier = verifier.allow_unauthenticated();
                }
                let verifier = verifier
                    .build()
                    .map_err(|error| TlsError::Revocation(error.to_string()))?;
                builder.with_client_cert_verifier(verifier)
            }
        };
        let mut config =
            builder.with_single_cert(self.certificates.clone(), self.key.clone_key())?;
        config.alpn_protocols = self.alpn.clone();
        if self.tickets_enabled && self.tls13_tickets > 0 {
            config.send_tls13_tickets = self.tls13_tickets;
            config.session_storage = match &self.session_storage {
                Some(storage) => storage.clone(),
                None => ServerSessionMemoryCache::new(self.session_cache_capacity),
            };
        } else {
            config.send_tls13_tickets = 0;
            config.session_storage = Arc::new(NoServerSessionStorage {});
        }
        Ok(Arc::new(config))
    }

    fn clone_with_alpn(&self, alpn: Vec<Vec<u8>>) -> Self {
        Self {
            certificates: self.certificates.clone(),
            key: self.key.clone_key(),
            alpn,
            client_ca: self.client_ca.clone(),
            client_auth: self.client_auth,
            session_storage: self.session_storage.clone(),
            session_cache_capacity: self.session_cache_capacity,
            tls13_tickets: self.tls13_tickets,
            tickets_enabled: self.tickets_enabled,
            revocation: self.revocation,
            crl_store: self.crl_store.clone(),
        }
    }

    fn clone_with_client_auth(&self, client_ca: RootCertStore, client_auth: ClientAuth) -> Self {
        Self {
            certificates: self.certificates.clone(),
            key: self.key.clone_key(),
            alpn: self.alpn.clone(),
            client_ca: Some(client_ca),
            client_auth,
            session_storage: self.session_storage.clone(),
            session_cache_capacity: self.session_cache_capacity,
            tls13_tickets: self.tls13_tickets,
            tickets_enabled: self.tickets_enabled,
            revocation: self.revocation,
            crl_store: self.crl_store.clone(),
        }
    }
}

#[derive(Clone)]
pub struct TlsAcceptor {
    state: Arc<AcceptorState>,
    config: Arc<ServerConfig>,
}

impl fmt::Debug for TlsAcceptor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsAcceptor")
            .field("alpn", &self.state.alpn)
            .field("client_auth", &self.state.client_auth)
            .field("revocation", &self.state.revocation)
            .finish()
    }
}

impl TlsAcceptor {
    pub fn from_pem(cert_pem: &[u8], key_pem: &[u8]) -> Result<Self, TlsError> {
        let certificates =
            rustls_pemfile::certs(&mut Cursor::new(cert_pem)).collect::<Result<Vec<_>, _>>()?;
        if certificates.is_empty() {
            return Err(TlsError::NoCertificates);
        }
        let key = rustls_pemfile::private_key(&mut Cursor::new(key_pem))?
            .ok_or(TlsError::NoPrivateKey)?;
        Self::from_der(certificates, key)
    }

    pub fn revocation(&self) -> RevocationPolicy {
        self.state.revocation
    }

    pub fn revocation_policy(mut self, policy: RevocationPolicy) -> Result<Self, TlsError> {
        if policy == RevocationPolicy::RequireOcsp {
            return Err(TlsError::Revocation(
                "OCSP не поддерживается; используйте RequireCrl или Unchecked".to_owned(),
            ));
        }
        let mut state = (*self.state).clone_with_alpn(self.state.alpn.clone());
        state.revocation = policy;
        self.state = Arc::new(state);
        if let Ok(config) = self.state.build() {
            self.config = config;
        }
        Ok(self)
    }

    pub fn with_crls(
        self,
        crls: impl IntoIterator<Item = CertificateRevocationListDer<'static>>,
    ) -> Self {
        let store: Arc<dyn CrlStore> = Arc::new(MemoryCrlStore::new(crls));
        self.crl_store(store)
    }

    pub fn with_crls_pem(self, pem: &[u8]) -> Result<Self, TlsError> {
        let crls = load_crls_pem(pem)?;
        Ok(self.with_crls(crls))
    }

    pub fn crl_store(mut self, store: Arc<dyn CrlStore>) -> Self {
        let mut state = (*self.state).clone_with_alpn(self.state.alpn.clone());
        state.crl_store = Some(store);
        self.state = Arc::new(state);
        if self.state.revocation == RevocationPolicy::RequireCrl {
            if let Ok(config) = self.state.build() {
                self.config = config;
            }
        }
        self
    }

    pub fn from_pem_file(
        cert_path: impl AsRef<Path>,
        key_path: impl AsRef<Path>,
    ) -> Result<Self, TlsError> {
        Self::from_pem(&std::fs::read(cert_path)?, &std::fs::read(key_path)?)
    }

    #[allow(deprecated)]
    pub fn from_der(
        certificates: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Result<Self, TlsError> {
        let state = AcceptorState {
            certificates,
            key,
            alpn: Vec::new(),
            client_ca: None,
            client_auth: ClientAuth::None,
            session_storage: None,
            session_cache_capacity: DEFAULT_SERVER_SESSION_CAPACITY,
            tls13_tickets: DEFAULT_TLS13_TICKETS,
            tickets_enabled: true,
            revocation: RevocationPolicy::Unchecked,
            crl_store: None,
        };
        let config = state.build()?;
        Ok(Self {
            state: Arc::new(state),
            config,
        })
    }

    pub fn with_alpn(mut self, protocols: &[&[u8]]) -> Self {
        let alpn = protocols
            .iter()
            .map(|value| value.to_vec())
            .collect::<Vec<_>>();
        let mut config = (*self.config).clone();
        config.alpn_protocols = alpn.clone();
        self.state = Arc::new(self.state.clone_with_alpn(alpn));
        self.config = Arc::new(config);
        self
    }

    pub fn session_storage(mut self, storage: Arc<dyn StoresServerSessions>) -> Self {
        let mut state = (*self.state).clone_with_alpn(self.state.alpn.clone());
        state.session_storage = Some(storage);
        state.tickets_enabled = true;
        self.state = Arc::new(state);
        self.apply_resumption();
        self
    }

    pub fn session_cache_capacity(mut self, capacity: usize) -> Self {
        let mut state = (*self.state).clone_with_alpn(self.state.alpn.clone());
        state.session_storage = None;
        state.session_cache_capacity = capacity;
        state.tickets_enabled = capacity > 0 && state.tls13_tickets > 0;
        self.state = Arc::new(state);
        self.apply_resumption();
        self
    }

    pub fn disable_tickets(mut self) -> Self {
        let mut state = (*self.state).clone_with_alpn(self.state.alpn.clone());
        state.tickets_enabled = false;
        self.state = Arc::new(state);
        self.apply_resumption();
        self
    }

    pub fn tls13_tickets(mut self, count: u8) -> Self {
        let mut state = (*self.state).clone_with_alpn(self.state.alpn.clone());
        state.tls13_tickets = count as usize;
        state.tickets_enabled = count > 0;
        self.state = Arc::new(state);
        self.apply_resumption();
        self
    }

    fn apply_resumption(&mut self) {
        let mut config = (*self.config).clone();
        if self.state.tickets_enabled && self.state.tls13_tickets > 0 {
            config.send_tls13_tickets = self.state.tls13_tickets;
            config.session_storage = match &self.state.session_storage {
                Some(storage) => storage.clone(),
                None => ServerSessionMemoryCache::new(self.state.session_cache_capacity),
            };
        } else {
            config.send_tls13_tickets = 0;
            config.session_storage = Arc::new(NoServerSessionStorage {});
        }
        self.config = Arc::new(config);
    }

    /// Включает mTLS: доверяет клиентским сертификатам из `ca_pem` и применяет `mode`.
    ///
    /// Проверяется только цепочка до доверенного CA: CRL и OCSP не загружаются
    /// и не проверяются. При `ClientAuth::None` CA разбирается, но сертификат
    /// у клиента не запрашивается.
    pub fn with_client_auth(mut self, ca_pem: &[u8], mode: ClientAuth) -> Result<Self, TlsError> {
        let roots = load_client_ca(ca_pem)?;
        let state = self.state.clone_with_client_auth(roots, mode);
        let config = state.build()?;
        self.state = Arc::new(state);
        self.config = config;
        Ok(self)
    }

    /// Задаёт CA клиентских сертификатов.
    /// Если режим ещё не выбран, включается [`ClientAuth::Optional`].
    pub fn with_client_ca(self, ca_pem: &[u8]) -> Result<Self, TlsError> {
        let mode = match self.state.client_auth {
            ClientAuth::None => ClientAuth::Optional,
            mode => mode,
        };
        self.with_client_auth(ca_pem, mode)
    }

    /// Переключает режим между [`ClientAuth::Optional`] и [`ClientAuth::Required`].
    /// Требует, чтобы CA уже был задан через [`Self::with_client_ca`] или [`Self::with_client_auth`].
    pub fn require_client_cert(mut self, required: bool) -> Result<Self, TlsError> {
        let roots =
            self.state.client_ca.clone().ok_or_else(|| {
                TlsError::InvalidClientCa("корневой CA клиента не задан".to_owned())
            })?;
        let mode = if required {
            ClientAuth::Required
        } else {
            ClientAuth::Optional
        };
        let state = self.state.clone_with_client_auth(roots, mode);
        let config = state.build()?;
        self.state = Arc::new(state);
        self.config = config;
        Ok(self)
    }

    pub fn accept(&self) -> Result<TlsSession, TlsError> {
        let config = if self.state.revocation == RevocationPolicy::RequireCrl {
            self.state.build()?
        } else {
            self.config.clone()
        };
        Ok(TlsSession::from_connection(
            ServerConnection::new(config)?,
            self.state.client_auth,
        ))
    }

    pub fn config(&self) -> &Arc<ServerConfig> {
        &self.config
    }
}

fn load_client_ca(ca_pem: &[u8]) -> Result<RootCertStore, TlsError> {
    let certificates = rustls_pemfile::certs(&mut Cursor::new(ca_pem))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| TlsError::InvalidClientCa(error.to_string()))?;
    if certificates.is_empty() {
        return Err(TlsError::InvalidClientCa(
            "в PEM нет CA сертификатов".to_owned(),
        ));
    }
    let mut roots = RootCertStore::empty();
    for certificate in certificates {
        roots
            .add(certificate)
            .map_err(|error| TlsError::InvalidClientCa(error.to_string()))?;
    }
    if roots.is_empty() {
        return Err(TlsError::InvalidClientCa(
            "не удалось разобрать CA сертификаты".to_owned(),
        ));
    }
    Ok(roots)
}

pub struct TlsSession {
    connection: ServerConnection,
    output: Vec<u8>,
    peer_closed: bool,
    client_auth: ClientAuth,
}

impl fmt::Debug for TlsSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsSession")
            .field("handshaking", &self.connection.is_handshaking())
            .field("peer_closed", &self.peer_closed)
            .field("client_auth", &self.client_auth)
            .finish()
    }
}

impl TlsSession {
    pub fn new(connection: ServerConnection) -> Self {
        Self::from_connection(connection, ClientAuth::None)
    }

    fn from_connection(connection: ServerConnection, client_auth: ClientAuth) -> Self {
        Self {
            connection,
            output: Vec::new(),
            peer_closed: false,
            client_auth,
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<(), TlsError> {
        let mut cursor = Cursor::new(data);
        while cursor.position() < data.len() as u64 {
            let read = self.connection.read_tls(&mut cursor)?;
            if read == 0 {
                break;
            }
            match self.connection.process_new_packets() {
                Ok(state) => {
                    self.peer_closed |= state.peer_has_closed();
                    self.pump()?;
                }
                Err(error) => {
                    let _ = self.pump();
                    return Err(map_peer_error(error));
                }
            }
        }
        Ok(())
    }

    pub fn feed_eof(&mut self) -> Result<(), TlsError> {
        self.connection.read_tls(&mut io::empty())?;
        let state = self.connection.process_new_packets()?;
        self.peer_closed |= state.peer_has_closed();
        self.pump()
    }

    pub fn write_plaintext(&mut self, data: &[u8]) -> Result<(), TlsError> {
        use io::Write;
        self.connection.writer().write_all(data)?;
        self.pump()
    }

    pub fn read_plaintext(&mut self, output: &mut [u8]) -> Result<ReadOutcome, TlsError> {
        match self.connection.reader().read(output) {
            Ok(0) => Ok(ReadOutcome::Closed),
            Ok(read) => Ok(ReadOutcome::Data(read)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(ReadOutcome::WouldBlock),
            Err(error) => Err(TlsError::Io(error)),
        }
    }

    pub fn close(&mut self) -> Result<(), TlsError> {
        self.connection.send_close_notify();
        self.pump()
    }

    pub fn take_output(&mut self) -> Bytes {
        Bytes::from(std::mem::take(&mut self.output))
    }

    pub fn has_output(&self) -> bool {
        !self.output.is_empty()
    }

    pub fn is_handshaking(&self) -> bool {
        self.connection.is_handshaking()
    }

    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.connection.alpn_protocol()
    }

    pub fn server_name(&self) -> Option<&str> {
        self.connection.server_name()
    }

    pub fn client_auth_mode(&self) -> ClientAuth {
        self.client_auth
    }

    pub fn handshake_kind(&self) -> Option<HandshakeKind> {
        self.connection.handshake_kind()
    }

    /// Полная цепочка клиентских сертификатов, если клиент их прислал.
    pub fn peer_certificates(&self) -> Option<&[CertificateDer<'static>]> {
        self.connection.peer_certificates()
    }

    /// DER листового клиентского сертификата.
    pub fn peer_certificate_der(&self) -> Option<&[u8]> {
        self.connection
            .peer_certificates()
            .and_then(|certificates| certificates.first())
            .map(|certificate| certificate.as_ref())
    }

    /// `true`, если клиент прислал сертификат, успешно проверенный rustls.
    pub fn peer_verified(&self) -> bool {
        self.connection
            .peer_certificates()
            .is_some_and(|certificates| !certificates.is_empty())
    }

    pub fn peer_has_closed(&self) -> bool {
        self.peer_closed
    }

    fn pump(&mut self) -> Result<(), TlsError> {
        loop {
            let written = self.connection.write_tls(&mut self.output)?;
            if written == 0 {
                break;
            }
        }
        Ok(())
    }
}

struct ClientCredentials {
    certificates: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

enum ClientResumption {
    Disabled,
    Store(Arc<dyn ClientSessionStore>),
}

pub struct TlsConnector {
    roots: Option<RootCertStore>,
    alpn: Vec<Vec<u8>>,
    client_auth: Option<ClientCredentials>,
    resumption: ClientResumption,
    revocation: RevocationPolicy,
    crl_store: Option<Arc<dyn CrlStore>>,
    cached_config: Mutex<Option<Arc<ClientConfig>>>,
}

impl fmt::Debug for TlsConnector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsConnector")
            .field("alpn", &self.alpn)
            .field("verify_certificates", &self.roots.is_some())
            .field("client_auth", &self.client_auth.is_some())
            .field("revocation", &self.revocation)
            .finish()
    }
}

impl TlsConnector {
    pub fn from_webpki_roots() -> Self {
        Self::with_roots(RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        })
    }

    pub fn from_native_roots() -> Result<Self, TlsError> {
        let loaded = rustls_native_certs::load_native_certs();
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(loaded.certs);
        if roots.is_empty() {
            let details = loaded
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(if details.is_empty() {
                TlsError::NoRoots
            } else {
                TlsError::Certificate(details)
            });
        }
        Ok(Self::with_roots(roots))
    }

    pub fn from_der(
        certificates: impl IntoIterator<Item = CertificateDer<'static>>,
    ) -> Result<Self, TlsError> {
        let mut roots = RootCertStore::empty();
        for certificate in certificates {
            roots
                .add(certificate)
                .map_err(|error| TlsError::Certificate(error.to_string()))?;
        }
        if roots.is_empty() {
            return Err(TlsError::NoRoots);
        }
        Ok(Self::with_roots(roots))
    }

    /// Отключает проверку сертификата сервера и подписи handshake.
    /// Предназначен только для тестов и локальной отладки, никогда для продакшена.
    /// Имя сервера всё равно передаётся явно и уходит в SNI.
    pub fn insecure_for_tests() -> Self {
        Self {
            roots: None,
            alpn: Vec::new(),
            client_auth: None,
            resumption: Self::default_resumption(),
            revocation: RevocationPolicy::Unchecked,
            crl_store: None,
            cached_config: Mutex::new(None),
        }
    }

    pub fn revocation(&self) -> RevocationPolicy {
        self.revocation
    }

    pub fn revocation_policy(mut self, policy: RevocationPolicy) -> Result<Self, TlsError> {
        if policy == RevocationPolicy::RequireOcsp {
            return Err(TlsError::Revocation(
                "OCSP не поддерживается; используйте RequireCrl или Unchecked".to_owned(),
            ));
        }
        self.revocation = policy;
        self.cached_config = Mutex::new(None);
        Ok(self)
    }

    pub fn with_crls(
        mut self,
        crls: impl IntoIterator<Item = CertificateRevocationListDer<'static>>,
    ) -> Self {
        self.crl_store = Some(Arc::new(MemoryCrlStore::new(crls)));
        self.cached_config = Mutex::new(None);
        self
    }

    pub fn with_crls_pem(mut self, pem: &[u8]) -> Result<Self, TlsError> {
        let crls = load_crls_pem(pem)?;
        self.crl_store = Some(Arc::new(MemoryCrlStore::new(crls)));
        self.cached_config = Mutex::new(None);
        Ok(self)
    }

    pub fn crl_store(mut self, store: Arc<dyn CrlStore>) -> Self {
        self.crl_store = Some(store);
        self.cached_config = Mutex::new(None);
        self
    }

    pub fn with_alpn(mut self, protocols: &[&[u8]]) -> Self {
        self.alpn = protocols.iter().map(|value| value.to_vec()).collect();
        self.cached_config = Mutex::new(None);
        self
    }

    pub fn with_session_store(mut self, store: Arc<dyn ClientSessionStore>) -> Self {
        self.resumption = ClientResumption::Store(store);
        self.cached_config = Mutex::new(None);
        self
    }

    pub fn session_store_capacity(mut self, capacity: usize) -> Self {
        self.resumption = if capacity == 0 {
            ClientResumption::Disabled
        } else {
            ClientResumption::Store(Arc::new(rustls::client::ClientSessionMemoryCache::new(
                capacity,
            )))
        };
        self.cached_config = Mutex::new(None);
        self
    }

    pub fn disable_resumption(mut self) -> Self {
        self.resumption = ClientResumption::Disabled;
        self.cached_config = Mutex::new(None);
        self
    }

    /// Добавляет клиентский сертификат и ключ для mTLS.
    /// Сервер должен запросить клиентский сертификат, иначе он не будет отправлен.
    pub fn with_client_auth(mut self, cert_pem: &[u8], key_pem: &[u8]) -> Result<Self, TlsError> {
        let certificates =
            rustls_pemfile::certs(&mut Cursor::new(cert_pem)).collect::<Result<Vec<_>, _>>()?;
        if certificates.is_empty() {
            return Err(TlsError::NoCertificates);
        }
        let key = rustls_pemfile::private_key(&mut Cursor::new(key_pem))?
            .ok_or(TlsError::NoPrivateKey)?;
        self.client_auth = Some(ClientCredentials { certificates, key });
        self.cached_config = Mutex::new(None);
        Ok(self)
    }

    pub fn connect(&self, server_name: &str) -> Result<TlsClientSession, TlsError> {
        let name = ServerName::try_from(server_name.to_owned())
            .map_err(|_| TlsError::InvalidServerName)?;
        let config = self.config()?;
        Ok(TlsClientSession::new(
            ClientConnection::new(config, name)?,
            server_name,
        ))
    }

    fn config(&self) -> Result<Arc<ClientConfig>, TlsError> {
        let mut cached = self
            .cached_config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.revocation == RevocationPolicy::RequireCrl {
            return self.build_config();
        }
        if let Some(config) = cached.as_ref() {
            return Ok(config.clone());
        }
        let config = self.build_config()?;
        *cached = Some(config.clone());
        Ok(config)
    }

    fn with_roots(roots: RootCertStore) -> Self {
        Self {
            roots: Some(roots),
            alpn: Vec::new(),
            client_auth: None,
            resumption: Self::default_resumption(),
            revocation: RevocationPolicy::Unchecked,
            crl_store: None,
            cached_config: Mutex::new(None),
        }
    }

    fn default_resumption() -> ClientResumption {
        ClientResumption::Store(Arc::new(rustls::client::ClientSessionMemoryCache::new(
            DEFAULT_CLIENT_SESSION_CAPACITY,
        )))
    }

    #[allow(deprecated)]
    fn build_config(&self) -> Result<Arc<ClientConfig>, TlsError> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()?;
        let builder = match &self.roots {
            Some(roots) => match self.revocation {
                RevocationPolicy::Unchecked => builder.with_root_certificates(roots.clone()),
                RevocationPolicy::RequireCrl => {
                    let crls = self
                        .crl_store
                        .as_ref()
                        .map(|store| store.crls())
                        .unwrap_or_default();
                    if crls.is_empty() {
                        return Err(TlsError::Revocation(
                            "политика RequireCrl требует непустой набор CRL".to_owned(),
                        ));
                    }
                    let verifier = WebPkiServerVerifier::builder_with_provider(
                        Arc::new(roots.clone()),
                        provider.clone(),
                    )
                    .with_crls(crls)
                    .enforce_revocation_expiration()
                    .build()
                    .map_err(|error| TlsError::Revocation(error.to_string()))?;
                    builder
                        .dangerous()
                        .with_custom_certificate_verifier(verifier)
                }
                RevocationPolicy::RequireOcsp => {
                    return Err(TlsError::Revocation(
                        "OCSP не поддерживается; используйте RequireCrl или Unchecked".to_owned(),
                    ));
                }
            },
            None => {
                if self.revocation != RevocationPolicy::Unchecked {
                    return Err(TlsError::Revocation(
                        "проверка отзыва несовместима с insecure_for_tests".to_owned(),
                    ));
                }
                builder
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(InsecureVerifier::new(&provider)))
            }
        };
        let mut config = match &self.client_auth {
            Some(auth) => {
                builder.with_client_auth_cert(auth.certificates.clone(), auth.key.clone_key())?
            }
            None => builder.with_no_client_auth(),
        };
        config.alpn_protocols = self.alpn.clone();
        config.resumption = match &self.resumption {
            ClientResumption::Disabled => Resumption::disabled(),
            ClientResumption::Store(store) => Resumption::store(store.clone()),
        };
        Ok(Arc::new(config))
    }
}

pub struct TlsClientSession {
    connection: ClientConnection,
    output: Vec<u8>,
    peer_closed: bool,
    server_name: String,
    alpn: Option<Vec<u8>>,
    protocol: Option<ProtocolVersion>,
    cipher_suite: Option<SupportedCipherSuite>,
}

impl fmt::Debug for TlsClientSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsClientSession")
            .field("server_name", &self.server_name)
            .field("handshaking", &self.connection.is_handshaking())
            .field("alpn", &self.alpn)
            .field("protocol", &self.protocol)
            .field("peer_closed", &self.peer_closed)
            .finish()
    }
}

impl TlsClientSession {
    pub fn new(connection: ClientConnection, server_name: impl Into<String>) -> Self {
        Self {
            connection,
            output: Vec::new(),
            peer_closed: false,
            server_name: server_name.into(),
            alpn: None,
            protocol: None,
            cipher_suite: None,
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<(), TlsError> {
        let mut cursor = Cursor::new(data);
        while cursor.position() < data.len() as u64 {
            let read = self.connection.read_tls(&mut cursor)?;
            if read == 0 {
                break;
            }
            let state = self.connection.process_new_packets()?;
            self.peer_closed |= state.peer_has_closed();
            self.pump()?;
        }
        Ok(())
    }

    pub fn feed_eof(&mut self) -> Result<(), TlsError> {
        self.connection.read_tls(&mut io::empty())?;
        let state = self.connection.process_new_packets()?;
        self.peer_closed |= state.peer_has_closed();
        self.pump()
    }

    pub fn write_plaintext(&mut self, data: &[u8]) -> Result<(), TlsError> {
        use io::Write;
        self.connection.writer().write_all(data)?;
        self.pump()
    }

    pub fn read_plaintext(&mut self, output: &mut [u8]) -> Result<ReadOutcome, TlsError> {
        match self.connection.reader().read(output) {
            Ok(0) => Ok(ReadOutcome::Closed),
            Ok(read) => Ok(ReadOutcome::Data(read)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(ReadOutcome::WouldBlock),
            Err(error) => Err(TlsError::Io(error)),
        }
    }

    pub fn close(&mut self) -> Result<(), TlsError> {
        self.connection.send_close_notify();
        self.pump()
    }

    pub fn take_output(&mut self) -> Bytes {
        Bytes::from(std::mem::take(&mut self.output))
    }

    pub fn has_output(&self) -> bool {
        !self.output.is_empty()
    }

    pub fn is_handshaking(&self) -> bool {
        self.connection.is_handshaking()
    }

    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.alpn.as_deref()
    }

    pub fn negotiated_cipher_suite(&self) -> Option<SupportedCipherSuite> {
        self.cipher_suite
    }

    pub fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.protocol
    }

    pub fn handshake_kind(&self) -> Option<HandshakeKind> {
        self.connection.handshake_kind()
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    pub fn peer_has_closed(&self) -> bool {
        self.peer_closed
    }

    pub fn handshake_blocking(
        &mut self,
        stream: &mut (impl Read + io::Write),
    ) -> Result<(), TlsError> {
        let mut buffer = [0_u8; 16 * 1024];
        self.pump()?;
        loop {
            self.flush_blocking(stream)?;
            if !self.is_handshaking() {
                return Ok(());
            }
            let read = read_retry(stream, &mut buffer)?;
            if read == 0 {
                self.feed_eof()?;
                self.flush_blocking(stream)?;
                return if self.is_handshaking() {
                    Err(TlsError::HandshakeIncomplete)
                } else {
                    Ok(())
                };
            }
            self.feed(&buffer[..read])?;
        }
    }

    pub fn read_blocking(
        &mut self,
        stream: &mut (impl Read + io::Write),
        output: &mut [u8],
    ) -> Result<ReadOutcome, TlsError> {
        let mut buffer = [0_u8; 16 * 1024];
        loop {
            match self.read_plaintext(output)? {
                ReadOutcome::WouldBlock => {}
                outcome => return Ok(outcome),
            }
            self.flush_blocking(stream)?;
            let read = read_retry(stream, &mut buffer)?;
            if read == 0 {
                self.feed_eof()?;
                self.flush_blocking(stream)?;
                return match self.read_plaintext(output)? {
                    ReadOutcome::WouldBlock => Ok(ReadOutcome::Closed),
                    outcome => Ok(outcome),
                };
            }
            self.feed(&buffer[..read])?;
        }
    }

    pub fn write_blocking(
        &mut self,
        stream: &mut (impl Read + io::Write),
        data: &[u8],
    ) -> Result<(), TlsError> {
        self.write_plaintext(data)?;
        self.flush_blocking(stream)
    }

    fn flush_blocking(&mut self, stream: &mut impl io::Write) -> Result<(), TlsError> {
        loop {
            let output = self.take_output();
            if output.is_empty() {
                break;
            }
            stream.write_all(&output)?;
        }
        stream.flush()?;
        Ok(())
    }

    fn pump(&mut self) -> Result<(), TlsError> {
        loop {
            let written = self.connection.write_tls(&mut self.output)?;
            if written == 0 {
                break;
            }
        }
        self.cache_negotiation();
        Ok(())
    }

    fn cache_negotiation(&mut self) {
        if self.connection.is_handshaking() {
            return;
        }
        if self.alpn.is_none() {
            self.alpn = self
                .connection
                .alpn_protocol()
                .map(|protocol| protocol.to_vec());
        }
        self.protocol = self.connection.protocol_version();
        self.cipher_suite = self.connection.negotiated_cipher_suite();
    }
}

fn map_peer_error(error: rustls::Error) -> TlsError {
    match error {
        rustls::Error::NoCertificatesPresented => TlsError::ClientCertificateRequired,
        rustls::Error::InvalidCertificate(reason) => {
            TlsError::ClientCertificate(reason.to_string())
        }
        other => TlsError::Rustls(other),
    }
}

fn read_retry(stream: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match stream.read(buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

struct InsecureVerifier {
    algorithms: WebPkiSupportedAlgorithms,
}

impl InsecureVerifier {
    fn new(provider: &rustls::crypto::CryptoProvider) -> Self {
        Self {
            algorithms: provider.signature_verification_algorithms,
        }
    }
}

impl fmt::Debug for InsecureVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("InsecureVerifier")
    }
}

impl ServerCertVerifier for InsecureVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, certificate, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, certificate, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}
