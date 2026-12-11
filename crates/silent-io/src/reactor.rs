use std::io;
use std::mem::MaybeUninit;
use std::os::fd::RawFd;
use std::rc::Rc;
use std::sync::Arc;

use io_uring::{cqueue, opcode, squeue, types, IoUring};

use crate::error::{Error, Result};
use crate::fixed::FixedBuffers;
use crate::op::{Completion, Spec, ZcState};
use crate::provided::{BufferPool, BUFFER_COUNT, BUFFER_SIZE};
use crate::slab::Slab;
use crate::tcp::listener::{AcceptSlot, AcceptStep};
use crate::tcp::recv::{RecvSlot, RecvStep};
use crate::waker::WakeQueue;

const CANCEL_TAG: u64 = 1u64 << 63;
const CQ_BATCH: usize = 64;
const PUSH_RETRIES: usize = 16;
const CANCEL_ROUNDS: usize = 1024;
const RECV_BUFFER_GROUP: u16 = 0;

enum OpKind {
    Request(Rc<Completion>),
    ZeroCopy {
        completion: Rc<Completion>,
        state: Rc<ZcState>,
    },
    Accept(Arc<AcceptSlot>),
    AcceptPoll(Arc<AcceptSlot>),
    Recv(Rc<RecvSlot>),
    Wake,
}

enum Action {
    Request(Rc<Completion>),
    ZeroCopy {
        completion: Rc<Completion>,
        state: Rc<ZcState>,
    },
    Accept(Arc<AcceptSlot>),
    AcceptPoll(Arc<AcceptSlot>),
    Recv(Rc<RecvSlot>),
    Wake,
}

pub(crate) struct Reactor {
    ring: IoUring,
    ops: Slab<OpKind>,
    wake: Arc<WakeQueue>,
    wake_op: Option<usize>,
    runtime: u64,
    batch: Vec<(u64, i32, u32)>,
}

impl Reactor {
    pub(crate) fn new(entries: u32, wake: Arc<WakeQueue>, runtime: u64) -> Result<Self> {
        let ring = IoUring::new(entries)?;
        let mut reactor = Self {
            ring,
            ops: Slab::with_capacity((entries as usize).max(16) * 2),
            wake,
            wake_op: None,
            runtime,
            batch: Vec::with_capacity(CQ_BATCH),
        };
        reactor.arm_wake()?;
        reactor.submit()?;
        Ok(reactor)
    }

    pub(crate) fn submit_request(
        &mut self,
        spec: Spec,
        completion: &Rc<Completion>,
    ) -> Result<usize> {
        let id = self.ops.insert(OpKind::Request(Rc::clone(completion)));
        match self.push(spec.entry(id as u64)) {
            Ok(()) => Ok(id),
            Err(error) => {
                self.ops.remove(id);
                Err(error)
            }
        }
    }

    pub(crate) fn submit_poll(
        &mut self,
        fd: RawFd,
        mask: u32,
        completion: &Rc<Completion>,
    ) -> Result<usize> {
        let id = self.ops.insert(OpKind::Request(Rc::clone(completion)));
        let entry = opcode::PollAdd::new(types::Fd(fd), mask)
            .build()
            .user_data(id as u64);
        match self.push(entry) {
            Ok(()) => Ok(id),
            Err(error) => {
                self.ops.remove(id);
                Err(error)
            }
        }
    }

    pub(crate) fn submit_zc(
        &mut self,
        spec: Spec,
        completion: &Rc<Completion>,
        state: &Rc<ZcState>,
    ) -> Result<usize> {
        let id = self.ops.insert(OpKind::ZeroCopy {
            completion: Rc::clone(completion),
            state: Rc::clone(state),
        });
        match self.push(spec.entry(id as u64)) {
            Ok(()) => Ok(id),
            Err(error) => {
                self.ops.remove(id);
                Err(error)
            }
        }
    }

    pub(crate) fn create_buffer_pool(&self) -> Result<Rc<BufferPool>> {
        BufferPool::new(&self.ring, RECV_BUFFER_GROUP, BUFFER_COUNT, BUFFER_SIZE)
    }

    pub(crate) fn create_fixed_buffers(&self) -> Rc<FixedBuffers> {
        FixedBuffers::new(&self.ring)
    }

