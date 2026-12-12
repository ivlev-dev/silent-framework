use std::fmt;
use std::future::Future;
use std::sync::Arc;

use bytes::Bytes;
use silent_http::{BodyStream, Headers, RequestHead, StatusCode, StreamHandle};
use silent_ws::WsConfig;

use crate::websocket::{EchoService, WebSocketService};

#[derive(Debug, Clone)]
pub struct Request {
    pub head: RequestHead,
    pub body: Bytes,
}

impl Request {
    pub fn new(head: RequestHead, body: Bytes) -> Self {
        Self { head, body }
    }

    pub fn method(&self) -> &silent_http::Method {
        &self.head.method
    }

    pub fn path(&self) -> &[u8] {
        self.head.path()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSocketConfig {
    pub subprotocols: Vec<String>,
    pub require_subprotocol: bool,
    pub limits: WsConfig,
}

#[derive(Clone)]
pub struct WebSocketUpgrade {
    pub config: WebSocketConfig,
    pub handler: Arc<dyn WebSocketService>,
}

impl WebSocketUpgrade {
    pub fn new() -> Self {
        Self::with_config(WebSocketConfig::default())
    }

    pub fn with_config(config: WebSocketConfig) -> Self {
        Self {
            config,
            handler: Arc::new(EchoService),
        }
    }

    pub fn with_handler(mut self, handler: Arc<dyn WebSocketService>) -> Self {
        self.handler = handler;
        self
    }
}

impl Default for WebSocketUpgrade {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WebSocketUpgrade {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebSocketUpgrade")
            .field("config", &self.config)
            .field("handler", &"<dyn WebSocketService>")
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: StatusCode,
    pub headers: Headers,
    pub body: Bytes,
    pub stream: Option<StreamHandle>,
    pub upgrade: Option<WebSocketUpgrade>,
}

impl Response {
    pub fn new(status: StatusCode, body: Bytes) -> Self {
        Self {
            status,
            headers: Headers::new(),
            body,
            stream: None,
            upgrade: None,
        }
    }

    pub fn stream(
        status: StatusCode,
        headers: Headers,
        body: impl BodyStream + Send + 'static,
    ) -> Self {
        Self {
            status,
            headers,
            body: Bytes::new(),
            stream: Some(StreamHandle::new(body)),
            upgrade: None,
        }
    }

    pub fn sse(body: impl BodyStream + Send + 'static) -> Self {
        let mut headers = Headers::new();
        let _ = headers.append_static("content-type", "text/event-stream");
        let _ = headers.append_static("cache-control", "no-cache");
        Self::stream(StatusCode::OK, headers, body)
    }

    pub fn text(body: impl Into<Bytes>) -> Self {
        let mut response = Self::new(StatusCode::OK, body.into());
        let _ = response
            .headers
            .append_static("content-type", "text/plain; charset=utf-8");
        response
    }

    pub fn html(body: impl Into<Bytes>) -> Self {
        let mut response = Self::new(StatusCode::OK, body.into());
        let _ = response
            .headers
            .append_static("content-type", "text/html; charset=utf-8");
        response
    }

    pub fn empty(status: StatusCode) -> Self {
        Self::new(status, Bytes::new())
    }

    pub fn not_found() -> Self {
        Self::text("not found").status(StatusCode::NOT_FOUND)
    }

    pub fn websocket() -> Self {
        Self::websocket_with(WebSocketConfig::default())
    }

    pub fn websocket_with(config: WebSocketConfig) -> Self {
        Self::empty(StatusCode::SWITCHING_PROTOCOLS).upgrade(WebSocketUpgrade::with_config(config))
    }

    pub fn websocket_handler(handler: Arc<dyn WebSocketService>) -> Self {
        Self::empty(StatusCode::SWITCHING_PROTOCOLS)
            .upgrade(WebSocketUpgrade::new().with_handler(handler))
    }

    pub fn upgrade(mut self, upgrade: WebSocketUpgrade) -> Self {
        self.status = StatusCode::SWITCHING_PROTOCOLS;
        self.body = Bytes::new();
        self.stream = None;
        self.upgrade = Some(upgrade);
        self
    }

    pub fn is_websocket(&self) -> bool {
        self.upgrade.is_some()
    }

    pub fn is_stream(&self) -> bool {
        self.stream.is_some()
    }

    pub fn status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        let _ = self.headers.append_str(name, value);
        self
    }
}

pub trait Service {
    fn call(&self, request: Request) -> impl Future<Output = Response>;
}
