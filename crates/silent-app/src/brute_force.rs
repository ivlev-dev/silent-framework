use std::collections::HashMap;
use std::fmt::{self, Display, Formatter};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::ratelimit::{Clock, SystemClock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BruteForceConfig {
    pub max_failures: u32,
    pub failure_window: Duration,
    pub base_lockout: Duration,
    pub max_lockout: Duration,
    pub max_keys: usize,
    pub attempt_ttl: Duration,
}

impl Default for BruteForceConfig {
    fn default() -> Self {
        Self {
            max_failures: 5,
            failure_window: Duration::from_secs(900),
            base_lockout: Duration::from_secs(60),
            max_lockout: Duration::from_secs(3600),
            max_keys: 10_000,
            attempt_ttl: Duration::from_secs(7200),
        }
    }
}

impl BruteForceConfig {
    pub fn with_max_failures(mut self, max_failures: u32) -> Self {
        self.max_failures = max_failures;
        self
    }

    pub fn with_failure_window(mut self, failure_window: Duration) -> Self {
        self.failure_window = failure_window;
        self
    }

    pub fn with_base_lockout(mut self, base_lockout: Duration) -> Self {
        self.base_lockout = base_lockout;
        self
    }

    pub fn with_max_lockout(mut self, max_lockout: Duration) -> Self {
        self.max_lockout = max_lockout;
        self
    }

    pub fn with_max_keys(mut self, max_keys: usize) -> Self {
        self.max_keys = max_keys;
        self
    }

    pub fn with_attempt_ttl(mut self, attempt_ttl: Duration) -> Self {
        self.attempt_ttl = attempt_ttl;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BruteForceDecision {
    Allowed,
    Failed {
        remaining: u32,
    },
    Locked {
        retry_after: Duration,
        failures: u32,
    },
}

impl BruteForceDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, BruteForceDecision::Allowed)
    }

    pub fn is_locked(&self) -> bool {
        matches!(self, BruteForceDecision::Locked { .. })
    }
}

impl Display for BruteForceDecision {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            BruteForceDecision::Allowed => f.write_str("allowed"),
            BruteForceDecision::Failed { remaining } => {
                write!(f, "{remaining} attempts remaining")
            }
            BruteForceDecision::Locked {
                retry_after,
                failures,
            } => write!(
                f,
                "locked for {}s after {failures} failures",
                retry_after.as_secs()
            ),
        }
    }
}

pub trait BruteForceStore: Send + Sync {
    fn check(&self, key: &str, config: &BruteForceConfig, now: Instant) -> BruteForceDecision;
    fn record_failure(
        &self,
        key: &str,
        config: &BruteForceConfig,
        now: Instant,
    ) -> BruteForceDecision;
    fn record_success(&self, key: &str);
    fn reset(&self, key: &str);
    fn cleanup(&self, config: &BruteForceConfig, now: Instant) -> usize;
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<S> BruteForceStore for Arc<S>
where
    S: BruteForceStore + ?Sized,
{
    fn check(&self, key: &str, config: &BruteForceConfig, now: Instant) -> BruteForceDecision {
        self.as_ref().check(key, config, now)
    }

    fn record_failure(
        &self,
        key: &str,
        config: &BruteForceConfig,
        now: Instant,
    ) -> BruteForceDecision {
        self.as_ref().record_failure(key, config, now)
    }

    fn record_success(&self, key: &str) {
        self.as_ref().record_success(key)
    }

    fn reset(&self, key: &str) {
        self.as_ref().reset(key)
    }

    fn cleanup(&self, config: &BruteForceConfig, now: Instant) -> usize {
        self.as_ref().cleanup(config, now)
    }

    fn len(&self) -> usize {
        self.as_ref().len()
    }
}

#[derive(Debug)]
struct Entry {
    failures: u32,
    window_start: Instant,
    lockout: Option<(Instant, Duration)>,
    lockout_level: u32,
    last_seen: Instant,
}

#[derive(Debug, Clone, Default)]
pub struct MemoryBruteForceStore {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

impl MemoryBruteForceStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        match self.entries.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl BruteForceStore for MemoryBruteForceStore {
    fn check(&self, key: &str, config: &BruteForceConfig, now: Instant) -> BruteForceDecision {
        let mut entries = self.lock();
        match entries.get_mut(key) {
            None => BruteForceDecision::Allowed,
            Some(entry) => {
                entry.last_seen = now;
                match lockout_retry_after(entry, now) {
                    Some(retry_after) => BruteForceDecision::Locked {
                        retry_after,
                        failures: entry.failures,
                    },
                    None => {
                        clear_expired_lockout(entry, now);
                        reset_window_if_stale(entry, config, now);
                        BruteForceDecision::Allowed
                    }
                }
            }
        }
    }

    fn record_failure(
        &self,
        key: &str,
        config: &BruteForceConfig,
        now: Instant,
    ) -> BruteForceDecision {
        let mut entries = self.lock();
        if !entries.contains_key(key) {
            make_room(&mut entries, now, config.max_keys, config.attempt_ttl);
        }
        let entry = entries.entry(key.to_owned()).or_insert_with(|| Entry {
            failures: 0,
            window_start: now,
            lockout: None,
            lockout_level: 0,
            last_seen: now,
        });
        entry.last_seen = now;

        if let Some(retry_after) = lockout_retry_after(entry, now) {
            return BruteForceDecision::Locked {
                retry_after,
                failures: entry.failures,
            };
        }
        clear_expired_lockout(entry, now);
        reset_window_if_stale(entry, config, now);

        entry.failures = entry.failures.saturating_add(1);
        let failures = entry.failures;
        if failures >= config.max_failures {
            entry.lockout_level = entry.lockout_level.saturating_add(1);
            let lockout = lockout_duration(config, entry.lockout_level);
            entry.lockout = Some((now, lockout));
            BruteForceDecision::Locked {
                retry_after: lockout,
                failures,
            }
        } else {
            BruteForceDecision::Failed {
                remaining: config.max_failures.saturating_sub(failures),
            }
        }
    }

