use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;
use std::thread::{self, JoinHandle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
}

impl Signal {
    fn number(self) -> libc::c_int {
        match self {
            Self::Interrupt => libc::SIGINT,
            Self::Terminate => libc::SIGTERM,
        }
    }

    fn from_number(number: libc::c_int) -> Option<Self> {
        match number {
            libc::SIGINT => Some(Self::Interrupt),
            libc::SIGTERM => Some(Self::Terminate),
            _ => None,
        }
    }
}

pub struct SignalListener {
    signalfd: OwnedFd,
    wake: OwnedFd,
    thread: Option<JoinHandle<()>>,
    previous: libc::sigset_t,
    restore: bool,
}

impl fmt::Debug for SignalListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SignalListener")
            .field("signalfd", &self.signalfd.as_raw_fd())
            .finish()
    }
}

impl SignalListener {
    pub fn new<F>(signals: &[Signal], handler: F) -> io::Result<Self>
    where
        F: Fn(Signal) + Send + 'static,
    {
        if signals.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "набор сигналов не может быть пустым",
            ));
        }
        let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: set is a valid sigset_t owned by this function.
        unsafe {
            libc::sigemptyset(&mut set);
        }
        for signal in signals {
            // SAFETY: set is valid and signal number is a known constant.
            let result = unsafe { libc::sigaddset(&mut set, signal.number()) };
            if result != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let mut previous: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: set and previous are valid sigset_t pointers.
        let blocked = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous) };
        if blocked != 0 {
            return Err(io::Error::from_raw_os_error(blocked));
        }
        let signalfd = match create_signalfd(&set) {
            Ok(fd) => fd,
            Err(error) => {
                restore_mask(&previous);
                return Err(error);
            }
        };
        let wake = match create_eventfd() {
            Ok(fd) => fd,
            Err(error) => {
                restore_mask(&previous);
                return Err(error);
            }
        };
        let signal_fd = signalfd.as_raw_fd();
        let wake_fd = wake.as_raw_fd();
        let thread = thread::Builder::new()
            .name("silent-io-signals".to_string())
            .spawn(move || run(signal_fd, wake_fd, handler));
        match thread {
            Ok(thread) => Ok(Self {
                signalfd,
                wake,
                thread: Some(thread),
                previous,
                restore: true,
            }),
            Err(error) => {
                restore_mask(&previous);
                Err(error)
            }
        }
    }
}

impl Drop for SignalListener {
    fn drop(&mut self) {
        signal_event(self.wake.as_raw_fd());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if self.restore {
            restore_mask(&self.previous);
            self.restore = false;
        }
    }
}

fn run<F>(signalfd: RawFd, wake: RawFd, handler: F)
where
    F: Fn(Signal),
{
    let mut fds = [
        libc::pollfd {
            fd: signalfd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        // SAFETY: fds is a valid array of two pollfd entries.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return;
        }
        if fds[1].revents & libc::POLLIN != 0 {
            return;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            loop {
                let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
                // SAFETY: info is a valid signalfd_siginfo buffer and signalfd is owned by the
                // listener for the whole lifetime of this thread.
                let read = unsafe {
                    libc::read(
                        signalfd,
                        (&mut info as *mut libc::signalfd_siginfo).cast(),
                        std::mem::size_of::<libc::signalfd_siginfo>(),
                    )
                };
                if read != std::mem::size_of::<libc::signalfd_siginfo>() as isize {
                    break;
                }
                if let Some(signal) = Signal::from_number(info.ssi_signo as libc::c_int) {
                    handler(signal);
                    return;
                }
            }
        }
    }
}

fn restore_mask(previous: &libc::sigset_t) {
    // SAFETY: previous points to a sigset_t produced by pthread_sigmask.
    unsafe {
        libc::pthread_sigmask(libc::SIG_SETMASK, previous, ptr::null_mut());
    }
}

fn create_signalfd(set: &libc::sigset_t) -> io::Result<OwnedFd> {
    // SAFETY: set is a valid sigset_t and the returned descriptor is checked.
    let fd = unsafe { libc::signalfd(-1, set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a freshly created descriptor with unique ownership.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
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

fn signal_event(fd: RawFd) {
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
