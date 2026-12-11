//! Сетевой путь, PATH_CHALLENGE и anti-amplification (RFC 9000 §9).
//!
//! Автоматический переход на preferred address (RFC 9000 §9.6) не выполняется:
//! sans-io слой не знает локальный адрес и маршрут. Transport parameters с
//! `preferred_address` доступны через [`crate::TransportParameters`], транспорт
//! может инициировать переход через [`crate::Connection::probe_path`].

use std::net::SocketAddr;
use std::time::{Duration, Instant};

pub const PATH_CHALLENGE_LEN: usize = 8;
pub const AMPLIFICATION_FACTOR: u64 = 3;
pub const PATH_PROBE_PTO_MULTIPLIER: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetworkPath {
    pub local: Option<SocketAddr>,
    pub remote: SocketAddr,
}

impl NetworkPath {
    pub const fn new(remote: SocketAddr) -> Self {
        Self {
            local: None,
            remote,
        }
    }

    pub const fn with_local(local: SocketAddr, remote: SocketAddr) -> Self {
        Self {
            local: Some(local),
            remote,
        }
    }

    pub const fn remote(&self) -> SocketAddr {
        self.remote
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathState {
    network: NetworkPath,
    validated: bool,
    challenge: Option<[u8; PATH_CHALLENGE_LEN]>,
    challenge_pending: bool,
    challenge_sent_at: Option<Instant>,
    started_at: Instant,
    bytes_sent: u64,
    bytes_received: u64,
}

impl PathState {
    pub fn new(network: NetworkPath, validated: bool, now: Instant) -> Self {
        Self {
            network,
            validated,
            challenge: None,
            challenge_pending: false,
            challenge_sent_at: None,
            started_at: now,
            bytes_sent: 0,
            bytes_received: 0,
        }
    }

    pub const fn network(&self) -> NetworkPath {
        self.network
    }

    pub const fn remote(&self) -> SocketAddr {
        self.network.remote()
    }

    pub const fn local(&self) -> Option<SocketAddr> {
        self.network.local
    }

    pub fn set_local(&mut self, local: Option<SocketAddr>) {
        self.network.local = local;
    }

    pub const fn validated(&self) -> bool {
        self.validated
    }

    pub fn set_validated(&mut self) {
        self.validated = true;
    }

    pub const fn bytes_sent(&self) -> u64 {
        self.bytes_sent
    }

    pub const fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    pub fn record_sent(&mut self, bytes: u64) {
        self.bytes_sent = self.bytes_sent.saturating_add(bytes);
    }

    pub fn record_received(&mut self, bytes: u64) {
        self.bytes_received = self.bytes_received.saturating_add(bytes);
    }

    pub fn set_challenge(&mut self, now: Instant, data: [u8; PATH_CHALLENGE_LEN]) {
        self.challenge = Some(data);
        self.challenge_pending = true;
        self.challenge_sent_at = None;
        self.started_at = now;
    }

    pub const fn challenge(&self) -> Option<[u8; PATH_CHALLENGE_LEN]> {
        self.challenge
    }

    pub const fn challenge_sent_at(&self) -> Option<Instant> {
        self.challenge_sent_at
    }

    pub const fn started_at(&self) -> Instant {
        self.started_at
    }

    pub const fn pending_challenge(&self) -> Option<[u8; PATH_CHALLENGE_LEN]> {
        if self.challenge_pending {
            self.challenge
        } else {
            None
        }
    }

    pub fn mark_challenge_sent(&mut self, now: Instant) {
        self.challenge_pending = false;
        self.challenge_sent_at = Some(now);
    }

    pub fn clear_challenge(&mut self) {
        self.challenge = None;
        self.challenge_pending = false;
        self.challenge_sent_at = None;
    }

    pub fn deadline(&self, pto: Duration) -> Option<Instant> {
        if self.validated || self.challenge.is_none() {
            return None;
        }
        let base = self.challenge_sent_at.unwrap_or(self.started_at);
        let timeout = pto.checked_mul(PATH_PROBE_PTO_MULTIPLIER)?;
        base.checked_add(timeout)
    }

    pub fn amplification_blocked(&self, additional: u64) -> bool {
        !self.validated
            && self.bytes_sent.saturating_add(additional)
                > self.bytes_received.saturating_mul(AMPLIFICATION_FACTOR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn challenge_deadline_uses_three_pto_and_sent_time() {
        let now = Instant::now();
        let mut path = PathState::new(NetworkPath::new(address(1)), false, now);
        let pto = Duration::from_millis(100);
        assert_eq!(path.deadline(pto), None);
        path.set_challenge(now, [7; 8]);
        assert_eq!(path.deadline(pto), Some(now + Duration::from_millis(300)));
        path.mark_challenge_sent(now + Duration::from_millis(5));
        assert_eq!(path.deadline(pto), Some(now + Duration::from_millis(305)));
        path.set_validated();
        assert_eq!(path.deadline(pto), None);
    }

    #[test]
    fn amplification_is_three_times_received_until_validated() {
        let mut path = PathState::new(NetworkPath::new(address(1)), false, Instant::now());
        path.record_received(100);
        assert!(!path.amplification_blocked(200));
        assert!(path.amplification_blocked(301));
        path.record_sent(300);
        assert!(path.amplification_blocked(1));
        path.set_validated();
        assert!(!path.amplification_blocked(u64::MAX));
    }

    #[test]
    fn pending_challenge_clears_after_send() {
        let now = Instant::now();
        let mut path = PathState::new(NetworkPath::new(address(2)), false, now);
        path.set_challenge(now, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(path.pending_challenge(), Some([1, 2, 3, 4, 5, 6, 7, 8]));
        path.mark_challenge_sent(now);
        assert_eq!(path.pending_challenge(), None);
        assert_eq!(path.challenge(), Some([1, 2, 3, 4, 5, 6, 7, 8]));
        path.clear_challenge();
        assert_eq!(path.challenge(), None);
    }
}
