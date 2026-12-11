use std::collections::BTreeMap;

use crate::backend::{
    CopyOutcome, DavBackend, DavLimits, LockHandle, LockRequest, LockTokens, PutOutcome,
    ResourceStat,
};
use crate::depth::Depth;
use crate::error::{DavError, Result};
use crate::lock::LockScope;
use crate::multistatus::{DavProperty, PropValue, Status};
use crate::name::PropertyName;
use crate::path::DavPath;
use crate::proppatch::{PatchOp, PropPatch};

const MODIFIED_EPOCH: u64 = 1_700_000_000;
const GOLDEN_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

#[derive(Debug, Clone)]
struct Resource {
    is_collection: bool,
    body: Vec<u8>,
    etag: String,
    modified: u64,
    dead: BTreeMap<PropertyName, PropValue>,
}

impl Resource {
    fn collection(etag: String, modified: u64) -> Self {
        Self {
            is_collection: true,
            body: Vec::new(),
            etag,
            modified,
            dead: BTreeMap::new(),
        }
    }

    fn file(body: Vec<u8>, etag: String, modified: u64) -> Self {
        Self {
            is_collection: false,
            body,
            etag,
            modified,
            dead: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct StoredLock {
    path: DavPath,
    scope: LockScope,
    depth: Depth,
    owner: Option<String>,
    timeout: Option<u64>,
    created: u64,
    refreshed: u64,
}

impl StoredLock {
    fn handle(&self, token: &str) -> LockHandle {
        LockHandle {
            token: token.to_string(),
            path: self.path.clone(),
            scope: self.scope,
            depth: self.depth,
            owner: self.owner.clone(),
            timeout: self.timeout,
            created: self.created,
            refreshed: self.refreshed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MemoryDav {
    resources: BTreeMap<DavPath, Resource>,
    locks: BTreeMap<String, StoredLock>,
    limits: DavLimits,
    seed: u64,
    revision: u64,
    token_seq: u64,
    total_bytes: u64,
}

impl MemoryDav {
    pub fn new() -> Self {
        Self::with_limits(DavLimits::default())
    }

    pub fn with_limits(limits: DavLimits) -> Self {
        Self::with_seed_and_limits(0, limits)
    }

    pub fn with_seed(seed: u64) -> Self {
        Self::with_seed_and_limits(seed, DavLimits::default())
    }

    pub fn with_seed_and_limits(seed: u64, limits: DavLimits) -> Self {
        let mut dav = Self {
            resources: BTreeMap::new(),
            locks: BTreeMap::new(),
            limits,
            seed,
            revision: 0,
            token_seq: 0,
            total_bytes: 0,
        };
        let etag = dav.make_etag(0);
        dav.resources
            .insert(DavPath::root(), Resource::collection(etag, MODIFIED_EPOCH));
        dav
    }

    pub fn limits(&self) -> DavLimits {
        self.limits
    }

    pub fn resource_count(&self) -> usize {
        self.resources.len()
    }

    pub fn lock_count(&self) -> usize {
        self.locks.len()
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn apply_proppatch(
        &mut self,
        path: &DavPath,
        patch: &PropPatch,
        tokens: &LockTokens,
    ) -> Result<Vec<(PropertyName, Status)>> {
        self.resource(path)?;
        self.check_lock(path, tokens)?;

        let dead = &self.resource(path)?.dead;
        let mut resulting = dead.len();
        let mut seen: Vec<&PropertyName> = Vec::new();
        for operation in &patch.properties {
            if matches!(&operation.operation, PatchOp::Set { .. })
                && !dead.contains_key(&operation.name)
                && !seen.contains(&&operation.name)
            {
                seen.push(&operation.name);
                resulting += 1;
            }
        }
        if resulting > self.limits.max_dead_properties {
            return Err(DavError::TooManyDeadProperties);
        }

        if let Some(index) = patch.properties.iter().position(|operation| {
            matches!(
                &operation.operation,
                PatchOp::Set { value } if value.len() > self.limits.max_property_bytes
            )
        }) {
            let failure = Status::insufficient_storage();
            let dependency = Status::failed_dependency();
            return Ok(patch
                .properties
                .iter()
                .enumerate()
                .map(|(position, operation)| {
                    let status = if position == index {
                        failure.clone()
                    } else {
                        dependency.clone()
                    };
                    (operation.name.clone(), status)
                })
                .collect());
        }

        let resource = self.resource_mut(path)?;
        let mut results = Vec::with_capacity(patch.properties.len());
        for operation in &patch.properties {
            match &operation.operation {
                PatchOp::Set { value } => {
                    resource
                        .dead
                        .insert(operation.name.clone(), PropValue::Text(value.clone()));
                }
                PatchOp::Remove => {
                    resource.dead.remove(&operation.name);
                }
            }
            results.push((operation.name.clone(), Status::ok()));
        }
        Ok(results)
    }

    fn resource(&self, path: &DavPath) -> Result<&Resource> {
        self.resources.get(path).ok_or(DavError::NotFound)
    }

    fn resource_mut(&mut self, path: &DavPath) -> Result<&mut Resource> {
        self.resources.get_mut(path).ok_or(DavError::NotFound)
    }

    fn ensure_path_limit(&self, path: &DavPath) -> Result<()> {
        if path.as_str().len() > self.limits.max_path_bytes {
            return Err(DavError::PathTooLong);
        }
        Ok(())
    }

    fn ensure_parent(&self, path: &DavPath) -> Result<()> {
        let parent = path.parent().ok_or(DavError::Forbidden)?;
        match self.resources.get(&parent) {
            Some(resource) if resource.is_collection => Ok(()),
            _ => Err(DavError::Conflict),
        }
    }

    fn has_children(&self, path: &DavPath) -> bool {
        self.resources
            .keys()
            .any(|candidate| path.is_ancestor_of(candidate))
    }

    fn check_subtree_locks(&self, path: &DavPath, tokens: &LockTokens) -> Result<()> {
        for (token, lock) in &self.locks {
            if (lock.path == *path || path.is_ancestor_of(&lock.path)) && !tokens.contains(token) {
                return Err(DavError::Locked);
            }
        }
        Ok(())
    }

    fn collect_subtree(&self, path: &DavPath, depth: Depth) -> Result<Vec<(DavPath, Resource)>> {
        let mut entries = Vec::new();
        for (candidate, resource) in &self.resources {
            if candidate == path || (depth.is_infinity() && path.is_ancestor_of(candidate)) {
                entries.push((candidate.clone(), resource.clone()));
            }
        }
        if entries.is_empty() {
            return Err(DavError::NotFound);
        }
        Ok(entries)
    }

    fn subtree_usage(&self, path: &DavPath) -> (usize, u64) {
        let mut count = 0usize;
        let mut bytes = 0u64;
        for (candidate, resource) in &self.resources {
            if candidate == path || path.is_ancestor_of(candidate) {
                count += 1;
                bytes = bytes.saturating_add(resource.body.len() as u64);
            }
        }
        (count, bytes)
    }

    fn remove_subtree(&mut self, path: &DavPath) -> Result<(usize, u64)> {
        let keys: Vec<DavPath> = self
            .resources
            .keys()
            .filter(|candidate| *candidate == path || path.is_ancestor_of(candidate))
            .cloned()
            .collect();
        if keys.is_empty() {
            return Err(DavError::NotFound);
        }
        let mut count = 0usize;
        let mut bytes = 0u64;
        for key in keys {
            if let Some(resource) = self.resources.remove(&key) {
                bytes = bytes.saturating_add(resource.body.len() as u64);
                count += 1;
            }
        }
        self.total_bytes = self.total_bytes.saturating_sub(bytes);
        let tokens: Vec<String> = self
            .locks
            .iter()
            .filter(|(_, lock)| lock.path == *path || path.is_ancestor_of(&lock.path))
            .map(|(token, _)| token.clone())
            .collect();
        for token in tokens {
            self.locks.remove(&token);
        }
        Ok((count, bytes))
    }

    fn recount_bytes(&mut self) {
        self.total_bytes = self
            .resources
            .values()
            .map(|resource| resource.body.len() as u64)
            .sum();
    }

    fn next_timestamp(&mut self) -> u64 {
        self.revision = self.revision.saturating_add(1);
        MODIFIED_EPOCH.saturating_add(self.revision)
    }

    fn touch(&mut self) -> (String, u64) {
        let modified = self.next_timestamp();
        let etag = self.make_etag(self.revision);
        (etag, modified)
    }

    fn make_etag(&self, revision: u64) -> String {
        let mut state = self.seed ^ revision.wrapping_mul(GOLDEN_GAMMA);
        let high = splitmix64(&mut state);
        let low = splitmix64(&mut state);
        format!("\"{high:016x}{low:016x}\"")
    }

    fn next_token(&mut self) -> String {
        self.token_seq = self.token_seq.wrapping_add(1);
        let mut state = self.seed ^ self.token_seq.wrapping_mul(GOLDEN_GAMMA);
        let a = splitmix64(&mut state) as u32;
        let b = (splitmix64(&mut state) >> 16) as u16;
        let c = ((splitmix64(&mut state) >> 16) as u16 & 0x0fff) | 0x4000;
        let d = ((splitmix64(&mut state) >> 16) as u16 & 0x3fff) | 0x8000;
        let e = splitmix64(&mut state) & 0x0000_ffff_ffff_ffff;
        format!("opaquelocktoken:{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}")
    }
}

impl Default for MemoryDav {
    fn default() -> Self {
        Self::new()
    }
}

impl DavBackend for MemoryDav {
    fn stat(&self, path: &DavPath) -> Result<ResourceStat> {
        let resource = self.resource(path)?;
        Ok(ResourceStat {
            path: path.clone(),
            is_collection: resource.is_collection,
            content_length: resource.body.len() as u64,
            etag: resource.etag.clone(),
            last_modified: resource.modified,
        })
    }

    fn exists(&self, path: &DavPath) -> bool {
        self.resources.contains_key(path)
    }

    fn list(&self, path: &DavPath, depth: Depth) -> Result<Vec<ResourceStat>> {
        let is_collection = self.resource(path)?.is_collection;
        let mut stats = vec![self.stat(path)?];
        if matches!(depth, Depth::Zero) || !is_collection {
            return Ok(stats);
        }
        for candidate in self.resources.keys() {
            if candidate == path || !path.is_ancestor_of(candidate) {
                continue;
            }
            if matches!(depth, Depth::One) && candidate.depth() != path.depth() + 1 {
                continue;
            }
            stats.push(self.stat(candidate)?);
        }
        Ok(stats)
    }

    fn get(&self, path: &DavPath) -> Result<Vec<u8>> {
        let resource = self.resource(path)?;
        if resource.is_collection {
            return Err(DavError::MethodNotAllowed);
        }
        Ok(resource.body.clone())
    }

    fn put(&mut self, path: &DavPath, body: &[u8], tokens: &LockTokens) -> Result<PutOutcome> {
        self.ensure_path_limit(path)?;
        self.check_lock(path, tokens)?;
        let length = body.len() as u64;
        if length > self.limits.max_resource_bytes {
            return Err(DavError::ResourceTooLarge);
        }
        let previous = match self.resources.get(path) {
            Some(resource) if resource.is_collection => return Err(DavError::MethodNotAllowed),
            Some(resource) => resource.body.len() as u64,
            None => {
                self.ensure_parent(path)?;
                0
            }
        };
        let created = !self.resources.contains_key(path);
        if created && self.resources.len() >= self.limits.max_resources {
            return Err(DavError::TooManyResources);
        }
        let total = self
            .total_bytes
            .saturating_sub(previous)
            .saturating_add(length);
        if total > self.limits.max_total_bytes {
            return Err(DavError::StorageFull);
        }

        let (etag, modified) = self.touch();
        match self.resources.get_mut(path) {
            Some(resource) => {
                resource.body = body.to_vec();
                resource.etag = etag;
                resource.modified = modified;
            }
            None => {
                self.resources
                    .insert(path.clone(), Resource::file(body.to_vec(), etag, modified));
            }
        }
        self.total_bytes = total;
        Ok(PutOutcome {
            created,
            stat: self.stat(path)?,
        })
    }

    fn delete(&mut self, path: &DavPath, depth: Depth, tokens: &LockTokens) -> Result<()> {
        if path.is_root() {
            return Err(DavError::Forbidden);
        }
        let is_collection = self.resource(path)?.is_collection;
        self.check_lock(path, tokens)?;
        self.check_subtree_locks(path, tokens)?;
        if is_collection && !depth.is_infinity() && self.has_children(path) {
            return Err(DavError::Conflict);
        }
        self.remove_subtree(path)?;
        Ok(())
    }

    fn mkcol(&mut self, path: &DavPath, tokens: &LockTokens) -> Result<()> {
        self.ensure_path_limit(path)?;
        if self.resources.contains_key(path) {
            return Err(DavError::MethodNotAllowed);
        }
        self.check_lock(path, tokens)?;
        self.ensure_parent(path)?;
        if self.resources.len() >= self.limits.max_resources {
            return Err(DavError::TooManyResources);
        }
        let (etag, modified) = self.touch();
        self.resources
            .insert(path.clone(), Resource::collection(etag, modified));
        Ok(())
    }

    fn live_properties(&self, path: &DavPath) -> Result<Vec<DavProperty>> {
        let resource = self.resource(path)?;
        let resourcetype = if resource.is_collection {
            PropValue::Xml(String::from("<D:collection/>"))
        } else {
            PropValue::Empty
        };
        let mut properties = vec![
            DavProperty::new(PropertyName::dav("resourcetype")?, resourcetype),
            DavProperty::text(PropertyName::dav("getetag")?, resource.etag.clone()),
            DavProperty::text(
                PropertyName::dav("getlastmodified")?,
                resource.modified.to_string(),
            ),
        ];
        if !resource.is_collection {
            properties.push(DavProperty::text(
                PropertyName::dav("getcontentlength")?,
                resource.body.len().to_string(),
            ));
        }
        Ok(properties)
    }

    fn get_dead_properties(&self, path: &DavPath) -> Result<Vec<DavProperty>> {
        let resource = self.resource(path)?;
        Ok(resource
            .dead
            .iter()
            .map(|(name, value)| DavProperty::new(name.clone(), value.clone()))
            .collect())
    }

    fn get_dead_property(&self, path: &DavPath, name: &PropertyName) -> Result<Option<PropValue>> {
        let resource = self.resource(path)?;
        Ok(resource.dead.get(name).cloned())
    }

    fn set_dead_property(
        &mut self,
        path: &DavPath,
        name: PropertyName,
        value: PropValue,
        tokens: &LockTokens,
    ) -> Result<()> {
        self.check_lock(path, tokens)?;
        if prop_value_len(&value) > self.limits.max_property_bytes {
            return Err(DavError::ValueTooLarge);
        }
        let resource = self.resource(path)?;
        if !resource.dead.contains_key(&name)
            && resource.dead.len() >= self.limits.max_dead_properties
        {
            return Err(DavError::TooManyDeadProperties);
        }
        self.resource_mut(path)?.dead.insert(name, value);
        Ok(())
    }

    fn remove_dead_property(
        &mut self,
        path: &DavPath,
        name: &PropertyName,
        tokens: &LockTokens,
    ) -> Result<bool> {
        self.check_lock(path, tokens)?;
        let resource = self.resource_mut(path)?;
        Ok(resource.dead.remove(name).is_some())
    }

    fn lock(&mut self, path: &DavPath, request: &LockRequest) -> Result<LockHandle> {
        self.ensure_path_limit(path)?;
        if !matches!(request.depth, Depth::Zero | Depth::Infinity) {
            return Err(DavError::InvalidDepth);
        }
        if let Some(owner) = &request.owner {
            if owner.len() > self.limits.max_property_bytes {
                return Err(DavError::ValueTooLarge);
            }
        }
        if matches!(request.timeout, Some(0)) {
            return Err(DavError::InvalidTimeout);
        }
        self.resource(path)?;
        if self.locks.len() >= self.limits.max_locks {
            return Err(DavError::TooManyLocks);
        }
        for lock in self.locks.values() {
            let exclusive =
                lock.scope == LockScope::Exclusive || request.scope == LockScope::Exclusive;
            if exclusive && locks_overlap(lock, path, request.depth) {
                return Err(DavError::Locked);
            }
        }
        let token = self.next_token();
        let now = self.next_timestamp();
        let lock = StoredLock {
            path: path.clone(),
            scope: request.scope,
            depth: request.depth,
            owner: request.owner.clone(),
            timeout: request.timeout,
            created: now,
            refreshed: now,
        };
        self.locks.insert(token.clone(), lock.clone());
        Ok(lock.handle(&token))
    }

    fn unlock(&mut self, path: &DavPath, token: &str) -> Result<()> {
        if !valid_lock_token(token) {
            return Err(DavError::InvalidLockToken);
        }
        let matches = self.locks.get(token).is_some_and(|lock| lock.path == *path);
        if !matches {
            return Err(DavError::Conflict);
        }
        self.locks.remove(token);
        Ok(())
    }

    fn refresh_lock(
        &mut self,
        path: &DavPath,
        token: &str,
        timeout: Option<u64>,
    ) -> Result<LockHandle> {
        if matches!(timeout, Some(0)) {
            return Err(DavError::InvalidTimeout);
        }
        if !valid_lock_token(token) {
            return Err(DavError::InvalidLockToken);
        }
        match self.locks.get(token) {
            None => return Err(DavError::Conflict),
            Some(lock) if lock.path != *path => return Err(DavError::Conflict),
            Some(_) => {}
        }
        let now = self.next_timestamp();
        let lock = self.locks.get_mut(token).ok_or(DavError::Conflict)?;
        if let Some(value) = timeout {
            lock.timeout = Some(value);
        }
        lock.refreshed = now;
        Ok(lock.handle(token))
    }

    fn locks(&self, path: &DavPath) -> Result<Vec<LockHandle>> {
        self.resource(path)?;
        Ok(self
            .locks
            .iter()
            .filter(|(_, lock)| lock_covers(lock, path))
            .map(|(token, lock)| lock.handle(token))
            .collect())
    }

    fn check_lock(&self, path: &DavPath, tokens: &LockTokens) -> Result<()> {
        for (token, lock) in &self.locks {
            if lock_covers(lock, path) && !tokens.contains(token) {
                return Err(DavError::Locked);
            }
        }
        Ok(())
    }

    fn copy(
        &mut self,
        from: &DavPath,
        to: &DavPath,
        depth: Depth,
        overwrite: bool,
        tokens: &LockTokens,
    ) -> Result<CopyOutcome> {
        if from == to || from.is_root() || to.is_root() {
            return Err(DavError::Forbidden);
        }
        if matches!(depth, Depth::One) {
            return Err(DavError::InvalidDepth);
        }
        if from.is_ancestor_of(to) {
            return Err(DavError::Forbidden);
        }
        self.ensure_path_limit(to)?;
        self.resource(from)?;
        self.check_lock(to, tokens)?;
        self.ensure_parent(to)?;

        let entries = self.collect_subtree(from, depth)?;
        let overwritten = self.resources.contains_key(to);
        if overwritten && !overwrite {
            return Err(DavError::PreconditionFailed);
        }
        if overwritten {
            self.check_subtree_locks(to, tokens)?;
        }

        let mut mapped = Vec::with_capacity(entries.len());
        for (path, resource) in entries {
            mapped.push((rebase(from, to, &path)?, resource));
        }
        let added: u64 = mapped
            .iter()
            .map(|(_, resource)| resource.body.len() as u64)
            .sum();
        let (dest_count, dest_bytes) = if overwritten {
            self.subtree_usage(to)
        } else {
            (0, 0)
        };
        let total = self
            .total_bytes
            .saturating_sub(dest_bytes)
            .saturating_add(added);
        if total > self.limits.max_total_bytes {
            return Err(DavError::StorageFull);
        }
        let count = self
            .resources
            .len()
            .saturating_sub(dest_count)
            .saturating_add(mapped.len());
        if count > self.limits.max_resources {
            return Err(DavError::TooManyResources);
        }
        if overwritten {
            self.remove_subtree(to)?;
        }
        let resources = mapped.len();
        for (target, resource) in mapped {
            self.resources.insert(target, resource);
        }
        self.recount_bytes();
        Ok(CopyOutcome {
            overwritten,
            resources,
        })
    }

    fn move_resource(
        &mut self,
        from: &DavPath,
        to: &DavPath,
        depth: Depth,
        overwrite: bool,
        tokens: &LockTokens,
    ) -> Result<CopyOutcome> {
        if from == to || from.is_root() || to.is_root() {
            return Err(DavError::Forbidden);
        }
        if matches!(depth, Depth::One) {
            return Err(DavError::InvalidDepth);
        }
        if from.is_ancestor_of(to) || to.is_ancestor_of(from) {
            return Err(DavError::Conflict);
        }
        self.ensure_path_limit(to)?;
        let is_collection = self.resource(from)?.is_collection;
        if is_collection && !depth.is_infinity() {
            return Err(DavError::InvalidDepth);
        }
        self.check_lock(from, tokens)?;
        self.check_subtree_locks(from, tokens)?;
        self.check_lock(to, tokens)?;
        self.ensure_parent(to)?;

        let overwritten = self.resources.contains_key(to);
        if overwritten && !overwrite {
            return Err(DavError::PreconditionFailed);
        }
        if overwritten {
            self.check_subtree_locks(to, tokens)?;
        }
        let entries = self.collect_subtree(from, Depth::Infinity)?;
        let mut mapped = Vec::with_capacity(entries.len());
        for (path, resource) in entries {
            mapped.push((rebase(from, to, &path)?, resource));
        }
        let resources = mapped.len();
        if overwritten {
            self.remove_subtree(to)?;
        }
        self.remove_subtree(from)?;
        for (target, resource) in mapped {
            self.resources.insert(target, resource);
        }
        self.recount_bytes();
        Ok(CopyOutcome {
            overwritten,
            resources,
        })
    }
}

fn valid_lock_token(token: &str) -> bool {
    !token.is_empty()
        && !token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '<' | '>'))
}

fn prop_value_len(value: &PropValue) -> usize {
    match value {
        PropValue::Empty => 0,
        PropValue::Text(text) | PropValue::Xml(text) => text.len(),
    }
}

fn lock_covers(lock: &StoredLock, target: &DavPath) -> bool {
    lock.path == *target || (lock.depth.is_infinity() && lock.path.is_ancestor_of(target))
}

fn locks_overlap(lock: &StoredLock, path: &DavPath, depth: Depth) -> bool {
    lock_covers(lock, path) || (depth.is_infinity() && path.is_ancestor_of(&lock.path))
}

fn rebase(from: &DavPath, to: &DavPath, path: &DavPath) -> Result<DavPath> {
    let suffix = path
        .as_str()
        .strip_prefix(from.as_str())
        .ok_or(DavError::InvalidPath)?;
    if suffix.is_empty() {
        return Ok(to.clone());
    }
    DavPath::parse(&format!("{}{}", to.as_str(), suffix))
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(GOLDEN_GAMMA);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}