    fn record_success(&self, key: &str) {
        self.lock().remove(key);
    }

    fn reset(&self, key: &str) {
        self.lock().remove(key);
    }

    fn cleanup(&self, config: &BruteForceConfig, now: Instant) -> usize {
        if config.attempt_ttl.is_zero() {
            return 0;
        }
        let mut entries = self.lock();
        let before = entries.len();
        entries
            .retain(|_, entry| now.saturating_duration_since(entry.last_seen) < config.attempt_ttl);
        before - entries.len()
    }

    fn len(&self) -> usize {
        self.lock().len()
    }
}

pub struct BruteForceProtector {
    config: BruteForceConfig,
    store: Arc<dyn BruteForceStore>,
    clock: Arc<dyn Clock>,
}

impl Clone for BruteForceProtector {
    fn clone(&self) -> Self {
        Self {
            config: self.config,
            store: Arc::clone(&self.store),
            clock: Arc::clone(&self.clock),
        }
    }
}

impl Default for BruteForceProtector {
    fn default() -> Self {
        Self::new(BruteForceConfig::default())
    }
}

impl BruteForceProtector {
    pub fn new(config: BruteForceConfig) -> Self {
        Self::with_shared_store(config, Arc::new(MemoryBruteForceStore::new()))
    }

    pub fn with_store<S>(config: BruteForceConfig, store: S) -> Self
    where
        S: BruteForceStore + 'static,
    {
        Self::with_shared_store(config, Arc::new(store))
    }

    pub fn with_shared_store(config: BruteForceConfig, store: Arc<dyn BruteForceStore>) -> Self {
        Self {
            config,
            store,
            clock: Arc::new(SystemClock),
        }
    }

    pub fn with_clock<C>(mut self, clock: C) -> Self
    where
        C: Clock + 'static,
    {
        self.clock = Arc::new(clock);
        self
    }

    pub fn with_shared_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn config(&self) -> &BruteForceConfig {
        &self.config
    }

    pub fn store_arc(&self) -> Arc<dyn BruteForceStore> {
        Arc::clone(&self.store)
    }

    pub fn check(&self, key: &str) -> BruteForceDecision {
        self.store.check(key, &self.config, self.clock.now())
    }

    pub fn record_failure(&self, key: &str) -> BruteForceDecision {
        self.store
            .record_failure(key, &self.config, self.clock.now())
    }

    pub fn record_success(&self, key: &str) {
        self.store.record_success(key);
    }

    pub fn reset(&self, key: &str) {
        self.store.reset(key);
    }

    pub fn cleanup(&self) -> usize {
        self.store.cleanup(&self.config, self.clock.now())
    }

    pub fn len(&self) -> usize {
        self.store.len()
    }

    pub fn is_empty(&self) -> bool {
        self.store.len() == 0
    }
}

fn lockout_retry_after(entry: &Entry, now: Instant) -> Option<Duration> {
    let (start, duration) = entry.lockout?;
    let elapsed = now.saturating_duration_since(start);
    if duration.is_zero() || elapsed >= duration {
        None
    } else {
        Some(duration.saturating_sub(elapsed))
    }
}

fn clear_expired_lockout(entry: &mut Entry, now: Instant) {
    if entry.lockout.is_some() {
        entry.lockout = None;
        entry.failures = 0;
        entry.window_start = now;
    }
}

fn reset_window_if_stale(entry: &mut Entry, config: &BruteForceConfig, now: Instant) {
    let stale = entry.failures == 0
        || (!config.failure_window.is_zero()
            && now.saturating_duration_since(entry.window_start) >= config.failure_window);
    if stale {
        entry.failures = 0;
        entry.window_start = now;
    }
}

fn lockout_duration(config: &BruteForceConfig, level: u32) -> Duration {
    let base = config.base_lockout.min(config.max_lockout);
    if level <= 1 || base.is_zero() {
        return base;
    }
    let mut current = base;
    let mut step = 1u32;
    while step < level {
        match current.checked_mul(2) {
            Some(next) if next >= config.max_lockout => return config.max_lockout,
            Some(next) => current = next,
            None => return config.max_lockout,
        }
        step += 1;
    }
    current.min(config.max_lockout)
}

fn make_room(
    entries: &mut HashMap<String, Entry>,
    now: Instant,
    max_keys: usize,
    attempt_ttl: Duration,
) {
    let limit = max_keys.max(1);
    if entries.len() < limit {
        return;
    }
    if !attempt_ttl.is_zero() {
        entries.retain(|_, entry| now.saturating_duration_since(entry.last_seen) < attempt_ttl);
    }
    if entries.len() < limit {
        return;
    }
    let oldest = entries
        .iter()
        .min_by_key(|(_, entry)| entry.last_seen)
        .map(|(key, _)| key.clone());
    if let Some(key) = oldest {
        entries.remove(&key);
    }
}
