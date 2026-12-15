#![forbid(unsafe_code)]

mod broker;
mod bus;
mod error;
mod event;
mod outbox;
mod persistent;
mod scheduler;

pub use broker::{
    BridgeReport, BrokerBridge, BrokerDelivery, BrokerError, BrokerMessage, BrokerStats,
    EventBroker, MemoryBroker,
};
pub use bus::{EventBus, EventBusConfig, Subscription};
pub use error::EventError;
pub use event::{Event, EventEnvelope};
pub use outbox::{Backoff, MemoryOutbox, Outbox, OutboxError, OutboxRecord};
pub use persistent::{DispatchReport, PersistentBus};
pub use scheduler::{EventScheduler, ScheduledEvent, SchedulerError};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
