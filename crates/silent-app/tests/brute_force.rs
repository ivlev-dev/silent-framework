use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use silent_app::brute_force::{
    BruteForceConfig, BruteForceDecision, BruteForceProtector, BruteForceStore,
    MemoryBruteForceStore,
};
use silent_app::Clock;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct ManualClock {
    now: Mutex<Instant>,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
        }
    }

    fn advance(&self, duration: Duration) {
        *locked(&self.now) += duration;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *locked(&self.now)
    }
}

fn protector(clock: Arc<ManualClock>, config: BruteForceConfig) -> BruteForceProtector {
    BruteForceProtector::new(config).with_clock(clock)
}

fn config() -> BruteForceConfig {
    BruteForceConfig::default()
        .with_max_failures(3)
        .with_failure_window(Duration::from_secs(600))
        .with_base_lockout(Duration::from_secs(60))
        .with_max_lockout(Duration::from_secs(600))
        .with_max_keys(4)
        .with_attempt_ttl(Duration::from_secs(3600))
}

#[test]
fn default_config_has_reasonable_values() {
    let cfg = BruteForceConfig::default();
    assert_eq!(cfg.max_failures, 5);
    assert_eq!(cfg.failure_window, Duration::from_secs(900));
    assert_eq!(cfg.base_lockout, Duration::from_secs(60));
    assert_eq!(cfg.max_lockout, Duration::from_secs(3600));
    assert_eq!(cfg.max_keys, 10_000);
    assert_eq!(cfg.attempt_ttl, Duration::from_secs(7200));
}

#[test]
fn builder_methods_override_each_field() {
    let cfg = BruteForceConfig::default()
        .with_max_failures(2)
        .with_failure_window(Duration::from_secs(10))
        .with_base_lockout(Duration::from_secs(5))
        .with_max_lockout(Duration::from_secs(40))
        .with_max_keys(3)
        .with_attempt_ttl(Duration::from_secs(100));
    assert_eq!(cfg.max_failures, 2);
    assert_eq!(cfg.failure_window, Duration::from_secs(10));
    assert_eq!(cfg.base_lockout, Duration::from_secs(5));
    assert_eq!(cfg.max_lockout, Duration::from_secs(40));
    assert_eq!(cfg.max_keys, 3);
    assert_eq!(cfg.attempt_ttl, Duration::from_secs(100));
}

#[test]
fn failures_below_threshold_are_counted_with_remaining() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());

    assert!(p.check("user").is_allowed());
    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Failed { remaining: 2 }
    );
    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Failed { remaining: 1 }
    );
    assert_eq!(p.len(), 1);
}

#[test]
fn reaching_max_failures_locks_with_base_lockout() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());

    p.record_failure("user");
    p.record_failure("user");
    let decision = p.record_failure("user");
    assert_eq!(
        decision,
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(60),
            failures: 3,
        }
    );
    assert!(decision.is_locked());
    assert!(!p.check("user").is_allowed());
}

#[test]
fn check_during_lockout_returns_positive_retry_after_that_decreases() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());
    p.record_failure("user");
    p.record_failure("user");
    p.record_failure("user");

    let first = p.check("user");
    assert_eq!(
        first,
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(60),
            failures: 3,
        }
    );

    clock.advance(Duration::from_secs(20));
    let second = p.check("user");
    assert_eq!(
        second,
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(40),
            failures: 3,
        }
    );
    assert!(retry_after(&first) > retry_after(&second));

    clock.advance(Duration::from_secs(20));
    assert_eq!(
        p.check("user"),
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(20),
            failures: 3,
        }
    );
}

#[test]
fn record_failure_while_locked_does_not_change_counter_or_lockout() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());
    p.record_failure("user");
    p.record_failure("user");
    p.record_failure("user");

    let before = p.check("user");
    for _ in 0..5 {
        assert_eq!(
            p.record_failure("user"),
            BruteForceDecision::Locked {
                retry_after: Duration::from_secs(60),
                failures: 3,
            }
        );
    }
    assert_eq!(p.check("user"), before);
}

#[test]
fn unlock_after_lockout_expires_and_counter_is_reset() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());
    p.record_failure("user");
    p.record_failure("user");
    p.record_failure("user");

    clock.advance(Duration::from_secs(60));
    assert!(p.check("user").is_allowed());

    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Failed { remaining: 2 }
    );
}

