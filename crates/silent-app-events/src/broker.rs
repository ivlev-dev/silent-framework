use std::any::type_name;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::{DispatchReport, Event, EventBus, EventEnvelope, EventError, Outbox, PersistentBus};

const ORIGIN_HEADER: &str = "silent-origin";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerError {
    Full { limit: usize },
    Closed,
    UnknownSubscription { subscription: String },
    NotFound { id: u64 },
    Backend { message: String },
}

impl BrokerError {
    pub fn backend(message: impl Into<String>) -> Self {
        Self::Backend {
            message: message.into(),
        }
    }
}

impl fmt::Display for BrokerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full { limit } => write!(formatter, "broker queue is full (limit {limit})"),
            Self::Closed => write!(formatter, "broker is closed"),
            Self::UnknownSubscription { subscription } => {
                write!(formatter, "broker subscription {subscription} is unknown")
            }
            Self::NotFound { id } => write!(formatter, "broker delivery {id} not found"),
            Self::Backend { message } => write!(formatter, "broker backend failure: {message}"),
        }
    }
}

impl Error for BrokerError {}

#[derive(Debug, Clone, PartialEq)]
pub struct BrokerMessage {
    pub id: u64,
    pub topic: String,
    pub event_name: String,
    pub payload: Value,
    pub headers: BTreeMap<String, String>,
    pub attempts: u32,
}

impl BrokerMessage {
    pub fn new(topic: impl Into<String>, event_name: impl Into<String>, payload: Value) -> Self {
        Self {
            id: 0,
            topic: topic.into(),
            event_name: event_name.into(),
            payload,
            headers: BTreeMap::new(),
            attempts: 0,
        }
    }

    pub fn with_id(mut self, id: u64) -> Self {
        self.id = id;
        self
    }

