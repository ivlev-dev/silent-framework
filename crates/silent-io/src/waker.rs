use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Wake, Waker};
use std::thread::{self, ThreadId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeKey {
    Main,
    Task(u64),
}

pub(crate) struct WakeQueue {
    fd: OwnedFd,
    queue: Mutex<VecDeque<WakeKey>>,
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
            closed: AtomicBool::new(false),
            in_loop: AtomicBool::new(false),
            owner: thread::current().id(),
        }))
    }

    pub(crate) fn set_in_loop(&self, value: bool) {
        self.in_loop.store(value, Ordering::Release);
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
        if self.in_loop.load(Ordering::Acquire) && thread::current().id() == self.owner {
            return;
        }
        signal(self.fd.as_raw_fd());
    }

    pub(crate) fn drain(&self) -> Vec<WakeKey> {
        let mut queue = lock(&self.queue);
        queue.drain(..).collect()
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

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.queue.wake(self.key);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.queue.wake(self.key);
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
