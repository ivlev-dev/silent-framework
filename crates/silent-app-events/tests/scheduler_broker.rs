use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use silent_app_events::{
    Backoff, BrokerBridge, BrokerError, BrokerMessage, Event, EventBroker, EventBus, EventEnvelope,
    EventError, EventScheduler, MemoryBroker, ScheduledEvent, SchedulerError,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ReminderDue {
    id: u64,
}

impl Event for ReminderDue {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OrderPlaced {
    id: u64,
}

impl Event for OrderPlaced {}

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

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn base_time() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

#[test]
fn scheduled_event_is_not_delivered_before_due_and_once_at_due() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::clone(&seen);
        let _subscription = bus.subscribe(move |event: ReminderDue| {
            let slot = Arc::clone(&slot);
            async move {
                lock(&slot).push(event.id);
                Ok(())
            }
        });

        let now = base_time();
        let due = now + Duration::from_secs(10);
        let id = scheduler
            .schedule_at(ReminderDue { id: 1 }, due)
            .expect("schedule");
        assert_eq!(scheduler.len(), 1);
        assert_eq!(scheduler.get(id).map(|event| event.id), Some(id));

        let early = scheduler.tick(now).await.expect("tick");
        assert_eq!(early.delivered, 0);
        assert_eq!(scheduler.len(), 1);

        let just_before = scheduler
            .tick(due - Duration::from_nanos(1))
            .await
            .expect("tick");
        assert_eq!(just_before.delivered, 0);
        assert!(lock(&seen).is_empty());

        let at_due = scheduler.tick(due).await.expect("tick");
        assert_eq!(at_due.delivered, 1);
        assert_eq!(at_due.failed, 0);
        assert_eq!(*lock(&seen), vec![1]);
        assert!(scheduler.is_empty());

        let later = scheduler
            .tick(due + Duration::from_secs(1))
            .await
            .expect("tick");
        assert_eq!(later.delivered, 0);
        assert_eq!(*lock(&seen), vec![1]);
    });
}

#[test]
fn due_events_are_delivered_in_due_time_then_id_order() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone());
        let order = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::clone(&order);
        let _subscription = bus.subscribe(move |event: ReminderDue| {
            let slot = Arc::clone(&slot);
            async move {
                lock(&slot).push(event.id);
                Ok(())
            }
        });

        let now = base_time();
        let first_id = scheduler
            .schedule_at(ReminderDue { id: 10 }, now + Duration::from_secs(2))
            .expect("schedule");
        let second_id = scheduler
            .schedule_at(ReminderDue { id: 20 }, now + Duration::from_secs(2))
            .expect("schedule");
        let _third_id = scheduler
            .schedule_at(ReminderDue { id: 30 }, now + Duration::from_secs(1))
            .expect("schedule");
        assert!(second_id > first_id);

        let report = scheduler
            .tick(now + Duration::from_secs(5))
            .await
            .expect("tick");
        assert_eq!(report.delivered, 3);
        assert_eq!(*lock(&order), vec![30, 10, 20]);
    });
}

#[test]
fn schedule_in_uses_provided_clock() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone());
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let _subscription = bus.subscribe(move |_event: ReminderDue| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        let now = base_time();
        scheduler
            .schedule_in(ReminderDue { id: 1 }, Duration::from_millis(250), now)
            .expect("schedule");
        let record = scheduler.get(1).expect("record");
        assert_eq!(record.due_at, now + Duration::from_millis(250));
        assert_eq!(record.created_at, now);

        assert_eq!(scheduler.tick(now).await.expect("tick").delivered, 0);
        assert_eq!(
            scheduler
                .tick(now + Duration::from_millis(249))
                .await
                .expect("tick")
                .delivered,
            0
        );
        assert_eq!(
            scheduler
                .tick(now + Duration::from_millis(250))
                .await
                .expect("tick")
                .delivered,
            1
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn cancel_removes_only_the_requested_event() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::clone(&seen);
        let _subscription = bus.subscribe(move |event: ReminderDue| {
            let slot = Arc::clone(&slot);
            async move {
                lock(&slot).push(event.id);
                Ok(())
            }
        });

        let now = base_time();
        let first = scheduler
            .schedule_at(ReminderDue { id: 1 }, now)
            .expect("schedule");
        let second = scheduler
            .schedule_at(ReminderDue { id: 2 }, now)
            .expect("schedule");
        assert!(scheduler.cancel(first));
        assert!(!scheduler.cancel(first));
        assert!(!scheduler.cancel(999));
        assert_eq!(scheduler.len(), 1);

        let report = scheduler.tick(now).await.expect("tick");
        assert_eq!(report.delivered, 1);
        assert_eq!(*lock(&seen), vec![2]);
        assert!(scheduler.get(second).is_none());
    });
}

