use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;

use silent_app_events::{Event, EventBus, EventBusConfig, EventEnvelope, EventError};

#[derive(Debug, Clone, PartialEq, Eq)]
struct UserCreated {
    id: u64,
}

impl Event for UserCreated {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UserDeleted {
    id: u64,
}

impl Event for UserDeleted {}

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

struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            context.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[test]
fn publish_delivers_to_subscriber() {
    block_on(async {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let _subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(bus.subscriber_count::<UserCreated>(), 1);
        assert_eq!(bus.total_subscriber_count(), 1);
    });
}

#[test]
fn publish_without_subscribers_succeeds() {
    block_on(async {
        let bus = EventBus::new();
        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
    });
}

#[test]
fn multiple_handlers_run_in_subscription_order() {
    block_on(async {
        let bus = EventBus::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut subscriptions = Vec::new();

        for index in 0..3u64 {
            let order = Arc::clone(&order);
            subscriptions.push(bus.subscribe(move |_event: UserCreated| {
                let order = Arc::clone(&order);
                async move {
                    lock(&order).push(index);
                    Ok(())
                }
            }));
        }

        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(*lock(&order), vec![0, 1, 2]);
        assert_eq!(bus.subscriber_count::<UserCreated>(), 3);
    });
}

#[test]
fn handler_errors_are_aggregated_and_do_not_stop_others() {
    block_on(async {
        let bus = EventBus::new();
        let first = Arc::new(AtomicUsize::new(0));
        let last = Arc::new(AtomicUsize::new(0));

        let first_counter = Arc::clone(&first);
        let _first_subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&first_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });
        let _failing_subscription =
            bus.subscribe(|_event: UserCreated| async { Err(EventError::handler("boom")) });
        let last_counter = Arc::clone(&last);
        let _last_subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&last_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        let result = bus.publish(UserCreated { id: 1 }).await;
        match &result {
            Err(EventError::Aggregate {
                event_id,
                event,
                failures,
            }) => {
                assert_eq!(*event_id, 1);
                assert_eq!(*event, std::any::type_name::<UserCreated>());
                assert_eq!(failures, &vec![EventError::handler("boom")]);
            }
            other => panic!("unexpected result: {other:?}"),
        }
        assert_eq!(result.err().and_then(|error| error.event_id()), Some(1));
        assert_eq!(first.load(Ordering::SeqCst), 1);
        assert_eq!(last.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn panicking_handler_is_isolated_and_reported() {
    block_on(async {
        let bus = EventBus::new();
        let before = Arc::new(AtomicUsize::new(0));
        let after = Arc::new(AtomicUsize::new(0));

        let counter = Arc::clone(&before);
        let _before_subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });
        let _panicking_subscription =
            bus.subscribe(|_event: UserCreated| async { panic!("synchronous boom") });
        let counter = Arc::clone(&after);
        let _after_subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        let result = bus.publish(UserCreated { id: 1 }).await;
        match &result {
            Err(EventError::Aggregate { failures, .. }) => {
                assert_eq!(
                    failures,
                    &vec![EventError::Panicked {
                        event: std::any::type_name::<UserCreated>(),
                    }]
                );
            }
            other => panic!("unexpected result: {other:?}"),
        }
        assert_eq!(before.load(Ordering::SeqCst), 1);
        assert_eq!(after.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn panic_after_pending_poll_is_isolated() {
    block_on(async {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));

        let _panicking_subscription = bus.subscribe(|_event: UserCreated| async {
            YieldOnce(false).await;
            panic!("asynchronous boom")
        });
        let counter = Arc::clone(&count);
        let _later_subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        let result = bus.publish(UserCreated { id: 1 }).await;
        assert!(matches!(
            result,
            Err(EventError::Aggregate { ref failures, .. })
                if failures == &vec![EventError::Panicked {
                    event: std::any::type_name::<UserCreated>(),
                }]
        ));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn async_handlers_are_awaited_before_publish_returns() {
    block_on(async {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let _subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                YieldOnce(false).await;
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn events_are_isolated_by_type() {
    block_on(async {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        assert_eq!(bus.publish(UserDeleted { id: 1 }).await, Ok(()));
        assert_eq!(count.load(Ordering::SeqCst), 0);
        assert_eq!(bus.subscriber_count::<UserDeleted>(), 0);
    });
}

#[test]
fn explicit_unsubscribe_stops_delivery() {
    block_on(async {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert!(subscription.unsubscribe());
        assert_eq!(bus.subscriber_count::<UserCreated>(), 0);
        assert_eq!(bus.publish(UserCreated { id: 2 }).await, Ok(()));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn dropping_subscription_unsubscribes() {
    block_on(async {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        drop(subscription);
        assert_eq!(bus.subscriber_count::<UserCreated>(), 0);
        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn republishing_invokes_handlers_again() {
    block_on(async {
        let bus = EventBus::new();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let _subscription = bus.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(count.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn subscribe_meta_receives_envelope_metadata() {
    block_on(async {
        let bus = EventBus::new();
        let seen = Arc::new(Mutex::new(None));

        let slot = Arc::clone(&seen);
        let _subscription = bus.subscribe_meta(move |envelope: EventEnvelope<UserCreated>| {
            let slot = Arc::clone(&slot);
            async move {
                *lock(&slot) = Some((
                    envelope.id(),
                    envelope.name(),
                    envelope.attempts(),
                    envelope.event().id,
                ));
                Ok(())
            }
        });

        assert_eq!(
            bus.publish_with_meta("user.created", UserCreated { id: 7 })
                .await,
            Ok(())
        );
        assert_eq!(*lock(&seen), Some((1, "user.created", 0, 7)));
        assert_eq!(bus.subscriber_count::<UserCreated>(), 1);
    });
}

#[test]
fn plain_and_meta_handlers_follow_registration_order() {
    block_on(async {
        let bus = EventBus::new();
        let order = Arc::new(Mutex::new(Vec::new()));

        let entries = Arc::clone(&order);
        let _plain_first = bus.subscribe(move |_event: UserCreated| {
            let entries = Arc::clone(&entries);
            async move {
                lock(&entries).push("plain-0");
                Ok(())
            }
        });
        let entries = Arc::clone(&order);
        let _meta = bus.subscribe_meta(move |_envelope: EventEnvelope<UserCreated>| {
            let entries = Arc::clone(&entries);
            async move {
                lock(&entries).push("meta");
                Ok(())
            }
        });
        let entries = Arc::clone(&order);
        let _plain_last = bus.subscribe(move |_event: UserCreated| {
            let entries = Arc::clone(&entries);
            async move {
                lock(&entries).push("plain-1");
                Ok(())
            }
        });

        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(*lock(&order), vec!["plain-0", "meta", "plain-1"]);
    });
}

#[test]
fn event_ids_are_monotonic_per_bus() {
    block_on(async {
        let bus = EventBus::new();
        let ids = Arc::new(Mutex::new(Vec::new()));

        let seen = Arc::clone(&ids);
        let _subscription = bus.subscribe_meta(move |envelope: EventEnvelope<UserCreated>| {
            let seen = Arc::clone(&seen);
            async move {
                lock(&seen).push(envelope.id());
                Ok(())
            }
        });

        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(bus.publish(UserCreated { id: 2 }).await, Ok(()));
        assert_eq!(*lock(&ids), vec![1, 2]);
    });
}

#[test]
fn max_subscribers_is_enforced_by_try_subscribe() {
    let bus = EventBus::with_config(EventBusConfig::new().with_max_subscribers(1));
    let first = bus.try_subscribe(|_event: UserCreated| async { Ok(()) });
    assert!(first.is_ok());

    let second = bus.try_subscribe(|_event: UserCreated| async { Ok(()) });
    assert_eq!(
        second.err(),
        Some(EventError::TooManySubscribers { limit: 1 })
    );
    assert_eq!(bus.total_subscriber_count(), 1);

    let other_type = bus.try_subscribe(|_event: UserDeleted| async { Ok(()) });
    assert!(other_type.is_err());
    assert_eq!(bus.total_subscriber_count(), 1);
}

#[test]
fn try_subscribe_meta_shares_the_subscriber_budget() {
    let bus = EventBus::with_config(EventBusConfig::new().with_max_subscribers(2));
    let plain = bus.try_subscribe(|_event: UserCreated| async { Ok(()) });
    assert!(plain.is_ok());
    let meta = bus.try_subscribe_meta(|_envelope: EventEnvelope<UserCreated>| async { Ok(()) });
    assert!(meta.is_ok());
    assert_eq!(
        bus.try_subscribe(|_event: UserCreated| async { Ok(()) })
            .err(),
        Some(EventError::TooManySubscribers { limit: 2 })
    );
    assert_eq!(bus.subscriber_count::<UserCreated>(), 2);
}

#[test]
fn legacy_subscribe_ignores_the_limit_and_freeing_a_slot_reopens_it() {
    let bus = EventBus::with_config(EventBusConfig::new().with_max_subscribers(1));
    let legacy = bus.subscribe(|_event: UserCreated| async { Ok(()) });
    assert_eq!(bus.total_subscriber_count(), 1);
    assert!(bus
        .try_subscribe(|_event: UserCreated| async { Ok(()) })
        .is_err());

    drop(legacy);
    assert_eq!(bus.total_subscriber_count(), 0);
    assert!(bus
        .try_subscribe(|_event: UserCreated| async { Ok(()) })
        .is_ok());
}

#[test]
fn clone_shares_state_between_handles() {
    block_on(async {
        let bus = EventBus::new();
        let clone = bus.clone();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let _subscription = clone.subscribe(move |_event: UserCreated| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        assert_eq!(bus.subscriber_count::<UserCreated>(), 1);
        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn dropping_last_bus_handle_invalidates_subscription() {
    let bus = EventBus::new();
    let subscription = bus.subscribe(|_event: UserCreated| async { Ok(()) });
    drop(bus);
    assert!(!subscription.unsubscribe());
}

#[test]
fn concurrent_publishes_reach_every_handler() {
    let bus = Arc::new(EventBus::new());
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    let _subscription = bus.subscribe(move |_event: UserCreated| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });

    let mut handles = Vec::new();
    for _ in 0..4 {
        let bus = Arc::clone(&bus);
        handles.push(thread::spawn(move || {
            for id in 0..25 {
                assert_eq!(block_on(bus.publish(UserCreated { id })), Ok(()));
            }
        }));
    }

    for handle in handles {
        assert!(handle.join().is_ok());
    }
    assert_eq!(count.load(Ordering::SeqCst), 100);
}
