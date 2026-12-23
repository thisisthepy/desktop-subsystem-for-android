//! The kernel's image file on a host with POSIX calls (Linux, macOS): the file, and a mapping of
//! all of it.

use std::fs::File;
use std::io::{Error, Result};
use std::os::fd::AsRawFd;
use std::path::Path;

pub(crate) struct Code {
    file: File,
    view: *mut u8,
    len: usize,
}

// SAFETY: the mapping is read-only memory, and the descriptor is of a file any thread may use.
unsafe impl Send for Code {}
// SAFETY: as above.
unsafe impl Sync for Code {}

impl Code {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| Error::other("the file is larger than this process's addresses"))?;
        if len == 0 {
            return Ok(Self {
                file,
                view: std::ptr::NonNull::dangling().as_ptr(),
                len,
            });
        }
        // SAFETY: a new mapping anywhere the host chooses; nothing of this process is touched.
        let view = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if view == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(Self {
            file,
            view: view.cast(),
            len,
        })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping is the whole file, read-only, as long as this value.
        unsafe { std::slice::from_raw_parts(self.view, self.len) }
    }

    pub(crate) fn descriptor(&self) -> libc::c_int {
        self.file.as_raw_fd()
    }

    /// The file's descriptor, as a change names a file ([`crate::Change::MapFile`]).
    pub(crate) fn handle(&self) -> u32 {
        self.descriptor() as u32
    }
}

impl Drop for Code {
    fn drop(&mut self) {
        if self.len != 0 {
            // SAFETY: the mapping is this value's own.
            unsafe { libc::munmap(self.view.cast(), self.len) };
        }
    }
}
