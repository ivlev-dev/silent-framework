use std::collections::HashMap;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use silent_http::Method;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::extract::FromRequest;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};
use crate::response::IntoResponse;
use crate::session::Session;

pub const CSRF_HEADER: &str = "x-csrf-token";
pub const CSRF_FIELD: &str = "_csrf";
pub const CSRF_SESSION_KEY: &str = "_csrf";
const TOKEN_BYTES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsrfConfig {
    pub header: String,
    pub field: String,
    pub session_key: String,
    pub exempt_paths: Vec<String>,
}

impl Default for CsrfConfig {
    fn default() -> Self {
        Self {
            header: CSRF_HEADER.to_owned(),
            field: CSRF_FIELD.to_owned(),
            session_key: CSRF_SESSION_KEY.to_owned(),
            exempt_paths: Vec::new(),
        }
    }
}

impl CsrfConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn header(mut self, header: impl Into<String>) -> Self {
        self.header = header.into();
        self
    }

    pub fn field(mut self, field: impl Into<String>) -> Self {
        self.field = field.into();
        self
    }

    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = key.into();
        self
    }

    pub fn exempt(mut self, path: impl Into<String>) -> Self {
        self.exempt_paths.push(path.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsrfToken(pub String);

impl CsrfToken {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn rotate(&self, session: &Session, config: &CsrfConfig) -> Result<String, AppError> {
        let token = generate_token()?;
        session
            .set(&config.session_key, &token)
            .map_err(|error| AppError::internal(error.message()))?;
        Ok(token)
    }
}

impl FromRequest for CsrfToken {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        ctx.extension::<CsrfToken>()
            .map(|token| (*token).clone())
            .ok_or_else(|| AppError::internal("CSRF middleware is not configured for this route"))
    }
}

#[derive(Debug, Clone)]
pub struct Csrf {
    config: CsrfConfig,
}

impl Csrf {
    pub fn new(config: CsrfConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &CsrfConfig {
        &self.config
    }
}

impl Middleware for Csrf {
    fn call(&self, mut ctx: RequestContext, next: Next) -> BoxFuture {
        let session = match Session::from_request(&ctx) {
            Ok(session) => session,
            Err(error) => return Box::pin(async move { error.into_response() }),
        };
        let token = match ensure_token(&session, &self.config) {
            Ok(token) => token,
            Err(error) => return Box::pin(async move { error.into_response() }),
        };
        if requires_token(ctx.method()) && !self.exempt(&ctx) {
            match provided_token(&ctx, &self.config) {
                Some(provided) if tokens_match(&provided, &token) => {}
                _ => {
                    return Box::pin(async {
                        AppError::forbidden("CSRF token missing or invalid").into_response()
                    });
                }
            }
        }
        ctx.insert_extension(CsrfToken(token));
        Box::pin(async move { next.run(ctx).await })
    }
}

impl Csrf {
    fn exempt(&self, ctx: &RequestContext) -> bool {
        let path = String::from_utf8_lossy(ctx.path());
        self.config
            .exempt_paths
            .iter()
            .any(|exempt| exempt == path.as_ref())
    }
}

fn requires_token(method: &Method) -> bool {
    !method.is_safe()
}

fn ensure_token(session: &Session, config: &CsrfConfig) -> Result<String, AppError> {
    if let Some(token) = session
        .get::<String>(&config.session_key)
        .map_err(|error| AppError::internal(error.message()))?
    {
        if !token.is_empty() {
            return Ok(token);
        }
    }
    let token = generate_token()?;
    session
        .set(&config.session_key, &token)
        .map_err(|error| AppError::internal(error.message()))?;
    Ok(token)
}

fn generate_token() -> Result<String, AppError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AppError::internal("failed to generate CSRF token"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn provided_token(ctx: &RequestContext, config: &CsrfConfig) -> Option<String> {
    if let Some(value) = ctx.header_str(&config.header) {
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    let content_type = ctx.header_str("content-type").unwrap_or_default();
    if !content_type
        .to_ascii_lowercase()
        .starts_with("application/x-www-form-urlencoded")
    {
        return None;
    }
    let fields: HashMap<String, String> = serde_urlencoded::from_bytes(ctx.body()).ok()?;
    fields
        .get(&config.field)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn tokens_match(provided: &str, expected: &str) -> bool {
    let provided = provided.as_bytes();
    let expected = expected.as_bytes();
    if provided.len() != expected.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in provided.iter().zip(expected) {
        difference |= left ^ right;
    }
    difference == 0
}
