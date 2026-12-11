use crate::error::{Error, Result};
use crate::header::PacketLayout;
use ring::aead;

pub const SAMPLE_LEN: usize = 16;
pub const MASK_LEN: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    Aes128,
    Aes256,
    ChaCha20,
}

impl Algorithm {
    pub const fn key_len(self) -> usize {
        match self {
            Self::Aes128 => 16,
            Self::Aes256 | Self::ChaCha20 => 32,
        }
    }

    fn ring(self) -> &'static aead::quic::Algorithm {
        match self {
            Self::Aes128 => &aead::quic::AES_128,
            Self::Aes256 => &aead::quic::AES_256,
            Self::ChaCha20 => &aead::quic::CHACHA20,
        }
    }
}

pub struct HeaderProtectionKey {
    key: aead::quic::HeaderProtectionKey,
    algorithm: Algorithm,
}

impl std::fmt::Debug for HeaderProtectionKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeaderProtectionKey")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl HeaderProtectionKey {
    pub fn new(algorithm: Algorithm, key: &[u8]) -> Result<Self> {
        if key.len() != algorithm.key_len() {
            return Err(Error::InvalidHeaderProtection(
                "неверная длина ключа header protection",
            ));
        }
        let key = aead::quic::HeaderProtectionKey::new(algorithm.ring(), key)
            .map_err(|_| Error::InvalidHeaderProtection("ring отклонил ключ"))?;
        Ok(Self { key, algorithm })
    }

    pub fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    pub fn mask(&self, sample: &[u8]) -> Result<[u8; MASK_LEN]> {
        if sample.len() != SAMPLE_LEN {
            return Err(Error::InvalidHeaderProtection(
                "sample должен быть длиной 16 байт",
            ));
        }
        self.key
            .new_mask(sample)
            .map_err(|_| Error::InvalidHeaderProtection("ring не смог построить mask"))
    }

    pub fn protect(&self, packet: &mut [u8], layout: PacketLayout) -> Result<()> {
        self.apply(packet, layout)
    }

    pub fn unprotect(&self, packet: &mut [u8], layout: PacketLayout) -> Result<()> {
        self.apply(packet, layout)
    }

    pub fn sample<'a>(&self, packet: &'a [u8], layout: PacketLayout) -> Result<&'a [u8]> {
        let start = layout.header_protection_sample_offset();
        let end = start.checked_add(SAMPLE_LEN).ok_or(Error::UnexpectedEnd)?;
        packet.get(start..end).ok_or(Error::InvalidHeaderProtection(
            "пакет короче header protection sample",
        ))
    }

    fn apply(&self, packet: &mut [u8], layout: PacketLayout) -> Result<()> {
        if !(1..=4).contains(&layout.packet_number_len) {
            return Err(Error::InvalidPacketNumberLength(layout.packet_number_len));
        }
        let sample = self.sample(packet, layout)?.to_vec();
        let mask = self.mask(&sample)?;
        let first = packet
            .first_mut()
            .ok_or(Error::InvalidHeaderProtection("пустой пакет"))?;
        let first_mask = if *first & 0x80 != 0 { 0x0f } else { 0x1f };
        *first ^= mask[0] & first_mask;
        let number_start = layout.packet_number_offset;
        let number_end = number_start
            .checked_add(usize::from(layout.packet_number_len))
            .ok_or(Error::UnexpectedEnd)?;
        let number =
            packet
                .get_mut(number_start..number_end)
                .ok_or(Error::InvalidHeaderProtection(
                    "packet number выходит за границы пакета",
                ))?;
        for (index, byte) in number.iter_mut().enumerate() {
            *byte ^= mask[index + 1];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(packet_number_offset: usize, packet_number_len: u8) -> PacketLayout {
        PacketLayout {
            packet_number_offset,
            packet_number_len,
            payload_offset: packet_number_offset + usize::from(packet_number_len),
            payload_len: None,
        }
    }

    #[test]
    fn protect_and_unprotect_roundtrip_long_header() {
        let key = HeaderProtectionKey::new(Algorithm::Aes128, &[7_u8; 16]).unwrap();
        let mut packet = vec![0xc0, 0, 0, 0, 1, 0xaa, 0xbb, 0xcc];
        packet.extend_from_slice(&[0x11; 32]);
        let before = packet.clone();
        let layout = layout(6, 2);
        key.protect(&mut packet, layout).unwrap();
        assert_ne!(packet, before);
        key.unprotect(&mut packet, layout).unwrap();
        assert_eq!(packet, before);
    }

    #[test]
    fn protect_and_unprotect_roundtrip_short_header() {
        let key = HeaderProtectionKey::new(Algorithm::ChaCha20, &[9_u8; 32]).unwrap();
        let mut packet = vec![0x40, 0xaa, 0xbb, 0xcc];
        packet.extend_from_slice(&[0x22; 32]);
        let before = packet.clone();
        let layout = layout(2, 2);
        key.protect(&mut packet, layout).unwrap();
        key.unprotect(&mut packet, layout).unwrap();
        assert_eq!(packet, before);
    }

    #[test]
    fn rejects_wrong_key_length() {
        let error = HeaderProtectionKey::new(Algorithm::Aes256, &[0_u8; 16]).unwrap_err();
        assert!(matches!(error, Error::InvalidHeaderProtection(_)));
    }

    #[test]
    fn rejects_short_sample() {
        let key = HeaderProtectionKey::new(Algorithm::Aes128, &[0_u8; 16]).unwrap();
        let error = key.mask(&[0_u8; 8]).unwrap_err();
        assert!(matches!(error, Error::InvalidHeaderProtection(_)));
    }

    #[test]
    fn rejects_packet_shorter_than_sample() {
        let key = HeaderProtectionKey::new(Algorithm::Aes128, &[0_u8; 16]).unwrap();
        let mut packet = vec![0xc0, 0, 0, 0, 1, 0, 0];
        let error = key.protect(&mut packet, layout(5, 2)).unwrap_err();
        assert!(matches!(error, Error::InvalidHeaderProtection(_)));
    }
}
