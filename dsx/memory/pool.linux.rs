//! A pool on Linux: a file that exists only in memory. The process that made it maps it shared
//! for its whole length; a guest process has only its descriptor ([`PoolFile`]) and maps the
//! pages it uses. A page takes host memory when it is first touched, through whichever mapping
//! or call, so committing has nothing to do; punching a hole gives the memory back.
//!
//! A pool with room for files has its room right after the maker's view: addresses that reach
//! nothing and take no memory. A piece of a file shown there is a shared mapping of the file
//! itself, so its pages are the host's page cache of the file and nothing else; a guest process
//! that has such a page maps it from the same file.

use crate::{PAGE, VIEW};
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};

/// What a piece of the room shows, in one word: the file's descriptor plus one (so that 0 is
/// nothing) in the high half, and where in the file the piece begins, in pieces, in the low half.
fn shown_word(file: u32, from: u64) -> u64 {
    ((u64::from(file) + 1) << 32) | (from / VIEW)
}

pub(crate) struct Section {
    file: libc::c_int,
    view: *mut u8,
    len: usize,
    // How many bytes of addresses for pages of files follow the view.
    room: usize,
    // For each piece of the room, what it shows ([`shown_word`]), or 0. A fault's handler reads
    // it, so it takes no lock: words the host gives memory to only where a piece was shown, and
    // null without room.
    shown: *const AtomicU64,
    // Whether this view may hold code: the maker's does.
    code: bool,
}

/// `len` bytes anywhere the host chooses that read as zeros and may be written, and take memory
/// only for the pages that are written.
fn zeros(len: usize) -> Result<*mut u8> {
    // SAFETY: a new range anywhere the host chooses; nothing of this process is touched.
    let words = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    if words == libc::MAP_FAILED {
        return Err(Error::last_os_error());
    }
    Ok(words.cast())
}

/// Has the `len` bytes at `at` reach nothing, in place of what was there, or takes `len` such
/// bytes anywhere the host chooses when `at` is null. They take no memory, and a touch of them
/// faults.
///
/// # Safety
///
/// Unless `at` is null, the `len` bytes at `at` are the caller's to replace.
unsafe fn nothing_at(at: *mut u8, len: usize) -> Result<*mut u8> {
    let fixed = if at.is_null() { 0 } else { libc::MAP_FIXED };
    // SAFETY: the caller's contract; nothing else of this process is touched.
    let view = unsafe {
        libc::mmap(
            at.cast(),
            len,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | fixed,
            -1,
            0,
        )
    };
    if view == libc::MAP_FAILED {
        return Err(Error::last_os_error());
    }
    Ok(view.cast())
}

/// `len` bytes that reach nothing ([`nothing_at`]), at a multiple of `block`, which is a power of
/// two and whole pages.
fn nothing_aligned(len: usize, block: usize) -> Result<*mut u8> {
    // The host aligns to its own page only, so a block more is taken, and what is before and
    // after the aligned part is let go of.
    let whole = len
        .checked_add(block)
        .ok_or_else(|| Error::from(ErrorKind::OutOfMemory))?;
    // SAFETY: a new range anywhere the host chooses.
    let taken = unsafe { nothing_at(std::ptr::null_mut(), whole) }?;
    let before = (taken as usize).next_multiple_of(block) - taken as usize;
    // SAFETY: inside the range taken above, which is a block longer than what is kept.
    let at = unsafe { taken.add(before) };
    // SAFETY: both ends are of the range taken above, and nothing uses them. `before` is less
    // than a block, so the second is never empty.
    unsafe {
        if before != 0 {
            libc::munmap(taken.cast(), before);
        }
        libc::munmap(at.add(len).cast(), block - before);
    }
    Ok(at)
}

