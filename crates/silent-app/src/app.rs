use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde::de::DeserializeOwned;
use silent_http::{Method, StatusCode};
use silent_httpd::{Message, Request, Response, Service, WebSocketConfig, WebSocketService};

use crate::config::{Config, ConfigError};
use crate::context::RequestContext;
use crate::cors::{Cors, CorsConfig};
use crate::csrf::{Csrf, CsrfConfig};
use crate::di::{AppContext, DiError, Injectable};
use crate::error::AppError;
use crate::handler::{BoxFuture, Handler, StaticHandler};
use crate::hot_reload::HotConfig;
use crate::jwt::{Jwt, JwtAuth, JwtConfig};
use crate::lifecycle::{Lifecycle, LifecycleErrors};
use crate::metrics::{Metrics, MetricsMiddleware};
use crate::middleware::{run_chain, Middleware};
use crate::router::RoutePattern;
use crate::security_headers::{SecurityHeaders, SecurityHeadersConfig};
use crate::session::{MemorySessionStore, SessionConfig, SessionMiddleware, SessionStore};
use crate::state::StateMap;
use crate::timeout::Timeout;
use crate::url::{join_paths, parse_query};
use crate::websocket::WebSocket;

#[derive(Clone)]
struct Route {
    method: Method,
    pattern: RoutePattern,
    handler: Arc<dyn Handler>,
}

impl Route {
    fn with_prefix(&self, prefix: &str) -> Self {
        Self {
            method: self.method.clone(),
            pattern: self.pattern.with_prefix(prefix),
            handler: Arc::clone(&self.handler),
        }
    }
}

type Resolved = (u32, HashMap<String, String>, Arc<dyn Handler>, Arc<str>);

pub trait Controller {
    fn register(self, app: App) -> App;
}

