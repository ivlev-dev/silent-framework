use std::any::type_name;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::repository::Repository;
use crate::{Entity, OrmError, Query};

pub trait CacheClock: Send + Sync {
    fn now(&self) -> Instant;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemCacheClock;

impl CacheClock for SystemCacheClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Debug)]
pub struct ManualCacheClock {
    now: Mutex<Instant>,
}

impl ManualCacheClock {
    pub fn new() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
        }
    }

    pub fn advance(&self, delta: Duration) {
        let mut guard = lock(&self.now);
        *guard = guard.checked_add(delta).unwrap_or(*guard);
    }

    pub fn set(&self, instant: Instant) {
        let mut guard = lock(&self.now);
        *guard = instant;
    }
}

impl Default for ManualCacheClock {
    fn default() -> Self {
        Self::new()
    }
}

impl CacheClock for ManualCacheClock {
    fn now(&self) -> Instant {
        *lock(&self.now)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheConfig {
    pub capacity: usize,
    pub ttl: Duration,
    pub cache_list: bool,
    pub cache_list_page: bool,
    pub cache_negative: bool,
}

impl CacheConfig {
    pub const fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            capacity,
            ttl,
            cache_list: false,
            cache_list_page: false,
            cache_negative: false,
        }
    }

    pub const fn disabled() -> Self {
        Self {
            capacity: 0,
            ttl: Duration::ZERO,
            cache_list: false,
            cache_list_page: false,
            cache_negative: false,
        }
    }

    pub const fn with_capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity;
        self
    }

    pub const fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    pub const fn with_list(mut self, enabled: bool) -> Self {
        self.cache_list = enabled;
        self
    }

    pub const fn with_list_page(mut self, enabled: bool) -> Self {
        self.cache_list_page = enabled;
        self
    }

    pub const fn with_negative(mut self, enabled: bool) -> Self {
        self.cache_negative = enabled;
        self
    }

    pub const fn enabled(&self) -> bool {
        self.capacity > 0
    }
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self::new(1024, Duration::from_secs(60))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub invalidations: u64,
    pub entries: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ReadOperation {
    Find,
    Exists,
    Count,
    List,
    ListPage,
    FindBy,
}

impl ReadOperation {
    pub const ALL: [Self; 6] = [
        Self::Find,
        Self::Exists,
        Self::Count,
        Self::List,
        Self::ListPage,
        Self::FindBy,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Find => "find",
            Self::Exists => "exists",
            Self::Count => "count",
            Self::List => "list",
            Self::ListPage => "list_page",
            Self::FindBy => "find_by",
        }
    }
}

impl fmt::Display for ReadOperation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositorySpec {
    name: String,
    entity: String,
    table: String,
    primary_key: String,
    cache: Option<CacheConfig>,
}

impl RepositorySpec {
    pub fn new(name: &str, table: &str, primary_key: &str) -> Self {
        Self {
            name: name.to_owned(),
            entity: String::new(),
            table: table.to_owned(),
            primary_key: primary_key.to_owned(),
            cache: None,
        }
    }

    pub fn for_entity<E>(name: &str, table: &str, primary_key: &str) -> Self {
        Self {
            name: name.to_owned(),
            entity: type_name::<E>().to_owned(),
            table: table.to_owned(),
            primary_key: primary_key.to_owned(),
            cache: None,
        }
    }

    pub fn with_entity(mut self, entity: &str) -> Self {
        self.entity = entity.to_owned();
        self
    }

    pub fn with_cache(mut self, config: &CacheConfig) -> Self {
        self.cache = Some(*config);
        self
    }

