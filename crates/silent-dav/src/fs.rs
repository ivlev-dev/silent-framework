use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::backend::{
    CopyOutcome, DavBackend, DavLimits, LockHandle, LockRequest, LockTokens, PutOutcome,
    ResourceStat,
};
use crate::depth::Depth;
use crate::error::{DavError, Result};
use crate::lock::LockScope;
use crate::multistatus::{DavProperty, LockDiscovery, PropValue};
use crate::name::PropertyName;
use crate::path::DavPath;

const GOLDEN_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
const SUPPORTED_LOCK: &str = concat!(
    "<D:lockentry><D:lockscope><D:exclusive/></D:lockscope>",
    "<D:locktype><D:write/></D:locktype></D:lockentry>",
    "<D:lockentry><D:lockscope><D:shared/></D:lockscope>",
    "<D:locktype><D:write/></D:locktype></D:lockentry>"
);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

#[derive(Debug, Default)]
struct MetaState {
    dead: BTreeMap<DavPath, BTreeMap<PropertyName, PropValue>>,
    locks: BTreeMap<String, StoredLock>,
    token_seq: u64,
}

#[derive(Debug)]
struct PlanEntry {
    source_path: DavPath,
    target_path: DavPath,
    source: PathBuf,
    target: PathBuf,
    is_collection: bool,
    bytes: u64,
}

/// Filesystem-backed WebDAV backend rooted at a canonical directory.
///
/// The backend is synchronous and performs blocking `std::fs` calls. It is an
/// MVP implementation; asynchronous file I/O is a separate stage.
///
/// Dead properties and locks live only in process memory and are lost on
/// restart. They are keyed by normalized [`DavPath`].
///
/// Filesystem names are exposed only when they are valid UTF-8 DAV segments.
/// Symlinks are followed only when their canonical target stays inside the
/// root; a final symlink to a file inside the root is readable. Writes and
/// deletes replace or remove the link itself.
#[derive(Debug)]
pub struct FsDav {
    root: PathBuf,
    limits: DavLimits,
    meta: Mutex<MetaState>,
}

