//! The pool: the memory a guest's kernel hands out as pages.
//!
//! The kernel's process makes it. A page has one place in host memory however many processes
//! use it: a guest process is given the pieces of the pool that hold the pages it shares with
//! others, and maps those alone. The pool takes address space for its whole length at once, and
//! host memory only for the pieces that hold pages in use, so a guest that uses little costs the
//! host little.

use crate::PAGE;
#[cfg(windows)]
use crate::VIEW;
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};
use std::sync::{Mutex, MutexGuard};

#[cfg_attr(windows, path = "pool.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "pool.linux.rs")]
#[cfg_attr(target_os = "macos", path = "pool.macos.rs")]
mod host;
#[cfg(target_os = "linux")]
pub use host::PoolFile;

/// One process's view of a pool.
pub struct Pool {
    host: host::Section,
    len: u64,
    // How many bytes of addresses follow the pages, for pages of files.
    room: u64,
    // By its place in the room, what each piece shows: the file's handle, and where in it the
    // piece begins.
    files: Mutex<BTreeMap<u64, (u32, u64)>>,
    // By its place in the pool, what each piece of the kernel's image file shows: the file's
    // handle, and where in it the piece begins ([`Pool::show_code`]).
    code: Mutex<BTreeMap<u64, (u32, u64)>>,
    // Where the last of those pieces ends: a page past it is none of them, without the lock.
    code_end: std::sync::atomic::AtomicU64,
    // By its place in the pool, each piece that is lent ([`Pool::lend`]): the file it is now, and
    // where in it the piece is.
    #[cfg(target_os = "linux")]
    lent: Mutex<BTreeMap<u64, (std::sync::Arc<std::os::fd::OwnedFd>, u64)>>,
    // Whether any piece is lent: a page is none of them without the lock while none is.
    #[cfg(target_os = "linux")]
    lending: std::sync::atomic::AtomicUsize,
}

impl Pool {
    /// A pool of up to `len` bytes, a whole number of pages. No page of it is committed yet.
    pub fn create(len: u64) -> Result<Self> {
        Self::make(len, 0, crate::VIEW)
    }

