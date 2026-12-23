//! The kernel's image file as memory: its code and read-only data are the host's own cache of
//! the file, not memory of the kernel's process.
//!
//! The kernel's process reads the whole file through one view ([`CodeFile::bytes`]) and shows
//! pieces of it in its pool where the kernel's code and read-only data go
//! ([`crate::Pool::show_code`]). Such a page stays a page of the host's cache, which the host
//! drops when it is not used and reads again from the file when it is, until something writes
//! it: then that page alone becomes the process's own copy. A host that only copied the image
//! would hold all of it, its description of the kernel's types (BTF) among it, in memory of the
//! process for as long as the kernel runs.

use std::io::Result;
use std::path::Path;

#[cfg_attr(windows, path = "code.mingw.rs")]
#[cfg_attr(unix, path = "code.posix.rs")]
pub(crate) mod host;

/// A kernel image file, open for as long as its pages are shown. Nobody may write the file
/// meanwhile: the host refuses it.
pub struct CodeFile {
    pub(crate) host: host::Code,
    // That the view shows the file from its first byte, for a count of the host's memory
    // ([`crate::views`]).
    _shows: crate::views::Registration,
}

impl CodeFile {
    /// Opens the file at `path` and maps all of it to be read.
    pub fn open(path: &Path) -> Result<Self> {
        let host = host::Code::open(path)?;
        let bytes = host.bytes();
        let shows = crate::views::register(
            bytes.as_ptr() as u64,
            (0..(bytes.len() as u64).div_ceil(crate::VIEW))
                .map(|piece| crate::views::Key::File(piece * crate::VIEW))
                .collect(),
        );
        Ok(Self {
            host,
            _shows: shows,
        })
    }

    /// The file's bytes, as the host's cache of it has them.
    pub fn bytes(&self) -> &[u8] {
        self.host.bytes()
    }
}

/// How the pages of a range of the kernel's image are held right now ([`crate::Pool::code_pages`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CodePages {
    /// Bytes of the range that are in memory as pages of the host's cache of the image file,
    /// which the host may drop and read again.
    pub cached: u64,
    /// Bytes of the range that are in memory as the process's own: changed since they were
    /// read from the file.
    pub own: u64,
}
