use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::panic::{self, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};
use std::task::{Context, Poll};

use crate::{Event, EventEnvelope, EventError};

type HandlerFuture = Pin<Box<dyn Future<Output = Result<(), EventError>> + Send + 'static>>;
type TypedHandler<E> = Arc<dyn Fn(E) -> HandlerFuture + Send + Sync + 'static>;
type TypedMetaHandler<E> = Arc<dyn Fn(EventEnvelope<E>) -> HandlerFuture + Send + Sync + 'static>;

struct Subscriber {
    id: u64,
    handler: Box<dyn Any + Send + Sync>,
}

/// Limits applied to an [`EventBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EventBusConfig {
    max_subscribers: Option<usize>,
}

impl EventBusConfig {
    pub fn new() -> Self {
        Self::default()
    }

    /// Caps the total number of handlers across every event type.
    ///
    /// The limit is enforced by [`EventBus::try_subscribe`] and
    /// [`EventBus::try_subscribe_meta`]. The legacy
    /// [`EventBus::subscribe`] and [`EventBus::subscribe_meta`] are unbounded
    /// so that the original infallible API keeps working.
    pub fn with_max_subscribers(mut self, limit: usize) -> Self {
        self.max_subscribers = Some(limit);
        self
    }

    pub fn max_subscribers(&self) -> Option<usize> {
        self.max_subscribers
    }
}

struct BusInner {
    next_subscriber_id: AtomicU64,
    next_event_id: AtomicU64,
    config: EventBusConfig,
    subscribers: RwLock<HashMap<TypeId, Vec<Subscriber>>>,
}

impl BusInner {
    fn read(&self) -> RwLockReadGuard<'_, HashMap<TypeId, Vec<Subscriber>>> {
        match self.subscribers.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn write(&self) -> RwLockWriteGuard<'_, HashMap<TypeId, Vec<Subscriber>>> {
        match self.subscribers.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn remove(&self, type_id: TypeId, id: u64) -> bool {
        let mut subscribers = self.write();
        let (removed, empty) = match subscribers.get_mut(&type_id) {
            Some(entries) => {
                let before = entries.len();
                entries.retain(|entry| entry.id != id);
                (entries.len() != before, entries.is_empty())
            }
            None => (false, false),
        };
        if empty {
            subscribers.remove(&type_id);
        }
        removed
    }

    fn insert_locked(
        &self,
        subscribers: &mut HashMap<TypeId, Vec<Subscriber>>,
        type_id: TypeId,
        handler: Box<dyn Any + Send + Sync>,
    ) -> u64 {
        let id = self.next_subscriber_id.fetch_add(1, Ordering::Relaxed);
        subscribers
            .entry(type_id)
            .or_default()
            .push(Subscriber { id, handler });
        id
    }
}

