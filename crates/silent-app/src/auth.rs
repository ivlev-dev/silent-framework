use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::extract::FromRequest;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};
use crate::response::IntoResponse;

pub const BEARER_CHALLENGE: &str = "Bearer";
pub const BASIC_CHALLENGE: &str = "Basic realm=\"silent-app\", charset=\"UTF-8\"";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bearer(String);

impl Bearer {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl Deref for Bearer {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl FromRequest for Bearer {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        let header = ctx
            .header_str("authorization")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                AppError::unauthorized_challenge("missing authorization header", BEARER_CHALLENGE)
            })?;
        let token = bearer_token(header).ok_or_else(|| {
            AppError::unauthorized_challenge(
                "invalid bearer authorization header",
                BEARER_CHALLENGE,
            )
        })?;
        Ok(Self(token.to_owned()))
    }
}

fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty()
        || !token
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b' ')
    {
        return None;
    }
    Some(token)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Basic {
    pub username: String,
    pub password: String,
}

impl Basic {
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
        }
    }
}

impl FromRequest for Basic {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        let header = ctx
            .header_str("authorization")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                AppError::unauthorized_challenge("missing authorization header", BASIC_CHALLENGE)
            })?;
        let encoded = basic_credentials(header).ok_or_else(|| {
            AppError::unauthorized_challenge("invalid basic authorization header", BASIC_CHALLENGE)
        })?;
        let decoded = STANDARD
            .decode(encoded)
            .or_else(|_| STANDARD_NO_PAD.decode(encoded))
            .map_err(|_| {
                AppError::unauthorized_challenge("invalid base64 credentials", BASIC_CHALLENGE)
            })?;
        let decoded = String::from_utf8(decoded).map_err(|_| {
            AppError::unauthorized_challenge("credentials are not valid UTF-8", BASIC_CHALLENGE)
        })?;
        let (username, password) = decoded.split_once(':').ok_or_else(|| {
            AppError::unauthorized_challenge("credentials must be `user:password`", BASIC_CHALLENGE)
        })?;
        Ok(Self::new(username, password))
    }
}

fn basic_credentials(header: &str) -> Option<&str> {
    let (scheme, credentials) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let credentials = credentials.trim();
    if credentials.is_empty() {
        return None;
    }
    Some(credentials)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AuthState<T>(pub T);

impl<T> AuthState<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for AuthState<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for AuthState<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Auth<T>(pub T);

impl<T> Auth<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Auth<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Auth<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub struct Authenticated<T>(pub T);

impl<T> Authenticated<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Authenticated<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Authenticated<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> FromRequest for Auth<T>
where
    T: Clone + Send + Sync + 'static,
{
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        auth_identity(ctx).map(Self)
    }
}

impl<T> FromRequest for Authenticated<T>
where
    T: Clone + Send + Sync + 'static,
{
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        auth_identity(ctx).map(Self)
    }
}

fn auth_identity<T>(ctx: &RequestContext) -> Result<T, AppError>
where
    T: Clone + Send + Sync + 'static,
{
    if let Some(state) = ctx.extension::<AuthState<T>>() {
        return Ok(state.0.clone());
    }
    if let Some(verifier) = ctx.state_opt::<AuthVerifier<T>>() {
        return (verifier.verify)(ctx);
    }
    Err(AppError::internal(
        "authentication middleware is not configured for this route",
    ))
}

pub type AuthVerifyFn<T> = Arc<dyn Fn(&RequestContext) -> Result<T, AppError> + Send + Sync>;

pub struct AuthVerifier<T> {
    verify: AuthVerifyFn<T>,
}

impl<T> AuthVerifier<T> {
    pub fn new<F>(verify: F) -> Self
    where
        F: Fn(&RequestContext) -> Result<T, AppError> + Send + Sync + 'static,
    {
        Self {
            verify: Arc::new(verify),
        }
    }
}

impl<T> Clone for AuthVerifier<T> {
    fn clone(&self) -> Self {
        Self {
            verify: Arc::clone(&self.verify),
        }
    }
}

impl<T> fmt::Debug for AuthVerifier<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AuthVerifier")
    }
}

pub trait Authenticator: Send + Sync + 'static {
    type Identity: Clone + Send + Sync + 'static;

    fn authenticate(&self, ctx: &RequestContext) -> Result<Self::Identity, AppError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AuthMiddleware<A> {
    authenticator: A,
}

impl<A> AuthMiddleware<A> {
    pub fn new(authenticator: A) -> Self {
        Self { authenticator }
    }

    pub fn authenticator(&self) -> &A {
        &self.authenticator
    }
}

impl<A> Middleware for AuthMiddleware<A>
where
    A: Authenticator,
{
    fn call(&self, mut ctx: RequestContext, next: Next) -> BoxFuture {
        match self.authenticator.authenticate(&ctx) {
            Ok(identity) => {
                ctx.insert_extension(AuthState(identity));
                next.run(ctx)
            }
            Err(error) => Box::pin(async move { error.into_response() }),
        }
    }
}

pub struct BearerAuth<F> {
    verifier: F,
}

impl<F> BearerAuth<F> {
    pub fn new(verifier: F) -> Self {
        Self { verifier }
    }
}

impl<F, T> Authenticator for BearerAuth<F>
where
    F: Fn(&str) -> Result<T, AppError> + Send + Sync + 'static,
    T: Clone + Send + Sync + 'static,
{
    type Identity = T;

    fn authenticate(&self, ctx: &RequestContext) -> Result<Self::Identity, AppError> {
        let bearer = Bearer::from_request(ctx)?;
        (self.verifier)(bearer.as_str())
    }
}

pub struct BasicAuth<F> {
    verifier: F,
}

impl<F> BasicAuth<F> {
    pub fn new(verifier: F) -> Self {
        Self { verifier }
    }
}

impl<F, T> Authenticator for BasicAuth<F>
where
    F: Fn(&str, &str) -> Result<T, AppError> + Send + Sync + 'static,
    T: Clone + Send + Sync + 'static,
{
    type Identity = T;

    fn authenticate(&self, ctx: &RequestContext) -> Result<Self::Identity, AppError> {
        let basic = Basic::from_request(ctx)?;
        (self.verifier)(&basic.username, &basic.password)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_scheme() {
        assert!(bearer_token("Basic abc").is_none());
        assert!(basic_credentials("Bearer abc").is_none());
    }

    #[test]
    fn parses_bearer_token() {
        assert_eq!(bearer_token("Bearer abc.def"), Some("abc.def"));
        assert_eq!(bearer_token("bearer abc"), Some("abc"));
    }
}
