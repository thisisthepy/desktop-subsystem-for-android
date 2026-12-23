//! A window on macOS: addresses that reach nothing, over which parts of the pool's memory entries
//! are mapped where the kernel asks.
//!
//! The host maps whole pages of its own, 16 KiB: the kernel on this host places what it shows in
//! its window in runs of whole host pages, from whole host pages of its memory. The host never
//! lets memory be written and run at once, and neither does the kernel ask for it here: code it
//! writes, it writes through its memory and runs through the window.

use crate::mach::{self, Port};
use crate::Access;
use std::io::{Error, ErrorKind, Result};

pub(crate) struct Range {
    base: *mut u8,
    len: usize,
}

// SAFETY: the range is raw addresses reached through pointers the callers answer for.
unsafe impl Send for Range {}
// SAFETY: as above.
unsafe impl Sync for Range {}

impl Range {
    pub(crate) fn reserve(len: u64) -> Result<Self> {
        let len = len.next_multiple_of(mach::host_page());
        Ok(Self {
            base: mach::reserve(len)?,
            len: len as usize,
        })
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    /// Shows the `len` bytes of the pool whose entries are `entries` from byte `from` at `at`.
    pub(crate) fn show(
        &self,
        at: u64,
        entries: &[Port],
        from: u64,
        len: u64,
        access: Access,
    ) -> Result<()> {
        let host_page = mach::host_page();
        if at % host_page != 0 || from % host_page != 0 || len % host_page != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the host shows memory in whole pages of its own",
            ));
        }
        if access.write && access.execute {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "the host never lets memory be written and run at once",
            ));
        }
        let protection = mach::VM_PROT_READ
            | if access.write { mach::VM_PROT_WRITE } else { 0 }
            | if access.execute {
                mach::VM_PROT_EXECUTE
            } else {
                0
            };
        let mut done = 0;
        while done < len {
            let byte = from + done;
            let (index, offset) = ((byte / mach::ENTRY) as usize, byte % mach::ENTRY);
            let entry = *entries.get(index).ok_or_else(|| {
                Error::new(ErrorKind::InvalidInput, "the pages are not inside the pool")
            })?;
            let here = (mach::ENTRY - offset).min(len - done);
            // SAFETY: the range is inside this window, as `Window` checked, so the mapping
            // replaces only what the window had there.
            unsafe {
                mach::map_at(
                    self.base.add((at + done) as usize),
                    entry,
                    offset,
                    here,
                    protection,
                    protection,
                )?
            };
            done += here;
        }
        Ok(())
    }

    pub(crate) fn hide(&self, at: u64, len: u64) -> Result<()> {
        let host_page = mach::host_page();
        if at % host_page != 0 || len % host_page != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the host shows memory in whole pages of its own",
            ));
        }
        // SAFETY: as in `show`: the range is inside this window.
        unsafe { mach::nothing_at(self.base.add(at as usize), len) }
    }
}

impl Drop for Range {
    fn drop(&mut self) {
        // SAFETY: the range is this value's own.
        unsafe {
            libc::munmap(self.base.cast(), self.len);
        }
    }
}
