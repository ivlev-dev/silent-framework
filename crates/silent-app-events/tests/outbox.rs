use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use silent_app_events::{
    Backoff, DispatchReport, Event, EventBus, EventEnvelope, EventError, MemoryOutbox, Outbox,
    OutboxError, OutboxRecord, PersistentBus,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OrderPlaced {
    id: u64,
    amount: u64,
}

impl Event for OrderPlaced {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InvoiceIssued {
    order_id: u64,
}

impl Event for InvoiceIssued {}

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

fn payload_order(id: u64, amount: u64) -> serde_json::Value {
    serde_json::json!({ "id": id, "amount": amount })
}

#[test]
fn memory_outbox_assigns_ids_and_honours_pending_limit() {
    block_on(async {
        let outbox = MemoryOutbox::new(8);
        assert!(outbox
            .append(OutboxRecord::new("a", payload_order(1, 10)))
            .await
            .is_ok());
        assert!(outbox
            .append(OutboxRecord::new("b", payload_order(2, 20)))
            .await
            .is_ok());
        assert!(outbox
            .append(OutboxRecord::new("c", payload_order(3, 30)))
            .await
            .is_ok());
        assert_eq!(outbox.len(), 3);

        let pending = match outbox.pending(2).await {
            Ok(records) => records,
            Err(error) => panic!("pending failed: {error}"),
        };
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].id, 1);
        assert_eq!(pending[0].name, "a");
        assert_eq!(pending[1].id, 2);
        assert_eq!(pending[1].attempts, 0);
        assert_eq!(pending[1].last_error, None);
    });
}

#[test]
fn memory_outbox_mark_delivered_removes_the_record() {
    block_on(async {
        let outbox = MemoryOutbox::new(8);
        assert!(outbox
            .append(OutboxRecord::new("a", payload_order(1, 10)))
            .await
            .is_ok());
        assert!(outbox
            .append(OutboxRecord::new("b", payload_order(2, 20)))
            .await
            .is_ok());

        assert!(outbox.mark_delivered(1).await.is_ok());
        let pending = match outbox.pending(10).await {
            Ok(records) => records,
            Err(error) => panic!("pending failed: {error}"),
        };
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, 2);
        assert_eq!(
            outbox.mark_delivered(999).await,
            Err(OutboxError::NotFound { id: 999 })
        );
    });
}

#[test]
fn memory_outbox_mark_failed_records_retry_metadata() {
    block_on(async {
        let outbox = MemoryOutbox::new(8).with_backoff(Backoff::new(
            Duration::from_millis(100),
            Duration::from_millis(400),
        ));
        assert!(outbox
            .append(OutboxRecord::new("a", payload_order(1, 10)))
            .await
            .is_ok());

        assert!(outbox.mark_failed(1, "handler exploded").await.is_ok());
        let record = match outbox.get(1) {
            Some(record) => record,
            None => panic!("record disappeared"),
        };
        assert_eq!(record.attempts, 1);
        assert_eq!(record.last_error.as_deref(), Some("handler exploded"));
        assert!(record.next_attempt_at.is_some());

        let pending = match outbox.pending(10).await {
            Ok(records) => records,
            Err(error) => panic!("pending failed: {error}"),
        };
        assert!(pending.is_empty());
        assert_eq!(
            outbox.mark_failed(999, "missing").await,
            Err(OutboxError::NotFound { id: 999 })
        );
    });
}

#[test]
fn memory_outbox_retries_after_backoff_elapses() {
    block_on(async {
        let outbox = MemoryOutbox::new(8).with_backoff(Backoff::new(
            Duration::from_millis(10),
            Duration::from_millis(20),
        ));
        assert!(outbox
            .append(OutboxRecord::new("a", payload_order(1, 10)))
            .await
            .is_ok());
        assert!(outbox.mark_failed(1, "temporary").await.is_ok());

        thread::sleep(Duration::from_millis(30));
        let pending = match outbox.pending(10).await {
            Ok(records) => records,
            Err(error) => panic!("pending failed: {error}"),
        };
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].attempts, 1);

        assert!(outbox.mark_failed(1, "temporary again").await.is_ok());
        let record = match outbox.get(1) {
            Some(record) => record,
            None => panic!("record disappeared"),
        };
        assert_eq!(record.attempts, 2);
        assert_eq!(record.last_error.as_deref(), Some("temporary again"));
    });
}

