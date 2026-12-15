use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde_json::Value;

/// Durability contract for [`PersistentBus`](crate::PersistentBus).
///
/// Delivery is at-least-once: a record stays in the outbox until
/// [`Outbox::mark_delivered`] succeeds, so a crash between dispatch and
/// acknowledgement replays the event. Subscribers must make handling
/// idempotent, for example by keying on the event identifier or a payload
/// field.
///
/// The trait uses return-position `impl Trait`, so it is not object-safe by
/// design; [`PersistentBus`](crate::PersistentBus) is generic over the
/// concrete implementation.
pub trait Outbox: Send + Sync {
    fn append(&self, record: OutboxRecord) -> impl Future<Output = Result<(), OutboxError>> + Send;

    fn pending(
        &self,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<OutboxRecord>, OutboxError>> + Send;

    fn mark_delivered(&self, id: u64) -> impl Future<Output = Result<(), OutboxError>> + Send;

    fn mark_failed(
        &self,
        id: u64,
        error: &str,
    ) -> impl Future<Output = Result<(), OutboxError>> + Send;
}

/// A serialized event stored for later delivery.
#[derive(Debug, Clone, PartialEq)]
pub struct OutboxRecord {
    pub id: u64,
    pub name: String,
    pub payload: Value,
    pub created_at: SystemTime,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub next_attempt_at: Option<SystemTime>,
}

impl OutboxRecord {
    pub fn new(name: impl Into<String>, payload: Value) -> Self {
        Self {
            id: 0,
            name: name.into(),
            payload,
            created_at: SystemTime::now(),
            attempts: 0,
            last_error: None,
            next_attempt_at: None,
        }
    }

    pub fn with_id(mut self, id: u64) -> Self {
        self.id = id;
        self
    }

    pub fn with_created_at(mut self, created_at: SystemTime) -> Self {
        self.created_at = created_at;
        self
    }

    pub fn is_ready(&self, now: SystemTime) -> bool {
        match self.next_attempt_at {
            Some(next) => next <= now,
            None => true,
        }
    }
}

/// Errors reported by an [`Outbox`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxError {
    Full { limit: usize },
    NotFound { id: u64 },
    Backend { message: String },
}

impl OutboxError {
    pub fn backend(message: impl Into<String>) -> Self {
        Self::Backend {
            message: message.into(),
        }
    }
}

impl fmt::Display for OutboxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full { limit } => write!(formatter, "outbox is full (limit {limit})"),
            Self::NotFound { id } => write!(formatter, "outbox record {id} not found"),
            Self::Backend { message } => write!(formatter, "outbox backend failure: {message}"),
        }
    }
}

impl Error for OutboxError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    base: Duration,
    max: Duration,
}

impl Backoff {
    pub fn new(base: Duration, max: Duration) -> Self {
        Self { base, max }
    }

    pub fn none() -> Self {
        Self::new(Duration::ZERO, Duration::ZERO)
    }

    pub(crate) fn delay(self, attempts: u32) -> Duration {
        if attempts == 0 {
            return Duration::ZERO;
        }
        let factor = 1u32 << attempts.saturating_sub(1).min(16);
        self.base.saturating_mul(factor).min(self.max)
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::none()
    }
}

/// In-memory [`Outbox`] backed by a `Mutex<VecDeque<OutboxRecord>>`.
///
/// This implementation is intended for tests and single-process deployments
/// where the process lifetime is the durability boundary. It assigns record
/// identifiers on [`Outbox::append`], rejects records beyond the configured
/// capacity, and records exponential retry metadata without running timers.
#[derive(Debug)]
pub struct MemoryOutbox {
    records: Mutex<VecDeque<OutboxRecord>>,
    next_id: AtomicU64,
    capacity: usize,
    backoff: Backoff,
}

impl MemoryOutbox {
    pub fn new(capacity: usize) -> Self {
        Self {
            records: Mutex::new(VecDeque::new()),
            next_id: AtomicU64::new(1),
            capacity,
            backoff: Backoff::none(),
        }
    }

    pub fn with_backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn get(&self, id: u64) -> Option<OutboxRecord> {
        self.lock().iter().find(|record| record.id == id).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<OutboxRecord>> {
        match self.records.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl Default for MemoryOutbox {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl Outbox for MemoryOutbox {
    async fn append(&self, mut record: OutboxRecord) -> Result<(), OutboxError> {
        let mut records = self.lock();
        if records.len() >= self.capacity {
            return Err(OutboxError::Full {
                limit: self.capacity,
            });
        }
        record.id = self.next_id.fetch_add(1, Ordering::SeqCst);
        records.push_back(record);
        Ok(())
    }

    async fn pending(&self, limit: usize) -> Result<Vec<OutboxRecord>, OutboxError> {
        let records = self.lock();
        let now = SystemTime::now();
        Ok(records
            .iter()
            .filter(|record| record.is_ready(now))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn mark_delivered(&self, id: u64) -> Result<(), OutboxError> {
        let mut records = self.lock();
        match records.iter().position(|record| record.id == id) {
            Some(position) => {
                records.remove(position);
                Ok(())
            }
            None => Err(OutboxError::NotFound { id }),
        }
    }

    async fn mark_failed(&self, id: u64, error: &str) -> Result<(), OutboxError> {
        let mut records = self.lock();
        let Some(record) = records.iter_mut().find(|record| record.id == id) else {
            return Err(OutboxError::NotFound { id });
        };
        record.attempts = record.attempts.saturating_add(1);
        record.last_error = Some(error.to_owned());
        let delay = self.backoff.delay(record.attempts);
        let now = SystemTime::now();
        record.next_attempt_at = Some(now.checked_add(delay).unwrap_or(now));
        Ok(())
    }
}
