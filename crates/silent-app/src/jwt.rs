mod jwks;
mod keys;
mod revocation;

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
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

pub use keys::{JwtAlgorithm, JwtKey, JwtKeySet, JwtSigningKey};
pub use revocation::{MemoryRevocationStore, RevocationStore};

use keys::{validate_kid, SigningKey, VerificationKey};

pub const JWT_ALGORITHM: &str = "HS256";
pub const BEARER_INVALID_TOKEN: &str = "Bearer error=\"invalid_token\"";
const DEFAULT_LEEWAY: Duration = Duration::from_secs(60);
const DEFAULT_LIFETIME_SECS: i64 = 3_600;
const MAX_TOKEN_BYTES: usize = 64 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub struct JwtConfig {
    pub secret: Vec<u8>,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    pub leeway: Duration,
    algorithm: JwtAlgorithm,
    signing_keys: Vec<JwtSigningKey>,
    keys: JwtKeySet,
    active_kid: Option<String>,
    revocation_store: Option<Arc<dyn RevocationStore>>,
    strict: bool,
}

impl fmt::Debug for JwtConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtConfig")
            .field("secret", &"<redacted>")
            .field("issuer", &self.issuer)
            .field("audience", &self.audience)
            .field("leeway", &self.leeway)
            .field("algorithm", &self.algorithm)
            .field("signing_keys", &"<redacted>")
            .field("keys", &self.keys)
            .field("active_kid", &self.active_kid)
            .field("revocation_store", &self.revocation_store.is_some())
            .field("strict", &self.strict)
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
            algorithm: JwtAlgorithm::Hs256,
            signing_keys: Vec::new(),
            keys: JwtKeySet::new(),
            active_kid: None,
            revocation_store: None,
            strict: false,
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

    pub fn algorithm(mut self, algorithm: JwtAlgorithm) -> Self {
        self.algorithm = algorithm;
        self
    }

    pub fn signing_key(mut self, key: JwtSigningKey) -> Self {
        self.algorithm = key.algorithm();
        self.signing_keys.push(key);
        self
    }

    pub fn key(mut self, key: JwtKey) -> Self {
        self.keys.insert(key);
        self
    }

    pub fn keys(mut self, keys: JwtKeySet) -> Self {
        for key in keys.into_keys() {
            self.keys.insert(key);
        }
        self
    }

    pub fn jwks(self, keys: JwtKeySet) -> Self {
        self.keys(keys)
    }

    pub fn jwks_json(mut self, json: &str) -> Result<Self, JwtError> {
        let keys = JwtKeySet::from_jwks_json(json)?;
        for key in keys.into_keys() {
            self.keys.insert(key);
        }
        Ok(self)
    }

    pub fn active_kid(mut self, kid: impl Into<String>) -> Self {
        self.active_kid = Some(kid.into());
        self
    }

    pub fn revocation_store(mut self, store: Arc<dyn RevocationStore>) -> Self {
        self.revocation_store = Some(store);
        self
    }

    pub fn strict(mut self) -> Self {
        self.strict = true;
        self
    }

    pub fn require_key(mut self, require: bool) -> Self {
        self.strict = require;
        self
    }

    pub fn is_strict(&self) -> bool {
        self.strict
    }

    pub fn configured_algorithm(&self) -> JwtAlgorithm {
        self.algorithm
    }

    pub fn active_key_id(&self) -> Option<&str> {
        self.active_kid.as_deref()
    }

    pub fn key_set(&self) -> &JwtKeySet {
        &self.keys
    }

    pub fn validate(&self) -> Result<(), JwtError> {
        JwtState::build(self).map(|_| ())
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
    UnknownKid(String),
    MissingKid,
    MissingKey,
    AlgorithmMismatch {
        expected: JwtAlgorithm,
        actual: JwtAlgorithm,
    },
    InvalidKey(String),
    InvalidJwks(String),
    Revoked,
    SigningFailed,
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
            Self::UnknownKid(kid) => format!("unknown JWT key id `{kid}`"),
            Self::MissingKid => "JWT key id is required to select a key".to_owned(),
            Self::MissingKey => "no JWT key is configured".to_owned(),
            Self::AlgorithmMismatch { expected, actual } => {
                format!("JWT algorithm `{expected}` does not match key algorithm `{actual}`")
            }
            Self::InvalidKey(error) => format!("invalid JWT key: {error}"),
            Self::InvalidJwks(error) => format!("invalid JWKS: {error}"),
            Self::Revoked => "JWT has been revoked".to_owned(),
            Self::SigningFailed => "failed to sign JWT".to_owned(),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kid: Option<String>,
}

