#![forbid(unsafe_code)]

mod bus;
mod error;
mod event;

pub use bus::{EventBus, Subscription};
pub use error::EventError;
pub use event::Event;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
