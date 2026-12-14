use std::cell::{Cell, RefCell};
use std::future::Future;
use std::marker::PhantomData;
use std::os::fd::RawFd;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use io_uring::{opcode, squeue, types};

use crate::error::{Error, Result};
use crate::runtime::{self, with_current};
use crate::waker::WakeTarget;

const MAX_RETRIES: usize = 8;
const POLLIN: u32 = libc::POLLIN as u32;
const POLLOUT: u32 = libc::POLLOUT as u32;

pub(crate) struct Completion {
    state: RefCell<CompletionState>,
}

struct CompletionState {
    result: Option<i32>,
    target: WakeTarget,
}

impl Completion {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            state: RefCell::new(CompletionState {
                result: None,
                target: WakeTarget::idle(),
            }),
        })
    }

    pub(crate) fn complete(&self, result: i32) {
        let target = {
            let mut state = self.state.borrow_mut();
            if state.result.is_some() {
                return;
            }
            state.result = Some(result);
            std::mem::replace(&mut state.target, WakeTarget::idle())
        };
        target.wake();
    }

    pub(crate) fn take(&self) -> Option<i32> {
        self.state.borrow_mut().result.take()
    }

    fn set_waker(&self, waker: &Waker) -> bool {
        let mut state = self.state.borrow_mut();
        if state.result.is_some() {
            return true;
        }
        state.target.store(waker);
        false
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Spec {
    Read {
        fd: RawFd,
        ptr: *mut u8,
        len: usize,
        offset: u64,
    },
    Write {
        fd: RawFd,
        ptr: *const u8,
        len: usize,
        offset: u64,
    },
    WriteVectored {
        fd: RawFd,
        iovecs: *const libc::iovec,
        count: u32,
    },
    Shutdown {
        fd: RawFd,
        how: i32,
    },
    Connect {
        fd: RawFd,
        addr: *const libc::sockaddr,
        len: libc::socklen_t,
    },
    RecvMsg {
        fd: RawFd,
        msg: *mut libc::msghdr,
    },
    SendMsg {
        fd: RawFd,
        msg: *const libc::msghdr,
    },
    WriteFixed {
        fd: RawFd,
        ptr: *const u8,
        len: usize,
        buf_index: u16,
    },
    SendZc {
        fd: RawFd,
        ptr: *const u8,
        len: usize,
    },
    Timeout {
        timespec: *const types::Timespec,
    },
    OpenAt {
        dirfd: RawFd,
        pathname: *const libc::c_char,
        flags: i32,
        mode: libc::mode_t,
    },
    Statx {
        fd: RawFd,
        statxbuf: *mut libc::statx,
        mask: u32,
    },
    Fsync {
        fd: RawFd,
        datasync: bool,
    },
}

impl Spec {
    pub(crate) fn fd(self) -> Option<RawFd> {
        match self {
            Self::Read { fd, .. }
            | Self::Write { fd, .. }
            | Self::WriteVectored { fd, .. }
            | Self::Shutdown { fd, .. }
            | Self::Connect { fd, .. }
            | Self::RecvMsg { fd, .. }
            | Self::SendMsg { fd, .. }
            | Self::WriteFixed { fd, .. }
            | Self::SendZc { fd, .. } => Some(fd),
            Self::Timeout { .. }
            | Self::OpenAt { .. }
            | Self::Statx { .. }
            | Self::Fsync { .. } => None,
        }
    }

    fn poll_mask(self) -> Option<u32> {
        match self {
            Self::Read { .. } | Self::Shutdown { .. } | Self::RecvMsg { .. } => Some(POLLIN),
            Self::Write { .. }
            | Self::WriteVectored { .. }
            | Self::SendMsg { .. }
            | Self::Connect { .. } => Some(POLLOUT),
            Self::WriteFixed { .. } | Self::SendZc { .. } => Some(POLLOUT),
            Self::Timeout { .. }
            | Self::OpenAt { .. }
            | Self::Statx { .. }
            | Self::Fsync { .. } => None,
        }
    }

    pub(crate) fn entry(self, user_data: u64) -> squeue::Entry {
        match self {
            Self::Read {
                fd,
                ptr,
                len,
                offset,
            } => opcode::Read::new(types::Fd(fd), ptr, clamp(len))
                .offset(offset)
                .build()
                .user_data(user_data),
            Self::Write {
                fd,
                ptr,
                len,
                offset,
            } => opcode::Write::new(types::Fd(fd), ptr, clamp(len))
                .offset(offset)
                .build()
                .user_data(user_data),
            Self::WriteVectored { fd, iovecs, count } => {
                opcode::Writev::new(types::Fd(fd), iovecs, count)
                    .build()
                    .user_data(user_data)
            }
            Self::Shutdown { fd, how } => opcode::Shutdown::new(types::Fd(fd), how)
                .build()
                .user_data(user_data),
            Self::Connect { fd, addr, len } => opcode::Connect::new(types::Fd(fd), addr, len)
                .build()
                .user_data(user_data),
            Self::RecvMsg { fd, msg } => opcode::RecvMsg::new(types::Fd(fd), msg)
                .build()
                .user_data(user_data),
            Self::SendMsg { fd, msg } => opcode::SendMsg::new(types::Fd(fd), msg)
                .build()
                .user_data(user_data),
            Self::WriteFixed {
                fd,
                ptr,
                len,
                buf_index,
            } => opcode::WriteFixed::new(types::Fd(fd), ptr, clamp(len), buf_index)
                .build()
                .user_data(user_data),
            Self::SendZc { fd, ptr, len } => opcode::SendZc::new(types::Fd(fd), ptr, clamp(len))
                .build()
                .user_data(user_data),
            Self::Timeout { timespec } => opcode::Timeout::new(timespec)
                .count(0)
                .build()
                .user_data(user_data),
            Self::OpenAt {
                dirfd,
                pathname,
                flags,
                mode,
            } => opcode::OpenAt::new(types::Fd(dirfd), pathname)
                .flags(flags)
                .mode(mode)
                .build()
                .user_data(user_data),
            Self::Statx { fd, statxbuf, mask } => opcode::Statx::new(
                types::Fd(fd),
                EMPTY_PATH.as_ptr().cast::<libc::c_char>(),
                statxbuf.cast(),
            )
            .flags(libc::AT_EMPTY_PATH)
            .mask(mask)
            .build()
            .user_data(user_data),
            Self::Fsync { fd, datasync } => {
                let flags = if datasync {
                    types::FsyncFlags::DATASYNC
                } else {
                    types::FsyncFlags::empty()
                };
                opcode::Fsync::new(types::Fd(fd))
                    .flags(flags)
                    .build()
                    .user_data(user_data)
            }
        }
    }
}

const EMPTY_PATH: &[u8] = b"\0";

fn clamp(len: usize) -> u32 {
    len.min(u32::MAX as usize) as u32
}

pub(crate) struct ZcState {
    sent: Cell<Option<i32>>,
}

impl ZcState {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            sent: Cell::new(None),
        })
    }

    pub(crate) fn set_sent(&self, result: i32) {
        self.sent.set(Some(result));
    }

    pub(crate) fn sent(&self) -> Option<i32> {
        self.sent.get()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Submit,
    Poll,
}

