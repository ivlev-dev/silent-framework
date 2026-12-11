use crate::depth::Depth;
use crate::error::Result;
use crate::lock::{LockInfo, LockScope};
use crate::multistatus::{ActiveLock, DavProperty, LockDiscovery, PropValue};
use crate::name::PropertyName;
use crate::path::DavPath;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceStat {
    pub path: DavPath,
    pub is_collection: bool,
    pub content_length: u64,
    pub etag: String,
    pub last_modified: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DavLimits {
    pub max_resources: usize,
    pub max_resource_bytes: u64,
    pub max_total_bytes: u64,
    pub max_dead_properties: usize,
    pub max_locks: usize,
    pub max_path_bytes: usize,
    pub max_property_bytes: usize,
}

impl Default for DavLimits {
    fn default() -> Self {
        Self {
            max_resources: 10_000,
            max_resource_bytes: 64 * 1024 * 1024,
            max_total_bytes: 256 * 1024 * 1024,
            max_dead_properties: 128,
            max_locks: 1024,
            max_path_bytes: 4096,
            max_property_bytes: 256 * 1024,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockTokens {
    tokens: Vec<String>,
}

impl LockTokens {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, token: impl AsRef<str>) -> Self {
        self.add(token);
        self
    }

    pub fn add(&mut self, token: impl AsRef<str>) {
        let value = normalize_token(token.as_ref());
        if value.is_empty() || self.tokens.iter().any(|existing| existing == value) {
            return;
        }
        self.tokens.push(value.to_string());
    }

    pub fn contains(&self, token: &str) -> bool {
        let value = normalize_token(token);
        self.tokens
            .iter()
            .any(|existing| existing.as_str() == value)
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    pub fn as_slice(&self) -> &[String] {
        &self.tokens
    }
}

impl FromIterator<String> for LockTokens {
    fn from_iter<I: IntoIterator<Item = String>>(iter: I) -> Self {
        let mut tokens = Self::new();
        for token in iter {
            tokens.add(token);
        }
        tokens
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockRequest {
    pub scope: LockScope,
    pub depth: Depth,
    pub owner: Option<String>,
    pub timeout: Option<u64>,
}

impl LockRequest {
    pub fn new(scope: LockScope, depth: Depth) -> Self {
        Self {
            scope,
            depth,
            owner: None,
            timeout: None,
        }
    }

    pub fn exclusive(depth: Depth) -> Self {
        Self::new(LockScope::Exclusive, depth)
    }

    pub fn shared(depth: Depth) -> Self {
        Self::new(LockScope::Shared, depth)
    }

    pub fn with_owner(mut self, owner: impl Into<String>) -> Self {
        self.owner = Some(owner.into());
        self
    }

    pub fn with_timeout(mut self, seconds: u64) -> Self {
        self.timeout = Some(seconds);
        self
    }

    pub fn from_lock_info(info: &LockInfo) -> Self {
        let mut request = Self::new(info.scope, info.depth.unwrap_or(Depth::Infinity));
        if let Some(owner) = &info.owner {
            request = request.with_owner(owner.clone());
        }
        request
    }
}

impl From<&LockInfo> for LockRequest {
    fn from(info: &LockInfo) -> Self {
        Self::from_lock_info(info)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHandle {
    pub token: String,
    pub path: DavPath,
    pub scope: LockScope,
    pub depth: Depth,
    pub owner: Option<String>,
    pub timeout: Option<u64>,
    pub created: u64,
    pub refreshed: u64,
}

impl LockHandle {
    pub fn timeout_value(&self) -> String {
        match self.timeout {
            Some(seconds) => format!("Second-{seconds}"),
            None => String::from("Infinite"),
        }
    }

    pub fn to_active_lock(&self) -> Result<ActiveLock> {
        let mut lock = ActiveLock::new(self.scope, self.depth, self.token.clone())?
            .with_root(self.path.as_str())
            .with_timeout(self.timeout_value());
        if let Some(owner) = &self.owner {
            lock = lock.with_owner(owner.clone());
        }
        Ok(lock)
    }

    pub fn to_lock_discovery(&self) -> Result<LockDiscovery> {
        Ok(LockDiscovery::new().with_lock(self.to_active_lock()?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutOutcome {
    pub created: bool,
    pub stat: ResourceStat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyOutcome {
    pub overwritten: bool,
    pub resources: usize,
}

pub trait DavBackend {
    fn stat(&self, path: &DavPath) -> Result<ResourceStat>;

    fn exists(&self, path: &DavPath) -> bool {
        self.stat(path).is_ok()
    }

    fn list(&self, path: &DavPath, depth: Depth) -> Result<Vec<ResourceStat>>;

    fn get(&self, path: &DavPath) -> Result<Vec<u8>>;

    fn put(&mut self, path: &DavPath, body: &[u8], tokens: &LockTokens) -> Result<PutOutcome>;

    fn delete(&mut self, path: &DavPath, depth: Depth, tokens: &LockTokens) -> Result<()>;

    fn mkcol(&mut self, path: &DavPath, tokens: &LockTokens) -> Result<()>;

    fn live_properties(&self, path: &DavPath) -> Result<Vec<DavProperty>>;

    fn get_dead_properties(&self, path: &DavPath) -> Result<Vec<DavProperty>>;

    fn get_dead_property(&self, path: &DavPath, name: &PropertyName) -> Result<Option<PropValue>>;

    fn set_dead_property(
        &mut self,
        path: &DavPath,
        name: PropertyName,
        value: PropValue,
        tokens: &LockTokens,
    ) -> Result<()>;

    fn remove_dead_property(
        &mut self,
        path: &DavPath,
        name: &PropertyName,
        tokens: &LockTokens,
    ) -> Result<bool>;

    fn lock(&mut self, path: &DavPath, request: &LockRequest) -> Result<LockHandle>;

    fn unlock(&mut self, path: &DavPath, token: &str) -> Result<()>;

    fn refresh_lock(
        &mut self,
        path: &DavPath,
        token: &str,
        timeout: Option<u64>,
    ) -> Result<LockHandle>;

    fn locks(&self, path: &DavPath) -> Result<Vec<LockHandle>>;

    fn check_lock(&self, path: &DavPath, tokens: &LockTokens) -> Result<()>;

    fn copy(
        &mut self,
        from: &DavPath,
        to: &DavPath,
        depth: Depth,
        overwrite: bool,
        tokens: &LockTokens,
    ) -> Result<CopyOutcome>;

    fn move_resource(
        &mut self,
        from: &DavPath,
        to: &DavPath,
        depth: Depth,
        overwrite: bool,
        tokens: &LockTokens,
    ) -> Result<CopyOutcome>;
}

fn normalize_token(token: &str) -> &str {
    let trimmed = token.trim();
    trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(trimmed)
}
