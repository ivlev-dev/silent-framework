#![forbid(unsafe_code)]

mod depth;
mod error;
mod if_header;
mod limits;
mod lock;
mod method;
mod multistatus;
mod name;
mod propfind;
mod proppatch;
mod xml;

pub use depth::Depth;
pub use error::{DavError, Result};
pub use if_header::{
    parse_if_header, EntityTag, IfCondition, IfHeader, IfItem, IfList, ResourceTag,
};
pub use limits::Limits;
pub use lock::{parse_lockinfo, LockInfo, LockScope, LockType};
pub use method::DavMethod;
pub use multistatus::{
    ActiveLock, DavProperty, DavResponse, LockDiscovery, MultiStatus, PropStat, PropValue, Status,
};
pub use name::{PropertyName, DAV_NAMESPACE};
pub use propfind::{parse_propfind, PropFind, PropFindKind};
pub use proppatch::{parse_proppatch, PatchOp, PropPatch, PropertyPatch};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
