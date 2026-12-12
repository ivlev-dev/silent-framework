//! Клиентский кэш сессий для 0-RTT (RFC 9001 §4.6).
//!
//! TLS-тикеты хранит rustls в `ClientConfig`; кэш помнит transport parameters
//! сервера, без которых нельзя безопасно открыть ранние потоки. Запись
//! одноразовая: [`ClientSessionCache::take`] удаляет её, поэтому один тикет
//! не используется для двух 0-RTT соединений.

use crate::transport_params::TransportParameters;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DEFAULT_SESSION_CACHE_CAPACITY: usize = 16;
pub const MAX_SESSION_CACHE_CAPACITY: usize = 64;
pub const DEFAULT_MAX_SESSION_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientSession {
    alpn: Vec<u8>,
    parameters: TransportParameters,
    issued_at: Instant,
}

impl ClientSession {
    pub fn new(alpn: &[u8], parameters: TransportParameters, issued_at: Instant) -> Self {
        Self {
            alpn: alpn.to_vec(),
            parameters,
            issued_at,
        }
    }

    pub fn alpn(&self) -> &[u8] {
        &self.alpn
    }

    pub const fn parameters(&self) -> &TransportParameters {
        &self.parameters
    }

    pub const fn issued_at(&self) -> Instant {
        self.issued_at
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionKey {
    server_name: String,
    alpn: Vec<u8>,
}

impl SessionKey {
    fn new(server_name: &str, alpn: &[u8]) -> Self {
        Self {
            server_name: server_name.to_owned(),
            alpn: alpn.to_vec(),
        }
    }
}

#[derive(Debug)]
struct CacheInner {
    capacity: usize,
    max_age: Duration,
    entries: VecDeque<(SessionKey, ClientSession)>,
}

#[derive(Clone)]
pub struct ClientSessionCache {
    inner: Arc<Mutex<CacheInner>>,
}

impl std::fmt::Debug for ClientSessionCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClientSessionCache")
            .field("capacity", &self.capacity())
            .field("len", &self.len())
            .field("max_age", &self.max_age())
            .finish()
    }
}

impl Default for ClientSessionCache {
    fn default() -> Self {
        Self::new(DEFAULT_SESSION_CACHE_CAPACITY)
    }
}

impl ClientSessionCache {
    pub fn new(capacity: usize) -> Self {
        Self::with_max_age(capacity, DEFAULT_MAX_SESSION_AGE)
    }

    pub fn with_max_age(capacity: usize, max_age: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheInner {
                capacity: capacity.min(MAX_SESSION_CACHE_CAPACITY),
                max_age,
                entries: VecDeque::new(),
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn capacity(&self) -> usize {
        self.lock().capacity
    }

    pub fn max_age(&self) -> Duration {
        self.lock().max_age
    }

    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().entries.is_empty()
    }

    pub fn clear(&self) {
        self.lock().entries.clear();
    }

    pub fn insert(
        &self,
        server_name: &str,
        alpn: &[u8],
        parameters: TransportParameters,
        now: Instant,
    ) -> bool {
        let key = SessionKey::new(server_name, alpn);
        let mut inner = self.lock();
        if inner.capacity == 0 {
            return false;
        }
        inner.entries.retain(|(existing, _)| existing != &key);
        while inner.entries.len() >= inner.capacity {
            inner.entries.pop_front();
        }
        inner.entries.push_back((
            key,
            ClientSession {
                alpn: alpn.to_vec(),
                parameters,
                issued_at: now,
            },
        ));
        true
    }

    pub fn take(&self, server_name: &str, alpn: &[u8], now: Instant) -> Option<ClientSession> {
        let key = SessionKey::new(server_name, alpn);
        let mut inner = self.lock();
        let max_age = inner.max_age;
        let position = inner
            .entries
            .iter()
            .position(|(existing, _)| existing == &key)?;
        let (_, session) = inner.entries.remove(position)?;
        if now.saturating_duration_since(session.issued_at) > max_age {
            return None;
        }
        Some(session)
    }

    pub fn discard(&self, server_name: &str, alpn: &[u8]) -> bool {
        let key = SessionKey::new(server_name, alpn);
        let mut inner = self.lock();
        let Some(position) = inner
            .entries
            .iter()
            .position(|(existing, _)| existing == &key)
        else {
            return false;
        };
        inner.entries.remove(position).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parameters(data: u64) -> TransportParameters {
        TransportParameters {
            initial_max_data: Some(data),
            ..TransportParameters::default()
        }
    }

    #[test]
    fn insert_and_take_are_single_use() {
        let cache = ClientSessionCache::new(4);
        let now = Instant::now();
        assert!(cache.insert("localhost", b"h3", parameters(100), now));
        assert_eq!(cache.len(), 1);
        let session = cache.take("localhost", b"h3", now).expect("session");
        assert_eq!(session.parameters().initial_max_data, Some(100));
        assert!(cache.take("localhost", b"h3", now).is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn alpn_and_server_name_select_entries() {
        let cache = ClientSessionCache::new(4);
        let now = Instant::now();
        assert!(cache.insert("localhost", b"h3", parameters(1), now));
        assert!(cache.take("example.com", b"h3", now).is_none());
        assert!(cache.take("localhost", b"h3-29", now).is_none());
        assert!(cache.take("localhost", b"h3", now).is_some());
    }

    #[test]
    fn capacity_evicts_oldest_entries() {
        let cache = ClientSessionCache::new(2);
        let now = Instant::now();
        assert!(cache.insert("a", b"h3", parameters(1), now));
        assert!(cache.insert("b", b"h3", parameters(2), now));
        assert!(cache.insert("c", b"h3", parameters(3), now));
        assert_eq!(cache.len(), 2);
        assert!(cache.take("a", b"h3", now).is_none());
        assert!(cache.take("b", b"h3", now).is_some());
        assert!(cache.take("c", b"h3", now).is_some());
    }

    #[test]
    fn replacing_a_key_keeps_one_entry() {
        let cache = ClientSessionCache::new(4);
        let now = Instant::now();
        assert!(cache.insert("localhost", b"h3", parameters(1), now));
        assert!(cache.insert("localhost", b"h3", parameters(2), now));
        assert_eq!(cache.len(), 1);
        let session = cache.take("localhost", b"h3", now).expect("session");
        assert_eq!(session.parameters().initial_max_data, Some(2));
    }

    #[test]
    fn stale_sessions_are_discarded() {
        let cache = ClientSessionCache::with_max_age(4, Duration::from_secs(10));
        let now = Instant::now();
        assert!(cache.insert("localhost", b"h3", parameters(1), now));
        assert!(cache
            .take("localhost", b"h3", now + Duration::from_secs(11))
            .is_none());
    }

    #[test]
    fn zero_capacity_stores_nothing() {
        let cache = ClientSessionCache::new(0);
        assert!(!cache.insert("localhost", b"h3", parameters(1), Instant::now()));
        assert!(cache.is_empty());
    }

    #[test]
    fn max_capacity_is_bounded() {
        let cache = ClientSessionCache::new(usize::MAX);
        assert_eq!(cache.capacity(), MAX_SESSION_CACHE_CAPACITY);
    }

    #[test]
    fn discard_removes_matching_entry() {
        let cache = ClientSessionCache::new(4);
        let now = Instant::now();
        assert!(cache.insert("localhost", b"h3", parameters(1), now));
        assert!(cache.discard("localhost", b"h3"));
        assert!(!cache.discard("localhost", b"h3"));
        assert!(cache.is_empty());
    }
}
