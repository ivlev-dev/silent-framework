//! Криптослой QUIC v1: HKDF-Expand-Label, Initial secrets, AEAD и Retry tag.
//!
//! Модуль реализует RFC 9001 §5.2, §5.3 и §5.8 для Initial-пакетов:
//! вывод ключей из DCID, защиту payload AES-128-GCM и header protection
//! через [`HeaderProtectionKey`].
//!
//! [`PacketProtector::protect`] ожидает [`PacketLayout`], в котором
//! `payload_len` включает AEAD-тег, а буфер содержит ровно один пакет.
//! [`PacketProtector::unprotect`] сам восстанавливает длину Packet Number
//! из первого байта, поэтому layout можно получить до снятия защиты.

use crate::cid::ConnectionId;
use crate::error::{Error, Result};
use crate::header::{PacketLayout, RETRY_INTEGRITY_TAG_LEN};
use crate::packet_number;
use crate::protection::{Algorithm, HeaderProtectionKey};
use ring::{aead, hmac};

pub const INITIAL_SALT: [u8; 20] = [
    0x38, 0x76, 0x2c, 0xf7, 0xf5, 0x59, 0x34, 0xb3, 0x4d, 0x17, 0x9a, 0xe6, 0xa4, 0xc8, 0x0c, 0xad,
    0xcc, 0xbb, 0x7f, 0x0a,
];
pub const INITIAL_SECRET_LEN: usize = 32;
pub const KEY_LEN: usize = 16;
pub const IV_LEN: usize = 12;
pub const TAG_LEN: usize = 16;
pub const RETRY_INTEGRITY_KEY: [u8; 16] = [
    0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8, 0x4e,
];
pub const RETRY_INTEGRITY_NONCE: [u8; 12] = [
    0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb,
];

const LABEL_KEY: &str = "quic key";
const LABEL_IV: &str = "quic iv";
const LABEL_HP: &str = "quic hp";
const LABEL_CLIENT: &str = "client in";
const LABEL_SERVER: &str = "server in";
const LABEL_PREFIX: &[u8] = b"tls13 ";
const MAX_LABEL_FIELD_LEN: usize = 255;
const MAX_HKDF_BLOCKS: usize = 255;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashAlgorithm {
    Sha256,
    Sha384,
}

impl HashAlgorithm {
    pub const fn output_len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha384 => 48,
        }
    }

    fn hmac(self) -> hmac::Algorithm {
        match self {
            Self::Sha256 => hmac::HMAC_SHA256,
            Self::Sha384 => hmac::HMAC_SHA384,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Client,
    Server,
}

pub fn hkdf_extract(algorithm: HashAlgorithm, salt: &[u8], input_key_material: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(algorithm.hmac(), salt), input_key_material)
        .as_ref()
        .to_vec()
}

pub fn hkdf_expand(
    algorithm: HashAlgorithm,
    prk: &[u8],
    info: &[u8],
    len: usize,
) -> Result<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let hash_len = algorithm.output_len();
    let blocks = len.div_ceil(hash_len);
    if blocks > MAX_HKDF_BLOCKS {
        return Err(Error::Hkdf("запрошено больше 255 блоков"));
    }
    let key = hmac::Key::new(algorithm.hmac(), prk);
    let mut output = Vec::with_capacity(blocks * hash_len);
    let mut previous = Vec::new();
    for counter in 1..=blocks {
        let mut input = Vec::with_capacity(previous.len() + info.len() + 1);
        input.extend_from_slice(&previous);
        input.extend_from_slice(info);
        input.push(u8::try_from(counter).map_err(|_| Error::Hkdf("счётчик блоков"))?);
        let block = hmac::sign(&key, &input);
        previous = block.as_ref().to_vec();
        output.extend_from_slice(block.as_ref());
    }
    output.truncate(len);
    Ok(output)
}

fn hkdf_label_info(label: &str, context: &[u8], len: usize) -> Result<Vec<u8>> {
    let label = label.strip_prefix("tls13 ").unwrap_or(label);
    let label_len = LABEL_PREFIX
        .len()
        .checked_add(label.len())
        .ok_or(Error::Hkdf("длина label"))?;
    if label_len > MAX_LABEL_FIELD_LEN {
        return Err(Error::Hkdf("label длиннее 255 байт"));
    }
    if context.len() > MAX_LABEL_FIELD_LEN {
        return Err(Error::Hkdf("context длиннее 255 байт"));
    }
    let len = u16::try_from(len).map_err(|_| Error::Hkdf("длина вывода больше 65535"))?;
    let mut info = Vec::with_capacity(2 + 1 + label_len + 1 + context.len());
    info.extend_from_slice(&len.to_be_bytes());
    info.push(u8::try_from(label_len).map_err(|_| Error::Hkdf("длина label"))?);
    info.extend_from_slice(LABEL_PREFIX);
    info.extend_from_slice(label.as_bytes());
    info.push(u8::try_from(context.len()).map_err(|_| Error::Hkdf("длина context"))?);
    info.extend_from_slice(context);
    Ok(info)
}

