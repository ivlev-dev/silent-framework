//! Retry-токены и политика early data (RFC 9000 §8.1.2, RFC 9001 §4.6).

use crate::cid::ConnectionId;
use crate::error::{Error, Result};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TOKEN_VERSION: u8 = 1;
const TAG_LEN: usize = 16;
const TIMESTAMP_LEN: usize = 8;
const MIN_TOKEN_LEN: usize = 1 + TIMESTAMP_LEN + 1 + TAG_LEN;

#[derive(Clone)]
pub struct RetryConfig {
    secret: [u8; 32],
    lifetime: Duration,
}

impl fmt::Debug for RetryConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RetryConfig")
            .field("lifetime", &self.lifetime)
            .finish_non_exhaustive()
    }
}

impl RetryConfig {
    pub fn new(secret: [u8; 32], lifetime: Duration) -> Self {
        Self { secret, lifetime }
    }

    pub fn random(lifetime: Duration) -> Result<Self> {
        let mut secret = [0_u8; 32];
        SystemRandom::new()
            .fill(&mut secret)
            .map_err(|_| Error::InvalidCryptoKey("не удалось получить случайный секрет"))?;
        Ok(Self::new(secret, lifetime))
    }

    pub const fn lifetime(&self) -> Duration {
        self.lifetime
    }

    pub fn manager(&self) -> RetryTokenManager {
        RetryTokenManager {
            key: hmac::Key::new(hmac::HMAC_SHA256, &self.secret),
            lifetime: self.lifetime,
        }
    }
}

pub struct RetryTokenManager {
    key: hmac::Key,
    lifetime: Duration,
}

impl fmt::Debug for RetryTokenManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RetryTokenManager")
            .field("lifetime", &self.lifetime)
            .finish_non_exhaustive()
    }
}

impl RetryTokenManager {
    pub fn generate(
        &self,
        original_dcid: &ConnectionId,
        peer: Option<&SocketAddr>,
        now: SystemTime,
    ) -> Result<Vec<u8>> {
        let timestamp = unix_seconds(now);
        let mut token = Vec::with_capacity(MIN_TOKEN_LEN + original_dcid.len());
        token.push(TOKEN_VERSION);
        token.extend_from_slice(&timestamp.to_be_bytes());
        token.push(
            u8::try_from(original_dcid.len())
                .map_err(|_| Error::InvalidConnectionIdLength(original_dcid.len()))?,
        );
        token.extend_from_slice(original_dcid.as_slice());
        let tag = self.tag(&token, peer);
        token.extend_from_slice(&tag[..TAG_LEN]);
        Ok(token)
    }

    pub fn validate(
        &self,
        token: &[u8],
        peer: Option<&SocketAddr>,
        now: SystemTime,
    ) -> Result<ConnectionId> {
        if token.len() < MIN_TOKEN_LEN {
            return Err(Error::InvalidToken);
        }
        if token[0] != TOKEN_VERSION {
            return Err(Error::InvalidToken);
        }
        let timestamp = u64::from_be_bytes(
            token[1..1 + TIMESTAMP_LEN]
                .try_into()
                .map_err(|_| Error::InvalidToken)?,
        );
        let cid_len = usize::from(token[1 + TIMESTAMP_LEN]);
        if cid_len > ConnectionId::MAX_LEN {
            return Err(Error::InvalidToken);
        }
        let body_end = 1 + TIMESTAMP_LEN + 1 + cid_len;
        let expected_len = body_end.checked_add(TAG_LEN).ok_or(Error::InvalidToken)?;
        if token.len() != expected_len {
            return Err(Error::InvalidToken);
        }
        let original_dcid = ConnectionId::from_slice(&token[2 + TIMESTAMP_LEN..body_end])
            .map_err(|_| Error::InvalidToken)?;
        let tag = self.tag(&token[..body_end], peer);
        if !constant_time_eq(&tag[..TAG_LEN], &token[body_end..]) {
            return Err(Error::InvalidToken);
        }
        let lifetime = self.lifetime.as_secs();
        if unix_seconds(now).saturating_sub(timestamp) > lifetime {
            return Err(Error::InvalidToken);
        }
        Ok(original_dcid)
    }