#[test]
fn capacity_overflow_is_reported_and_recovers_after_tick() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone()).with_capacity(2);
        let _subscription = bus.subscribe(|_event: ReminderDue| async { Ok(()) });

        let now = base_time();
        assert_eq!(scheduler.capacity(), 2);
        let first = scheduler
            .schedule_at(ReminderDue { id: 1 }, now)
            .expect("schedule");
        scheduler
            .schedule_at(ReminderDue { id: 2 }, now)
            .expect("schedule");
        assert_eq!(
            scheduler.schedule_at(ReminderDue { id: 3 }, now),
            Err(SchedulerError::Full { limit: 2 })
        );
        assert_eq!(scheduler.len(), 2);

        assert_eq!(scheduler.tick(now).await.expect("tick").delivered, 2);
        assert!(scheduler.is_empty());
        assert!(!scheduler.cancel(first));
        assert!(scheduler.schedule_at(ReminderDue { id: 4 }, now).is_ok());
    });
}

#[test]
fn failed_delivery_retries_with_backoff_and_removes_after_success() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone())
            .with_backoff(Backoff::new(
                Duration::from_millis(100),
                Duration::from_millis(400),
            ))
            .with_max_attempts(5);

        let failing = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::clone(&failing);
        let counter = Arc::clone(&calls);
        let _subscription = bus.subscribe(move |_event: ReminderDue| {
            let fail = Arc::clone(&fail);
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                if fail.load(Ordering::SeqCst) {
                    Err(EventError::handler("temporary failure"))
                } else {
                    Ok(())
                }
            }
        });

        let now = base_time();
        let id = scheduler
            .schedule_at(ReminderDue { id: 1 }, now)
            .expect("schedule");

        let first = scheduler.tick(now).await.expect("tick");
        assert_eq!(first.delivered, 0);
        assert_eq!(first.failed, 1);
        assert_eq!(scheduler.len(), 1);
        let record = scheduler.get(id).expect("record");
        assert_eq!(record.attempts, 1);
        assert_eq!(
            record.next_attempt_at,
            Some(now + Duration::from_millis(100))
        );
        assert!(record
            .last_error
            .as_deref()
            .is_some_and(|message| message.contains("temporary failure")));

        let backoff_tick = scheduler
            .tick(now + Duration::from_millis(50))
            .await
            .expect("tick");
        assert_eq!(backoff_tick.delivered, 0);
        assert_eq!(backoff_tick.failed, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        failing.store(false, Ordering::SeqCst);
        let retry = scheduler
            .tick(now + Duration::from_millis(100))
            .await
            .expect("tick");
        assert_eq!(retry.delivered, 1);
        assert_eq!(retry.failed, 0);
        assert!(scheduler.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn max_attempts_drops_failed_event_after_backoff_attempts() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone())
            .with_backoff(Backoff::new(
                Duration::from_millis(10),
                Duration::from_millis(20),
            ))
            .with_max_attempts(2);
        let _subscription =
            bus.subscribe(|_event: ReminderDue| async { Err(EventError::handler("always")) });

        let now = base_time();
        scheduler
            .schedule_at(ReminderDue { id: 1 }, now)
            .expect("schedule");
        let first = scheduler.tick(now).await.expect("tick");
        assert_eq!(first.failed, 1);
        assert_eq!(scheduler.len(), 1);

        let second = scheduler
            .tick(now + Duration::from_millis(10))
            .await
            .expect("tick");
        assert_eq!(second.failed, 1);
        assert_eq!(second.delivered, 0);
        assert!(scheduler.is_empty());

        let third = scheduler
            .tick(now + Duration::from_secs(1))
            .await
            .expect("tick");
        assert_eq!(third.failed, 0);
        assert_eq!(third.delivered, 0);
    });
}