pub(crate) struct IoOp<'a> {
    spec: Spec,
    phase: Phase,
    runtime: u64,
    id: Option<usize>,
    completion: Option<Rc<Completion>>,
    zc: Option<Rc<ZcState>>,
    _borrow: PhantomData<&'a [u8]>,
    _not_send: PhantomData<Rc<()>>,
}

impl<'a> IoOp<'a> {
    pub(crate) fn read(fd: RawFd, buffer: &'a mut [u8]) -> Result<Self> {
        Self::read_at(fd, buffer, 0)
    }

    pub(crate) fn read_at(fd: RawFd, buffer: &'a mut [u8], offset: u64) -> Result<Self> {
        Self::start(
            Spec::Read {
                fd,
                ptr: buffer.as_mut_ptr(),
                len: buffer.len(),
                offset,
            },
            Phase::Submit,
        )
    }

    pub(crate) fn write(fd: RawFd, buffer: &'a [u8]) -> Result<Self> {
        Self::write_at(fd, buffer, 0)
    }

    pub(crate) fn write_vectored(fd: RawFd, iovecs: &'a [libc::iovec]) -> Result<Self> {
        Self::start(
            Spec::WriteVectored {
                fd,
                iovecs: iovecs.as_ptr(),
                count: iovecs.len().min(u32::MAX as usize) as u32,
            },
            Phase::Submit,
        )
    }

