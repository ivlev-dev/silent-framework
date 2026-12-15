//! Transport parameters (RFC 9000 §18, RFC 9221 §3).

use crate::cid::ConnectionId;
use crate::error::{Error, Result};
use crate::varint::{self, VarInt, MAX_VALUE};
use bytes::Bytes;
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

pub mod id {
    pub const ORIGINAL_DESTINATION_CONNECTION_ID: u64 = 0x00;
    pub const MAX_IDLE_TIMEOUT: u64 = 0x01;
    pub const STATELESS_RESET_TOKEN: u64 = 0x02;
    pub const MAX_UDP_PAYLOAD_SIZE: u64 = 0x03;
    pub const INITIAL_MAX_DATA: u64 = 0x04;
    pub const INITIAL_MAX_STREAM_DATA_BIDI_LOCAL: u64 = 0x05;
    pub const INITIAL_MAX_STREAM_DATA_BIDI_REMOTE: u64 = 0x06;
    pub const INITIAL_MAX_STREAM_DATA_UNI: u64 = 0x07;
    pub const INITIAL_MAX_STREAMS_BIDI: u64 = 0x08;
    pub const INITIAL_MAX_STREAMS_UNI: u64 = 0x09;
    pub const ACK_DELAY_EXPONENT: u64 = 0x0a;
    pub const MAX_ACK_DELAY: u64 = 0x0b;
    pub const DISABLE_ACTIVE_MIGRATION: u64 = 0x0c;
    pub const PREFERRED_ADDRESS: u64 = 0x0d;
    pub const ACTIVE_CONNECTION_ID_LIMIT: u64 = 0x0e;
    pub const INITIAL_SOURCE_CONNECTION_ID: u64 = 0x0f;
    pub const RETRY_SOURCE_CONNECTION_ID: u64 = 0x10;
    pub const MAX_DATAGRAM_FRAME_SIZE: u64 = 0x20;
    pub const RESET_STREAM_AT: u64 = 0x17f7586d2cb571;
}