#[test]
fn empty_tick_and_boundary_times_do_not_panic() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone());
        let empty = scheduler.tick(UNIX_EPOCH).await.expect("tick");
        assert_eq!(empty.delivered, 0);
        assert_eq!(empty.failed, 0);
        assert!(scheduler.next_due().is_none());

        assert_eq!(
            scheduler.schedule_in(ReminderDue { id: 1 }, Duration::MAX, base_time()),
            Err(SchedulerError::TimeOverflow)
        );
        assert!(scheduler.is_empty());

        let _subscription = bus.subscribe(|_event: ReminderDue| async { Ok(()) });
        let id = scheduler
            .schedule_at(ReminderDue { id: 2 }, UNIX_EPOCH)
            .expect("schedule");
        let report = scheduler.tick(UNIX_EPOCH).await.expect("tick");
        assert_eq!(report.delivered, 1);
        assert!(scheduler.get(id).is_none());

        assert_eq!(
            scheduler.schedule_in(
                ReminderDue { id: 3 },
                Duration::from_secs(u64::MAX),
                UNIX_EPOCH,
            ),
            Err(SchedulerError::TimeOverflow)
        );
        let far = scheduler
            .schedule_in(
                ReminderDue { id: 4 },
                Duration::from_secs(10_000_000_000),
                UNIX_EPOCH,
            )
            .expect("far future schedule");
        assert_eq!(scheduler.len(), 1);
        assert!(scheduler.get(far).is_some());
        assert!(scheduler.cancel(far));
    });
}

#[test]
fn memory_broker_publish_poll_ack() {
    let broker = MemoryBroker::new(8);
    broker.subscribe("worker", "orders").expect("subscribe");
    let id = broker
        .publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 1 }),
        ))
        .expect("publish");
    assert_eq!(id, 1);
    assert_eq!(broker.ready_len("worker"), 1);

    let deliveries = broker.poll("worker", 10).expect("poll");
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].message.id, id);
    assert_eq!(deliveries[0].message.event_name, "order.placed");
    assert_eq!(deliveries[0].attempts, 1);
    assert_eq!(deliveries[0].message.attempts, 1);
    assert_eq!(broker.ready_len("worker"), 0);
    assert_eq!(broker.in_flight_len("worker"), 1);
    assert!(broker.poll("worker", 10).expect("poll").is_empty());

    broker
        .ack("worker", deliveries[0].delivery_tag)
        .expect("ack");
    assert_eq!(broker.in_flight_len("worker"), 0);
    assert!(broker.poll("worker", 10).expect("poll").is_empty());
    assert_eq!(
        broker.ack("worker", deliveries[0].delivery_tag),
        Err(BrokerError::NotFound {
            id: deliveries[0].delivery_tag
        })
    );
    let stats = broker.stats();
    assert_eq!(stats.published, 1);
    assert_eq!(stats.delivered, 1);
    assert_eq!(stats.acked, 1);
}

#[test]
fn memory_broker_fans_out_to_each_subscription_independently() {
    let broker = MemoryBroker::new(8);
    broker.subscribe("first", "orders").expect("subscribe");
    broker.subscribe("second", "orders").expect("subscribe");
    broker.subscribe("other", "billing").expect("subscribe");

    let id = broker
        .publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 7 }),
        ))
        .expect("publish");
    assert_eq!(broker.ready_len("first"), 1);
    assert_eq!(broker.ready_len("second"), 1);
    assert_eq!(broker.ready_len("other"), 0);

    let first = broker.poll("first", 10).expect("poll");
    let second = broker.poll("second", 10).expect("poll");
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_eq!(first[0].message.id, id);
    assert_eq!(second[0].message.id, id);

    broker
        .ack("first", first[0].delivery_tag)
        .expect("ack first");
    assert_eq!(broker.in_flight_len("second"), 1);
    broker
        .ack("second", second[0].delivery_tag)
        .expect("ack second");
    assert_eq!(broker.in_flight_len("first"), 0);
    assert_eq!(broker.in_flight_len("second"), 0);
}

