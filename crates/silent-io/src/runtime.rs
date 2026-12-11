use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::os::fd::RawFd;
use std::pin::{pin, Pin};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::error::{Error, Result};
use crate::op::{Completion, Spec};
use crate::reactor::Reactor;
use crate::slab::Slab;
use crate::tcp::listener::AcceptSlot;
use crate::waker::{self, WakeKey, WakeQueue};

const DEFAULT_ENTRIES: u32 = 256;

thread_local! {
    static CURRENT: Cell<Option<NonNull<Core>>> = const { Cell::new(None) };
    static LIVE: RefCell<Vec<NonNull<Core>>> = const { RefCell::new(Vec::new()) };
}

static NEXT_RUNTIME_ID: AtomicU64 = AtomicU64::new(1);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn with_current<R>(f: impl FnOnce(&Core) -> R) -> Option<R> {
    CURRENT.with(|current| {
        let pointer = current.get()?;
        // SAFETY: the pointer is installed by EnterGuard and stays valid until the guard is dropped
        // on the same thread, so it cannot dangle inside this callback.
        Some(f(unsafe { pointer.as_ref() }))
    })
}

pub(crate) fn cancel_op(runtime: u64, id: usize) {
    let target = LIVE.with(|live| {
        live.borrow().iter().copied().find(|core| {
            // SAFETY: live entries are removed before the owning runtime is freed.
            unsafe { core.as_ref() }.id() == runtime
        })
    });
    if let Some(core) = target {
        // SAFETY: same guarantee as above; the pointer stays valid for the call.
        unsafe { core.as_ref() }.cancel(id);
    }
}

pub(crate) fn submit_request(
    spec: Spec,
    completion: &Rc<Completion>,
    runtime: u64,
) -> Result<usize> {
    with_current(|core| {
        if core.id() == runtime {
            core.submit_request(spec, completion)
        } else {
            Err(Error::NoRuntime)
        }
    })
    .unwrap_or(Err(Error::NoRuntime))
}

pub(crate) fn submit_poll(
    fd: RawFd,
    mask: u32,
    completion: &Rc<Completion>,
    runtime: u64,
) -> Result<usize> {
    with_current(|core| {
        if core.id() == runtime {
            core.submit_poll(fd, mask, completion)
        } else {
            Err(Error::NoRuntime)
        }
    })
    .unwrap_or(Err(Error::NoRuntime))
}

pub struct Runtime {
    core: Rc<Core>,
}

impl Runtime {
    pub fn new() -> Result<Self> {
        Self::with_capacity(DEFAULT_ENTRIES)
    }

    pub fn with_capacity(entries: u32) -> Result<Self> {
        if entries == 0 {
            return Err(Error::InvalidInput(
                "размер очереди io_uring не может быть нулевым",
            ));
        }
        let core = Rc::new(Core::new(entries)?);
        core.register();
        Ok(Self { core })
    }

    pub fn block_on<F: Future>(&self, future: F) -> Result<F::Output> {
        self.core.block_on(future)
    }

    pub fn spawn<F, T>(&self, future: F) -> JoinHandle<T>
    where
        F: Future<Output = T> + 'static,
        T: 'static,
    {
        self.core.spawn(future)
    }

    pub fn id(&self) -> u64 {
        self.core.id()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _enter = EnterGuard::new(&self.core);
        self.core.shutdown();
        self.core.unregister();
    }
}

pub fn block_on<F: Future>(future: F) -> Result<F::Output> {
    Runtime::new()?.block_on(future)
}

pub fn spawn<F, T>(future: F) -> JoinHandle<T>
where
    F: Future<Output = T> + 'static,
    T: 'static,
{
    match with_current(|core| core.spawn(future)) {
        Some(handle) => handle,
        None => JoinHandle::cancelled(),
    }
}

pub struct JoinHandle<T> {
    state: Arc<Mutex<JoinState<T>>>,
}

struct JoinState<T> {
    value: Option<T>,
    waker: Option<Waker>,
    completed: bool,
    cancelled: bool,
}