impl FsDav {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Self::with_limits(root, DavLimits::default())
    }

    pub fn with_limits(root: impl AsRef<Path>, limits: DavLimits) -> Result<Self> {
        let root = fs::canonicalize(root.as_ref()).map_err(map_io)?;
        let metadata = fs::metadata(&root).map_err(map_io)?;
        if !metadata.is_dir() {
            return Err(DavError::Forbidden);
        }
        Ok(Self {
            root,
            limits,
            meta: Mutex::new(MetaState::default()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn limits(&self) -> DavLimits {
        self.limits
    }

    fn state(&self) -> MutexGuard<'_, MetaState> {
        self.meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn validate_path(&self, path: &DavPath) -> Result<()> {
        if path.as_str().len() > self.limits.max_path_bytes {
            return Err(DavError::PathTooLong);
        }
        if path.as_str().contains('\0') {
            return Err(DavError::InvalidPath);
        }
        for segment in path.segments() {
            if segment.is_empty()
                || segment == "."
                || segment == ".."
                || segment.contains('/')
                || segment.contains('\\')
                || segment.chars().any(char::is_control)
            {
                return Err(DavError::InvalidPath);
            }
        }
        Ok(())
    }

    fn ensure_within(&self, target: &Path) -> Result<()> {
        if target.starts_with(&self.root) {
            Ok(())
        } else {
            Err(DavError::Forbidden)
        }
    }

    fn resolve_lexical(&self, path: &DavPath) -> Result<PathBuf> {
        self.validate_path(path)?;
        let segments: Vec<&str> = path.segments().collect();
        let mut current = self.root.clone();
        for (index, segment) in segments.iter().enumerate() {
            let last = index + 1 == segments.len();
            let candidate = current.join(segment);
            match fs::symlink_metadata(&candidate) {
                Ok(metadata) if metadata.file_type().is_symlink() && !last => {
                    let target = fs::canonicalize(&candidate).map_err(map_io)?;
                    self.ensure_within(&target)?;
                    current = target;
                }
                Ok(_) => current = candidate,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if last {
                        return Ok(candidate);
                    }
                    return Err(DavError::NotFound);
                }
                Err(error) => return Err(map_io(error)),
            }
        }
        Ok(current)
    }

    fn resolve_read(&self, path: &DavPath) -> Result<PathBuf> {
        let lexical = self.resolve_lexical(path)?;
        match fs::symlink_metadata(&lexical) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = fs::canonicalize(&lexical).map_err(map_io)?;
                self.ensure_within(&target)?;
                Ok(target)
            }
            Ok(_) => Ok(lexical),
            Err(error) => Err(map_io(error)),
        }
    }

    fn resolve_parent(&self, path: &DavPath) -> Result<(PathBuf, OsString)> {
        self.validate_path(path)?;
        let parent = path.parent().ok_or(DavError::Forbidden)?;
        let name = path.name().ok_or(DavError::Forbidden)?;
        let parent_path = match self.resolve_read(&parent) {
            Ok(parent_path) => parent_path,
            Err(DavError::NotFound) => return Err(DavError::Conflict),
            Err(error) => return Err(error),
        };
        let metadata = match fs::metadata(&parent_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(DavError::Conflict);
            }
            Err(error) => return Err(map_io(error)),
        };
        if !metadata.is_dir() {
            return Err(DavError::Conflict);
        }
        Ok((parent_path, OsString::from(name)))
    }

    fn resolve_destination(&self, path: &DavPath) -> Result<PathBuf> {
        let (parent, name) = self.resolve_parent(path)?;
        Ok(parent.join(name))
    }

    fn stat_at(&self, path: &DavPath, metadata: &fs::Metadata) -> ResourceStat {
        let is_collection = metadata.is_dir();
        ResourceStat {
            path: path.clone(),
            is_collection,
            content_length: if is_collection { 0 } else { metadata.len() },
            etag: etag_for(metadata),
            last_modified: modified_seconds(metadata),
        }
    }

    fn read_names(dir: &Path) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir).map_err(map_io)? {
            let entry = entry.map_err(map_io)?;
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    fn collect_children(
        &self,
        prefix: &DavPath,
        real: &Path,
        depth: Depth,
        out: &mut Vec<ResourceStat>,
    ) -> Result<()> {
        for name in Self::read_names(real)? {
            let Ok(child) = prefix.join(&name) else {
                continue;
            };
            let stat = match self.stat(&child) {
                Ok(stat) => stat,
                Err(DavError::NotFound) | Err(DavError::Forbidden) => continue,
                Err(error) => return Err(error),
            };
            let descend = depth.is_infinity() && stat.is_collection;
            out.push(stat);
            if out.len() > self.limits.max_resources {
                return Err(DavError::TooManyResources);
            }
            if descend {
                let Ok(lexical) = self.resolve_lexical(&child) else {
                    continue;
                };
                let Ok(target) = self.resolve_read(&child) else {
                    continue;
                };
                if lexical != target {
                    continue;
                }
                self.collect_children(&child, &target, depth, out)?;
            }
        }
        Ok(())
    }

    fn subtree_usage(&self, real: &Path) -> Result<(usize, u64)> {
        let metadata = fs::symlink_metadata(real).map_err(map_io)?;
        let mut count = 1usize;
        let mut bytes = if metadata.is_file() {
            metadata.len()
        } else {
            0
        };
        if metadata.is_dir() {
            for name in Self::read_names(real)? {
                let (child_count, child_bytes) = self.subtree_usage(&real.join(name))?;
                count = count.saturating_add(child_count);
                bytes = bytes.saturating_add(child_bytes);
            }
        }
        Ok((count, bytes))
    }

    fn used_bytes(&self) -> Result<u64> {
        Ok(self.subtree_usage(&self.root)?.1)
    }

    fn write_atomic(&self, target: &Path, body: &[u8]) -> Result<()> {
        let parent = target.parent().ok_or(DavError::Forbidden)?;
        let name = target.file_name().ok_or(DavError::Forbidden)?;
        let (temp, mut file) = create_temp(parent, name)?;
        if let Err(error) = file.write_all(body) {
            drop(file);
            let _ = fs::remove_file(&temp);
            return Err(map_io(error));
        }
        if let Err(error) = file.sync_all() {
            drop(file);
            let _ = fs::remove_file(&temp);
            return Err(map_io(error));
        }
        drop(file);
        if let Err(error) = fs::rename(&temp, target) {
            let _ = fs::remove_file(&temp);
            return Err(map_io(error));
        }
        Ok(())
    }

    fn remove_path(path: &Path) -> Result<()> {
        let metadata = fs::symlink_metadata(path).map_err(map_io)?;
        if metadata.is_dir() {
            fs::remove_dir_all(path).map_err(map_io)
        } else {
            fs::remove_file(path).map_err(map_io)
        }
    }

    fn plan_entry(
        &self,
        source_path: &DavPath,
        target_path: &DavPath,
        source: &Path,
        target: &Path,
        recurse: bool,
        entries: &mut Vec<PlanEntry>,
    ) -> Result<()> {
        let metadata = fs::metadata(source).map_err(map_io)?;
        let is_collection = metadata.is_dir();
        let bytes = if is_collection { 0 } else { metadata.len() };
        entries.push(PlanEntry {
            source_path: source_path.clone(),
            target_path: target_path.clone(),
            source: source.to_path_buf(),
            target: target.to_path_buf(),
            is_collection,
            bytes,
        });
        if !is_collection || !recurse {
            return Ok(());
        }
        for name in Self::read_names(source)? {
            let (Ok(child_source_path), Ok(child_target_path)) =
                (source_path.join(&name), target_path.join(&name))
            else {
                continue;
            };
            let child_lexical = source.join(&name);
            let Ok(child_meta) = fs::symlink_metadata(&child_lexical) else {
                continue;
            };
            if child_meta.file_type().is_symlink() {
                let Ok(resolved) = fs::canonicalize(&child_lexical) else {
                    continue;
                };
                if self.ensure_within(&resolved).is_err() {
                    continue;
                }
                let Ok(resolved_meta) = fs::metadata(&resolved) else {
                    continue;
                };
                let is_collection = resolved_meta.is_dir();
                entries.push(PlanEntry {
                    source_path: child_source_path,
                    target_path: child_target_path,
                    source: resolved,
                    target: target.join(&name),
                    is_collection,
                    bytes: if is_collection {
                        0
                    } else {
                        resolved_meta.len()
                    },
                });
            } else {
                self.plan_entry(
                    &child_source_path,
                    &child_target_path,
                    &child_lexical,
                    &target.join(&name),
                    true,
                    entries,
                )?;
            }
        }
        Ok(())
    }

    fn perform_copy(&self, plan: &[PlanEntry], overwritten: bool, target: &Path) -> Result<()> {
        if overwritten {
            Self::remove_path(target)?;
        }
        let result = (|| {
            for entry in plan {
                if entry.is_collection {
                    fs::create_dir(&entry.target).map_err(map_io)?;
                } else {
                    if entry.bytes > self.limits.max_resource_bytes {
                        return Err(DavError::ResourceTooLarge);
                    }
                    copy_file(&entry.source, &entry.target)?;
                }
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = Self::remove_path(target);
        }
        result
    }

    fn copy_metadata(&self, plan: &[PlanEntry]) {
        let mut state = self.state();
        for entry in plan {
            if let Some(dead) = state.dead.get(&entry.source_path).cloned() {
                state.dead.insert(entry.target_path.clone(), dead);
            }
        }
    }

    fn drop_metadata(&self, path: &DavPath) {
        let mut state = self.state();
        let dead_keys: Vec<DavPath> = state
            .dead
            .keys()
            .filter(|key| *key == path || path.is_ancestor_of(key))
            .cloned()
            .collect();
        for key in dead_keys {
            state.dead.remove(&key);
        }
        let lock_tokens: Vec<String> = state
            .locks
            .iter()
            .filter(|(_, lock)| lock.path == *path || path.is_ancestor_of(&lock.path))
            .map(|(token, _)| token.clone())
            .collect();
        for token in lock_tokens {
            state.locks.remove(&token);
        }
    }

    fn move_metadata(&self, from: &DavPath, to: &DavPath) {
        let mut state = self.state();
        let moved: Vec<(DavPath, BTreeMap<PropertyName, PropValue>)> = state
            .dead
            .iter()
            .filter(|(key, _)| *key == from || from.is_ancestor_of(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        for (key, _) in &moved {
            state.dead.remove(key);
        }
        for (key, value) in moved {
            if let Ok(target) = rebase(from, to, &key) {
                state.dead.insert(target, value);
            }
        }
        let lock_tokens: Vec<String> = state
            .locks
            .iter()
            .filter(|(_, lock)| lock.path == *from || from.is_ancestor_of(&lock.path))
            .map(|(token, _)| token.clone())
            .collect();
        for token in lock_tokens {
            state.locks.remove(&token);
        }
    }

    fn check_subtree_locks(&self, path: &DavPath, tokens: &LockTokens) -> Result<()> {
        let state = self.state();
        for (token, lock) in &state.locks {
            if (lock.path == *path || path.is_ancestor_of(&lock.path)) && !tokens.contains(token) {
                return Err(DavError::Locked);
            }
        }
        Ok(())
    }

    fn lock_discovery(&self, path: &DavPath) -> Result<LockDiscovery> {
        let state = self.state();
        let mut discovery = LockDiscovery::new();
        for (token, lock) in &state.locks {
            if lock_covers(lock, path) {
                discovery.add(lock.handle(token).to_active_lock()?);
            }
        }
        Ok(discovery)
    }
}

impl DavBackend for FsDav {
    fn stat(&self, path: &DavPath) -> Result<ResourceStat> {
        let real = self.resolve_read(path)?;
        let metadata = fs::metadata(&real).map_err(map_io)?;
        Ok(self.stat_at(path, &metadata))
    }

    fn exists(&self, path: &DavPath) -> bool {
        self.stat(path).is_ok()
    }

    fn list(&self, path: &DavPath, depth: Depth) -> Result<Vec<ResourceStat>> {
        let stat = self.stat(path)?;
        let mut stats = vec![stat.clone()];
        if matches!(depth, Depth::Zero) || !stat.is_collection {
            return Ok(stats);
        }
        let real = self.resolve_read(path)?;
        self.collect_children(path, &real, depth, &mut stats)?;
        stats.sort_by(|left, right| left.path.cmp(&right.path));
        if stats.len() > self.limits.max_resources {
            return Err(DavError::TooManyResources);
        }
        Ok(stats)
    }

    fn get(&self, path: &DavPath) -> Result<Vec<u8>> {
        let real = self.resolve_read(path)?;
        let metadata = fs::metadata(&real).map_err(map_io)?;
        if metadata.is_dir() {
            return Err(DavError::MethodNotAllowed);
        }
        if metadata.len() > self.limits.max_resource_bytes {
            return Err(DavError::ResourceTooLarge);
        }
        let mut file = File::open(&real).map_err(map_io)?;
        let mut body = Vec::new();
        Read::by_ref(&mut file)
            .take(self.limits.max_resource_bytes.saturating_add(1))
            .read_to_end(&mut body)
            .map_err(map_io)?;
        if body.len() as u64 > self.limits.max_resource_bytes {
            return Err(DavError::ResourceTooLarge);
        }
        Ok(body)
    }

    fn put(&mut self, path: &DavPath, body: &[u8], tokens: &LockTokens) -> Result<PutOutcome> {
        self.validate_path(path)?;
        self.check_lock(path, tokens)?;
        let length = body.len() as u64;
        if length > self.limits.max_resource_bytes {
            return Err(DavError::ResourceTooLarge);
        }
        let (parent, name) = self.resolve_parent(path)?;
        let lexical = parent.join(name);
        let (target, previous, exists) = match fs::symlink_metadata(&lexical) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = fs::canonicalize(&lexical).map_err(map_io)?;
                self.ensure_within(&target)?;
                let target_metadata = fs::metadata(&target).map_err(map_io)?;
                if target_metadata.is_dir() {
                    return Err(DavError::MethodNotAllowed);
                }
                (target, target_metadata.len(), true)
            }
            Ok(metadata) if metadata.is_dir() => return Err(DavError::MethodNotAllowed),
            Ok(metadata) => (lexical, metadata.len(), true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (lexical, 0, false),
            Err(error) => return Err(map_io(error)),
        };
        if !exists {
            let (count, _) = self.subtree_usage(&self.root)?;
            if count >= self.limits.max_resources {
                return Err(DavError::TooManyResources);
            }
        }
        let total = self
            .used_bytes()?
            .saturating_sub(previous)
            .saturating_add(length);
        if total > self.limits.max_total_bytes {
            return Err(DavError::StorageFull);
        }
        self.write_atomic(&target, body)?;
        Ok(PutOutcome {
            created: !exists,
            stat: self.stat(path)?,
        })
    }

    fn delete(&mut self, path: &DavPath, depth: Depth, tokens: &LockTokens) -> Result<()> {
        if path.is_root() {
            return Err(DavError::Forbidden);
        }
        let lexical = self.resolve_lexical(path)?;
        let metadata = fs::symlink_metadata(&lexical).map_err(map_io)?;
        let is_collection = metadata.is_dir();
        self.check_lock(path, tokens)?;
        self.check_subtree_locks(path, tokens)?;
        if is_collection && !depth.is_infinity() {
            let mut entries = fs::read_dir(&lexical).map_err(map_io)?;
            match entries.next() {
                None => {}
                Some(Ok(_)) => return Err(DavError::Conflict),
                Some(Err(error)) => return Err(map_io(error)),
            }
        }
        if is_collection {
            fs::remove_dir_all(&lexical).map_err(map_io)?;
        } else {
            fs::remove_file(&lexical).map_err(map_io)?;
        }
        self.drop_metadata(path);
        Ok(())
    }

    fn mkcol(&mut self, path: &DavPath, tokens: &LockTokens) -> Result<()> {
        if path.is_root() {
            return Err(DavError::MethodNotAllowed);
        }
        let (parent, name) = self.resolve_parent(path)?;
        let target = parent.join(name);
        match fs::symlink_metadata(&target) {
            Ok(_) => return Err(DavError::MethodNotAllowed),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(map_io(error)),
        }
        self.check_lock(path, tokens)?;
        let (count, _) = self.subtree_usage(&self.root)?;
        if count >= self.limits.max_resources {
            return Err(DavError::TooManyResources);
        }
        fs::create_dir(&target).map_err(map_io)?;
        Ok(())
    }

    fn live_properties(&self, path: &DavPath) -> Result<Vec<DavProperty>> {
        let stat = self.stat(path)?;
        let real = self.resolve_read(path)?;
        let metadata = fs::metadata(&real).map_err(map_io)?;
        let resourcetype = if stat.is_collection {
            PropValue::Xml(String::from("<D:collection/>"))
        } else {
            PropValue::Empty
        };
        let displayname = path.name().unwrap_or("/").to_string();
        let mut properties = vec![
            DavProperty::new(PropertyName::dav("resourcetype")?, resourcetype),
            DavProperty::text(PropertyName::dav("getetag")?, stat.etag),
            DavProperty::text(
                PropertyName::dav("getlastmodified")?,
                stat.last_modified.to_string(),
            ),
            DavProperty::text(
                PropertyName::dav("creationdate")?,
                created_seconds(&metadata).to_string(),
            ),
            DavProperty::text(PropertyName::dav("displayname")?, displayname),
            DavProperty::xml(PropertyName::dav("supportedlock")?, SUPPORTED_LOCK),
            DavProperty::lockdiscovery(&self.lock_discovery(path)?)?,
        ];
        if !stat.is_collection {
            properties.push(DavProperty::text(
                PropertyName::dav("getcontentlength")?,
                stat.content_length.to_string(),
            ));
        }
        Ok(properties)
    }

    fn get_dead_properties(&self, path: &DavPath) -> Result<Vec<DavProperty>> {
        self.stat(path)?;
        let state = self.state();
        Ok(state
            .dead
            .get(path)
            .map(|properties| {
                properties
                    .iter()
                    .map(|(name, value)| DavProperty::new(name.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default())
    }

    fn get_dead_property(&self, path: &DavPath, name: &PropertyName) -> Result<Option<PropValue>> {
        self.stat(path)?;
        let state = self.state();
        Ok(state
            .dead
            .get(path)
            .and_then(|properties| properties.get(name).cloned()))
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
        self.stat(path)?;
        let mut state = self.state();
        let properties = state.dead.entry(path.clone()).or_default();
        if !properties.contains_key(&name) && properties.len() >= self.limits.max_dead_properties {
            return Err(DavError::TooManyDeadProperties);
        }
        properties.insert(name, value);
        Ok(())
    }

    fn remove_dead_property(
        &mut self,
        path: &DavPath,
        name: &PropertyName,
        tokens: &LockTokens,
    ) -> Result<bool> {
        self.check_lock(path, tokens)?;
        self.stat(path)?;
        let mut state = self.state();
        Ok(state
            .dead
            .get_mut(path)
            .is_some_and(|properties| properties.remove(name).is_some()))
    }

    fn lock(&mut self, path: &DavPath, request: &LockRequest) -> Result<LockHandle> {
        self.validate_path(path)?;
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
        self.stat(path)?;
        let mut state = self.state();
        if state.locks.len() >= self.limits.max_locks {
            return Err(DavError::TooManyLocks);
        }
        for lock in state.locks.values() {
            let exclusive =
                lock.scope == LockScope::Exclusive || request.scope == LockScope::Exclusive;
            if exclusive && locks_overlap(lock, path, request.depth) {
                return Err(DavError::Locked);
            }
        }
        let token = next_token(&mut state);
        let now = now_seconds();
        let lock = StoredLock {
            path: path.clone(),
            scope: request.scope,
            depth: request.depth,
            owner: request.owner.clone(),
            timeout: request.timeout,
            created: now,
            refreshed: now,
        };
        state.locks.insert(token.clone(), lock.clone());
        Ok(lock.handle(&token))
    }

    fn unlock(&mut self, path: &DavPath, token: &str) -> Result<()> {
        if !valid_lock_token(token) {
            return Err(DavError::InvalidLockToken);
        }
        let mut state = self.state();
        let matches = state
            .locks
            .get(token)
            .is_some_and(|lock| lock.path == *path);
        if !matches {
            return Err(DavError::Conflict);
        }
        state.locks.remove(token);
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
        let mut state = self.state();
        match state.locks.get(token) {
            None => return Err(DavError::Conflict),
            Some(lock) if lock.path != *path => return Err(DavError::Conflict),
            Some(_) => {}
        }
        let now = now_seconds();
        let lock = state.locks.get_mut(token).ok_or(DavError::Conflict)?;
        if let Some(value) = timeout {
            lock.timeout = Some(value);
        }
        lock.refreshed = now.max(lock.refreshed.saturating_add(1));
        Ok(lock.handle(token))
    }

    fn locks(&self, path: &DavPath) -> Result<Vec<LockHandle>> {
        self.stat(path)?;
        let state = self.state();
        Ok(state
            .locks
            .iter()
            .filter(|(_, lock)| lock_covers(lock, path))
            .map(|(token, lock)| lock.handle(token))
            .collect())
    }

    fn check_lock(&self, path: &DavPath, tokens: &LockTokens) -> Result<()> {
        let state = self.state();
        for (token, lock) in &state.locks {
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
        if from.is_ancestor_of(to) || to.is_ancestor_of(from) {
            return Err(DavError::Forbidden);
        }
        self.validate_path(to)?;
        self.stat(from)?;
        self.check_lock(to, tokens)?;
        let source = self.resolve_read(from)?;
        let target = self.resolve_destination(to)?;
        let overwritten = fs::symlink_metadata(&target).is_ok();
        if overwritten && !overwrite {
            return Err(DavError::PreconditionFailed);
        }
        if overwritten {
            self.check_subtree_locks(to, tokens)?;
        }
        let mut plan = Vec::new();
        self.plan_entry(from, to, &source, &target, depth.is_infinity(), &mut plan)?;
        let (current_count, current_bytes) = self.subtree_usage(&self.root)?;
        let (dest_count, dest_bytes) = if overwritten {
            self.subtree_usage(&target)?
        } else {
            (0, 0)
        };
        let added_bytes: u64 = plan.iter().map(|entry| entry.bytes).sum();
        let resulting_count = current_count
            .saturating_sub(dest_count)
            .saturating_add(plan.len());
        if resulting_count > self.limits.max_resources {
            return Err(DavError::TooManyResources);
        }
        let resulting_bytes = current_bytes
            .saturating_sub(dest_bytes)
            .saturating_add(added_bytes);
        if resulting_bytes > self.limits.max_total_bytes {
            return Err(DavError::StorageFull);
        }
        let resources = plan.len();
        if overwritten {
            self.drop_metadata(to);
        }
        self.perform_copy(&plan, overwritten, &target)?;
        self.copy_metadata(&plan);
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
        self.validate_path(to)?;
        let is_collection = self.stat(from)?.is_collection;
        if is_collection && !depth.is_infinity() {
            return Err(DavError::InvalidDepth);
        }
        self.check_lock(from, tokens)?;
        self.check_subtree_locks(from, tokens)?;
        self.check_lock(to, tokens)?;
        let source = self.resolve_lexical(from)?;
        let target = self.resolve_destination(to)?;
        let overwritten = fs::symlink_metadata(&target).is_ok();
        if overwritten && !overwrite {
            return Err(DavError::PreconditionFailed);
        }
        if overwritten {
            self.check_subtree_locks(to, tokens)?;
        }
        let (resources, _) = self.subtree_usage(&source)?;
        if overwritten {
            Self::remove_path(&target)?;
            self.drop_metadata(to);
        }
        fs::rename(&source, &target).map_err(map_io)?;
        self.move_metadata(from, to);
        Ok(CopyOutcome {
            overwritten,
            resources,
        })
    }
}

fn map_io(error: io::Error) -> DavError {
    match error.kind() {
        io::ErrorKind::NotFound => DavError::NotFound,
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => DavError::Forbidden,
        io::ErrorKind::AlreadyExists | io::ErrorKind::IsADirectory => DavError::MethodNotAllowed,
        io::ErrorKind::NotADirectory | io::ErrorKind::DirectoryNotEmpty => DavError::Conflict,
        io::ErrorKind::StorageFull => DavError::StorageFull,
        io::ErrorKind::FileTooLarge => DavError::ResourceTooLarge,
        kind => DavError::Io(kind),
    }
}

fn etag_for(metadata: &fs::Metadata) -> String {
    format!(
        "\"{:x}-{}-{:016x}\"",
        inode_of(metadata),
        metadata.len(),
        modified_nanos(metadata)
    )
}

#[cfg(unix)]
fn inode_of(metadata: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.ino()
}

#[cfg(not(unix))]
fn inode_of(_metadata: &fs::Metadata) -> u64 {
    0
}

fn modified_nanos(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

fn modified_seconds(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn created_seconds(metadata: &fs::Metadata) -> u64 {
    metadata
        .created()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or_else(|| modified_seconds(metadata))
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn create_temp(parent: &Path, name: &OsStr) -> Result<(PathBuf, File)> {
    for _ in 0..128 {
        let sequence = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut temp_name = OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".dav-tmp-{}-{sequence}", std::process::id()));
        let candidate = parent.join(temp_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(map_io(error)),
        }
    }
    Err(DavError::Io(io::ErrorKind::AlreadyExists))
}

fn copy_file(source: &Path, target: &Path) -> Result<()> {
    let mut input = File::open(source).map_err(map_io)?;
    let parent = target.parent().ok_or(DavError::Forbidden)?;
    let name = target.file_name().ok_or(DavError::Forbidden)?;
    let (temp, mut output) = create_temp(parent, name)?;
    if let Err(error) = io::copy(&mut input, &mut output) {
        drop(output);
        let _ = fs::remove_file(&temp);
        return Err(map_io(error));
    }
    if let Err(error) = output.sync_all() {
        drop(output);
        let _ = fs::remove_file(&temp);
        return Err(map_io(error));
    }
    drop(output);
    drop(input);
    if let Err(error) = fs::rename(&temp, target) {
        let _ = fs::remove_file(&temp);
        return Err(map_io(error));
    }
    Ok(())
}

fn next_token(state: &mut MetaState) -> String {
    state.token_seq = state.token_seq.wrapping_add(1);
    let mut seed = state.token_seq.wrapping_mul(GOLDEN_GAMMA);
    let a = splitmix64(&mut seed) as u32;
    let b = (splitmix64(&mut seed) >> 16) as u16;
    let c = ((splitmix64(&mut seed) >> 16) as u16 & 0x0fff) | 0x4000;
    let d = ((splitmix64(&mut seed) >> 16) as u16 & 0x3fff) | 0x8000;
    let e = splitmix64(&mut seed) & 0x0000_ffff_ffff_ffff;
    format!("opaquelocktoken:{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}")
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(GOLDEN_GAMMA);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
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
