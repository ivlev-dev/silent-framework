use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Wake, Waker};
use std::thread::{self, ThreadId};

thread_local! {
    static LOCAL_WAKES: RefCell<Vec<(usize, WakeKey)>> = const { RefCell::new(Vec::new()) };
    static LOCAL_PENDING: Cell<usize> = const { Cell::new(0) };
    static THREAD_ID: ThreadId = thread::current().id();
    static CURRENT_TASK: Cell<Option<TaskTag>> = const { Cell::new(None) };
}

fn current_thread_id() -> ThreadId {
    THREAD_ID.with(|id| *id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeKey {
    Main,
    Task(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TaskTag {
    pub(crate) runtime: u64,
    pub(crate) key: u64,
}

pub(crate) fn current_task() -> Option<TaskTag> {
    CURRENT_TASK.with(Cell::get)
}

pub(crate) struct TaskTagGuard {
    previous: Option<TaskTag>,
}

impl TaskTagGuard {
    pub(crate) fn enter(tag: TaskTag) -> Self {
        let previous = CURRENT_TASK.with(|current| current.replace(Some(tag)));
        Self { previous }
    }
}

impl Drop for TaskTagGuard {
    fn drop(&mut self) {
        CURRENT_TASK.with(|current| current.set(self.previous));
    }
}

pub(crate) enum WakeTarget {
    Idle,
    Direct(Waker),
    Task(TaskTag),
}

impl WakeTarget {
    pub(crate) const fn idle() -> Self {
        Self::Idle
    }

    pub(crate) fn store(&mut self, waker: &Waker) {
        match current_task() {
            Some(task) => {
                if !matches!(self, Self::Task(existing) if *existing == task) {
                    *self = Self::Task(task);
                }
            }
            None => match self {
                Self::Direct(existing) if existing.will_wake(waker) => {}
                _ => *self = Self::Direct(waker.clone()),
            },
        }
    }

    pub(crate) fn wake(self) {
        match self {
            Self::Idle => {}
            Self::Direct(waker) => waker.wake(),
            Self::Task(task) => crate::runtime::wake_task(task),
        }
    }
}

pub(crate) struct WakeQueue {
    fd: OwnedFd,
    queue: Mutex<VecDeque<WakeKey>>,
    pending: AtomicUsize,
    closed: AtomicBool,
    in_loop: AtomicBool,
    owner: ThreadId,
}

impl WakeQueue {
    pub(crate) fn new() -> io::Result<Arc<Self>> {
        let fd = create_eventfd()?;
        Ok(Arc::new(Self {
            fd,
            queue: Mutex::new(VecDeque::new()),
            pending: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            in_loop: AtomicBool::new(false),
            owner: thread::current().id(),
        }))
    }

    pub(crate) fn set_in_loop(&self, value: bool) {
        self.in_loop.store(value, Ordering::Release);
    }

    pub(crate) fn is_local(&self) -> bool {
        self.in_loop.load(Ordering::Acquire) && current_thread_id() == self.owner
    }

    pub(crate) fn identity(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub(crate) fn wake(&self, key: WakeKey) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        {
            let mut queue = lock(&self.queue);
            queue.push_back(key);
        }
        self.pending.fetch_add(1, Ordering::Relaxed);
        if self.in_loop.load(Ordering::Acquire) && current_thread_id() == self.owner {
            return;
        }
        signal(self.fd.as_raw_fd());
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire) != 0
    }

    pub(crate) fn drain_into(&self, output: &mut Vec<WakeKey>) {
        if self.pending.load(Ordering::Acquire) == 0 {
            return;
        }
        if self.pending.swap(0, Ordering::AcqRel) == 0 {
            return;
        }
        let mut queue = lock(&self.queue);
        output.extend(queue.drain(..));
    }

    pub(crate) fn drain_eventfd(&self) -> io::Result<()> {
        let mut buffer = [0u8; 8];
        loop {
            // SAFETY: buffer is a valid 8-byte writable region and fd is an owned eventfd.
            let read = unsafe { libc::read(self.fd.as_raw_fd(), buffer.as_mut_ptr().cast(), 8) };
            if read == 8 {
                continue;
            }
            if read < 0 {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EAGAIN) => return Ok(()),
                    Some(libc::EINTR) => continue,
                    _ => return Err(error),
                }
            }
            return Ok(());
        }
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

struct TaskWaker {
    queue: Arc<WakeQueue>,
    key: WakeKey,
}

impl TaskWaker {
    fn schedule(&self) {
        if self.queue.is_local() {
            push_local(&self.queue, self.key);
            return;
        }
        self.queue.wake(self.key);
    }
}

pub(crate) fn push_local(queue: &WakeQueue, key: WakeKey) {
    LOCAL_WAKES.with(|local| local.borrow_mut().push((queue.identity(), key)));
    LOCAL_PENDING.with(|pending| pending.set(pending.get() + 1));
}

pub(crate) fn has_local_pending() -> bool {
    LOCAL_PENDING.with(Cell::get) != 0
}

pub(crate) fn discard_local(queue: &WakeQueue) {
    let mut discarded = Vec::new();
    drain_local(queue, &mut discarded);
}

pub(crate) fn drain_local(queue: &WakeQueue, output: &mut Vec<WakeKey>) {
    if LOCAL_PENDING.with(Cell::get) == 0 {
        return;
    }
    let identity = queue.identity();
    LOCAL_WAKES.with(|local| {
        let mut local = local.borrow_mut();
        let mut index = 0;
        let mut drained = 0usize;
        while index < local.len() {
            if local[index].0 == identity {
                output.push(local.swap_remove(index).1);
                drained += 1;
            } else {
                index += 1;
            }
        }
        if drained > 0 {
            LOCAL_PENDING.with(|pending| pending.set(pending.get().saturating_sub(drained)));
        }
    });
}

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.schedule();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.schedule();
    }
}

pub(crate) fn create(queue: &Arc<WakeQueue>, key: WakeKey) -> Waker {
    Waker::from(Arc::new(TaskWaker {
        queue: Arc::clone(queue),
        key,
    }))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn create_eventfd() -> io::Result<OwnedFd> {
    // SAFETY: eventfd is called with documented flags and the returned descriptor is checked.
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a freshly created descriptor with unique ownership.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn signal(fd: RawFd) {
    let value: u64 = 1;
    loop {
        // SAFETY: value is a valid 8-byte readable region and fd is an owned eventfd.
        let written = unsafe { libc::write(fd, (&value as *const u64).cast(), 8) };
        if written == 8 {
            return;
        }
        if written < 0 {
            match io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                _ => return,
            }
        }
        return;
    }
}
