#![forbid(unsafe_code)]

//! In-memory entity storage with async repositories and optimistic transactions.
//!
//! The crate deliberately has no runtime or I/O dependencies: every operation
//! completes on the first poll of its future. The same trait surface is intended
//! to be implemented by SQL backends later.

pub mod cache;
mod entity;
mod error;
mod memory;
pub mod postgres;
mod query;
mod repository;
mod state;
mod unit;

pub use entity::Entity;
pub use error::OrmError;
pub use memory::MemoryRepository;
pub use query::Query;
pub use repository::Repository;
pub use unit::UnitOfWork;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
