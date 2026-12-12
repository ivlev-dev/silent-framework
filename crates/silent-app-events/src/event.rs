use std::time::SystemTime;

/// A cloneable payload that can be published on an [`EventBus`](crate::EventBus).
pub trait Event: Clone + Send + Sync + 'static {}

/// An event together with delivery metadata.
///
/// Envelopes are produced by [`EventBus::publish`](crate::EventBus::publish) and
/// [`EventBus::publish_with_meta`](crate::EventBus::publish_with_meta), and are
/// delivered to handlers registered through
/// [`EventBus::subscribe_meta`](crate::EventBus::subscribe_meta).
#[derive(Debug, Clone)]
pub struct EventEnvelope<E> {
    event: E,
    id: u64,
    name: &'static str,
    timestamp: SystemTime,
    attempts: u32,
}

impl<E> EventEnvelope<E> {
    /// Creates an envelope with a caller-provided name.
    ///
    /// The bus replaces the identifier with its own monotonic value before
    /// delivery.
    pub fn new(event: E, name: &'static str) -> Self {
        Self {
            event,
            id: 0,
            name,
            timestamp: SystemTime::now(),
            attempts: 0,
        }
    }

    pub fn event(&self) -> &E {
        &self.event
    }

    pub fn into_event(self) -> E {
        self.event
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn timestamp(&self) -> SystemTime {
        self.timestamp
    }

    /// Number of delivery attempts already made for this event.
    ///
    /// Live publications start at `0`; events replayed from an outbox carry the
    /// attempt count recorded before the replay.
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    pub fn with_attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts;
        self
    }

    pub fn with_id(mut self, id: u64) -> Self {
        self.id = id;
        self
    }

    pub fn with_timestamp(mut self, timestamp: SystemTime) -> Self {
        self.timestamp = timestamp;
        self
    }
}
