//! A host file as memory: what a guest process maps when its program maps a file.
//!
//! The pages of a [`FileMemory`] are the host's own cache of the file. Whoever reads or writes
//! the file with the host's calls sees the same bytes, and reading a file this way takes no
//! memory beyond that cache. The kernel's process opens the file and gives each guest process
//! that maps it a handle of its own.
//!
//! On a host with compartments (Windows) the guest process attaches views of the file to its
//! compartment. On Linux it maps the file's pages from the file's descriptor at the guest address
//! itself, so there is nothing between the guest's code and the host's cache.

use std::fs::File;
use std::io::Result;

#[cfg_attr(windows, path = "file.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "file.linux.rs")]
#[cfg_attr(target_os = "macos", path = "file.macos.rs")]
mod host;
#[cfg(target_os = "linux")]
pub(crate) use host::{map_at, protection};

/// A file that can be attached as memory.
///
/// On a host that refuses to shorten a file while memory of it is in use (Windows), it refuses
/// while this, a handle given of it or a view of it is there. Where the host lets the file be
/// shortened meanwhile (Linux), a page past its new end faults when it is touched.
pub struct FileMemory {
    section: host::Section,
    len: u64,
    write: bool,
}

impl FileMemory {
    /// The memory of `file` as long as it is now, for writing too when `write` says so. The
    /// file is open for that, and has at least one byte.
    pub fn of(file: &File, write: bool) -> Result<Self> {
        Ok(Self {
            section: host::Section::of(file, write)?,
            len: file.metadata()?.len(),
            write,
        })
    }

    /// How many bytes the file had when this was made. A file that has grown since needs a new
    /// one for what it grew by.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the file had no bytes. The host makes no memory of such a file.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether it is for writing too.
    pub fn is_writable(&self) -> bool {
        self.write
    }

    /// This process's handle of it, which [`crate::Change::MapFile`] names.
    pub fn handle(&self) -> u32 {
        self.section.handle()
    }
}

/// A part of a file in this process's memory: [`crate::VIEW`] bytes, or what the file has of
/// them.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct View(host::View);

#[cfg(any(windows, target_os = "macos"))]
impl View {
    /// The view of `file` from byte `at`, a multiple of [`crate::VIEW`].
    pub(crate) fn of(file: u32, at: u64, write: bool) -> Result<Self> {
        debug_assert!(at % crate::VIEW == 0);
        host::View::of(file, at, write).map(Self)
    }

    /// Where the view begins in this process.
    pub(crate) fn base(&self) -> *mut u8 {
        self.0.base()
    }

    /// How many bytes it shows: whole pages, the last of which may go on past the file's end.
    pub(crate) fn len(&self) -> u64 {
        self.0.len().div_ceil(crate::PAGE) * crate::PAGE
    }

    /// How many bytes of this process's memory it is: whole pages of the host's, which may go on
    /// past [`View::len`] where the host's page is larger than the guest's.
    pub(crate) fn span(&self) -> u64 {
        #[cfg(windows)]
        return self.len();
        #[cfg(target_os = "macos")]
        self.0.span()
    }
}
