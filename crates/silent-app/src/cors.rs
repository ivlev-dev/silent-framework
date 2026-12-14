use silent_http::StatusCode;
use silent_httpd::Response;

use crate::error::AppError;

use crate::context::RequestContext;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};
use crate::response::IntoResponse;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorsConfig {
    pub allowed_origins: Vec<String>,
    pub allowed_methods: Vec<String>,
    pub allowed_headers: Vec<String>,
    pub exposed_headers: Vec<String>,
    pub allow_credentials: bool,
    pub max_age: Option<u64>,
}

impl Default for CorsConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            allowed_methods: vec![
                "GET".to_owned(),
                "HEAD".to_owned(),
                "POST".to_owned(),
                "PUT".to_owned(),
                "PATCH".to_owned(),
                "DELETE".to_owned(),
                "OPTIONS".to_owned(),
            ],
            allowed_headers: Vec::new(),
            exposed_headers: Vec::new(),
            allow_credentials: false,
            max_age: None,
        }
    }
}

impl CorsConfig {
    pub fn new(origins: impl IntoIterator<Item = String>) -> Self {
        Self {
            allowed_origins: origins.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn allow_any_origin(mut self) -> Self {
        self.allowed_origins = vec!["*".to_owned()];
        self
    }

    pub fn methods(mut self, methods: impl IntoIterator<Item = String>) -> Self {
        self.allowed_methods = methods.into_iter().collect();
        self
    }

    pub fn headers(mut self, headers: impl IntoIterator<Item = String>) -> Self {
        self.allowed_headers = headers.into_iter().collect();
        self
    }

    pub fn expose(mut self, headers: impl IntoIterator<Item = String>) -> Self {
        self.exposed_headers = headers.into_iter().collect();
        self
    }

    pub fn credentials(mut self, value: bool) -> Self {
        self.allow_credentials = value;
        self
    }

    pub fn max_age(mut self, seconds: u64) -> Self {
        self.max_age = Some(seconds);
        self
    }

    fn wildcard(&self) -> bool {
        self.allowed_origins.iter().any(|origin| origin == "*")
    }

    fn origin_allowed(&self, origin: &str) -> bool {
        self.wildcard() || self.allowed_origins.iter().any(|allowed| allowed == origin)
    }
}

#[derive(Debug, Clone)]
pub struct Cors {
    config: CorsConfig,
}

impl Cors {
    pub fn new(config: CorsConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &CorsConfig {
        &self.config
    }
}

impl Middleware for Cors {
    fn call(&self, ctx: RequestContext, next: Next) -> BoxFuture {
        let origin = ctx.header_str("origin").map(str::to_owned);
        let Some(origin) = origin else {
            return Box::pin(async move { next.run(ctx).await });
        };
        if !self.config.origin_allowed(&origin) {
            if is_preflight(&ctx) {
                return Box::pin(async {
                    AppError::forbidden("origin is not allowed").into_response()
                });
            }
            return Box::pin(async move { next.run(ctx).await });
        }
        let requested_headers = ctx
            .header_str("access-control-request-headers")
            .map(str::to_owned);
        let preflight = is_preflight(&ctx);
        let config = self.config.clone();
        if preflight {
            let requested_method = ctx.header_str("access-control-request-method");
            let method_allowed = requested_method.is_some_and(|method| {
                config
                    .allowed_methods
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(method))
            });
            if !method_allowed {
                return Box::pin(async {
                    AppError::forbidden("method is not allowed by CORS").into_response()
                });
            }
            let mut response = Response::empty(StatusCode::NO_CONTENT);
            apply_origin(&mut response, &config, &origin);
            set_header(
                &mut response,
                "access-control-allow-methods",
                &config.allowed_methods.join(", "),
            );
            let headers = if config.allowed_headers.is_empty() {
                requested_headers.unwrap_or_default()
            } else {
                config.allowed_headers.join(", ")
            };
            if !headers.is_empty() {
                set_header(&mut response, "access-control-allow-headers", &headers);
            }
            if let Some(max_age) = config.max_age {
                set_header(
                    &mut response,
                    "access-control-max-age",
                    &max_age.to_string(),
                );
            }
            append_vary(&mut response, "Origin");
            append_vary(&mut response, "Access-Control-Request-Method");
            append_vary(&mut response, "Access-Control-Request-Headers");
            return Box::pin(async move { response });
        }
        Box::pin(async move {
            let mut response = next.run(ctx).await;
            apply_origin(&mut response, &config, &origin);
            if !config.exposed_headers.is_empty() {
                set_header(
                    &mut response,
                    "access-control-expose-headers",
                    &config.exposed_headers.join(", "),
                );
            }
            append_vary(&mut response, "Origin");
            response
        })
    }
}

fn is_preflight(ctx: &RequestContext) -> bool {
    ctx.method() == &silent_http::Method::Options
        && ctx.header_str("access-control-request-method").is_some()
}

fn apply_origin(response: &mut Response, config: &CorsConfig, origin: &str) {
    let value = if config.wildcard() && !config.allow_credentials {
        "*"
    } else {
        origin
    };
    set_header(response, "access-control-allow-origin", value);
    if config.allow_credentials {
        set_header(response, "access-control-allow-credentials", "true");
    }
}

fn set_header(response: &mut Response, name: &str, value: &str) {
    let _ = response.headers.insert_str(name, value);
}

fn append_vary(response: &mut Response, value: &str) {
    let existing = response
        .headers
        .get_str("vary")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    if existing
        .split(',')
        .any(|item| item.trim().eq_ignore_ascii_case(value))
    {
        return;
    }
    let _ = response.headers.append_str("vary", value);
}
