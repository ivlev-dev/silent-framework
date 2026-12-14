use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use rustls::pki_types::CertificateDer;
use silent_io::{Shutdown, TcpStream};
use silent_tls::{ReadOutcome, TlsClientSession, TlsConnector, TlsError};

use crate::postgres::config::{PgConfig, SslMode};
use crate::postgres::error::PgError;

const TLS_PLAINTEXT_BUFFER: usize = 16 * 1024;

pub(crate) enum PgTransport {
    Plain(TcpStream),
    Tls(Box<TlsStream>),
}

pub(crate) struct TlsStream {
    stream: TcpStream,
    session: TlsClientSession,
    pending: Vec<u8>,
    position: usize,
}

impl PgTransport {
    pub(crate) fn plain(stream: TcpStream) -> Self {
        Self::Plain(stream)
    }

    pub(crate) async fn upgrade(
        stream: TcpStream,
        config: &PgConfig,
        connector: Arc<TlsConnector>,
    ) -> Result<Self, PgError> {
        let server_name = config.ssl_server_name.as_deref().unwrap_or(&config.host);
        let session = connector.connect(server_name).map_err(PgError::Tls)?;
        let mut tls = TlsStream {
            stream,
            session,
            pending: Vec::new(),
            position: 0,
        };
        tls.handshake().await?;
        Ok(Self::Tls(Box::new(tls)))
    }

    pub(crate) async fn read(&mut self, output: &mut [u8]) -> Result<usize, PgError> {
        if output.is_empty() {
            return Ok(0);
        }
        match self {
            Self::Plain(stream) => stream.read(output).await.map_err(PgError::Io),
            Self::Tls(stream) => stream.read(output).await,
        }
    }

    pub(crate) async fn write_all(&mut self, data: &[u8]) -> Result<(), PgError> {
        match self {
            Self::Plain(stream) => stream.write_all(data).await.map_err(PgError::Io),
            Self::Tls(stream) => stream.write_all(data).await,
        }
    }

    pub(crate) async fn close(&mut self) {
        match self {
            Self::Plain(stream) => {
                let _ = stream.shutdown(Shutdown::Both).await;
            }
            Self::Tls(stream) => {
                let _ = stream.session.close();
                let _ = stream.flush().await;
                let _ = stream.stream.shutdown(Shutdown::Both).await;
            }
        }
    }
}

impl TlsStream {
    async fn handshake(&mut self) -> Result<(), PgError> {
        self.session.write_plaintext(&[]).map_err(PgError::Tls)?;
        let mut buffer = [0u8; TLS_PLAINTEXT_BUFFER];
        loop {
            self.flush().await?;
            if !self.session.is_handshaking() {
                return Ok(());
            }
            let read = self.stream.read(&mut buffer).await.map_err(PgError::Io)?;
            if read == 0 {
                self.session.feed_eof().map_err(PgError::Tls)?;
                self.flush().await?;
                return if self.session.is_handshaking() {
                    Err(PgError::Tls(TlsError::HandshakeIncomplete))
                } else {
                    Ok(())
                };
            }
            self.session.feed(&buffer[..read]).map_err(PgError::Tls)?;
        }
    }

