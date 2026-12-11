//! Заголовки QUIC-пакетов (RFC 9000 §17, RFC 9001 §5).
//!
//! Для каждого защищённого заголовка возвращается [`PacketLayout`]: смещение
//! Packet Number (начало защищаемой части) и смещение payload (начало
//! AEAD-шифртекста). Header protection и AEAD выполняют модули
//! [`protection`](crate::protection) и [`crypto`](crate::crypto).

use crate::cid::ConnectionId;
use crate::error::{Error, Result};
use crate::packet_number;
use crate::varint::VarInt;
use bytes::Bytes;

pub const QUIC_VERSION_1: u32 = 0x0000_0001;
pub const RETRY_INTEGRITY_TAG_LEN: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum LongHeaderKind {
    Initial = 0,
    ZeroRtt = 1,
    Handshake = 2,
}

impl LongHeaderKind {
    pub const fn packet_type(self) -> u8 {
        self as u8
    }

    pub const fn from_packet_type(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Initial),
            1 => Some(Self::ZeroRtt),
            2 => Some(Self::Handshake),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketType {
    Initial,
    ZeroRtt,
    Handshake,
    Retry,
    VersionNegotiation,
    Short,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LongHeader {
    pub kind: LongHeaderKind,
    pub version: u32,
    pub dcid: ConnectionId,
    pub scid: ConnectionId,
    pub token: Bytes,
    pub reserved_bits: u8,
    pub packet_number_len: u8,
    pub truncated_packet_number: u64,
    pub payload_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryHeader {
    pub version: u32,
    pub dcid: ConnectionId,
    pub scid: ConnectionId,
    pub token: Bytes,
    pub integrity_tag: [u8; RETRY_INTEGRITY_TAG_LEN],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionNegotiationHeader {
    pub dcid: ConnectionId,
    pub scid: ConnectionId,
    pub versions: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortHeader {
    pub dcid: ConnectionId,
    pub spin: bool,
    pub reserved_bits: u8,
    pub key_phase: bool,
    pub packet_number_len: u8,
    pub truncated_packet_number: u64,
    pub payload_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Header {
    Long(LongHeader),
    Retry(RetryHeader),
    VersionNegotiation(VersionNegotiationHeader),
    Short(ShortHeader),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketLayout {
    pub packet_number_offset: usize,
    pub packet_number_len: u8,
    pub payload_offset: usize,
    pub payload_len: Option<usize>,
}

impl PacketLayout {
    pub const fn header_len(self) -> usize {
        self.payload_offset
    }

    pub const fn total_len(self) -> Option<usize> {
        match self.payload_len {
            Some(payload_len) => Some(self.payload_offset.saturating_add(payload_len)),
            None => None,
        }
    }

    pub const fn header_protection_sample_offset(self) -> usize {
        self.packet_number_offset.saturating_add(4)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedHeader {
    pub header: Header,
    pub layout: Option<PacketLayout>,
}

impl Header {
    pub const fn packet_type(&self) -> PacketType {
        match self {
            Self::Long(header) => match header.kind {
                LongHeaderKind::Initial => PacketType::Initial,
                LongHeaderKind::ZeroRtt => PacketType::ZeroRtt,
                LongHeaderKind::Handshake => PacketType::Handshake,
            },
            Self::Retry(_) => PacketType::Retry,
            Self::VersionNegotiation(_) => PacketType::VersionNegotiation,
            Self::Short(_) => PacketType::Short,
        }
    }

    pub const fn version(&self) -> Option<u32> {
        match self {
            Self::Long(header) => Some(header.version),
            Self::Retry(header) => Some(header.version),
            Self::VersionNegotiation(_) => Some(0),
            Self::Short(_) => None,
        }
    }

    pub const fn dcid(&self) -> &ConnectionId {
        match self {
            Self::Long(header) => &header.dcid,
            Self::Retry(header) => &header.dcid,
            Self::VersionNegotiation(header) => &header.dcid,
            Self::Short(header) => &header.dcid,
        }
    }

    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<Option<PacketLayout>> {
        match self {
            Self::Long(header) => header.encode(buf).map(Some),
            Self::Retry(header) => header.encode(buf).map(|()| None),
            Self::VersionNegotiation(header) => header.encode(buf).map(|()| None),
            Self::Short(header) => header.encode(buf).map(Some),
        }
    }

    pub fn decode(buf: &[u8], short_dcid_len: usize) -> Result<DecodedHeader> {
        let first = *buf.first().ok_or(Error::UnexpectedEnd)?;
        if first & 0x80 != 0 {
            Self::decode_long(buf, first)
        } else {
            ShortHeader::decode(buf, first, short_dcid_len).map(|(header, layout)| DecodedHeader {
                header: Self::Short(header),
                layout: Some(layout),
            })
        }
    }

    /// Смещение Packet Number без снятия header protection.
    ///
    /// Возвращает `None` для Retry и Version Negotiation, у которых нет
    /// Packet Number. Функция использует только незащищённые поля, поэтому
    /// её можно вызывать до снятия header protection.
    pub fn packet_number_offset(buf: &[u8], short_dcid_len: usize) -> Result<Option<usize>> {
        let first = *buf.first().ok_or(Error::UnexpectedEnd)?;
        if first & 0x80 == 0 {
            if short_dcid_len > ConnectionId::MAX_LEN {
                return Err(Error::InvalidConnectionIdLength(short_dcid_len));
            }
            return Ok(Some(1usize.saturating_add(short_dcid_len)));
        }
        let version = read_u32(buf.get(1..5).ok_or(Error::UnexpectedEnd)?)?;
        let mut position = 5;
        let _ = read_cid(buf, &mut position)?;
        let _ = read_cid(buf, &mut position)?;
        if version == 0 {
            return Ok(None);
        }
        let packet_type = (first >> 4) & 0x03;
        if packet_type == 3 {
            return Ok(None);
        }
        if packet_type == 0 {
            let (token_len, consumed) =
                VarInt::decode(buf.get(position..).ok_or(Error::UnexpectedEnd)?)?;
            position += consumed;
            let token_len =
                usize::try_from(token_len.get()).map_err(|_| Error::LengthExceedsPacket)?;
            position = position
                .checked_add(token_len)
                .ok_or(Error::LengthExceedsPacket)?;
            if position > buf.len() {
                return Err(Error::UnexpectedEnd);
            }
        }
        let (_length, consumed) = VarInt::decode(buf.get(position..).ok_or(Error::UnexpectedEnd)?)?;
        position += consumed;
        Ok(Some(position))
    }

    fn decode_long(buf: &[u8], first: u8) -> Result<DecodedHeader> {
        let version = read_u32(buf.get(1..5).ok_or(Error::UnexpectedEnd)?)?;
        let mut position = 5;
        let dcid = read_cid(buf, &mut position)?;
        let scid = read_cid(buf, &mut position)?;

        if version == 0 {
            let rest = buf.get(position..).ok_or(Error::UnexpectedEnd)?;
            if rest.is_empty() || rest.len() % 4 != 0 {
                return Err(Error::InvalidVersionNegotiation);
            }
            let mut versions = Vec::with_capacity(rest.len() / 4);
            for chunk in rest.as_chunks::<4>().0 {
                versions.push(u32::from_be_bytes(*chunk));
            }
            return Ok(DecodedHeader {
                header: Self::VersionNegotiation(VersionNegotiationHeader {
                    dcid,
                    scid,
                    versions,
                }),
                layout: None,
            });
        }

        if first & 0x40 == 0 {
            return Err(Error::InvalidFixedBit);
        }

        let packet_type = (first >> 4) & 0x03;
        if packet_type == 3 {
            if buf.len() < position + RETRY_INTEGRITY_TAG_LEN + 1 {
                return Err(Error::InvalidRetryPacket);
            }
            let tag_offset = buf.len() - RETRY_INTEGRITY_TAG_LEN;
            let token = Bytes::copy_from_slice(
                buf.get(position..tag_offset)
                    .ok_or(Error::InvalidRetryPacket)?,
            );
            if token.is_empty() {
                return Err(Error::InvalidRetryPacket);
            }
            let integrity_tag: [u8; RETRY_INTEGRITY_TAG_LEN] = buf[tag_offset..]
                .try_into()
                .map_err(|_| Error::InvalidRetryPacket)?;
            return Ok(DecodedHeader {
                header: Self::Retry(RetryHeader {
                    version,
                    dcid,
                    scid,
                    token,
                    integrity_tag,
                }),
                layout: None,
            });
        }

        let kind = LongHeaderKind::from_packet_type(packet_type)
            .ok_or(Error::InvalidPacketType(packet_type))?;

        let mut token = Bytes::new();
        if kind == LongHeaderKind::Initial {
            let (token_len, consumed) =
                VarInt::decode(buf.get(position..).ok_or(Error::UnexpectedEnd)?)?;
            position += consumed;
            let token_len =
                usize::try_from(token_len.get()).map_err(|_| Error::LengthExceedsPacket)?;
            let end = position
                .checked_add(token_len)
                .ok_or(Error::LengthExceedsPacket)?;
            token = Bytes::copy_from_slice(buf.get(position..end).ok_or(Error::UnexpectedEnd)?);
            position = end;
        }

        let (length, consumed) = VarInt::decode(buf.get(position..).ok_or(Error::UnexpectedEnd)?)?;
        position += consumed;
        let packet_number_len = (first & 0x03) + 1;
        let length = usize::try_from(length.get()).map_err(|_| Error::LengthExceedsPacket)?;
        let pn_len = usize::from(packet_number_len);
        if length < pn_len {
            return Err(Error::LengthExceedsPacket);
        }
        let payload_len = length - pn_len;
        let packet_number_offset = position;
        let payload_offset = position
            .checked_add(pn_len)
            .ok_or(Error::LengthExceedsPacket)?;
        let packet_end = payload_offset
            .checked_add(payload_len)
            .ok_or(Error::LengthExceedsPacket)?;
        if packet_end > buf.len() {
            return Err(Error::LengthExceedsPacket);
        }
        let truncated_packet_number = packet_number::read(
            buf.get(packet_number_offset..payload_offset)
                .ok_or(Error::UnexpectedEnd)?,
            packet_number_len,
        )?;
        Ok(DecodedHeader {
            header: Self::Long(LongHeader {
                kind,
                version,
                dcid,
                scid,
                token,
                reserved_bits: (first >> 2) & 0x03,
                packet_number_len,
                truncated_packet_number,
                payload_len,
            }),
            layout: Some(PacketLayout {
                packet_number_offset,
                packet_number_len,
                payload_offset,
                payload_len: Some(payload_len),
            }),
        })
    }
}

impl LongHeader {
    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<PacketLayout> {
        check_packet_number_len(self.packet_number_len)?;
        let packet_number_len = usize::from(self.packet_number_len);
        if self.truncated_packet_number >= 1u64 << (u32::from(self.packet_number_len) * 8) {
            return Err(Error::PacketNumberTooLarge);
        }
        if !self.token.is_empty() && self.kind != LongHeaderKind::Initial {
            return Err(Error::MalformedFrame("token только для Initial"));
        }
        let length = packet_number_len
            .checked_add(self.payload_len)
            .ok_or(Error::LengthExceedsPacket)?;
        let length = VarInt::try_from(length as u64)?;

        buf.push(
            0xc0 | (self.kind.packet_type() << 4)
                | ((self.reserved_bits & 0x03) << 2)
                | (self.packet_number_len - 1),
        );
        buf.extend_from_slice(&self.version.to_be_bytes());
        self.dcid.encode(buf);
        self.scid.encode(buf);
        if self.kind == LongHeaderKind::Initial {
            VarInt::try_from(self.token.len() as u64)?.encode(buf);
            buf.extend_from_slice(&self.token);
        }
        length.encode(buf);
        let packet_number_offset = buf.len();
        packet_number::write(self.truncated_packet_number, self.packet_number_len, buf)?;
        let payload_offset = buf.len();
        Ok(PacketLayout {
            packet_number_offset,
            packet_number_len: self.packet_number_len,
            payload_offset,
            payload_len: Some(self.payload_len),
        })
    }
}

impl RetryHeader {
    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<()> {
        if self.token.is_empty() {
            return Err(Error::InvalidRetryPacket);
        }
        buf.push(0xf0);
        buf.extend_from_slice(&self.version.to_be_bytes());
        self.dcid.encode(buf);
        self.scid.encode(buf);
        buf.extend_from_slice(&self.token);
        buf.extend_from_slice(&self.integrity_tag);
        Ok(())
    }
}

impl VersionNegotiationHeader {
    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<()> {
        if self.versions.is_empty() {
            return Err(Error::InvalidVersionNegotiation);
        }
        buf.push(0xc0);
        buf.extend_from_slice(&0u32.to_be_bytes());
        self.dcid.encode(buf);
        self.scid.encode(buf);
        for version in &self.versions {
            buf.extend_from_slice(&version.to_be_bytes());
        }
        Ok(())
    }
}

impl ShortHeader {
    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<PacketLayout> {
        check_packet_number_len(self.packet_number_len)?;
        if self.dcid.len() > ConnectionId::MAX_LEN {
            return Err(Error::InvalidConnectionIdLength(self.dcid.len()));
        }
        if self.truncated_packet_number >= 1u64 << (u32::from(self.packet_number_len) * 8) {
            return Err(Error::PacketNumberTooLarge);
        }
        buf.push(
            0x40 | (u8::from(self.spin) << 5)
                | ((self.reserved_bits & 0x03) << 3)
                | (u8::from(self.key_phase) << 2)
                | (self.packet_number_len - 1),
        );
        buf.extend_from_slice(self.dcid.as_slice());
        let packet_number_offset = buf.len();
        packet_number::write(self.truncated_packet_number, self.packet_number_len, buf)?;
        let payload_offset = buf.len();
        Ok(PacketLayout {
            packet_number_offset,
            packet_number_len: self.packet_number_len,
            payload_offset,
            payload_len: Some(self.payload_len),
        })
    }

    fn decode(buf: &[u8], first: u8, dcid_len: usize) -> Result<(Self, PacketLayout)> {
        if first & 0x40 == 0 {
            return Err(Error::InvalidFixedBit);
        }
        if dcid_len > ConnectionId::MAX_LEN {
            return Err(Error::InvalidConnectionIdLength(dcid_len));
        }
        let packet_number_len = (first & 0x03) + 1;
        let packet_number_offset = 1usize
            .checked_add(dcid_len)
            .ok_or(Error::LengthExceedsPacket)?;
        let payload_offset = packet_number_offset
            .checked_add(usize::from(packet_number_len))
            .ok_or(Error::LengthExceedsPacket)?;
        let dcid_end = 1usize
            .checked_add(dcid_len)
            .ok_or(Error::LengthExceedsPacket)?;
        let dcid = ConnectionId::from_slice(buf.get(1..dcid_end).ok_or(Error::UnexpectedEnd)?)?;
        let truncated_packet_number = packet_number::read(
            buf.get(packet_number_offset..payload_offset)
                .ok_or(Error::UnexpectedEnd)?,
            packet_number_len,
        )?;
        let payload_len = buf.len() - payload_offset;
        let header = Self {
            dcid,
            spin: first & 0x20 != 0,
            reserved_bits: (first >> 3) & 0x03,
            key_phase: first & 0x04 != 0,
            packet_number_len,
            truncated_packet_number,
            payload_len,
        };
        Ok((
            header,
            PacketLayout {
                packet_number_offset,
                packet_number_len,
                payload_offset,
                payload_len: Some(payload_len),
            },
        ))
    }
}

fn read_cid(buf: &[u8], position: &mut usize) -> Result<ConnectionId> {
    let len = usize::from(*buf.get(*position).ok_or(Error::UnexpectedEnd)?);
    *position += 1;
    let end = position
        .checked_add(len)
        .ok_or(Error::LengthExceedsPacket)?;
    let bytes = buf.get(*position..end).ok_or(Error::UnexpectedEnd)?;
    *position = end;
    ConnectionId::from_slice(bytes)
}

fn read_u32(bytes: &[u8]) -> Result<u32> {
    let array: [u8; 4] = bytes.try_into().map_err(|_| Error::UnexpectedEnd)?;
    Ok(u32::from_be_bytes(array))
}

fn check_packet_number_len(length: u8) -> Result<()> {
    if !(1..=4).contains(&length) {
        return Err(Error::InvalidPacketNumberLength(length));
    }
    Ok(())
}

pub fn supported_versions() -> &'static [u32] {
    &[QUIC_VERSION_1]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cid(bytes: &[u8]) -> ConnectionId {
        ConnectionId::from_slice(bytes).expect("cid")
    }

    fn long(kind: LongHeaderKind) -> LongHeader {
        LongHeader {
            kind,
            version: QUIC_VERSION_1,
            dcid: cid(&[1, 2, 3, 4]),
            scid: cid(&[5, 6, 7, 8]),
            token: if kind == LongHeaderKind::Initial {
                Bytes::from_static(b"token")
            } else {
                Bytes::new()
            },
            reserved_bits: 0,
            packet_number_len: 2,
            truncated_packet_number: 0x1234,
            payload_len: 32,
        }
    }

    fn roundtrip(header: Header, short_dcid_len: usize) -> (Header, Option<PacketLayout>) {
        let payload_len = match &header {
            Header::Long(header) => header.payload_len,
            Header::Short(header) => header.payload_len,
            Header::Retry(_) | Header::VersionNegotiation(_) => 0,
        };
        let mut buf = Vec::new();
        let encoded_layout = header.encode(&mut buf).expect("encode");
        buf.extend(std::iter::repeat_n(0u8, payload_len));
        let decoded = Header::decode(&buf, short_dcid_len).expect("decode");
        assert_eq!(decoded.header, header);
        assert_eq!(decoded.layout, encoded_layout);
        (decoded.header, decoded.layout)
    }

    #[test]
    fn initial_roundtrip() {
        let header = Header::Long(long(LongHeaderKind::Initial));
        let (_, layout) = roundtrip(header, 0);
        let layout = layout.expect("protected");
        assert_eq!(layout.payload_len, Some(32));
        assert_eq!(layout.header_len(), layout.payload_offset);
    }

    #[test]
    fn zero_rtt_and_handshake_roundtrip() {
        roundtrip(Header::Long(long(LongHeaderKind::ZeroRtt)), 0);
        roundtrip(Header::Long(long(LongHeaderKind::Handshake)), 0);
    }

    #[test]
    fn short_roundtrip() {
        let header = Header::Short(ShortHeader {
            dcid: cid(&[9, 8, 7]),
            spin: true,
            reserved_bits: 0,
            key_phase: true,
            packet_number_len: 3,
            truncated_packet_number: 0x0001_0203,
            payload_len: 64,
        });
        let (_, layout) = roundtrip(header, 3);
        let layout = layout.expect("protected");
        assert_eq!(layout.packet_number_len, 3);
        assert_eq!(layout.packet_number_offset, 4);
        assert_eq!(layout.payload_offset, 7);
    }

    #[test]
    fn retry_roundtrip() {
        let header = Header::Retry(RetryHeader {
            version: QUIC_VERSION_1,
            dcid: cid(&[1, 2]),
            scid: cid(&[3, 4]),
            token: Bytes::from_static(b"retry-token"),
            integrity_tag: [0xaa; RETRY_INTEGRITY_TAG_LEN],
        });
        let (_, layout) = roundtrip(header, 0);
        assert_eq!(layout, None);
    }

    #[test]
    fn version_negotiation_roundtrip() {
        let header = Header::VersionNegotiation(VersionNegotiationHeader {
            dcid: cid(&[1]),
            scid: cid(&[2]),
            versions: vec![QUIC_VERSION_1, 0xface_b00c],
        });
        let (_, layout) = roundtrip(header, 0);
        assert_eq!(layout, None);
    }

    #[test]
    fn empty_token_initial_roundtrip() {
        let mut header = long(LongHeaderKind::Initial);
        header.token = Bytes::new();
        roundtrip(Header::Long(header), 0);
    }

    #[test]
    fn offsets_point_to_protected_part() {
        let header = Header::Long(long(LongHeaderKind::Initial));
        let mut buf = Vec::new();
        let layout = header.encode(&mut buf).expect("encode").expect("protected");
        assert_eq!(layout.header_len(), buf.len());
        assert_eq!(layout.total_len(), Some(buf.len() + 32));
        assert_eq!(
            layout.header_protection_sample_offset(),
            layout.packet_number_offset + 4
        );
    }

    #[test]
    fn long_decode_ignores_trailing_coalesced_bytes() {
        let header = Header::Long(long(LongHeaderKind::Handshake));
        let mut buf = Vec::new();
        header.encode(&mut buf).expect("encode");
        buf.extend_from_slice(&[0u8; 32]);
        buf.extend_from_slice(&[0u8; 16]);
        let decoded = Header::decode(&buf, 0).expect("decode");
        assert_eq!(decoded.header, header);
        assert_eq!(decoded.layout.expect("layout").payload_len, Some(32));
    }

    #[test]
    fn truncated_headers_error() {
        for kind in [
            LongHeaderKind::Initial,
            LongHeaderKind::ZeroRtt,
            LongHeaderKind::Handshake,
        ] {
            let mut buf = Vec::new();
            Header::Long(long(kind)).encode(&mut buf).expect("encode");
            buf.extend_from_slice(&[0u8; 32]);
            for length in 0..buf.len() {
                assert!(Header::decode(&buf[..length], 0).is_err());
            }
        }
    }

    #[test]
    fn invalid_fixed_bit_rejected() {
        let mut buf = Vec::new();
        Header::Long(long(LongHeaderKind::Initial))
            .encode(&mut buf)
            .expect("encode");
        buf[0] &= !0x40;
        assert_eq!(Header::decode(&buf, 0), Err(Error::InvalidFixedBit));

        let mut short = Vec::new();
        Header::Short(ShortHeader {
            dcid: cid(&[1]),
            spin: false,
            reserved_bits: 0,
            key_phase: false,
            packet_number_len: 1,
            truncated_packet_number: 0,
            payload_len: 0,
        })
        .encode(&mut short)
        .expect("encode");
        short[0] &= !0x40;
        assert_eq!(Header::decode(&short, 1), Err(Error::InvalidFixedBit));
    }

    #[test]
    fn invalid_lengths_rejected() {
        let mut buf = Vec::new();
        let mut header = long(LongHeaderKind::Initial);
        header.packet_number_len = 5;
        assert_eq!(
            Header::Long(header).encode(&mut buf),
            Err(Error::InvalidPacketNumberLength(5))
        );

        let mut buf = vec![0xc0, 0, 0, 0, 1, 21];
        buf.extend_from_slice(&[0u8; 21]);
        assert_eq!(
            Header::decode(&buf, 0),
            Err(Error::InvalidConnectionIdLength(21))
        );
    }

    #[test]
    fn retry_requires_token_and_tag() {
        let header = RetryHeader {
            version: QUIC_VERSION_1,
            dcid: cid(&[]),
            scid: cid(&[]),
            token: Bytes::new(),
            integrity_tag: [0; 16],
        };
        assert_eq!(
            header.encode(&mut Vec::new()),
            Err(Error::InvalidRetryPacket)
        );

        let mut buf = Vec::new();
        let header = RetryHeader {
            token: Bytes::from_static(b"t"),
            ..header
        };
        header.encode(&mut buf).expect("encode");
        for length in 0..buf.len() {
            assert!(Header::decode(&buf[..length], 0).is_err());
        }
    }

    #[test]
    fn version_negotiation_requires_versions() {
        let header = VersionNegotiationHeader {
            dcid: cid(&[]),
            scid: cid(&[]),
            versions: Vec::new(),
        };
        assert_eq!(
            header.encode(&mut Vec::new()),
            Err(Error::InvalidVersionNegotiation)
        );

        let mut buf = Vec::new();
        Header::VersionNegotiation(VersionNegotiationHeader {
            versions: vec![QUIC_VERSION_1],
            ..header
        })
        .encode(&mut buf)
        .expect("encode");
        buf.push(0);
        assert_eq!(
            Header::decode(&buf, 0),
            Err(Error::InvalidVersionNegotiation)
        );
    }

    #[test]
    fn packet_number_length_bounds_checked() {
        let mut header = long(LongHeaderKind::Handshake);
        header.packet_number_len = 1;
        header.truncated_packet_number = 256;
        assert_eq!(
            Header::Long(header).encode(&mut Vec::new()),
            Err(Error::PacketNumberTooLarge)
        );
    }

    #[test]
    fn packet_number_offset_available_before_protection_removal() {
        for kind in [
            LongHeaderKind::Initial,
            LongHeaderKind::ZeroRtt,
            LongHeaderKind::Handshake,
        ] {
            let header = Header::Long(long(kind));
            let mut buf = Vec::new();
            let layout = header.encode(&mut buf).expect("encode").expect("protected");
            buf.extend(std::iter::repeat_n(0u8, 32));
            assert_eq!(
                Header::packet_number_offset(&buf, 0).expect("offset"),
                Some(layout.packet_number_offset)
            );
        }

        let short = Header::Short(ShortHeader {
            dcid: cid(&[1, 2, 3, 4]),
            spin: false,
            reserved_bits: 0,
            key_phase: false,
            packet_number_len: 2,
            truncated_packet_number: 1,
            payload_len: 0,
        });
        let mut buf = Vec::new();
        let layout = short.encode(&mut buf).expect("encode").expect("protected");
        assert_eq!(
            Header::packet_number_offset(&buf, 4).expect("offset"),
            Some(layout.packet_number_offset)
        );

        let retry = Header::Retry(RetryHeader {
            version: QUIC_VERSION_1,
            dcid: cid(&[]),
            scid: cid(&[]),
            token: Bytes::from_static(b"t"),
            integrity_tag: [0; 16],
        });
        let mut buf = Vec::new();
        retry.encode(&mut buf).expect("encode");
        assert_eq!(Header::packet_number_offset(&buf, 0).expect("offset"), None);
    }

    #[test]
    fn packet_type_mapping() {
        assert_eq!(LongHeaderKind::Initial.packet_type(), 0);
        assert_eq!(LongHeaderKind::ZeroRtt.packet_type(), 1);
        assert_eq!(LongHeaderKind::Handshake.packet_type(), 2);
        assert_eq!(LongHeaderKind::from_packet_type(3), None);
        assert_eq!(
            Header::Long(long(LongHeaderKind::ZeroRtt)).packet_type(),
            PacketType::ZeroRtt
        );
        assert_eq!(
            Header::VersionNegotiation(VersionNegotiationHeader {
                dcid: cid(&[]),
                scid: cid(&[]),
                versions: vec![1],
            })
            .version(),
            Some(0)
        );
    }
}