    pub(crate) fn write_at(fd: RawFd, buffer: &'a [u8], offset: u64) -> Result<Self> {
        Self::start(
            Spec::Write {
                fd,
                ptr: buffer.as_ptr(),
                len: buffer.len(),
                offset,
            },
            Phase::Submit,
        )
    }

    pub(crate) fn open_at(
        dirfd: RawFd,
        pathname: *const libc::c_char,
        flags: i32,
        mode: libc::mode_t,
    ) -> Result<Self> {
        Self::start(
            Spec::OpenAt {
                dirfd,
                pathname,
                flags,
                mode,
            },
            Phase::Submit,
        )
    }

    pub(crate) fn statx(fd: RawFd, statxbuf: *mut libc::statx, mask: u32) -> Result<Self> {
        Self::start(Spec::Statx { fd, statxbuf, mask }, Phase::Submit)
    }

    pub(crate) fn fsync(fd: RawFd, datasync: bool) -> Result<Self> {
        Self::start(Spec::Fsync { fd, datasync }, Phase::Submit)
    }

    pub(crate) fn shutdown(fd: RawFd, how: i32) -> Result<Self> {
        Self::start(Spec::Shutdown { fd, how }, Phase::Submit)
    }

    pub(crate) fn connect(
        fd: RawFd,
        addr: *const libc::sockaddr,
        len: libc::socklen_t,
    ) -> Result<Self> {
        Self::start(Spec::Connect { fd, addr, len }, Phase::Submit)
    }

    pub(crate) fn recv_msg(fd: RawFd, msg: *mut libc::msghdr) -> Result<Self> {
        Self::start(Spec::RecvMsg { fd, msg }, Phase::Submit)
    }

    pub(crate) fn send_msg(fd: RawFd, msg: *const libc::msghdr) -> Result<Self> {
        Self::start(Spec::SendMsg { fd, msg }, Phase::Submit)
    }

    pub(crate) fn write_fixed(
        fd: RawFd,
        ptr: *const u8,
        len: usize,
        buf_index: u16,
    ) -> Result<Self> {
        Self::start(
            Spec::WriteFixed {
                fd,
                ptr,
                len,
                buf_index,
            },
            Phase::Submit,
        )
    }

    pub(crate) fn send_zc(fd: RawFd, buffer: &'a [u8]) -> Result<Self> {
        let runtime = with_current(|core| core.id()).ok_or(Error::NoRuntime)?;
        let completion = Completion::new();
        let state = ZcState::new();
        let spec = Spec::SendZc {
            fd,
            ptr: buffer.as_ptr(),
            len: buffer.len(),
        };
        let id = runtime::submit_zc(spec, &completion, &state, runtime)?;
        Ok(Self {
            spec,
            phase: Phase::Submit,
            runtime,
            id: Some(id),
            completion: Some(completion),
            zc: Some(state),
            _borrow: PhantomData,
            _not_send: PhantomData,
        })
    }

    fn start(spec: Spec, phase: Phase) -> Result<Self> {
        let runtime = with_current(|core| core.id()).ok_or(Error::NoRuntime)?;
        let mut op = Self {
            spec,
            phase,
            runtime,
            id: None,
            completion: None,
            zc: None,
            _borrow: PhantomData,
            _not_send: PhantomData,
        };
        op.submit()?;
        Ok(op)
    }

    fn submit(&mut self) -> Result<()> {
        let completion = Completion::new();
        let id = if self.phase == Phase::Poll {
            let fd = self.spec.fd().ok_or(Error::InvalidInput(
                "операция не поддерживает ожидание готовности",
            ))?;
            let mask = self.spec.poll_mask().ok_or(Error::InvalidInput(
                "операция не поддерживает ожидание готовности",
            ))?;
            runtime::submit_poll(fd, mask, &completion, self.runtime)?
        } else if let Some(zc) = &self.zc {
            runtime::submit_zc(self.spec, &completion, zc, self.runtime)?
        } else {
            runtime::submit_request(self.spec, &completion, self.runtime)?
        };
        self.id = Some(id);
        self.completion = Some(completion);
        Ok(())
    }

