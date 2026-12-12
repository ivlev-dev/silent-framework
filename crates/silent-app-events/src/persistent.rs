use std::any::type_name;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::SystemTime;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::{Event, EventBus, EventEnvelope, EventError, Outbox, OutboxError, OutboxRecord};

type RouteFuture = Pin<Box<dyn Future<Output = Result<(), EventError>> + Send + 'static>>;
type Route = Arc<dyn Fn(Value, u32, SystemTime) -> RouteFuture + Send + Sync + 'static>;

/// Result of one [`PersistentBus::dispatch_pending`] pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchReport {
    pub delivered: usize,
    pub failed: usize,
    pub errors: Vec<EventError>,
}

impl DispatchReport {
    pub fn is_success(&self) -> bool {
        self.failed == 0
    }
}

/// An [`EventBus`] backed by an [`Outbox`] for durable, at-least-once
/// delivery.
///
/// [`PersistentBus::publish`] serializes the event, appends it to the outbox,
/// and then drains the pending records. A record is acknowledged with
/// [`Outbox::mark_delivered`] only after every matching handler succeeds; a
/// handler failure or a crash before acknowledgement leaves the record pending,
/// so [`PersistentBus::dispatch_pending`] can replay it later.
///
/// Replay is at-least-once. Handlers must tolerate duplicates, for example by
/// recording the envelope identifier or a payload-level deduplication key.
///
/// The outbox is local to this process unless the concrete [`Outbox`]
/// implementation persists records elsewhere. The bus itself never delivers
/// across processes or nodes.
pub struct PersistentBus<O: Outbox> {
    bus: EventBus,
    outbox: Arc<O>,
    routes: RwLock<HashMap<&'static str, Route>>,
    batch_limit: usize,
}

impl<O: Outbox> PersistentBus<O> {
    pub fn new(bus: EventBus, outbox: O) -> Self {
        Self::from_shared(bus, Arc::new(outbox))
    }

    pub fn from_shared(bus: EventBus, outbox: Arc<O>) -> Self {
        Self {
            bus,
            outbox,
            routes: RwLock::new(HashMap::new()),
            batch_limit: 256,
        }
    }

    pub fn bus(&self) -> &EventBus {
        &self.bus
    }

    pub fn outbox(&self) -> &O {
        &self.outbox
    }

    pub fn with_batch_limit(mut self, limit: usize) -> Self {
        self.batch_limit = limit.max(1);
        self
    }

    /// Registers the decoder used to replay events of type `E`.
    ///
    /// Replay only covers registered types. Returns `true` when the route is
    /// new and `false` when a route for the same type replaced an older one.
    pub fn register<E>(&self) -> bool
    where
        E: Event + Serialize + DeserializeOwned,
    {
        let bus = self.bus.clone();
        let name = type_name::<E>();
        let route: Route = Arc::new(
            move |payload: Value, attempts: u32, created_at: SystemTime| {
                let bus = bus.clone();
                let route_future: RouteFuture = Box::pin(async move {
                    let event: E =
                        serde_json::from_value(payload).map_err(|error| EventError::Outbox {
                            message: format!("failed to decode {name}: {error}"),
                        })?;
                    let envelope = EventEnvelope::new(event, name)
                        .with_attempts(attempts)
                        .with_timestamp(created_at);
                    bus.publish_envelope(envelope).await
                });
                route_future
            },
        );
        self.write_routes().insert(name, route).is_none()
    }

    /// Serializes `event`, appends it to the outbox, and drains pending records.
    ///
    /// An `Err` means the event was not persisted (serialization or outbox
    /// failure). A successful append always returns a report; handler failures
    /// are reported in it and leave the record pending for retry.
    pub async fn publish<E>(&self, event: E) -> Result<DispatchReport, EventError>
    where
        E: Event + Serialize,
    {
        let payload = serde_json::to_value(&event).map_err(|error| EventError::Outbox {
            message: format!("failed to encode {}: {error}", type_name::<E>()),
        })?;
        let record = OutboxRecord::new(type_name::<E>(), payload);
        self.outbox.append(record).await.map_err(EventError::from)?;
        self.dispatch_pending().await
    }

    /// Replays pending records through the registered routes.
    ///
    /// Records are processed in outbox order, up to the configured batch limit.
    /// A delivered record is removed from the outbox; a failed record gets
    /// `attempts + 1` and stays available according to the outbox retry policy.
    /// Records without a registered route are marked as failed.
    pub async fn dispatch_pending(&self) -> Result<DispatchReport, EventError> {
        let records = self
            .outbox
            .pending(self.batch_limit)
            .await
            .map_err(EventError::from)?;
        let mut report = DispatchReport::default();

        for record in records {
            let OutboxRecord {
                id,
                name,
                payload,
                created_at,
                attempts,
                ..
            } = record;
            let Some(route) = self.route_for(&name) else {
                match self
                    .outbox
                    .mark_failed(id, "no route registered for event")
                    .await
                {
                    Ok(()) | Err(OutboxError::NotFound { .. }) => {}
                    Err(error) => return Err(EventError::from(error)),
                }
                report.failed += 1;
                report.errors.push(EventError::Outbox {
                    message: format!("no route registered for {name}"),
                });
                continue;
            };

            match route(payload, attempts, created_at).await {
                Ok(()) => {
                    self.acknowledge(id).await?;
                    report.delivered += 1;
                }
                Err(error) => {
                    match self.outbox.mark_failed(id, &error.to_string()).await {
                        Ok(()) | Err(OutboxError::NotFound { .. }) => {}
                        Err(failure) => return Err(EventError::from(failure)),
                    }
                    report.failed += 1;
                    report.errors.push(error);
                }
            }
        }

        Ok(report)
    }

    async fn acknowledge(&self, id: u64) -> Result<(), EventError> {
        match self.outbox.mark_delivered(id).await {
            Ok(()) | Err(OutboxError::NotFound { .. }) => Ok(()),
            Err(error) => Err(EventError::from(error)),
        }
    }

    fn route_for(&self, name: &str) -> Option<Route> {
        self.read_routes().get(name).cloned()
    }

    fn read_routes(&self) -> RwLockReadGuard<'_, HashMap<&'static str, Route>> {
        match self.routes.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn write_routes(&self) -> RwLockWriteGuard<'_, HashMap<&'static str, Route>> {
        match self.routes.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}