#[test]
fn memory_broker_enforces_capacity_atomically_and_recovers_after_ack() {
    let broker = MemoryBroker::new(2);
    broker.subscribe("full", "orders").expect("subscribe");
    for id in 0..2u64 {
        broker
            .publish(
                BrokerMessage::new("orders", "order.placed", serde_json::json!({ "id": id }))
                    .with_header("h", "v"),
            )
            .expect("publish");
    }
    broker.subscribe("empty", "orders").expect("subscribe");
    assert_eq!(
        broker.publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 99 })
        )),
        Err(BrokerError::Full { limit: 2 })
    );
    assert_eq!(broker.ready_len("empty"), 0);

    let first = broker.poll("full", 1).expect("poll");
    assert_eq!(broker.in_flight_len("full"), 1);
    assert_eq!(
        broker.publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 100 })
        )),
        Err(BrokerError::Full { limit: 2 })
    );
    assert_eq!(broker.ready_len("empty"), 0);
    broker.ack("full", first[0].delivery_tag).expect("ack");
    assert!(broker
        .publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 101 })
        ))
        .is_ok());
    assert_eq!(broker.ready_len("full"), 2);
    assert_eq!(broker.ready_len("empty"), 1);
}

#[test]
fn memory_broker_nack_requeues_or_drops_and_errors_on_unknown_items() {
    let broker = MemoryBroker::new(4);
    assert_eq!(
        broker.poll("missing", 1),
        Err(BrokerError::UnknownSubscription {
            subscription: "missing".to_owned()
        })
    );
    broker.subscribe("worker", "orders").expect("subscribe");
    assert_eq!(
        broker.ack("worker", 42),
        Err(BrokerError::NotFound { id: 42 })
    );
    assert_eq!(
        broker.nack("worker", 42, true),
        Err(BrokerError::NotFound { id: 42 })
    );

    broker
        .publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 1 }),
        ))
        .expect("publish");
    let first = broker.poll("worker", 1).expect("poll");
    broker
        .nack("worker", first[0].delivery_tag, true)
        .expect("nack requeue");
    assert_eq!(broker.ready_len("worker"), 1);
    assert_eq!(broker.stats().requeued, 1);

    let second = broker.poll("worker", 1).expect("poll");
    assert_eq!(second[0].message.id, first[0].message.id);
    assert_eq!(second[0].attempts, 2);
    broker
        .nack("worker", second[0].delivery_tag, false)
        .expect("nack drop");
    assert!(broker.poll("worker", 1).expect("poll").is_empty());
    let stats = broker.stats();
    assert_eq!(stats.nacked, 2);
    assert_eq!(stats.dropped, 1);
}

#[test]
fn memory_broker_redelivery_never_loses_message_and_dropped_counts_when_no_subscriber() {
    let broker = MemoryBroker::new(4);
    broker
        .publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 1 }),
        ))
        .expect("publish without subscribers");
    assert_eq!(broker.stats().dropped, 1);

    broker.subscribe("worker", "orders").expect("subscribe");
    let id = broker
        .publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 2 }),
        ))
        .expect("publish");
    for expected_attempt in 1..=3u32 {
        let deliveries = broker.poll("worker", 1).expect("poll");
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].message.id, id);
        assert_eq!(deliveries[0].attempts, expected_attempt);
        if expected_attempt < 3 {
            broker
                .nack("worker", deliveries[0].delivery_tag, true)
                .expect("nack");
        } else {
            broker
                .ack("worker", deliveries[0].delivery_tag)
                .expect("ack");
        }
    }
    assert_eq!(broker.stats().acked, 1);
    assert!(broker.poll("worker", 1).expect("poll").is_empty());
}

