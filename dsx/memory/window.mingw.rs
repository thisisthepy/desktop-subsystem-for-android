//! A window on Windows: a placeholder for the whole range, from which a page is split off and
//! replaced by a view of that page of its piece of the pool. A view is one page, so that any
//! page of the pool can follow any other; hiding a page puts its placeholder back.

use crate::{Access, PAGE};
use std::io::{Error, Result};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_INVALID_ADDRESS, HANDLE};
use windows_sys::Win32::System::Memory::{
    MapViewOfFile3, UnmapViewOfFile2, VirtualAlloc2, VirtualFree, MEMORY_MAPPED_VIEW_ADDRESS,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Joins the placeholders of a range into one (`MEM_COALESCE_PLACEHOLDERS`).
const COALESCE: u32 = 0x1;

pub(crate) struct Range {
    base: *mut u8,
    len: usize,
    shown: Mutex<Shown>,
}

struct Shown {
    // Which pages are views now, a bit each. A page that is not a view is a placeholder.
    views: Vec<u64>,
    // What each page that is a view shows (`what`). Memory comes only for the pages that were.
    of: Vec<u64>,
}

/// A page of a piece of a pool and how it may be used, as one number: the piece's number (which
/// no other piece had), the page's place in it, and the access.
fn what(made: u64, from: u64, access: Access) -> u64 {
    made << 6 | (from / PAGE) << 2 | u64::from(access.execute) << 1 | u64::from(access.write)
}

// SAFETY: the range is raw addresses reached through pointers the callers answer for, and
// what is shown is changed under the lock.
unsafe impl Send for Range {}
// SAFETY: as above.
unsafe impl Sync for Range {}

impl Range {
    pub(crate) fn reserve(len: u64) -> Result<Self> {
        // SAFETY: a new range anywhere the system chooses; nothing of this process is touched.
        let base = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                len as usize,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        };
        if base.is_null() {
            return Err(Error::last_os_error());
        }
        Ok(Self {
            base: base.cast(),
            len: len as usize,
            shown: Mutex::new(Shown {
                views: vec![0; (len / PAGE).div_ceil(64) as usize],
                of: vec![0; (len / PAGE) as usize],
            }),
        })
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    pub(crate) fn show(&self, at: u64, pieces: &[(usize, u64, u64)], access: Access) -> Result<()> {
        let protection = match (access.write, access.execute) {
            (false, false) => PAGE_READONLY,
            (true, false) => PAGE_READWRITE,
            (false, true) => PAGE_EXECUTE_READ,
            (true, true) => PAGE_EXECUTE_READWRITE,
        };
        let mut shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        let Shown { views, of } = &mut *shown;
        for (page, &(section, from, made)) in pieces.iter().enumerate() {
            let index = at as usize / PAGE as usize + page;
            // SAFETY: the page is inside this window, as `Window` checked.
            let address = unsafe { self.base.add(index * PAGE as usize) };
            let what = what(made, from, access);
            if views[index / 64] & 1 << (index % 64) != 0 {
                // Another thread may be using a page that stays: it must not go for a moment.
                if of[index] == what {
                    continue;
                }
                self.unmap(address)?;
                views[index / 64] &= !(1 << (index % 64));
            } else {
                // The page gets a placeholder of its own. One that is already exactly a page
                // (it was shown before) is refused as an address that cannot be split.
                // SAFETY: the page is a placeholder of this window, or part of one.
                let split = unsafe {
                    VirtualFree(
                        address.cast(),
                        PAGE as usize,
                        MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                    )
                };
                // SAFETY: reads this thread's last error.
                if split == 0 && unsafe { GetLastError() } != ERROR_INVALID_ADDRESS {
                    return Err(Error::last_os_error());
                }
            }
            // SAFETY: the page is a placeholder of exactly one page, and `section` is a piece of
            // a pool that holds the page, as `Window` found.
            let view = unsafe {
                MapViewOfFile3(
                    section as HANDLE,
                    GetCurrentProcess(),
                    address.cast(),
                    from,
                    PAGE as usize,
                    MEM_REPLACE_PLACEHOLDER,
                    protection,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if view.Value.is_null() {
                return Err(Error::last_os_error());
            }
            views[index / 64] |= 1 << (index % 64);
            of[index] = what;
        }
        Ok(())
    }

    /// Each page shown now as a view of a piece whose place in the pool `places` gives by the
    /// piece's number: its address and its place.
    pub(crate) fn views(
        &self,
        places: &std::collections::HashMap<u64, u64>,
    ) -> Vec<crate::views::View> {
        let shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        let mut views = Vec::new();
        for (word, &bits) in shown.views.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let index = word * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                // `what`: the piece's number from bit 6, the page in the piece from bit 2.
                let what = shown.of[index];
                if let Some(&at) = places.get(&(what >> 6)) {
                    views.push(crate::views::View {
                        address: self.base as u64 + index as u64 * PAGE,
                        length: PAGE,
                        key: crate::views::Key::Kernel(at + (what >> 2 & 0xF) * PAGE),
                    });
                }
            }
        }
        views
    }

    pub(crate) fn hide(&self, at: u64, len: u64) -> Result<()> {
        let mut shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        let shown = &mut shown.views;
        let (first, end) = ((at / PAGE) as usize, ((at + len) / PAGE) as usize);
        let mut index = first;
        while index < end {
            let word = shown[index / 64] >> (index % 64);
            if word == 0 {
                // Nothing shown in the rest of this word.
                index = (index / 64 + 1) * 64;
                continue;
            }
            index += word.trailing_zeros() as usize;
            if index >= end {
                break;
            }
            // SAFETY: the page is inside this window, as `Window` checked.
            self.unmap(unsafe { self.base.add(index * PAGE as usize) })?;
            shown[index / 64] &= !(1 << (index % 64));
            index += 1;
        }
        Ok(())
    }

    /// Takes the view at `address` away and leaves a placeholder of a page there.
    fn unmap(&self, address: *mut u8) -> Result<()> {
        // SAFETY: `address` is where a view of this window begins.
        let done = unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: address.cast(),
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Range {
    fn drop(&mut self) {
        let _ = self.hide(0, self.len as u64);
        // SAFETY: the range is this value's own: placeholders only, joined and then released.
        unsafe {
            VirtualFree(self.base.cast(), self.len, MEM_RELEASE | COALESCE);
            VirtualFree(self.base.cast(), 0, MEM_RELEASE);
        }
    }
}
