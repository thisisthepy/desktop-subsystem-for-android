//! Pieces of a pool side by side on Linux: one range of addresses for all of them, and in it a
//! shared mapping of each piece straight from the pool's file. The pages are the file's, so the
//! kernel, the guest processes and this view all have the same ones, and none is committed by
//! this.

use crate::{Pool, VIEW};
use std::io::{Error, Result};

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
        // SAFETY: a new range anywhere the host chooses, which reaches nothing yet and takes no
        // memory; nothing of this process is touched.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        // From here the range is the value's, and goes with it on failure.
        let view = Self {
            base: base.cast(),
            len,
        };
        for (index, &at) in pieces.iter().enumerate() {
            // A piece the pool lent is mapped from the file that holds it now.
            let (_, file, from) = pool.sources(at, VIEW)[0];
            // SAFETY: one piece of the range made above; the descriptor is open while this
            // runs, and the mapping keeps the file after it is closed.
            let mapped = unsafe {
                libc::mmap(
                    view.base.add(index * piece).cast(),
                    piece,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED | libc::MAP_FIXED,
                    file as libc::c_int,
                    from as libc::off_t,
                )
            };
            if mapped == libc::MAP_FAILED {
                return Err(Error::last_os_error());
            }
        }
        Ok(view)
    }

    pub(super) fn file(file: std::os::fd::BorrowedFd<'_>, len: usize, write: bool) -> Result<Self> {
        use std::os::fd::AsRawFd;
        let access = match write {
            true => libc::PROT_READ | libc::PROT_WRITE,
            false => libc::PROT_READ,
        };
        // SAFETY: a new mapping anywhere the host chooses; the descriptor is open while this
        // runs, and the mapping keeps the file after it is closed.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                access,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(Self {
            base: base.cast(),
            len,
        })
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
