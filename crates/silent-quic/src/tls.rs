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
    ZeroRtt,
    OneRtt,
}

impl Level {
    pub const fn index(self) -> usize {
        match self {
            Self::Initial => 0,
            Self::Handshake => 1,
            Self::ZeroRtt | Self::OneRtt => 2,
        }
    }

    pub const fn is_application(self) -> bool {
        matches!(self, Self::ZeroRtt | Self::OneRtt)
    }

    pub(crate) const fn space(self) -> Space {
        match self {
            Self::Initial => Space::Initial,
            Self::Handshake => Space::Handshake,
            Self::ZeroRtt | Self::OneRtt => Space::ApplicationData,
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

    pub fn zero_rtt_keys(&self) -> Option<quic::DirectionalKeys> {
        self.connection.zero_rtt_keys()
    }

    pub fn early_data_accepted(&self) -> Option<bool> {
        match &self.connection {
            quic::Connection::Client(connection) => Some(connection.is_early_data_accepted()),
            quic::Connection::Server(_) => None,
        }
    }

    pub fn reject_early_data(&mut self) {
        if let quic::Connection::Server(connection) = &mut self.connection {
            connection.reject_early_data();
        }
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
