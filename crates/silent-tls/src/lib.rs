use bytes::Bytes;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection};
use std::fmt;
use std::io::{self, Cursor};
use std::path::Path;
use std::sync::Arc;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug)]
pub enum TlsError {
    Io(io::Error),
    Rustls(rustls::Error),
    NoCertificates,
    NoPrivateKey,
}

impl fmt::Display for TlsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "TLS I/O: {error}"),
            Self::Rustls(error) => write!(formatter, "TLS: {error}"),
            Self::NoCertificates => formatter.write_str("в PEM нет сертификатов"),
            Self::NoPrivateKey => formatter.write_str("в PEM нет приватного ключа"),
        }
    }
}

impl std::error::Error for TlsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Rustls(error) => Some(error),
            Self::NoCertificates | Self::NoPrivateKey => None,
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

#[derive(Clone)]
pub struct TlsAcceptor {
    config: Arc<ServerConfig>,
}

impl fmt::Debug for TlsAcceptor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsAcceptor")
            .field("alpn", &self.config.alpn_protocols)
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
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(certificates, key)?;
        Ok(Self {
            config: Arc::new(config),
        })
    }

    pub fn with_alpn(mut self, protocols: &[&[u8]]) -> Self {
        let mut config = (*self.config).clone();
        config.alpn_protocols = protocols.iter().map(|value| value.to_vec()).collect();
        self.config = Arc::new(config);
        self
    }

    pub fn accept(&self) -> Result<TlsSession, TlsError> {
        Ok(TlsSession::new(ServerConnection::new(self.config.clone())?))
    }

    pub fn config(&self) -> &Arc<ServerConfig> {
        &self.config
    }
}

pub struct TlsSession {
    connection: ServerConnection,
    output: Vec<u8>,
    peer_closed: bool,
}

impl fmt::Debug for TlsSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsSession")
            .field("handshaking", &self.connection.is_handshaking())
            .field("peer_closed", &self.peer_closed)
            .finish()
    }
}

impl TlsSession {
    pub fn new(connection: ServerConnection) -> Self {
        Self {
            connection,
            output: Vec::new(),
            peer_closed: false,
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
        use io::Read;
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
