use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use silent_io::Signal as IoSignal;

const DEFAULT_GRACE: Duration = Duration::from_secs(10);
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone)]
pub struct ShutdownConfig {
    pub grace: Duration,
    pub poll_interval: Duration,
}

impl Default for ShutdownConfig {
    fn default() -> Self {
        Self {
            grace: DEFAULT_GRACE,
            poll_interval: DEFAULT_POLL_INTERVAL,
        }
    }
}

impl ShutdownConfig {
    pub(crate) fn deadline(&self) -> Instant {
        Instant::now()
            .checked_add(self.grace)
            .unwrap_or_else(Instant::now)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownSignal {
    Int,
    Term,
    Both,
}

impl ShutdownSignal {
    fn signals(self) -> &'static [IoSignal] {
        const INT: [IoSignal; 1] = [IoSignal::Interrupt];
        const TERM: [IoSignal; 1] = [IoSignal::Terminate];
        const BOTH: [IoSignal; 2] = [IoSignal::Interrupt, IoSignal::Terminate];
        match self {
            Self::Int => &INT,
            Self::Term => &TERM,
            Self::Both => &BOTH,
        }
    }
}

#[derive(Clone, Default)]
pub struct Shutdown {
    inner: Arc<ShutdownInner>,
}

#[derive(Default)]
struct ShutdownInner {
    triggered: AtomicBool,
    next_waiter: AtomicU64,
    wakers: Mutex<Vec<(u64, Waker)>>,
}

impl fmt::Debug for Shutdown {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Shutdown")
            .field("triggered", &self.is_triggered())
            .finish()
    }
}

impl Shutdown {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trigger(&self) {
        if self.inner.triggered.swap(true, Ordering::AcqRel) {
            return;
        }
        let wakers = std::mem::take(&mut *lock(&self.inner.wakers));
        for (_, waker) in wakers {
            waker.wake();
        }
    }

    pub fn is_triggered(&self) -> bool {
        self.inner.triggered.load(Ordering::Acquire)
    }

    pub fn wait(&self) -> impl Future<Output = ()> {
        ShutdownWait {
            inner: Arc::clone(&self.inner),
            id: self.inner.next_waiter.fetch_add(1, Ordering::Relaxed),
            registered: false,
        }
    }

    pub fn on_signal(&self, signal: ShutdownSignal) -> silent_io::Result<SignalGuard> {
        let shutdown = self.clone();
        let listener = silent_io::SignalListener::new(signal.signals(), move |_| {
            shutdown.trigger();
        })?;
        Ok(SignalGuard {
            _listener: listener,
        })
    }
}

pub struct SignalGuard {
    _listener: silent_io::SignalListener,
}

impl fmt::Debug for SignalGuard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SignalGuard")
    }
}

struct ShutdownWait {
    inner: Arc<ShutdownInner>,
    id: u64,
    registered: bool,
}

impl Future for ShutdownWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if this.inner.triggered.load(Ordering::Acquire) {
            return Poll::Ready(());
        }
        let mut wakers = lock(&this.inner.wakers);
        if this.inner.triggered.load(Ordering::Acquire) {
            return Poll::Ready(());
        }
        if this.registered {
            match wakers.iter_mut().find(|(id, _)| *id == this.id) {
                Some((_, waker)) => {
                    if !waker.will_wake(context.waker()) {
                        *waker = context.waker().clone();
                    }
                }
                None => this.registered = false,
            }
        }
        if !this.registered {
            wakers.push((this.id, context.waker().clone()));
            this.registered = true;
        }
        Poll::Pending
    }
}

impl Drop for ShutdownWait {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        self.registered = false;
        lock(&self.inner.wakers).retain(|(id, _)| *id != self.id);
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerStatsSnapshot {
    pub accepted: u64,
    pub active: usize,
    pub completed: u64,
    pub dropped: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ServerStats {
    inner: Arc<ServerStatsInner>,
}

#[derive(Debug, Default)]
struct ServerStatsInner {
    accepted: AtomicU64,
    active: AtomicUsize,
    completed: AtomicU64,
    dropped: AtomicU64,
}

impl ServerStats {
    pub fn accepted(&self) -> u64 {
        self.inner.accepted.load(Ordering::Relaxed)
    }

    pub fn active(&self) -> usize {
        self.inner.active.load(Ordering::Acquire)
    }

    pub fn completed(&self) -> u64 {
        self.inner.completed.load(Ordering::Relaxed)
    }

    pub fn dropped(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> ServerStatsSnapshot {
        ServerStatsSnapshot {
            accepted: self.accepted(),
            active: self.active(),
            completed: self.completed(),
            dropped: self.dropped(),
        }
    }

    pub(crate) fn connection_started(&self) {
        self.inner.accepted.fetch_add(1, Ordering::Relaxed);
        self.inner.active.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn connection_finished(&self, completed: bool) {
        self.inner.active.fetch_sub(1, Ordering::AcqRel);
        if completed {
            self.inner.completed.fetch_add(1, Ordering::Relaxed);
        } else {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
