use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::fd::RawFd;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use bytes::BufMut;
use io_uring::cqueue;

use crate::error::{Error, Result};
use crate::provided::BufferPool;
use crate::waker::WakeTarget;

pub(crate) const MAX_QUEUED_CHUNKS: usize = 16;
pub(crate) const MAX_SPILL_BYTES: usize = 256 * 1024;

pub(crate) enum RecvStep {
    Continue,
    Finished,
}

enum Chunk {
    Pooled { bid: u16, len: usize, offset: usize },
    Spilled { data: Vec<u8>, offset: usize },
}

struct RecvState {
    op: Option<usize>,
    runtime: Option<u64>,
    queue: VecDeque<Chunk>,
    spilled_bytes: usize,
    waiter: WakeTarget,
    eof: bool,
    error: Option<Error>,
    waiting: bool,
    closed: bool,
}

pub(crate) struct RecvSlot {
    fd: RawFd,
    pool: Rc<BufferPool>,
    state: RefCell<RecvState>,
}

impl RecvSlot {
    pub(crate) fn new(fd: RawFd, pool: Rc<BufferPool>) -> Rc<Self> {
        Rc::new(Self {
            fd,
            pool,
            state: RefCell::new(RecvState {
                op: None,
                runtime: None,
                queue: VecDeque::new(),
                spilled_bytes: 0,
                waiter: WakeTarget::idle(),
                eof: false,
                error: None,
                waiting: false,
                closed: false,
            }),
        })
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.fd
    }

    pub(crate) fn pool(&self) -> &Rc<BufferPool> {
        &self.pool
    }

    pub(crate) fn has_buffered(&self) -> bool {
        let state = self.state.borrow();
        !state.queue.is_empty() || state.eof || state.closed || state.error.is_some()
    }

    pub(crate) fn try_read_buf_limited<B: BufMut>(
        slot: &Rc<Self>,
        buffer: &mut B,
        limit: usize,
    ) -> Option<Result<usize>> {
        let mut context = Context::from_waker(Waker::noop());
        match Self::poll_read_buf_limited(slot, &mut context, buffer, limit) {
            Poll::Ready(result) => Some(result),
            Poll::Pending => None,
        }
    }

    pub(crate) fn wants_arm(&self) -> bool {
        let state = self.state.borrow();
        state.op.is_none()
            && !state.eof
            && state.error.is_none()
            && !state.closed
            && state.queue.len() < MAX_QUEUED_CHUNKS
    }

    pub(crate) fn set_armed(&self, id: usize, runtime: u64) {
        let mut state = self.state.borrow_mut();
        state.op = Some(id);
        state.runtime = Some(runtime);
        state.waiting = false;
    }

    pub(crate) fn fail(&self, error: Error) {
        {
            let mut state = self.state.borrow_mut();
            state.op = None;
            state.closed = true;
            state.error = Some(error);
        }
        self.wake();
    }

    pub(crate) fn begin_waiting(&self) -> bool {
        let mut state = self.state.borrow_mut();
        if state.waiting {
            return false;
        }
        state.waiting = true;
        true
    }

    pub(crate) fn end_waiting(&self) -> bool {
        let mut state = self.state.borrow_mut();
        if !state.waiting {
            return false;
        }
        state.waiting = false;
        true
    }

    pub(crate) fn cancel(&self) {
        let target = {
            let mut state = self.state.borrow_mut();
            state.closed = true;
            state.op.take().zip(state.runtime)
        };
        if let Some((id, runtime)) = target {
            crate::runtime::cancel_op(runtime, id);
        }
    }

    pub(crate) fn on_completion(&self, result: i32, flags: u32) -> RecvStep {
        let mut returned = None;
        let step;
        let waiter;
        {
            let mut state = self.state.borrow_mut();
            let bid = cqueue::buffer_select(flags);
            if let Some(bid) = bid {
                self.pool.mark_consumed();
                if result > 0 {
                    returned = self.push_data(&mut state, bid, result as usize);
                } else {
                    returned = Some(bid);
                }
            }
            if result == 0 {
                state.eof = true;
                state.op = None;
                step = RecvStep::Finished;
            } else if result < 0 {
                state.op = None;
                step = RecvStep::Finished;
                let code = -result;
                if code == libc::ECANCELED {
                    state.closed = true;
                } else if code != libc::ENOBUFS && code != libc::EAGAIN && code != libc::EINTR {
                    state.closed = true;
                    state.error = Some(Error::from_raw_os_error(code));
                }
            } else if cqueue::more(flags) {
                step = RecvStep::Continue;
            } else {
                state.op = None;
                step = RecvStep::Finished;
            }
            waiter = std::mem::replace(&mut state.waiter, WakeTarget::idle());
        }
        if let Some(bid) = returned {
            self.pool.return_buffer(bid);
        }
        waiter.wake();
        step
    }

    fn push_data(&self, state: &mut RecvState, bid: u16, len: usize) -> Option<u16> {
        let Some(buffer) = self.pool.buffer(bid) else {
            return Some(bid);
        };
        let len = len.min(buffer.len());
        if len == 0 {
            return Some(bid);
        }
        let spill =
            state.queue.len() >= MAX_QUEUED_CHUNKS && state.spilled_bytes + len <= MAX_SPILL_BYTES;
        if spill {
            let data = buffer[..len].to_vec();
            state.spilled_bytes += data.len();
            state.queue.push_back(Chunk::Spilled { data, offset: 0 });
            Some(bid)
        } else {
            state.queue.push_back(Chunk::Pooled {
                bid,
                len,
                offset: 0,
            });
            None
        }
    }

