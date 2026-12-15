#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

#[cfg(not(target_os = "linux"))]
compile_error!("silent-io поддерживает только Linux");

mod addr;
mod blocking;
mod ecn;
mod error;
mod file;
mod fixed;
mod op;
mod provided;
mod reactor;
mod runtime;
mod signal;
mod slab;
mod tcp;
mod time;
mod udp;
mod waker;

pub use blocking::{spawn_blocking, BlockingTask};
pub use ecn::EcnCodepoint;
pub use error::{Error, Result};
pub use file::{File, FileMetadata, Metadata, OpenOptions, Permissions};
pub use runtime::{block_on, spawn, spawn_detached, JoinHandle, Runtime};
pub use signal::{Signal, SignalListener};
pub use std::net::Shutdown;
pub use tcp::{TcpListener, TcpStream, ZERO_COPY_THRESHOLD};
pub use time::{sleep, timeout, Sleep};
pub use udp::UdpSocket;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
