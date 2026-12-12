#![forbid(unsafe_code)]

mod bus;
mod error;
mod event;
mod outbox;
mod persistent;

pub use bus::{EventBus, EventBusConfig, Subscription};
pub use error::EventError;
pub use event::{Event, EventEnvelope};
pub use outbox::{Backoff, MemoryOutbox, Outbox, OutboxError, OutboxRecord};
pub use persistent::{DispatchReport, PersistentBus};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
