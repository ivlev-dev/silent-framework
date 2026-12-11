use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;

use silent_app_events::{Event, EventBus, EventError};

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
                    if let Ok(mut entries) = order.lock() {
                        entries.push(index);
                    }
                    Ok(())
                }
            }));
        }

        assert_eq!(bus.publish(UserCreated { id: 1 }).await, Ok(()));
        let recorded = match order.lock() {
            Ok(entries) => entries.clone(),
            Err(_) => Vec::new(),
        };
        assert_eq!(recorded, vec![0, 1, 2]);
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
        assert!(matches!(
            result,
            Err(EventError::Handlers(ref errors)) if errors.len() == 1
        ));
        assert_eq!(first.load(Ordering::SeqCst), 1);
        assert_eq!(last.load(Ordering::SeqCst), 1);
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
