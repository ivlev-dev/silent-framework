use std::sync::Arc;

use silent_http::StatusCode;
use silent_httpd::{Message, Response, WebSocketConfig, WebSocketService, WebSocketUpgrade};

use crate::context::RequestContext;
use crate::response::IntoResponse;

pub type WsMessageHandler = Arc<dyn Fn(Message) -> Option<Message> + Send + Sync>;
pub type WsContextHandler = Arc<dyn Fn(&RequestContext, Message) -> Option<Message> + Send + Sync>;

struct MessageService {
    handler: WsMessageHandler,
}

impl WebSocketService for MessageService {
    fn on_message(&self, message: Message) -> Option<Message> {
        (self.handler)(message)
    }
}

struct ContextService {
    context: RequestContext,
    handler: WsContextHandler,
}

impl WebSocketService for ContextService {
    fn on_message(&self, message: Message) -> Option<Message> {
        (self.handler)(&self.context, message)
    }
}

#[derive(Clone)]
pub struct WebSocket {
    config: WebSocketConfig,
    handler: Arc<dyn WebSocketService>,
}

impl WebSocket {
    pub fn new<H>(handler: H) -> Self
    where
        H: Fn(Message) -> Option<Message> + Send + Sync + 'static,
    {
        Self::with_config(WebSocketConfig::default(), handler)
    }

    pub fn with_config<H>(config: WebSocketConfig, handler: H) -> Self
    where
        H: Fn(Message) -> Option<Message> + Send + Sync + 'static,
    {
        Self {
            config,
            handler: Arc::new(MessageService {
                handler: Arc::new(handler),
            }),
        }
    }

    pub fn with_service(handler: Arc<dyn WebSocketService>) -> Self {
        Self::with_service_config(WebSocketConfig::default(), handler)
    }

    pub fn with_service_config(
        config: WebSocketConfig,
        handler: Arc<dyn WebSocketService>,
    ) -> Self {
        Self { config, handler }
    }

    pub fn with_context<H>(context: RequestContext, handler: H) -> Self
    where
        H: Fn(&RequestContext, Message) -> Option<Message> + Send + Sync + 'static,
    {
        Self::with_context_config(WebSocketConfig::default(), context, handler)
    }

    pub fn with_context_config<H>(
        config: WebSocketConfig,
        context: RequestContext,
        handler: H,
    ) -> Self
    where
        H: Fn(&RequestContext, Message) -> Option<Message> + Send + Sync + 'static,
    {
        Self {
            config,
            handler: Arc::new(ContextService {
                context,
                handler: Arc::new(handler),
            }),
        }
    }

    pub fn config(&self) -> &WebSocketConfig {
        &self.config
    }

    pub fn service(&self) -> Arc<dyn WebSocketService> {
        Arc::clone(&self.handler)
    }

    pub fn into_upgrade(self) -> WebSocketUpgrade {
        WebSocketUpgrade::with_config(self.config).with_handler(self.handler)
    }
}

impl std::fmt::Debug for WebSocket {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WebSocket")
            .field("config", &self.config)
            .field("handler", &"<dyn WebSocketService>")
            .finish()
    }
}

impl IntoResponse for WebSocket {
    fn into_response(self) -> Response {
        Response::empty(StatusCode::SWITCHING_PROTOCOLS).upgrade(self.into_upgrade())
    }
}

pub type Ws = WebSocket;