    pub(crate) fn arm_recv(&mut self, slot: &Rc<RecvSlot>) {
        if !slot.wants_arm() {
            return;
        }
        let pool = Rc::clone(slot.pool());
        if !pool.has_free() {
            pool.wait_for_buffer(slot);
            return;
        }
        let id = self.ops.insert(OpKind::Recv(Rc::clone(slot)));
        let entry = opcode::RecvMulti::new(types::Fd(slot.fd()), pool.bgid())
            .build()
            .user_data(id as u64);
        if let Err(error) = self.push(entry) {
            self.ops.remove(id);
            slot.fail(error);
            return;
        }
        slot.set_armed(id, self.runtime);
    }

    pub(crate) fn arm_accept(&mut self, slot: &Arc<AcceptSlot>) -> Result<()> {
        if slot.is_closed() {
            return Err(Error::Closed);
        }
        let id = self.ops.insert(OpKind::Accept(Arc::clone(slot)));
        let entry = opcode::AcceptMulti::new(types::Fd(slot.fd()))
            .build()
            .user_data(id as u64);
        if let Err(error) = self.push(entry) {
            self.ops.remove(id);
            return Err(error);
        }
        slot.set_accept_id(id, self.runtime);
        Ok(())
    }

    pub(crate) fn reap(&mut self) {
        {
            let mut cq = self.ring.completion();
            let mut buffer = [const { MaybeUninit::<cqueue::Entry>::uninit() }; CQ_BATCH];
            loop {
                let filled = {
                    let entries = cq.fill(&mut buffer);
                    for entry in entries.iter() {
                        self.batch
                            .push((entry.user_data(), entry.result(), entry.flags()));
                    }
                    entries.len()
                };
                cq.sync();
                if filled == 0 {
                    break;
                }
            }
        }
        let mut batch = std::mem::take(&mut self.batch);
        for &(user_data, result, flags) in batch.iter() {
            self.dispatch(user_data, result, flags);
        }
        batch.clear();
        self.batch = batch;
    }

    pub(crate) fn cancel(&mut self, id: usize) {
        if self.ops.get(id).is_none() {
            return;
        }
        let entry = opcode::AsyncCancel::new(id as u64)
            .build()
            .user_data(CANCEL_TAG | id as u64);
        if self.push(entry).is_err() {
            return;
        }
        for _ in 0..CANCEL_ROUNDS {
            if self.ops.get(id).is_none() {
                return;
            }
            if self.wait(1).is_err() {
                return;
            }
            self.reap();
        }
    }

    pub(crate) fn wait(&mut self, want: usize) -> Result<()> {
        loop {
            match self.ring.submit_and_wait(want) {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(Error::Io(error)),
            }
        }
    }

    pub(crate) fn ensure_wake_armed(&mut self) -> Result<()> {
        if self.wake_op.is_some() {
            Ok(())
        } else {
            self.arm_wake()
        }
    }

    pub(crate) fn clear(&mut self) {
        self.ops.clear();
        self.wake_op = None;
    }

    fn arm_wake(&mut self) -> Result<()> {
        let id = match self.wake_op {
            Some(id) => id,
            None => {
                let id = self.ops.insert(OpKind::Wake);
                self.wake_op = Some(id);
                id
            }
        };
        let entry = opcode::PollAdd::new(types::Fd(self.wake.fd()), libc::POLLIN as u32)
            .build()
            .user_data(id as u64);
        if let Err(error) = self.push(entry) {
            if self.wake_op.take() == Some(id) {
                self.ops.remove(id);
            }
            return Err(error);
        }
        Ok(())
    }

    fn submit_accept_poll(&mut self, slot: &Arc<AcceptSlot>) {
        if slot.is_closed() {
            return;
        }
        let id = self.ops.insert(OpKind::AcceptPoll(Arc::clone(slot)));
        let entry = opcode::PollAdd::new(types::Fd(slot.fd()), libc::POLLIN as u32)
            .build()
            .user_data(id as u64);
        if let Err(error) = self.push(entry) {
            self.ops.remove(id);
            slot.fail(error);
            slot.wake_waiters();
            return;
        }
        slot.set_poll_id(id, self.runtime);
    }

