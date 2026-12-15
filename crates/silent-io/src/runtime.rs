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
use crate::fixed::FixedBuffers;
use crate::op::{Completion, Spec, ZcState};
use crate::provided::BufferPool;
use crate::reactor::Reactor;
use crate::slab::Slab;
use crate::tcp::listener::AcceptSlot;
use crate::tcp::recv::RecvSlot;
use crate::waker::{self, TaskTag, WakeKey, WakeQueue};

const DEFAULT_ENTRIES: u32 = 128;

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

pub(crate) fn wake_task(task: TaskTag) {
    if let Some(true) = with_current(|core| {
        if core.id() == task.runtime {
            core.wake_task(task.key);
            true
        } else {
            false
        }
    }) {
        return;
    }
    let target = LIVE.with(|live| {
        live.borrow().iter().copied().find(|core| {
            // SAFETY: live entries are removed before the owning runtime is freed.
            unsafe { core.as_ref() }.id() == task.runtime
        })
    });
    if let Some(core) = target {
        // SAFETY: same guarantee as above; the pointer stays valid for the call.
        unsafe { core.as_ref() }.wake_task(task.key);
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

pub(crate) fn submit_zc(
    spec: Spec,
    completion: &Rc<Completion>,
    state: &Rc<ZcState>,
    runtime: u64,
) -> Result<usize> {
    with_current(|core| {
        if core.id() == runtime {
            core.submit_zc(spec, completion, state)
        } else {
            Err(Error::NoRuntime)
        }
    })
    .unwrap_or(Err(Error::NoRuntime))
}

pub(crate) fn arm_recv(slot: &Rc<RecvSlot>) -> Result<()> {
    with_current(|core| core.arm_recv(slot)).unwrap_or(Err(Error::NoRuntime))
}

pub(crate) fn recv_pool() -> Option<Rc<BufferPool>> {
    with_current(Core::provided_pool).flatten()
}

pub(crate) fn fixed_pool() -> Option<Rc<FixedBuffers>> {
    with_current(Core::fixed_pool).flatten()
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

    pub fn spawn_detached<F>(&self, future: F)
    where
        F: Future<Output = ()> + 'static,
    {
        self.core.spawn_detached(future);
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

pub fn spawn_detached<F>(future: F)
where
    F: Future<Output = ()> + 'static,
{
    if let Some(core) = CURRENT.with(Cell::get) {
        // SAFETY: the pointer is installed by EnterGuard and stays valid for the callback.
        unsafe { core.as_ref() }.spawn_detached(future);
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
    waker: Option<Waker>,
    queued: bool,
}

type PollTask = (Pin<Box<dyn Future<Output = ()>>>, Waker);

const FRONT_WAKE_LIMIT: u32 = 8;
const STARVATION_INTERVAL: u32 = 8;

struct Scheduler {
    tasks: Slab<TaskEntry>,
    ready: VecDeque<u64>,
    generation: u32,
    wake: Arc<WakeQueue>,
    front_wakes: u32,
    dequeues: u32,
}

impl Scheduler {
    fn new(wake: Arc<WakeQueue>) -> Self {
        Self {
            tasks: Slab::with_capacity(32),
            ready: VecDeque::new(),
            generation: 0,
            wake,
            front_wakes: 0,
            dequeues: 0,
        }
    }

    fn spawn(&mut self, future: Pin<Box<dyn Future<Output = ()>>>) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let index = self.tasks.insert(TaskEntry {
            generation,
            future: Some(future),
            waker: None,
            queued: true,
        });
        let key = ((generation as u64) << 32) | (index as u64 & 0xffff_ffff);
        let waker = waker::create(&self.wake, WakeKey::Task(key));
        if let Some(entry) = self.tasks.get_mut(index) {
            entry.waker = Some(waker);
        }
        self.ready.push_back(key);
        key
    }

    fn put(&mut self, index: usize, future: Pin<Box<dyn Future<Output = ()>>>, waker: Waker) {
        if let Some(entry) = self.tasks.get_mut(index) {
            entry.future = Some(future);
            entry.waker = Some(waker);
        }
    }

    fn push_ready(&mut self, key: u64) {
        let index = (key & 0xffff_ffff) as usize;
        let generation = (key >> 32) as u32;
        let Some(entry) = self.tasks.get_mut(index) else {
            return;
        };
        if entry.generation != generation || entry.queued {
            return;
        }
        entry.queued = true;
        if self.front_wakes < FRONT_WAKE_LIMIT {
            self.front_wakes += 1;
            self.ready.push_front(key);
        } else {
            self.front_wakes = 0;
            self.ready.push_back(key);
        }
    }

    fn next_ready(&mut self) -> Option<u64> {
        if self.ready.is_empty() {
            return None;
        }
        self.dequeues = self.dequeues.wrapping_add(1);
        if self.dequeues >= STARVATION_INTERVAL {
            self.dequeues = 0;
            self.ready.pop_back()
        } else {
            self.ready.pop_front()
        }
    }

    fn take_ready(&mut self) -> Option<(u64, PollTask)> {
        while let Some(key) = self.next_ready() {
            let index = (key & 0xffff_ffff) as usize;
            let generation = (key >> 32) as u32;
            let Some(entry) = self.tasks.get_mut(index) else {
                continue;
            };
            if entry.generation != generation {
                continue;
            }
            entry.queued = false;
            let Some(future) = entry.future.take() else {
                continue;
            };
            let Some(waker) = entry.waker.take() else {
                entry.future = Some(future);
                continue;
            };
            return Some((key, (future, waker)));
        }
        None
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
    local_ready: RefCell<Vec<WakeKey>>,
    main_ready: Cell<bool>,
    main_waker: Waker,
    provided: RefCell<Option<Rc<BufferPool>>>,
    provided_failed: Cell<bool>,
    fixed: RefCell<Option<Rc<FixedBuffers>>>,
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
            sched: RefCell::new(Scheduler::new(Arc::clone(&wake))),
            wake,
            local_ready: RefCell::new(Vec::with_capacity(64)),
            main_ready: Cell::new(true),
            main_waker,
            provided: RefCell::new(None),
            provided_failed: Cell::new(false),
            fixed: RefCell::new(None),
        })
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    fn provided_pool(&self) -> Option<Rc<BufferPool>> {
        if let Some(pool) = self.provided.borrow().as_ref() {
            return Some(Rc::clone(pool));
        }
        if self.provided_failed.get() {
            return None;
        }
        match self.reactor.borrow().create_buffer_pool() {
            Ok(pool) => {
                *self.provided.borrow_mut() = Some(Rc::clone(&pool));
                Some(pool)
            }
            Err(_) => {
                self.provided_failed.set(true);
                None
            }
        }
    }

    fn fixed_pool(&self) -> Option<Rc<FixedBuffers>> {
        if let Some(pool) = self.fixed.borrow().as_ref() {
            if pool.is_registered() {
                return Some(Rc::clone(pool));
            }
            return None;
        }
        let pool = self.reactor.borrow().create_fixed_buffers();
        let registered = pool.is_registered();
        *self.fixed.borrow_mut() = Some(Rc::clone(&pool));
        registered.then_some(pool)
    }

    fn arm_recv(&self, slot: &Rc<RecvSlot>) -> Result<()> {
        self.reactor.borrow_mut().arm_recv(slot);
        Ok(())
    }

    pub(crate) fn submit_zc(
        &self,
        spec: Spec,
        completion: &Rc<Completion>,
        state: &Rc<ZcState>,
    ) -> Result<usize> {
        self.reactor.borrow_mut().submit_zc(spec, completion, state)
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
        self.pump();
        loop {
            if self.main_ready.replace(false) {
                if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                    return Ok(output);
                }
            }
            self.run_tasks();
            self.pump();
            if self.main_ready.get() || self.has_ready_tasks() {
                continue;
            }
            self.wait()?;
            self.reap();
            self.pump();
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
        self.sched.borrow_mut().spawn(Box::pin(task));
        JoinHandle { state }
    }

    fn spawn_detached<F>(&self, future: F)
    where
        F: Future<Output = ()> + 'static,
    {
        self.sched.borrow_mut().spawn(Box::pin(future));
    }

    fn wake_task(&self, key: u64) {
        self.sched.borrow_mut().push_ready(key);
    }

    fn shutdown(&self) {
        waker::discard_local(&self.wake);
        let tasks = self.sched.borrow_mut().drain();
        drop(tasks);
        self.wake.close();
        self.reactor.borrow_mut().clear();
    }

    fn pump(&self) {
        if !waker::has_local_pending() && !self.wake.has_pending() {
            return;
        }
        let mut local = self.local_ready.borrow_mut();
        local.clear();
        waker::drain_local(&self.wake, &mut local);
        self.wake.drain_into(&mut local);
        for &key in local.iter() {
            match key {
                WakeKey::Main => self.main_ready.set(true),
                WakeKey::Task(key) => self.sched.borrow_mut().push_ready(key),
            }
        }
    }

    fn has_ready_tasks(&self) -> bool {
        !self.sched.borrow().ready.is_empty()
    }

    fn reap(&self) {
        self.reactor.borrow_mut().reap();
        self.pump_buffer_waiters();
    }

    fn pump_buffer_waiters(&self) {
        let waiters = {
            let provided = self.provided.borrow();
            let Some(pool) = provided.as_ref() else {
                return;
            };
            pool.take_waiters()
        };
        if waiters.is_empty() {
            return;
        }
        let mut reactor = self.reactor.borrow_mut();
        for slot in waiters {
            reactor.arm_recv(&slot);
        }
    }

    fn wait(&self) -> Result<()> {
        let mut reactor = self.reactor.borrow_mut();
        reactor.ensure_wake_armed()?;
        reactor.wait(1)
    }

    fn run_tasks(&self) {
        loop {
            let Some((key, (mut future, waker))) = self.sched.borrow_mut().take_ready() else {
                return;
            };
            let index = (key & 0xffff_ffff) as usize;
            let mut context = Context::from_waker(&waker);
            let done = {
                let _task = waker::TaskTagGuard::enter(TaskTag {
                    runtime: self.id,
                    key,
                });
                future.as_mut().poll(&mut context).is_ready()
            };
            if done {
                self.sched.borrow_mut().remove(index);
                drop(future);
                drop(waker);
            } else {
                self.sched.borrow_mut().put(index, future, waker);
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scheduler() -> Scheduler {
        Scheduler::new(WakeQueue::new().expect("wake queue"))
    }

    fn index(key: u64) -> usize {
        (key & 0xffff_ffff) as usize
    }

    fn park_all(scheduler: &mut Scheduler, count: usize) -> Vec<u64> {
        let keys: Vec<u64> = (0..count)
            .map(|_| scheduler.spawn(Box::pin(async {})))
            .collect();
        for _ in 0..count {
            let (key, (future, waker)) = scheduler.take_ready().expect("spawned task");
            scheduler.put(index(key), future, waker);
        }
        assert!(scheduler.take_ready().is_none());
        keys
    }

    #[test]
    fn wake_moves_task_ahead_of_fifo_backlog() {
        let mut scheduler = scheduler();
        let keys = park_all(&mut scheduler, 3);
        scheduler.push_ready(keys[0]);
        scheduler.push_ready(keys[1]);
        let (first, _) = scheduler.take_ready().expect("first task");
        let (second, _) = scheduler.take_ready().expect("second task");
        assert_eq!(first, keys[1]);
        assert_eq!(second, keys[0]);
    }

    #[test]
    fn repeated_wakes_do_not_starve_older_task() {
        let mut scheduler = scheduler();
        let keys = park_all(&mut scheduler, 12);
        let target = keys[0];
        for key in &keys {
            scheduler.push_ready(*key);
        }
        let mut steps = 0usize;
        loop {
            let (key, (future, waker)) = scheduler.take_ready().expect("ready task");
            steps += 1;
            if key == target {
                break;
            }
            scheduler.put(index(key), future, waker);
            scheduler.push_ready(key);
            assert!(steps < 128, "целевая задача не была запланирована");
        }
    }
}
