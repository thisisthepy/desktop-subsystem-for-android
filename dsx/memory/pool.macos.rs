//! A pool on macOS: named memory entries that the kernel's process makes and owns, so the host
//! counts their pages in its footprint once, however many processes map them.
//!
//! The process that made the pool maps the entries one after the other for the pool's whole
//! length; a guest process is given send rights to the same entries and maps them the same way
//! ([`Section::open`]), so a page of the pool is one page of host memory wherever it is seen. A
//! page takes memory when it is first touched.
//!
//! The host's page is 16 KiB and the guest's is 4 KiB, so a page the kernel frees goes back to
//! the host only once the other three of its host page are free too ([`crate::groups::Groups`]).
//! A part of 64 KiB with a free page in it is not ready ([`Section::parts`]): the kernel has it
//! made ready before it touches it again, which marks the page used and has a host page that
//! went back counted in the footprint again.
//!
//! A pool with room for files has its room right after the pages, where pieces of files are
//! mapped shared: their pages are the host's cache of the file and nothing else.

use crate::groups::{Groups, Turn};
use crate::mach::{self, Port};
use crate::VIEW;
use std::io::{Error, ErrorKind, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// What the maker's view of the pool may be given later: running too, for the kernel's code.
const MOST: i32 = mach::VM_PROT_READ | mach::VM_PROT_WRITE | mach::VM_PROT_EXECUTE;
const READ_WRITE: i32 = mach::VM_PROT_READ | mach::VM_PROT_WRITE;

/// What a piece of the room shows, in one word: the file's descriptor plus one (so that 0 is
/// nothing) in the high half, and where in the file the piece begins, in pieces, in the low half.
fn shown_word(file: u32, from: u64) -> u64 {
    ((u64::from(file) + 1) << 32) | (from / VIEW)
}

pub(crate) struct Section {
    entries: Vec<Port>,
    view: *mut u8,
    len: usize,
    // How many bytes of addresses for pages of files follow the view.
    room: usize,
    // For each piece of the room, what it shows (`shown_word`), or 0. A fault's handler reads
    // it, so it takes no lock: pages of zeros that take memory only where a piece was shown, and
    // null without room.
    shown: *const AtomicU64,
    // Whether this view may hold code: the maker's does.
    code: bool,
    // The maker's: which guest pages are free in each host page.
    groups: Option<Mutex<Groups>>,
    // The maker's: which parts of 64 KiB are ready, a bit each.
    ready: Option<Vec<AtomicU64>>,
}

// SAFETY: the view is raw memory reached through pointers the callers answer for; the ports are
// names any thread of the process may use.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Section {
    pub(crate) fn create(len: u64, room: u64, block: u64) -> Result<Self> {
        let host_page = mach::host_page();
        if len % host_page != 0 || room % host_page != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a pool on this host is whole pages of the host's",
            ));
        }
        let entries = mach::make_entries(len, true)?;
        let parts = len.div_ceil(VIEW).div_ceil(64) as usize;
        let mut section = Self {
            entries,
            view: std::ptr::null_mut(),
            len: len as usize,
            room: room as usize,
            shown: std::ptr::null(),
            code: true,
            groups: Some(Mutex::new(Groups::new(len, host_page))),
            // Every page is there: one nobody touched yet reads as zeros, and takes memory on
            // its first touch.
            ready: Some((0..parts).map(|_| AtomicU64::new(u64::MAX)).collect()),
        };
        section.view = section.map(MOST, Some(block))?;
        if room != 0 {
            let words = (room / VIEW) as usize * 8;
            // SAFETY: a new mapping anywhere the host chooses, of pages that read as zeros.
            let shown = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    words,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            if shown == libc::MAP_FAILED {
                return Err(Error::last_os_error());
            }
            section.shown = shown.cast_const().cast();
        }
        Ok(section)
    }

    /// The pool of `len` bytes made of `entries`, send rights of this process's own, in order.
    /// The result owns them.
    pub(crate) fn open(entries: Vec<Port>, len: u64) -> Result<Self> {
        if entries.len() as u64 != len.div_ceil(mach::ENTRY) {
            entries.into_iter().for_each(mach::release);
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the pool's entries do not cover its length",
            ));
        }
        let mut section = Self {
            entries,
            view: std::ptr::null_mut(),
            len: len as usize,
            room: 0,
            shown: std::ptr::null(),
            code: false,
            groups: None,
            ready: None,
        };
        section.view = section.map(READ_WRITE, None)?;
        Ok(section)
    }

    /// Maps the entries for the pool's length, with the room behind them reaching nothing: at a
    /// multiple of `block` for the maker, and anywhere for a process that opens the pool.
    fn map(&self, most: i32, block: Option<u64>) -> Result<*mut u8> {
        let len = (self.len + self.room) as u64;
        let view = match block {
            Some(block) => mach::reserve_aligned(len, block)?,
            None => mach::reserve(len)?,
        };
        // SAFETY: the range was taken above for this, and nothing else uses it.
        let mapped =
            unsafe { mach::map_entries(view, &self.entries, self.len as u64, READ_WRITE, most) };
        if let Err(error) = mapped {
            // SAFETY: the range taken above.
            unsafe { libc::munmap(view.cast(), self.len + self.room) };
            return Err(error);
        }
        Ok(view)
    }

    /// The entries the pool is made of, in order, as this process names them. A guest process
    /// is given a send right to each.
    pub(crate) fn entries(&self) -> &[Port] {
        &self.entries
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.view
    }

    pub(crate) fn host_page(&self) -> u64 {
        mach::host_page()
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
        // The host maps whole pages of its own; the last one may go on past the file's end.
        let host_page = mach::host_page();
        let pages = len.div_ceil(host_page) * host_page;
        if pages < VIEW {
            // SAFETY: the bytes after the file's pages are the room's.
            unsafe { mach::nothing_at(at.add(pages as usize), VIEW - pages)? };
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
            let _ = unsafe { mach::nothing_at(at, VIEW) };
            return Err(error);
        }
        self.shown(piece)
            .store(shown_word(file, from), Ordering::Release);
        Ok(())
    }

    fn shown(&self, piece: u64) -> &AtomicU64 {
        debug_assert!(piece < self.room as u64 && !self.shown.is_null());
        // SAFETY: one word for each piece of the room, which lives as long as the value.
        unsafe { &*self.shown.add((piece / VIEW) as usize) }
    }

    /// Whether the host page at `at` in the room lies wholly at or past the end of the file
    /// shown there: a touch of it faults, as the file was cut short while it was shown. Only
    /// calls a signal handler may make.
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
        let page = (word & u64::from(u32::MAX)) * VIEW + place % VIEW;
        // SAFETY: the structure is plain data, and zero is a valid value of it.
        let mut about: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: the call writes at most the structure; the descriptor stays open while the
        // piece is shown, and a stale one makes the call fail.
        if unsafe { libc::fstat(file, &mut about) } != 0 {
            return false;
        }
        page >= about.st_size as u64
    }

    /// Has the host page with byte `at` of the room read as zeros, when it is past the end of
    /// a file that a program of the host cut short while it was shown. No allocation and no
    /// lock: it is called from a fault's handler.
    pub(crate) fn zero_cut_page(&self, at: u64) -> Result<()> {
        let host_page = mach::host_page();
        let at = at - at % host_page;
        if !self.cut_short(at) {
            return Err(ErrorKind::InvalidInput.into());
        }
        // SAFETY: the page is the room's.
        let page = unsafe {
            libc::mmap(
                self.view.add(at as usize).cast(),
                host_page as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if page == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn hide_file(&self, piece: u64) -> Result<()> {
        let at = self.room_at(piece)?;
        self.shown(piece).store(0, Ordering::Release);
        // SAFETY: the piece is the room's.
        unsafe { mach::nothing_at(at, VIEW) }
    }

    /// Maps the `len` bytes of `code` from byte `from` at `at`, privately, to be read and
    /// written: the kernel fills in the addresses in them. [`Section::seal_code`] has them run
    /// afterwards, and written no more: this host never lets memory be written and run at once.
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
                libc::PROT_READ | libc::PROT_WRITE,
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

    /// Of the pages in the `len` bytes from `at`, as the host says of each of its pages: those
    /// that are the host's cache of the file, and those that were written and are this process's
    /// own.
    pub(crate) fn code_pages(&self, at: u64, len: u64) -> Result<crate::CodePages> {
        const INCORE: libc::c_char = 0x1;
        const COPIED: libc::c_char = 0x40;
        const ANONYMOUS: libc::c_char = 0x80u8 as libc::c_char;
        let host_page = mach::host_page();
        let first = at - at % host_page;
        let end = (at + len).div_ceil(host_page) * host_page;
        let mut states = vec![0 as libc::c_char; ((end - first) / host_page) as usize];
        // SAFETY: the range is inside the view; the call writes one byte for each host page.
        let asked = unsafe {
            libc::mincore(
                self.view.add(first as usize).cast(),
                (end - first) as usize,
                states.as_mut_ptr(),
            )
        };
        if asked != 0 {
            return Err(Error::last_os_error());
        }
        let mut pages = crate::CodePages::default();
        for state in states {
            if state & INCORE == 0 {
                continue;
            }
            if state & (COPIED | ANONYMOUS) != 0 {
                pages.own += host_page;
            } else {
                pages.cached += host_page;
            }
        }
        Ok(pages)
    }

    pub(crate) fn parts(&self) -> *const u64 {
        match &self.ready {
            Some(ready) => ready.as_ptr().cast(),
            None => std::ptr::null(),
        }
    }

    /// Sets the bit of each part of 64 KiB from `first` to `end` whose host pages have no free
    /// page and none that went back, and clears the others.
    fn mark_parts(&self, groups: &Groups, first: u64, end: u64) {
        let Some(ready) = &self.ready else {
            return;
        };
        let host_page = groups.host_page();
        let mut part = first - first % VIEW;
        while part < end {
            let last = (part + VIEW).min(self.len as u64);
            let mut group = part;
            let mut whole = true;
            while group < last {
                whole &= !groups.pending(group);
                group += host_page;
            }
            let (word, bit) = ((part / VIEW / 64) as usize, (part / VIEW) % 64);
            match whole {
                true => ready[word].fetch_or(1 << bit, Ordering::AcqRel),
                false => ready[word].fetch_and(!(1 << bit), Ordering::AcqRel),
            };
            part += VIEW;
        }
    }

    /// Marks the pages used, and has each host page among them that went back count in the
    /// footprint again before anything is written to it.
    pub(crate) fn commit(&self, at: u64, len: u64) -> Result<()> {
        let Some(groups) = &self.groups else {
            return Ok(());
        };
        let mut groups = groups.lock().unwrap_or_else(|held| held.into_inner());
        let host_page = groups.host_page();
        let mut failed = None;
        groups.take(at, len, |turn| {
            if let Turn::Reuse(group) = turn {
                // SAFETY: a whole host page of the view.
                let reused = unsafe { mach::reuse(self.view.add(group as usize), host_page) };
                failed = failed.take().or(reused.err());
            }
        });
        self.mark_parts(&groups, at, at + len);
        failed.map_or(Ok(()), Err)
    }

    /// The kernel's code is run from the pages of its file only ([`Section::seal_code`]): the
    /// rest of the pool is never run in place, so nothing here changes.
    pub(crate) fn allow_code(&self, _at: u64, _len: u64) -> Result<()> {
        if !self.code {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool runs code in it",
            ));
        }
        Ok(())
    }

    /// Has the `len` bytes from `at`, whole pages of the host's, be read and run, and written no
    /// more.
    pub(crate) fn seal_code(&self, at: u64, len: u64) -> Result<()> {
        let host_page = mach::host_page();
        if !self.code || at % host_page != 0 || len % host_page != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "code is sealed in whole pages of the host's, by the process that made the pool",
            ));
        }
        // SAFETY: the range is inside the view, as `Pool` checked; the pages keep their contents.
        let done = unsafe {
            libc::mprotect(
                self.view.add(at as usize).cast(),
                len as usize,
                libc::PROT_READ | libc::PROT_EXEC,
            )
        };
        if done != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    /// Has the pool's own memory at the `len` bytes from `at` again, in place of the pages of the
    /// kernel's file that [`Section::show_code`] put there, to be read and written: code the
    /// kernel frees once it has started. What the file's pages held is gone; the pool's pages
    /// read as they were left, which the kernel overwrites before it uses them.
    pub(crate) fn free_code(&self, at: u64, len: u64) -> Result<()> {
        let host_page = mach::host_page();
        if !self.code || at % host_page != 0 || len % host_page != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "code is freed in whole pages of the host's, by the process that made the pool",
            ));
        }
        let mut done = 0;
        while done < len {
            let byte = at + done;
            let (index, offset) = ((byte / mach::ENTRY) as usize, byte % mach::ENTRY);
            let part = (len - done).min(mach::ENTRY - offset);
            // SAFETY: the range is inside the view, as `Pool` checked; the entry's memory takes
            // the place of the file's pages there.
            unsafe {
                mach::map_at(
                    self.view.add(byte as usize),
                    self.entries[index],
                    offset,
                    part,
                    READ_WRITE,
                    MOST,
                )?
            };
            done += part;
        }
        Ok(())
    }

    pub(crate) fn piece(&self, _at: u64) -> Option<(usize, u64)> {
        None
    }

    pub(crate) fn committed_pieces(&self) -> Vec<u64> {
        Vec::new()
    }

    /// This process shows the whole pool, one entry after the other.
    pub(crate) fn shown_parts(&self) -> Vec<(u64, u64)> {
        vec![(0, self.len as u64)]
    }

    pub(crate) fn shut(&self, at: u64, len: u64, shut: bool) -> Result<()> {
        // A host page holds four of the guest's: one that is shut takes the others with it, so
        // a range that is not whole host pages is left as it is.
        let host_page = mach::host_page();
        let first = at.next_multiple_of(host_page);
        let end = (at + len) / host_page * host_page;
        if first >= end {
            return Ok(());
        }
        let access = match shut {
            true => libc::PROT_NONE,
            false => libc::PROT_READ | libc::PROT_WRITE,
        };
        // SAFETY: the range is inside the view, as `Pool` checked; the pages keep their contents
        // and only this view changes.
        let done = unsafe {
            libc::mprotect(
                self.view.add(first as usize).cast(),
                (end - first) as usize,
                access,
            )
        };
        if done != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    /// Marks the pages free. Each host page that is free as a whole goes back to the host,
    /// zeroed; a page whose host page is not free yet is zeroed in place, and its part is not
    /// ready until the kernel has it made ready again ([`Section::commit`]).
    pub(crate) fn discard(&self, at: u64, len: u64, _behind: bool) -> Result<()> {
        let Some(groups) = &self.groups else {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool gives its memory back",
            ));
        };
        let mut groups = groups.lock().unwrap_or_else(|held| held.into_inner());
        let host_page = groups.host_page();
        let mut gone = Vec::new();
        groups.free(at, len, |turn| {
            if let Turn::GiveBack(group) = turn {
                gone.push(group);
            }
        });
        let mut failed = None;
        let mut page = at;
        while page < at + len {
            let group = page - page % host_page;
            let end = (group + host_page).min(at + len);
            // SAFETY: the bytes are inside the view, whole pages the kernel has no use for and
            // that no address space has any more.
            let done = unsafe {
                match (gone.contains(&group), groups.gone(group)) {
                    (true, _) => mach::give_back(self.view.add(group as usize), host_page),
                    // It went back before, as zeros.
                    (false, true) => Ok(()),
                    (false, false) => {
                        self.view
                            .add(page as usize)
                            .write_bytes(0, (end - page) as usize);
                        Ok(())
                    }
                }
            };
            failed = failed.take().or(done.err());
            page = end;
        }
        self.mark_parts(&groups, at, at + len);
        failed.map_or(Ok(()), Err)
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: the mapping and the room after it are this value's own.
        unsafe { libc::munmap(self.view.cast(), self.len + self.room) };
        if !self.shown.is_null() {
            // SAFETY: the words are this value's own.
            unsafe { libc::munmap(self.shown.cast_mut().cast(), self.room / VIEW as usize * 8) };
        }
        for &entry in &self.entries {
            mach::release(entry);
        }
    }
}