    fn retry(&mut self) -> Result<()> {
        self.phase = Phase::Poll;
        self.submit()
    }
}

impl Future for IoOp<'_> {
    type Output = Result<usize>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut retries = 0usize;
        loop {
            let Some(completion) = this.completion.as_ref() else {
                return Poll::Pending;
            };
            let Some(result) = completion.take() else {
                if completion.set_waker(context.waker()) {
                    continue;
                }
                return Poll::Pending;
            };
            this.id = None;
            this.completion = None;
            if this.phase == Phase::Poll {
                if result >= 0 {
                    this.phase = Phase::Submit;
                    this.submit()?;
                    continue;
                }
                return Poll::Ready(Err(Error::from_raw_os_error(-result)));
            }
            if is_retryable(result) {
                retries += 1;
                if retries > MAX_RETRIES {
                    return Poll::Ready(Err(Error::Io(std::io::Error::from(
                        std::io::ErrorKind::WouldBlock,
                    ))));
                }
                this.retry()?;
                continue;
            }
            return Poll::Ready(decode(result));
        }
    }
}

impl Drop for IoOp<'_> {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else { return };
        runtime::cancel_op(self.runtime, id);
        if matches!(self.spec, Spec::OpenAt { .. }) {
            let opened = self
                .completion
                .as_ref()
                .and_then(|completion| completion.take());
            if let Some(fd) = opened.filter(|result| *result >= 0) {
                // SAFETY: `OpenAt` создал новый дескриптор, но future отменён,
                // поэтому владельца у него нет и его нужно закрыть здесь.
                let _ = unsafe { libc::close(fd) };
            }
        }
    }
}

fn is_retryable(result: i32) -> bool {
    matches!(
        result,
        value if value == -libc::EAGAIN
            || value == -libc::EINTR
            || value == -libc::EINPROGRESS
            || value == -libc::EALREADY
    )
}

fn decode(result: i32) -> Result<usize> {
    if result < 0 {
        Err(Error::from_raw_os_error(-result))
    } else {
        Ok(result as usize)
    }
}

pub(crate) struct TimeoutOp {
    started: Instant,
    duration: Duration,
    timespec: Box<types::Timespec>,
    runtime: u64,
    id: Option<usize>,
    completion: Option<Rc<Completion>>,
    _not_send: PhantomData<Rc<()>>,
}

impl TimeoutOp {
    pub(crate) fn new(duration: Duration) -> Result<Self> {
        let runtime = with_current(|core| core.id()).ok_or(Error::NoRuntime)?;
        let mut op = Self {
            started: Instant::now(),
            duration,
            timespec: Box::new(types::Timespec::from(duration)),
            runtime,
            id: None,
            completion: None,
            _not_send: PhantomData,
        };
        op.arm()?;
        Ok(op)
    }

    fn arm(&mut self) -> Result<()> {
        let remaining = self.duration.saturating_sub(self.started.elapsed());
        *self.timespec = types::Timespec::from(remaining);
        let spec = Spec::Timeout {
            timespec: &*self.timespec as *const types::Timespec,
        };
        let completion = Completion::new();
        let id = runtime::submit_request(spec, &completion, self.runtime)?;
        self.id = Some(id);
        self.completion = Some(completion);
        Ok(())
    }
}

impl Future for TimeoutOp {
    type Output = Result<()>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        loop {
            let Some(completion) = this.completion.as_ref() else {
                return Poll::Pending;
            };
            let Some(result) = completion.take() else {
                if completion.set_waker(context.waker()) {
                    continue;
                }
                return Poll::Pending;
            };
            this.id = None;
            this.completion = None;
            if result == -libc::ETIME {
                return Poll::Ready(Ok(()));
            }
            if result >= 0 {
                return Poll::Ready(Ok(()));
            }
            if result == -libc::EINTR {
                this.arm()?;
                continue;
            }
            return Poll::Ready(Err(Error::from_raw_os_error(-result)));
        }
    }
}

impl Drop for TimeoutOp {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else { return };
        runtime::cancel_op(self.runtime, id);
    }
}
