//! Пул provided-буферов для `RecvMulti`.
//!
//! Пул общий на worker (один `bgid` на io_uring), а не на соединение:
//! регистрация кольца буферов — отдельный syscall, поэтому per-connection
//! группа дорога при accept, а `bgid` ограничен 16 битами. Общий пул
//! позволяет буферу перейти от одного соединения к другому без
//! перерегистрации; от голодания защищают счётчик свободных буферов и
//! очередь ожидающих соединений, а лимит очереди на соединение и лимит
//! spill-памяти ограничивают удержание данных.

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::cell::{Cell, RefCell, UnsafeCell};
use std::mem;
use std::rc::{Rc, Weak};

use io_uring::types::BufRingEntry;
use io_uring::IoUring;

use crate::error::{Error, Result};
use crate::tcp::recv::RecvSlot;

pub(crate) const BUFFER_SIZE: usize = 2 * 1024;
pub(crate) const BUFFER_COUNT: u16 = 16;

const DEFAULT_PAGE_SIZE: usize = 4096;

struct RingMemory {
    pointer: *mut BufRingEntry,
    layout: Layout,
}

impl RingMemory {
    fn new(entries: u16) -> Result<Self> {
        let size = usize::from(entries)
            .checked_mul(mem::size_of::<BufRingEntry>())
            .ok_or(Error::InvalidInput("размер кольца буферов переполнен"))?;
        let layout = Layout::from_size_align(size, page_size())
            .map_err(|_| Error::InvalidInput("некорректный размер кольца буферов"))?;
        if layout.size() == 0 {
            return Err(Error::InvalidInput(
                "размер кольца буферов не может быть нулевым",
            ));
        }
        // SAFETY: layout has non-zero size and is valid by construction.
        let pointer = unsafe { alloc_zeroed(layout) }.cast::<BufRingEntry>();
        if pointer.is_null() {
            return Err(Error::Io(std::io::Error::other(
                "не удалось выделить кольцо provided-буферов",
            )));
        }
        Ok(Self { pointer, layout })
    }

    fn address(&self) -> u64 {
        self.pointer as u64
    }

    fn entry(&self, index: u16) -> *mut BufRingEntry {
        // SAFETY: index is masked by the caller against the ring length, so the
        // returned pointer stays inside the allocation.
        unsafe { self.pointer.add(index as usize) }
    }
}

impl Drop for RingMemory {
    fn drop(&mut self) {
        // SAFETY: pointer and layout were produced by the same allocation.
        unsafe { dealloc(self.pointer.cast(), self.layout) };
    }
}

fn page_size() -> usize {
    // SAFETY: sysconf is thread-safe and does not touch memory we own.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size <= 0 {
        DEFAULT_PAGE_SIZE
    } else {
        size as usize
    }
}

pub(crate) struct BufferPool {
    bgid: u16,
    entries: u16,
    mask: u16,
    ring: RingMemory,
    buffers: Vec<UnsafeCell<Box<[u8]>>>,
    tail: Cell<u16>,
    free: Cell<u16>,
    waiters: RefCell<Vec<Weak<RecvSlot>>>,
}

impl BufferPool {
    pub(crate) fn new(
        ring: &IoUring,
        bgid: u16,
        entries: u16,
        buffer_size: usize,
    ) -> Result<Rc<Self>> {
        if entries == 0 || !entries.is_power_of_two() {
            return Err(Error::InvalidInput(
                "число provided-буферов должно быть степенью двойки",
            ));
        }
        if buffer_size == 0 {
            return Err(Error::InvalidInput(
                "размер provided-буфера не может быть нулевым",
            ));
        }
        let memory = RingMemory::new(entries)?;
        let buffers: Vec<UnsafeCell<Box<[u8]>>> = (0..entries)
            .map(|_| UnsafeCell::new(vec![0u8; buffer_size].into_boxed_slice()))
            .collect();
        let pool = Rc::new(Self {
            bgid,
            entries,
            mask: entries - 1,
            ring: memory,
            buffers,
            tail: Cell::new(0),
            free: Cell::new(entries),
            waiters: RefCell::new(Vec::new()),
        });
        pool.publish_all();
        // SAFETY: the ring lives in `pool.ring`, is page aligned, holds `entries`
        // initialized entries and stays alive until this pool is dropped. The
        // registration is released with the io_uring instance.
        unsafe {
            ring.submitter()
                .register_buf_ring_with_flags(pool.ring.address(), entries, bgid, 0)
        }
        .map_err(Error::Io)?;
        Ok(pool)
    }

    pub(crate) fn bgid(&self) -> u16 {
        self.bgid
    }

    pub(crate) fn buffer(&self, bid: u16) -> Option<&[u8]> {
        let buffer = self.buffers.get(bid as usize)?;
        // SAFETY: the kernel writes into a provided buffer only while it owns the
        // buffer; after the matching CQE the data is stable until it is returned
        // to the ring, which never happens while a reader holds this slice.
        Some(unsafe { &*buffer.get() })
    }

    pub(crate) fn has_free(&self) -> bool {
        self.free.get() > 0
    }

    fn publish_all(&self) {
        let mut tail = 0u16;
        for bid in 0..self.entries {
            self.write_entry(tail, bid);
            tail = tail.wrapping_add(1);
        }
        self.publish_tail(tail);
        self.tail.set(tail);
    }

    fn write_entry(&self, tail: u16, bid: u16) {
        let Some(buffer) = self.buffers.get(bid as usize) else {
            return;
        };
        // SAFETY: buffers are allocated once and never moved, so the raw pointer
        // stays valid for the lifetime of the pool.
        let buffer = unsafe { &*buffer.get() };
        // SAFETY: the slot at `tail & mask` has already been consumed by the
        // kernel (at most `entries` buffers are outstanding), so writing it does
        // not race with buffer selection.
        let entry = unsafe { &mut *self.ring.entry(tail & self.mask) };
        entry.set_addr(buffer.as_ptr() as u64);
        entry.set_len(buffer.len() as u32);
        entry.set_bid(bid);
    }

    fn publish_tail(&self, tail: u16) {
        // SAFETY: `ring` points to the registered buffer ring, and every entry
        // before `tail` is initialized.
        unsafe { BufRingEntry::publish_tail(self.ring.pointer, tail) };
    }

    pub(crate) fn mark_consumed(&self) {
        self.free.set(self.free.get().saturating_sub(1));
    }

    pub(crate) fn return_buffer(&self, bid: u16) {
        if bid >= self.entries {
            return;
        }
        let tail = self.tail.get();
        self.write_entry(tail, bid);
        let next = tail.wrapping_add(1);
        self.tail.set(next);
        self.publish_tail(next);
        self.free
            .set(self.free.get().saturating_add(1).min(self.entries));
    }

    pub(crate) fn wait_for_buffer(&self, slot: &Rc<RecvSlot>) {
        if !slot.begin_waiting() {
            return;
        }
        self.waiters.borrow_mut().push(Rc::downgrade(slot));
    }

    pub(crate) fn take_waiters(&self) -> Vec<Rc<RecvSlot>> {
        let available = usize::from(self.free.get());
        if available == 0 {
            return Vec::new();
        }
        let mut waiters = self.waiters.borrow_mut();
        if waiters.is_empty() {
            return Vec::new();
        }
        let mut ready = Vec::with_capacity(available.min(waiters.len()));
        while ready.len() < available {
            let Some(weak) = waiters.pop() else {
                break;
            };
            let Some(slot) = weak.upgrade() else {
                continue;
            };
            if slot.end_waiting() {
                ready.push(slot);
            }
        }
        ready
    }
}
