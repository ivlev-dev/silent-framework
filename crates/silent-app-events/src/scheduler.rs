use std::any::type_name;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::{Backoff, DispatchReport, Event, EventBus, EventEnvelope, EventError};

type RouteFuture = Pin<Box<dyn Future<Output = Result<(), EventError>> + Send + 'static>>;
type Route = Arc<dyn Fn(Value, u32, SystemTime) -> RouteFuture + Send + Sync + 'static>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerError {
    Full { limit: usize },
    TimeOverflow,
    Encode { message: String },
}

impl SchedulerError {
    pub fn encode(message: impl Into<String>) -> Self {
        Self::Encode {
            message: message.into(),
        }
    }
}

impl fmt::Display for SchedulerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full { limit } => write!(formatter, "scheduler queue is full (limit {limit})"),
            Self::TimeOverflow => write!(formatter, "scheduled due time overflows SystemTime"),
            Self::Encode { message } => write!(formatter, "scheduler encode failure: {message}"),
        }
    }
}

impl Error for SchedulerError {}

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledEvent {
    pub id: u64,
    pub name: String,
    pub payload: Value,
    pub due_at: SystemTime,
    pub created_at: SystemTime,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub next_attempt_at: Option<SystemTime>,
}

impl ScheduledEvent {
    pub fn new(name: impl Into<String>, payload: Value, due_at: SystemTime) -> Self {
        let now = SystemTime::now();
        Self {
            id: 0,
            name: name.into(),
            payload,
            due_at,
            created_at: now,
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

    pub fn effective_due_at(&self) -> SystemTime {
        match self.next_attempt_at {
            Some(next) if next > self.due_at => next,
            _ => self.due_at,
        }
    }

    pub fn is_ready(&self, now: SystemTime) -> bool {
        self.due_at <= now
            && match self.next_attempt_at {
                Some(next) => next <= now,
                None => true,
            }
    }
}

struct SchedulerState {
    queue: Vec<ScheduledEvent>,
    in_flight: usize,
}

struct SchedulerInner {
    bus: EventBus,
    routes: RwLock<HashMap<String, Route>>,
    state: Mutex<SchedulerState>,
    next_id: AtomicU64,
    capacity: usize,
    backoff: Backoff,
    max_attempts: Option<u32>,
    batch_limit: usize,
}

impl SchedulerInner {
    fn lock(&self) -> MutexGuard<'_, SchedulerState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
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

    fn route_for(&self, name: &str) -> Option<Route> {
        self.read_routes().get(name).cloned()
    }

    fn insert(
        &self,
        payload: Value,
        name: String,
        due_at: SystemTime,
        created_at: SystemTime,
    ) -> Result<u64, SchedulerError> {
        let mut state = self.lock();
        let total = state.queue.len() + state.in_flight;
        if total >= self.capacity {
            return Err(SchedulerError::Full {
                limit: self.capacity,
            });
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        state.queue.push(ScheduledEvent {
            id,
            name,
            payload,
            due_at,
            created_at,
            attempts: 0,
            last_error: None,
            next_attempt_at: None,
        });
        Ok(id)
    }
}

#[derive(Clone)]
pub struct EventScheduler {
    inner: Arc<SchedulerInner>,
}

impl EventScheduler {
    pub fn new(bus: EventBus) -> Self {
        Self {
            inner: Arc::new(SchedulerInner {
                bus,
                routes: RwLock::new(HashMap::new()),
                state: Mutex::new(SchedulerState {
                    queue: Vec::new(),
                    in_flight: 0,
                }),
                next_id: AtomicU64::new(1),
                capacity: 1024,
                backoff: Backoff::new(Duration::from_secs(1), Duration::from_secs(60)),
                max_attempts: Some(8),
                batch_limit: 256,
            }),
        }
    }

    pub fn with_capacity(mut self, capacity: usize) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.capacity = capacity;
        }
        self
    }

    pub fn with_backoff(mut self, backoff: Backoff) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.backoff = backoff;
        }
        self
    }

    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.max_attempts = Some(max_attempts.max(1));
        }
        self
    }

    pub fn without_max_attempts(mut self) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.max_attempts = None;
        }
        self
    }

    pub fn with_batch_limit(mut self, limit: usize) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.batch_limit = limit.max(1);
        }
        self
    }

    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    pub fn register<E>(&self) -> bool
    where
        E: Event + Serialize + DeserializeOwned,
    {
        let bus = self.inner.bus.clone();
        let name = type_name::<E>();
        let route: Route = Arc::new(
            move |payload: Value, attempts: u32, created_at: SystemTime| {
                let bus = bus.clone();
                let route_future: RouteFuture = Box::pin(async move {
                    let event: E = serde_json::from_value(payload).map_err(|error| {
                        EventError::scheduler(format!("failed to decode {name}: {error}"))
                    })?;
                    let envelope = EventEnvelope::new(event, name)
                        .with_attempts(attempts)
                        .with_timestamp(created_at);
                    bus.publish_envelope(envelope).await
                });
                route_future
            },
        );
        self.inner
            .write_routes()
            .insert(name.to_owned(), route)
            .is_none()
    }

    pub fn schedule_at<E>(&self, event: E, due_at: SystemTime) -> Result<u64, SchedulerError>
    where
        E: Event + Serialize + DeserializeOwned,
    {
        let name = type_name::<E>();
        self.register::<E>();
        let payload = serde_json::to_value(&event)
            .map_err(|error| SchedulerError::encode(format!("failed to encode {name}: {error}")))?;
        self.inner
            .insert(payload, name.to_owned(), due_at, SystemTime::now())
    }

    pub fn schedule_in<E>(
        &self,
        event: E,
        delay: Duration,
        now: SystemTime,
    ) -> Result<u64, SchedulerError>
    where
        E: Event + Serialize + DeserializeOwned,
    {
        let due_at = now.checked_add(delay).ok_or(SchedulerError::TimeOverflow)?;
        let name = type_name::<E>();
        self.register::<E>();
        let payload = serde_json::to_value(&event)
            .map_err(|error| SchedulerError::encode(format!("failed to encode {name}: {error}")))?;
        self.inner.insert(payload, name.to_owned(), due_at, now)
    }

    pub fn schedule_in_now<E>(&self, event: E, delay: Duration) -> Result<u64, SchedulerError>
    where
        E: Event + Serialize + DeserializeOwned,
    {
        self.schedule_in(event, delay, SystemTime::now())
    }

    pub fn cancel(&self, id: u64) -> bool {
        let mut state = self.inner.lock();
        let before = state.queue.len();
        state.queue.retain(|event| event.id != id);
        state.queue.len() != before
    }

    pub fn len(&self) -> usize {
        self.inner.lock().queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.lock().queue.is_empty()
    }

    pub fn in_flight(&self) -> usize {
        self.inner.lock().in_flight
    }

    pub fn get(&self, id: u64) -> Option<ScheduledEvent> {
        self.inner
            .lock()
            .queue
            .iter()
            .find(|event| event.id == id)
            .cloned()
    }

    pub fn next_due(&self) -> Option<SystemTime> {
        self.inner
            .lock()
            .queue
            .iter()
            .map(ScheduledEvent::effective_due_at)
            .min()
    }

    pub async fn tick(&self, now: SystemTime) -> Result<DispatchReport, EventError> {
        let selected = {
            let mut state = self.inner.lock();
            let mut ready: Vec<ScheduledEvent> = state
                .queue
                .iter()
                .filter(|event| event.is_ready(now))
                .cloned()
                .collect();
            if ready.is_empty() {
                return Ok(DispatchReport::default());
            }
            ready.sort_by(|left, right| {
                left.effective_due_at()
                    .cmp(&right.effective_due_at())
                    .then(left.id.cmp(&right.id))
            });
            ready.truncate(self.inner.batch_limit);
            let ids: HashSet<u64> = ready.iter().map(|event| event.id).collect();
            state.queue.retain(|event| !ids.contains(&event.id));
            state.in_flight += ready.len();
            ready
        };

        let mut report = DispatchReport::default();
        for event in selected {
            let outcome = match self.inner.route_for(&event.name) {
                Some(route) => route(event.payload.clone(), event.attempts, event.created_at).await,
                None => Err(EventError::scheduler(format!(
                    "no route registered for {}",
                    event.name
                ))),
            };
            match outcome {
                Ok(()) => {
                    report.delivered += 1;
                    let mut state = self.inner.lock();
                    state.in_flight = state.in_flight.saturating_sub(1);
                }
                Err(error) => {
                    report.failed += 1;
                    report.errors.push(error.clone());
                    let mut state = self.inner.lock();
                    state.in_flight = state.in_flight.saturating_sub(1);
                    let attempts = event.attempts.saturating_add(1);
                    let exhausted = self.inner.max_attempts.is_some_and(|max| attempts >= max);
                    if !exhausted {
                        let delay = self.inner.backoff.delay(attempts);
                        let next = now.checked_add(delay).unwrap_or(now);
                        state.queue.push(ScheduledEvent {
                            attempts,
                            last_error: Some(error.to_string()),
                            next_attempt_at: Some(next),
                            ..event
                        });
                    }
                }
            }
        }
        Ok(report)
    }

    pub async fn tick_now(&self) -> Result<DispatchReport, EventError> {
        self.tick(SystemTime::now()).await
    }
}
