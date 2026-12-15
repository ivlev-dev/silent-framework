#![forbid(unsafe_code)]

extern crate self as silent_app;

mod app;
mod auth;
pub mod brute_force;
mod config;
mod context;
mod cookies;
mod cors;
mod csrf;
mod di;
mod error;
mod extract;
mod form;
mod handler;
mod health;
mod hot_reload;
mod json_limits;
mod jwt;
mod lifecycle;
mod logging;
mod metrics;
mod middleware;
pub mod modules;
pub mod negotiation;
mod observability;
pub mod password;
mod query;
mod ratelimit;
mod request_id;
mod response;
mod router;
mod security_headers;
mod session;
#[cfg(feature = "tsx")]
mod ssr;
mod state;
mod timeout;
mod url;
pub mod validation;
mod websocket;

pub use app::{App, Controller};
pub use auth::{
    Auth, AuthMiddleware, AuthState, AuthVerifier, AuthVerifyFn, Authenticated, Authenticator,
    Basic, BasicAuth, Bearer, BearerAuth, BASIC_CHALLENGE, BEARER_CHALLENGE,
};
pub use config::{Config, ConfigError};
pub use context::RequestContext;
pub use cookies::{Cookies, SameSite, SetCookie, SetCookies};
pub use cors::{Cors, CorsConfig};
pub use csrf::{Csrf, CsrfConfig, CsrfToken, CSRF_FIELD, CSRF_HEADER, CSRF_SESSION_KEY};
pub use di::{AppContext, DiError, Injectable};
pub use error::AppError;
pub use extract::{FromRequest, Header, Path};
pub use form::{BodyLimit, Form, DEFAULT_FORM_BODY_LIMIT};
pub use handler::{BoxFuture, Handler};
pub use health::Health;
pub use hot_reload::HotConfig;
pub use json_limits::*;
pub use jwt::{
    Audience, Jwt, JwtAlgorithm, JwtAuth, JwtClaims, JwtConfig, JwtError, JwtKey, JwtKeySet,
    JwtSigningKey, MemoryRevocationStore, RevocationStore, BEARER_INVALID_TOKEN, JWT_ALGORITHM,
};
pub use lifecycle::LifecycleErrors;
pub use logging::{AccessLog, CapturingSink, LogEntry, LogRecord, LogSink, NoopSink};
pub use metrics::{
    LatencyBucket, Metrics, MetricsMiddleware, MetricsSnapshot, StatusClassCounts,
    LATENCY_BUCKETS_US,
};
pub use middleware::{Middleware, Next};
pub use observability::{
    escape_help, otlp_metrics_value, render_otlp_metrics_json, render_prometheus,
    ObservabilityError, OtlpResource, METRICS_CACHE_CONTROL, OTLP_JSON_CONTENT_TYPE,
    OTLP_METRICS_PATH, PROMETHEUS_CONTENT_TYPE, PROMETHEUS_METRICS_PATH,
};
pub use query::Query;
pub use ratelimit::*;
pub use request_id::{generate_request_id, RequestId, REQUEST_ID_HEADER};
pub use response::{Html, IntoResponse, Json, Sse};
pub use router::{RoutePattern, Segment};
pub use security_headers::{HstsConfig, SecurityHeaders, SecurityHeadersConfig};
pub use session::*;
pub use silent_app_macros::{controller, delete, get, injectable, patch, post, put, ws, Validate};
pub use silent_http::{
    sse_body, BodyKind, BodySender, BodyStream, ChannelBody, HeaderName, HeaderValue, Headers,
    Method, RequestHead, SseEvent, StatusCode, StreamBody, StreamHandle, Version,
    DEFAULT_CHANNEL_CAPACITY, MAX_STREAM_CHUNK,
};
pub use silent_httpd::{
    EchoService, Request, Response, Service, WebSocketConfig, WebSocketService, WebSocketUpgrade,
};
pub use silent_ws::{
    CloseCode, CloseFrame, Extensions, Message, MessageKind, PerMessageDeflateConfig, WsConfig,
};
#[cfg(feature = "tsx")]
pub use ssr::{Ssr, SsrOptions, SsrPage};
pub use state::{State, StateMap};
pub use timeout::Timeout;
pub use validation::{Validate, Validated, ValidatedQuery, ValidationError, ValidationErrors};
pub use websocket::{WebSocket, Ws, WsContextHandler, WsMessageHandler};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
