use std::collections::VecDeque;
use std::fmt;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use socket2::{Domain, Protocol, Socket, Type};

use crate::error::{Error, Result};
use crate::runtime::with_current;
use crate::tcp::addr;
use crate::tcp::stream::TcpStream;

const BACKLOG: i32 = 1024;

pub(crate) enum AcceptStep {
    Keep,
    Resubmit,
    WaitReadable,
    Stop,
}

pub(crate) struct AcceptSlot {
    fd: RawFd,
    state: Mutex<AcceptState>,
}

struct AcceptState {
    pending: VecDeque<Result<(OwnedFd, SocketAddr)>>,
    waiters: Vec<Waker>,
    accept_id: Option<usize>,
    poll_id: Option<usize>,
    runtime: Option<u64>,
    fatal: Option<Error>,
    closed: bool,
}

impl AcceptSlot {
    fn new(fd: RawFd) -> Arc<Self> {
        Arc::new(Self {
            fd,
            state: Mutex::new(AcceptState {
                pending: VecDeque::new(),
                waiters: Vec::new(),
                accept_id: None,
                poll_id: None,
                runtime: None,
                fatal: None,
                closed: false,
            }),
        })
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.fd
    }

    pub(crate) fn is_closed(&self) -> bool {
        lock(&self.state).closed
    }

    pub(crate) fn set_accept_id(&self, id: usize, runtime: u64) {
        let mut state = lock(&self.state);
        state.accept_id = Some(id);
        state.runtime = Some(runtime);
    }

    pub(crate) fn set_poll_id(&self, id: usize, runtime: u64) {
        let mut state = lock(&self.state);
        state.poll_id = Some(id);
        state.runtime = Some(runtime);
    }

    pub(crate) fn clear_poll(&self) {
        lock(&self.state).poll_id = None;
    }

    pub(crate) fn fail(&self, error: Error) {
        lock(&self.state).fatal = Some(error);
    }

    pub(crate) fn wake_waiters(&self) {
        let waiters = std::mem::take(&mut lock(&self.state).waiters);
        for waker in waiters {
            waker.wake();
        }
    }

    pub(crate) fn shutdown(&self) -> Vec<(u64, usize)> {
        let mut state = lock(&self.state);
        state.closed = true;
        let runtime = state.runtime.take();
        let mut pending = Vec::new();
        for id in [state.accept_id.take(), state.poll_id.take()]
            .into_iter()
            .flatten()
        {
            if let Some(runtime) = runtime {
                pending.push((runtime, id));
            }
        }
        pending
    }

    pub(crate) fn on_completion(&self, result: i32, more: bool) -> AcceptStep {
        let mut state = lock(&self.state);
        let mut step = AcceptStep::Keep;
        if result >= 0 {
            // SAFETY: the kernel handed over ownership of the accepted descriptor.
            let fd = unsafe { OwnedFd::from_raw_fd(result) };
            match addr::peer_addr(fd.as_raw_fd()) {
                Ok(address) => state.pending.push_back(Ok((fd, address))),
                Err(error) => state.pending.push_back(Err(Error::Io(error))),
            }
        }
        if !more {
            state.accept_id = None;
            if result < 0 {
                if is_transient(result) {
                    step = AcceptStep::WaitReadable;
                } else {
                    state.fatal = Some(Error::from_raw_os_error(-result));
                    step = AcceptStep::Stop;
                }
            } else {
                step = AcceptStep::Resubmit;
            }
        }
        if state.closed {
            state.accept_id = None;
            state.poll_id = None;
            step = AcceptStep::Stop;
        }
        let waiters = std::mem::take(&mut state.waiters);
        drop(state);
        for waker in waiters {
            waker.wake();
        }
        step
    }
}

pub struct TcpListener {
    fd: OwnedFd,
    local: SocketAddr,
    slot: Arc<AcceptSlot>,
}

impl TcpListener {
    pub fn bind(address: SocketAddr) -> Result<Self> {
        Self::bind_inner(address, false)
    }

    /// Привязывает listener к адресу с включённым `SO_REUSEPORT`.
    ///
    /// Несколько listener'ов с одинаковым адресом делят очередь входящих
    /// соединений: ядро выбирает получателя по хешу четвёрки адресов и портов.
    pub fn bind_reuseport(address: SocketAddr) -> Result<Self> {
        Self::bind_inner(address, true)
    }

    fn bind_inner(address: SocketAddr, reuse_port: bool) -> Result<Self> {
        let domain = if address.is_ipv4() {
            Domain::IPV4
        } else {
            Domain::IPV6
        };
        let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_reuse_address(true)?;
        if reuse_port {
            socket.set_reuse_port(true)?;
        }
        if address.is_ipv6() {
            socket.set_only_v6(true)?;
        }
        socket.set_nonblocking(true)?;
        socket.bind(&address.into())?;
        socket.listen(BACKLOG)?;
        let local = socket.local_addr()?.as_socket().ok_or(Error::InvalidInput(
            "не удалось определить локальный адрес прослушивания",
        ))?;
        let fd: OwnedFd = socket.into();
        let slot = AcceptSlot::new(fd.as_raw_fd());
        Ok(Self { fd, local, slot })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub async fn accept(&self) -> Result<(TcpStream, SocketAddr)> {
        std::future::poll_fn(|context| self.poll_accept(context)).await
    }

    fn poll_accept(&self, context: &mut Context<'_>) -> Poll<Result<(TcpStream, SocketAddr)>> {
        loop {
            let mut state = lock(&self.slot.state);
            if let Some(item) = state.pending.pop_front() {
                drop(state);
                let (fd, address) = item?;
                return Poll::Ready(Ok((TcpStream::from_owned(fd)?, address)));
            }
            if let Some(error) = state.fatal.take() {
                return Poll::Ready(Err(error));
            }
            if state.closed {
                return Poll::Ready(Err(Error::Closed));
            }
            if state.accept_id.is_none() && state.poll_id.is_none() {
                drop(state);
                match with_current(|core| core.arm_accept(&self.slot)) {
                    Some(Ok(())) => continue,
                    Some(Err(error)) => return Poll::Ready(Err(error)),
                    None => return Poll::Ready(Err(Error::NoRuntime)),
                }
            }
            if !state
                .waiters
                .iter()
                .any(|waker| waker.will_wake(context.waker()))
            {
                state.waiters.push(context.waker().clone());
            }
            return Poll::Pending;
        }
    }
}

impl Drop for TcpListener {
    fn drop(&mut self) {
        for (runtime, id) in self.slot.shutdown() {
            crate::runtime::cancel_op(runtime, id);
        }
    }
}

impl fmt::Debug for TcpListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TcpListener")
            .field("addr", &self.local)
            .field("fd", &self.fd.as_raw_fd())
            .finish()
    }
}

fn is_transient(result: i32) -> bool {
    matches!(
        result,
        value if value == -libc::EAGAIN || value == -libc::EINTR || value == -libc::ECONNABORTED
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
