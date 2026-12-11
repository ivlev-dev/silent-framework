use std::future::Future;
use std::pin::Pin;

use silent_httpd::Response;

use crate::context::RequestContext;

pub type BoxFuture = Pin<Box<dyn Future<Output = Response> + 'static>>;

pub trait Handler: Send + Sync + 'static {
    fn call(&self, ctx: RequestContext) -> BoxFuture;
}

impl<F, Fut, R> Handler for F
where
    F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = R> + 'static,
    R: crate::response::IntoResponse + 'static,
{
    fn call(&self, ctx: RequestContext) -> BoxFuture {
        let future = self(ctx);
        Box::pin(async move { future.await.into_response() })
    }
}

pub(crate) struct StaticHandler(pub(crate) Response);

impl Handler for StaticHandler {
    fn call(&self, _ctx: RequestContext) -> BoxFuture {
        let response = self.0.clone();
        Box::pin(async move { response })
    }
}