#[test]
fn memory_broker_closed_rejects_all_operations() {
    let broker = MemoryBroker::new(4);
    broker.subscribe("worker", "orders").expect("subscribe");
    broker
        .publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 1 }),
        ))
        .expect("publish");
    let delivery = broker.poll("worker", 1).expect("poll").remove(0);
    broker.close();
    assert!(broker.is_closed());
    assert_eq!(
        broker.publish(BrokerMessage::new(
            "orders",
            "order.placed",
            serde_json::json!({ "id": 2 })
        )),
        Err(BrokerError::Closed)
    );
    assert_eq!(
        broker.subscribe("other", "orders"),
        Err(BrokerError::Closed)
    );
    assert_eq!(broker.poll("worker", 1), Err(BrokerError::Closed));
    assert_eq!(
        broker.ack("worker", delivery.delivery_tag),
        Err(BrokerError::Closed)
    );
    assert_eq!(
        broker.nack("worker", delivery.delivery_tag, true),
        Err(BrokerError::Closed)
    );
}

#[test]
fn two_bridges_exchange_events_through_shared_broker() {
    block_on(async {
        let broker = Arc::new(MemoryBroker::new(16));
        let bus_a = EventBus::new();
        let bus_b = EventBus::new();
        let bridge_a = BrokerBridge::new(bus_a.clone(), Arc::clone(&broker), "node-a");
        let bridge_b = BrokerBridge::new(bus_b.clone(), Arc::clone(&broker), "node-b");
        bridge_a.subscribe_topic("orders").expect("subscribe a");
        bridge_b.subscribe_topic("orders").expect("subscribe b");
        assert!(bridge_b.register::<OrderPlaced>());

        let local_a = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::clone(&local_a);
        let _sub_a = bus_a.subscribe(move |event: OrderPlaced| {
            let slot = Arc::clone(&slot);
            async move {
                lock(&slot).push(event.id);
                Ok(())
            }
        });
        let local_b = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::clone(&local_b);
        let _sub_b = bus_b.subscribe(move |event: OrderPlaced| {
            let slot = Arc::clone(&slot);
            async move {
                lock(&slot).push(event.id);
                Ok(())
            }
        });

        bridge_a
            .publish("orders", OrderPlaced { id: 7 })
            .await
            .expect("publish");
        assert_eq!(*lock(&local_a), vec![7]);
        assert!(lock(&local_b).is_empty());

        let skipped = bridge_a.receive(10).await.expect("receive a");
        assert_eq!(skipped.received, 1);
        assert_eq!(skipped.skipped, 1);
        assert_eq!(skipped.delivered, 0);
        assert_eq!(skipped.acked, 1);
        assert_eq!(*lock(&local_a), vec![7]);

        let delivered = bridge_b.receive(10).await.expect("receive b");
        assert_eq!(delivered.received, 1);
        assert_eq!(delivered.delivered, 1);
        assert_eq!(delivered.acked, 1);
        assert_eq!(*lock(&local_b), vec![7]);
        assert_eq!(broker.ready_len("node-a"), 0);
        assert_eq!(broker.ready_len("node-b"), 0);
        assert_eq!(broker.in_flight_len("node-a"), 0);
        assert_eq!(broker.in_flight_len("node-b"), 0);
        assert_eq!(broker.stats().acked, 2);
    });
}