pub fn hkdf_expand_label(
    algorithm: HashAlgorithm,
    secret: &[u8],
    label: &str,
    context: &[u8],
    len: usize,
) -> Result<Vec<u8>> {
    let info = hkdf_label_info(label, context, len)?;
    hkdf_expand(algorithm, secret, &info, len)
}

fn validate_dcid(dcid: &[u8]) -> Result<()> {
    if dcid.is_empty() || dcid.len() > ConnectionId::MAX_LEN {
        return Err(Error::InvalidConnectionIdLength(dcid.len()));
    }
    Ok(())
}

fn to_array<const N: usize>(bytes: &[u8], reason: &'static str) -> Result<[u8; N]> {
    bytes
        .try_into()
        .map_err(|_| Error::InvalidCryptoKey(reason))
}

pub fn initial_secret(dcid: &[u8]) -> Result<[u8; INITIAL_SECRET_LEN]> {
    validate_dcid(dcid)?;
    to_array(
        &hkdf_extract(HashAlgorithm::Sha256, &INITIAL_SALT, dcid),
        "неверная длина initial secret",
    )
}

fn side_initial_secret(dcid: &[u8], label: &str) -> Result<[u8; INITIAL_SECRET_LEN]> {
    let secret = initial_secret(dcid)?;
    to_array(
        &hkdf_expand_label(
            HashAlgorithm::Sha256,
            secret.as_slice(),
            label,
            &[],
            INITIAL_SECRET_LEN,
        )?,
        "неверная длина initial secret",
    )
}

pub fn client_initial_secret(dcid: &[u8]) -> Result<[u8; INITIAL_SECRET_LEN]> {
    side_initial_secret(dcid, LABEL_CLIENT)
}

