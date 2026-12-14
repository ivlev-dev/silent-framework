use std::any::Any;
use std::future::Future;
use std::sync::Arc;

use silent_http::StatusCode;
use silent_httpd::Response;

use crate::context::RequestContext;
use crate::handler::{BoxFuture, Handler};

pub struct Next {
    inner: Option<Box<dyn FnOnce(RequestContext) -> BoxFuture + 'static>>,
}

impl Next {
    pub(crate) fn new<F>(next: F) -> Self
    where
        F: FnOnce(RequestContext) -> BoxFuture + 'static,
    {
        Self {
            inner: Some(Box::new(next)),
        }
    }

    pub fn run(mut self, ctx: RequestContext) -> BoxFuture {
        match self.inner.take() {
            Some(next) => next(ctx),
            None => Box::pin(async {
                Response::text("middleware chain exhausted")
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
            }),
        }
    }
}

pub trait Middleware: Send + Sync + 'static {
    fn call(&self, ctx: RequestContext, next: Next) -> BoxFuture;

    fn as_any(&self) -> Option<&dyn Any> {
        None
    }
}

impl<F, Fut> Middleware for F
where
    F: Fn(RequestContext, Next) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response> + 'static,
{
    fn call(&self, ctx: RequestContext, next: Next) -> BoxFuture {
        let future = self(ctx, next);
        Box::pin(future)
    }
}

pub(crate) fn run_chain(
    middleware: Vec<Arc<dyn Middleware>>,
    index: usize,
    terminal: Arc<dyn Handler>,
    ctx: RequestContext,
) -> BoxFuture {
    match middleware.get(index) {
        None => terminal.call(ctx),
        Some(entry) => {
            let entry = Arc::clone(entry);
            Box::pin(async move {
                let next = Next::new(move |ctx| {
                    run_chain(middleware, index + 1, Arc::clone(&terminal), ctx)
                });
                entry.call(ctx, next).await
            })
        }
    }
}
