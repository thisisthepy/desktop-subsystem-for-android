//! A window on macOS: addresses that reach nothing, over which parts of the pool are mapped a second
//! time where the kernel asks, in one call for however many pieces of the pool they are in.
//!
//! The host maps whole pages of its own, 16 KiB: the kernel on this host places what it shows in
//! its window in runs of whole host pages, from whole host pages of its memory. The host never
//! lets memory be written and run at once, and neither does the kernel ask for it here: code it
//! writes, it writes through its memory and runs through the window.

use crate::mach;
use crate::pool::Behind;
use crate::Access;
use std::io::{Error, ErrorKind, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) struct Range {
    base: *mut u8,
    len: usize,
    own: Mutex<Own>,
    // Where that part is in pieces instead, which the pool before the window knows as well.
    behind: Option<Arc<Behind>>,
}

/// The part of a window that is memory of this process's own.
#[derive(Default)]
struct Own {
    from: u64,
    len: u64,
    /// A bit for each host page of it that is a mapping by itself ([`mach::own_page`]).
    apart: Vec<u64>,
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
            own: Mutex::default(),
            behind: None,
        })
    }

    /// The window that `behind` has the addresses of.
    pub(crate) fn over(behind: Arc<Behind>) -> Self {
        Self {
            base: behind.base(),
            len: behind.len() as usize,
            own: Mutex::default(),
            behind: Some(behind),
        }
    }

    /// Has the byte at `at` be there after the host refused a touch of it, where the window's own memory is
    /// in pieces. Whether the touch can be done now. It allocates nothing: a fault's handler calls it.
    pub(crate) fn touched(&self, at: u64) -> bool {
        (self.behind.as_ref().and_then(|behind| behind.own()))
            .is_some_and(|(start, pieces)| pieces.touched(at - start))
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    /// Shows the `len` bytes at `from`, which are there in a pool of this process, at `at`.
    pub(crate) fn show(&self, at: u64, from: *const u8, len: u64, access: Access) -> Result<()> {
        let protection = protection(at, from as u64, len, access)?;
        // SAFETY: the range is inside this window, as `Window` checked, so the mapping replaces only
        // what the window had there.
        unsafe { mach::remap_at(self.base.add(at as usize), from, len, protection) }
    }

    /// Makes the `len` bytes from `at` memory of this process's own. No page of it is a mapping by
    /// itself until it is committed, so addresses nobody uses cost the host nothing.
    pub(crate) fn own(&self, at: u64, len: u64) -> Result<()> {
        if let Some(behind) = &self.behind {
            behind.begins(at, len);
            return Ok(());
        }
        // SAFETY: the range is inside this window, as `Window` checked, and shows nothing.
        let made = unsafe {
            libc::mmap(
                self.base.add(at as usize).cast(),
                len as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if made == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        let pages = len.div_ceil(mach::host_page());
        *self.own.lock().unwrap_or_else(|held| held.into_inner()) = Own {
            from: at,
            len,
            // Zeroed memory from the host, which it gives as it is touched.
            apart: vec![0; pages.div_ceil(64) as usize],
        };
        Ok(())
    }

    /// Has the host pages of the `len` bytes from `at` be mappings by themselves, so that the
    /// memory in each goes back alone. What is in them stays.
    pub(crate) fn commit(&self, at: u64, len: u64) -> Result<()> {
        if let Some((start, pieces)) = self.behind.as_ref().and_then(|behind| behind.own()) {
            return pieces.commit(at - start, len);
        }
        let host_page = mach::host_page();
        let mut own = self.own.lock().unwrap_or_else(|held| held.into_inner());
        let end = (at + len).min(own.from + own.len);
        for page in (at - own.from) / host_page..(end - own.from).div_ceil(host_page) {
            let (word, bit) = ((page / 64) as usize, 1 << (page % 64));
            if own.apart[word] & bit != 0 {
                continue;
            }
            // SAFETY: the page is in the window's own memory, as `Window` checked.
            let place = unsafe { self.base.add((own.from + page * host_page) as usize) };
            // SAFETY: as above.
            if unsafe { self.written(place)? } {
                continue;
            }
            // SAFETY: as above, and there is nothing in the page.
            unsafe { mach::own_page(place, page)? };
            own.apart[word] |= bit;
        }
        Ok(())
    }

    /// Whether something is in the host page at `place`. One that nobody touched is not looked
    /// into, which would have the host put memory there.
    ///
    /// # Safety
    ///
    /// The host page at `place` is in the window's own memory.
    unsafe fn written(&self, place: *const u8) -> Result<bool> {
        let len = mach::host_page() as usize;
        let mut there: libc::c_char = 0;
        // SAFETY: the caller's contract; the call writes one byte for the one page.
        if unsafe { libc::mincore(place.cast(), len, &mut there) } != 0 {
            return Err(Error::last_os_error());
        }
        // In memory, or put away by the host.
        const THERE: libc::c_char = 0x1 | 0x20;
        if there & THERE == 0 {
            return Ok(false);
        }
        // SAFETY: the caller's contract; a host page is whole words, and begins at one.
        let words = unsafe { std::slice::from_raw_parts(place.cast::<AtomicU64>(), len / 8) };
        Ok(words.iter().any(|word| word.load(Ordering::Relaxed) != 0))
    }

    /// Gives back the pages of the host's that are in the range as a whole, and names the pieces that other
    /// processes are to let go of, by their places in the window.
    pub(crate) fn discard(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        if let Some((start, pieces)) = self.behind.as_ref().and_then(|behind| behind.own()) {
            let mut gone = pieces.discard(at - start, len)?;
            gone.iter_mut().for_each(|(place, _)| *place += start);
            return Ok(gone);
        }
        let host_page = mach::host_page();
        let own = self.own.lock().unwrap_or_else(|held| held.into_inner());
        let first = (at - own.from).div_ceil(host_page);
        for page in first..(at + len - own.from) / host_page {
            // SAFETY: the page is in the window's own memory, as `Window` checked.
            let place = unsafe { self.base.add((own.from + page * host_page) as usize) };
            let apart = own.apart[(page / 64) as usize] & 1 << (page % 64) != 0;
            // SAFETY: as above, and the caller has no use for what is in it.
            unsafe {
                match apart {
                    true => mach::own_page(place, page)?,
                    false => mach::give_back(place, host_page)?,
                }
            }
        }
        Ok(Vec::new())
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

/// What the host calls `access`, for the `len` bytes at `from` in this process shown at `at`,
/// or why this host does not show them.
fn protection(at: u64, from: u64, len: u64, access: Access) -> Result<i32> {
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
    let write = if access.write { mach::VM_PROT_WRITE } else { 0 };
    let run = if access.execute {
        mach::VM_PROT_EXECUTE
    } else {
        0
    };
    Ok(mach::VM_PROT_READ | write | run)
}

impl Drop for Range {
    fn drop(&mut self) {
        // The addresses behind a pool go with what has them.
        if self.behind.is_some() {
            return;
        }
        // SAFETY: the range is this value's own.
        unsafe {
            libc::munmap(self.base.cast(), self.len);
        }
    }
}
