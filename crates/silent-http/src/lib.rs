#![forbid(unsafe_code)]

mod body;
pub mod cache;
pub mod conditional;
mod error;
pub mod h2;
mod header;
mod headers;
mod limits;
mod method;
pub mod negotiation;
pub mod range;
pub mod representation;
mod request;
mod response;
mod status;
mod stream;
mod util;
mod version;

pub use body::{BodyDecoder, BodyEvent, BodyKind};
pub use error::HttpError;
pub use header::{HeaderName, HeaderValue};
pub use headers::Headers;
pub use limits::Limits;
pub use method::Method;
pub use request::{Progress, RequestDecoder, RequestHead};
pub use response::{RequestContext, ResponseEncoder, ResponseHead};
pub use status::StatusCode;
pub use stream::{
    sse_body, BodySendError, BodySender, BodyStream, ChannelBody, SseEvent, StreamBody,
    StreamHandle, DEFAULT_CHANNEL_CAPACITY, MAX_STREAM_CHUNK,
};
pub use version::Version;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