    fn schedule_recv_rearm(&mut self, slot: &Rc<RecvSlot>) {
        if !slot.wants_arm() {
            return;
        }
        let pool = Rc::clone(slot.pool());
        if !pool.has_free() {
            pool.wait_for_buffer(slot);
            return;
        }
        self.arm_recv(slot);
    }

    fn submit_accept(&mut self, slot: &Arc<AcceptSlot>) {
        if slot.is_closed() {
            return;
        }
        let id = self.ops.insert(OpKind::Accept(Arc::clone(slot)));
        let entry = opcode::AcceptMulti::new(types::Fd(slot.fd()))
            .build()
            .user_data(id as u64);
        if let Err(error) = self.push(entry) {
            self.ops.remove(id);
            slot.fail(error);
            slot.wake_waiters();
            return;
        }
        slot.set_accept_id(id, self.runtime);
    }

    fn dispatch(&mut self, user_data: u64, result: i32, flags: u32) {
        if user_data & CANCEL_TAG != 0 {
            return;
        }
        let id = user_data as usize;
        let action = match self.ops.get(id) {
            None => return,
            Some(OpKind::Request(completion)) => Action::Request(Rc::clone(completion)),
            Some(OpKind::ZeroCopy { completion, state }) => Action::ZeroCopy {
                completion: Rc::clone(completion),
                state: Rc::clone(state),
            },
            Some(OpKind::Accept(slot)) => Action::Accept(Arc::clone(slot)),
            Some(OpKind::AcceptPoll(slot)) => Action::AcceptPoll(Arc::clone(slot)),
            Some(OpKind::Recv(slot)) => Action::Recv(Rc::clone(slot)),
            Some(OpKind::Wake) => Action::Wake,
        };
        match action {
            Action::Request(completion) => {
                self.ops.remove(id);
                if let Some(waker) = completion.complete(result) {
                    waker.wake();
                }
            }
            Action::ZeroCopy { completion, state } => {
                if cqueue::notif(flags) {
                    self.ops.remove(id);
                    let result = state.sent().unwrap_or(0);
                    if let Some(waker) = completion.complete(result) {
                        waker.wake();
                    }
                } else {
                    state.set_sent(result);
                    if !cqueue::more(flags) {
                        self.ops.remove(id);
                        if let Some(waker) = completion.complete(result) {
                            waker.wake();
                        }
                    }
                }
            }
            Action::Recv(slot) => {
                if matches!(slot.on_completion(result, flags), RecvStep::Continue) {
                    return;
                }
                self.ops.remove(id);
                self.schedule_recv_rearm(&slot);
            }
            Action::Accept(slot) => {
                let more = cqueue::more(flags);
                if more {
                    if matches!(slot.on_completion(result, true), AcceptStep::Stop) {
                        self.ops.remove(id);
                        self.cancel(id);
                    }
                } else {
                    self.ops.remove(id);
                    match slot.on_completion(result, false) {
                        AcceptStep::Keep => {}
                        AcceptStep::Resubmit => self.submit_accept(&slot),
                        AcceptStep::WaitReadable => self.submit_accept_poll(&slot),
                        AcceptStep::Stop => {}
                    }
                }
            }
            Action::AcceptPoll(slot) => {
                self.ops.remove(id);
                slot.clear_poll();
                if result >= 0 {
                    self.submit_accept(&slot);
                } else {
                    slot.fail(Error::from_raw_os_error(-result));
                    slot.wake_waiters();
                }
            }
            Action::Wake => {
                let _ = self.wake.drain_eventfd();
                let _ = self.arm_wake();
            }
        }
    }

    fn push(&mut self, entry: squeue::Entry) -> Result<()> {
        for _ in 0..PUSH_RETRIES {
            let pushed = {
                let mut queue = self.ring.submission();
                // SAFETY: resources referenced by the SQE are owned by the matching slab entry
                // and stay alive until its CQE is reaped.
                unsafe { queue.push(&entry) }.is_ok()
            };
            if pushed {
                return Ok(());
            }
            self.submit()?;
        }
        Err(Error::QueueFull)
    }

    fn submit(&mut self) -> Result<()> {
        loop {
            match self.ring.submit() {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(Error::Io(error)),
            }
        }
    }
}