    pub fn without_cache(mut self) -> Self {
        self.cache = None;
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn entity(&self) -> &str {
        &self.entity
    }

    pub fn table(&self) -> &str {
        &self.table
    }

    pub fn primary_key(&self) -> &str {
        &self.primary_key
    }

    pub fn cache(&self) -> Option<&CacheConfig> {
        self.cache.as_ref()
    }

    pub fn is_cacheable(&self) -> bool {
        match self.cache {
            Some(ref config) => config.enabled(),
            None => false,
        }
    }

    pub fn caches(&self, operation: ReadOperation) -> bool {
        match operation {
            ReadOperation::FindBy => false,
            _ => match self.cache {
                Some(ref config) if config.enabled() => match operation {
                    ReadOperation::List => config.cache_list,
                    ReadOperation::ListPage => config.cache_list_page,
                    _ => true,
                },
                _ => false,
            },
        }
    }

    pub fn cached_reads(&self) -> Vec<ReadOperation> {
        ReadOperation::ALL
            .into_iter()
            .filter(|operation| self.caches(*operation))
            .collect()
    }

    pub fn namespace(&self, operation: ReadOperation) -> String {
        format!("{}:{}", self.name, operation.label())
    }
}

impl fmt::Display for RepositorySpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "RepositorySpec {{ name: {}, entity: {}, table: {}, primary_key: {}, cache: ",
            self.name, self.entity, self.table, self.primary_key
        )?;
        match self.cache {
            Some(ref config) if config.enabled() => write!(
                formatter,
                "capacity={}, ttl={:?}, list={}, list_page={}, negative={}",
                config.capacity,
                config.ttl,
                config.cache_list,
                config.cache_list_page,
                config.cache_negative
            ),
            _ => formatter.write_str("disabled"),
        }?;
        formatter.write_str(" }")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CacheKey<Id> {
    Find(Id),
    Exists(Id),
    Count,
    List,
    Page(usize, Option<usize>),
}

impl<Id: Eq> CacheKey<Id> {
    fn invalidated_by_write(&self, id: &Id) -> bool {
        match self {
            Self::Find(key) | Self::Exists(key) => key == id,
            Self::Count | Self::List | Self::Page(..) => true,
        }
    }

    fn invalidated_by_lookup(&self, id: &Id) -> bool {
        match self {
            Self::Find(key) | Self::Exists(key) => key == id,
            Self::Count | Self::List | Self::Page(..) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CacheValue<E> {
    Entity(Option<E>),
    Flag(bool),
    Count(usize),
    Entities(Vec<E>),
}

#[derive(Debug, Clone)]
struct CacheEntry<E> {
    value: CacheValue<E>,
    sequence: u64,
    expires: Option<Instant>,
}

impl<E> CacheEntry<E> {
    fn is_expired(&self, now: Instant) -> bool {
        match self.expires {
            Some(deadline) => deadline <= now,
            None => false,
        }
    }
}

struct CacheInner<E: Entity> {
    entries: HashMap<CacheKey<E::Id>, CacheEntry<E>>,
    sequence: u64,
}

impl<E: Entity> CacheInner<E> {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            sequence: 0,
        }
    }

    fn remove_expired(&mut self, now: Instant) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, entry| !entry.is_expired(now));
        before - self.entries.len()
    }

    fn evict_oldest(&mut self) -> bool {
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.sequence)
            .map(|(key, _)| key.clone());
        match oldest {
            Some(key) => self.entries.remove(&key).is_some(),
            None => false,
        }
    }
}

#[derive(Debug, Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
    invalidations: AtomicU64,
}

impl Counters {
    fn hit(&self) {
        self.hits.fetch_add(1, Ordering::Relaxed);
    }

    fn miss(&self) {
        self.misses.fetch_add(1, Ordering::Relaxed);
    }

    fn evicted(&self, amount: usize) {
        self.evictions.fetch_add(amount as u64, Ordering::Relaxed);
    }

    fn invalidated(&self, amount: usize) {
        self.invalidations
            .fetch_add(amount as u64, Ordering::Relaxed);
    }