/// In-process typed event bus.
///
/// Cloning the bus shares the same registration and delivery state through an
/// internal `Arc`. The bus is `Send + Sync` and works across threads of one
/// process.
///
/// Events are never delivered to another process, worker process, or node.
/// Use [`PersistentBus`](crate::PersistentBus) and an
/// [`Outbox`](crate::Outbox) implementation when durable, cross-process
/// hand-off is required; the outbox is the extension point, not the bus.
#[derive(Clone)]
pub struct EventBus {
    inner: Arc<BusInner>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::with_config(EventBusConfig::default())
    }

    pub fn with_config(config: EventBusConfig) -> Self {
        Self {
            inner: Arc::new(BusInner {
                next_subscriber_id: AtomicU64::new(1),
                next_event_id: AtomicU64::new(1),
                config,
                subscribers: RwLock::new(HashMap::new()),
            }),
        }
    }

    pub fn config(&self) -> EventBusConfig {
        self.inner.config
    }

    /// Registers an async handler for events of type `E`.
    ///
    /// The returned [`Subscription`] keeps the handler registered; dropping it
    /// unsubscribes automatically. This method does not enforce
    /// [`EventBusConfig::max_subscribers`]; use [`EventBus::try_subscribe`] when
    /// the limit must be applied.
    pub fn subscribe<E, F, Fut>(&self, handler: F) -> Subscription
    where
        E: Event,
        F: Fn(E) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), EventError>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let typed: TypedHandler<E> = Arc::new(move |event: E| {
            let handler = Arc::clone(&handler);
            Box::pin(async move { handler(event).await }) as HandlerFuture
        });
        let mut subscribers = self.inner.write();
        let id = self
            .inner
            .insert_locked(&mut subscribers, TypeId::of::<E>(), Box::new(typed));
        Subscription {
            inner: Arc::downgrade(&self.inner),
            type_id: TypeId::of::<E>(),
            id,
        }
    }

    /// Registers a handler and enforces [`EventBusConfig::max_subscribers`].
    pub fn try_subscribe<E, F, Fut>(&self, handler: F) -> Result<Subscription, EventError>
    where
        E: Event,
        F: Fn(E) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), EventError>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let typed: TypedHandler<E> = Arc::new(move |event: E| {
            let handler = Arc::clone(&handler);
            Box::pin(async move { handler(event).await }) as HandlerFuture
        });
        self.insert_checked(TypeId::of::<E>(), Box::new(typed))
    }

    /// Registers an async handler that receives the full
    /// [`EventEnvelope`] for events of type `E`.
    ///
    /// Plain and meta handlers share registration order: a publication invokes
    /// every matching handler in the order it was registered.
    pub fn subscribe_meta<E, F, Fut>(&self, handler: F) -> Subscription
    where
        E: Event,
        F: Fn(EventEnvelope<E>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), EventError>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let typed: TypedMetaHandler<E> = Arc::new(move |envelope: EventEnvelope<E>| {
            let handler = Arc::clone(&handler);
            Box::pin(async move { handler(envelope).await }) as HandlerFuture
        });
        let mut subscribers = self.inner.write();
        let id = self
            .inner
            .insert_locked(&mut subscribers, TypeId::of::<E>(), Box::new(typed));
        Subscription {
            inner: Arc::downgrade(&self.inner),
            type_id: TypeId::of::<E>(),
            id,
        }
    }

    /// Registers a meta handler and enforces
    /// [`EventBusConfig::max_subscribers`].
    pub fn try_subscribe_meta<E, F, Fut>(&self, handler: F) -> Result<Subscription, EventError>
    where
        E: Event,
        F: Fn(EventEnvelope<E>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), EventError>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let typed: TypedMetaHandler<E> = Arc::new(move |envelope: EventEnvelope<E>| {
            let handler = Arc::clone(&handler);
            Box::pin(async move { handler(envelope).await }) as HandlerFuture
        });
        self.insert_checked(TypeId::of::<E>(), Box::new(typed))
    }

    fn insert_checked(
        &self,
        type_id: TypeId,
        handler: Box<dyn Any + Send + Sync>,
    ) -> Result<Subscription, EventError> {
        let mut subscribers = self.inner.write();
        if let Some(limit) = self.inner.config.max_subscribers {
            let total: usize = subscribers.values().map(Vec::len).sum();
            if total >= limit {
                return Err(EventError::too_many_subscribers(limit));
            }
        }
        let id = self.inner.insert_locked(&mut subscribers, type_id, handler);
        Ok(Subscription {
            inner: Arc::downgrade(&self.inner),
            type_id,
            id,
        })
    }

    /// Delivers an event to every handler registered for `E`, in registration
    /// order.
    ///
    /// The event name reported to handlers and errors is
    /// [`std::any::type_name::<E>`].
    pub async fn publish<E: Event>(&self, event: E) -> Result<(), EventError> {
        self.publish_with_meta(std::any::type_name::<E>(), event)
            .await
    }

    /// Delivers an event with an explicit, caller-provided name.
    ///
    /// Handlers registered with [`EventBus::subscribe`] receive the bare event;
    /// handlers registered with [`EventBus::subscribe_meta`] receive an
    /// envelope with a fresh identifier and timestamp.
    pub async fn publish_with_meta<E: Event>(
        &self,
        name: &'static str,
        event: E,
    ) -> Result<(), EventError> {
        self.publish_envelope(EventEnvelope::new(event, name)).await
    }

    /// Delivers a pre-built envelope.
    ///
    /// The bus assigns a fresh event identifier and keeps the envelope's name,
    /// timestamp, and attempt count.
    pub async fn publish_envelope<E: Event>(
        &self,
        envelope: EventEnvelope<E>,
    ) -> Result<(), EventError> {
        let id = self.inner.next_event_id.fetch_add(1, Ordering::Relaxed);
        self.dispatch(envelope.with_id(id)).await
    }

    async fn dispatch<E: Event>(&self, envelope: EventEnvelope<E>) -> Result<(), EventError> {
        let deliveries = self.deliveries_for::<E>();
        let event_id = envelope.id();
        let name = envelope.name();
        let mut failures = Vec::new();

        for delivery in deliveries {
            let outcome = match delivery {
                Delivery::Plain(handler) => invoke(name, handler(envelope.event().clone())).await,
                Delivery::Meta(handler) => invoke(name, handler(envelope.clone())).await,
            };
            if let Err(error) = outcome {
                failures.push(error);
            }
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(EventError::Aggregate {
                event_id,
                event: name,
                failures,
            })
        }
    }

    /// Returns the number of active handlers for `E`.
    pub fn subscriber_count<E: Event>(&self) -> usize {
        self.inner
            .read()
            .get(&TypeId::of::<E>())
            .map_or(0, Vec::len)
    }

    /// Returns the number of active handlers across every event type.
    pub fn total_subscriber_count(&self) -> usize {
        self.inner.read().values().map(Vec::len).sum()
    }

    fn deliveries_for<E: Event>(&self) -> Vec<Delivery<E>> {
        let subscribers = self.inner.read();
        match subscribers.get(&TypeId::of::<E>()) {
            Some(entries) => entries
                .iter()
                .filter_map(|entry| {
                    if let Some(handler) = entry.handler.downcast_ref::<TypedHandler<E>>() {
                        return Some(Delivery::Plain(Arc::clone(handler)));
                    }
                    entry
                        .handler
                        .downcast_ref::<TypedMetaHandler<E>>()
                        .map(|handler| Delivery::Meta(Arc::clone(handler)))
                })
                .collect(),
            None => Vec::new(),
        }
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

enum Delivery<E> {
    Plain(TypedHandler<E>),
    Meta(TypedMetaHandler<E>),
}

async fn invoke<F>(name: &'static str, future: F) -> Result<(), EventError>
where
    F: Future<Output = Result<(), EventError>>,
{
    match CatchUnwind::new(future).await {
        Ok(result) => result,
        Err(()) => Err(EventError::panicked(name)),
    }
}

struct CatchUnwind<F> {
    future: Pin<Box<F>>,
}

impl<F> CatchUnwind<F> {
    fn new(future: F) -> Self {
        Self {
            future: Box::pin(future),
        }
    }
}

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, ()>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match panic::catch_unwind(AssertUnwindSafe(|| this.future.as_mut().poll(context))) {
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(_) => Poll::Ready(Err(())),
        }
    }
}

/// Handle for a registered handler.
///
/// Dropping the handle unsubscribes the handler. [`Subscription::unsubscribe`]
/// performs the same action explicitly and reports whether the handler was
/// still registered.
pub struct Subscription {
    inner: Weak<BusInner>,
    type_id: TypeId,
    id: u64,
}

impl Subscription {
    pub fn unsubscribe(self) -> bool {
        self.remove()
    }

    fn remove(&self) -> bool {
        match self.inner.upgrade() {
            Some(inner) => inner.remove(self.type_id, self.id),
            None => false,
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.remove();
    }
}
