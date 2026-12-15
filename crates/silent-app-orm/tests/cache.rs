use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use silent_app_orm::cache::{
    CacheClock, CacheConfig, CacheStats, CachedRepository, ManualCacheClock, ReadOperation,
    RepositorySpec, SystemCacheClock,
};
use silent_app_orm::{Entity, MemoryRepository, OrmError, Query, Repository};

#[derive(Debug, Clone, PartialEq, Eq)]
struct User {
    id: u64,
    name: String,
    active: bool,
}

impl User {
    fn new(id: u64, name: &str, active: bool) -> Self {
        Self {
            id,
            name: name.to_owned(),
            active,
        }
    }
}

impl Entity for User {
    type Id = u64;

    fn id(&self) -> &Self::Id {
        &self.id
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::yield_now(),
        }
    }
}

#[derive(Default)]
struct CallLog {
    find: AtomicUsize,
    exists: AtomicUsize,
    count: AtomicUsize,
    list: AtomicUsize,
    list_page: AtomicUsize,
    find_by: AtomicUsize,
    insert: AtomicUsize,
    update: AtomicUsize,
    delete: AtomicUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Counts {
    find: usize,
    exists: usize,
    count: usize,
    list: usize,
    list_page: usize,
    find_by: usize,
    insert: usize,
    update: usize,
    delete: usize,
}

#[derive(Default)]
struct YieldOnce {
    polls: u32,
}

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<()> {
        self.polls += 1;
        if self.polls >= 2 {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

#[derive(Clone, Default)]
struct RecordingRepository {
    storage: MemoryRepository<User>,
    log: Arc<CallLog>,
    pause_find: Arc<AtomicBool>,
}

impl RecordingRepository {
    fn new() -> Self {
        Self::default()
    }

    fn seed(&self, user: User) {
        assert!(block_on(self.storage.insert(user)).is_ok());
    }

    fn calls(&self) -> Counts {
        Counts {
            find: self.log.find.load(Ordering::Relaxed),
            exists: self.log.exists.load(Ordering::Relaxed),
            count: self.log.count.load(Ordering::Relaxed),
            list: self.log.list.load(Ordering::Relaxed),
            list_page: self.log.list_page.load(Ordering::Relaxed),
            find_by: self.log.find_by.load(Ordering::Relaxed),
            insert: self.log.insert.load(Ordering::Relaxed),
            update: self.log.update.load(Ordering::Relaxed),
            delete: self.log.delete.load(Ordering::Relaxed),
        }
    }

    fn pause_next_find(&self) {
        self.pause_find.store(true, Ordering::Relaxed);
    }
}

impl Repository<User> for RecordingRepository {
    async fn insert(&self, entity: User) -> Result<User, OrmError> {
        self.log.insert.fetch_add(1, Ordering::Relaxed);
        self.storage.insert(entity).await
    }

    async fn find(&self, id: &u64) -> Result<Option<User>, OrmError> {
        self.log.find.fetch_add(1, Ordering::Relaxed);
        if self.pause_find.swap(false, Ordering::Relaxed) {
            YieldOnce::default().await;
        }
        self.storage.find(id).await
    }

    async fn update(&self, entity: User) -> Result<User, OrmError> {
        self.log.update.fetch_add(1, Ordering::Relaxed);
        self.storage.update(entity).await
    }

    async fn delete(&self, id: &u64) -> Result<bool, OrmError> {
        self.log.delete.fetch_add(1, Ordering::Relaxed);
        self.storage.delete(id).await
    }

    async fn list(&self) -> Result<Vec<User>, OrmError> {
        self.log.list.fetch_add(1, Ordering::Relaxed);
        self.storage.list().await
    }

    async fn list_page(&self, query: Query) -> Result<Vec<User>, OrmError> {
        self.log.list_page.fetch_add(1, Ordering::Relaxed);
        self.storage.list_page(query).await
    }

    async fn find_by<F>(&self, query: Query, predicate: F) -> Result<Vec<User>, OrmError>
    where
        F: Fn(&User) -> bool + Send + Sync,
    {
        self.log.find_by.fetch_add(1, Ordering::Relaxed);
        self.storage.find_by(query, predicate).await
    }

    async fn exists(&self, id: &u64) -> Result<bool, OrmError> {
        self.log.exists.fetch_add(1, Ordering::Relaxed);
        self.storage.exists(id).await
    }

    async fn count(&self) -> Result<usize, OrmError> {
        self.log.count.fetch_add(1, Ordering::Relaxed);
        self.storage.count().await
    }
}

fn cached_over(
    inner: &RecordingRepository,
    config: CacheConfig,
) -> CachedRepository<User, RecordingRepository> {
    CachedRepository::new(inner.clone(), config)
}

#[test]
fn find_hit_and_miss_are_reported() {
    let inner = RecordingRepository::new();
    inner.seed(User::new(1, "alice", true));
    let cached = cached_over(&inner, CacheConfig::new(8, Duration::ZERO));

    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(
        cached.stats(),
        CacheStats {
            hits: 0,
            misses: 1,
            evictions: 0,
            invalidations: 0,
            entries: 1
        }
    );
    assert_eq!(
        inner.calls(),
        Counts {
            find: 1,
            ..Default::default()
        }
    );

    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    let warmed = cached.stats();
    assert_eq!((warmed.hits, warmed.misses, warmed.entries), (2, 1, 1));
    assert_eq!(inner.calls().find, 1);

    assert_eq!(
        block_on(cached.inner().find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(inner.calls().find, 2);
}

#[test]
fn ttl_expires_through_injected_clock() {
    let inner = RecordingRepository::new();
    inner.seed(User::new(1, "alice", true));
    let clock = Arc::new(ManualCacheClock::new());
    let cached = CachedRepository::with_clock(
        inner.clone(),
        CacheConfig::new(8, Duration::from_millis(50)),
        Arc::clone(&clock) as Arc<dyn CacheClock>,
    );

    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(inner.calls().find, 1);
    assert_eq!(cached.stats().hits, 1);

    clock.advance(Duration::from_millis(49));
    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(inner.calls().find, 1);

    clock.advance(Duration::from_millis(1));
    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    let expired = cached.stats();
    assert_eq!(inner.calls().find, 2);
    assert_eq!((expired.misses, expired.evictions), (2, 1));
    assert_eq!(expired.entries, 1);
}

#[test]
fn zero_ttl_never_expires() {
    let inner = RecordingRepository::new();
    inner.seed(User::new(2, "bob", false));
    let clock = Arc::new(ManualCacheClock::new());
    let cached = CachedRepository::with_clock(
        inner.clone(),
        CacheConfig::new(4, Duration::ZERO),
        Arc::clone(&clock) as Arc<dyn CacheClock>,
    );

    assert_eq!(
        block_on(cached.find(&2)),
        Ok(Some(User::new(2, "bob", false)))
    );
    clock.advance(Duration::from_secs(3_600));
    assert_eq!(
        block_on(cached.find(&2)),
        Ok(Some(User::new(2, "bob", false)))
    );
    assert_eq!(inner.calls().find, 1);
    assert_eq!(cached.stats().evictions, 0);
}

#[test]
fn capacity_evicts_least_recently_used() {
    let inner = RecordingRepository::new();
    for id in 1..=3 {
        inner.seed(User::new(id, "user", true));
    }
    let cached = cached_over(&inner, CacheConfig::new(2, Duration::ZERO));

    assert!(block_on(cached.find(&1)).is_ok());
    assert!(block_on(cached.find(&2)).is_ok());
    assert!(block_on(cached.find(&1)).is_ok());
    assert_eq!(cached.stats().entries, 2);
    assert_eq!(inner.calls().find, 2);

    assert!(block_on(cached.find(&3)).is_ok());
    let after_eviction = cached.stats();
    assert_eq!((after_eviction.entries, after_eviction.evictions), (2, 1));
    assert_eq!(inner.calls().find, 3);

    assert!(block_on(cached.find(&1)).is_ok());
    assert_eq!(inner.calls().find, 3);

    assert!(block_on(cached.find(&2)).is_ok());
    assert_eq!(inner.calls().find, 4);
    assert_eq!(cached.stats().evictions, 2);

    assert!(block_on(cached.find(&3)).is_ok());
    assert_eq!(inner.calls().find, 5);

    assert!(block_on(cached.find(&2)).is_ok());
    let stats = cached.stats();
    assert_eq!(inner.calls().find, 5);
    assert_eq!(
        (stats.entries, stats.evictions, stats.hits, stats.misses),
        (2, 3, 3, 5)
    );
}

#[test]
fn mutations_invalidate_affected_read_keys() {
    let inner = RecordingRepository::new();
    inner.seed(User::new(1, "alice", true));
    inner.seed(User::new(2, "bob", true));
    let config = CacheConfig::new(16, Duration::ZERO)
        .with_list(true)
        .with_list_page(true);
    let cached = cached_over(&inner, config);

    assert!(block_on(cached.find(&1)).is_ok());
    assert!(block_on(cached.exists(&1)).is_ok());
    assert!(block_on(cached.count()).is_ok());
    assert!(block_on(cached.list()).is_ok());
    assert!(block_on(cached.list_page(Query::page(0, 1))).is_ok());
    assert_eq!(
        cached.stats(),
        CacheStats {
            hits: 0,
            misses: 5,
            evictions: 0,
            invalidations: 0,
            entries: 5
        }
    );

    assert!(block_on(cached.insert(User::new(3, "carol", true))).is_ok());
    let after_insert = cached.stats();
    assert_eq!((after_insert.entries, after_insert.invalidations), (2, 3));
    assert_eq!(inner.calls().insert, 1);
    assert!(block_on(cached.find(&1)).is_ok());
    assert!(block_on(cached.exists(&1)).is_ok());
    assert_eq!(inner.calls().find, 1);
    assert_eq!(inner.calls().exists, 1);

    assert_eq!(block_on(cached.count()), Ok(3));
    let ids: Vec<u64> = block_on(cached.list())
        .unwrap_or_default()
        .into_iter()
        .map(|user| user.id)
        .collect();
    assert_eq!(ids, vec![1, 2, 3]);
    assert_eq!(cached.stats().entries, 4);
    assert_eq!(inner.calls().count, 2);
    assert_eq!(inner.calls().list, 2);

    assert!(block_on(cached.update(User::new(1, "alice", false))).is_ok());
    let after_update = cached.stats();
    assert_eq!((after_update.entries, after_update.invalidations), (0, 7));
    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", false)))
    );
    assert_eq!(inner.calls().find, 2);

    assert!(block_on(cached.delete(&2)).is_ok());
    assert_eq!(
        (cached.stats().entries, cached.stats().invalidations),
        (1, 7)
    );
    assert_eq!(block_on(cached.count()), Ok(2));
    let ids: Vec<u64> = block_on(cached.list())
        .unwrap_or_default()
        .into_iter()
        .map(|user| user.id)
        .collect();
    assert_eq!(ids, vec![1, 3]);
    assert_eq!(cached.stats().entries, 3);

    assert_eq!(block_on(cached.delete(&404)), Ok(false));
    assert_eq!(
        (cached.stats().entries, cached.stats().invalidations),
        (3, 7)
    );
}

#[test]
fn failed_mutations_leave_cache_untouched() {
    let inner = RecordingRepository::new();
    inner.seed(User::new(1, "alice", true));
    let cached = cached_over(&inner, CacheConfig::new(8, Duration::ZERO));

    assert!(block_on(cached.find(&1)).is_ok());
    assert!(block_on(cached.count()).is_ok());
    assert_eq!(cached.stats().entries, 2);

    assert_eq!(
        block_on(cached.insert(User::new(1, "duplicate", false))),
        Err(OrmError::Conflict)
    );
    assert_eq!(
        block_on(cached.update(User::new(99, "ghost", true))),
        Err(OrmError::NotFound)
    );
    assert_eq!(block_on(cached.delete(&98)), Ok(false));

    let after_errors = cached.stats();
    assert_eq!(after_errors.entries, 2);
    assert_eq!(after_errors.invalidations, 0);
    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(inner.calls().find, 1);
    assert_eq!(block_on(cached.count()), Ok(1));
    assert_eq!(inner.calls().count, 1);
}

#[test]
fn negative_lookups_respect_configuration() {
    let inner = RecordingRepository::new();
    let cached = cached_over(&inner, CacheConfig::new(8, Duration::ZERO));

    assert_eq!(block_on(cached.find(&7)), Ok(None));
    assert_eq!(block_on(cached.find(&7)), Ok(None));
    assert_eq!(block_on(cached.exists(&7)), Ok(false));
    assert_eq!(block_on(cached.exists(&7)), Ok(false));
    assert_eq!(
        inner.calls(),
        Counts {
            find: 2,
            exists: 2,
            ..Default::default()
        }
    );
    assert_eq!(cached.stats().entries, 0);
    assert_eq!(cached.stats().misses, 4);

    let inner_negative = RecordingRepository::new();
    let cached_negative = cached_over(
        &inner_negative,
        CacheConfig::new(8, Duration::ZERO).with_negative(true),
    );
    assert_eq!(block_on(cached_negative.find(&7)), Ok(None));
    assert_eq!(block_on(cached_negative.exists(&7)), Ok(false));
    assert_eq!(block_on(cached_negative.find(&7)), Ok(None));
    assert_eq!(block_on(cached_negative.exists(&7)), Ok(false));
    assert_eq!(
        inner_negative.calls(),
        Counts {
            find: 1,
            exists: 1,
            ..Default::default()
        }
    );
    assert_eq!(
        cached_negative.stats(),
        CacheStats {
            hits: 2,
            misses: 2,
            evictions: 0,
            invalidations: 0,
            entries: 2
        }
    );

    assert!(block_on(cached_negative.insert(User::new(7, "grace", true))).is_ok());
    assert_eq!(cached_negative.stats().entries, 0);
    assert_eq!(
        block_on(cached_negative.find(&7)),
        Ok(Some(User::new(7, "grace", true)))
    );
    assert_eq!(inner_negative.calls().find, 2);
}

#[test]
fn list_caching_is_opt_in_and_keyed_by_query() {
    let inner = RecordingRepository::new();
    for id in 0..5 {
        inner.seed(User::new(id, "user", id % 2 == 0));
    }
    let plain = cached_over(&inner, CacheConfig::new(16, Duration::ZERO));

    assert!(block_on(plain.list()).is_ok());
    assert!(block_on(plain.list()).is_ok());
    assert!(block_on(plain.list_page(Query::page(0, 2))).is_ok());
    assert!(block_on(plain.list_page(Query::page(0, 2))).is_ok());
    assert_eq!(
        inner.calls(),
        Counts {
            list: 2,
            list_page: 2,
            ..Default::default()
        }
    );
    assert_eq!(
        plain.stats(),
        CacheStats {
            hits: 0,
            misses: 0,
            evictions: 0,
            invalidations: 0,
            entries: 0
        }
    );

    let config = CacheConfig::new(16, Duration::ZERO)
        .with_list(true)
        .with_list_page(true);
    let cached = cached_over(&inner, config);
    let first = block_on(cached.list()).unwrap_or_default();
    let second = block_on(cached.list()).unwrap_or_default();
    assert_eq!(first.len(), 5);
    assert_eq!(first, second);
    assert_eq!(inner.calls().list, 3);

    let page = block_on(cached.list_page(Query::page(0, 2))).unwrap_or_default();
    let again = block_on(cached.list_page(Query::page(0, 2))).unwrap_or_default();
    let ids: Vec<u64> = page.iter().map(|user| user.id).collect();
    assert_eq!(ids, vec![0, 1]);
    assert_eq!(page, again);
    assert_eq!(inner.calls().list_page, 3);

    let other = block_on(cached.list_page(Query::page(2, 2))).unwrap_or_default();
    let ids: Vec<u64> = other.iter().map(|user| user.id).collect();
    assert_eq!(ids, vec![2, 3]);
    assert_eq!(inner.calls().list_page, 4);
    assert_eq!(cached.stats().entries, 3);
    assert_eq!(cached.stats().hits, 2);

    assert!(block_on(cached.delete(&0)).is_ok());
    assert_eq!(cached.stats().entries, 0);
    let after = block_on(cached.list()).unwrap_or_default();
    assert_eq!(after.len(), 4);
    assert_eq!(inner.calls().list, 4);
}

#[test]
fn find_by_always_delegates_to_inner() {
    let inner = RecordingRepository::new();
    for id in 0..4 {
        inner.seed(User::new(id, "user", id % 2 == 0));
    }
    let cached = cached_over(&inner, CacheConfig::new(16, Duration::ZERO).with_list(true));
    let active = |user: &User| user.active;

    let first = block_on(cached.find_by(Query::new(), active)).unwrap_or_default();
    let second = block_on(cached.find_by(Query::page(1, 2), active)).unwrap_or_default();
    let ids: Vec<u64> = first.iter().map(|user| user.id).collect();
    assert_eq!(ids, vec![0, 2]);
    let ids: Vec<u64> = second.iter().map(|user| user.id).collect();
    assert_eq!(ids, vec![2]);
    assert_eq!(inner.calls().find_by, 2);
    assert_eq!(cached.stats(), CacheStats::default());
}

#[test]
fn targeted_and_full_invalidation() {
    let inner = RecordingRepository::new();
    inner.seed(User::new(1, "alice", true));
    inner.seed(User::new(2, "bob", true));
    let cached = cached_over(&inner, CacheConfig::new(16, Duration::ZERO));

    assert!(block_on(cached.find(&1)).is_ok());
    assert!(block_on(cached.find(&2)).is_ok());
    assert!(block_on(cached.count()).is_ok());
    assert_eq!(cached.stats().entries, 3);

    cached.invalidate(&1);
    let after_targeted = cached.stats();
    assert_eq!(
        (after_targeted.entries, after_targeted.invalidations),
        (2, 1)
    );

    assert!(block_on(cached.find(&1)).is_ok());
    assert_eq!(inner.calls().find, 3);
    assert!(block_on(cached.find(&2)).is_ok());
    assert_eq!(inner.calls().find, 3);

    cached.invalidate_all();
    let after_clear = cached.stats();
    assert_eq!((after_clear.entries, after_clear.invalidations), (0, 4));
    assert!(block_on(cached.count()).is_ok());
    assert_eq!(inner.calls().count, 2);
}

#[test]
fn zero_capacity_proxies_without_touching_cache() {
    let inner = RecordingRepository::new();
    inner.seed(User::new(1, "alice", true));
    let cached = cached_over(&inner, CacheConfig::disabled());
    assert!(!cached.config().enabled());

    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(
        block_on(cached.find(&1)),
        Ok(Some(User::new(1, "alice", true)))
    );
    assert_eq!(block_on(cached.exists(&1)), Ok(true));
    assert_eq!(block_on(cached.exists(&1)), Ok(true));
    assert_eq!(block_on(cached.count()), Ok(1));
    assert_eq!(block_on(cached.count()), Ok(1));
    assert_eq!(
        block_on(cached.list()).ok().map(|users| users.len()),
        Some(1)
    );
    assert_eq!(
        block_on(cached.list_page(Query::page(0, 1)))
            .ok()
            .map(|users| users.len()),
        Some(1)
    );
    assert_eq!(cached.stats(), CacheStats::default());
    assert_eq!(
        inner.calls(),
        Counts {
            find: 2,
            exists: 2,
            count: 2,
            list: 1,
            list_page: 1,
            ..Default::default()
        }
    );

    assert!(block_on(cached.insert(User::new(2, "bob", false))).is_ok());
    assert_eq!(block_on(cached.count()), Ok(2));
    assert_eq!(inner.calls().count, 3);
    cached.invalidate_all();
    assert_eq!(cached.stats(), CacheStats::default());
}

#[test]
fn stats_can_be_reset_and_snapshot_is_stable() {
    let inner = RecordingRepository::new();
    inner.seed(User::new(1, "alice", true));
    let cached = cached_over(&inner, CacheConfig::new(4, Duration::from_secs(5)));

    assert!(block_on(cached.find(&1)).is_ok());
    assert!(block_on(cached.find(&1)).is_ok());
    assert_eq!(block_on(cached.find(&2)), Ok(None));
    assert!(cached.stats().hits > 0);
    assert!(cached.stats().misses > 0);

    cached.reset_stats();
    assert_eq!(
        cached.stats(),
        CacheStats {
            hits: 0,
            misses: 0,
            evictions: 0,
            invalidations: 0,
            entries: 1
        }
    );
    assert_eq!(
        cached.config(),
        &CacheConfig::new(4, Duration::from_secs(5))
    );
    assert_eq!(
        CachedRepository::<User, RecordingRepository>::default().stats(),
        CacheStats::default()
    );
}

#[test]
fn default_config_and_system_clock_are_used() {
    let inner = RecordingRepository::new();
    let cached = cached_over(&inner, CacheConfig::default());

    let before = SystemCacheClock.now();
    let from_repo = cached.clock().now();
    assert!(before <= from_repo);
    assert_eq!(cached.config().capacity, 1024);
    assert_eq!(cached.config().ttl, Duration::from_secs(60));
    assert!(!cached.config().cache_list);
    assert!(!cached.config().cache_list_page);
    assert!(!cached.config().cache_negative);

    assert_eq!(block_on(cached.find(&1)), Ok(None));
    let second = block_on(cached.find(&1));
    assert_eq!(second, Ok(None));
    assert_eq!(inner.calls().find, 2);
    assert_eq!(cached.stats().misses, 2);
}

#[test]
fn repository_spec_describes_cache_policy() {
    let inner = RecordingRepository::new();
    let cached = cached_over(&inner, CacheConfig::new(8, Duration::from_secs(30)));
    let spec = cached.describe("users", "app_user", "id");

    assert_eq!(spec.name(), "users");
    assert_eq!(spec.table(), "app_user");
    assert_eq!(spec.primary_key(), "id");
    assert!(spec.entity().contains("User"));
    assert!(spec.is_cacheable());
    assert!(spec.caches(ReadOperation::Find));
    assert!(spec.caches(ReadOperation::Exists));
    assert!(spec.caches(ReadOperation::Count));
    assert!(!spec.caches(ReadOperation::List));
    assert!(!spec.caches(ReadOperation::ListPage));
    assert!(!spec.caches(ReadOperation::FindBy));
    assert_eq!(
        spec.cached_reads(),
        vec![
            ReadOperation::Find,
            ReadOperation::Exists,
            ReadOperation::Count
        ]
    );
    assert_eq!(spec.namespace(ReadOperation::Count), "users:count");
    assert_eq!(
        spec.cache().copied(),
        Some(CacheConfig::new(8, Duration::from_secs(30)))
    );
    assert!(spec.to_string().contains("capacity=8"));
    assert_eq!(ReadOperation::ListPage.label(), "list_page");

    let full = cached_over(
        &inner,
        CacheConfig::new(8, Duration::ZERO)
            .with_list(true)
            .with_list_page(true),
    )
    .describe("users", "app_user", "id");
    assert_eq!(full.cached_reads().len(), 5);
    assert!(full.caches(ReadOperation::ListPage));

    let bare = RepositorySpec::new("orders", "shop_order", "code")
        .with_entity("crate::Order")
        .without_cache();
    assert!(!bare.is_cacheable());
    assert!(bare.cached_reads().is_empty());
    assert_eq!(bare.entity(), "crate::Order");
    assert!(bare.to_string().contains("cache: disabled"));

    let typed = RepositorySpec::for_entity::<User>("users", "app_user", "id");
    assert!(typed.entity().contains("User"));
    assert!(!typed.is_cacheable());
}

#[test]
fn mutation_during_inflight_fetch_is_not_cached() {
    let inner = RecordingRepository::new();
    let cached = cached_over(&inner, CacheConfig::new(8, Duration::ZERO));
    inner.pause_next_find();

    let mut fetch = std::pin::pin!(cached.find(&5));
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    assert!(matches!(fetch.as_mut().poll(&mut context), Poll::Pending));
    assert_eq!(inner.calls().find, 1);

    let stored = User::new(5, "fresh", true);
    assert_eq!(block_on(cached.insert(stored.clone())), Ok(stored.clone()));
    assert_eq!(cached.stats().entries, 0);

    let resolved = fetch.as_mut().poll(&mut context);
    assert!(
        matches!(resolved, Poll::Ready(Ok(Some(ref found))) if found == &stored),
        "in-flight fetch must return what inner reported"
    );
    let after = cached.stats();
    assert_eq!((after.entries, after.misses, after.hits), (0, 1, 0));

    assert_eq!(block_on(cached.find(&5)), Ok(Some(stored)));
    assert_eq!(inner.calls().find, 2);
}

#[test]
fn cached_repository_is_cloned_shared_and_thread_safe() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}

    let inner = RecordingRepository::new();
    for id in 0..20u64 {
        inner.seed(User::new(id, "seed", true));
    }
    let cached = cached_over(
        &inner,
        CacheConfig::new(16, Duration::ZERO)
            .with_list(true)
            .with_negative(true),
    );
    assert_send_sync::<CachedRepository<User, RecordingRepository>>();

    let samples = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for worker in 0..8u64 {
        let repository = cached.clone();
        let samples = Arc::clone(&samples);
        handles.push(thread::spawn(move || {
            for round in 0..40u64 {
                let id = (worker * 7 + round) % 20;
                let payload = User::new(id, "touched", true);
                assert!(block_on(repository.find(&id)).is_ok());
                assert!(block_on(repository.exists(&id)).is_ok());
                assert!(block_on(repository.count()).is_ok());
                assert!(block_on(repository.list()).is_ok());
                assert_eq!(
                    block_on(repository.update(payload.clone())),
                    Ok(payload.clone())
                );
                let reread = block_on(repository.find(&id));
                assert_eq!(reread, Ok(Some(payload)));
                let mut guard = match samples.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard.push(reread.ok().flatten().map(|user| user.name));
            }
        }));
    }

    for handle in handles {
        assert!(handle.join().is_ok());
    }

    assert_eq!(block_on(cached.count()), Ok(20));
    for id in 0..20u64 {
        assert_eq!(block_on(cached.find(&id)), block_on(inner.find(&id)));
    }
    let samples = match samples.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    assert_eq!(samples.len(), 320);
    assert!(samples
        .iter()
        .all(|name| matches!(name.as_deref(), Some("touched"))));
}