pub fn server_initial_secret(dcid: &[u8]) -> Result<[u8; INITIAL_SECRET_LEN]> {
    side_initial_secret(dcid, LABEL_SERVER)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PacketKeys {
    key: [u8; KEY_LEN],
    iv: [u8; IV_LEN],
    hp: [u8; KEY_LEN],
}

impl PacketKeys {
    pub fn new(key: &[u8], iv: &[u8], hp: &[u8]) -> Result<Self> {
        Ok(Self {
            key: to_array(key, "неверная длина key")?,
            iv: to_array(iv, "неверная длина iv")?,
            hp: to_array(hp, "неверная длина hp")?,
        })
    }

    pub fn from_secret(secret: &[u8]) -> Result<Self> {
        Ok(Self {
            key: to_array(
                &hkdf_expand_label(HashAlgorithm::Sha256, secret, LABEL_KEY, &[], KEY_LEN)?,
                "неверная длина key",
            )?,
            iv: to_array(
                &hkdf_expand_label(HashAlgorithm::Sha256, secret, LABEL_IV, &[], IV_LEN)?,
                "неверная длина iv",
            )?,
            hp: to_array(
                &hkdf_expand_label(HashAlgorithm::Sha256, secret, LABEL_HP, &[], KEY_LEN)?,
                "неверная длина hp",
            )?,
        })
    }

    pub const fn key(&self) -> &[u8; KEY_LEN] {
        &self.key
    }

    pub const fn iv(&self) -> &[u8; IV_LEN] {
        &self.iv
    }

    pub const fn hp(&self) -> &[u8; KEY_LEN] {
        &self.hp
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitialKeys {
    client: PacketKeys,
    server: PacketKeys,
}

impl InitialKeys {
    pub fn derive(dcid: &[u8]) -> Result<Self> {
        Ok(Self {
            client: derive_initial(dcid, Side::Client)?,
            server: derive_initial(dcid, Side::Server)?,
        })
    }

    pub const fn client(&self) -> &PacketKeys {
        &self.client
    }

    pub const fn server(&self) -> &PacketKeys {
        &self.server
    }

    pub const fn get(&self, side: Side) -> &PacketKeys {
        match side {
            Side::Client => &self.client,
            Side::Server => &self.server,
        }
    }
}

pub fn derive_initial(dcid: &[u8], side: Side) -> Result<PacketKeys> {
    let secret = match side {
        Side::Client => client_initial_secret(dcid)?,
        Side::Server => server_initial_secret(dcid)?,
    };
    PacketKeys::from_secret(secret.as_slice())
}

fn aead_algorithm(algorithm: Algorithm) -> &'static aead::Algorithm {
    match algorithm {
        Algorithm::Aes128 => &aead::AES_128_GCM,
        Algorithm::Aes256 => &aead::AES_256_GCM,
        Algorithm::ChaCha20 => &aead::CHACHA20_POLY1305,
    }
}

fn nonce(iv: &[u8; IV_LEN], packet_number: u64) -> aead::Nonce {
    let mut value = *iv;
    for (slot, byte) in value[IV_LEN - 8..]
        .iter_mut()
        .zip(packet_number.to_be_bytes())
    {
        *slot ^= byte;
    }
    aead::Nonce::assume_unique_for_key(value)
}

pub struct AeadKey {
    algorithm: Algorithm,
    key: aead::LessSafeKey,
}

impl std::fmt::Debug for AeadKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AeadKey")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl AeadKey {
    pub fn new(algorithm: Algorithm, key: &[u8]) -> Result<Self> {
        if key.len() != algorithm.key_len() {
            return Err(Error::InvalidCryptoKey("неверная длина AEAD-ключа"));
        }
        let unbound = aead::UnboundKey::new(aead_algorithm(algorithm), key)
            .map_err(|_| Error::InvalidCryptoKey("ring отклонил AEAD-ключ"))?;
        Ok(Self {
            algorithm,
            key: aead::LessSafeKey::new(unbound),
        })
    }

    pub fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    pub fn seal(
        &self,
        iv: &[u8; IV_LEN],
        packet_number: u64,
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let mut buffer = plaintext.to_vec();
        let tag = self.seal_detached(iv, packet_number, aad, &mut buffer)?;
        buffer.extend_from_slice(tag.as_ref());
        Ok(buffer)
    }

    pub fn open(
        &self,
        iv: &[u8; IV_LEN],
        packet_number: u64,
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>> {
        let mut buffer = ciphertext.to_vec();
        let plaintext_len = self.open_in_place(iv, packet_number, aad, &mut buffer)?;
        buffer.truncate(plaintext_len);
        Ok(buffer)
    }

    fn seal_detached(
        &self,
        iv: &[u8; IV_LEN],
        packet_number: u64,
        aad: &[u8],
        buffer: &mut [u8],
    ) -> Result<aead::Tag> {
        self.key
            .seal_in_place_separate_tag(nonce(iv, packet_number), aead::Aad::from(aad), buffer)
            .map_err(|_| Error::EncryptionFailed)
    }

    fn open_in_place(
        &self,
        iv: &[u8; IV_LEN],
        packet_number: u64,
        aad: &[u8],
        buffer: &mut [u8],
    ) -> Result<usize> {
        let plaintext = self
            .key
            .open_in_place(nonce(iv, packet_number), aead::Aad::from(aad), buffer)
            .map_err(|_| Error::DecryptionFailed)?;
        Ok(plaintext.len())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unprotected {
    pub packet_number: u64,
    pub layout: PacketLayout,
    pub plaintext_len: usize,
}

impl Unprotected {
    pub fn plaintext<'a>(&self, packet: &'a [u8]) -> Result<&'a [u8]> {
        let end = self
            .layout
            .payload_offset
            .checked_add(self.plaintext_len)
            .ok_or(Error::LengthExceedsPacket)?;
        packet
            .get(self.layout.payload_offset..end)
            .ok_or(Error::LengthExceedsPacket)
    }
}

#[derive(Debug)]
pub struct PacketProtector {
    aead: AeadKey,
    iv: [u8; IV_LEN],
    hp: HeaderProtectionKey,
}

impl PacketProtector {
    pub fn new(keys: &PacketKeys) -> Result<Self> {
        Ok(Self {
            aead: AeadKey::new(Algorithm::Aes128, keys.key())?,
            iv: *keys.iv(),
            hp: HeaderProtectionKey::new(Algorithm::Aes128, keys.hp())?,
        })
    }

    pub fn protect(
        &self,
        packet: &mut Vec<u8>,
        layout: PacketLayout,
        packet_number: u64,
    ) -> Result<()> {
        let protected_len = layout
            .payload_len
            .ok_or(Error::InvalidPacketLength("у layout нет длины payload"))?;
        let plaintext_len = protected_len
            .checked_sub(TAG_LEN)
            .ok_or(Error::InvalidPacketLength("payload короче AEAD-тега"))?;
        let payload_offset = layout.payload_offset;
        let expected = payload_offset
            .checked_add(plaintext_len)
            .ok_or(Error::LengthExceedsPacket)?;
        if packet.len() != expected {
            return Err(Error::LengthExceedsPacket);
        }
        let encoded_len = packet.first().map(|first| (first & 0x03) + 1);
        if encoded_len != Some(layout.packet_number_len) {
            return Err(Error::InvalidHeaderProtection(
                "длина packet number не совпадает с заголовком",
            ));
        }
        let (header, payload) = packet.split_at_mut(payload_offset);
        let tag = self
            .aead
            .seal_detached(&self.iv, packet_number, header, payload)?;
        packet.extend_from_slice(tag.as_ref());
        self.hp.protect(packet, layout)
    }

    pub fn unprotect(
        &self,
        packet: &mut [u8],
        layout: PacketLayout,
        largest_packet_number: u64,
    ) -> Result<Unprotected> {
        let layout = self.remove_header_protection(packet, layout)?;
        let payload_offset = layout.payload_offset;
        let protected_len = layout
            .payload_len
            .ok_or(Error::InvalidPacketLength("у layout нет длины payload"))?;
        let (header, payload) = packet.split_at_mut(payload_offset);
        let truncated = packet_number::read(
            header
                .get(layout.packet_number_offset..)
                .ok_or(Error::UnexpectedEnd)?,
            layout.packet_number_len,
        )?;
        let packet_number =
            packet_number::decode(largest_packet_number, truncated, layout.packet_number_len)?;
        let payload = payload
            .get_mut(..protected_len)
            .ok_or(Error::LengthExceedsPacket)?;
        let plaintext_len = self
            .aead
            .open_in_place(&self.iv, packet_number, header, payload)?;
        Ok(Unprotected {
            packet_number,
            layout: PacketLayout {
                packet_number_offset: layout.packet_number_offset,
                packet_number_len: layout.packet_number_len,
                payload_offset,
                payload_len: Some(plaintext_len),
            },
            plaintext_len,
        })
    }

    fn remove_header_protection(
        &self,
        packet: &mut [u8],
        layout: PacketLayout,
    ) -> Result<PacketLayout> {
        let sample = self.hp.sample(packet, layout)?.to_vec();
        let mask = self.hp.mask(&sample)?;
        let first = packet.first_mut().ok_or(Error::UnexpectedEnd)?;
        let is_long = *first & 0x80 != 0;
        *first ^= mask[0] & if is_long { 0x0f } else { 0x1f };
        let packet_number_len = (*first & 0x03) + 1;
        let number_start = layout.packet_number_offset;
        let number_end = number_start
            .checked_add(usize::from(packet_number_len))
            .ok_or(Error::LengthExceedsPacket)?;
        let number =
            packet
                .get_mut(number_start..number_end)
                .ok_or(Error::InvalidHeaderProtection(
                    "packet number выходит за границы пакета",
                ))?;
        for (index, byte) in number.iter_mut().enumerate() {
            *byte ^= mask[index + 1];
        }
        let protected_len = if is_long {
            let declared = usize::from(layout.packet_number_len)
                .checked_add(
                    layout
                        .payload_len
                        .ok_or(Error::InvalidPacketLength("у layout нет длины payload"))?,
                )
                .ok_or(Error::LengthExceedsPacket)?;
            declared
                .checked_sub(usize::from(packet_number_len))
                .ok_or(Error::InvalidPacketLength("length меньше packet number"))?
        } else {
            packet
                .len()
                .checked_sub(number_end)
                .ok_or(Error::LengthExceedsPacket)?
        };
        if protected_len < TAG_LEN {
            return Err(Error::InvalidPacketLength("payload короче AEAD-тега"));
        }
        let total = number_end
            .checked_add(protected_len)
            .ok_or(Error::LengthExceedsPacket)?;
        if total > packet.len() {
            return Err(Error::LengthExceedsPacket);
        }
        Ok(PacketLayout {
            packet_number_offset: number_start,
            packet_number_len,
            payload_offset: number_end,
            payload_len: Some(protected_len),
        })
    }
}

pub fn retry_tag(odcid: &[u8], retry_packet: &[u8]) -> Result<[u8; RETRY_INTEGRITY_TAG_LEN]> {
    if odcid.len() > ConnectionId::MAX_LEN {
        return Err(Error::InvalidConnectionIdLength(odcid.len()));
    }
    if retry_packet.is_empty() {
        return Err(Error::InvalidRetryPacket);
    }
    let mut pseudo_packet = Vec::with_capacity(1 + odcid.len() + retry_packet.len());
    pseudo_packet.push(
        u8::try_from(odcid.len()).map_err(|_| Error::InvalidConnectionIdLength(odcid.len()))?,
    );
    pseudo_packet.extend_from_slice(odcid);
    pseudo_packet.extend_from_slice(retry_packet);
    let key = AeadKey::new(Algorithm::Aes128, &RETRY_INTEGRITY_KEY)?;
    let tag = key.seal(&RETRY_INTEGRITY_NONCE, 0, &pseudo_packet, &[])?;
    tag.as_slice()
        .try_into()
        .map_err(|_| Error::InvalidRetryTag)
}

pub fn verify_retry_tag(odcid: &[u8], retry_packet: &[u8]) -> Result<()> {
    let tag_offset = retry_packet
        .len()
        .checked_sub(RETRY_INTEGRITY_TAG_LEN)
        .ok_or(Error::InvalidRetryPacket)?;
    let (packet, tag) = retry_packet.split_at(tag_offset);
    let expected = retry_tag(odcid, packet)?;
    if constant_time_eq(&expected, tag) {
        Ok(())
    } else {
        Err(Error::InvalidRetryTag)
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (left, right) in left.iter().zip(right) {
        difference |= left ^ right;
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::Header;

    const DCID: &str = "8394c8f03e515708";
    const CLIENT_PAYLOAD: &str = "
        060040f1010000ed0303ebf8fa56f12939b9584a3896472ec40bb863cfd3e868
        04fe3a47f06a2b69484c00000413011302010000c000000010000e00000b6578
        616d706c652e636f6dff01000100000a00080006001d00170018001000070005
        04616c706e000500050100000000003300260024001d00209370b2c9caa47fba
        baf4559fedba753de171fa71f50f1ce15d43e994ec74d748002b000302030400
        0d0010000e0403050306030203080408050806002d00020101001c0002400100
        3900320408ffffffffffffffff05048000ffff07048000ffff08011001048000
        75300901100f088394c8f03e51570806048000ffff
    ";
    const CLIENT_PACKET: &str = "
        c000000001088394c8f03e5157080000449e7b9aec34d1b1c98dd7689fb8ec11
        d242b123dc9bd8bab936b47d92ec356c0bab7df5976d27cd449f63300099f399
        1c260ec4c60d17b31f8429157bb35a1282a643a8d2262cad67500cadb8e7378c
        8eb7539ec4d4905fed1bee1fc8aafba17c750e2c7ace01e6005f80fcb7df6212
        30c83711b39343fa028cea7f7fb5ff89eac2308249a02252155e2347b63d58c5
        457afd84d05dfffdb20392844ae812154682e9cf012f9021a6f0be17ddd0c208
        4dce25ff9b06cde535d0f920a2db1bf362c23e596d11a4f5a6cf3948838a3aec
        4e15daf8500a6ef69ec4e3feb6b1d98e610ac8b7ec3faf6ad760b7bad1db4ba3
        485e8a94dc250ae3fdb41ed15fb6a8e5eba0fc3dd60bc8e30c5c4287e53805db
        059ae0648db2f64264ed5e39be2e20d82df566da8dd5998ccabdae053060ae6c
        7b4378e846d29f37ed7b4ea9ec5d82e7961b7f25a9323851f681d582363aa5f8
        9937f5a67258bf63ad6f1a0b1d96dbd4faddfcefc5266ba6611722395c906556
        be52afe3f565636ad1b17d508b73d8743eeb524be22b3dcbc2c7468d54119c74
        68449a13d8e3b95811a198f3491de3e7fe942b330407abf82a4ed7c1b311663a
        c69890f4157015853d91e923037c227a33cdd5ec281ca3f79c44546b9d90ca00
        f064c99e3dd97911d39fe9c5d0b23a229a234cb36186c4819e8b9c5927726632
        291d6a418211cc2962e20fe47feb3edf330f2c603a9d48c0fcb5699dbfe58964
        25c5bac4aee82e57a85aaf4e2513e4f05796b07ba2ee47d80506f8d2c25e50fd
        14de71e6c418559302f939b0e1abd576f279c4b2e0feb85c1f28ff18f58891ff
        ef132eef2fa09346aee33c28eb130ff28f5b766953334113211996d20011a198
        e3fc433f9f2541010ae17c1bf202580f6047472fb36857fe843b19f5984009dd
        c324044e847a4f4a0ab34f719595de37252d6235365e9b84392b061085349d73
        203a4a13e96f5432ec0fd4a1ee65accdd5e3904df54c1da510b0ff20dcc0c77f
        cb2c0e0eb605cb0504db87632cf3d8b4dae6e705769d1de354270123cb11450e
        fc60ac47683d7b8d0f811365565fd98c4c8eb936bcab8d069fc33bd801b03ade
        a2e1fbc5aa463d08ca19896d2bf59a071b851e6c239052172f296bfb5e724047
        90a2181014f3b94a4e97d117b438130368cc39dbb2d198065ae3986547926cd2
        162f40a29f0c3c8745c0f50fba3852e566d44575c29d39a03f0cda721984b6f4
        40591f355e12d439ff150aab7613499dbd49adabc8676eef023b15b65bfc5ca0
        6948109f23f350db82123535eb8a7433bdabcb909271a6ecbcb58b936a88cd4e
        8f2e6ff5800175f113253d8fa9ca8885c2f552e657dc603f252e1a8e308f76f0
        be79e2fb8f5d5fbbe2e30ecadd220723c8c0aea8078cdfcb3868263ff8f09400
        54da48781893a7e49ad5aff4af300cd804a6b6279ab3ff3afb64491c85194aab
        760d58a606654f9f4400e8b38591356fbf6425aca26dc85244259ff2b19c41b9
        f96f3ca9ec1dde434da7d2d392b905ddf3d1f9af93d1af5950bd493f5aa731b4
        056df31bd267b6b90a079831aaf579be0a39013137aac6d404f518cfd4684064
        7e78bfe706ca4cf5e9c5453e9f7cfd2b8b4c8d169a44e55c88d4a9a7f9474241
        e221af44860018ab0856972e194cd934
    ";
    const SERVER_PAYLOAD: &str = "
        02000000000600405a020000560303eefce7f7b37ba1d1632e96677825ddf739
        88cfc79825df566dc5430b9a045a1200130100002e00330024001d00209d3c94
        0d89690b84d08a60993c144eca684d1081287c834d5311bcf32bb9da1a002b00
        020304
    ";
    const SERVER_PACKET: &str = "
        cf000000010008f067a5502a4262b5004075c0d95a482cd0991cd25b0aac406a
        5816b6394100f37a1c69797554780bb38cc5a99f5ede4cf73c3ec2493a1839b3
        dbcba3f6ea46c5b7684df3548e7ddeb9c3bf9c73cc3f3bded74b562bfb19fb84
        022f8ef4cdd93795d77d06edbb7aaf2f58891850abbdca3d20398c276456cbc4
        2158407dd074ee
    ";
    const RETRY_PACKET: &str = "
        ff000000010008f067a5502a4262b5746f6b656e04a265ba2eff4d829058fb3f
        0f2496ba
    ";

    fn hex(text: &str) -> Vec<u8> {
        let clean: String = text.split_whitespace().collect();
        assert_eq!(clean.len() % 2, 0);
        (0..clean.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&clean[index..index + 2], 16).expect("hex"))
            .collect()
    }

    fn layout_of(packet: &[u8]) -> PacketLayout {
        Header::decode(packet, 0)
            .expect("decode")
            .layout
            .expect("layout")
    }

    #[test]
    fn hkdf_label_info_matches_rfc_vectors() {
        let vectors = [
            ("client in", "00200f746c73313320636c69656e7420696e00"),
            ("server in", "00200f746c7331332073657276657220696e00"),
            ("quic key", "00100e746c7331332071756963206b657900"),
            ("quic iv", "000c0d746c733133207175696320697600"),
            ("quic hp", "00100d746c733133207175696320687000"),
        ];
        let lengths = [32, 32, 16, 12, 16];
        for ((label, info), len) in vectors.into_iter().zip(lengths) {
            assert_eq!(hkdf_label_info(label, &[], len).expect("info"), hex(info));
        }
        assert_eq!(
            hkdf_label_info("tls13 quic key", &[], 16).expect("info"),
            hkdf_label_info("quic key", &[], 16).expect("info")
        );
    }

    #[test]
    fn initial_secrets_match_rfc9001() {
        let dcid = hex(DCID);
        assert_eq!(
            initial_secret(&dcid).expect("secret").as_slice(),
            hex("7db5df06e7a69e432496adedb00851923595221596ae2ae9fb8115c1e9ed0a44").as_slice()
        );
        assert_eq!(
            client_initial_secret(&dcid).expect("client").as_slice(),
            hex("c00cf151ca5be075ed0ebfb5c80323c42d6b7db67881289af4008f1f6c357aea").as_slice()
        );
        assert_eq!(
            server_initial_secret(&dcid).expect("server").as_slice(),
            hex("3c199828fd139efd216c155ad844cc81fb82fa8d7446fa7d78be803acdda951b").as_slice()
        );
    }

    #[test]
    fn initial_keys_match_rfc9001() {
        let keys = InitialKeys::derive(&hex(DCID)).expect("keys");
        assert_eq!(
            keys.client().key().as_slice(),
            hex("1f369613dd76d5467730efcbe3b1a22d").as_slice()
        );
        assert_eq!(
            keys.client().iv().as_slice(),
            hex("fa044b2f42a3fd3b46fb255c").as_slice()
        );
        assert_eq!(
            keys.client().hp().as_slice(),
            hex("9f50449e04a0e810283a1e9933adedd2").as_slice()
        );
        assert_eq!(
            keys.server().key().as_slice(),
            hex("cf3a5331653c364c88f0f379b6067e37").as_slice()
        );
        assert_eq!(
            keys.server().iv().as_slice(),
            hex("0ac1493ca1905853b0bba03e").as_slice()
        );
        assert_eq!(
            keys.server().hp().as_slice(),
            hex("c206b8d9b9f0f37644430b490eeaa314").as_slice()
        );
        assert_eq!(
            derive_initial(&hex(DCID), Side::Client).expect("client"),
            keys.client().clone()
        );
        assert_eq!(
            derive_initial(&hex(DCID), Side::Server).expect("server"),
            keys.server().clone()
        );
        assert_eq!(keys.get(Side::Client), keys.client());
        assert!(PacketKeys::new(&[0; 16], &[0; 12], &[0; 16]).is_ok());
        assert!(PacketKeys::new(&[0; 15], &[0; 12], &[0; 16]).is_err());
    }

    #[test]
    fn hkdf_expand_rejects_oversized_output() {
        assert!(matches!(
            hkdf_expand(HashAlgorithm::Sha256, &[0; 32], &[], 255 * 32 + 1),
            Err(Error::Hkdf(_))
        ));
        assert!(matches!(
            hkdf_expand_label(HashAlgorithm::Sha256, &[0; 32], &"a".repeat(250), &[], 16),
            Err(Error::Hkdf(_))
        ));
        assert!(matches!(
            hkdf_expand_label(HashAlgorithm::Sha256, &[0; 32], "key", &[0; 256], 16),
            Err(Error::Hkdf(_))
        ));
        assert_eq!(
            hkdf_expand(HashAlgorithm::Sha384, &[0; 48], b"info", 48)
                .expect("expand")
                .len(),
            48
        );
    }

    #[test]
    fn header_protection_vector_matches_rfc9001() {
        let keys = derive_initial(&hex(DCID), Side::Client).expect("keys");
        let hp = HeaderProtectionKey::new(Algorithm::Aes128, keys.hp()).expect("hp");
        let sample = hex("d1b1c98dd7689fb8ec11d242b123dc9b");
        assert_eq!(
            hp.mask(&sample).expect("mask"),
            [0x43, 0x7b, 0x9a, 0xec, 0x36]
        );
        let packet = hex(CLIENT_PACKET);
        let layout = layout_of(&packet);
        assert_eq!(hp.sample(&packet, layout).expect("sample"), sample);
    }

    #[test]
    fn unprotects_rfc9001_client_initial() {
        let keys = InitialKeys::derive(&hex(DCID)).expect("keys");
        let protector = PacketProtector::new(keys.client()).expect("protector");
        let original = hex(CLIENT_PACKET);
        let mut packet = original.clone();
        let layout = layout_of(&packet);
        let unprotected = protector
            .unprotect(&mut packet, layout, 0)
            .expect("unprotect");
        assert_eq!(unprotected.packet_number, 2);
        assert_eq!(unprotected.plaintext_len, 1_162);
        let mut expected_payload = hex(CLIENT_PAYLOAD);
        expected_payload.resize(1_162, 0);
        assert_eq!(
            unprotected.plaintext(&packet).expect("plaintext"),
            expected_payload.as_slice()
        );
        assert_eq!(
            &packet[..22],
            hex("c300000001088394c8f03e5157080000449e00000002").as_slice()
        );
        packet.truncate(unprotected.layout.payload_offset + unprotected.plaintext_len);
        protector
            .protect(
                &mut packet,
                PacketLayout {
                    payload_len: Some(unprotected.plaintext_len + TAG_LEN),
                    ..unprotected.layout
                },
                unprotected.packet_number,
            )
            .expect("protect");
        assert_eq!(packet, original);
    }

    #[test]
    fn unprotects_rfc9001_server_initial() {
        let keys = InitialKeys::derive(&hex(DCID)).expect("keys");
        let protector = PacketProtector::new(keys.server()).expect("protector");
        let original = hex(SERVER_PACKET);
        let mut packet = original.clone();
        let layout = layout_of(&packet);
        let unprotected = protector
            .unprotect(&mut packet, layout, 0)
            .expect("unprotect");
        assert_eq!(unprotected.packet_number, 1);
        assert_eq!(
            unprotected.plaintext(&packet).expect("plaintext"),
            hex(SERVER_PAYLOAD).as_slice()
        );
        packet.truncate(unprotected.layout.payload_offset + unprotected.plaintext_len);
        protector
            .protect(
                &mut packet,
                PacketLayout {
                    payload_len: Some(unprotected.plaintext_len + TAG_LEN),
                    ..unprotected.layout
                },
                unprotected.packet_number,
            )
            .expect("protect");
        assert_eq!(packet, original);
    }

    #[test]
    fn rejects_tampered_packets() {
        let keys = InitialKeys::derive(&hex(DCID)).expect("keys");
        let protector = PacketProtector::new(keys.client()).expect("protector");
        let mut packet = hex(CLIENT_PACKET);
        let layout = layout_of(&packet);
        packet[100] ^= 0x80;
        assert!(matches!(
            protector.unprotect(&mut packet, layout, 0),
            Err(Error::DecryptionFailed)
        ));

        let mut packet = hex(CLIENT_PACKET);
        let layout = layout_of(&packet);
        let tag_end = packet.len();
        let layout = PacketLayout {
            payload_len: Some(tag_end - layout.payload_offset),
            ..layout
        };
        *packet.last_mut().expect("last") ^= 0x01;
        assert!(matches!(
            protector.unprotect(&mut packet, layout, 0),
            Err(Error::DecryptionFailed)
        ));

        let server = PacketProtector::new(keys.server()).expect("protector");
        let mut packet = hex(CLIENT_PACKET);
        let layout = layout_of(&packet);
        assert!(matches!(
            server.unprotect(&mut packet, layout, 0),
            Err(Error::DecryptionFailed)
        ));
    }

    #[test]
    fn rejects_bad_protect_layout() {
        let keys = InitialKeys::derive(&hex(DCID)).expect("keys");
        let protector = PacketProtector::new(keys.client()).expect("protector");
        let mut packet = vec![0xc0, 0, 0, 0, 1, 0, 0, 0, 1, 0];
        packet.extend_from_slice(&[0u8; 16]);
        let layout = PacketLayout {
            packet_number_offset: 8,
            packet_number_len: 1,
            payload_offset: 9,
            payload_len: Some(8),
        };
        assert!(matches!(
            protector.protect(&mut packet, layout, 0),
            Err(Error::InvalidPacketLength(_))
        ));
        let layout = PacketLayout {
            payload_len: Some(32),
            ..layout
        };
        assert!(matches!(
            protector.protect(&mut packet, layout, 0),
            Err(Error::LengthExceedsPacket)
        ));
    }

    #[test]
    fn aead_roundtrip_and_authentication() {
        let key = AeadKey::new(Algorithm::Aes128, &[7_u8; 16]).expect("key");
        let iv = [3_u8; IV_LEN];
        let sealed = key.seal(&iv, 42, b"header", b"payload").expect("seal");
        assert_eq!(sealed.len(), b"payload".len() + TAG_LEN);
        assert_eq!(
            key.open(&iv, 42, b"header", &sealed).expect("open"),
            b"payload".as_slice()
        );
        assert!(matches!(
            key.open(&iv, 43, b"header", &sealed),
            Err(Error::DecryptionFailed)
        ));
        assert!(matches!(
            key.open(&iv, 42, b"other", &sealed),
            Err(Error::DecryptionFailed)
        ));
        assert!(matches!(
            AeadKey::new(Algorithm::Aes128, &[0; 15]),
            Err(Error::InvalidCryptoKey(_))
        ));
    }

    #[test]
    fn initial_secret_rejects_bad_dcid() {
        assert!(matches!(
            initial_secret(&[]),
            Err(Error::InvalidConnectionIdLength(0))
        ));
        assert!(matches!(
            initial_secret(&[0; 21]),
            Err(Error::InvalidConnectionIdLength(21))
        ));
    }

    #[test]
    fn retry_tag_matches_rfc9001() {
        let retry = hex(RETRY_PACKET);
        let tag_offset = retry.len() - RETRY_INTEGRITY_TAG_LEN;
        let odcid = hex(DCID);
        assert_eq!(
            retry_tag(&odcid, &retry[..tag_offset])
                .expect("tag")
                .as_slice(),
            hex("04a265ba2eff4d829058fb3f0f2496ba").as_slice()
        );
        verify_retry_tag(&odcid, &retry).expect("verify");
        let mut corrupted = retry.clone();
        corrupted[tag_offset] ^= 0x01;
        assert!(matches!(
            verify_retry_tag(&odcid, &corrupted),
            Err(Error::InvalidRetryTag)
        ));
        assert!(matches!(
            verify_retry_tag(&odcid, &retry[..RETRY_INTEGRITY_TAG_LEN - 1]),
            Err(Error::InvalidRetryPacket)
        ));
        assert!(matches!(
            retry_tag(&[0; 21], &retry[..tag_offset]),
            Err(Error::InvalidConnectionIdLength(21))
        ));
        assert!(matches!(
            retry_tag(&odcid, &[]),
            Err(Error::InvalidRetryPacket)
        ));
    }

    #[test]
    fn plaintext_accessor_checks_bounds() {
        let unprotected = Unprotected {
            packet_number: 0,
            layout: PacketLayout {
                packet_number_offset: 0,
                packet_number_len: 1,
                payload_offset: 4,
                payload_len: Some(8),
            },
            plaintext_len: 8,
        };
        assert_eq!(unprotected.plaintext(&[0; 12]).expect("plaintext"), &[0; 8]);
        assert!(unprotected.plaintext(&[0; 8]).is_err());
    }
}