    fn wake(&self) {
        let mut state = self.state.borrow_mut();
        let waiter = std::mem::replace(&mut state.waiter, WakeTarget::idle());
        drop(state);
        waiter.wake();
    }

    pub(crate) fn poll_read(
        slot: &Rc<Self>,
        context: &mut Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<Result<usize>> {
        if buffer.is_empty() {
            return Poll::Ready(Ok(0));
        }
        Self::poll_read_with(slot, context, buffer.len(), |position, data| {
            buffer[position..position + data.len()].copy_from_slice(data);
            data.len()
        })
    }

    pub(crate) fn poll_read_buf_limited<B: BufMut>(
        slot: &Rc<Self>,
        context: &mut Context<'_>,
        buffer: &mut B,
        limit: usize,
    ) -> Poll<Result<usize>> {
        let capacity = buffer.remaining_mut().min(limit);
        if capacity == 0 {
            return Poll::Ready(Ok(0));
        }
        Self::poll_read_with(slot, context, capacity, |_, data| {
            buffer.put_slice(data);
            data.len()
        })
    }

    fn poll_read_with<F>(
        slot: &Rc<Self>,
        context: &mut Context<'_>,
        want: usize,
        mut write: F,
    ) -> Poll<Result<usize>>
    where
        F: FnMut(usize, &[u8]) -> usize,
    {
        let mut total = 0usize;
        'outer: loop {
            let mut state = slot.state.borrow_mut();
            loop {
                if state.queue.is_empty() {
                    if let Some(error) = state.error.take() {
                        state.closed = true;
                        return Poll::Ready(Err(error));
                    }
                    if state.closed {
                        return Poll::Ready(Ok(total));
                    }
                }
                match state.queue.pop_front() {
                    Some(Chunk::Pooled {
                        bid,
                        len,
                        mut offset,
                    }) => {
                        let Some(buffer) = slot.pool.buffer(bid) else {
                            drop(state);
                            slot.pool.return_buffer(bid);
                            continue 'outer;
                        };
                        let take = (len - offset).min(want - total);
                        let copied = write(total, &buffer[offset..offset + take]);
                        offset += copied;
                        total += copied;
                        if offset < len {
                            state.queue.push_front(Chunk::Pooled { bid, len, offset });
                            return Poll::Ready(Ok(total));
                        }
                        let armed = state.op.is_some();
                        slot.pool.return_buffer(bid);
                        if !armed {
                            drop(state);
                            Self::maybe_rearm(slot);
                            continue 'outer;
                        }
                        if total >= want {
                            return Poll::Ready(Ok(total));
                        }
                    }
                    Some(Chunk::Spilled { data, mut offset }) => {
                        let take = (data.len() - offset).min(want - total);
                        let copied = write(total, &data[offset..offset + take]);
                        offset += copied;
                        total += copied;
                        if offset < data.len() {
                            state.queue.push_front(Chunk::Spilled { data, offset });
                            return Poll::Ready(Ok(total));
                        }
                        let released = data.len();
                        state.spilled_bytes = state.spilled_bytes.saturating_sub(released);
                        let armed = state.op.is_some();
                        drop(data);
                        if !armed {
                            drop(state);
                            Self::maybe_rearm(slot);
                            continue 'outer;
                        }
                        if total >= want {
                            return Poll::Ready(Ok(total));
                        }
                    }
                    None => {
                        if state.eof {
                            return Poll::Ready(Ok(total));
                        }
                        if total > 0 {
                            return Poll::Ready(Ok(total));
                        }
                        if state.op.is_none() {
                            drop(state);
                            match Self::ensure_armed(slot) {
                                Ok(true) => continue 'outer,
                                Ok(false) => {
                                    let mut state = slot.state.borrow_mut();
                                    store_waiter(&mut state, context.waker());
                                    return Poll::Pending;
                                }
                                Err(error) => return Poll::Ready(Err(error)),
                            }
                        }
                        store_waiter(&mut state, context.waker());
                        return Poll::Pending;
                    }
                }
            }
        }
    }

    fn ensure_armed(slot: &Rc<Self>) -> Result<bool> {
        if !slot.wants_arm() {
            return Ok(true);
        }
        if !slot.pool.has_free() {
            slot.pool.wait_for_buffer(slot);
            return Ok(false);
        }
        crate::runtime::arm_recv(slot)?;
        Ok(true)
    }

    fn maybe_rearm(slot: &Rc<Self>) {
        if !slot.wants_arm() {
            return;
        }
        if !slot.pool.has_free() {
            slot.pool.wait_for_buffer(slot);
            return;
        }
        let _ = crate::runtime::arm_recv(slot);
    }
}

fn store_waiter(state: &mut RecvState, waker: &Waker) {
    state.waiter.store(waker);
}

impl Drop for RecvSlot {
    fn drop(&mut self) {
        let state = self.state.get_mut();
        if let Some((id, runtime)) = state.op.take().zip(state.runtime) {
            crate::runtime::cancel_op(runtime, id);
        }
        for chunk in state.queue.drain(..) {
            if let Chunk::Pooled { bid, .. } = chunk {
                self.pool.return_buffer(bid);
            }
        }
    }
}