    fn reset(&self) {
        self.hits.store(0, Ordering::Relaxed);
        self.misses.store(0, Ordering::Relaxed);
        self.evictions.store(0, Ordering::Relaxed);
        self.invalidations.store(0, Ordering::Relaxed);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn decode_entity<E: Clone>(value: &CacheValue<E>) -> Option<Option<E>> {
    match value {
        CacheValue::Entity(entity) => Some(entity.clone()),
        _ => None,
    }
}

fn decode_flag<E>(value: &CacheValue<E>) -> Option<bool> {
    match value {
        CacheValue::Flag(flag) => Some(*flag),
        _ => None,
    }
}

fn decode_count<E>(value: &CacheValue<E>) -> Option<usize> {
    match value {
        CacheValue::Count(count) => Some(*count),
        _ => None,
    }
}

fn decode_entities<E: Clone>(value: &CacheValue<E>) -> Option<Vec<E>> {
    match value {
        CacheValue::Entities(entities) => Some(entities.clone()),
        _ => None,
    }
}

#[derive(Clone)]
pub struct CachedRepository<E: Entity + Clone, R: Repository<E>> {
    inner: R,
    config: CacheConfig,
    clock: Arc<dyn CacheClock>,
    counters: Arc<Counters>,
    generation: Arc<AtomicU64>,
    entries: Arc<Mutex<CacheInner<E>>>,
}

impl<E: Entity + Clone, R: Repository<E>> CachedRepository<E, R> {
    pub fn new(inner: R, config: CacheConfig) -> Self {
        Self::with_clock(inner, config, Arc::new(SystemCacheClock))
    }

    pub fn with_clock(inner: R, config: CacheConfig, clock: Arc<dyn CacheClock>) -> Self {
        Self {
            inner,
            config,
            clock,
            counters: Arc::new(Counters::default()),
            generation: Arc::new(AtomicU64::new(0)),
            entries: Arc::new(Mutex::new(CacheInner::new())),
        }
    }

    pub fn inner(&self) -> &R {
        &self.inner
    }

    pub fn config(&self) -> &CacheConfig {
        &self.config
    }

    pub fn clock(&self) -> &dyn CacheClock {
        self.clock.as_ref()
    }

    pub fn describe(&self, name: &str, table: &str, primary_key: &str) -> RepositorySpec {
        RepositorySpec::for_entity::<E>(name, table, primary_key).with_cache(&self.config)
    }

    pub fn stats(&self) -> CacheStats {
        let entries = lock(&self.entries).entries.len();
        CacheStats {
            hits: self.counters.hits.load(Ordering::Relaxed),
            misses: self.counters.misses.load(Ordering::Relaxed),
            evictions: self.counters.evictions.load(Ordering::Relaxed),
            invalidations: self.counters.invalidations.load(Ordering::Relaxed),
            entries,
        }
    }

    pub fn reset_stats(&self) {
        self.counters.reset();
    }

    pub fn invalidate(&self, id: &E::Id) {
        self.bump_generation();
        let removed = {
            let mut state = lock(&self.entries);
            let before = state.entries.len();
            state
                .entries
                .retain(|key, _| !key.invalidated_by_lookup(id));
            before - state.entries.len()
        };
        self.counters.invalidated(removed);
    }

    pub fn invalidate_all(&self) {
        self.bump_generation();
        let removed = {
            let mut state = lock(&self.entries);
            let before = state.entries.len();
            state.entries.clear();
            before
        };
        self.counters.invalidated(removed);
    }

    fn caching_enabled(&self) -> bool {
        self.config.enabled()
    }

    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn generation_value(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn deadline(&self) -> Option<Instant> {
        if self.config.ttl.is_zero() {
            return None;
        }
        self.clock.now().checked_add(self.config.ttl)
    }

    fn lookup<V>(
        &self,
        key: &CacheKey<E::Id>,
        decode: fn(&CacheValue<E>) -> Option<V>,
    ) -> Option<V> {
        let now = self.clock.now();
        let mut state = lock(&self.entries);
        if state
            .entries
            .get(key)
            .is_some_and(|entry| entry.is_expired(now))
        {
            state.entries.remove(key);
            drop(state);
            self.counters.evicted(1);
            return None;
        }
        let decoded = state
            .entries
            .get(key)
            .and_then(|entry| decode(&entry.value));
        let value = decoded?;
        state.sequence += 1;
        let sequence = state.sequence;
        if let Some(entry) = state.entries.get_mut(key) {
            entry.sequence = sequence;
        }
        drop(state);
        self.counters.hit();
        Some(value)
    }

    fn store(&self, key: CacheKey<E::Id>, value: CacheValue<E>, generation: u64) {
        if !self.caching_enabled() || self.generation_value() != generation {
            return;
        }
        let now = self.clock.now();
        let expires = self.deadline();
        let mut state = lock(&self.entries);
        state.sequence += 1;
        let sequence = state.sequence;
        if state.entries.contains_key(&key) {
            if let Some(entry) = state.entries.get_mut(&key) {
                entry.value = value;
                entry.sequence = sequence;
                entry.expires = expires;
            }
            return;
        }
        let expired = state.remove_expired(now);
        self.counters.evicted(expired);
        let mut evicted = 0usize;
        while state.entries.len() >= self.config.capacity && state.evict_oldest() {
            evicted += 1;
        }
        self.counters.evicted(evicted);
        state.entries.insert(
            key,
            CacheEntry {
                value,
                sequence,
                expires,
            },
        );
    }

    fn invalidate_write(&self, id: &E::Id) {
        self.bump_generation();
        let removed = {
            let mut state = lock(&self.entries);
            let before = state.entries.len();
            state.entries.retain(|key, _| !key.invalidated_by_write(id));
            before - state.entries.len()
        };
        self.counters.invalidated(removed);
    }
}

impl<E: Entity + Clone, R: Repository<E> + Default> Default for CachedRepository<E, R> {
    fn default() -> Self {
        Self::new(R::default(), CacheConfig::default())
    }
}

impl<E: Entity + Clone, R: Repository<E>> fmt::Debug for CachedRepository<E, R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CachedRepository")
            .field("config", &self.config)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl<E, R> Repository<E> for CachedRepository<E, R>
where
    E: Entity + Clone,
    R: Repository<E>,
{
    async fn insert(&self, entity: E) -> Result<E, OrmError> {
        let stored = self.inner.insert(entity).await?;
        self.invalidate_write(stored.id());
        Ok(stored)
    }

    async fn find(&self, id: &E::Id) -> Result<Option<E>, OrmError> {
        if !self.caching_enabled() {
            return self.inner.find(id).await;
        }
        let key = CacheKey::Find(id.clone());
        if let Some(cached) = self.lookup(&key, decode_entity) {
            return Ok(cached);
        }
        self.counters.miss();
        let generation = self.generation_value();
        let found = self.inner.find(id).await?;
        match found.clone() {
            Some(entity) => self.store(key, CacheValue::Entity(Some(entity)), generation),
            None if self.config.cache_negative => {
                self.store(key, CacheValue::Entity(None), generation)
            }
            None => {}
        }
        Ok(found)
    }

    async fn update(&self, entity: E) -> Result<E, OrmError> {
        let stored = self.inner.update(entity).await?;
        self.invalidate_write(stored.id());
        Ok(stored)
    }

    async fn delete(&self, id: &E::Id) -> Result<bool, OrmError> {
        let removed = self.inner.delete(id).await?;
        if removed {
            self.invalidate_write(id);
        }
        Ok(removed)
    }

    async fn list(&self) -> Result<Vec<E>, OrmError> {
        if !self.caching_enabled() || !self.config.cache_list {
            return self.inner.list().await;
        }
        let key = CacheKey::List;
        if let Some(cached) = self.lookup(&key, decode_entities) {
            return Ok(cached);
        }
        self.counters.miss();
        let generation = self.generation_value();
        let entities = self.inner.list().await?;
        self.store(key, CacheValue::Entities(entities.clone()), generation);
        Ok(entities)
    }

    async fn list_page(&self, query: Query) -> Result<Vec<E>, OrmError> {
        if !self.caching_enabled() || !self.config.cache_list_page {
            return self.inner.list_page(query).await;
        }
        let key = CacheKey::Page(query.offset, query.limit);
        if let Some(cached) = self.lookup(&key, decode_entities) {
            return Ok(cached);
        }
        self.counters.miss();
        let generation = self.generation_value();
        let entities = self.inner.list_page(query).await?;
        self.store(key, CacheValue::Entities(entities.clone()), generation);
        Ok(entities)
    }

    async fn find_by<F>(&self, query: Query, predicate: F) -> Result<Vec<E>, OrmError>
    where
        F: Fn(&E) -> bool + Send + Sync,
    {
        self.inner.find_by(query, predicate).await
    }

    async fn exists(&self, id: &E::Id) -> Result<bool, OrmError> {
        if !self.caching_enabled() {
            return self.inner.exists(id).await;
        }
        let key = CacheKey::Exists(id.clone());
        if let Some(cached) = self.lookup(&key, decode_flag) {
            return Ok(cached);
        }
        self.counters.miss();
        let generation = self.generation_value();
        let flag = self.inner.exists(id).await?;
        if flag || self.config.cache_negative {
            self.store(key, CacheValue::Flag(flag), generation);
        }
        Ok(flag)
    }

    async fn count(&self) -> Result<usize, OrmError> {
        if !self.caching_enabled() {
            return self.inner.count().await;
        }
        let key = CacheKey::Count;
        if let Some(cached) = self.lookup(&key, decode_count) {
            return Ok(cached);
        }
        self.counters.miss();
        let generation = self.generation_value();
        let total = self.inner.count().await?;
        self.store(key, CacheValue::Count(total), generation);
        Ok(total)
    }
}