struct JwtState {
    algorithm: JwtAlgorithm,
    signing: Option<SigningKey>,
    keys: Vec<VerificationKey>,
}

impl JwtState {
    fn build(config: &JwtConfig) -> Result<Self, JwtError> {
        if let Some(kid) = config.active_kid.as_deref() {
            validate_kid(Some(kid))?;
        }
        let algorithm = config.algorithm;
        if let Some(mismatch) = config
            .signing_keys
            .iter()
            .find(|key| key.algorithm() != algorithm)
        {
            return Err(JwtError::AlgorithmMismatch {
                expected: algorithm,
                actual: mismatch.algorithm(),
            });
        }

        let mut signing: Option<SigningKey> = None;
        let mut derived_key: Option<JwtKey> = None;
        if !config.signing_keys.is_empty() {
            let selected = if let Some(kid) = config.active_kid.as_deref() {
                config
                    .signing_keys
                    .iter()
                    .find(|key| key.kid() == Some(kid))
                    .ok_or_else(|| JwtError::UnknownKid(kid.to_owned()))?
            } else if config.signing_keys.len() == 1 {
                &config.signing_keys[0]
            } else {
                return Err(JwtError::MissingKid);
            };
            derived_key = Some(selected.verification_key());
            signing = Some(selected.to_signing_key());
        } else if algorithm == JwtAlgorithm::Hs256 && !config.secret.is_empty() {
            let key = match config.active_kid.clone() {
                Some(kid) => JwtKey::hs256_with_kid(kid, config.secret.clone())?,
                None => JwtKey::hs256(config.secret.clone())?,
            };
            signing = key.to_signing_key();
            derived_key = Some(key);
        } else if algorithm == JwtAlgorithm::Hs256 {
            let candidates = config.keys.keys_for(algorithm).collect::<Vec<_>>();
            if !candidates.is_empty() {
                let selected = if let Some(kid) = config.active_kid.as_deref() {
                    candidates
                        .iter()
                        .find(|key| key.kid() == Some(kid))
                        .copied()
                        .ok_or_else(|| JwtError::UnknownKid(kid.to_owned()))?
                } else if candidates.len() == 1 {
                    candidates[0]
                } else {
                    return Err(JwtError::MissingKid);
                };
                derived_key = Some(selected.clone());
                signing = selected.to_signing_key();
            }
        }

        if let Some(signing) = &signing {
            if signing.algorithm() != algorithm {
                return Err(JwtError::AlgorithmMismatch {
                    expected: algorithm,
                    actual: signing.algorithm(),
                });
            }
        }

        let mut keys = config
            .keys
            .keys()
            .iter()
            .cloned()
            .map(VerificationKey::from)
            .collect::<Vec<_>>();
        if let Some(derived) = derived_key {
            push_unique_key(&mut keys, derived);
        }
        if algorithm == JwtAlgorithm::Hs256 && !config.secret.is_empty() {
            let key = match config.active_kid.clone() {
                Some(kid) => JwtKey::hs256_with_kid(kid, config.secret.clone())?,
                None => JwtKey::hs256(config.secret.clone())?,
            };
            push_unique_key(&mut keys, key);
        }

        let has_key = signing.is_some() || keys.iter().any(|key| key.algorithm() == algorithm);
        if !has_key {
            return Err(JwtError::MissingKey);
        }

        Ok(Self {
            algorithm,
            signing,
            keys,
        })
    }
}

fn push_unique_key(keys: &mut Vec<VerificationKey>, key: JwtKey) {
    let duplicate = keys
        .iter()
        .any(|existing| existing.algorithm() == key.algorithm() && existing.kid() == key.kid());
    if !duplicate {
        keys.push(VerificationKey::from(key));
    }
}

#[derive(Clone)]
pub struct Jwt {
    inner: Arc<JwtInner>,
}

struct JwtInner {
    config: Arc<JwtConfig>,
    state: Result<JwtState, JwtError>,
    revocation: Arc<dyn RevocationStore>,
}

impl fmt::Debug for Jwt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Jwt")
            .field("issuer", &self.inner.config.issuer)
            .field("audience", &self.inner.config.audience)
            .field("leeway", &self.inner.config.leeway)
            .field("algorithm", &self.inner.config.algorithm)
            .finish_non_exhaustive()
    }
}

impl Jwt {
    pub fn new(config: JwtConfig) -> Self {
        Self::create(config, true)
    }