    pub fn with_header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(key.into(), value.into());
        self
    }

    pub fn with_attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts;
        self
    }

    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers.get(key).map(String::as_str)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BrokerDelivery {
    pub delivery_tag: u64,
    pub message: BrokerMessage,
    pub attempts: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BrokerStats {
    pub published: u64,
    pub delivered: u64,
    pub acked: u64,
    pub nacked: u64,
    pub requeued: u64,
    pub dropped: u64,
}

pub trait EventBroker: Send + Sync {
    fn publish(&self, message: BrokerMessage) -> Result<u64, BrokerError>;

    fn subscribe(&self, subscription: &str, topic: &str) -> Result<(), BrokerError>;

    fn poll(&self, subscription: &str, limit: usize) -> Result<Vec<BrokerDelivery>, BrokerError>;

    fn ack(&self, subscription: &str, delivery_tag: u64) -> Result<(), BrokerError>;

    fn nack(&self, subscription: &str, delivery_tag: u64, requeue: bool)
        -> Result<(), BrokerError>;
}

struct MemorySubscription {
    topics: HashSet<String>,
    ready: VecDeque<BrokerMessage>,
    in_flight: HashMap<u64, BrokerMessage>,
}

impl MemorySubscription {
    fn new() -> Self {
        Self {
            topics: HashSet::new(),
            ready: VecDeque::new(),
            in_flight: HashMap::new(),
        }
    }

    fn total(&self) -> usize {
        self.ready.len() + self.in_flight.len()
    }
}

struct MemoryBrokerState {
    closed: bool,
    subscriptions: HashMap<String, MemorySubscription>,
    next_message_id: u64,
    next_delivery_tag: u64,
    stats: BrokerStats,
}

pub struct MemoryBroker {
    state: Mutex<MemoryBrokerState>,
    capacity: usize,
}

impl MemoryBroker {
    pub fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(MemoryBrokerState {
                closed: false,
                subscriptions: HashMap::new(),
                next_message_id: 1,
                next_delivery_tag: 1,
                stats: BrokerStats::default(),
            }),
            capacity,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn close(&self) {
        self.lock().closed = true;
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    pub fn stats(&self) -> BrokerStats {
        self.lock().stats
    }

    pub fn ready_len(&self, subscription: &str) -> usize {
        self.lock()
            .subscriptions
            .get(subscription)
            .map_or(0, |entry| entry.ready.len())
    }

    pub fn in_flight_len(&self, subscription: &str) -> usize {
        self.lock()
            .subscriptions
            .get(subscription)
            .map_or(0, |entry| entry.in_flight.len())
    }

    fn lock(&self) -> MutexGuard<'_, MemoryBrokerState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl Default for MemoryBroker {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl EventBroker for MemoryBroker {
    fn publish(&self, message: BrokerMessage) -> Result<u64, BrokerError> {
        let mut state = self.lock();
        if state.closed {
            return Err(BrokerError::Closed);
        }
        let targets: Vec<String> = state
            .subscriptions
            .iter()
            .filter(|(_, subscription)| {
                subscription.topics.contains(&message.topic) || subscription.topics.contains("*")
            })
            .map(|(name, _)| name.clone())
            .collect();
        let id = state.next_message_id;
        state.next_message_id = state.next_message_id.saturating_add(1);
        if targets.is_empty() {
            state.stats.published = state.stats.published.saturating_add(1);
            state.stats.dropped = state.stats.dropped.saturating_add(1);
            return Ok(id);
        }
        if targets.iter().any(|name| {
            state
                .subscriptions
                .get(name)
                .is_some_and(|entry| entry.total() >= self.capacity)
        }) {
            return Err(BrokerError::Full {
                limit: self.capacity,
            });
        }
        let mut stored = message;
        stored.id = id;
        state.stats.published = state.stats.published.saturating_add(1);
        for name in targets {
            if let Some(subscription) = state.subscriptions.get_mut(&name) {
                subscription.ready.push_back(stored.clone());
            }
        }
        Ok(id)
    }

    fn subscribe(&self, subscription: &str, topic: &str) -> Result<(), BrokerError> {
        let mut state = self.lock();
        if state.closed {
            return Err(BrokerError::Closed);
        }
        state
            .subscriptions
            .entry(subscription.to_owned())
            .or_insert_with(MemorySubscription::new)
            .topics
            .insert(topic.to_owned());
        Ok(())
    }

    fn poll(&self, subscription: &str, limit: usize) -> Result<Vec<BrokerDelivery>, BrokerError> {
        let mut state = self.lock();
        if state.closed {
            return Err(BrokerError::Closed);
        }
        let MemoryBrokerState {
            subscriptions,
            next_delivery_tag,
            stats,
            ..
        } = &mut *state;
        let sub = subscriptions.get_mut(subscription).ok_or_else(|| {
            BrokerError::UnknownSubscription {
                subscription: subscription.to_owned(),
            }
        })?;
        let count = limit.min(sub.ready.len());
        let mut deliveries = Vec::with_capacity(count);
        for _ in 0..count {
            let Some(mut message) = sub.ready.pop_front() else {
                break;
            };
            let tag = *next_delivery_tag;
            *next_delivery_tag = next_delivery_tag.saturating_add(1);
            message.attempts = message.attempts.saturating_add(1);
            let attempts = message.attempts;
            sub.in_flight.insert(tag, message.clone());
            deliveries.push(BrokerDelivery {
                delivery_tag: tag,
                message,
                attempts,
            });
        }
        stats.delivered = stats.delivered.saturating_add(deliveries.len() as u64);
        Ok(deliveries)
    }

    fn ack(&self, subscription: &str, delivery_tag: u64) -> Result<(), BrokerError> {
        let mut state = self.lock();
        if state.closed {
            return Err(BrokerError::Closed);
        }
        let MemoryBrokerState {
            subscriptions,
            stats,
            ..
        } = &mut *state;
        let sub = subscriptions.get_mut(subscription).ok_or_else(|| {
            BrokerError::UnknownSubscription {
                subscription: subscription.to_owned(),
            }
        })?;
        if sub.in_flight.remove(&delivery_tag).is_none() {
            return Err(BrokerError::NotFound { id: delivery_tag });
        }
        stats.acked = stats.acked.saturating_add(1);
        Ok(())
    }

    fn nack(
        &self,
        subscription: &str,
        delivery_tag: u64,
        requeue: bool,
    ) -> Result<(), BrokerError> {
        let mut state = self.lock();
        if state.closed {
            return Err(BrokerError::Closed);
        }
        let MemoryBrokerState {
            subscriptions,
            stats,
            ..
        } = &mut *state;
        let sub = subscriptions.get_mut(subscription).ok_or_else(|| {
            BrokerError::UnknownSubscription {
                subscription: subscription.to_owned(),
            }
        })?;
        let Some(message) = sub.in_flight.remove(&delivery_tag) else {
            return Err(BrokerError::NotFound { id: delivery_tag });
        };
        stats.nacked = stats.nacked.saturating_add(1);
        if requeue {
            sub.ready.push_back(message);
            stats.requeued = stats.requeued.saturating_add(1);
        } else {
            stats.dropped = stats.dropped.saturating_add(1);
        }
        Ok(())
    }
}

type RouteFuture = Pin<Box<dyn Future<Output = Result<(), EventError>> + Send + 'static>>;
type Route = Arc<dyn Fn(Value, u32) -> RouteFuture + Send + Sync + 'static>;

static NEXT_BRIDGE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BridgeReport {
    pub received: usize,
    pub delivered: usize,
    pub acked: usize,
    pub failed: usize,
    pub skipped: usize,
    pub errors: Vec<EventError>,
}

impl BridgeReport {
    pub fn is_success(&self) -> bool {
        self.failed == 0
    }
}

pub struct BrokerBridge<B: EventBroker + ?Sized> {
    bus: EventBus,
    broker: Arc<B>,
    subscription: String,
    node_id: String,
    routes: RwLock<HashMap<String, Route>>,
    batch_limit: usize,
}

impl<B: EventBroker + ?Sized> BrokerBridge<B> {
    pub fn new(bus: EventBus, broker: Arc<B>, subscription: impl Into<String>) -> Self {
        let id = NEXT_BRIDGE_ID.fetch_add(1, Ordering::SeqCst);
        Self {
            bus,
            broker,
            subscription: subscription.into(),
            node_id: format!("bridge-{id}"),
            routes: RwLock::new(HashMap::new()),
            batch_limit: 256,
        }
    }

    pub fn with_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.node_id = node_id.into();
        self
    }

    pub fn with_batch_limit(mut self, limit: usize) -> Self {
        self.batch_limit = limit.max(1);
        self
    }

    pub fn bus(&self) -> &EventBus {
        &self.bus
    }

    pub fn broker(&self) -> &Arc<B> {
        &self.broker
    }

    pub fn subscription(&self) -> &str {
        &self.subscription
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn subscribe_topic(&self, topic: &str) -> Result<(), BrokerError> {
        self.broker.subscribe(&self.subscription, topic)
    }

    pub fn register<E>(&self) -> bool
    where
        E: Event + Serialize + DeserializeOwned,
    {
        let bus = self.bus.clone();
        let name = type_name::<E>();
        let route: Route = Arc::new(move |payload: Value, attempts: u32| {
            let bus = bus.clone();
            let route_future: RouteFuture = Box::pin(async move {
                let event: E = serde_json::from_value(payload).map_err(|error| {
                    EventError::broker(format!("failed to decode {name}: {error}"))
                })?;
                let envelope = EventEnvelope::new(event, name).with_attempts(attempts);
                bus.publish_envelope(envelope).await
            });
            route_future
        });
        self.write_routes().insert(name.to_owned(), route).is_none()
    }

    pub async fn publish<E>(&self, topic: &str, event: E) -> Result<(), EventError>
    where
        E: Event + Serialize,
    {
        let name = type_name::<E>();
        let payload = serde_json::to_value(&event)
            .map_err(|error| EventError::broker(format!("failed to encode {name}: {error}")))?;
        let message = BrokerMessage::new(topic, name, payload)
            .with_header(ORIGIN_HEADER, self.node_id.clone());
        self.broker.publish(message).map_err(EventError::from)?;
        self.bus.publish_with_meta(name, event).await
    }

    pub async fn publish_persistent<O: Outbox, E>(
        &self,
        persistent: &PersistentBus<O>,
        topic: &str,
        event: E,
    ) -> Result<DispatchReport, EventError>
    where
        E: Event + Serialize,
    {
        let name = type_name::<E>();
        let payload = serde_json::to_value(&event)
            .map_err(|error| EventError::broker(format!("failed to encode {name}: {error}")))?;
        let message = BrokerMessage::new(topic, name, payload)
            .with_header(ORIGIN_HEADER, self.node_id.clone());
        self.broker.publish(message).map_err(EventError::from)?;
        persistent.publish(event).await
    }

    pub async fn receive(&self, limit: usize) -> Result<BridgeReport, EventError> {
        let limit = limit.min(self.batch_limit);
        let deliveries = self
            .broker
            .poll(&self.subscription, limit)
            .map_err(EventError::from)?;
        let mut report = BridgeReport::default();
        for delivery in deliveries {
            report.received += 1;
            if delivery.message.header(ORIGIN_HEADER) == Some(self.node_id.as_str()) {
                self.broker
                    .ack(&self.subscription, delivery.delivery_tag)
                    .map_err(EventError::from)?;
                report.acked += 1;
                report.skipped += 1;
                continue;
            }
            let route = self.route_for(&delivery.message.event_name);
            let has_route = route.is_some();
            let outcome = match route {
                Some(route) => route(delivery.message.payload.clone(), delivery.attempts).await,
                None => Err(EventError::broker(format!(
                    "no route registered for {}",
                    delivery.message.event_name
                ))),
            };
            match outcome {
                Ok(()) => {
                    self.broker
                        .ack(&self.subscription, delivery.delivery_tag)
                        .map_err(EventError::from)?;
                    report.acked += 1;
                    report.delivered += 1;
                }
                Err(error) => {
                    self.broker
                        .nack(&self.subscription, delivery.delivery_tag, has_route)
                        .map_err(EventError::from)?;
                    report.failed += 1;
                    report.errors.push(error);
                }
            }
        }
        Ok(report)
    }

    pub async fn receive_pending(&self) -> Result<BridgeReport, EventError> {
        self.receive(self.batch_limit).await
    }

    fn route_for(&self, name: &str) -> Option<Route> {
        self.read_routes().get(name).cloned()
    }

    fn read_routes(&self) -> RwLockReadGuard<'_, HashMap<String, Route>> {
        match self.routes.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn write_routes(&self) -> RwLockWriteGuard<'_, HashMap<String, Route>> {
        match self.routes.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}