    async fn read(&mut self, output: &mut [u8]) -> Result<usize, PgError> {
        if let Some(read) = self.take_pending(output) {
            return Ok(read);
        }
        let mut buffer = [0u8; TLS_PLAINTEXT_BUFFER];
        loop {
            match self
                .session
                .read_plaintext(&mut buffer)
                .map_err(PgError::Tls)?
            {
                ReadOutcome::Data(read) => return Ok(self.store(&buffer[..read], output)),
                ReadOutcome::Closed => return Ok(0),
                ReadOutcome::WouldBlock => {
                    let read = self.stream.read(&mut buffer).await.map_err(PgError::Io)?;
                    if read == 0 {
                        self.session.feed_eof().map_err(PgError::Tls)?;
                        self.flush().await?;
                        return match self
                            .session
                            .read_plaintext(&mut buffer)
                            .map_err(PgError::Tls)?
                        {
                            ReadOutcome::Data(read) => Ok(self.store(&buffer[..read], output)),
                            ReadOutcome::WouldBlock | ReadOutcome::Closed => Ok(0),
                        };
                    }
                    self.session.feed(&buffer[..read]).map_err(PgError::Tls)?;
                    self.flush().await?;
                }
            }
        }
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<(), PgError> {
        self.session.write_plaintext(data).map_err(PgError::Tls)?;
        self.flush().await
    }

    async fn flush(&mut self) -> Result<(), PgError> {
        loop {
            let output = self.session.take_output();
            if output.is_empty() {
                return Ok(());
            }
            self.stream.write_all(&output).await.map_err(PgError::Io)?;
        }
    }

    fn take_pending(&mut self, output: &mut [u8]) -> Option<usize> {
        if self.position >= self.pending.len() {
            self.pending.clear();
            self.position = 0;
            return None;
        }
        let available = &self.pending[self.position..];
        let take = available.len().min(output.len());
        output[..take].copy_from_slice(&available[..take]);
        self.position += take;
        Some(take)
    }

    fn store(&mut self, data: &[u8], output: &mut [u8]) -> usize {
        let take = data.len().min(output.len());
        output[..take].copy_from_slice(&data[..take]);
        if take < data.len() {
            self.pending.clear();
            self.pending.extend_from_slice(&data[take..]);
            self.position = 0;
        }
        take
    }
}

pub(crate) async fn build_tls(config: &PgConfig) -> Result<Option<Arc<TlsConnector>>, PgError> {
    if config.sslmode == SslMode::Disable {
        return Ok(None);
    }
    let verifying = config.sslmode.verifies_certificate();
    let mut connector = match &config.ssl_root_cert {
        Some(path) => {
            TlsConnector::from_der(load_certificates(path).await?).map_err(PgError::Tls)?
        }
        None if verifying => match TlsConnector::from_native_roots() {
            Ok(connector) => connector,
            Err(_) => TlsConnector::from_webpki_roots(),
        },
        None => TlsConnector::insecure_for_tests(),
    };
    if let Some((certificate, key)) = &config.ssl_client_cert {
        let certificate = read_file(certificate).await?;
        let key = read_file(key).await?;
        connector = connector
            .with_client_auth(&certificate, &key)
            .map_err(PgError::Tls)?;
    }
    Ok(Some(Arc::new(connector)))
}

async fn read_file(path: &Path) -> Result<Vec<u8>, PgError> {
    let file = silent_io::File::open(path).await.map_err(tls_io)?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = file.read(&mut buffer).await.map_err(tls_io)?;
        if read == 0 {
            let _ = file.close();
            return Ok(data);
        }
        data.extend_from_slice(&buffer[..read]);
    }
}

fn tls_io(error: silent_io::Error) -> PgError {
    PgError::Tls(TlsError::Io(error.into()))
}

async fn load_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, PgError> {
    let data = read_file(path).await?;
    let certificates = rustls_pemfile::certs(&mut Cursor::new(data))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| PgError::Tls(TlsError::Io(error)))?;
    if certificates.is_empty() {
        return Err(PgError::Tls(TlsError::NoCertificates));
    }
    Ok(certificates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::config::SslMode;
    use std::io::Write;

    fn config_without_roots(mode: SslMode) -> PgConfig {
        PgConfig::new("user", "db").sslmode(mode)
    }

    fn build(config: &PgConfig) -> Result<Option<Arc<TlsConnector>>, PgError> {
        silent_io::block_on(build_tls(config)).expect("runtime")
    }

    #[test]
    fn modes_without_roots_build_connector() {
        for mode in [
            SslMode::Disable,
            SslMode::Prefer,
            SslMode::Require,
            SslMode::VerifyCa,
            SslMode::VerifyFull,
        ] {
            assert!(build(&config_without_roots(mode)).is_ok());
        }
    }

    #[test]
    fn missing_root_certificate_is_typed_error() {
        let path = std::env::temp_dir().join(format!(
            "silent-orm-missing-root-{}.pem",
            std::process::id()
        ));
        let config = PgConfig::new("user", "db")
            .sslmode(SslMode::VerifyFull)
            .ssl_root_cert(&path);
        assert!(matches!(build(&config), Err(PgError::Tls(_))));
    }

    #[test]
    fn root_certificate_is_loaded_from_pem() {
        let key = rcgen::KeyPair::generate().expect("ключ");
        let params =
            rcgen::CertificateParams::new(vec!["localhost".to_owned()]).expect("параметры");
        let certificate = params.self_signed(&key).expect("сертификат");
        let path = std::env::temp_dir().join(format!("silent-orm-root-{}.pem", std::process::id()));
        {
            let mut file = std::fs::File::create(&path).expect("временный файл");
            file.write_all(certificate.pem().as_bytes())
                .expect("запись сертификата");
        }
        let config = PgConfig::new("user", "db")
            .sslmode(SslMode::VerifyFull)
            .ssl_root_cert(&path);
        assert!(build(&config).is_ok());
        let _ = std::fs::remove_file(&path);
    }
}