#[test]
fn memory_outbox_enforces_capacity() {
    block_on(async {
        let outbox = MemoryOutbox::new(1);
        assert!(outbox
            .append(OutboxRecord::new("a", payload_order(1, 10)))
            .await
            .is_ok());
        assert_eq!(
            outbox
                .append(OutboxRecord::new("b", payload_order(2, 20)))
                .await,
            Err(OutboxError::Full { limit: 1 })
        );
    });
}

#[test]
fn record_readiness_tracks_next_attempt() {
    let ready = OutboxRecord::new("a", payload_order(1, 10));
    let now = std::time::SystemTime::now();
    assert!(ready.is_ready(now));

    let mut delayed = ready;
    delayed.next_attempt_at = now.checked_add(Duration::from_secs(60));
    assert!(!delayed.is_ready(now));
}

#[test]
fn persistent_bus_persists_and_delivers() {
    block_on(async {
        let outbox = Arc::new(MemoryOutbox::new(16));
        let bus = EventBus::new();
        let persistent = PersistentBus::from_shared(bus.clone(), Arc::clone(&outbox));
        assert!(persistent.register::<OrderPlaced>());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let entries = Arc::clone(&seen);
        let _subscription = bus.subscribe(move |event: OrderPlaced| {
            let entries = Arc::clone(&entries);
            async move {
                lock(&entries).push((event.id, event.amount));
                Ok(())
            }
        });

        let report = match persistent.publish(OrderPlaced { id: 1, amount: 100 }).await {
            Ok(report) => report,
            Err(error) => panic!("publish failed: {error}"),
        };
        assert_eq!(
            report,
            DispatchReport {
                delivered: 1,
                failed: 0,
                errors: Vec::new(),
            }
        );
        assert_eq!(*lock(&seen), vec![(1, 100)]);
        assert!(outbox.is_empty());
    });
}

