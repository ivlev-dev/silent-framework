use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use super::unix_now;

pub trait RevocationStore: Send + Sync {
    fn revoke(&self, jti: &str, expires_at: i64);
    fn is_revoked(&self, jti: &str, now: i64) -> bool;
}

pub struct MemoryRevocationStore {
    entries: Mutex<HashMap<String, i64>>,
    max_entries: usize,
}

impl MemoryRevocationStore {
    pub const DEFAULT_MAX_ENTRIES: usize = 100_000;

    pub fn new() -> Self {
        Self::with_max_entries(Self::DEFAULT_MAX_ENTRIES)
    }

    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(1),
        }
    }

    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    pub fn cleanup(&self, now: i64) -> usize {
        let mut entries = self.lock();
        let before = entries.len();
        entries.retain(|_, expires_at| *expires_at > now);
        before - entries.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, i64>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for MemoryRevocationStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MemoryRevocationStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemoryRevocationStore")
            .field("entries", &self.len())
            .field("max_entries", &self.max_entries)
            .finish()
    }
}

impl RevocationStore for MemoryRevocationStore {
    fn revoke(&self, jti: &str, expires_at: i64) {
        if jti.is_empty() {
            return;
        }
        let mut entries = self.lock();
        entries.insert(jti.to_owned(), expires_at);
        if entries.len() > self.max_entries {
            let now = unix_now();
            entries.retain(|_, value| *value > now);
        }
        while entries.len() > self.max_entries {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, expires_at)| **expires_at)
                .map(|(jti, _)| jti.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
    }

    fn is_revoked(&self, jti: &str, now: i64) -> bool {
        let mut entries = self.lock();
        match entries.get(jti).copied() {
            Some(expires_at) if expires_at > now => true,
            Some(_) => {
                entries.remove(jti);
                false
            }
            None => false,
        }
    }
}
