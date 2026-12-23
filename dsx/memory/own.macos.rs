//! A process's own pages on macOS: a named memory entry that the guest process makes, so the host
//! counts its pages as that process's, once, also while the kernel's process maps it too.
//!
//! The pages lie side by side from the first ([`crate::slots`]), so a host page of 16 KiB holds
//! four of them. A host page goes back to the host once all four are free
//! ([`crate::groups::Groups`]); a free page whose host page is not free yet is zeroed in place.

use crate::groups::{Groups, Turn};
use crate::mach::{self, Port};
use std::io::Result;
use std::sync::Mutex;

pub(crate) struct Reserved {
    entry: Port,
    base: *mut u8,
    len: usize,
    groups: Mutex<Groups>,
}

// SAFETY: the addresses are raw memory reached through pointers the callers answer for; the port
// is a name any thread of the process may use.
unsafe impl Send for Reserved {}
// SAFETY: as above.
unsafe impl Sync for Reserved {}

impl Reserved {
    pub(crate) fn new(len: usize) -> Result<Self> {
        let host_page = mach::host_page();
        let len = (len as u64).next_multiple_of(host_page);
        let entry = mach::make_entry(len, false)?;
        let base = match mach::map_anywhere(entry, 0, len, mach::VM_PROT_READ | mach::VM_PROT_WRITE)
        {
            Ok(base) => base,
            Err(error) => {
                mach::release(entry);
                return Err(error);
            }
        };
        Ok(Self {
            entry,
            base,
            len: len as usize,
            groups: Mutex::new(Groups::new(len, host_page)),
        })
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    pub(crate) fn entry(&self) -> Port {
        self.entry
    }

    /// Marks the pages used; a host page among them that went back counts in the footprint
    /// again before anything is written to it.
    pub(crate) fn commit(&self, at: usize, len: usize) -> Result<()> {
        let mut groups = self.groups.lock().unwrap_or_else(|held| held.into_inner());
        let host_page = groups.host_page();
        let mut failed = None;
        groups.take(at as u64, len as u64, |turn| {
            if let Turn::Reuse(group) = turn {
                // SAFETY: a whole host page of the addresses.
                let reused = unsafe { mach::reuse(self.base.add(group as usize), host_page) };
                failed = failed.take().or(reused.err());
            }
        });
        failed.map_or(Ok(()), Err)
    }

    /// Gives the pages back: whole host pages to the host, the others as zeros in place.
    pub(crate) fn decommit(&self, at: usize, len: usize) -> Result<()> {
        let mut groups = self.groups.lock().unwrap_or_else(|held| held.into_inner());
        let host_page = groups.host_page();
        let (at, len) = (at as u64, len as u64);
        let mut gone = Vec::new();
        groups.free(at, len, |turn| {
            if let Turn::GiveBack(group) = turn {
                gone.push(group);
            }
        });
        let mut failed = None;
        let mut page = at;
        while page < at + len {
            let group = page - page % host_page;
            let end = (group + host_page).min(at + len);
            // SAFETY: the bytes are inside the addresses; the caller detached the pages, and
            // nothing reads what was in them.
            let done = unsafe {
                // They were found in order.
                match (gone.binary_search(&group).is_ok(), groups.gone(group)) {
                    (true, _) => mach::give_back(self.base.add(group as usize), host_page),
                    (false, true) => Ok(()),
                    (false, false) => {
                        self.base
                            .add(page as usize)
                            .write_bytes(0, (end - page) as usize);
                        Ok(())
                    }
                }
            };
            failed = failed.take().or(done.err());
            page = end;
        }
        failed.map_or(Ok(()), Err)
    }

    /// Gives back every page that was ever used, to the end of the last host page that held one:
    /// the places past it were never touched.
    pub(crate) fn empty(&self) -> Result<()> {
        let used = {
            let groups = self.groups.lock().unwrap_or_else(|held| held.into_inner());
            groups.used()
        };
        self.decommit(0, used as usize)
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        // SAFETY: the mapping and the port are this value's own.
        unsafe { libc::munmap(self.base.cast(), self.len) };
        mach::release(self.entry);
    }
}
