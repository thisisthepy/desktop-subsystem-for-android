//! Pieces of a pool side by side on macOS: one range of addresses for all of them, and in it a
//! mapping of each piece from the pool's memory entry that holds it. The pages are the entry's,
//! so the kernel, the guest processes and this view all have the same ones, and none is touched
//! by this.

use crate::mach;
use crate::{Pool, VIEW};
use std::io::{Error, ErrorKind, Result};

pub(super) struct View {
    base: *mut u8,
    len: usize,
}

// SAFETY: the view is raw memory reached through pointers its users answer for.
unsafe impl Send for View {}
// SAFETY: as above.
unsafe impl Sync for View {}

impl View {
    pub(super) fn new(pool: &Pool, pieces: &[u64]) -> Result<Self> {
        let piece = VIEW as usize;
        let len = pieces.len() * piece;
        // From here the range is the value's, and goes with it on failure.
        let view = Self {
            base: mach::reserve(len as u64)?,
            len,
        };
        let access = mach::VM_PROT_READ | mach::VM_PROT_WRITE;
        for (index, &at) in pieces.iter().enumerate() {
            // A piece never lies across two entries: each holds whole pieces.
            let entry = *(pool.entries().get((at / mach::ENTRY) as usize)).ok_or_else(|| {
                Error::new(ErrorKind::InvalidInput, "the piece is not inside the pool")
            })?;
            // SAFETY: one piece of the range taken above.
            unsafe {
                mach::map_at(
                    view.base.add(index * piece),
                    entry,
                    at % mach::ENTRY,
                    VIEW,
                    access,
                    access,
                )?
            };
        }
        Ok(view)
    }

    pub(super) fn base(&self) -> *mut u8 {
        self.base
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: the range is this value's own, the pieces' mappings with it.
        unsafe { libc::munmap(self.base.cast(), self.len) };
    }
}