#[derive(Clone)]
pub struct App {
    state: StateMap,
    routes: Vec<Route>,
    middleware: Vec<Arc<dyn Middleware>>,
    lifecycle: Lifecycle,
    prefix: String,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            state: StateMap::new(),
            routes: Vec::new(),
            middleware: Vec::new(),
            lifecycle: Lifecycle::default(),
            prefix: "/".to_owned(),
        }
    }

    pub fn with_state<T>(mut self, value: T) -> Self
    where
        T: Send + Sync + 'static,
    {
        self.state.insert(value);
        self
    }

    pub fn state_map(&self) -> &StateMap {
        &self.state
    }

    pub fn state<T>(&self) -> Option<Arc<T>>
    where
        T: Send + Sync + 'static,
    {
        self.state.get::<T>()
    }

    pub fn has_state<T>(&self) -> bool
    where
        T: Send + Sync + 'static,
    {
        self.state.contains::<T>()
    }

    pub fn config(mut self, config: Config) -> Self {
        self.state.insert(config);
        self
    }

    pub fn with_hot_config(mut self, hot: HotConfig) -> Self {
        self.state.insert(hot);
        self
    }

    pub fn hot_config(&self) -> Option<HotConfig> {
        self.state::<HotConfig>().map(|hot| (*hot).clone())
    }

    pub fn config_opt<T>(&self, key: &str) -> Option<T>
    where
        T: DeserializeOwned,
    {
        if let Some(hot) = self.state::<HotConfig>() {
            return hot.current().get::<T>(key).ok().flatten();
        }
        self.state::<Config>()?.get::<T>(key).ok().flatten()
    }

    pub fn config_require<T>(&self, key: &str) -> Result<T, ConfigError>
    where
        T: DeserializeOwned,
    {
        if let Some(hot) = self.state::<HotConfig>() {
            return hot.current().require(key);
        }
        match self.state::<Config>() {
            Some(config) => config.require(key),
            None => Err(ConfigError::invalid(key, "configuration is not registered")),
        }
    }

    pub fn with_sessions(self, config: SessionConfig) -> Self {
        self.with_session_store(config, MemorySessionStore::new())
    }

    pub fn sessions(self, config: SessionConfig) -> Self {
        self.with_sessions(config)
    }

    pub fn with_session_store<S>(mut self, config: SessionConfig, store: S) -> Self
    where
        S: SessionStore,
    {
        let store: Arc<dyn SessionStore> = Arc::new(store);
        let middleware = SessionMiddleware::with_shared_store(config.clone(), store);
        self.middleware.retain(|entry| {
            !entry
                .as_any()
                .and_then(|value| value.downcast_ref::<SessionMiddleware>())
                .is_some()
        });
        self.state.insert(config);
        self.middleware.push(Arc::new(middleware));
        self
    }

    pub fn session_store<S>(self, store: S) -> Self
    where
        S: SessionStore,
    {
        let config = match self.state::<SessionConfig>() {
            Some(config) => (*config).clone(),
            None => SessionConfig::default(),
        };
        self.with_session_store(config, store)
    }

    pub fn with_jwt(mut self, jwt: Jwt) -> Self {
        let middleware = JwtAuth::new(jwt.clone());
        self.middleware.retain(|entry| {
            !entry
                .as_any()
                .and_then(|value| value.downcast_ref::<JwtAuth>())
                .is_some()
        });
        self.state.insert(jwt);
        self.middleware.push(Arc::new(middleware));
        self
    }

    pub fn jwt(self, config: JwtConfig) -> Self {
        self.with_jwt(Jwt::new(config))
    }

    pub fn on_startup<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), AppError>> + 'static,
    {
        self.lifecycle.on_startup(hook);
        self
    }

    pub fn on_shutdown<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), AppError>> + 'static,
    {
        self.lifecycle.on_shutdown(hook);
        self
    }

    pub async fn startup(&self) -> Result<(), AppError> {
        self.lifecycle.startup().await
    }

    pub async fn shutdown(&self) -> Result<(), LifecycleErrors> {
        self.lifecycle.shutdown().await
    }

    pub fn provide<T>(mut self, value: T) -> Self
    where
        T: Send + Sync + 'static,
    {
        self.state.insert(value);
        self
    }

    pub fn provide_arc<T>(mut self, value: Arc<T>) -> Self
    where
        T: Send + Sync + 'static,
    {
        self.state.insert_arc(value);
        self
    }

    pub fn provide_injectable<T>(self) -> Result<Self, DiError>
    where
        T: Injectable + Clone + Send + Sync + 'static,
    {
        let context = AppContext::from_app(self.clone());
        let value = <T as Injectable>::inject(&context)?;
        Ok(self.provide(value))
    }

    pub fn provide_injectable_arc<T>(self) -> Result<Self, DiError>
    where
        T: Injectable + Send + Sync + 'static,
    {
        let context = AppContext::from_app(self.clone());
        let value = <T as Injectable>::inject(&context)?;
        Ok(self.provide_arc(Arc::new(value)))
    }

    pub fn context(&self) -> AppContext {
        AppContext::from_app(self.clone())
    }

    pub fn route<H>(mut self, method: Method, path: &str, handler: H) -> Self
    where
        H: Handler,
    {
        let pattern = RoutePattern::new(&join_paths(&self.prefix, path));
        self.routes.push(Route {
            method,
            pattern,
            handler: Arc::new(handler),
        });
        self
    }

    pub fn get<H>(self, path: &str, handler: H) -> Self
    where
        H: Handler,
    {
        self.route(Method::Get, path, handler)
    }

    pub fn post<H>(self, path: &str, handler: H) -> Self
    where
        H: Handler,
    {
        self.route(Method::Post, path, handler)
    }

    pub fn put<H>(self, path: &str, handler: H) -> Self
    where
        H: Handler,
    {
        self.route(Method::Put, path, handler)
    }

    pub fn delete<H>(self, path: &str, handler: H) -> Self
    where
        H: Handler,
    {
        self.route(Method::Delete, path, handler)
    }

    pub fn patch<H>(self, path: &str, handler: H) -> Self
    where
        H: Handler,
    {
        self.route(Method::Patch, path, handler)
    }

    pub fn options<H>(self, path: &str, handler: H) -> Self
    where
        H: Handler,
    {
        self.route(Method::Options, path, handler)
    }

    pub fn ws<H>(self, path: &str, handler: H) -> Self
    where
        H: Fn(Message) -> Option<Message> + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        self.ws_register(path, move |_ctx| {
            let handler = Arc::clone(&handler);
            WebSocket::new(move |message| (*handler)(message))
        })
    }

    pub fn ws_with<H>(self, path: &str, config: WebSocketConfig, handler: H) -> Self
    where
        H: Fn(Message) -> Option<Message> + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        self.ws_register(path, move |_ctx| {
            let config = config.clone();
            let handler = Arc::clone(&handler);
            WebSocket::with_config(config, move |message| (*handler)(message))
        })
    }

    pub fn ws_async<H, Fut>(self, path: &str, handler: H) -> Self
    where
        H: Fn(Message) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Message>> + 'static,
    {
        let handler = Arc::new(handler);
        self.ws_register(path, move |_ctx| {
            let handler = Arc::clone(&handler);
            WebSocket::new_async(move |message| (*handler)(message))
        })
    }

    pub fn ws_async_ctx<H, Fut>(self, path: &str, handler: H) -> Self
    where
        H: Fn(&RequestContext, Message) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Message>> + 'static,
    {
        let handler = Arc::new(handler);
        self.ws_register(path, move |ctx| {
            let handler = Arc::clone(&handler);
            WebSocket::with_async_context(ctx, move |context, message| (*handler)(context, message))
        })
    }

    pub fn ws_ctx<H>(self, path: &str, handler: H) -> Self
    where
        H: Fn(&RequestContext, Message) -> Option<Message> + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        self.ws_register(path, move |ctx| {
            let handler = Arc::clone(&handler);
            WebSocket::with_context(ctx, move |context, message| (*handler)(context, message))
        })
    }

    pub fn ws_ctx_with<H>(self, path: &str, config: WebSocketConfig, handler: H) -> Self
    where
        H: Fn(&RequestContext, Message) -> Option<Message> + Send + Sync + 'static,
    {
        let handler = Arc::new(handler);
        self.ws_register(path, move |ctx| {
            let config = config.clone();
            let handler = Arc::clone(&handler);
            WebSocket::with_context_config(config, ctx, move |context, message| {
                (*handler)(context, message)
            })
        })
    }

    pub fn ws_service(self, path: &str, service: Arc<dyn WebSocketService>) -> Self {
        self.ws_register(path, move |_ctx| {
            WebSocket::with_service(Arc::clone(&service))
        })
    }

    pub fn ws_service_with(
        self,
        path: &str,
        config: WebSocketConfig,
        service: Arc<dyn WebSocketService>,
    ) -> Self {
        self.ws_register(path, move |_ctx| {
            WebSocket::with_service_config(config.clone(), Arc::clone(&service))
        })
    }

    fn ws_register<F>(self, path: &str, build: F) -> Self
    where
        F: Fn(RequestContext) -> WebSocket + Send + Sync + 'static,
    {
        self.get(path, move |ctx: RequestContext| {
            let websocket = build(ctx);
            async move { websocket }
        })
    }

    pub fn with_middleware<M>(mut self, middleware: M) -> Self
    where
        M: Middleware,
    {
        self.middleware.push(Arc::new(middleware));
        self
    }

    pub fn with_metrics(self) -> Self {
        self.with_metrics_instance(Metrics::new())
    }

    pub fn with_csrf(self, config: CsrfConfig) -> Self {
        self.with_middleware(Csrf::new(config))
    }

    pub fn with_security_headers(self, config: SecurityHeadersConfig) -> Self {
        self.with_middleware(SecurityHeaders::new(config))
    }

    pub fn with_cors(self, config: CorsConfig) -> Self {
        self.with_middleware(Cors::new(config))
    }

    pub fn with_timeout(self, duration: Duration) -> Self {
        self.with_middleware(Timeout::new(duration))
    }

    pub fn with_metrics_instance(self, metrics: Metrics) -> Self {
        let middleware = MetricsMiddleware::new(metrics.clone());
        self.with_state(metrics).with_middleware(middleware)
    }

    pub fn metrics(&self) -> Option<Metrics> {
        self.state::<Metrics>().map(|metrics| (*metrics).clone())
    }

    pub fn scope<F>(mut self, prefix: &str, build: F) -> Self
    where
        F: FnOnce(App) -> App,
    {
        let child = App {
            state: self.state.clone(),
            routes: Vec::new(),
            middleware: Vec::new(),
            lifecycle: Lifecycle::default(),
            prefix: join_paths(&self.prefix, prefix),
        };
        let child = build(child);
        self.routes.extend(child.routes);
        self.middleware.extend(child.middleware);
        self.lifecycle.extend(child.lifecycle);
        self.state.merge(&child.state);
        self
    }

    pub fn mount(mut self, prefix: &str, other: App) -> Self {
        let base = join_paths(&self.prefix, prefix);
        for route in &other.routes {
            self.routes.push(route.with_prefix(&base));
        }
        self.middleware.extend(other.middleware);
        self.lifecycle.extend(other.lifecycle);
        self.state.merge(&other.state);
        self
    }

    pub fn controller<C>(self, controller: C) -> Self
    where
        C: Controller,
    {
        controller.register(self)
    }

    pub fn inject_controller<C>(self) -> Result<Self, DiError>
    where
        C: Controller + Injectable,
    {
        let context = AppContext::from_app(self.clone());
        let controller = <C as Injectable>::inject(&context)?;
        Ok(controller.register(self))
    }

    pub fn handle(&self, request: Request) -> BoxFuture {
        self.dispatch(request)
    }

    fn dispatch(&self, request: Request) -> BoxFuture {
        let query = parse_query(&request.head.target);
        let path = String::from_utf8_lossy(request.path()).into_owned();
        let method = request.method().clone();

        let mut allowed = BTreeSet::new();
        let mut matched: Option<Resolved> = None;

        for route in &self.routes {
            if let Some(params) = route.pattern.capture(&path) {
                allowed.insert(route.method.to_string());
                if route.method == method {
                    let score = route.pattern.specificity();
                    if matched
                        .as_ref()
                        .is_none_or(|(current, _, _, _)| score > *current)
                    {
                        matched = Some((
                            score,
                            params,
                            Arc::clone(&route.handler),
                            Arc::from(route.pattern.raw()),
                        ));
                    }
                }
            }
        }

        if matched.is_none() && method == Method::Head {
            for route in &self.routes {
                if route.method == Method::Get {
                    if let Some(params) = route.pattern.capture(&path) {
                        let score = route.pattern.specificity();
                        if matched
                            .as_ref()
                            .is_none_or(|(current, _, _, _)| score > *current)
                        {
                            matched = Some((
                                score,
                                params,
                                Arc::clone(&route.handler),
                                Arc::from(route.pattern.raw()),
                            ));
                        }
                    }
                }
            }
        }

        if let Some((_, params, handler, template)) = matched {
            let mut context = RequestContext::new(request, params, query, self.state.clone());
            context.set_route_template(template);
            return run_chain(self.middleware.clone(), 0, handler, context);
        }

        if allowed.contains("GET") {
            allowed.insert("HEAD".to_owned());
        }
        if !allowed.is_empty() {
            allowed.insert("OPTIONS".to_owned());
        }
        let allow_header = allowed.iter().cloned().collect::<Vec<_>>().join(", ");

        let terminal: Arc<dyn Handler> = if method == Method::Options && !allowed.is_empty() {
            let mut response = Response::empty(StatusCode::NO_CONTENT);
            if !allow_header.is_empty() {
                let _ = response.headers.append_str("allow", &allow_header);
            }
            Arc::new(StaticHandler(response))
        } else if !allowed.is_empty() {
            let mut response =
                Response::text("method not allowed").status(StatusCode::METHOD_NOT_ALLOWED);
            if !allow_header.is_empty() {
                let _ = response.headers.append_str("allow", &allow_header);
            }
            Arc::new(StaticHandler(response))
        } else {
            Arc::new(StaticHandler(Response::not_found()))
        };

        let mut context = RequestContext::new(request, HashMap::new(), query, self.state.clone());
        context.set_route_template("unmatched");
        run_chain(self.middleware.clone(), 0, terminal, context)
    }
}

impl Service for App {
    async fn call(&self, request: Request) -> Response {
        let is_head = matches!(request.method(), Method::Head);
        let mut response = self.dispatch(request).await;
        if is_head {
            response.body = Bytes::new();
            response.headers.remove_str("content-length");
        }
        response
    }
}