    pub fn try_new(config: JwtConfig) -> Result<Self, JwtError> {
        let jwt = Self::create(config, false);
        match &jwt.inner.state {
            Ok(_) => Ok(jwt),
            Err(error) => Err(error.clone()),
        }
    }

    fn create(mut config: JwtConfig, allow_ephemeral: bool) -> Self {
        if allow_ephemeral
            && !config.strict
            && config.algorithm == JwtAlgorithm::Hs256
            && config.secret.is_empty()
            && config.signing_keys.is_empty()
            && config.keys.is_empty()
        {
            config.secret = random_secret();
        }
        let revocation = config
            .revocation_store
            .clone()
            .unwrap_or_else(|| Arc::new(MemoryRevocationStore::new()));
        let state = JwtState::build(&config);
        Self {
            inner: Arc::new(JwtInner {
                config: Arc::new(config),
                state,
                revocation,
            }),
        }
    }

    fn state(&self) -> Result<&JwtState, JwtError> {
        match &self.inner.state {
            Ok(state) => Ok(state),
            Err(error) => Err(error.clone()),
        }
    }

    pub fn config(&self) -> &JwtConfig {
        &self.inner.config
    }

    pub fn encode(&self, claims: &JwtClaims) -> Result<String, JwtError> {
        let state = self.state()?;
        let signing = state.signing.as_ref().ok_or(JwtError::MissingKey)?;
        let header = Header {
            alg: state.algorithm.as_str().to_owned(),
            typ: Some("JWT".to_owned()),
            kid: signing.kid().map(str::to_owned),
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
        let signature = signing.sign(signing_input.as_bytes())?;
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }

    pub fn decode(&self, token: &str) -> Result<JwtClaims, JwtError> {
        let state = self.state()?;
        if token.len() > MAX_TOKEN_BYTES {
            return Err(JwtError::Malformed);
        }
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
            || header_part.len() > MAX_HEADER_BYTES
        {
            return Err(JwtError::Malformed);
        }

        let header_json = URL_SAFE_NO_PAD
            .decode(header_part)
            .map_err(|_| JwtError::InvalidBase64)?;
        let header: Header =
            serde_json::from_slice(&header_json).map_err(|_| JwtError::InvalidJson)?;
        let header_alg = match header.alg.parse::<JwtAlgorithm>() {
            Ok(algorithm) => algorithm,
            Err(_) => return Err(JwtError::UnsupportedAlgorithm(header.alg)),
        };
        if header_alg != state.algorithm {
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
        let candidates = state
            .keys
            .iter()
            .filter(|key| key.algorithm() == header_alg)
            .collect::<Vec<_>>();
        let key = match header.kid.as_deref() {
            Some(kid) => candidates
                .iter()
                .copied()
                .find(|key| key.kid() == Some(kid))
                .ok_or_else(|| JwtError::UnknownKid(kid.to_owned()))?,
            None => match candidates.as_slice() {
                [only] => *only,
                [] => return Err(JwtError::MissingKey),
                _ => return Err(JwtError::MissingKid),
            },
        };
        let signing_input = format!("{header_part}.{payload_part}");
        key.verify(signing_input.as_bytes(), &signature)?;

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
        let leeway = i64::try_from(self.inner.config.leeway.as_secs()).unwrap_or(i64::MAX);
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
        if let Some(expected) = &self.inner.config.issuer {
            if claims.iss.as_deref() != Some(expected.as_str()) {
                return Err(JwtError::InvalidIssuer);
            }
        }
        if let Some(expected) = &self.inner.config.audience {
            let matches = claims
                .aud
                .as_ref()
                .is_some_and(|audience| audience.contains(expected));
            if !matches {
                return Err(JwtError::InvalidAudience);
            }
        }
        if let Some(jti) = claims.jti.as_deref() {
            if self.inner.revocation.is_revoked(jti, now) {
                return Err(JwtError::Revoked);
            }
        }
        Ok(())
    }

    pub fn revoke(&self, claims: &JwtClaims) -> Result<(), JwtError> {
        self.state()?;
        if let Some(jti) = claims.jti.as_deref() {
            self.inner.revocation.revoke(jti, claims.exp);
        }
        Ok(())
    }

    pub fn revoke_jti(&self, jti: impl AsRef<str>, expires_at: i64) -> Result<(), JwtError> {
        self.state()?;
        self.inner.revocation.revoke(jti.as_ref(), expires_at);
        Ok(())
    }

    pub fn revocation_store(&self) -> &Arc<dyn RevocationStore> {
        &self.inner.revocation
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

pub(crate) fn unix_now() -> i64 {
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
