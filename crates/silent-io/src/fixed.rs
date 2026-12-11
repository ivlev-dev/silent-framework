use std::cell::{RefCell, UnsafeCell};
use std::rc::Rc;

use io_uring::IoUring;

use crate::error::{Error, Result};

pub(crate) const SLOT_COUNT: u16 = 64;
pub(crate) const SLOT_SIZE: usize = 8 * 1024;

pub(crate) struct FixedBuffers {
    slots: Vec<UnsafeCell<Box<[u8]>>>,
    free: RefCell<Vec<u16>>,
    registered: bool,
}

impl FixedBuffers {
    pub(crate) fn new(ring: &IoUring) -> Rc<Self> {
        let slots: Vec<UnsafeCell<Box<[u8]>>> = (0..SLOT_COUNT)
            .map(|_| UnsafeCell::new(vec![0u8; SLOT_SIZE].into_boxed_slice()))
            .collect();
        let iovecs: Vec<libc::iovec> = slots
            .iter()
            .map(|slot| {
                // SAFETY: slots are allocated once and never move, so the raw
                // pointer is valid for as long as the pool is alive.
                let slot = unsafe { &*slot.get() };
                libc::iovec {
                    iov_base: slot.as_ptr().cast_mut().cast(),
                    iov_len: slot.len(),
                }
            })
            .collect();
        // SAFETY: every iovec points to a stable heap allocation owned by
        // `slots`, which lives until the fixed-buffer pool is dropped; the ring
        // is destroyed no later than the pool.
        let registered = unsafe { ring.submitter().register_buffers(&iovecs) }.is_ok();
        let free = if registered {
            (0..SLOT_COUNT).collect()
        } else {
            Vec::new()
        };
        Rc::new(Self {
            slots,
            free: RefCell::new(free),
            registered,
        })
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.registered
    }

    pub(crate) fn try_lease(self: &Rc<Self>) -> Option<FixedLease> {
        let index = self.free.borrow_mut().pop()?;
        Some(FixedLease {
            pool: Rc::clone(self),
            index,
        })
    }

    fn release(&self, index: u16) {
        let mut free = self.free.borrow_mut();
        if !free.contains(&index) {
            free.push(index);
        }
    }

    fn slot(&self, index: u16) -> Option<&[u8]> {
        let slot = self.slots.get(index as usize)?;
        // SAFETY: the slot is stable and only written through the unique lease.
        Some(unsafe { &*slot.get() })
    }
}

pub(crate) struct FixedLease {
    pool: Rc<FixedBuffers>,
    index: u16,
}

impl FixedLease {
    pub(crate) fn index(&self) -> u16 {
        self.index
    }

    pub(crate) fn capacity(&self) -> usize {
        self.pool.slot(self.index).map_or(0, <[u8]>::len)
    }

    pub(crate) fn pointer(&self) -> *const u8 {
        self.pool
            .slot(self.index)
            .map_or(std::ptr::null(), <[u8]>::as_ptr)
    }

    pub(crate) fn fill(&self, data: &[u8]) -> Result<()> {
        let slot = self
            .pool
            .slot(self.index)
            .ok_or(Error::InvalidInput("registered-буфер недоступен"))?;
        if data.len() > slot.len() {
            return Err(Error::InvalidInput(
                "данные не помещаются в registered-буфер",
            ));
        }
        // SAFETY: the lease grants exclusive access to this slot, so no other
        // reader observes the buffer while it is being filled; the kernel reads
        // it only after the write request is submitted.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), slot.as_ptr().cast_mut(), data.len())
        };
        Ok(())
    }
}

impl Drop for FixedLease {
    fn drop(&mut self) {
        self.pool.release(self.index);
    }
}