impl<T> JoinHandle<T> {
    fn cancelled() -> Self {
        Self {
            state: Arc::new(Mutex::new(JoinState {
                value: None,
                waker: None,
                completed: false,
                cancelled: true,
            })),
        }
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = Result<T>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        {
            let mut state = lock(&self.state);
            if let Some(value) = state.value.take() {
                return Poll::Ready(Ok(value));
            }
            if state.cancelled {
                return Poll::Ready(Err(Error::TaskCancelled));
            }
            match &state.waker {
                Some(existing) if existing.will_wake(context.waker()) => {}
                _ => state.waker = Some(context.waker().clone()),
            }
        }
        let mut state = lock(&self.state);
        if let Some(value) = state.value.take() {
            return Poll::Ready(Ok(value));
        }
        if state.cancelled {
            return Poll::Ready(Err(Error::TaskCancelled));
        }
        Poll::Pending
    }
}

impl<T> std::fmt::Debug for JoinHandle<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JoinHandle")
    }
}

struct TaskGuard<T> {
    state: Arc<Mutex<JoinState<T>>>,
}

impl<T> TaskGuard<T> {
    fn complete(self, value: T) {
        let waker = {
            let mut state = lock(&self.state);
            state.completed = true;
            state.value = Some(value);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<T> Drop for TaskGuard<T> {
    fn drop(&mut self) {
        let waker = {
            let mut state = lock(&self.state);
            if state.completed {
                None
            } else {
                state.cancelled = true;
                state.waker.take()
            }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

struct TaskEntry {
    generation: u32,
    future: Option<Pin<Box<dyn Future<Output = ()>>>>,
}

struct Scheduler {
    tasks: Slab<TaskEntry>,
    ready: VecDeque<u64>,
    generation: u32,
}

impl Scheduler {
    fn new() -> Self {
        Self {
            tasks: Slab::with_capacity(32),
            ready: VecDeque::new(),
            generation: 0,
        }
    }

    fn spawn(&mut self, future: Pin<Box<dyn Future<Output = ()>>>) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        let index = self.tasks.insert(TaskEntry {
            generation: self.generation,
            future: Some(future),
        });
        ((self.generation as u64) << 32) | (index as u64 & 0xffff_ffff)
    }

    fn take(&mut self, index: usize, generation: u32) -> Option<Pin<Box<dyn Future<Output = ()>>>> {
        let entry = self.tasks.get_mut(index)?;
        if entry.generation != generation {
            return None;
        }
        entry.future.take()
    }

    fn put(&mut self, index: usize, future: Pin<Box<dyn Future<Output = ()>>>) {
        if let Some(entry) = self.tasks.get_mut(index) {
            entry.future = Some(future);
        }
    }

    fn remove(&mut self, index: usize) {
        self.tasks.remove(index);
    }

    fn drain(&mut self) -> Vec<Pin<Box<dyn Future<Output = ()>>>> {
        let mut futures = Vec::new();
        for entry in self.tasks.iter_mut() {
            if let Some(future) = entry.future.take() {
                futures.push(future);
            }
        }
        futures
    }
}

pub(crate) struct Core {
    id: u64,
    reactor: RefCell<Reactor>,
    sched: RefCell<Scheduler>,
    wake: Arc<WakeQueue>,
    main_ready: Cell<bool>,
    main_waker: Waker,
}

impl Core {
    fn new(entries: u32) -> Result<Self> {
        let wake = WakeQueue::new()?;
        let id = NEXT_RUNTIME_ID.fetch_add(1, Ordering::Relaxed);
        let reactor = Reactor::new(entries, Arc::clone(&wake), id)?;
        let main_waker = waker::create(&wake, WakeKey::Main);
        Ok(Self {
            id,
            reactor: RefCell::new(reactor),
            sched: RefCell::new(Scheduler::new()),
            wake,
            main_ready: Cell::new(true),
            main_waker,
        })
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    fn register(&self) {
        LIVE.with(|live| live.borrow_mut().push(NonNull::from(self)));
    }

    fn unregister(&self) {
        let pointer = NonNull::from(self);
        LIVE.with(|live| live.borrow_mut().retain(|entry| *entry != pointer));
    }

    pub(crate) fn submit_request(&self, spec: Spec, completion: &Rc<Completion>) -> Result<usize> {
        self.reactor.borrow_mut().submit_request(spec, completion)
    }

    pub(crate) fn submit_poll(
        &self,
        fd: RawFd,
        mask: u32,
        completion: &Rc<Completion>,
    ) -> Result<usize> {
        self.reactor.borrow_mut().submit_poll(fd, mask, completion)
    }

    pub(crate) fn cancel(&self, id: usize) {
        self.reactor.borrow_mut().cancel(id);
    }

    pub(crate) fn arm_accept(&self, slot: &Arc<AcceptSlot>) -> Result<()> {
        self.reactor.borrow_mut().arm_accept(slot)
    }

    fn block_on<F: Future>(&self, future: F) -> Result<F::Output> {
        let _enter = EnterGuard::new(self);
        let _loop = LoopGuard::new(&self.wake);
        let mut future = pin!(future);
        let mut context = Context::from_waker(&self.main_waker);
        self.main_ready.set(true);
        loop {
            self.pump();
            if self.main_ready.replace(false) {
                if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                    return Ok(output);
                }
            }
            self.run_tasks();
            self.reap();
            self.pump();
            if self.main_ready.get() || self.has_ready_tasks() {
                continue;
            }
            self.wait()?;
        }
    }

    fn spawn<F, T>(&self, future: F) -> JoinHandle<T>
    where
        F: Future<Output = T> + 'static,
        T: 'static,
    {
        let state = Arc::new(Mutex::new(JoinState::<T> {
            value: None,
            waker: None,
            completed: false,
            cancelled: false,
        }));
        let guard = TaskGuard {
            state: Arc::clone(&state),
        };
        let task = async move {
            let output = future.await;
            guard.complete(output);
        };
        let key = self.sched.borrow_mut().spawn(Box::pin(task));
        self.sched.borrow_mut().ready.push_back(key);
        JoinHandle { state }
    }

    fn shutdown(&self) {
        let tasks = self.sched.borrow_mut().drain();
        drop(tasks);
        self.wake.close();
        self.reactor.borrow_mut().clear();
    }

    fn pump(&self) {
        for key in self.wake.drain() {
            match key {
                WakeKey::Main => self.main_ready.set(true),
                WakeKey::Task(key) => self.sched.borrow_mut().ready.push_back(key),
            }
        }
    }

    fn has_ready_tasks(&self) -> bool {
        !self.sched.borrow().ready.is_empty()
    }

    fn reap(&self) {
        self.reactor.borrow_mut().reap();
    }

    fn wait(&self) -> Result<()> {
        let mut reactor = self.reactor.borrow_mut();
        reactor.ensure_wake_armed()?;
        reactor.wait(1)
    }

    fn run_tasks(&self) {
        loop {
            let Some(key) = self.sched.borrow_mut().ready.pop_front() else {
                return;
            };
            self.poll_task(key);
        }
    }

    fn poll_task(&self, key: u64) {
        let index = (key & 0xffff_ffff) as usize;
        let generation = (key >> 32) as u32;
        let Some(mut future) = self.sched.borrow_mut().take(index, generation) else {
            return;
        };
        let waker = waker::create(&self.wake, WakeKey::Task(key));
        let mut context = Context::from_waker(&waker);
        let done = future.as_mut().poll(&mut context).is_ready();
        drop(waker);
        if done {
            self.sched.borrow_mut().remove(index);
            drop(future);
        } else {
            self.sched.borrow_mut().put(index, future);
        }
    }
}

struct LoopGuard<'a> {
    wake: &'a WakeQueue,
}

impl<'a> LoopGuard<'a> {
    fn new(wake: &'a WakeQueue) -> Self {
        wake.set_in_loop(true);
        Self { wake }
    }
}

impl Drop for LoopGuard<'_> {
    fn drop(&mut self) {
        self.wake.set_in_loop(false);
    }
}

struct EnterGuard<'a> {
    previous: Option<NonNull<Core>>,
    _core: &'a Core,
}

impl<'a> EnterGuard<'a> {
    fn new(core: &'a Core) -> Self {
        let previous = CURRENT.with(|current| current.replace(Some(NonNull::from(core))));
        Self {
            previous,
            _core: core,
        }
    }
}

impl Drop for EnterGuard<'_> {
    fn drop(&mut self) {
        CURRENT.with(|current| current.set(self.previous));
    }
}