#[test]
fn bridge_handler_failure_nacks_and_redelivers_with_attempts() {
    block_on(async {
        let broker = Arc::new(MemoryBroker::new(8));
        let bus_a = EventBus::new();
        let bus_b = EventBus::new();
        let bridge_a = BrokerBridge::new(bus_a, Arc::clone(&broker), "node-a");
        let bridge_b = BrokerBridge::new(bus_b.clone(), Arc::clone(&broker), "node-b");
        bridge_b.subscribe_topic("orders").expect("subscribe");
        assert!(bridge_b.register::<OrderPlaced>());

        let failing = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let fail = Arc::clone(&failing);
        let counter = Arc::clone(&calls);
        let seen = Arc::clone(&attempts);
        let _subscription = bus_b.subscribe_meta(move |envelope: EventEnvelope<OrderPlaced>| {
            let fail = Arc::clone(&fail);
            let counter = Arc::clone(&counter);
            let seen = Arc::clone(&seen);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                lock(&seen).push(envelope.attempts());
                if fail.load(Ordering::SeqCst) {
                    Err(EventError::handler("handler failed"))
                } else {
                    Ok(())
                }
            }
        });

        bridge_a
            .publish("orders", OrderPlaced { id: 1 })
            .await
            .expect("publish");

        let first = bridge_b.receive(10).await.expect("receive");
        assert_eq!(first.failed, 1);
        assert_eq!(first.delivered, 0);
        assert_eq!(first.acked, 0);
        assert_eq!(broker.in_flight_len("node-b"), 0);
        assert_eq!(broker.ready_len("node-b"), 1);
        assert_eq!(broker.stats().acked, 0);
        assert_eq!(broker.stats().nacked, 1);
        assert_eq!(broker.stats().requeued, 1);

        let second = bridge_b.receive(10).await.expect("receive");
        assert_eq!(second.failed, 1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        failing.store(false, Ordering::SeqCst);
        let third = bridge_b.receive(10).await.expect("receive");
        assert_eq!(third.delivered, 1);
        assert_eq!(third.acked, 1);
        assert_eq!(third.failed, 0);
        assert_eq!(*lock(&attempts), vec![1, 2, 3]);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(broker.stats().acked, 1);
        assert_eq!(broker.in_flight_len("node-b"), 0);
        assert_eq!(broker.ready_len("node-b"), 0);
    });
}

#[test]
fn bridge_unknown_event_type_is_nacked_without_requeue() {
    block_on(async {
        let broker = Arc::new(MemoryBroker::new(8));
        let bridge = BrokerBridge::new(EventBus::new(), Arc::clone(&broker), "node");
        bridge.subscribe_topic("orders").expect("subscribe");
        broker
            .publish(BrokerMessage::new(
                "orders",
                "unknown.event",
                serde_json::json!({ "id": 1 }),
            ))
            .expect("publish");

        let report = bridge.receive(10).await.expect("receive");
        assert_eq!(report.failed, 1);
        assert_eq!(report.delivered, 0);
        assert!(matches!(
            report.errors.as_slice(),
            [EventError::Broker { .. }]
        ));
        assert_eq!(broker.ready_len("node"), 0);
        assert_eq!(broker.in_flight_len("node"), 0);
        assert_eq!(broker.stats().dropped, 1);
    });
}