pub const MAX_STREAMS_LIMIT: u64 = 1 << 60;
pub const MAX_ACK_DELAY_LIMIT: u64 = 1 << 14;
pub const MIN_MAX_UDP_PAYLOAD_SIZE: u64 = 1200;
pub const MAX_MAX_UDP_PAYLOAD_SIZE: u64 = 65527;
pub const MIN_ACTIVE_CONNECTION_ID_LIMIT: u64 = 2;
pub const MAX_ACK_DELAY_EXPONENT: u8 = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreferredAddress {
    pub ipv4: Ipv4Addr,
    pub ipv4_port: u16,
    pub ipv6: Ipv6Addr,
    pub ipv6_port: u16,
    pub connection_id: ConnectionId,
    pub stateless_reset_token: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownTransportParameter {
    pub id: u64,
    pub value: Bytes,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransportParameters {
    pub original_destination_connection_id: Option<ConnectionId>,
    pub max_idle_timeout: Option<u64>,
    pub stateless_reset_token: Option<[u8; 16]>,
    pub max_udp_payload_size: Option<u64>,
    pub initial_max_data: Option<u64>,
    pub initial_max_stream_data_bidi_local: Option<u64>,
    pub initial_max_stream_data_bidi_remote: Option<u64>,
    pub initial_max_stream_data_uni: Option<u64>,
    pub initial_max_streams_bidi: Option<u64>,
    pub initial_max_streams_uni: Option<u64>,
    pub ack_delay_exponent: Option<u8>,
    pub max_ack_delay: Option<u64>,
    pub disable_active_migration: bool,
    pub preferred_address: Option<PreferredAddress>,
    pub active_connection_id_limit: Option<u64>,
    pub initial_source_connection_id: Option<ConnectionId>,
    pub retry_source_connection_id: Option<ConnectionId>,
    pub max_datagram_frame_size: Option<u64>,
    pub reset_stream_at: bool,
    pub unknown: Vec<UnknownTransportParameter>,
}

impl TransportParameters {
    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<()> {
        self.validate()?;
        if let Some(cid) = &self.original_destination_connection_id {
            push_tlv(buf, id::ORIGINAL_DESTINATION_CONNECTION_ID, cid.as_slice())?;
        }
        if let Some(value) = self.max_idle_timeout {
            push_varint_param(buf, id::MAX_IDLE_TIMEOUT, value)?;
        }
        if let Some(token) = &self.stateless_reset_token {
            push_tlv(buf, id::STATELESS_RESET_TOKEN, token)?;
        }
        if let Some(value) = self.max_udp_payload_size {
            push_varint_param(buf, id::MAX_UDP_PAYLOAD_SIZE, value)?;
        }
        if let Some(value) = self.initial_max_data {
            push_varint_param(buf, id::INITIAL_MAX_DATA, value)?;
        }
        if let Some(value) = self.initial_max_stream_data_bidi_local {
            push_varint_param(buf, id::INITIAL_MAX_STREAM_DATA_BIDI_LOCAL, value)?;
        }
        if let Some(value) = self.initial_max_stream_data_bidi_remote {
            push_varint_param(buf, id::INITIAL_MAX_STREAM_DATA_BIDI_REMOTE, value)?;
        }
        if let Some(value) = self.initial_max_stream_data_uni {
            push_varint_param(buf, id::INITIAL_MAX_STREAM_DATA_UNI, value)?;
        }
        if let Some(value) = self.initial_max_streams_bidi {
            push_varint_param(buf, id::INITIAL_MAX_STREAMS_BIDI, value)?;
        }
        if let Some(value) = self.initial_max_streams_uni {
            push_varint_param(buf, id::INITIAL_MAX_STREAMS_UNI, value)?;
        }
        if let Some(value) = self.ack_delay_exponent {
            push_varint_param(buf, id::ACK_DELAY_EXPONENT, u64::from(value))?;
        }
        if let Some(value) = self.max_ack_delay {
            push_varint_param(buf, id::MAX_ACK_DELAY, value)?;
        }
        if self.disable_active_migration {
            push_tlv(buf, id::DISABLE_ACTIVE_MIGRATION, &[])?;
        }
        if let Some(address) = &self.preferred_address {
            let encoded = address.encode()?;
            push_tlv(buf, id::PREFERRED_ADDRESS, &encoded)?;
        }
        if let Some(value) = self.active_connection_id_limit {
            push_varint_param(buf, id::ACTIVE_CONNECTION_ID_LIMIT, value)?;
        }
        if let Some(cid) = &self.initial_source_connection_id {
            push_tlv(buf, id::INITIAL_SOURCE_CONNECTION_ID, cid.as_slice())?;
        }
        if let Some(cid) = &self.retry_source_connection_id {
            push_tlv(buf, id::RETRY_SOURCE_CONNECTION_ID, cid.as_slice())?;
        }
        if let Some(value) = self.max_datagram_frame_size {
            push_varint_param(buf, id::MAX_DATAGRAM_FRAME_SIZE, value)?;
        }
        if self.reset_stream_at {
            push_tlv(buf, id::RESET_STREAM_AT, &[])?;
        }
        for parameter in &self.unknown {
            push_tlv(buf, parameter.id, &parameter.value)?;
        }
        Ok(())
    }

    pub fn encode_to_vec(&self) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        self.encode(&mut buf)?;
        Ok(buf)
    }

    pub fn validate_client(&self, peer_scid: Option<&ConnectionId>) -> Result<()> {
        if self.original_destination_connection_id.is_some() {
            return Err(Error::InvalidTransportParameter(
                "client не должен присылать original_destination_connection_id",
            ));
        }
        if self.preferred_address.is_some() {
            return Err(Error::InvalidTransportParameter(
                "client не должен присылать preferred_address",
            ));
        }
        if self.retry_source_connection_id.is_some() {
            return Err(Error::InvalidTransportParameter(
                "client не должен присылать retry_source_connection_id",
            ));
        }
        if self.stateless_reset_token.is_some() {
            return Err(Error::InvalidTransportParameter(
                "client не должен присылать stateless_reset_token",
            ));
        }
        let peer_scid = peer_scid.ok_or(Error::InvalidTransportParameter(
            "неизвестен Source Connection ID клиента",
        ))?;
        match &self.initial_source_connection_id {
            Some(cid) if cid == peer_scid => Ok(()),
            Some(_) => Err(Error::InvalidTransportParameter(
                "initial_source_connection_id не совпадает с Source Connection ID",
            )),
            None => Err(Error::InvalidTransportParameter(
                "отсутствует initial_source_connection_id",
            )),
        }
    }

    pub fn validate_server(
        &self,
        original_dcid: &ConnectionId,
        retry_scid: Option<&ConnectionId>,
    ) -> Result<()> {
        match &self.original_destination_connection_id {
            Some(cid) if cid == original_dcid => {}
            Some(_) => {
                return Err(Error::InvalidTransportParameter(
                    "original_destination_connection_id не совпадает",
                ))
            }
            None => {
                return Err(Error::InvalidTransportParameter(
                    "отсутствует original_destination_connection_id",
                ))
            }
        }
        match retry_scid {
            Some(expected) => match &self.retry_source_connection_id {
                Some(cid) if cid == expected => Ok(()),
                _ => Err(Error::InvalidTransportParameter(
                    "retry_source_connection_id не совпадает",
                )),
            },
            None => {
                if self.retry_source_connection_id.is_some() {
                    Err(Error::InvalidTransportParameter(
                        "retry_source_connection_id без Retry",
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut parameters = Self::default();
        let mut seen = BTreeSet::new();
        let mut position = 0usize;
        while position < buf.len() {
            let (parameter_id, consumed) = VarInt::decode(&buf[position..])?;
            position += consumed;
            let (length, consumed) = VarInt::decode(&buf[position..])?;
            position += consumed;
            let length = usize::try_from(length.get()).map_err(|_| {
                Error::InvalidTransportParameter("длина параметра не помещается в usize")
            })?;
            let end = position
                .checked_add(length)
                .ok_or(Error::InvalidTransportParameter("переполнение длины"))?;
            let value = buf
                .get(position..end)
                .ok_or(Error::InvalidTransportParameter(
                    "параметр выходит за границы",
                ))?;
            position = end;
            let parameter_id = parameter_id.get();
            if !seen.insert(parameter_id) {
                return Err(Error::DuplicateTransportParameter(parameter_id));
            }
            parameters.apply(parameter_id, value)?;
        }
        Ok(parameters)
    }

    fn apply(&mut self, parameter_id: u64, value: &[u8]) -> Result<()> {
        match parameter_id {
            id::ORIGINAL_DESTINATION_CONNECTION_ID => {
                self.original_destination_connection_id = Some(decode_cid(value)?);
            }
            id::MAX_IDLE_TIMEOUT => {
                self.max_idle_timeout = Some(decode_varint(value, "max_idle_timeout")?)
            }
            id::STATELESS_RESET_TOKEN => {
                self.stateless_reset_token = Some(
                    value
                        .try_into()
                        .map_err(|_| Error::InvalidTransportParameter("stateless_reset_token"))?,
                );
            }
            id::MAX_UDP_PAYLOAD_SIZE => {
                let parsed = decode_varint(value, "max_udp_payload_size")?;
                if parsed < MIN_MAX_UDP_PAYLOAD_SIZE {
                    return Err(Error::InvalidTransportParameter(
                        "max_udp_payload_size < 1200",
                    ));
                }
                if parsed > MAX_MAX_UDP_PAYLOAD_SIZE {
                    return Err(Error::InvalidTransportParameter(
                        "max_udp_payload_size > 65527",
                    ));
                }
                self.max_udp_payload_size = Some(parsed);
            }
            id::INITIAL_MAX_DATA => {
                self.initial_max_data = Some(decode_varint(value, "initial_max_data")?)
            }
            id::INITIAL_MAX_STREAM_DATA_BIDI_LOCAL => {
                self.initial_max_stream_data_bidi_local =
                    Some(decode_varint(value, "initial_max_stream_data_bidi_local")?);
            }
            id::INITIAL_MAX_STREAM_DATA_BIDI_REMOTE => {
                self.initial_max_stream_data_bidi_remote =
                    Some(decode_varint(value, "initial_max_stream_data_bidi_remote")?);
            }
            id::INITIAL_MAX_STREAM_DATA_UNI => {
                self.initial_max_stream_data_uni =
                    Some(decode_varint(value, "initial_max_stream_data_uni")?);
            }
            id::INITIAL_MAX_STREAMS_BIDI => {
                self.initial_max_streams_bidi =
                    Some(decode_stream_limit(value, "initial_max_streams_bidi")?);
            }
            id::INITIAL_MAX_STREAMS_UNI => {
                self.initial_max_streams_uni =
                    Some(decode_stream_limit(value, "initial_max_streams_uni")?);
            }
            id::ACK_DELAY_EXPONENT => {
                let parsed = decode_varint(value, "ack_delay_exponent")?;
                if parsed > u64::from(MAX_ACK_DELAY_EXPONENT) {
                    return Err(Error::InvalidTransportParameter("ack_delay_exponent > 20"));
                }
                self.ack_delay_exponent = Some(parsed as u8);
            }
            id::MAX_ACK_DELAY => {
                let parsed = decode_varint(value, "max_ack_delay")?;
                if parsed >= MAX_ACK_DELAY_LIMIT {
                    return Err(Error::InvalidTransportParameter("max_ack_delay >= 2^14"));
                }
                self.max_ack_delay = Some(parsed);
            }
            id::DISABLE_ACTIVE_MIGRATION => {
                if !value.is_empty() {
                    return Err(Error::InvalidTransportParameter(
                        "disable_active_migration должен быть пустым",
                    ));
                }
                self.disable_active_migration = true;
            }
            id::PREFERRED_ADDRESS => self.preferred_address = Some(decode_preferred(value)?),
            id::ACTIVE_CONNECTION_ID_LIMIT => {
                let parsed = decode_varint(value, "active_connection_id_limit")?;
                if parsed < MIN_ACTIVE_CONNECTION_ID_LIMIT {
                    return Err(Error::InvalidTransportParameter(
                        "active_connection_id_limit < 2",
                    ));
                }
                self.active_connection_id_limit = Some(parsed);
            }
            id::INITIAL_SOURCE_CONNECTION_ID => {
                self.initial_source_connection_id = Some(decode_cid(value)?);
            }
            id::RETRY_SOURCE_CONNECTION_ID => {
                self.retry_source_connection_id = Some(decode_cid(value)?);
            }
            id::MAX_DATAGRAM_FRAME_SIZE => {
                self.max_datagram_frame_size =
                    Some(decode_varint(value, "max_datagram_frame_size")?);
            }
            id::RESET_STREAM_AT => {
                if !value.is_empty() {
                    return Err(Error::InvalidTransportParameter("reset_stream_at"));
                }
                self.reset_stream_at = true;
            }
            _ => self.unknown.push(UnknownTransportParameter {
                id: parameter_id,
                value: Bytes::copy_from_slice(value),
            }),
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        for value in [
            self.max_idle_timeout,
            self.max_udp_payload_size,
            self.initial_max_data,
            self.initial_max_stream_data_bidi_local,
            self.initial_max_stream_data_bidi_remote,
            self.initial_max_stream_data_uni,
            self.initial_max_streams_bidi,
            self.initial_max_streams_uni,
            self.max_ack_delay,
            self.active_connection_id_limit,
            self.max_datagram_frame_size,
        ]
        .into_iter()
        .flatten()
        {
            if value > MAX_VALUE {
                return Err(Error::InvalidTransportParameter(
                    "значение varint вне диапазона",
                ));
            }
        }
        if let Some(value) = self.max_udp_payload_size {
            if value < MIN_MAX_UDP_PAYLOAD_SIZE {
                return Err(Error::InvalidTransportParameter(
                    "max_udp_payload_size < 1200",
                ));
            }
            if value > MAX_MAX_UDP_PAYLOAD_SIZE {
                return Err(Error::InvalidTransportParameter(
                    "max_udp_payload_size > 65527",
                ));
            }
        }
        if let Some(value) = self.ack_delay_exponent {
            if value > MAX_ACK_DELAY_EXPONENT {
                return Err(Error::InvalidTransportParameter("ack_delay_exponent > 20"));
            }
        }
        if let Some(value) = self.max_ack_delay {
            if value >= MAX_ACK_DELAY_LIMIT {
                return Err(Error::InvalidTransportParameter("max_ack_delay >= 2^14"));
            }
        }
        if let Some(value) = self.active_connection_id_limit {
            if value < MIN_ACTIVE_CONNECTION_ID_LIMIT {
                return Err(Error::InvalidTransportParameter(
                    "active_connection_id_limit < 2",
                ));
            }
        }
        for value in [self.initial_max_streams_bidi, self.initial_max_streams_uni]
            .into_iter()
            .flatten()
        {
            if value > MAX_STREAMS_LIMIT {
                return Err(Error::InvalidTransportParameter("max_streams > 2^60"));
            }
        }
        Ok(())
    }
}

impl PreferredAddress {
    pub fn new(
        ipv4: Option<SocketAddrV4>,
        ipv6: Option<SocketAddrV6>,
        connection_id: ConnectionId,
        stateless_reset_token: [u8; 16],
    ) -> Self {
        let (ipv4, ipv4_port) = ipv4.map_or((Ipv4Addr::UNSPECIFIED, 0), |address| {
            (*address.ip(), address.port())
        });
        let (ipv6, ipv6_port) = ipv6.map_or((Ipv6Addr::UNSPECIFIED, 0), |address| {
            (*address.ip(), address.port())
        });
        Self {
            ipv4,
            ipv4_port,
            ipv6,
            ipv6_port,
            connection_id,
            stateless_reset_token,
        }
    }

    pub fn socket_address(&self) -> Option<SocketAddr> {
        if !self.ipv4.is_unspecified() && self.ipv4_port != 0 {
            Some(SocketAddr::V4(SocketAddrV4::new(self.ipv4, self.ipv4_port)))
        } else if !self.ipv6.is_unspecified() && self.ipv6_port != 0 {
            Some(SocketAddr::V6(SocketAddrV6::new(
                self.ipv6,
                self.ipv6_port,
                0,
                0,
            )))
        } else {
            None
        }
    }

    fn encode(&self) -> Result<Vec<u8>> {
        let mut buf = Vec::with_capacity(4 + 2 + 16 + 2 + 1 + self.connection_id.len() + 16);
        buf.extend_from_slice(&self.ipv4.octets());
        buf.extend_from_slice(&self.ipv4_port.to_be_bytes());
        buf.extend_from_slice(&self.ipv6.octets());
        buf.extend_from_slice(&self.ipv6_port.to_be_bytes());
        buf.push(self.connection_id.len() as u8);
        buf.extend_from_slice(self.connection_id.as_slice());
        buf.extend_from_slice(&self.stateless_reset_token);
        Ok(buf)
    }
}

fn decode_preferred(value: &[u8]) -> Result<PreferredAddress> {
    const FIXED: usize = 4 + 2 + 16 + 2 + 1 + 16;
    if value.len() < FIXED {
        return Err(Error::InvalidTransportParameter(
            "preferred_address слишком короткий",
        ));
    }
    let ipv4 = Ipv4Addr::new(value[0], value[1], value[2], value[3]);
    let ipv4_port = u16::from_be_bytes([value[4], value[5]]);
    let ipv6_bytes: [u8; 16] = value[6..22]
        .try_into()
        .map_err(|_| Error::InvalidTransportParameter("preferred_address ipv6"))?;
    let ipv6 = Ipv6Addr::from(ipv6_bytes);
    let ipv6_port = u16::from_be_bytes([value[22], value[23]]);
    let connection_id_len = usize::from(value[24]);
    if connection_id_len > ConnectionId::MAX_LEN {
        return Err(Error::InvalidTransportParameter("preferred_address cid"));
    }
    let expected = 25usize
        .checked_add(connection_id_len)
        .and_then(|length| length.checked_add(16))
        .ok_or(Error::InvalidTransportParameter("preferred_address"))?;
    if value.len() != expected {
        return Err(Error::InvalidTransportParameter("preferred_address длина"));
    }
    let connection_id = ConnectionId::from_slice(&value[25..25 + connection_id_len])?;
    let stateless_reset_token: [u8; 16] = value[25 + connection_id_len..]
        .try_into()
        .map_err(|_| Error::InvalidTransportParameter("preferred_address token"))?;
    Ok(PreferredAddress {
        ipv4,
        ipv4_port,
        ipv6,
        ipv6_port,
        connection_id,
        stateless_reset_token,
    })
}

fn decode_cid(value: &[u8]) -> Result<ConnectionId> {
    ConnectionId::from_slice(value).map_err(|_| Error::InvalidTransportParameter("connection_id"))
}

fn decode_varint(value: &[u8], name: &'static str) -> Result<u64> {
    let (parsed, consumed) = VarInt::decode(value)?;
    if consumed != value.len() {
        return Err(Error::InvalidTransportParameter(name));
    }
    Ok(parsed.get())
}

fn decode_stream_limit(value: &[u8], name: &'static str) -> Result<u64> {
    let parsed = decode_varint(value, name)?;
    if parsed > MAX_STREAMS_LIMIT {
        return Err(Error::InvalidTransportParameter(name));
    }
    Ok(parsed)
}

fn push_tlv(buf: &mut Vec<u8>, parameter_id: u64, value: &[u8]) -> Result<()> {
    varint::encode(parameter_id, buf)?;
    varint::encode(value.len() as u64, buf)?;
    buf.extend_from_slice(value);
    Ok(())
}

fn push_varint_param(buf: &mut Vec<u8>, parameter_id: u64, value: u64) -> Result<()> {
    let mut encoded = Vec::with_capacity(8);
    varint::encode(value, &mut encoded)?;
    push_tlv(buf, parameter_id, &encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full() -> TransportParameters {
        TransportParameters {
            original_destination_connection_id: Some(
                ConnectionId::from_slice(&[1, 2, 3, 4]).expect("cid"),
            ),
            max_idle_timeout: Some(30_000),
            stateless_reset_token: Some([0x11; 16]),
            max_udp_payload_size: Some(1452),
            initial_max_data: Some(1_000_000),
            initial_max_stream_data_bidi_local: Some(100_000),
            initial_max_stream_data_bidi_remote: Some(200_000),
            initial_max_stream_data_uni: Some(300_000),
            initial_max_streams_bidi: Some(100),
            initial_max_streams_uni: Some(3),
            ack_delay_exponent: Some(10),
            max_ack_delay: Some(25),
            disable_active_migration: true,
            preferred_address: Some(PreferredAddress {
                ipv4: Ipv4Addr::new(192, 168, 1, 1),
                ipv4_port: 443,
                ipv6: "2001:db8::1".parse().expect("ipv6"),
                ipv6_port: 8443,
                connection_id: ConnectionId::from_slice(&[9; 8]).expect("cid"),
                stateless_reset_token: [0x22; 16],
            }),
            active_connection_id_limit: Some(4),
            initial_source_connection_id: Some(ConnectionId::from_slice(&[7; 20]).expect("cid")),
            retry_source_connection_id: Some(ConnectionId::from_slice(&[8; 2]).expect("cid")),
            max_datagram_frame_size: Some(1200),
            reset_stream_at: true,
            unknown: vec![UnknownTransportParameter {
                id: 0x1f_0000,
                value: Bytes::from_static(b"grease"),
            }],
        }
    }

    #[test]
    fn full_roundtrip() {
        let parameters = full();
        let encoded = parameters.encode_to_vec().expect("encode");
        let decoded = TransportParameters::decode(&encoded).expect("decode");
        assert_eq!(decoded, parameters);
    }

    #[test]
    fn default_roundtrip_is_empty() {
        let parameters = TransportParameters::default();
        let encoded = parameters.encode_to_vec().expect("encode");
        assert!(encoded.is_empty());
        assert_eq!(
            TransportParameters::decode(&encoded).expect("decode"),
            parameters
        );
    }

    #[test]
    fn unknown_parameters_are_preserved() {
        let mut parameters = TransportParameters::default();
        parameters.unknown.push(UnknownTransportParameter {
            id: 0xdead,
            value: Bytes::from_static(&[1, 2, 3]),
        });
        parameters.unknown.push(UnknownTransportParameter {
            id: 0x1f_0027,
            value: Bytes::new(),
        });
        let encoded = parameters.encode_to_vec().expect("encode");
        let decoded = TransportParameters::decode(&encoded).expect("decode");
        assert_eq!(decoded.unknown, parameters.unknown);
    }

    #[test]
    fn duplicate_parameters_rejected() {
        let mut encoded = Vec::new();
        push_varint_param(&mut encoded, id::INITIAL_MAX_DATA, 10).expect("encode");
        push_varint_param(&mut encoded, id::INITIAL_MAX_DATA, 20).expect("encode");
        assert_eq!(
            TransportParameters::decode(&encoded),
            Err(Error::DuplicateTransportParameter(id::INITIAL_MAX_DATA))
        );

        let mut unknown = Vec::new();
        push_tlv(&mut unknown, 0x7777, b"a").expect("encode");
        push_tlv(&mut unknown, 0x7777, b"b").expect("encode");
        assert_eq!(
            TransportParameters::decode(&unknown),
            Err(Error::DuplicateTransportParameter(0x7777))
        );
    }

    #[test]
    fn malformed_parameters_rejected() {
        let mut buf = Vec::new();
        push_varint_param(&mut buf, id::ACK_DELAY_EXPONENT, 21).expect("encode");
        assert!(TransportParameters::decode(&buf).is_err());

        let mut buf = Vec::new();
        push_varint_param(&mut buf, id::MAX_ACK_DELAY, MAX_ACK_DELAY_LIMIT).expect("encode");
        assert!(TransportParameters::decode(&buf).is_err());

        let mut buf = Vec::new();
        push_varint_param(&mut buf, id::MAX_UDP_PAYLOAD_SIZE, 1199).expect("encode");
        assert!(TransportParameters::decode(&buf).is_err());

        let mut buf = Vec::new();
        push_varint_param(&mut buf, id::ACTIVE_CONNECTION_ID_LIMIT, 1).expect("encode");
        assert!(TransportParameters::decode(&buf).is_err());

        let mut buf = Vec::new();
        push_tlv(&mut buf, id::DISABLE_ACTIVE_MIGRATION, &[0]).expect("encode");
        assert!(TransportParameters::decode(&buf).is_err());

        let mut buf = Vec::new();
        push_tlv(&mut buf, id::ORIGINAL_DESTINATION_CONNECTION_ID, &[0; 21]).expect("encode");
        assert!(TransportParameters::decode(&buf).is_err());

        let mut buf = Vec::new();
        push_tlv(&mut buf, id::STATELESS_RESET_TOKEN, &[0; 15]).expect("encode");
        assert!(TransportParameters::decode(&buf).is_err());
    }

    #[test]
    fn truncated_parameters_error() {
        let encoded = full().encode_to_vec().expect("encode");
        for length in 0..encoded.len() {
            let _ = TransportParameters::decode(&encoded[..length]);
        }
        assert!(TransportParameters::decode(&encoded[..encoded.len() - 1]).is_err());
    }

    #[test]
    fn encode_validates_limits() {
        for parameters in [
            TransportParameters {
                max_udp_payload_size: Some(1000),
                ..TransportParameters::default()
            },
            TransportParameters {
                ack_delay_exponent: Some(21),
                ..TransportParameters::default()
            },
            TransportParameters {
                max_ack_delay: Some(MAX_ACK_DELAY_LIMIT),
                ..TransportParameters::default()
            },
            TransportParameters {
                active_connection_id_limit: Some(1),
                ..TransportParameters::default()
            },
            TransportParameters {
                initial_max_streams_bidi: Some(MAX_STREAMS_LIMIT + 1),
                ..TransportParameters::default()
            },
        ] {
            assert!(parameters.encode_to_vec().is_err());
        }
    }

    #[test]
    fn preferred_address_roundtrip_endpoint_variants() {
        let ipv4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 10), 443);
        let ipv6 = SocketAddrV6::new("2001:db8::10".parse().expect("ipv6"), 8443, 0, 0);
        for (ipv4_endpoint, ipv6_endpoint) in [
            (Some(ipv4), None),
            (None, Some(ipv6)),
            (Some(ipv4), Some(ipv6)),
        ] {
            for length in [0, 8, 20] {
                let connection_id =
                    ConnectionId::from_slice(&vec![0x33; length]).expect("connection id");
                let address =
                    PreferredAddress::new(ipv4_endpoint, ipv6_endpoint, connection_id, [0x44; 16]);
                let parameters = TransportParameters {
                    preferred_address: Some(address.clone()),
                    ..TransportParameters::default()
                };
                let encoded = parameters.encode_to_vec().expect("encode");
                let decoded = TransportParameters::decode(&encoded).expect("decode");
                assert_eq!(decoded.preferred_address, Some(address));
            }
        }
    }

    #[test]
    fn preferred_address_wire_layout() {
        let connection_id = ConnectionId::from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]).expect("cid");
        let address = PreferredAddress::new(
            Some(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 443)),
            None,
            connection_id,
            [0xaa; 16],
        );
        let encoded = address.encode().expect("encode");
        assert_eq!(encoded.len(), 4 + 2 + 16 + 2 + 1 + 8 + 16);
        assert_eq!(&encoded[..4], &[192, 0, 2, 1]);
        assert_eq!(&encoded[4..6], &443u16.to_be_bytes());
        assert_eq!(&encoded[6..22], &[0; 16]);
        assert_eq!(&encoded[22..24], &[0, 0]);
        assert_eq!(encoded[24], 8);
        assert_eq!(&encoded[25..33], connection_id.as_slice());
        assert_eq!(&encoded[33..], &[0xaa; 16]);
    }

    #[test]
    fn preferred_address_socket_address_prefers_ipv4() {
        let ipv4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 443);
        let ipv6 = SocketAddrV6::new("2001:db8::1".parse().expect("ipv6"), 8443, 0, 0);
        let cid = ConnectionId::from_slice(&[1, 2, 3, 4]).expect("cid");
        let both = PreferredAddress::new(Some(ipv4), Some(ipv6), cid, [0; 16]);
        assert_eq!(both.socket_address(), Some(SocketAddr::V4(ipv4)));
        let v6 = PreferredAddress::new(None, Some(ipv6), cid, [0; 16]);
        assert_eq!(v6.socket_address(), Some(SocketAddr::V6(ipv6)));
        let none = PreferredAddress::new(None, None, cid, [0; 16]);
        assert_eq!(none.socket_address(), None);
    }

    #[test]
    fn preferred_address_wrong_lengths_rejected() {
        let address = full().preferred_address.expect("address");
        let encoded = address.encode().expect("encode");
        let mut extended = encoded.clone();
        extended.push(0);
        assert!(decode_preferred(&extended).is_err());
        assert!(decode_preferred(&encoded[..encoded.len() - 1]).is_err());

        let mut overlong_cid = encoded.clone();
        overlong_cid[24] = 21;
        assert!(decode_preferred(&overlong_cid).is_err());

        let mut short_cid = encoded;
        short_cid[24] = 0;
        assert!(decode_preferred(&short_cid).is_err());
    }

    #[test]
    fn garbage_preferred_address_does_not_panic() {
        for length in 0..=64usize {
            let mut value = vec![0xff; length];
            if length > 24 {
                value[24] = (length as u8) % 32;
            }
            let _ = decode_preferred(&value);
            let mut encoded = Vec::new();
            if push_tlv(&mut encoded, id::PREFERRED_ADDRESS, &value).is_ok() {
                let _ = TransportParameters::decode(&encoded);
            }
        }
    }

    #[test]
    fn zero_length_cids_allowed() {
        let parameters = TransportParameters {
            original_destination_connection_id: Some(ConnectionId::empty()),
            initial_source_connection_id: Some(ConnectionId::empty()),
            ..TransportParameters::default()
        };
        let encoded = parameters.encode_to_vec().expect("encode");
        assert_eq!(
            TransportParameters::decode(&encoded).expect("decode"),
            parameters
        );
    }

    #[test]
    fn client_parameters_require_matching_source_cid() {
        let scid = ConnectionId::from_slice(&[1, 2, 3, 4]).expect("cid");
        let mut parameters = TransportParameters {
            initial_source_connection_id: Some(scid),
            ..TransportParameters::default()
        };
        assert!(parameters.validate_client(Some(&scid)).is_ok());
        assert!(parameters
            .validate_client(Some(&ConnectionId::from_slice(&[9, 9]).expect("cid")))
            .is_err());
        parameters.initial_source_connection_id = None;
        assert!(parameters.validate_client(Some(&scid)).is_err());
        assert!(parameters.validate_client(None).is_err());
    }

    #[test]
    fn server_parameters_validate_original_and_retry_cids() {
        let odcid = ConnectionId::from_slice(&[1, 2, 3]).expect("cid");
        let retry = ConnectionId::from_slice(&[4, 5, 6]).expect("cid");
        let mut parameters = TransportParameters {
            original_destination_connection_id: Some(odcid),
            ..TransportParameters::default()
        };
        assert!(parameters.validate_server(&odcid, None).is_ok());
        assert!(parameters
            .validate_server(&ConnectionId::from_slice(&[9, 9]).expect("cid"), None)
            .is_err());
        parameters.retry_source_connection_id = Some(retry);
        assert!(parameters.validate_server(&odcid, Some(&retry)).is_ok());
        assert!(parameters
            .validate_server(&odcid, Some(&ConnectionId::from_slice(&[7]).expect("cid")))
            .is_err());
        assert!(parameters.validate_server(&odcid, None).is_err());
        parameters.original_destination_connection_id = None;
        assert!(parameters.validate_server(&odcid, None).is_err());
    }

    #[test]
    fn client_parameters_reject_server_only_values() {
        let scid = ConnectionId::empty();
        for parameters in [
            TransportParameters {
                initial_source_connection_id: Some(scid),
                original_destination_connection_id: Some(scid),
                ..TransportParameters::default()
            },
            TransportParameters {
                initial_source_connection_id: Some(scid),
                preferred_address: full().preferred_address,
                ..TransportParameters::default()
            },
            TransportParameters {
                initial_source_connection_id: Some(scid),
                retry_source_connection_id: Some(scid),
                ..TransportParameters::default()
            },
            TransportParameters {
                initial_source_connection_id: Some(scid),
                stateless_reset_token: Some([0; 16]),
                ..TransportParameters::default()
            },
        ] {
            assert!(parameters.validate_client(Some(&scid)).is_err());
        }
    }

    #[test]
    fn reset_stream_at_parameter_roundtrip_and_validation() {
        let parameters = TransportParameters {
            reset_stream_at: true,
            ..TransportParameters::default()
        };
        let encoded = parameters.encode_to_vec().expect("encode");
        let mut expected = Vec::new();
        push_tlv(&mut expected, id::RESET_STREAM_AT, &[]).expect("expected");
        assert_eq!(encoded, expected);
        assert_eq!(
            TransportParameters::decode(&encoded).expect("decode"),
            parameters
        );

        let mut non_empty = Vec::new();
        push_tlv(&mut non_empty, id::RESET_STREAM_AT, &[0]).expect("encode");
        assert_eq!(
            TransportParameters::decode(&non_empty),
            Err(Error::InvalidTransportParameter("reset_stream_at"))
        );

        let mut duplicate = Vec::new();
        push_tlv(&mut duplicate, id::RESET_STREAM_AT, &[]).expect("encode");
        push_tlv(&mut duplicate, id::RESET_STREAM_AT, &[]).expect("encode");
        assert_eq!(
            TransportParameters::decode(&duplicate),
            Err(Error::DuplicateTransportParameter(id::RESET_STREAM_AT))
        );
    }

    #[test]
    fn max_udp_payload_size_upper_bound_is_enforced() {
        let mut encoded = Vec::new();
        push_varint_param(&mut encoded, id::MAX_UDP_PAYLOAD_SIZE, 65_528).expect("encode");
        assert!(TransportParameters::decode(&encoded).is_err());
    }
}