// SAFETY: the view is raw memory reached through pointers the callers answer for, and the
// descriptor is of a file any thread may use.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Section {
    pub(crate) fn create(len: u64, room: u64, block: u64) -> Result<Self> {
        // No name in any file system, and closed in a program this process starts: a guest
        // process is given a descriptor of its own.
        let name = c"pool".as_ptr();
        // The file may hold code, said outright where the host knows the flag. A host from
        // before the flag refuses it and allows code anyway.
        // SAFETY: the name is a string that ends in a zero byte; the flags are plain values.
        let mut file = unsafe { libc::memfd_create(name, libc::MFD_CLOEXEC | libc::MFD_EXEC) };
        if file < 0 && Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
            // SAFETY: as above.
            file = unsafe { libc::memfd_create(name, libc::MFD_CLOEXEC) };
        }
        if file < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: the descriptor was made above and is this function's own.
        if unsafe { libc::ftruncate(file, len as libc::off_t) } != 0 {
            let error = Error::last_os_error();
            // SAFETY: the descriptor is this function's to close on failure.
            unsafe { libc::close(file) };
            return Err(error);
        }
        // SAFETY: the descriptor is owned by the result.
        unsafe { Self::map(file, len, room, Some(block)) }
    }

    /// # Safety
    ///
    /// `handle` is this process's own descriptor of a pool's file of at least `len` bytes.
    /// The result owns it.
    pub(crate) unsafe fn open(handle: usize, len: u64) -> Result<Self> {
        // SAFETY: the caller's contract.
        unsafe { Self::map(handle as libc::c_int, len, 0, None) }
    }

    /// The maker's view begins at a multiple of `block`, and may hold code. A process that opens
    /// the pool gives none: its view may begin anywhere.
    ///
    /// # Safety
    ///
    /// As [`Section::open`].
    unsafe fn map(file: libc::c_int, len: u64, room: u64, block: Option<u64>) -> Result<Self> {
        let (len, room) = (len as usize, room as usize);
        // The maker's view and its room are taken as one range first, so that the view begins at
        // a whole block and the room follows it; the view then takes the range's first bytes.
        let (at, fixed) = match block {
            None => (std::ptr::null_mut(), 0),
            Some(block) => match nothing_aligned(len + room, block as usize) {
                Ok(at) => (at, libc::MAP_FIXED),
                Err(error) => {
                    // SAFETY: the descriptor is this function's to close on failure.
                    unsafe { libc::close(file) };
                    return Err(error);
                }
            },
        };
        // SAFETY: a new mapping anywhere the host chooses, or in the range taken above.
        let view = unsafe {
            libc::mmap(
                at.cast(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | fixed,
                file,
                0,
            )
        };
        if view == libc::MAP_FAILED {
            let error = Error::last_os_error();
            // SAFETY: the range and the descriptor are this function's to let go of on failure.
            unsafe {
                if !at.is_null() {
                    libc::munmap(at.cast(), len + room);
                }
                libc::close(file);
            }
            return Err(error);
        }
        let shown = match room {
            0 => std::ptr::null(),
            // Its pages read as zeros, words that say nothing is shown, and take memory only once
            // written.
            _ => match zeros(room / VIEW as usize * 8) {
                Ok(words) => words.cast_const().cast(),
                Err(error) => {
                    // SAFETY: the view, the room and the descriptor are this function's.
                    unsafe {
                        libc::munmap(view, len + room);
                        libc::close(file);
                    }
                    return Err(error);
                }
            },
        };
        Ok(Self {
            file,
            view: view.cast(),
            len,
            room,
            shown,
            code: block.is_some(),
        })
    }

    /// The word that says what the piece at `piece` of the room shows.
    fn shown(&self, piece: u64) -> &AtomicU64 {
        debug_assert!(piece < self.room as u64 && !self.shown.is_null());
        // SAFETY: one word for each piece of the room, which lives as long as the value.
        unsafe { &*self.shown.add((piece / VIEW) as usize) }
    }

    /// Maps the `len` bytes of the file `file` (this process's descriptor of it) from byte
    /// `from` at `piece` in the room, in place of what was there, shared: they are the host's
    /// cache of the file, and a write, with `write`, is the file's. The rest of the piece after
    /// the file's last page reaches nothing.
    pub(crate) fn show_file(
        &self,
        piece: u64,
        file: u32,
        from: u64,
        len: u64,
        write: bool,
    ) -> Result<()> {
        let at = self.room_at(piece)?;
        // Nothing is shown until the file is.
        self.shown(piece).store(0, Ordering::Release);
        let pages = len.div_ceil(PAGE) * PAGE;
        if pages < VIEW {
            // SAFETY: the bytes after the file's pages are the room's.
            unsafe { nothing_at(at.add(pages as usize), (VIEW - pages) as usize)? };
        }
        let access = match write {
            true => libc::PROT_READ | libc::PROT_WRITE,
            false => libc::PROT_READ,
        };
        // SAFETY: the piece is the room's; a value that is no descriptor of a file makes the
        // call fail.
        let view = unsafe {
            libc::mmap(
                at.cast(),
                pages as usize,
                access,
                libc::MAP_SHARED | libc::MAP_FIXED,
                file as libc::c_int,
                from as libc::off_t,
            )
        };
        if view == libc::MAP_FAILED {
            let error = Error::last_os_error();
            // A mapping in place of another that fails may have taken the old one away: the
            // piece shows nothing, as `Pool` records it.
            // SAFETY: the piece is the room's.
            let _ = unsafe { nothing_at(at, VIEW as usize) };
            return Err(error);
        }
        self.shown(piece)
            .store(shown_word(file, from), Ordering::Release);
        Ok(())
    }

    /// Has the piece at `piece` in the room reach nothing. The host keeps the file's pages only
    /// for as long as a mapping or a reader has them.
    pub(crate) fn hide_file(&self, piece: u64) -> Result<()> {
        let at = self.room_at(piece)?;
        self.shown(piece).store(0, Ordering::Release);
        // SAFETY: the piece is the room's.
        unsafe { nothing_at(at, VIEW as usize) }.map(drop)
    }

    /// Whether the page at `at` in the room is at or past the end that the file shown there has
    /// now: a program of the host cut the file short. `false` for a page inside the file, which
    /// the host could not read, and where nothing is shown. Only calls a signal handler may
    /// make: no allocation and no lock.
    fn cut_short(&self, at: u64) -> bool {
        if at < self.len as u64 || at >= (self.len + self.room) as u64 {
            return false;
        }
        let place = at - self.len as u64;
        let word = self.shown(place - place % VIEW).load(Ordering::Acquire);
        if word == 0 {
            return false;
        }
        let file = ((word >> 32) - 1) as libc::c_int;
        let page = (word & u64::from(u32::MAX)) * VIEW + place % VIEW / PAGE * PAGE;
        // SAFETY: the structure is plain data, and zero is a valid value of it.
        let mut about: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: the call writes at most the structure; the descriptor stays open while the
        // piece is shown, and a stale one makes the call fail.
        if unsafe { libc::fstat(file, &mut about) } != 0 {
            return false;
        }
        page >= about.st_size as u64
    }

    /// Puts a page of zeros, this process's own, at `at` in the room, in place of a page of a
    /// file that a program of the host cut short while it was shown ([`Section::cut_short`]): the
    /// host faults for such a page, where a kernel's own cache of a file keeps the page it has.
    /// No allocation and no lock: it is called from a fault's handler.
    pub(crate) fn zero_cut_page(&self, at: u64) -> Result<()> {
        if at % PAGE != 0 || !self.cut_short(at) {
            return Err(ErrorKind::InvalidInput.into());
        }
        // SAFETY: the page is the room's.
        let page = unsafe {
            libc::mmap(
                self.view.add(at as usize).cast(),
                PAGE as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if page == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    /// Where the piece at `piece` of the room is.
    fn room_at(&self, piece: u64) -> Result<*mut u8> {
        if piece % VIEW != 0 || piece >= self.room as u64 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the pool has no such piece of room for files",
            ));
        }
        // SAFETY: inside the range of the view and the room.
        Ok(unsafe { self.view.add(self.len + piece as usize) })
    }

    pub(crate) fn handle(&self) -> usize {
        self.file as usize
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.view
    }

    /// Maps the `len` bytes of `code` from byte `from` at `at`, privately: for running, and for
    /// writing as a copy.
    pub(crate) fn show_code(
        &self,
        at: u64,
        code: &crate::code::host::Code,
        from: u64,
        len: u64,
    ) -> Result<()> {
        if !self.code {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool runs code in it",
            ));
        }
        // SAFETY: the range is inside the view, as `Pool` checked, and nothing uses it yet; the
        // mapping takes its place.
        let view = unsafe {
            libc::mmap(
                self.view.add(at as usize).cast(),
                len as usize,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_FIXED,
                code.descriptor(),
                from as libc::off_t,
            )
        };
        if view == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    /// Of the pages in the `len` bytes from `at`, as /proc/self/smaps counts them: those of the
    /// file in memory, and those that were written and are this process's own (anonymous).
    pub(crate) fn code_pages(&self, at: u64, len: u64) -> Result<crate::CodePages> {
        let start = self.view as u64 + at;
        let end = start + len;
        let maps = std::fs::read_to_string("/proc/self/smaps")?;
        let mut pages = crate::CodePages::default();
        let mut inside = false;
        let mut resident = 0;
        for line in maps.lines() {
            let field = |name: &str| {
                (line.strip_prefix(name))
                    .and_then(|rest| rest.trim().strip_suffix("kB"))
                    .and_then(|kib| kib.trim().parse::<u64>().ok())
                    .map(|kib| kib << 10)
            };
            if let Some((range, _)) = line.split_once(' ') {
                if let Some((from, to)) = range.split_once('-') {
                    if let (Ok(from), Ok(to)) =
                        (u64::from_str_radix(from, 16), u64::from_str_radix(to, 16))
                    {
                        // The pool's own pages are its file in memory; the image's are of
                        // the image file.
                        inside = from >= start && to <= end && !line.contains("/memfd:");
                        continue;
                    }
                }
            }
            if !inside {
                continue;
            }
            if let Some(rss) = field("Rss:") {
                resident = rss;
            } else if let Some(anonymous) = field("Anonymous:") {
                pages.own += anonymous;
                pages.cached += resident.saturating_sub(anonymous);
            }
        }
        Ok(pages)
    }

    pub(crate) fn parts(&self) -> *const u64 {
        std::ptr::null()
    }

    pub(crate) fn commit(&self, _at: u64, _len: u64) -> Result<()> {
        Ok(())
    }

    pub(crate) fn allow_code(&self, at: u64, len: u64) -> Result<()> {
        if !self.code {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool runs code in it",
            ));
        }
        // SAFETY: the range is inside the view, as `Pool` checked; the pages keep their
        // contents.
        let done = unsafe {
            libc::mprotect(
                self.view.add(at as usize).cast(),
                len as usize,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            )
        };
        if done != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn piece(&self, _at: u64) -> Option<(usize, u64)> {
        None
    }

    pub(crate) fn committed_pieces(&self) -> Vec<u64> {
        Vec::new()
    }

    /// Where this process shows pages of the pool: all of it, from the pool's file.
    pub(crate) fn shown_parts(&self) -> Vec<(u64, u64)> {
        vec![(0, self.len as u64)]
    }

    pub(crate) fn shut(&self, at: u64, len: u64, shut: bool) -> Result<()> {
        let access = match shut {
            true => libc::PROT_NONE,
            false => libc::PROT_READ | libc::PROT_WRITE,
        };
        // SAFETY: the range is inside the view, as `Pool` checked; the pages keep their contents
        // and only this view changes.
        if unsafe { libc::mprotect(self.view.add(at as usize).cast(), len as usize, access) } != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    /// Maps `file` from byte `from` in place of the piece at `at` of the view, shared, and gives
    /// the pool's own pages there back: the piece's pages are that file's from now on, in this
    /// view. They read as zeros, as the file's new pages do.
    pub(crate) fn lend_piece(&self, at: u64, file: libc::c_int, from: u64) -> Result<()> {
        // SAFETY: the piece is inside the view, as `Pool` checked, and the mapping takes its
        // place; a value that is no descriptor of a file makes the call fail.
        let view = unsafe {
            libc::mmap(
                self.view.add(at as usize).cast(),
                VIEW as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                file,
                from as libc::off_t,
            )
        };
        if view == libc::MAP_FAILED {
            let error = Error::last_os_error();
            // A mapping in place of another that fails may have taken the old one away.
            let _ = self.take_back_piece(at);
            return Err(error);
        }
        self.discard(at, VIEW, false)
    }

    /// The piece at `at` of the view is the pool's file's again, of zeros, in place of whatever
    /// file [`Section::lend_piece`] mapped there.
    pub(crate) fn take_back_piece(&self, at: u64) -> Result<()> {
        self.discard(at, VIEW, false)?;
        // SAFETY: the piece is inside the view, as `Pool` checked, and the mapping takes its
        // place.
        let view = unsafe {
            libc::mmap(
                self.view.add(at as usize).cast(),
                VIEW as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                self.file,
                at as libc::off_t,
            )
        };
        if view == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn discard(&self, at: u64, len: u64, _behind: bool) -> Result<()> {
        // SAFETY: the range is inside the file, as `Pool` checked; the call drops the pages'
        // contents in every mapping and nothing else.
        let done = unsafe {
            libc::fallocate(
                self.file,
                libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                at as libc::off_t,
                len as libc::off_t,
            )
        };
        if done != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: the mapping, the room after it, the words of the room and the descriptor are
        // this value's own.
        unsafe {
            libc::munmap(self.view.cast(), self.len + self.room);
            if !self.shown.is_null() {
                libc::munmap(self.shown.cast_mut().cast(), self.room / VIEW as usize * 8);
            }
            libc::close(self.file);
        }
    }
}

/// A pool as a guest process has it on Linux: the descriptor of the pool's file, and no view of
/// it.
///
/// The process maps from the file the pages its address space has ([`crate::AddressSpace`]),
/// the pages of its queue of changes ([`crate::Changes::map`]), and nothing else of the pool. It
/// reads and writes what the kernel asks of the kernel's memory with `pread` and `pwrite`, so the
/// kernel's memory is reachable without a mapping of it.
pub struct PoolFile {
    file: OwnedFd,
    len: u64,
}

impl PoolFile {
    /// The pool of `len` bytes whose file `handle` is, as its maker gave it
    /// ([`crate::Pool::handle`]).
    ///
    /// # Safety
    ///
    /// `handle` is this process's own descriptor of a pool's file of `len` bytes, and nothing
    /// else uses or closes it.
    pub unsafe fn open(handle: usize, len: u64) -> Self {
        Self {
            // SAFETY: the caller's contract.
            file: unsafe { OwnedFd::from_raw_fd(handle as libc::c_int) },
            len,
        }
    }

    /// The pool's length in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the pool has no pages. It never has none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn descriptor(&self) -> libc::c_int {
        self.file.as_raw_fd()
    }

    fn check(&self, at: u64, len: u64) -> Result<()> {
        match at.checked_add(len) {
            Some(end) if end <= self.len => Ok(()),
            // No message: a guest process reads the pool from a signal handler, which takes nothing
            // from the program's allocator.
            _ => Err(ErrorKind::InvalidInput.into()),
        }
    }

    /// Copies the bytes at `at` of the pool into `into`.
    pub fn read(&self, at: u64, into: &mut [u8]) -> Result<()> {
        // SAFETY: `into` is this many bytes that may be written.
        unsafe { self.read_to(at, into.as_mut_ptr(), into.len() as u64) }
    }

    /// Copies `from` into the bytes at `at` of the pool.
    pub fn write(&self, at: u64, from: &[u8]) -> Result<()> {
        // SAFETY: `from` is this many bytes that may be read.
        unsafe { self.write_from(at, from.as_ptr(), from.len() as u64) }
    }

    /// Copies the `len` bytes at `at` of the pool to `into`.
    ///
    /// # Safety
    ///
    /// `into` is `len` bytes of this process that may be written.
    pub(crate) unsafe fn read_to(&self, at: u64, into: *mut u8, len: u64) -> Result<()> {
        self.check(at, len)?;
        let mut done = 0;
        while done < len {
            // SAFETY: the caller's contract; the call writes at most what is left of `into`.
            let read = unsafe {
                libc::pread(
                    self.descriptor(),
                    into.add(done as usize).cast(),
                    (len - done) as usize,
                    (at + done) as libc::off_t,
                )
            };
            match read {
                0 => return Err(ErrorKind::UnexpectedEof.into()),
                read if read < 0 => {
                    let error = Error::last_os_error();
                    if error.kind() != ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
                read => done += read as u64,
            }
        }
        Ok(())
    }

    /// Copies the `len` bytes at `from` into the pool at `at`.
    ///
    /// # Safety
    ///
    /// `from` is `len` bytes of this process that may be read.
    pub(crate) unsafe fn write_from(&self, at: u64, from: *const u8, len: u64) -> Result<()> {
        self.check(at, len)?;
        let mut done = 0;
        while done < len {
            // SAFETY: the caller's contract; the call reads at most what is left of `from`.
            let written = unsafe {
                libc::pwrite(
                    self.descriptor(),
                    from.add(done as usize).cast(),
                    (len - done) as usize,
                    (at + done) as libc::off_t,
                )
            };
            match written {
                0 => return Err(ErrorKind::WriteZero.into()),
                written if written < 0 => {
                    let error = Error::last_os_error();
                    if error.kind() != ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
                written => done += written as u64,
            }
        }
        Ok(())
    }

    /// Has the `len` bytes at `at` of the pool read as zeros, with no memory behind them.
    pub(crate) fn zero(&self, at: u64, len: u64) -> Result<()> {
        self.check(at, len)?;
        // SAFETY: the range is inside the file; the call drops the pages' contents and nothing
        // else.
        let done = unsafe {
            libc::fallocate(
                self.descriptor(),
                libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                at as libc::off_t,
                len as libc::off_t,
            )
        };
        if done != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}
