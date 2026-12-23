//! A file as memory on macOS: a descriptor of the file, and shared mappings of its pieces, which
//! a guest process attaches to its compartment. Their pages are the host's cache of the file.

use crate::VIEW;
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub(crate) struct Section(OwnedFd);

impl Section {
    pub(crate) fn of(file: &File, _write: bool) -> Result<Self> {
        // A descriptor of its own, closed in a program this process starts: a guest process is
        // given one of its own.
        // SAFETY: the call reads the descriptor, which is open for as long as `file`.
        let copy = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if copy < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: the descriptor was made above and is this value's own.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(copy) }))
    }

    pub(crate) fn handle(&self) -> u32 {
        self.0.as_raw_fd() as u32
    }
}

pub(crate) struct View {
    base: *mut u8,
    // The file's bytes it shows.
    len: u64,
    // The bytes mapped: whole pages of the host's.
    span: u64,
}

// SAFETY: the view is raw memory reached through pointers the callers answer for.
unsafe impl Send for View {}
// SAFETY: as above.
unsafe impl Sync for View {}

impl View {
    /// A shared mapping of the piece of `file` (this process's descriptor) from byte `at`.
    pub(crate) fn of(file: u32, at: u64, write: bool) -> Result<Self> {
        let file = file as libc::c_int;
        // SAFETY: the structure is plain data, and zero is a valid value of it.
        let mut about: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: the call writes at most the structure; a value that is no descriptor of this
        // process makes it fail.
        if unsafe { libc::fstat(file, &mut about) } != 0 {
            return Err(Error::last_os_error());
        }
        let size = about.st_size as u64;
        if at >= size {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "the pages are past the end of the file",
            ));
        }
        let len = (size - at).min(VIEW);
        let span = len.next_multiple_of(crate::mach::host_page());
        let access = match write {
            true => libc::PROT_READ | libc::PROT_WRITE,
            false => libc::PROT_READ,
        };
        // SAFETY: a new mapping anywhere the host chooses; nothing of this process is touched.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                span as usize,
                access,
                libc::MAP_SHARED,
                file,
                at as libc::off_t,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(Self {
            base: base.cast(),
            len,
            span,
        })
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn span(&self) -> u64 {
        self.span
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: the mapping is this value's own.
        unsafe { libc::munmap(self.base.cast(), self.span as usize) };
    }
}