    /// A pool as [`Pool::create`] makes it, with `room` bytes of addresses right after its
    /// pages, in this process only. Pages of host files are shown there ([`Pool::show_file`]),
    /// so a kernel reaches them at addresses that follow its memory's. The room takes no
    /// memory. It is a whole number of pieces of [`crate::VIEW`] bytes, and so is `len`.
    pub fn with_room(len: u64, room: u64) -> Result<Self> {
        if len % crate::VIEW != 0 || room % crate::VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a pool with room for files is whole pieces, and so is the room",
            ));
        }
        Self::make(len, room, crate::VIEW)
    }

    /// A pool as [`Pool::with_room`] makes it, whose first page is at a multiple of `block`
    /// bytes in this process: the largest block of pages a kernel hands out at once. A kernel
    /// takes a page's place in its block from the page's address alone, so in memory that began
    /// anywhere else it would take one page's bytes for another's. `block` is a power of two. It
    /// costs addresses while the pool is made, and no memory.
    pub fn for_kernel(len: u64, room: u64, block: u64) -> Result<Self> {
        if len % crate::VIEW != 0 || room % crate::VIEW != 0 || !block.is_power_of_two() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a kernel's memory and its room are whole pieces, and its block a power of two",
            ));
        }
        Self::make(len, room, block.max(crate::VIEW))
    }

    fn make(len: u64, room: u64, block: u64) -> Result<Self> {
        if len == 0 || len % PAGE != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a pool is a whole number of pages",
            ));
        }
        Ok(Self {
            host: host::Section::create(len, room, block)?,
            len,
            room,
            files: Mutex::default(),
            code: Mutex::default(),
            code_end: Default::default(),
            #[cfg(target_os = "linux")]
            lent: Mutex::default(),
            #[cfg(target_os = "linux")]
            lending: Default::default(),
        })
    }

    /// This process's handle of the pool. Another process opens the pool from a handle of its
    /// own to the same thing, which whoever started it gives it.
    #[cfg(target_os = "linux")]
    pub fn handle(&self) -> usize {
        self.host.handle()
    }

    /// The memory entries the pool is made of, in order, as this process names them: another
    /// process opens the pool from send rights of its own to them ([`Pool::open`]).
    #[cfg(target_os = "macos")]
    pub fn entries(&self) -> &[u32] {
        self.host.entries()
    }

    /// Opens a pool of `len` bytes from send rights of this process's own to the memory entries
    /// its maker has ([`Pool::entries`]), in that order. The pool owns them from now on.
    #[cfg(target_os = "macos")]
    pub fn open(entries: Vec<u32>, len: u64) -> Result<Self> {
        Ok(Self {
            host: host::Section::open(entries, len)?,
            len,
            room: 0,
            files: Mutex::default(),
            code: Mutex::default(),
            code_end: Default::default(),
        })
    }

    /// Opens a pool of `len` bytes from the handle its maker gave.
    ///
    /// # Safety
    ///
    /// `handle` is this process's own handle of a pool of `len` bytes, from [`Pool::handle`]
    /// of the process that made it, and nothing else uses or closes it.
    #[cfg(target_os = "linux")]
    pub unsafe fn open(handle: usize, len: u64) -> Result<Self> {
        Ok(Self {
            // SAFETY: the caller's contract.
            host: unsafe { host::Section::open(handle, len)? },
            len,
            room: 0,
            files: Mutex::default(),
            code: Mutex::default(),
            code_end: Default::default(),
            #[cfg(target_os = "linux")]
            lent: Mutex::default(),
            #[cfg(target_os = "linux")]
            lending: Default::default(),
        })
    }

    /// Addresses for a pool of `len` bytes that another process made, with none of its pieces
    /// yet: the process is given each piece it is to reach ([`Pool::give`]).
    #[cfg(windows)]
    pub fn open(len: u64) -> Result<Self> {
        Ok(Self {
            host: host::Section::open(len)?,
            len,
            room: 0,
            files: Mutex::default(),
            code: Mutex::default(),
            code_end: Default::default(),
            #[cfg(target_os = "linux")]
            lent: Mutex::default(),
            #[cfg(target_os = "linux")]
            lending: Default::default(),
        })
    }

    /// The piece of [`crate::VIEW`] bytes that holds the page at `at`, as this process has it:
    /// its handle here, and a number no other piece of this process had. `None` when it has none.
    /// The handle stays this pool's: another process is given a duplicate.
    ///
    /// A host whose processes map pages of the pool straight from its file (Linux) has no
    /// pieces, and says `None`.
    pub fn piece(&self, at: u64) -> Option<(usize, u64)> {
        self.check(at, 1).ok()?;
        self.host.piece(at)
    }

    /// Maps the piece whose handle is `handle` where the piece that holds `at` goes, in place of
    /// what this process had there.
    ///
    /// # Safety
    ///
    /// `handle` is this process's own handle of that piece of a pool of this length, from
    /// [`Pool::piece`] of the process that made it, and nothing else uses or closes it.
    #[cfg(windows)]
    pub unsafe fn give(&self, at: u64, handle: usize) -> Result<()> {
        self.check(at, 1)?;
        // SAFETY: the caller's contract.
        unsafe { self.host.give(at, handle) }
    }

    /// Has the views of the pieces this process was given in the `len` bytes from `at` be there,
    /// after they went because nothing was attached from them ([`Pool::hide`]).
    #[cfg(windows)]
    pub fn show(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        self.host.show(at, len)
    }

    /// Takes away this process's view of the piece that holds `at`, which it keeps: nothing is
    /// attached from it any more. The maker's views stay, and so do pinned ones.
    #[cfg(windows)]
    pub fn hide(&self, at: u64) -> Result<()> {
        self.check(at, 1)?;
        self.host.hide(at)
    }

    /// Keeps the views of the pieces in the `len` bytes from `at` there, attached or not, until
    /// [`Pool::unpin`] says so as often.
    #[cfg(windows)]
    pub fn pin(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        self.host.pin(at, len)
    }

    /// Undoes one [`Pool::pin`] of the same bytes.
    #[cfg(windows)]
    pub fn unpin(&self, at: u64, len: u64) {
        self.host.unpin(at, len)
    }

    /// Lets go of the piece that holds `at`, if this process has it. Nothing in this process
    /// reaches its pages any more, through the pool or a compartment.
    #[cfg(windows)]
    pub fn take(&self, at: u64) -> Result<()> {
        self.check(at, 1)?;
        self.host.take(at).map(drop)
    }

    /// As [`Pool::discard`], for the process that made the pool, and returns where each piece
    /// is that went whole, with its number ([`Pool::piece`]). Another process that has such a
    /// piece keeps its memory until it lets go of it ([`Pool::take`]).
    #[cfg(windows)]
    pub fn give_back(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        self.check(at, len)?;
        if at % PAGE != 0 || len % PAGE != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "pages are given back whole",
            ));
        }
        self.host.discard(at, len)
    }

    /// For the process that made the pool: has each piece in the `len` bytes from `at`, whole
    /// pieces, be there to lend, and commits none of them. A piece that has none of its pages
    /// committed gets a section of its own that the host sets nothing aside for; its pages are
    /// committed when they are first touched, a whole piece at a time: by the kernel
    /// ([`Pool::commit`], [`Pool::touched`]), or by a program of the host that has a view of it
    /// ([`crate::gather::CommittedOnTouch`]). Every view has them then.
    #[cfg(windows)]
    pub fn reserve(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        if at % VIEW != 0 || len % VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "only whole pieces are lent",
            ));
        }
        for piece in (at..at + len).step_by(VIEW as usize) {
            self.host.reserve(piece)?;
        }
        Ok(())
    }

    /// For the process that made the pool: the pieces in the `len` bytes from `at`, whole
    /// pieces, are not the pool's any more, and their contents stay as they are for whoever
    /// still holds them (another process given a duplicate, a view of them elsewhere). The pool
    /// makes new pieces there, of zeros, when they are committed again. Returns where each piece
    /// is that went, with its number ([`Pool::piece`]), for the processes that have one too.
    #[cfg(windows)]
    pub fn retire(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        self.check(at, len)?;
        if at % VIEW != 0 || len % VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "only whole pieces are retired",
            ));
        }
        let mut gone = Vec::new();
        for piece in (at..at + len).step_by(VIEW as usize) {
            if let Some(made) = self.host.take(piece)? {
                gone.push((piece, made));
            }
        }
        Ok(gone)
    }

    /// For the process that made the pool: moves the pieces that begin at `pieces` (each a whole
    /// piece of [`crate::VIEW`] bytes) into a new file of the host's own, one after another from
    /// its start, and maps that file where they were, in this view. The pool's pages there go back
    /// to the host, so the pages are in memory once: the file's. Each piece reads as zeros then.
    /// Returns a descriptor of the file, which may be given to another process: what it and this
    /// view write is the same memory.
    ///
    /// A guest process that maps one of those pages maps it from the file ([`Pool::file_at`]).
    /// The pieces stay lent until [`Pool::retire`] takes them back.
    #[cfg(target_os = "linux")]
    pub fn lend(&self, pieces: &[u64]) -> Result<std::os::fd::OwnedFd> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        if pieces.is_empty() {
            return Err(Error::new(ErrorKind::InvalidInput, "no pieces to lend"));
        }
        for &piece in pieces {
            self.check(piece, crate::VIEW)?;
            if piece % crate::VIEW != 0 {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "only whole pieces are lent",
                ));
            }
        }
        // SAFETY: a name that ends in a zero byte, and plain flags.
        let file = unsafe { libc::memfd_create(c"lent".as_ptr(), libc::MFD_CLOEXEC) };
        if file < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: a descriptor made above that nothing else owns.
        let file = std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(file) });
        let len = pieces.len() as u64 * crate::VIEW;
        // SAFETY: the file made above; its new bytes read as zeros and take no memory yet.
        if unsafe { libc::ftruncate(file.as_raw_fd(), len as libc::off_t) } != 0 {
            return Err(Error::last_os_error());
        }
        let given = file.try_clone()?;
        let mut lent = self.lent.lock().unwrap_or_else(|held| held.into_inner());
        for (index, &piece) in pieces.iter().enumerate() {
            let from = index as u64 * crate::VIEW;
            if let Err(error) = self.host.lend_piece(piece, file.as_raw_fd(), from) {
                // What was moved already is the pool's again.
                for &back in &pieces[..index] {
                    let _ = self.host.take_back_piece(back);
                    lent.remove(&back);
                }
                self.lending
                    .store(lent.len(), std::sync::atomic::Ordering::Release);
                return Err(error);
            }
            lent.insert(piece, (std::sync::Arc::clone(&file), from));
        }
        self.lending
            .store(lent.len(), std::sync::atomic::Ordering::Release);
        Ok(given)
    }

    /// For the process that made the pool: the pieces in the `len` bytes from `at`, whole
    /// pieces, are not the kernel's any more. A piece that was lent ([`Pool::lend`]) is the
    /// pool's again, and its file keeps what was in it for whoever still holds the file; any other
    /// piece's pages go back to the host. Each reads as zeros then. Returns the files no piece of
    /// the pool is in any more: the caller has every process let go of them before they close.
    #[cfg(target_os = "linux")]
    pub fn retire(&self, at: u64, len: u64) -> Result<Vec<std::os::fd::OwnedFd>> {
        self.check(at, len)?;
        if at % crate::VIEW != 0 || len % crate::VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "only whole pieces are retired",
            ));
        }
        let mut gone = Vec::new();
        let mut lent = self.lent.lock().unwrap_or_else(|held| held.into_inner());
        for piece in (at..at + len).step_by(crate::VIEW as usize) {
            match lent.remove(&piece) {
                Some((file, _)) => {
                    self.host.take_back_piece(piece)?;
                    if let Ok(file) = std::sync::Arc::try_unwrap(file) {
                        gone.push(file);
                    }
                }
                None => self.host.discard(piece, crate::VIEW, false)?,
            }
        }
        self.lending
            .store(lent.len(), std::sync::atomic::Ordering::Release);
        Ok(gone)
    }

    /// Where the `len` bytes of the pool from `at` are, run by run: how many bytes, the
    /// descriptor of the file that holds them, and where in it they begin. That is the pool's own
    /// file but for the pieces that are lent ([`Pool::lend`]).
    #[cfg(target_os = "linux")]
    pub(crate) fn sources(&self, at: u64, len: u64) -> Vec<(u64, u32, u64)> {
        use std::os::fd::AsRawFd;
        let own = self.host.handle() as u32;
        if self.lending.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return vec![(len, own, at)];
        }
        let lent = self.lent.lock().unwrap_or_else(|held| held.into_inner());
        let mut runs: Vec<(u64, u32, u64)> = Vec::new();
        let mut from = at;
        while from < at + len {
            let inside = from % crate::VIEW;
            let to = (from - inside + crate::VIEW).min(at + len);
            let (file, place) = match lent.get(&(from - inside)) {
                Some((file, start)) => (file.as_raw_fd() as u32, start + inside),
                None => (own, from),
            };
            match runs.last_mut() {
                Some((count, last, start)) if *last == file && *start + *count == place => {
                    *count += to - from;
                }
                _ => runs.push((to - from, file, place)),
            }
            from = to;
        }
        runs
    }

    /// The pool's length in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the pool has no pages. It never has none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many bytes of addresses follow the pages, for pages of files.
    pub fn room(&self) -> u64 {
        self.room
    }

    /// Shows a piece of `file`, the [`crate::VIEW`] bytes from byte `from`, at `at`, which is
    /// in the room and counts from the pool's first page as every place does. Both are
    /// multiples of [`crate::VIEW`]. What was shown there is not any more. Returns how many
    /// bytes are shown: whole pages, fewer than a piece where the file ends. The addresses
    /// after them cannot be read.
    ///
    /// The bytes are the host's own cache of the file, as [`crate::FileMemory`] says.
    pub fn show_file(
        &self,
        at: u64,
        file: &crate::FileMemory,
        from: u64,
        write: bool,
    ) -> Result<u64> {
        let piece = self.room_piece(at)?;
        if from % crate::VIEW != 0 || from >= file.len() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the bytes are not a piece of the file",
            ));
        }
        if write && !file.is_writable() {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "the file's memory is for reading alone",
            ));
        }
        let len = (file.len() - from).min(crate::VIEW);
        let mut files = self.files();
        files.remove(&piece);
        self.host
            .show_file(piece, file.handle(), from, len, write)?;
        files.insert(piece, (file.handle(), from));
        Ok(len.div_ceil(PAGE) * PAGE)
    }

    /// Shows nothing any more in the piece of the room at `at`. A piece that showed nothing
    /// stays so.
    pub fn hide_file(&self, at: u64) -> Result<()> {
        let piece = self.room_piece(at)?;
        let mut files = self.files();
        files.remove(&piece);
        self.host.hide_file(piece)
    }

    /// What is shown at `at`: in the room, the file's handle in this process
    /// ([`crate::FileMemory::handle`]) and which of its bytes; among the pool's pages, the same
    /// of the kernel's image file where [`Pool::show_code`] showed it. `None` where nothing is.
    pub fn file_at(&self, at: u64) -> Option<(u32, u64)> {
        let inside = at % crate::VIEW;
        if at < self.len {
            #[cfg(target_os = "linux")]
            if self.lending.load(std::sync::atomic::Ordering::Acquire) != 0 {
                use std::os::fd::AsRawFd;
                let lent = self.lent.lock().unwrap_or_else(|held| held.into_inner());
                if let Some((file, from)) = lent.get(&(at - inside)) {
                    return Some((file.as_raw_fd() as u32, from + inside));
                }
            }
            if at >= self.code_end.load(std::sync::atomic::Ordering::Acquire) {
                return None;
            }
            let code = self.code.lock().unwrap_or_else(|held| held.into_inner());
            return (code.get(&(at - inside))).map(|(file, from)| (*file, from + inside));
        }
        (self.files().get(&self.room_piece(at - inside).ok()?))
            .map(|(file, from)| (*file, from + inside))
    }

    /// Puts a page of zeros in place of the page of the room that holds the byte at `address`,
    /// after the host refused a read or a write of it: a program of the host cut short the file
    /// shown there, which this host allows while the file is mapped. The kernel then reads zeros
    /// there, and what it writes stays in that page alone, as with a page of its own cache of a
    /// file that was cut short, instead of ending on a fault that is not its own. `false`, and
    /// nothing changes, when the address is not in the room, nothing is shown there, or the
    /// page is still inside the file: the host could not read it, which is no zeros but a fault.
    ///
    /// It takes no lock and allocates nothing: a fault's handler calls it.
    #[cfg(unix)]
    pub fn zero_cut_page(&self, address: u64) -> bool {
        let Some(at) = address.checked_sub(self.host.base() as u64) else {
            return false;
        };
        at >= self.len
            && at < self.len + self.room
            && self.host.zero_cut_page(at - at % PAGE).is_ok()
    }

    fn files(&self) -> MutexGuard<'_, BTreeMap<u64, (u32, u64)>> {
        self.files.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Where in the room the piece at `at` is.
    fn room_piece(&self, at: u64) -> Result<u64> {
        match at.checked_sub(self.len) {
            Some(piece) if piece < self.room && piece % crate::VIEW == 0 => Ok(piece),
            _ => Err(Error::new(
                ErrorKind::InvalidInput,
                "the place is not a piece of the pool's room for files",
            )),
        }
    }

    /// Shows the `len` bytes of `code` from byte `from` at `at`, in place of the pool's own
    /// pages there, in this process only: the kernel's code and read-only data, as the host's
    /// cache of its image file has them ([`crate::CodeFile`]). They may be run, and a write makes
    /// the page it writes this process's own copy. `at` and `from` are multiples of
    /// [`crate::VIEW`], and the bytes are one whole piece. The process that made the pool does
    /// this before anything else uses those pages, and `code` stays open as long as the pool.
    ///
    /// A guest process that is to have one of those pages maps it from the file
    /// ([`Pool::file_at`]).
    pub fn show_code(&self, at: u64, code: &crate::CodeFile, from: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        if at % crate::VIEW != 0
            || from % crate::VIEW != 0
            || len != crate::VIEW
            || from
                .checked_add(len)
                .is_none_or(|end| end > code.bytes().len() as u64)
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the bytes are not a piece of the pool and of the file",
            ));
        }
        self.host.show_code(at, &code.host, from, len)?;
        (self.code.lock().unwrap_or_else(|held| held.into_inner()))
            .insert(at, (code.host.handle(), from));
        self.code_end
            .fetch_max(at + len, std::sync::atomic::Ordering::AcqRel);
        Ok(())
    }

    /// How the pages of the `len` bytes from `at` that [`Pool::show_code`] showed are held now:
    /// those that are the host's cache of the file, and those that became this process's own.
    pub fn code_pages(&self, at: u64, len: u64) -> Result<crate::CodePages> {
        self.check(at, len)?;
        self.host.code_pages(at, len)
    }

    fn check(&self, at: u64, len: u64) -> Result<()> {
        match at.checked_add(len) {
            Some(end) if end <= self.len => Ok(()),
            _ => Err(Error::new(
                ErrorKind::InvalidInput,
                "the range is not inside the pool",
            )),
        }
    }

    /// Has the pages that hold `len` bytes from `at` be there, in every process's view. The
    /// process that made the pool does this before another process or the host itself uses
    /// them. It costs next to nothing for pages that are there already. What is around them may
    /// be there afterwards too.
    pub fn commit(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        let first = at - at % PAGE;
        let end = (at + len).div_ceil(PAGE) * PAGE;
        self.host.commit(first, end - first)
    }

    /// How many bytes of the pool the host keeps ready, touched or not. The process that made
    /// the pool knows.
    #[cfg(windows)]
    pub fn committed(&self) -> u64 {
        self.host.committed()
    }

    /// Where each piece of [`crate::VIEW`] bytes is that is committed now, in order. The process
    /// that made the pool knows.
    ///
    /// A host whose processes map pages of the pool straight from its file (Linux) hands out no
    /// pieces, and has none.
    pub fn pieces(&self) -> Vec<u64> {
        self.host.committed_pieces()
    }

    /// Where this process shows the pool's pages and pages of files in the pool's addresses, as
    /// a count of the host's memory asks ([`crate::views`]): the pieces of the pool it has, the
    /// pieces of the kernel's image file ([`Pool::show_code`]) and of files in its room
    /// ([`Pool::show_file`]).
    pub fn views(&self) -> Vec<crate::views::View> {
        use crate::views::{Key, View};
        let base = self.host.base() as u64;
        let code = self.code.lock().unwrap_or_else(|held| held.into_inner());
        let mut views: Vec<View> = (self.host.shown_parts().into_iter())
            .flat_map(|(at, len)| {
                // A piece of the image file in a range the host shows whole (Linux) is the file's.
                let mut runs = Vec::new();
                let mut from = at;
                for (&shown, _) in code.range(at..at + len) {
                    if shown > from {
                        runs.push((from, shown - from));
                    }
                    from = shown + crate::VIEW;
                }
                if from < at + len {
                    runs.push((from, at + len - from));
                }
                runs
            })
            .map(|(at, len)| View {
                address: base + at,
                length: len,
                key: Key::Kernel(at),
            })
            .collect();
        views.extend(code.iter().map(|(&at, &(_, from))| View {
            address: base + at,
            length: crate::VIEW.min(self.len - at),
            key: Key::File(from),
        }));
        drop(code);
        views.extend(self.files().iter().map(|(&piece, &(_, from))| View {
            address: base + self.len + piece,
            length: crate::VIEW,
            key: Key::File(from),
        }));
        views
    }

    /// Each piece of the pool this process has, by the number the piece got when it was made:
    /// where it begins.
    #[cfg(windows)]
    pub(crate) fn made_places(&self) -> std::collections::HashMap<u64, u64> {
        self.host.made_places()
    }

    /// Where this process keeps which parts of the pool are committed, a bit for each 64 KiB
    /// in words of 64, for a kernel that asks before it touches them. Null on a host that has
    /// every page there. The process that made the pool knows.
    pub fn parts(&self) -> *const u64 {
        self.host.parts()
    }

    /// Whether the byte at `address` is one of the pool's, in this process.
    pub fn holds(&self, address: u64) -> bool {
        address
            .checked_sub(self.host.base() as u64)
            .is_some_and(|at| at < self.len)
    }

    /// Has the page that holds the byte at `address` be there after the host refused a read or
    /// a write of it. `true` when it is there now and the same read or write is to be done
    /// again; `false` when it was refused for another reason, or the address is not the pool's.
    #[cfg(windows)]
    pub fn touched(&self, address: u64) -> bool {
        address
            .checked_sub(self.host.base() as u64)
            .is_some_and(|at| at < self.len && self.host.touched(at))
    }

    /// Lets code in the committed pages that hold `len` bytes from `at` run in this process.
    /// A guest's kernel is code in its own memory, so the process that made the pool, which
    /// runs that kernel, may do this; a process that opened the pool may not, and is refused.
    pub fn allow_code(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        let first = at - at % PAGE;
        let end = (at + len).div_ceil(PAGE) * PAGE;
        self.host.allow_code(first, end - first)
    }

    /// The size of the pages in which [`Pool::seal_code`] works, on a host that never lets
    /// memory be written and run at once (macOS). `None` on a host whose kernel's code may be
    /// run where it is written ([`Pool::show_code`], [`Pool::allow_code`]), which seals nothing.
    pub fn code_grain(&self) -> Option<u64> {
        #[cfg(target_os = "macos")]
        return Some(self.host.host_page());
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Has the kernel's code in the `len` bytes from `at` be run, and written no more, once its
    /// addresses are filled in: on a host that never lets memory be written and run at once,
    /// whole pages of [`Pool::code_grain`] bytes. Nothing changes on a host that has no grain.
    pub fn seal_code(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        #[cfg(target_os = "macos")]
        return self.host.seal_code(at, len);
        #[cfg(not(target_os = "macos"))]
        Ok(())
    }

    /// Has the kernel's code in the `len` bytes from `at`, which it frees once it has started, be
    /// the pool's memory again, to be written: on a host that seals code
    /// ([`Pool::code_grain`]), whole pages of that grain, which run no more. Nothing changes on
    /// another host, where that code was written in the pool's memory.
    pub fn free_code(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        #[cfg(target_os = "macos")]
        return self.host.free_code(at, len);
        #[cfg(not(target_os = "macos"))]
        Ok(())
    }

    /// Gives the host back the memory of the whole pages from `at` for `len` bytes. What was
    /// in them is lost: they read as zeros, and take host memory again when they are next
    /// touched. A piece of [`crate::VIEW`] bytes that they cover whole is not committed any
    /// more: the host has back what it set aside for it too, and the next commit makes it
    /// anew. The kernel's process does this when it frees pages.
    ///
    /// The host keeps a page's memory for as long as any process still holds the page, through
    /// its own view of the pool or attached to a compartment. So the pages are detached from
    /// every address space first, which is the order a kernel frees memory in anyway, and an
    /// address space lets go of what it detaches ([`Pool::let_go`]).
    pub fn discard(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        if at % PAGE != 0 || len % PAGE != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "pages are given back whole",
            ));
        }
        if len == 0 {
            return Ok(());
        }
        #[cfg(windows)]
        return self.host.discard(at, len).map(drop);
        #[cfg(not(windows))]
        self.host.discard(at, len, at + len < self.len)
    }

    /// Has this process no longer hold the whole pages from `at` for `len` bytes. They keep
    /// what is in them, and this process has them again when it next touches them. A process
    /// that attached a page holds it from then on, and so would keep its memory from the host
    /// after the kernel freed it.
    ///
    /// A host whose processes map the pool's memory entries whole (macOS) counts the pages once,
    /// in the footprint of the kernel's process, however many processes touch them: nothing is
    /// held, and there is nothing to let go of.
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn let_go(&self, at: u64, len: u64) {
        debug_assert!(self.check(at, len).is_ok() && at % PAGE == 0 && len % PAGE == 0);
        #[cfg(windows)]
        self.host.let_go(at, len);
    }

    /// Has this process not reach the whole committed pages from `at` for `len` bytes, or reach
    /// them again to read and write. What is in them stays, and other processes' views are as
    /// they were. A touch meanwhile is a fault, which is how a debug build finds code that
    /// reads a page whose bytes are elsewhere.
    ///
    /// It is meant for pages that a guest process holds, never for the kernel's code: a host
    /// whose processes map from the pool's file (Linux) gives the pages back only read and write.
    pub fn shut(&self, at: u64, len: u64, shut: bool) -> Result<()> {
        self.check(at, len)?;
        if at % PAGE != 0 || len % PAGE != 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "pages are shut whole"));
        }
        self.host.shut(at, len, shut)
    }

    /// Where the page at `at` is in this process.
    ///
    /// The address stays valid for as long as the pool lives. Reading or writing through it
    /// is sound only for committed pages and for what is shown of a file, and races with
    /// whatever guest code runs on them.
    pub fn address(&self, at: u64) -> *mut u8 {
        assert!(
            at < self.len + self.room,
            "the page is not inside the pool or its room"
        );
        // SAFETY: `at` is inside the view or the room that follows it.
        unsafe { self.host.base().add(at as usize) }
    }

    /// Copies the committed bytes at `at` out of the pool.
    pub fn read(&self, at: u64, into: &mut [u8]) -> Result<()> {
        self.check(at, into.len() as u64)?;
        #[cfg(windows)]
        self.host.show(at, into.len() as u64)?;
        // SAFETY: the range is inside the view; the caller names committed pages. Guest code
        // may change them meanwhile, and a copy of raw bytes takes whatever is there.
        unsafe { std::ptr::copy(self.address(at), into.as_mut_ptr(), into.len()) };
        Ok(())
    }

    /// Copies `from` into the committed bytes at `at`.
    pub fn write(&self, at: u64, from: &[u8]) -> Result<()> {
        self.check(at, from.len() as u64)?;
        #[cfg(windows)]
        self.host.show(at, from.len() as u64)?;
        // SAFETY: as in `read`.
        unsafe { std::ptr::copy(from.as_ptr(), self.address(at), from.len()) };
        Ok(())
    }

    /// Copies `len` bytes inside the pool, from `from` to `to`: what the kernel does when a
    /// write to a shared page gives the writer its own copy.
    pub fn copy(&self, from: u64, to: u64, len: u64) -> Result<()> {
        self.check(from, len)?;
        self.check(to, len)?;
        // SAFETY: both ranges are inside the view; `copy` allows them to overlap.
        unsafe { std::ptr::copy(self.address(from), self.address(to), len as usize) };
        Ok(())
    }
}
