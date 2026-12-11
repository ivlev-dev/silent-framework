use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};

use crate::{Event, EventError};

type HandlerFuture = Pin<Box<dyn Future<Output = Result<(), EventError>> + Send + 'static>>;
type TypedHandler<E> = Arc<dyn Fn(E) -> HandlerFuture + Send + Sync + 'static>;

struct Subscriber {
    id: u64,
    handler: Box<dyn Any + Send + Sync>,
}

#[derive(Default)]
struct BusInner {
    next_id: AtomicU64,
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
}

/// In-process typed event bus.
///
/// Each worker should own its own bus: registration and delivery happen inside
/// the current process only. The bus is `Send + Sync` and can be shared between
/// threads through `Arc`, but it does not distribute events across workers,
/// processes, or nodes.
#[derive(Clone)]
pub struct EventBus {
    inner: Arc<BusInner>,
}

impl EventBus {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(BusInner::default()),
        }
    }

    /// Registers an async handler for events of type `E`.
    ///
    /// The returned [`Subscription`] keeps the handler registered; dropping it
    /// unsubscribes automatically.
    pub fn subscribe<E, F, Fut>(&self, handler: F) -> Subscription
    where
        E: Event,
        F: Fn(E) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), EventError>> + Send + 'static,
    {
        let typed: TypedHandler<E> = Arc::new(move |event: E| {
            let future = handler(event);
            Box::pin(future) as HandlerFuture
        });
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let type_id = TypeId::of::<E>();
        self.inner
            .write()
            .entry(type_id)
            .or_default()
            .push(Subscriber {
                id,
                handler: Box::new(typed),
            });
        Subscription {
            inner: Arc::downgrade(&self.inner),
            type_id,
            id,
        }
    }

    /// Delivers an event to every handler registered for `E`, in subscription
    /// order.
    ///
    /// A failing handler does not stop the remaining handlers. If any handler
    /// fails, all failures are returned wrapped in [`EventError::Handlers`].
    pub async fn publish<E: Event>(&self, event: E) -> Result<(), EventError> {
        let handlers = self.handlers_for::<E>();
        let mut errors = Vec::new();
        for handler in handlers {
            if let Err(error) = handler(event.clone()).await {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(EventError::Handlers(errors))
        }
    }

    /// Returns the number of active handlers for `E`.
    pub fn subscriber_count<E: Event>(&self) -> usize {
        self.inner
            .read()
            .get(&TypeId::of::<E>())
            .map_or(0, Vec::len)
    }

    fn handlers_for<E: Event>(&self) -> Vec<TypedHandler<E>> {
        let subscribers = self.inner.read();
        match subscribers.get(&TypeId::of::<E>()) {
            Some(entries) => entries
                .iter()
                .filter_map(|entry| entry.handler.downcast_ref::<TypedHandler<E>>().cloned())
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
