//! The memory of the guest's kernel in one compartment: which of its pieces are attached, and the slots
//! of the threads whose calls go to its code there. The same on every processor.

use crate::door::{Slot, SLOTS};
use crate::inside::{Cost, Inside, PIECE};
use crate::pages::Pages;
use crate::partition::{Compartment, Error, Hypervisor};
use dsx_memory::Memory;
use std::collections::{btree_map::Entry, BTreeMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

/// What attaching the kernel's memory fails with when the compartment has no place for it.
pub(crate) const NO_PLACE: Error = Error {
    call: "attaching the kernel's memory where it has no place",
    code: 0,
};

/// A part of the kernel's memory that is attached.
#[derive(Clone, Copy)]
struct Attached {
    /// Where this process has it, and how long it is.
    at: u64,
    len: u64,
    /// Whether it is addresses that pieces come to and go from
    /// ([`KernelMemory::attach_around`]).
    addresses: bool,
}

pub(crate) struct KernelMemory {
    /// Where the kernel is in the compartment.
    pub(crate) inside: Inside,
    // The slots of the threads, a page of the host's for as many as it holds, made when the first of
    // them needs it.
    slots: Mutex<BTreeMap<usize, Pages>>,
    // What of the kernel's memory is attached, by where each part begins in it.
    pieces: Mutex<BTreeMap<u64, Attached>>,
    // The host refused addresses that have no memory yet: each piece is attached by itself.
    piecewise: AtomicBool,
}

impl KernelMemory {
    pub(crate) fn new(inside: Inside) -> Self {
        KernelMemory {
            inside,
            slots: Mutex::default(),
            pieces: Mutex::default(),
            piecewise: AtomicBool::new(false),
        }
    }

    fn pieces(&self) -> MutexGuard<'_, BTreeMap<u64, Attached>> {
        self.pieces.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Attaches `len` bytes at `memory` to `host` as the kernel's own from byte `from` of its memory on,
    /// in whole pieces ([`PIECE`]). What holds code or read-only data is given for reading alone.
    ///
    /// # Safety
    /// `memory` stays valid until it is detached or the compartment is dropped.
    pub(crate) unsafe fn attach<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        from: u64,
        memory: *mut u8,
        len: usize,
    ) -> Result<(), Error> {
        let at = self.inside.place(from, len as u64).ok_or(NO_PLACE)?;
        let write = !self.inside.is_constant(from, len as u64);
        let mut pieces = self.pieces();
        // SAFETY: the caller's contract is this method's own.
        unsafe { host.attach(at, memory, len, write)? };
        let attached = Attached {
            at: memory as u64,
            len: len as u64,
            addresses: false,
        };
        pieces.insert(from, attached);
        Ok(())
    }

    /// Attaches the piece from byte `from` of the kernel's memory, which this process has at `base`, and
    /// with it the addresses of the others near it that are data too, where the host takes addresses.
    ///
    /// # Safety
    /// The addresses of the kernel's memory from `base` on are reserved for it until the compartment is
    /// dropped: also while nothing is there, they are nobody else's.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) unsafe fn attach_around<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        from: u64,
        base: *mut u8,
    ) -> Result<(), Error> {
        let all = self.inside.around(from).ok_or(NO_PLACE)?;
        let len = all.end - all.start;
        let alone = len == PIECE || self.piecewise.load(Ordering::Relaxed);
        if !alone {
            let at = self.inside.place(all.start, len).ok_or(NO_PLACE)?;
            let memory = base.wrapping_add(all.start as usize);
            let mut pieces = self.pieces();
            // SAFETY: the caller's contract is this method's own.
            if unsafe { host.attach_addresses(at, memory, len as usize) }.is_ok() {
                let attached = Attached {
                    at: memory as u64,
                    len,
                    addresses: true,
                };
                pieces.insert(all.start, attached);
                return Ok(());
            }
            self.piecewise.store(true, Ordering::Relaxed);
        }
        // SAFETY: as above.
        unsafe { self.attach(host, from, base.wrapping_add(from as usize), PIECE as usize) }
    }

    /// Whether the piece of the kernel's memory from byte `from` on is attached, or its addresses are.
    pub(crate) fn has(&self, from: u64) -> bool {
        (self.pieces().range(..=from).next_back())
            .is_some_and(|(start, attached)| from - start < attached.len)
    }

    /// Takes away what one [`KernelMemory::attach`] attached from byte `from` on.
    pub(crate) fn detach<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        from: u64,
        len: usize,
    ) -> Result<(), Error> {
        let at = self.inside.place(from, len as u64).ok_or(NO_PLACE)?;
        let mut pieces = self.pieces();
        host.detach(at, len as u64)?;
        pieces.remove(&from);
        Ok(())
    }

    /// Takes away every piece of the kernel's that is in `memory`, which is to go. Addresses that were
    /// attached with others stay, and the kernel's code has the piece until its memory goes from them.
    pub(crate) fn let_go_of<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        memory: Memory,
    ) -> Result<(), Error> {
        let (first, end) = (memory.base as u64, memory.base as u64 + memory.len);
        let gone: Vec<(u64, u64)> = (self.pieces().iter())
            .filter(|(_, it)| match it.addresses {
                true => first <= it.at && it.at + it.len <= end,
                false => it.at < end && first < it.at + it.len,
            })
            .map(|(&from, it)| (from, it.len))
            .collect();
        for (from, len) in gone {
            self.detach(host, from, len as usize)?;
        }
        Ok(())
    }

    /// What the kernel's memory costs `host` now.
    pub(crate) fn cost<H: Hypervisor>(&self, host: &Compartment<H>) -> Cost {
        let attached = host.attached_from(self.inside.at());
        self.inside.cost(attached.into_iter())
    }

    /// The first byte of the piece of the kernel's memory that has its place at `at` of the compartment.
    /// `None` for what is not the kernel's.
    pub(crate) fn piece_at(&self, at: u64) -> Option<u64> {
        self.inside.has(at).then(|| {
            let from = self.inside.byte_at(at);
            from - from % PIECE
        })
    }

    /// The slot of the thread in `place`. It is there as long as this is, and so as `host`.
    pub(crate) fn slot<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        place: usize,
    ) -> Result<*mut Slot, Error> {
        let in_page = H::GRAIN as usize / size_of::<Slot>();
        let mut slots = self.slots.lock().unwrap_or_else(|held| held.into_inner());
        let page = place / in_page;
        let pages = match slots.entry(page) {
            Entry::Occupied(there) => there.into_mut(),
            Entry::Vacant(room) => {
                let pages = Pages::new(H::GRAIN as usize);
                let at = SLOTS + page as u64 * H::GRAIN;
                // SAFETY: the compartment keeps the page for longer than its host's part.
                unsafe { host.attach(at, pages.start, pages.len(), true)? };
                room.insert(pages)
            }
        };
        let slot = pages.start.cast::<Slot>();
        // SAFETY: the page holds that many slots.
        Ok(unsafe { slot.add(place % in_page) })
    }
}
