use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::RequestContext;
use crate::cookies::{Cookies, SameSite, SetCookie};
use crate::error::AppError;
use crate::extract::FromRequest;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};
use crate::ratelimit::Clock;
use crate::response::IntoResponse;

pub const DEFAULT_SESSION_COOKIE: &str = "silent_session";
pub const DEFAULT_SESSION_DATA_LIMIT: usize = 4096;
pub const DEFAULT_SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(1_800);
const DEFAULT_SESSION_TTL: Duration = Duration::from_secs(86_400);
const DEFAULT_MIN_SECRET_LEN: usize = 0;
const ID_BYTES: usize = 32;
const MAX_ID_LEN: usize = 128;

#[derive(Clone)]
pub struct SessionConfig {
    pub cookie_name: String,
    pub secret: Vec<u8>,
    pub ttl: Duration,
    pub idle_timeout: Duration,
    pub min_secret_len: usize,
    pub same_site: SameSite,
    pub secure: bool,
    pub http_only: bool,
    pub path: String,
    pub max_data_size: usize,
}

impl fmt::Debug for SessionConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionConfig")
            .field("cookie_name", &self.cookie_name)
            .field("secret", &"<redacted>")
            .field("ttl", &self.ttl)
            .field("idle_timeout", &self.idle_timeout)
            .field("min_secret_len", &self.min_secret_len)
            .field("same_site", &self.same_site)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .field("path", &self.path)
            .field("max_data_size", &self.max_data_size)
            .finish()
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            cookie_name: DEFAULT_SESSION_COOKIE.to_owned(),
            secret: Vec::new(),
            ttl: DEFAULT_SESSION_TTL,
            idle_timeout: DEFAULT_SESSION_IDLE_TIMEOUT,
            min_secret_len: DEFAULT_MIN_SECRET_LEN,
            same_site: SameSite::Lax,
            secure: true,
            http_only: true,
            path: "/".to_owned(),
            max_data_size: DEFAULT_SESSION_DATA_LIMIT,
        }
    }
}

impl SessionConfig {
    pub fn new(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: secret.into(),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), SessionError> {
        if self.secret.is_empty() {
            return Err(SessionError::MissingSecret);
        }
        if self.min_secret_len > 0 && self.secret.len() < self.min_secret_len {
            return Err(SessionError::WeakSecret {
                min: self.min_secret_len,
            });
        }
        Ok(())
    }

    pub fn cookie_name(mut self, name: impl Into<String>) -> Self {
        self.cookie_name = name.into();
        self
    }

    pub fn secret(mut self, secret: impl Into<Vec<u8>>) -> Self {
        self.secret = secret.into();
        self
    }

    pub fn ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    pub fn idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    pub fn min_secret_len(mut self, min_secret_len: usize) -> Self {
        self.min_secret_len = min_secret_len;
        self
    }

    pub fn same_site(mut self, same_site: SameSite) -> Self {
        self.same_site = same_site;
        self
    }

    pub fn secure(mut self, secure: bool) -> Self {
        self.secure = secure;
        self
    }