#[test]
fn exponential_backoff_grows_until_max_lockout() {
    let cfg = BruteForceConfig::default()
        .with_max_failures(1)
        .with_failure_window(Duration::from_secs(600))
        .with_base_lockout(Duration::from_secs(10))
        .with_max_lockout(Duration::from_secs(40));
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), cfg);

    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(10),
            failures: 1,
        }
    );
    clock.advance(Duration::from_secs(10));
    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(20),
            failures: 1,
        }
    );
    clock.advance(Duration::from_secs(20));
    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(40),
            failures: 1,
        }
    );
    clock.advance(Duration::from_secs(40));
    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(40),
            failures: 1,
        }
    );
    clock.advance(Duration::from_secs(40));
    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(40),
            failures: 1,
        }
    );
}

#[test]
fn failure_window_expiry_resets_counter() {
    let cfg = config();
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), cfg);

    p.record_failure("user");
    p.record_failure("user");
    clock.advance(cfg.failure_window + Duration::from_secs(1));
    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Failed { remaining: 2 }
    );
    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Failed { remaining: 1 }
    );
}

#[test]
fn success_resets_failures_and_lockout() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());
    p.record_failure("user");
    p.record_failure("user");
    p.record_failure("user");
    assert!(p.check("user").is_locked());

    p.record_success("user");
    assert!(p.check("user").is_allowed());
    assert!(p.is_empty());

    assert_eq!(
        p.record_failure("user"),
        BruteForceDecision::Failed { remaining: 2 }
    );
}

#[test]
fn reset_clears_a_single_key() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());
    p.record_failure("alice");
    p.record_failure("bob");
    assert_eq!(p.len(), 2);

    p.reset("alice");
    assert_eq!(p.len(), 1);
    assert!(p.check("alice").is_allowed());
    assert_eq!(
        p.record_failure("bob"),
        BruteForceDecision::Failed { remaining: 1 }
    );
}

#[test]
fn different_keys_are_independent() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());

    p.record_failure("a");
    p.record_failure("a");
    p.record_failure("a");
    assert!(p.check("a").is_locked());
    assert!(p.check("b").is_allowed());
    assert_eq!(
        p.record_failure("b"),
        BruteForceDecision::Failed { remaining: 2 }
    );
}

#[test]
fn max_keys_evicts_oldest_locked_entry() {
    let cfg = BruteForceConfig::default()
        .with_max_failures(1)
        .with_base_lockout(Duration::from_secs(60))
        .with_max_keys(2)
        .with_attempt_ttl(Duration::from_secs(3600));
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), cfg);

    p.record_failure("a");
    assert!(p.check("a").is_locked());
    clock.advance(Duration::from_secs(1));
    p.record_failure("b");
    clock.advance(Duration::from_secs(1));
    p.record_failure("c");

    assert_eq!(p.len(), 2);
    assert!(p.check("a").is_allowed());
    assert!(p.check("b").is_locked());
    assert!(p.check("c").is_locked());
}

#[test]
fn cleanup_removes_expired_entries_by_attempt_ttl() {
    let cfg = config().with_max_failures(5);
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), cfg);

    p.record_failure("user");
    assert_eq!(p.cleanup(), 0);
    assert_eq!(p.len(), 1);

    clock.advance(cfg.attempt_ttl + Duration::from_secs(1));
    assert_eq!(p.cleanup(), 1);
    assert!(p.is_empty());
}

#[test]
fn cleanup_is_noop_when_attempt_ttl_is_zero() {
    let cfg = config()
        .with_max_failures(5)
        .with_attempt_ttl(Duration::ZERO);
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), cfg);

    p.record_failure("user");
    clock.advance(Duration::from_secs(999_999));
    assert_eq!(p.cleanup(), 0);
    assert_eq!(p.len(), 1);
}

#[test]
fn empty_key_is_tracked_like_a_normal_key() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());

    p.record_failure("");
    p.record_failure("");
    assert_eq!(
        p.record_failure(""),
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(60),
            failures: 3,
        }
    );
    assert_eq!(p.len(), 1);
}

#[test]
fn unicode_and_long_keys_are_supported() {
    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());
    let long_key = "x".repeat(10_000);

    assert_eq!(
        p.record_failure("ivan@example.com"),
        BruteForceDecision::Failed { remaining: 2 }
    );
    assert_eq!(
        p.record_failure("пользователь@example.com"),
        BruteForceDecision::Failed { remaining: 2 }
    );
    assert_eq!(
        p.record_failure(&long_key),
        BruteForceDecision::Failed { remaining: 2 }
    );
    assert_eq!(p.len(), 3);
    assert!(p.check("пользователь@example.com").is_allowed());
}

