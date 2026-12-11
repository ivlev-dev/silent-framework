use std::future::{poll_fn, Future};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use silent_io::{sleep, timeout, Error, Runtime};

fn poll_once<F: Future>(future: &mut std::pin::Pin<Box<F>>) -> Poll<F::Output> {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    future.as_mut().poll(&mut context)
}

#[test]
fn sleep_wakes_approximately_on_time() {
    let runtime = Runtime::new().unwrap();
    let started = Instant::now();
    runtime
        .block_on(sleep(Duration::from_millis(60)))
        .unwrap()
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(50),
        "sleep проснулся слишком рано: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "sleep проснулся слишком поздно: {elapsed:?}"
    );
}

#[test]
fn zero_duration_sleep_completes() {
    let runtime = Runtime::new().unwrap();
    runtime.block_on(sleep(Duration::ZERO)).unwrap().unwrap();
}

#[test]
fn timeout_expires_with_error() {
    let runtime = Runtime::new().unwrap();
    let started = Instant::now();
    let result = runtime
        .block_on(timeout(
            Duration::from_millis(30),
            std::future::pending::<()>(),
        ))
        .unwrap();
    assert!(matches!(result, Err(Error::TimedOut)));
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(20),
        "таймаут сработал слишком рано: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "таймаут сработал слишком поздно: {elapsed:?}"
    );
}

#[test]
fn timeout_returns_inner_value_before_deadline() {
    let runtime = Runtime::new().unwrap();
    let value = runtime
        .block_on(timeout(Duration::from_secs(5), async { 41 + 1 }))
        .unwrap()
        .unwrap();
    assert_eq!(value, 42);
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn timeout_drops_inner_future() {
    let runtime = Runtime::new().unwrap();
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = DropFlag(Arc::clone(&dropped));
    let result = runtime
        .block_on(timeout(Duration::from_millis(20), async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        }))
        .unwrap();
    assert!(matches!(result, Err(Error::TimedOut)));
    assert!(dropped.load(Ordering::SeqCst));
}

#[test]
fn dropped_sleep_cancels_timeout() {
    let runtime = Runtime::new().unwrap();
    let started = Instant::now();
    runtime
        .block_on(async {
            let mut pending = Box::pin(sleep(Duration::from_secs(30)));
            assert!(poll_once(&mut pending).is_pending());
            drop(pending);
            sleep(Duration::from_millis(10)).await?;
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn dropped_sleep_before_first_poll_is_harmless() {
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(async {
            let pending = sleep(Duration::from_secs(30));
            drop(pending);
            sleep(Duration::from_millis(5)).await?;
            Ok::<(), Error>(())
        })
        .unwrap()
        .unwrap();
}

#[test]
fn concurrent_timers_fire_in_order() {
    const TIMERS: usize = 5;
    const STEP: u64 = 20;
    let runtime = Runtime::new().unwrap();
    let order = Arc::new(Mutex::new(Vec::with_capacity(TIMERS)));
    let started = Instant::now();
    let mut handles = Vec::with_capacity(TIMERS);
    for index in 0..TIMERS {
        let order = Arc::clone(&order);
        let delay = Duration::from_millis(STEP * (index as u64 + 1));
        handles.push(runtime.spawn(async move {
            sleep(delay).await.unwrap();
            order.lock().unwrap().push(index);
        }));
    }
    runtime
        .block_on(async move {
            for handle in handles {
                handle.await.unwrap();
            }
        })
        .unwrap();
    let order = order.lock().unwrap();
    let expected: Vec<usize> = (0..TIMERS).collect();
    assert_eq!(*order, expected);
    assert!(started.elapsed() >= Duration::from_millis(STEP * TIMERS as u64));
}

#[derive(Default)]
struct Signal {
    ready: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Signal {
    fn poll_ready(&self, context: &mut Context<'_>) -> bool {
        if self.ready.load(Ordering::SeqCst) {
            return true;
        }
        *self.waker.lock().unwrap() = Some(context.waker().clone());
        self.ready.load(Ordering::SeqCst)
    }

    fn fire(&self) {
        self.ready.store(true, Ordering::SeqCst);
        let waker = self.waker.lock().unwrap().take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

#[test]
fn cross_thread_wake_coexists_with_pending_timer() {
    let runtime = Runtime::new().unwrap();
    let signal = Arc::new(Signal::default());
    let trigger = Arc::clone(&signal);
    let sleeper = runtime.spawn(async move {
        let started = Instant::now();
        sleep(Duration::from_millis(120)).await.unwrap();
        started.elapsed()
    });
    let thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        trigger.fire();
    });
    let slept = runtime
        .block_on(async move {
            poll_fn(|context| {
                if signal.poll_ready(context) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            sleeper.await.unwrap()
        })
        .unwrap();
    thread.join().unwrap();
    assert!(
        slept >= Duration::from_millis(100),
        "таймер проснулся раньше срока: {slept:?}"
    );
}

#[test]
fn timeout_zero_duration_expires() {
    let runtime = Runtime::new().unwrap();
    let result = runtime
        .block_on(timeout(Duration::ZERO, std::future::pending::<()>()))
        .unwrap();
    assert!(matches!(result, Err(Error::TimedOut)));
}
