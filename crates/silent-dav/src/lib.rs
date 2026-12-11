#![forbid(unsafe_code)]

mod backend;
mod depth;
mod error;
mod fs;
mod if_header;
mod limits;
mod lock;
mod memory;
mod method;
mod multistatus;
mod name;
mod path;
mod propfind;
mod proppatch;
mod service;
mod xml;

pub use backend::{
    CopyOutcome, DavBackend, DavLimits, LockHandle, LockRequest, LockTokens, PutOutcome,
    ResourceStat,
};
pub use depth::Depth;
pub use error::{DavError, Result};
pub use fs::FsDav;
pub use if_header::{
    parse_if_header, EntityTag, IfCondition, IfHeader, IfItem, IfList, ResourceTag,
};
pub use limits::Limits;
pub use lock::{parse_lockinfo, LockInfo, LockScope, LockType};
pub use memory::MemoryDav;
pub use method::DavMethod;
pub use multistatus::{
    ActiveLock, DavProperty, LockDiscovery, MultiStatus, MultiStatusResponse, PropStat, PropValue,
    Status,
};
pub use name::{PropertyName, DAV_NAMESPACE};
pub use path::DavPath;
pub use propfind::{parse_propfind, PropFind, PropFindKind};
pub use proppatch::{parse_proppatch, PatchOp, PropPatch, PropertyPatch};
pub use service::{DavRequest, DavResponse, DavService};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