#[test]
fn store_is_send_sync_and_clone_shares_state() {
    fn assert_send_sync<T: Send + Sync + Clone>() {}
    assert_send_sync::<MemoryBruteForceStore>();
    assert_send_sync::<Arc<dyn BruteForceStore>>();
    assert_send_sync::<BruteForceProtector>();

    let clock = Arc::new(ManualClock::new());
    let p = protector(Arc::clone(&clock), config());
    let clone = p.clone();

    p.record_failure("user");
    assert_eq!(clone.len(), 1);
    clone.record_failure("user");
    clone.record_failure("user");
    assert!(p.check("user").is_locked());
    assert_eq!(p.len(), clone.len());
}

#[test]
fn shared_store_is_used_by_two_protectors() {
    let store = Arc::new(MemoryBruteForceStore::new());
    let clock = Arc::new(ManualClock::new());
    let cfg = config();

    let first =
        BruteForceProtector::with_shared_store(cfg, store.clone()).with_clock(Arc::clone(&clock));
    let second = BruteForceProtector::with_shared_store(cfg, store.clone()).with_clock(clock);

    first.record_failure("user");
    assert_eq!(
        second.record_failure("user"),
        BruteForceDecision::Failed { remaining: 1 }
    );
    second.record_failure("user");
    assert!(first.check("user").is_locked());
    assert_eq!(store.len(), 1);
}

#[test]
fn concurrent_record_failures_lock_exactly_at_threshold() {
    let cfg = BruteForceConfig::default()
        .with_max_failures(5)
        .with_base_lockout(Duration::from_secs(60))
        .with_failure_window(Duration::from_secs(600))
        .with_attempt_ttl(Duration::from_secs(3600))
        .with_max_keys(16);
    let base = BruteForceProtector::new(cfg);

    let failed = Arc::new(AtomicUsize::new(0));
    let locked_count = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();

    for _ in 0..8 {
        let protector = base.clone();
        let failed = Arc::clone(&failed);
        let locked_count = Arc::clone(&locked_count);
        handles.push(std::thread::spawn(move || {
            match protector.record_failure("shared-user") {
                BruteForceDecision::Failed { .. } => failed.fetch_add(1, Ordering::SeqCst),
                BruteForceDecision::Locked { .. } => locked_count.fetch_add(1, Ordering::SeqCst),
                BruteForceDecision::Allowed => 0,
            };
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread");
    }

    assert_eq!(failed.load(Ordering::SeqCst), 4);
    assert_eq!(locked_count.load(Ordering::SeqCst), 4);
    assert_eq!(base.len(), 1);
    assert!(base.check("shared-user").is_locked());
}

#[test]
fn concurrent_record_success_and_failure_never_panic() {
    let cfg = config();
    let base = BruteForceProtector::new(cfg);
    let mut handles = Vec::new();

    for _ in 0..4 {
        let p = base.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..50 {
                p.record_failure("race");
                p.record_success("race");
                let _ = p.check("race");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread");
    }
    assert!(base.len() <= 1);
}

#[test]
fn decision_display_is_human_readable() {
    assert_eq!(BruteForceDecision::Allowed.to_string(), "allowed");
    assert_eq!(
        BruteForceDecision::Failed { remaining: 3 }.to_string(),
        "3 attempts remaining"
    );
    assert_eq!(
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(90),
            failures: 5,
        }
        .to_string(),
        "locked for 90s after 5 failures"
    );
}

#[test]
fn memory_store_direct_api_matches_protector_semantics() {
    let store = MemoryBruteForceStore::new();
    let clone = store.clone();
    let cfg = config();
    let now = Instant::now();

    assert_eq!(clone.check("user", &cfg, now), BruteForceDecision::Allowed);
    assert_eq!(
        store.record_failure("user", &cfg, now),
        BruteForceDecision::Failed { remaining: 2 }
    );
    store.record_failure("user", &cfg, now);
    store.record_failure("user", &cfg, now);
    assert_eq!(
        clone.check("user", &cfg, now),
        BruteForceDecision::Locked {
            retry_after: Duration::from_secs(60),
            failures: 3,
        }
    );
    assert_eq!(store.len(), 1);
    clone.reset("user");
    assert!(store.is_empty());
}

fn retry_after(decision: &BruteForceDecision) -> Duration {
    match decision {
        BruteForceDecision::Locked { retry_after, .. } => *retry_after,
        _ => Duration::ZERO,
    }
}
