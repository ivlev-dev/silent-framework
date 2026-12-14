use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::auth::AuthState;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::extract::FromRequest;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};
use crate::response::IntoResponse;

pub const JWT_ALGORITHM: &str = "HS256";
pub const BEARER_INVALID_TOKEN: &str = "Bearer error=\"invalid_token\"";
const DEFAULT_LEEWAY: Duration = Duration::from_secs(60);
const DEFAULT_LIFETIME_SECS: i64 = 3_600;

#[derive(Clone)]
pub struct JwtConfig {
    pub secret: Vec<u8>,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    pub leeway: Duration,
}

impl fmt::Debug for JwtConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtConfig")
            .field("secret", &"<redacted>")
            .field("issuer", &self.issuer)
            .field("audience", &self.audience)
            .field("leeway", &self.leeway)
            .finish()
    }
}

impl Default for JwtConfig {
    fn default() -> Self {
        Self {
            secret: Vec::new(),
            issuer: None,
            audience: None,
            leeway: DEFAULT_LEEWAY,
        }
    }
}

impl JwtConfig {
    pub fn new(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: secret.into(),
            ..Self::default()
        }
    }

    pub fn secret(mut self, secret: impl Into<Vec<u8>>) -> Self {
        self.secret = secret.into();
        self
    }

    pub fn issuer(mut self, issuer: impl Into<String>) -> Self {
        self.issuer = Some(issuer.into());
        self
    }

    pub fn audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = Some(audience.into());
        self
    }

    pub fn leeway(mut self, leeway: Duration) -> Self {
        self.leeway = leeway;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Audience {
    Single(String),
    Multiple(Vec<String>),
}

impl Audience {
    pub fn contains(&self, expected: &str) -> bool {
        match self {
            Self::Single(value) => value == expected,
            Self::Multiple(values) => values.iter().any(|value| value == expected),
        }
    }

    pub fn iter(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        match self {
            Self::Single(value) => Box::new(std::iter::once(value.as_str())),
            Self::Multiple(values) => Box::new(values.iter().map(String::as_str)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JwtClaims {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    pub exp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<Audience>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for JwtClaims {
    fn default() -> Self {
        Self {
            sub: None,
            exp: 0,
            nbf: None,
            iat: None,
            iss: None,
            aud: None,
            jti: None,
            extra: Map::new(),
        }
    }
}

impl JwtClaims {
    pub fn new(subject: impl Into<String>) -> Self {
        let now = unix_now();
        Self {
            sub: Some(subject.into()),
            exp: now.saturating_add(DEFAULT_LIFETIME_SECS),
            iat: Some(now),
            ..Self::default()
        }
    }

    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.sub = Some(subject.into());
        self
    }

    pub fn expires_at(mut self, exp: i64) -> Self {
        self.exp = exp;
        self
    }

    pub fn expires_in(mut self, seconds: i64) -> Self {
        self.exp = unix_now().saturating_add(seconds);
        self
    }

    pub fn not_before(mut self, nbf: i64) -> Self {
        self.nbf = Some(nbf);
        self
    }

    pub fn issued_at(mut self, iat: i64) -> Self {
        self.iat = Some(iat);
        self
    }

    pub fn issuer(mut self, issuer: impl Into<String>) -> Self {
        self.iss = Some(issuer.into());
        self
    }

    pub fn audience(mut self, audience: impl Into<String>) -> Self {
        self.aud = Some(Audience::Single(audience.into()));
        self
    }

    pub fn audiences<I, S>(mut self, audiences: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aud = Some(Audience::Multiple(
            audiences.into_iter().map(Into::into).collect(),
        ));
        self
    }

    pub fn jwt_id(mut self, jti: impl Into<String>) -> Self {
        self.jti = Some(jti.into());
        self
    }

    pub fn with_claim<T>(mut self, key: impl Into<String>, value: T) -> Result<Self, JwtError>
    where
        T: Serialize,
    {
        let value = serde_json::to_value(value)
            .map_err(|error| JwtError::Serialization(error.to_string()))?;
        self.extra.insert(key.into(), value);
        Ok(self)
    }

    pub fn claim<T>(&self, key: &str) -> Option<T>
    where
        T: DeserializeOwned,
    {
        self.extra
            .get(key)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    pub fn subject_value(&self) -> Option<&str> {
        self.sub.as_deref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JwtError {
    Malformed,
    MissingToken,
    InvalidBase64,
    InvalidJson,
    UnsupportedAlgorithm(String),
    InvalidSignature,
    Expired,
    NotYetValid,
    IssuedInFuture,
    InvalidIssuer,
    InvalidAudience,
    Serialization(String),
}

impl JwtError {
    pub fn message(&self) -> String {
        match self {
            Self::Malformed => "malformed JWT".to_owned(),
            Self::MissingToken => "missing bearer token".to_owned(),
            Self::InvalidBase64 => "invalid base64 encoding".to_owned(),
            Self::InvalidJson => "invalid JSON payload".to_owned(),
            Self::UnsupportedAlgorithm(algorithm) => {
                format!("unsupported JWT algorithm `{algorithm}`")
            }
            Self::InvalidSignature => "invalid JWT signature".to_owned(),
            Self::Expired => "JWT has expired".to_owned(),
            Self::NotYetValid => "JWT is not valid yet".to_owned(),
            Self::IssuedInFuture => "JWT was issued in the future".to_owned(),
            Self::InvalidIssuer => "JWT issuer does not match".to_owned(),
            Self::InvalidAudience => "JWT audience does not match".to_owned(),
            Self::Serialization(error) => format!("JWT serialization failed: {error}"),
        }
    }
}

impl fmt::Display for JwtError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for JwtError {}

impl From<JwtError> for AppError {
    fn from(error: JwtError) -> Self {
        Self::unauthorized_challenge(error.message(), BEARER_INVALID_TOKEN)
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    alg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    typ: Option<String>,
}

#[derive(Clone)]
pub struct Jwt {
    config: Arc<JwtConfig>,
    key: Arc<hmac::Key>,
}

impl fmt::Debug for Jwt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Jwt")
            .field("issuer", &self.config.issuer)
            .field("audience", &self.config.audience)
            .field("leeway", &self.config.leeway)
            .finish_non_exhaustive()
    }
}

impl Jwt {
    pub fn new(config: JwtConfig) -> Self {
        let mut config = config;
        if config.secret.is_empty() {
            config.secret = random_secret();
        }
        let key = hmac::Key::new(hmac::HMAC_SHA256, &config.secret);
        Self {
            config: Arc::new(config),
            key: Arc::new(key),
        }
    }

    pub fn config(&self) -> &JwtConfig {
        &self.config
    }

    pub fn encode(&self, claims: &JwtClaims) -> Result<String, JwtError> {
        let header = Header {
            alg: JWT_ALGORITHM.to_owned(),
            typ: Some("JWT".to_owned()),
        };
        let header_json = serde_json::to_vec(&header)
            .map_err(|error| JwtError::Serialization(error.to_string()))?;
        let payload_json = serde_json::to_vec(claims)
            .map_err(|error| JwtError::Serialization(error.to_string()))?;
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header_json),
            URL_SAFE_NO_PAD.encode(payload_json)
        );
        let signature = hmac::sign(&self.key, signing_input.as_bytes());
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature.as_ref())
        ))
    }

    pub fn decode(&self, token: &str) -> Result<JwtClaims, JwtError> {
        let mut parts = token.split('.');
        let Some(header_part) = parts.next() else {
            return Err(JwtError::Malformed);
        };
        let Some(payload_part) = parts.next() else {
            return Err(JwtError::Malformed);
        };
        let Some(signature_part) = parts.next() else {
            return Err(JwtError::Malformed);
        };
        if parts.next().is_some()
            || header_part.is_empty()
            || payload_part.is_empty()
            || signature_part.is_empty()
        {
            return Err(JwtError::Malformed);
        }

        let header_json = URL_SAFE_NO_PAD
            .decode(header_part)
            .map_err(|_| JwtError::InvalidBase64)?;
        let header: Header =
            serde_json::from_slice(&header_json).map_err(|_| JwtError::InvalidJson)?;
        if header.alg != JWT_ALGORITHM {
            return Err(JwtError::UnsupportedAlgorithm(header.alg));
        }
        if let Some(typ) = &header.typ {
            if !typ.eq_ignore_ascii_case("JWT") {
                return Err(JwtError::UnsupportedAlgorithm(typ.clone()));
            }
        }

        let signature = URL_SAFE_NO_PAD
            .decode(signature_part)
            .map_err(|_| JwtError::InvalidBase64)?;
        let signing_input = format!("{header_part}.{payload_part}");
        hmac::verify(&self.key, signing_input.as_bytes(), &signature)
            .map_err(|_| JwtError::InvalidSignature)?;

        let payload_json = URL_SAFE_NO_PAD
            .decode(payload_part)
            .map_err(|_| JwtError::InvalidBase64)?;
        let claims: JwtClaims =
            serde_json::from_slice(&payload_json).map_err(|_| JwtError::InvalidJson)?;
        self.validate(&claims)?;
        Ok(claims)
    }

    pub fn authenticate(&self, ctx: &RequestContext) -> Result<JwtClaims, JwtError> {
        let token = bearer_token(ctx)?;
        self.decode(token)
    }

    pub fn validate(&self, claims: &JwtClaims) -> Result<(), JwtError> {
        let now = unix_now();
        let leeway = i64::try_from(self.config.leeway.as_secs()).unwrap_or(i64::MAX);
        if claims.exp.saturating_add(leeway) < now {
            return Err(JwtError::Expired);
        }
        if let Some(nbf) = claims.nbf {
            if nbf.saturating_sub(leeway) > now {
                return Err(JwtError::NotYetValid);
            }
        }
        if let Some(iat) = claims.iat {
            if iat.saturating_sub(leeway) > now {
                return Err(JwtError::IssuedInFuture);
            }
        }
        if let Some(expected) = &self.config.issuer {
            if claims.iss.as_deref() != Some(expected.as_str()) {
                return Err(JwtError::InvalidIssuer);
            }
        }
        if let Some(expected) = &self.config.audience {
            let matches = claims
                .aud
                .as_ref()
                .is_some_and(|audience| audience.contains(expected));
            if !matches {
                return Err(JwtError::InvalidAudience);
            }
        }
        Ok(())
    }
}

fn bearer_token(ctx: &RequestContext) -> Result<&str, JwtError> {
    let header = ctx
        .header_str("authorization")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(JwtError::MissingToken)?;
    let (scheme, token) = header.split_once(' ').ok_or(JwtError::Malformed)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(JwtError::Malformed);
    }
    let token = token.trim();
    if token.is_empty() {
        return Err(JwtError::Malformed);
    }
    Ok(token)
}

impl FromRequest for JwtClaims {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        if let Some(state) = ctx.extension::<AuthState<JwtClaims>>() {
            return Ok(state.0.clone());
        }
        let jwt = ctx.state_opt::<Jwt>().ok_or_else(|| {
            AppError::internal("JWT authentication is not configured for this route")
        })?;
        jwt.authenticate(ctx).map_err(AppError::from)
    }
}

#[derive(Clone)]
pub struct JwtAuth {
    jwt: Jwt,
}

impl JwtAuth {
    pub fn new(jwt: Jwt) -> Self {
        Self { jwt }
    }

    pub fn jwt(&self) -> &Jwt {
        &self.jwt
    }
}

impl fmt::Debug for JwtAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtAuth")
            .field("jwt", &self.jwt)
            .finish()
    }
}

impl Middleware for JwtAuth {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn call(&self, mut ctx: RequestContext, next: Next) -> BoxFuture {
        match self.jwt.authenticate(&ctx) {
            Ok(claims) => {
                ctx.insert_extension(AuthState(claims));
                next.run(ctx)
            }
            Err(_) => Box::pin(async move {
                AppError::unauthorized_challenge("invalid token", BEARER_INVALID_TOKEN)
                    .into_response()
            }),
        }
    }
}

fn unix_now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

fn random_secret() -> Vec<u8> {
    let mut bytes = [0u8; 32];
    match SystemRandom::new().fill(&mut bytes) {
        Ok(()) => bytes.to_vec(),
        Err(_) => Vec::new(),
    }
}