#[test]
fn bridge_full_and_closed_broker_return_errors_without_panic() {
    block_on(async {
        let broker = Arc::new(MemoryBroker::new(1));
        let bus = EventBus::new();
        let bridge = BrokerBridge::new(bus.clone(), Arc::clone(&broker), "node");
        bridge.subscribe_topic("orders").expect("subscribe");
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let _subscription = bus.subscribe(move |_event: OrderPlaced| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        bridge
            .publish("orders", OrderPlaced { id: 1 })
            .await
            .expect("first publish");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let full = bridge.publish("orders", OrderPlaced { id: 2 }).await;
        assert!(matches!(full, Err(EventError::Broker { .. })));
        assert_eq!(count.load(Ordering::SeqCst), 1);

        broker.close();
        let closed_publish = bridge.publish("orders", OrderPlaced { id: 3 }).await;
        assert!(matches!(closed_publish, Err(EventError::Broker { .. })));
        let closed_receive = bridge.receive(10).await;
        assert!(matches!(closed_receive, Err(EventError::Broker { .. })));
    });
}

#[test]
fn bridge_publish_persistent_uses_outbox_and_broker() {
    block_on(async {
        let broker = Arc::new(MemoryBroker::new(8));
        let bus_a = EventBus::new();
        let bus_b = EventBus::new();
        let bridge_a = BrokerBridge::new(bus_a.clone(), Arc::clone(&broker), "node-a");
        let bridge_b = BrokerBridge::new(bus_b.clone(), Arc::clone(&broker), "node-b");
        let outbox = Arc::new(silent_app_events::MemoryOutbox::new(8));
        let persistent =
            silent_app_events::PersistentBus::from_shared(bus_b.clone(), Arc::clone(&outbox));
        assert!(persistent.register::<OrderPlaced>());
        assert!(bridge_b.register::<OrderPlaced>());
        bridge_b.subscribe_topic("orders").expect("subscribe");

        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let _subscription = bus_b.subscribe(move |_event: OrderPlaced| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        let report = bridge_a
            .publish_persistent(&persistent, "orders", OrderPlaced { id: 11 })
            .await
            .expect("publish persistent");
        assert_eq!(report.delivered, 1);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(outbox.is_empty());

        let delivered = bridge_b.receive(10).await.expect("receive");
        assert_eq!(delivered.delivered, 1);
        assert_eq!(count.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn stress_small_limits_do_not_panic_or_grow_unbounded() {
    block_on(async {
        let bus = EventBus::new();
        let scheduler = EventScheduler::new(bus.clone())
            .with_capacity(4)
            .with_batch_limit(2)
            .with_backoff(Backoff::new(
                Duration::from_millis(1),
                Duration::from_millis(4),
            ))
            .with_max_attempts(3);
        let handled = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&handled);
        let _subscription = bus.subscribe(move |event: ReminderDue| {
            let counter = Arc::clone(&counter);
            async move {
                if event.id.is_multiple_of(7) {
                    Err(EventError::handler("flaky"))
                } else {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            }
        });

        let start = base_time();
        for index in 0..50u64 {
            let result = scheduler.schedule_at(
                ReminderDue { id: index },
                start + Duration::from_millis(index % 5),
            );
            assert!(result.is_ok() || result == Err(SchedulerError::Full { limit: 4 }));
            assert!(scheduler.len() <= 4);
        }
        for step in 0..40u64 {
            let report = scheduler
                .tick(start + Duration::from_millis(step))
                .await
                .expect("tick");
            assert!(report.delivered + report.failed <= 2);
            assert!(scheduler.len() + scheduler.in_flight() <= 4);
        }

        let broker = Arc::new(MemoryBroker::new(4));
        let bus_a = EventBus::new();
        let bus_b = EventBus::new();
        let bridge_a =
            BrokerBridge::new(bus_a.clone(), Arc::clone(&broker), "node-a").with_batch_limit(2);
        let bridge_b =
            BrokerBridge::new(bus_b.clone(), Arc::clone(&broker), "node-b").with_batch_limit(2);
        bridge_a.subscribe_topic("orders").expect("subscribe a");
        bridge_b.subscribe_topic("orders").expect("subscribe b");
        assert!(bridge_b.register::<OrderPlaced>());
        let received_b = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&received_b);
        let _sub_b = bus_b.subscribe(move |_event: OrderPlaced| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        for index in 0..100u64 {
            let _ = bridge_a.publish("orders", OrderPlaced { id: index }).await;
            let _ = bridge_a.receive(2).await.expect("receive a");
            let _ = bridge_b.receive(2).await.expect("receive b");
            assert!(broker.ready_len("node-a") <= 4);
            assert!(broker.ready_len("node-b") <= 4);
            assert!(broker.in_flight_len("node-a") <= 2);
            assert!(broker.in_flight_len("node-b") <= 2);
        }
        for _ in 0..100 {
            let left_a = bridge_a.receive(2).await.expect("drain a").received;
            let left_b = bridge_b.receive(2).await.expect("drain b").received;
            if left_a == 0 && left_b == 0 {
                break;
            }
        }
        assert!(received_b.load(Ordering::SeqCst) > 0);
    });
}

#[test]
fn scheduled_event_readiness_tracks_due_and_retry_time() {
    let now = base_time();
    let mut event = ScheduledEvent::new("x", serde_json::json!({}), now);
    assert!(event.is_ready(now));
    assert!(!event.is_ready(now - Duration::from_secs(1)));
    event.next_attempt_at = Some(now + Duration::from_secs(1));
    assert!(!event.is_ready(now));
    assert_eq!(event.effective_due_at(), now + Duration::from_secs(1));
    assert!(event.is_ready(now + Duration::from_secs(1)));
}
