use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use silent_http::HeaderValue;

use crate::context::RequestContext;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};

pub const REQUEST_ID_HEADER: &str = "x-request-id";
const MAX_REQUEST_ID_LEN: usize = 128;

static REQUEST_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId;

impl RequestId {
    pub fn new() -> Self {
        Self
    }
}

impl Middleware for RequestId {
    fn call(&self, mut ctx: RequestContext, next: Next) -> BoxFuture {
        let request_id = match ctx.header_str(REQUEST_ID_HEADER) {
            Some(value) if is_valid_id(value) => value.trim().to_owned(),
            _ => generate_request_id(),
        };
        ctx.set_request_id(request_id.clone());
        Box::pin(async move {
            let mut response = next.run(ctx).await;
            let _ = response.headers.insert_str(REQUEST_ID_HEADER, &request_id);
            response
        })
    }
}

pub fn generate_request_id() -> String {
    let counter = REQUEST_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or_default();
    let mut id = String::with_capacity(32);
    let _ = write!(&mut id, "{nanos:016x}{counter:016x}");
    id
}

fn is_valid_id(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && value.len() <= MAX_REQUEST_ID_LEN
        && HeaderValue::parse(value.as_bytes()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_are_unique() {
        let first = generate_request_id();
        let second = generate_request_id();
        assert_ne!(first, second);
        assert_eq!(first.len(), 32);
    }

    #[test]
    fn rejects_control_characters() {
        assert!(!is_valid_id("abc\r\nx-injected: 1"));
        assert!(is_valid_id("abc-123"));
    }
}