#[test]
fn persistent_bus_retries_after_handler_failure() {
    block_on(async {
        let outbox = Arc::new(MemoryOutbox::new(16));
        let bus = EventBus::new();
        let persistent = PersistentBus::from_shared(bus.clone(), Arc::clone(&outbox));
        assert!(persistent.register::<OrderPlaced>());

        let failing = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::clone(&failing);
        let counter = Arc::clone(&calls);
        let _subscription = bus.subscribe(move |_event: OrderPlaced| {
            let fail = Arc::clone(&fail);
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                if fail.load(Ordering::SeqCst) {
                    Err(EventError::handler("downstream is down"))
                } else {
                    Ok(())
                }
            }
        });

        let report = match persistent.publish(OrderPlaced { id: 1, amount: 10 }).await {
            Ok(report) => report,
            Err(error) => panic!("publish failed: {error}"),
        };
        assert_eq!(report.delivered, 0);
        assert_eq!(report.failed, 1);
        assert_eq!(outbox.len(), 1);
        let record = match outbox.pending(1).await {
            Ok(mut records) => records.pop(),
            Err(error) => panic!("pending failed: {error}"),
        };
        let record = match record {
            Some(record) => record,
            None => panic!("record should stay pending"),
        };
        assert_eq!(record.attempts, 1);
        assert!(record
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("downstream is down")));

        failing.store(false, Ordering::SeqCst);
        let retry = match persistent.dispatch_pending().await {
            Ok(report) => report,
            Err(error) => panic!("dispatch failed: {error}"),
        };
        assert_eq!(retry.delivered, 1);
        assert_eq!(retry.failed, 0);
        assert!(outbox.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn persistent_bus_replays_records_surviving_a_crash() {
    block_on(async {
        let outbox = Arc::new(MemoryOutbox::new(16));
        assert!(outbox
            .append(OutboxRecord::new(
                std::any::type_name::<OrderPlaced>(),
                payload_order(42, 420),
            ))
            .await
            .is_ok());
        let created_at = match outbox.get(1) {
            Some(record) => record.created_at,
            None => panic!("record disappeared"),
        };
        assert!(outbox.mark_failed(1, "previous process died").await.is_ok());

        let bus = EventBus::new();
        let persistent = PersistentBus::from_shared(bus.clone(), Arc::clone(&outbox));
        assert!(persistent.register::<OrderPlaced>());

        let attempts = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&attempts);
        let _subscription = bus.subscribe_meta(move |envelope: EventEnvelope<OrderPlaced>| {
            let seen = Arc::clone(&seen);
            async move {
                lock(&seen).push((
                    envelope.event().id,
                    envelope.attempts(),
                    envelope.timestamp(),
                ));
                Ok(())
            }
        });

        let report = match persistent.dispatch_pending().await {
            Ok(report) => report,
            Err(error) => panic!("dispatch failed: {error}"),
        };
        assert_eq!(report.delivered, 1);
        assert_eq!(*lock(&attempts), vec![(42, 1, created_at)]);
        assert!(outbox.is_empty());
    });
}

#[test]
fn persistent_bus_marks_unknown_routes_as_failed() {
    block_on(async {
        let outbox = Arc::new(MemoryOutbox::new(16));
        let persistent = PersistentBus::from_shared(EventBus::new(), Arc::clone(&outbox));
        assert!(outbox
            .append(OutboxRecord::new("unknown.event", payload_order(1, 10)))
            .await
            .is_ok());

        let report = match persistent.dispatch_pending().await {
            Ok(report) => report,
            Err(error) => panic!("dispatch failed: {error}"),
        };
        assert_eq!(report.delivered, 0);
        assert_eq!(report.failed, 1);
        assert!(matches!(
            report.errors.as_slice(),
            [EventError::Outbox { .. }]
        ));
        let record = match outbox.get(1) {
            Some(record) => record,
            None => panic!("record disappeared"),
        };
        assert_eq!(record.attempts, 1);
        assert_eq!(
            record.last_error.as_deref(),
            Some("no route registered for event")
        );
    });
}

struct RejectingOutbox;

impl Outbox for RejectingOutbox {
    async fn append(&self, _record: OutboxRecord) -> Result<(), OutboxError> {
        Err(OutboxError::backend("disk is offline"))
    }

    async fn pending(&self, _limit: usize) -> Result<Vec<OutboxRecord>, OutboxError> {
        Ok(Vec::new())
    }

    async fn mark_delivered(&self, _id: u64) -> Result<(), OutboxError> {
        Ok(())
    }

    async fn mark_failed(&self, _id: u64, _error: &str) -> Result<(), OutboxError> {
        Ok(())
    }
}

#[test]
fn persistent_bus_reports_outbox_append_failures() {
    block_on(async {
        let bus = EventBus::new();
        let persistent = PersistentBus::new(bus.clone(), RejectingOutbox);
        assert!(persistent.register::<OrderPlaced>());

        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let _subscription = bus.subscribe(move |_event: OrderPlaced| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });

        let result = persistent.publish(OrderPlaced { id: 1, amount: 10 }).await;
        assert!(matches!(
            result,
            Err(EventError::Outbox { ref message })
                if message.contains("disk is offline")
        ));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn persistent_bus_publish_survives_concurrent_dispatch() {
    let outbox = Arc::new(MemoryOutbox::new(1024));
    let bus = EventBus::new();
    let persistent = Arc::new(PersistentBus::from_shared(bus.clone(), Arc::clone(&outbox)));
    assert!(persistent.register::<InvoiceIssued>());

    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    let _subscription = bus.subscribe(move |_event: InvoiceIssued| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });

    let mut handles = Vec::new();
    for thread_id in 0..4u64 {
        let persistent = Arc::clone(&persistent);
        handles.push(thread::spawn(move || {
            for index in 0..10u64 {
                let event = InvoiceIssued {
                    order_id: thread_id * 10 + index,
                };
                assert!(block_on(persistent.publish(event)).is_ok());
            }
        }));
    }
    for handle in handles {
        assert!(handle.join().is_ok());
    }

    assert!(outbox.is_empty());
    assert!(count.load(Ordering::SeqCst) >= 40);
}

#[test]
fn memory_outbox_assigns_unique_ids_under_concurrent_append() {
    let outbox = Arc::new(MemoryOutbox::new(1024));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let outbox = Arc::clone(&outbox);
        handles.push(thread::spawn(move || {
            block_on(async {
                for index in 0..25u64 {
                    assert!(outbox
                        .append(OutboxRecord::new("event", payload_order(index, index)))
                        .await
                        .is_ok());
                }
            });
        }));
    }
    for handle in handles {
        assert!(handle.join().is_ok());
    }

    let mut ids = match block_on(outbox.pending(1000)) {
        Ok(records) => records
            .into_iter()
            .map(|record| record.id)
            .collect::<Vec<_>>(),
        Err(error) => panic!("pending failed: {error}"),
    };
    ids.sort_unstable();
    assert_eq!(ids, (1..=100).collect::<Vec<_>>());
}