    pub fn http_only(mut self, http_only: bool) -> Self {
        self.http_only = http_only;
        self
    }

    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    pub fn max_data_size(mut self, max_data_size: usize) -> Self {
        self.max_data_size = max_data_size;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    Serialize(String),
    Deserialize(String),
    DataTooLarge { limit: usize },
    Random(String),
    Store(String),
    MissingSecret,
    WeakSecret { min: usize },
}

impl SessionError {
    pub fn message(&self) -> String {
        match self {
            Self::Serialize(error) => format!("session value serialization failed: {error}"),
            Self::Deserialize(error) => format!("session value deserialization failed: {error}"),
            Self::DataTooLarge { limit } => {
                format!("session data exceeds the {limit} byte limit")
            }
            Self::Random(error) => format!("session id generation failed: {error}"),
            Self::Store(error) => format!("session store failure: {error}"),
            Self::MissingSecret => "session secret must not be empty; use try_new".to_owned(),
            Self::WeakSecret { min } => {
                format!("session secret must be at least {min} bytes")
            }
        }
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for SessionError {}

impl From<SessionError> for AppError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::DataTooLarge { .. } => Self::PayloadTooLarge(error.message()),
            SessionError::Serialize(_) | SessionError::Deserialize(_) => {
                Self::BadRequest(error.message())
            }
            SessionError::Random(_)
            | SessionError::Store(_)
            | SessionError::MissingSecret
            | SessionError::WeakSecret { .. } => Self::Internal(error.message()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionData {
    values: BTreeMap<String, Value>,
}

impl SessionData {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn get_as<T>(&self, key: &str) -> Result<Option<T>, SessionError>
    where
        T: DeserializeOwned,
    {
        match self.values.get(key) {
            Some(value) => serde_json::from_value(value.clone())
                .map(Some)
                .map_err(|error| SessionError::Deserialize(error.to_string())),
            None => Ok(None),
        }
    }

    pub fn insert(&mut self, key: impl Into<String>, value: Value) {
        self.values.insert(key.into(), value);
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.values.remove(key)
    }

    pub fn clear(&mut self) {
        self.values.clear();
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> + '_ {
        self.values.iter().map(|(key, value)| (key.as_str(), value))
    }

    pub fn serialized_len(&self) -> Result<usize, SessionError> {
        serde_json::to_vec(self)
            .map(|bytes| bytes.len())
            .map_err(|error| SessionError::Serialize(error.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionPolicy {
    pub ttl: Duration,
    pub idle_timeout: Duration,
}

pub trait SessionStore: Send + Sync + 'static {
    fn load(&self, id: &str) -> Option<SessionData>;
    fn save(&self, id: &str, data: SessionData, ttl: Duration);
    fn destroy(&self, id: &str);
    fn regenerate(&self, old_id: &str, new_id: &str, ttl: Duration) -> bool {
        match self.load(old_id) {
            Some(data) => {
                self.save(new_id, data, ttl);
                self.destroy(old_id);
                true
            }
            None => false,
        }
    }
    fn load_with_policy(&self, id: &str, policy: SessionPolicy) -> Option<SessionData> {
        let _ = policy;
        self.load(id)
    }
    fn save_with_policy(&self, id: &str, data: SessionData, policy: SessionPolicy) {
        self.save(id, data, policy.ttl);
    }
    fn touch(&self, id: &str, policy: SessionPolicy) -> bool {
        self.load_with_policy(id, policy).is_some()
    }
}

#[derive(Debug)]
struct MemoryEntry {
    data: SessionData,
    expires_at: Instant,
    idle_expires_at: Instant,
}

struct MemorySessionStoreInner {
    entries: Mutex<HashMap<String, MemoryEntry>>,
    max_entries: usize,
    clock: Arc<dyn Clock>,
}

#[derive(Clone)]
pub struct MemorySessionStore {
    inner: Arc<MemorySessionStoreInner>,
}

impl Default for MemorySessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemorySessionStore {
    pub fn new() -> Self {
        Self::with_capacity(10_000)
    }

    pub fn with_capacity(max_entries: usize) -> Self {
        Self::with_clock_and_capacity(Arc::new(crate::ratelimit::SystemClock), max_entries)
    }

    pub fn with_clock<C>(clock: C, max_entries: usize) -> Self
    where
        C: Clock + 'static,
    {
        Self::with_clock_and_capacity(Arc::new(clock), max_entries)
    }

    fn with_clock_and_capacity(clock: Arc<dyn Clock>, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(MemorySessionStoreInner {
                entries: Mutex::new(HashMap::new()),
                max_entries: max_entries.max(1),
                clock,
            }),
        }
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn cleanup(&self) {
        let now = self.inner.clock.now();
        let mut entries = self.lock();
        entries.retain(|_, entry| is_alive(entry, now));
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, MemoryEntry>> {
        match self.inner.entries.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn make_room(&self, entries: &mut HashMap<String, MemoryEntry>, now: Instant) {
        entries.retain(|_, entry| is_alive(entry, now));
        if entries.len() < self.inner.max_entries {
            return;
        }
        let oldest = entries
            .iter()
            .min_by_key(|(_, entry)| entry.expires_at)
            .map(|(id, _)| id.clone());
        if let Some(id) = oldest {
            entries.remove(&id);
        }
    }
}

fn is_alive(entry: &MemoryEntry, now: Instant) -> bool {
    entry.expires_at > now && entry.idle_expires_at > now
}

fn deadline(now: Instant, lifetime: Duration) -> Instant {
    now.checked_add(lifetime).unwrap_or(now)
}

fn idle_deadline(now: Instant, expires_at: Instant, idle_timeout: Duration) -> Instant {
    if idle_timeout.is_zero() {
        return expires_at;
    }
    deadline(now, idle_timeout).min(expires_at)
}

fn entry_alive_with_policy(entry: &MemoryEntry, now: Instant, policy: SessionPolicy) -> bool {
    if entry.expires_at <= now {
        return false;
    }
    if policy.idle_timeout.is_zero() {
        return true;
    }
    entry.idle_expires_at > now
}

impl SessionStore for MemorySessionStore {
    fn load(&self, id: &str) -> Option<SessionData> {
        let now = self.inner.clock.now();
        let mut entries = self.lock();
        match entries.get(id) {
            Some(entry) if is_alive(entry, now) => Some(entry.data.clone()),
            Some(_) => {
                entries.remove(id);
                None
            }
            None => None,
        }
    }

    fn save(&self, id: &str, data: SessionData, ttl: Duration) {
        let now = self.inner.clock.now();
        let mut entries = self.lock();
        if !entries.contains_key(id) {
            self.make_room(&mut entries, now);
        }
        let expires_at = deadline(now, ttl);
        entries.insert(
            id.to_owned(),
            MemoryEntry {
                data,
                expires_at,
                idle_expires_at: expires_at,
            },
        );
    }

    fn destroy(&self, id: &str) {
        self.lock().remove(id);
    }

    fn load_with_policy(&self, id: &str, policy: SessionPolicy) -> Option<SessionData> {
        let now = self.inner.clock.now();
        let mut entries = self.lock();
        match entries.get(id) {
            Some(entry) if entry_alive_with_policy(entry, now, policy) => Some(entry.data.clone()),
            Some(_) => {
                entries.remove(id);
                None
            }
            None => None,
        }
    }

    fn save_with_policy(&self, id: &str, data: SessionData, policy: SessionPolicy) {
        let now = self.inner.clock.now();
        let mut entries = self.lock();
        let existing_alive = entries
            .get(id)
            .is_some_and(|entry| entry_alive_with_policy(entry, now, policy));
        let expires_at = if existing_alive {
            entries
                .get(id)
                .map(|entry| entry.expires_at)
                .unwrap_or_else(|| deadline(now, policy.ttl))
        } else {
            self.make_room(&mut entries, now);
            deadline(now, policy.ttl)
        };
        let idle_expires_at = idle_deadline(now, expires_at, policy.idle_timeout);
        entries.insert(
            id.to_owned(),
            MemoryEntry {
                data,
                expires_at,
                idle_expires_at,
            },
        );
    }

    fn touch(&self, id: &str, policy: SessionPolicy) -> bool {
        let now = self.inner.clock.now();
        let mut entries = self.lock();
        let Some(entry) = entries.get_mut(id) else {
            return false;
        };
        if !entry_alive_with_policy(entry, now, policy) {
            entries.remove(id);
            return false;
        }
        entry.idle_expires_at = idle_deadline(now, entry.expires_at, policy.idle_timeout);
        true
    }
}

struct SessionState {
    id: String,
    retired_ids: Vec<String>,
    data: SessionData,
    is_new: bool,
    dirty: bool,
    destroyed: bool,
}

struct SessionInner {
    state: Mutex<SessionState>,
    max_data_size: usize,
}

#[derive(Clone)]
pub struct Session {
    inner: Arc<SessionInner>,
}

impl Session {
    fn new(id: String, data: SessionData, is_new: bool, max_data_size: usize) -> Self {
        Self {
            inner: Arc::new(SessionInner {
                state: Mutex::new(SessionState {
                    id,
                    retired_ids: Vec::new(),
                    data,
                    is_new,
                    dirty: false,
                    destroyed: false,
                }),
                max_data_size,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, SessionState> {
        match self.inner.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn id(&self) -> String {
        self.lock().id.clone()
    }

    pub fn is_new(&self) -> bool {
        self.lock().is_new
    }

    pub fn get<T>(&self, key: &str) -> Result<Option<T>, SessionError>
    where
        T: DeserializeOwned,
    {
        self.lock().data.get_as(key)
    }

    pub fn set<T>(&self, key: &str, value: T) -> Result<(), SessionError>
    where
        T: Serialize,
    {
        let value = serde_json::to_value(value)
            .map_err(|error| SessionError::Serialize(error.to_string()))?;
        let mut state = self.lock();
        let mut candidate = state.data.clone();
        candidate.insert(key, value);
        if candidate.serialized_len()? > self.inner.max_data_size {
            return Err(SessionError::DataTooLarge {
                limit: self.inner.max_data_size,
            });
        }
        state.data = candidate;
        state.dirty = true;
        Ok(())
    }

    pub fn remove(&self, key: &str) -> Option<Value> {
        let mut state = self.lock();
        let removed = state.data.remove(key);
        if removed.is_some() {
            state.dirty = true;
        }
        removed
    }

    pub fn clear(&self) {
        let mut state = self.lock();
        if !state.data.is_empty() {
            state.data.clear();
            state.dirty = true;
        }
    }

    pub fn contains(&self, key: &str) -> bool {
        self.lock().data.get(key).is_some()
    }

    pub fn len(&self) -> usize {
        self.lock().data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().data.is_empty()
    }

    pub fn regenerate(&self) -> Result<(), SessionError> {
        let new_id = generate_session_id()?;
        let mut state = self.lock();
        if !state.is_new {
            let previous = state.id.clone();
            state.retired_ids.push(previous);
        }
        state.id = new_id;
        state.is_new = true;
        state.dirty = true;
        state.destroyed = false;
        Ok(())
    }

    pub fn rotate_for_privilege_change(&self) -> Result<(), SessionError> {
        self.regenerate()
    }

    pub fn destroy(&self) {
        let mut state = self.lock();
        state.destroyed = true;
        state.dirty = true;
        state.data.clear();
    }

    fn commit(&self) -> Commit {
        let mut state = self.lock();
        if state.destroyed {
            state.is_new = false;
            return Commit {
                id: state.id.clone(),
                retired_ids: std::mem::take(&mut state.retired_ids),
                data: None,
                destroyed: true,
                write: true,
            };
        }
        let write = state.dirty || state.is_new;
        state.dirty = false;
        state.is_new = false;
        Commit {
            id: state.id.clone(),
            retired_ids: std::mem::take(&mut state.retired_ids),
            data: write.then(|| state.data.clone()),
            destroyed: false,
            write,
        }
    }
}

impl FromRequest for Session {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        ctx.extension::<Session>()
            .map(|session| (*session).clone())
            .ok_or_else(|| {
                AppError::internal("session middleware is not configured for this route")
            })
    }
}

struct Commit {
    id: String,
    retired_ids: Vec<String>,
    data: Option<SessionData>,
    destroyed: bool,
    write: bool,
}

pub fn generate_session_id() -> Result<String, SessionError> {
    let mut bytes = [0u8; ID_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| SessionError::Random("system randomness is unavailable".to_owned()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[derive(Clone)]
pub struct SessionMiddleware {
    config: SessionConfig,
    store: Arc<dyn SessionStore>,
    key: Arc<hmac::Key>,
}

impl SessionMiddleware {
    pub fn try_new<S>(config: SessionConfig, store: S) -> Result<Self, SessionError>
    where
        S: SessionStore,
    {
        Self::try_with_shared_store(config, Arc::new(store))
    }

    pub fn try_with_shared_store(
        config: SessionConfig,
        store: Arc<dyn SessionStore>,
    ) -> Result<Self, SessionError> {
        config.validate()?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, &config.secret);
        Ok(Self {
            config,
            store,
            key: Arc::new(key),
        })
    }

    pub fn new<S>(config: SessionConfig, store: S) -> Self
    where
        S: SessionStore,
    {
        Self::try_new(config, store).unwrap_or_else(|error| panic!("{}", error.message()))
    }

    pub fn with_shared_store(config: SessionConfig, store: Arc<dyn SessionStore>) -> Self {
        Self::try_with_shared_store(config, store)
            .unwrap_or_else(|error| panic!("{}", error.message()))
    }

    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    fn policy(&self) -> SessionPolicy {
        SessionPolicy {
            ttl: self.config.ttl,
            idle_timeout: self.config.idle_timeout,
        }
    }

    fn sign(&self, id: &str) -> String {
        let tag = hmac::sign(&self.key, id.as_bytes());
        format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(id.as_bytes()),
            URL_SAFE_NO_PAD.encode(tag.as_ref())
        )
    }

    fn verify(&self, value: &str) -> Option<String> {
        let (id_part, tag_part) = value.split_once('.')?;
        let id = URL_SAFE_NO_PAD.decode(id_part).ok()?;
        let tag = URL_SAFE_NO_PAD.decode(tag_part).ok()?;
        if id.is_empty() || id.len() > MAX_ID_LEN {
            return None;
        }
        hmac::verify(&self.key, &id, &tag).ok()?;
        String::from_utf8(id).ok()
    }

    fn load(&self, ctx: &RequestContext) -> Result<Session, SessionError> {
        let cookies = Cookies::from_request(ctx).unwrap_or_default();
        let policy = self.policy();
        if let Some(value) = cookies.get(&self.config.cookie_name) {
            if let Some(id) = self.verify(value) {
                if let Some(data) = self.store.load_with_policy(&id, policy) {
                    if self.store.touch(&id, policy) {
                        return Ok(Session::new(id, data, false, self.config.max_data_size));
                    }
                }
            }
        }
        Ok(Session::new(
            generate_session_id()?,
            SessionData::new(),
            true,
            self.config.max_data_size,
        ))
    }

    fn cookie(&self, value: String, max_age: i64) -> SetCookie {
        let mut cookie = SetCookie::new(self.config.cookie_name.clone(), value)
            .path(self.config.path.clone())
            .max_age(max_age)
            .same_site(self.config.same_site);
        if self.config.http_only {
            cookie = cookie.http_only();
        }
        if self.config.secure {
            cookie = cookie.secure();
        }
        cookie
    }

    fn commit(&self, session: &Session) -> Result<Option<Commit>, SessionError> {
        let commit = session.commit();
        if !commit.write {
            return Ok(None);
        }
        if commit.destroyed {
            self.store.destroy(&commit.id);
            for id in &commit.retired_ids {
                self.store.destroy(id);
            }
            return Ok(Some(commit));
        }
        let Some(data) = commit.data.as_ref() else {
            return Ok(Some(commit));
        };
        if data.serialized_len()? > self.config.max_data_size {
            return Err(SessionError::DataTooLarge {
                limit: self.config.max_data_size,
            });
        }
        self.store
            .save_with_policy(&commit.id, data.clone(), self.policy());
        for id in &commit.retired_ids {
            self.store.destroy(id);
        }
        Ok(Some(commit))
    }
}

impl Middleware for SessionMiddleware {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn call(&self, mut ctx: RequestContext, next: Next) -> BoxFuture {
        let session = match self.load(&ctx) {
            Ok(session) => session,
            Err(error) => {
                return Box::pin(async move { AppError::from(error).into_response() });
            }
        };
        ctx.insert_extension(session.clone());
        let max_age = i64::try_from(self.config.ttl.as_secs()).unwrap_or(i64::MAX);
        let middleware = self.clone();
        Box::pin(async move {
            let mut response = next.run(ctx).await;
            match middleware.commit(&session) {
                Ok(Some(commit)) if commit.destroyed => {
                    let cookie = middleware.cookie(String::new(), 0);
                    if let Err(error) = cookie.append_to(&mut response) {
                        return error.into_response();
                    }
                }
                Ok(Some(commit)) => {
                    let cookie = middleware.cookie(middleware.sign(&commit.id), max_age);
                    if let Err(error) = cookie.append_to(&mut response) {
                        return error.into_response();
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    return AppError::from(error).into_response();
                }
            }
            response
        })
    }
}
