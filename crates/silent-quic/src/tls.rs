//! Обёртка над rustls QUIC TLS (RFC 9001).

use crate::error::{Error, Result};
use crate::transport_params::TransportParameters;
use rustls::pki_types::ServerName;
use rustls::quic::{self, KeyChange, Space, Version};
use rustls::{ClientConfig, ServerConfig};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Initial,
    Handshake,
    OneRtt,
}

impl Level {
    pub const fn index(self) -> usize {
        match self {
            Self::Initial => 0,
            Self::Handshake => 1,
            Self::OneRtt => 2,
        }
    }

    pub(crate) const fn space(self) -> Space {
        match self {
            Self::Initial => Space::Initial,
            Self::Handshake => Space::Handshake,
            Self::OneRtt => Space::ApplicationData,
        }
    }
}

pub struct Session {
    connection: quic::Connection,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TlsSession")
            .field("handshaking", &self.is_handshaking())
            .field("alpn", &self.alpn_protocol())
            .finish_non_exhaustive()
    }
}

impl Session {
    pub fn client(
        config: Arc<ClientConfig>,
        server_name: ServerName<'static>,
        parameters: &TransportParameters,
    ) -> Result<Self> {
        let encoded = parameters.encode_to_vec()?;
        let connection = quic::ClientConnection::new(config, Version::V1, server_name, encoded)
            .map_err(tls_error)?;
        Ok(Self {
            connection: quic::Connection::Client(connection),
        })
    }

    pub fn server(config: Arc<ServerConfig>, parameters: &TransportParameters) -> Result<Self> {
        let encoded = parameters.encode_to_vec()?;
        let connection =
            quic::ServerConnection::new(config, Version::V1, encoded).map_err(tls_error)?;
        Ok(Self {
            connection: quic::Connection::Server(connection),
        })
    }

    pub fn write_handshake(&mut self, output: &mut Vec<u8>) -> Option<KeyChange> {
        self.connection.write_hs(output)
    }

    pub fn read_handshake(&mut self, data: &[u8], level: Level) -> Result<()> {
        self.connection
            .read_hs_in_space(data, level.space())
            .map_err(tls_error)
    }

    pub fn is_handshaking(&self) -> bool {
        self.connection.is_handshaking()
    }

    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.connection.alpn_protocol()
    }

    pub fn peer_transport_parameters(&self) -> Result<Option<TransportParameters>> {
        match self.connection.quic_transport_parameters() {
            Some(bytes) => TransportParameters::decode(bytes)
                .map(Some)
                .map_err(|_| Error::InvalidTransportParameter("некорректные transport parameters")),
            None => Ok(None),
        }
    }
}

fn tls_error(error: rustls::Error) -> Error {
    Error::Tls(error.to_string())
}
