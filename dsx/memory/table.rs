//! A table of the kernel's process that is as long as the guest's memory asks for, and takes the
//! host's memory only for the parts of it that are in use.
//!
//! It reads as zeros where nothing was written. A part is there from [`Table::have`] until
//! [`Table::let_go`], and only such a part may be touched: a host may keep a page's memory for a
//! read of it alone (Windows does, and so does macOS), and Windows sets memory aside for a page
//! from the moment it can be touched.
//!
//! Such a table can lie behind the kernel's pool ([`Table::beside`]). The host then gives it in pieces
//! that another process can be given too, for the kernel's code that runs there.

use crate::Pool;
use std::io::Result;

#[cfg_attr(windows, path = "table.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "table.linux.rs")]
#[cfg_attr(target_os = "macos", path = "table.macos.rs")]
mod host;

/// The addresses of a table. None of it is there at first.
pub struct Table {
    base: *mut u8,
    len: usize,
    /// What the table is a part of, where it lies behind a pool: its addresses are not its own, and
    /// it begins at the byte of that number, counted from the pool's first page.
    #[cfg(any(windows, target_os = "macos"))]
    behind: Option<(std::sync::Arc<crate::pool::Behind>, u64)>,
}

// SAFETY: the addresses are raw memory reached through pointers the callers answer for.
unsafe impl Send for Table {}
// SAFETY: as above.
unsafe impl Sync for Table {}

impl Table {
    /// The least the host gives and takes back of a table, in bytes.
    pub fn part() -> usize {
        host::page()
    }

    /// A table of `len` bytes, of which none is there yet.
    pub fn new(len: usize) -> Result<Self> {
        let len = len.max(1).next_multiple_of(Self::part());
        Ok(Self {
            base: host::reserve(len)?,
            len,
            #[cfg(any(windows, target_os = "macos"))]
            behind: None,
        })
    }

    /// A table of `len` bytes, of which none is there yet, behind `pool` where it was made with room
    /// for one ([`Pool::for_kernel_with_window`]), which holds one table. Anywhere else it is as
    /// [`Table::new`] makes it.
    pub fn beside(pool: &Pool, len: usize) -> Result<Self> {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some((behind, tables)) = pool.behind().and_then(|it| Some((it, it.tables()?))) {
            if len as u64 > tables.room() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "the room behind the pool is too short for the table",
                ));
            }
            return Ok(Self {
                base: tables.base(),
                len: len.max(1).next_multiple_of(Self::part()),
                behind: Some((behind.clone(), pool.window_at() + behind.len())),
            });
        }
        let _ = pool;
        Self::new(len)
    }

    /// How many bytes the host set aside for the table beyond what is there, which is `there` bytes.
    /// Always none but behind a pool.
    pub fn promised(&self, there: u64) -> u64 {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(tables) = self.behind.as_ref().and_then(|(it, _)| it.tables()) {
            return tables.promised().saturating_sub(there);
        }
        let _ = there;
        0
    }

    /// Where the table begins.
    pub fn address(&self) -> *mut u8 {
        self.base
    }

    /// Every other process let go of the pieces `gone`, as [`Table::let_go`] named them. The host has
    /// all of those back that the table has nothing in by now.
    pub fn release(&self, gone: &[(u64, u64)]) -> Result<()> {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some((behind, from)) = &self.behind {
            if let Some(tables) = behind.tables() {
                return tables.release(gone.iter().map(|&(place, made)| (place - from, made)));
            }
        }
        let _ = gone;
        Ok(())
    }

    fn check(&self, at: usize, len: usize) {
        assert!(at % Self::part() == 0 && len % Self::part() == 0 && len != 0);
        assert!(at.checked_add(len).is_some_and(|end| end <= self.len));
    }

    /// Has the `len` bytes from `at`, whole parts, be there. A part that was not reads as zeros;
    /// one that was keeps what is in it. Fails when the host has no memory left for them.
    pub fn have(&self, at: usize, len: usize) -> Result<()> {
        self.check(at, len);
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(tables) = self.behind.as_ref().and_then(|(it, _)| it.tables()) {
            return tables.have(at as u64, len as u64);
        }
        // SAFETY: the range is inside the table.
        unsafe { host::have(self.base.add(at), len) }
    }

    /// Gives the host back the `len` bytes from `at`, whole parts, with what is in them. Returns the
    /// pieces that other processes may have been given and are to let go of, by their places counted
    /// from the pool's first page and with their numbers, as [`Pool::give_back`] does. A table that
    /// is not behind a pool has none.
    ///
    /// # Safety
    ///
    /// Nobody touches them from now until [`Table::have`] had them be there again.
    pub unsafe fn let_go(&self, at: usize, len: usize) -> Result<Vec<(u64, u64)>> {
        self.check(at, len);
        #[cfg(any(windows, target_os = "macos"))]
        if let Some((behind, from)) = &self.behind {
            if let Some(tables) = behind.tables() {
                let mut gone = tables.let_go(at as u64, len as u64)?;
                gone.iter_mut().for_each(|(place, _)| *place += from);
                return Ok(gone);
            }
        }
        // SAFETY: the range is inside the table, and the caller's contract.
        unsafe { host::let_go(self.base.add(at), len) }.map(|()| Vec::new())
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        // The addresses behind a pool go with the pool.
        #[cfg(any(windows, target_os = "macos"))]
        if self.behind.is_some() {
            return;
        }
        // SAFETY: the addresses are this value's own, which nobody has any more.
        unsafe { host::release(self.base, self.len) }
    }
}