    fn tag(&self, body: &[u8], peer: Option<&SocketAddr>) -> [u8; 32] {
        let mut input = Vec::with_capacity(body.len() + 18);
        input.extend_from_slice(body);
        push_peer(&mut input, peer);
        let tag = hmac::sign(&self.key, &input);
        let mut output = [0_u8; 32];
        output.copy_from_slice(tag.as_ref());
        output
    }
}

fn push_peer(input: &mut Vec<u8>, peer: Option<&SocketAddr>) {
    match peer {
        Some(address) => {
            match address.ip() {
                IpAddr::V4(ip) => input.extend_from_slice(&ip.octets()),
                IpAddr::V6(ip) => input.extend_from_slice(&ip.octets()),
            }
            input.extend_from_slice(&address.port().to_be_bytes());
        }
        None => input.extend_from_slice(&[0_u8; 18]),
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

fn unix_seconds(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cid(bytes: &[u8]) -> ConnectionId {
        ConnectionId::from_slice(bytes).expect("cid")
    }

    fn address() -> SocketAddr {
        "127.0.0.1:4433".parse().expect("address")
    }

    #[test]
    fn token_roundtrip_binds_dcid_and_peer() {
        let manager = RetryConfig::new([7_u8; 32], Duration::from_secs(10)).manager();
        let odcid = cid(&[1, 2, 3, 4]);
        let now = SystemTime::now();
        let token = manager
            .generate(&odcid, Some(&address()), now)
            .expect("token");
        assert_eq!(
            manager
                .validate(&token, Some(&address()), now)
                .expect("valid"),
            odcid
        );
        let other: SocketAddr = "127.0.0.1:4434".parse().expect("address");
        assert_eq!(
            manager.validate(&token, Some(&other), now),
            Err(Error::InvalidToken)
        );
        assert_eq!(
            manager.validate(&token, None, now),
            Err(Error::InvalidToken)
        );
    }

    #[test]
    fn token_rejects_tampering_and_expiry() {
        let manager = RetryConfig::new([9_u8; 32], Duration::from_secs(5)).manager();
        let odcid = cid(&[5, 6, 7]);
        let now = SystemTime::now();
        let token = manager.generate(&odcid, None, now).expect("token");
        let mut corrupted = token.clone();
        corrupted[2] ^= 0x01;
        assert_eq!(
            manager.validate(&corrupted, None, now),
            Err(Error::InvalidToken)
        );
        assert_eq!(
            manager.validate(&token[..token.len() - 1], None, now),
            Err(Error::InvalidToken)
        );
        let later = now + Duration::from_secs(6);
        assert_eq!(
            manager.validate(&token, None, later),
            Err(Error::InvalidToken)
        );
    }

    #[test]
    fn token_rejects_unknown_version_and_long_cid() {
        let manager = RetryConfig::new([3_u8; 32], Duration::from_secs(5)).manager();
        let odcid = cid(&[1, 2]);
        let now = SystemTime::now();
        let mut token = manager.generate(&odcid, None, now).expect("token");
        token[0] = 0xff;
        assert_eq!(
            manager.validate(&token, None, now),
            Err(Error::InvalidToken)
        );
        let mut token = manager.generate(&odcid, None, now).expect("token");
        token[1 + TIMESTAMP_LEN] = 21;
        assert_eq!(
            manager.validate(&token, None, now),
            Err(Error::InvalidToken)
        );
    }

    #[test]
    fn random_config_produces_working_tokens() {
        let config = RetryConfig::random(Duration::from_secs(30)).expect("config");
        let manager = config.manager();
        let odcid = cid(&[0xaa, 0xbb]);
        let now = SystemTime::now();
        let token = manager
            .generate(&odcid, Some(&address()), now)
            .expect("token");
        assert_eq!(
            manager
                .validate(&token, Some(&address()), now)
                .expect("validate"),
            odcid
        );
    }
}
