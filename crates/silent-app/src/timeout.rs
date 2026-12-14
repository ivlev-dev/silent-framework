use std::time::Duration;

use silent_http::StatusCode;
use silent_httpd::Response;

use crate::context::RequestContext;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeout {
    duration: Duration,
}

impl Timeout {
    pub fn new(duration: Duration) -> Self {
        Self { duration }
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }
}

impl Middleware for Timeout {
    fn call(&self, ctx: RequestContext, next: Next) -> BoxFuture {
        let duration = self.duration;
        let future = next.run(ctx);
        Box::pin(async move {
            match silent_io::timeout(duration, future).await {
                Ok(response) => response,
                Err(silent_io::Error::TimedOut) => {
                    Response::text("request timeout").status(StatusCode::GATEWAY_TIMEOUT)
                }
                Err(_) => {
                    Response::text("request failed").status(StatusCode::INTERNAL_SERVER_ERROR)
                }
            }
        })
    }
}
