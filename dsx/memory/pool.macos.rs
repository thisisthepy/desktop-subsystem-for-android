//! A pool on macOS: addresses, over which the kernel's process has a piece of memory for each
//! [`VIEW`] bytes that hold pages in use.
//!
//! A piece is a named memory entry that the kernel's process makes when the kernel first uses a page
//! in it, and maps where it goes. The host counts it in that process's footprint, once, however many
//! processes map it, and its pages take memory when they are first touched. A guest process maps the
//! pieces it was given and nothing else of the pool: each comes to it as a port
//! ([`crate::peer::Pieces`]). Once every page of a piece is free, the kernel's process unmaps it and
//! has the guest processes do the same. The memory is the host's again with the last mapping, there
//! and then.
//!
//! This is the only way back that this host has at once for memory of its owner's: what it is told
//! of single pages (`madvise`) it acts on when it runs out of memory, or not at all. So the size of
//! a piece is what the kernel has to free together. Pages that are free in a piece that is not
//! free are given back the slow way ([`mach::give_back`]), in whole pages of the host's: its page is
//! 16 KiB and the guest's is 4 KiB.
//!
//! A piece with a free page in it is not ready ([`Section::parts`]): the kernel has it made ready
//! before it touches it again, which marks the page used.
//!
//! A piece the pool lends ([`Section::lend_piece`]) is a file of the host's own meanwhile, a
//! shared memory object with no name left, mapped where the pool's piece was: nothing that marks
//! pages or gives them back touches the file's.
//!
//! A pool with room for files has its room right after the pages, where pieces of files are
//! mapped shared: their pages are the host's cache of the file and nothing else.
//!
//! What the kernel has behind that, its window's own memory and a table of its process's, is in pieces
//! as well where its code runs in the guest processes too ([`Behind`]): only a piece can be given to one.
//! There the kernel's code and constants are one block, which a process is given at once and to read alone.
//! Its first pieces are the image file's own pages in every process, as nothing writes there.

use crate::mach::{self, Right};
use crate::peer::Pieces;
use crate::pool::Block;
use crate::{PAGE, VIEW};
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};
use std::ops::Range;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// What the maker's view of the pool may be given later: running too, for the kernel's code.
const MOST: i32 = mach::VM_PROT_READ | mach::VM_PROT_WRITE | mach::VM_PROT_EXECUTE;
const READ_WRITE: i32 = mach::VM_PROT_READ | mach::VM_PROT_WRITE;

/// In place of a piece's number, where the kernel's image file is shown ([`Section::show_code`]).
const CODE: u64 = u64::MAX;
/// In place of a piece's number, where the file of a lent piece is ([`Section::lend_piece`]).
const LENT: u64 = u64::MAX - 1;

/// The number the next piece gets. No two pieces of this process have the same.
static NEXT: AtomicU64 = AtomicU64::new(1);

/// What a piece of the room shows, in one word: the file's descriptor plus one (so that 0 is
/// nothing) in the high half, and where in the file the piece begins, in pieces, in the low half.
fn shown_word(file: u32, from: u64) -> u64 {
    ((u64::from(file) + 1) << 32) | (from / VIEW)
}

/// A new file of `len` bytes of zeros that exists only in memory and has no name, for pieces the
/// pool lends (`Pool::lend`): this process's own descriptor of it, and one to give away, which
/// only reads unless `write` says so. It takes memory only for the pages that are touched.
///
/// This host has no file in memory without a name, so the shared memory object has one while its
/// descriptors are opened, which only this process's user could open meanwhile.
pub(crate) fn lent_file(len: u64, write: bool) -> Result<(OwnedFd, OwnedFd)> {
    static MADE: AtomicU32 = AtomicU32::new(0);
    let open = |name: &str, flags: libc::c_int| {
        // SAFETY: a name that ends in a zero byte, and plain values. The host closes the
        // descriptor of this call in a program this process starts.
        let file = unsafe { libc::shm_open(name.as_ptr().cast(), flags, 0o600 as libc::c_uint) };
        match file {
            -1 => Err(Error::last_os_error()),
            // SAFETY: a descriptor made above that nothing else owns.
            file => Ok(unsafe { OwnedFd::from_raw_fd(file) }),
        }
    };
    let (name, file) = loop {
        let number = MADE.fetch_add(1, Ordering::Relaxed);
        // At most 31 bytes, the longest name this host takes.
        let name = format!("/dsx-lent-{}-{number:x}\0", std::process::id());
        match open(&name, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL) {
            Ok(file) => break (name, file),
            // A process of the same number ended between making its object and taking the name
            // away: the next name is free, or the one after.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    let given = match write {
        true => file.try_clone(),
        false => open(&name, libc::O_RDONLY),
    };
    // SAFETY: the name made above; the object stays for as long as something has it.
    unsafe { libc::shm_unlink(name.as_ptr().cast()) };
    // SAFETY: the object made above; its new bytes read as zeros.
    if unsafe { libc::ftruncate(file.as_raw_fd(), len as libc::off_t) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok((file, given?))
}

/// A bit for each guest page of a piece.
type Marks = u16;
const _: () = assert!(VIEW / PAGE == Marks::BITS as u64);

/// The marks of the pages from byte `from` to byte `to` of a piece, both whole pages.
fn marks(from: u64, to: u64) -> Marks {
    let below = |at: u64| (1u32 << (at / PAGE)) - 1;
    (below(to) & !below(from)) as Marks
}

/// What is in each [`VIEW`] bytes of the pool, in order. Both are zeroed memory from the host, which
/// it gives as it is touched, and never grow: a fault's handler changes them.
struct Parts {
    /// The number of the piece there, 0 for none.
    made: Vec<u64>,
    /// Which of its guest pages are free, or have their bytes elsewhere. A page nobody told of is
    /// taken as used.
    free: Vec<Marks>,
}

/// The bits that say which parts are ready: this process's alone, or behind the window with the table,
/// where whoever is given the pool's pieces can be given them too.
enum Ready {
    Alone(Vec<AtomicU64>),
    Behind(Arc<Behind>, usize),
}

impl std::ops::Deref for Ready {
    type Target = [AtomicU64];

    fn deref(&self) -> &[AtomicU64] {
        match self {
            Ready::Alone(words) => words,
            Ready::Behind(behind, words) => {
                let tables = behind.tables().expect("the words are behind them");
                // SAFETY: the words' piece is there as long as `behind` is, and everybody reads and
                // writes them as atomic words.
                unsafe {
                    let at = tables.base().add(tables.room() as usize);
                    std::slice::from_raw_parts(at.cast(), *words)
                }
            }
        }
    }
}

/// How many words have a bit for each part of `len` bytes.
fn words_for(len: u64) -> usize {
    len.div_ceil(VIEW).div_ceil(64) as usize
}

/// The addresses of the window that lies right behind a pool's own ([`crate::Window`]), which both of
/// them have, and of the table behind the window.
pub(crate) struct Behind {
    base: usize,
    len: u64,
    // The window's own memory, once there is any: where it begins in the window, and its pieces.
    own: OnceLock<(u64, Section)>,
    tables: Option<Tables>,
}

impl Behind {
    /// The window of `len` bytes at `base` and the table behind it, whose addresses are the value's.
    ///
    /// # Safety
    ///
    /// Nothing else uses or lets go of them.
    unsafe fn new(base: *mut u8, len: u64, tables: Option<Tables>) -> Self {
        Self {
            base: base as usize,
            len,
            own: OnceLock::new(),
            tables,
        }
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base as *mut u8
    }

    /// How long the window is.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// How long the window is with the table behind it.
    pub(crate) fn whole(&self) -> u64 {
        self.len + self.tables.as_ref().map_or(0, Tables::len)
    }

    pub(crate) fn tables(&self) -> Option<&Tables> {
        self.tables.as_ref()
    }

    /// The `len` bytes from `at` in the window are its own memory from now on. Once.
    pub(crate) fn begins(&self, at: u64, len: u64) {
        // SAFETY: the range is inside the window, as `Window` checked.
        let place = unsafe { self.base().add(at as usize) };
        let _ = self.own.set((at, Section::within(place, len)));
    }

    pub(crate) fn own(&self) -> Option<&(u64, Section)> {
        self.own.get()
    }

    /// The pieces that the byte at `at` is in, of the window's own memory or of the table behind it, and
    /// its place among them.
    fn pieces(&self, at: u64) -> Option<(&Section, u64)> {
        if let Some(at) = at.checked_sub(self.len) {
            let tables = self.tables.as_ref().filter(|it| at < it.len())?;
            return Some((&tables.pieces, at));
        }
        let (start, own) = self.own()?;
        let at = at.checked_sub(*start).filter(|&at| at < own.len as u64)?;
        Some((own, at))
    }

    /// The piece that holds the byte at `at`, as [`Section::piece`] says it.
    pub(crate) fn piece(&self, at: u64) -> Option<(usize, u64)> {
        let (pieces, at) = self.pieces(at)?;
        pieces.piece(at)
    }

    /// As [`Section::share`]. None is made: what is not there now is nobody's to be given.
    pub(crate) fn share(&self, at: u64) -> Result<(Right, u64)> {
        match self.pieces(at) {
            Some((pieces, at)) if pieces.piece(at).is_some() => pieces.share(at),
            _ => Err(ErrorKind::NotFound.into()),
        }
    }
}

impl Drop for Behind {
    fn drop(&mut self) {
        // SAFETY: the addresses are this value's own, and nothing in it touches them after this.
        unsafe { libc::munmap(self.base().cast(), self.whole() as usize) };
    }
}

/// The pieces of a table of the kernel's process ([`crate::table::Table`]) that lies behind the window.
/// The host gives a page of one as it is first touched, and sets nothing aside for it before.
pub(crate) struct Tables {
    pieces: Section,
    // How much of it is the table's. What follows are the bits of the pool ([`Ready`]).
    room: u64,
    // The pieces with nothing in them, each with the number it had when the last of it went.
    left: Mutex<BTreeMap<u64, u64>>,
}

impl Tables {
    /// How many bytes, whole pieces, follow a table for the bits of a pool of `len` bytes.
    pub(crate) fn ready_len(len: u64) -> u64 {
        (words_for(len) as u64 * 8).next_multiple_of(VIEW)
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.pieces.view
    }

    pub(crate) fn len(&self) -> u64 {
        self.pieces.len as u64
    }

    /// How long the table can be.
    pub(crate) fn room(&self) -> u64 {
        self.room
    }

    /// How many bytes the host set aside for the table beyond what is in use: none on this host.
    pub(crate) fn promised(&self) -> u64 {
        0
    }

    fn left(&self) -> MutexGuard<'_, BTreeMap<u64, u64>> {
        self.left.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Has the `len` bytes from `at`, whole pages, be there. A page that was not reads as zeros.
    pub(crate) fn have(&self, at: u64, len: u64) -> Result<()> {
        let mut left = self.left();
        for part in at / VIEW..(at + len).div_ceil(VIEW) {
            left.remove(&part);
        }
        self.pieces.begin_free(at, len);
        self.pieces.commit(at, len)
    }

    /// Gives the host back the memory of the `len` bytes from `at`, whole pages, which nobody touches.
    /// Names the pieces that other processes are to let go of, by their places in the table and with the
    /// numbers they had: they have others from now on. Also a piece with nothing left stays until
    /// [`Tables::release`]. If it went now and another came in its place, a process that has yet to let go
    /// of it would read there what the table said before.
    pub(crate) fn let_go(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        let mut left = self.left();
        let gone = self.pieces.clear(at, len)?;
        let mut had = Vec::new();
        for (place, made, empty) in gone {
            if empty {
                left.insert(place / VIEW, made);
            }
            had.push((place, made));
        }
        Ok(had)
    }

    /// Every other process let go of `gone`, which [`Tables::let_go`] named. Those that have had nothing
    /// in them since go.
    pub(crate) fn release(&self, gone: impl Iterator<Item = (u64, u64)>) -> Result<()> {
        let mut left = self.left();
        for (at, made) in gone {
            let part = at / VIEW;
            if left.get(&part) == Some(&made) {
                left.remove(&part);
                self.pieces.take(at)?;
            }
        }
        Ok(())
    }
}

pub(crate) struct Section {
    view: *mut u8,
    len: usize,
    // How many bytes of addresses for pages of files follow the view.
    room: usize,
    // For each piece of the room, what it shows (`shown_word`), or 0. A fault's handler reads
    // it, so it takes no lock: pages of zeros that take memory only where a piece was shown, and
    // null without room.
    shown: *const AtomicU64,
    parts: Mutex<Parts>,
    // The maker's: which parts of 64 KiB are ready, a bit each.
    ready: Option<Ready>,
    // What a guest process is given at once, to read alone, once there is any.
    block: OnceLock<Block>,
    // The addresses are a part of what `Behind` has, which lets go of them.
    within: bool,
    // A guest process's: where the pieces it is given come from. `None` for the maker, which runs
    // the kernel's code in its view and makes the pieces.
    from: Option<Mutex<Pieces>>,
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
        Self::at(mach::reserve_aligned(len + room, block)?, len, room)
    }

    /// As [`Section::create`], with the window of `window` bytes right behind the room and `tables` bytes
    /// for a table behind that, which may be 0, and then the bits that say what is ready behind those. All
    /// are whole pieces.
    pub(crate) fn create_with_behind(
        len: u64,
        room: u64,
        window: u64,
        tables: u64,
        block: u64,
    ) -> Result<(Self, Arc<Behind>)> {
        let after = match tables {
            0 => 0,
            tables => tables + Tables::ready_len(len),
        };
        let base = mach::reserve_aligned(len + room + window + after, block)?;
        // SAFETY: inside the range reserved above, each part of which is one value's own from here on.
        let behind = unsafe { base.add((len + room) as usize) };
        let tables = (tables != 0).then(|| Tables {
            // SAFETY: as above.
            pieces: Self::within(unsafe { behind.add(window as usize) }, after),
            room: tables,
            left: Mutex::default(),
        });
        // SAFETY: as above.
        let behind = Arc::new(unsafe { Behind::new(behind, window, tables) });
        let mut section = Self::at(base, len, room)?;
        if let Some(tables) = behind.tables() {
            tables.pieces.commit(tables.room, Tables::ready_len(len))?;
            section.ready = Some(Ready::Behind(behind.clone(), words_for(len)));
        }
        Ok((section, behind))
    }

    /// The pieces in the `len` bytes at `base`, which are a part of [`Behind`]'s addresses. No file and no
    /// code is ever among them, and nobody asks which are ready.
    fn within(base: *mut u8, len: u64) -> Self {
        let mut section = Self::of(base, len, 0);
        section.within = true;
        section
    }

    /// The kernel's process's pool in the reserved addresses at `base`.
    fn at(base: *mut u8, len: u64, room: u64) -> Result<Self> {
        let mut section = Self::of(base, len, room);
        section.ready = Some(Ready::Alone(
            (0..words_for(len)).map(|_| AtomicU64::new(0)).collect(),
        ));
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

    /// Addresses for a pool of `len` bytes that another process made, with the one piece that came
    /// first through `pieces`. The others come the same way ([`Section::give`]).
    pub(crate) fn open(mut pieces: Pieces, len: u64) -> Result<Self> {
        let (at, port) = pieces.first()?;
        let mut section = Self::of(mach::reserve(len)?, len, 0);
        section.put(at, &port)?;
        section.from = Some(Mutex::new(pieces));
        Ok(section)
    }

    /// The pool at `view`, `len` bytes of addresses and `room` more that reach nothing and are the
    /// result's from now on.
    fn of(view: *mut u8, len: u64, room: u64) -> Self {
        let parts = len.div_ceil(VIEW) as usize;
        Self {
            view,
            len: len as usize,
            room: room as usize,
            shown: std::ptr::null(),
            parts: Mutex::new(Parts {
                made: vec![0; parts],
                free: vec![0; parts],
            }),
            ready: None,
            block: OnceLock::new(),
            within: false,
            from: None,
        }
    }

    fn held(&self) -> MutexGuard<'_, Parts> {
        self.parts.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Whether this process made the pool.
    fn maker(&self) -> Result<()> {
        match self.from {
            None => Ok(()),
            Some(_) => Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool makes its pieces and gives them back",
            )),
        }
    }

    /// Has `block`, of whose pieces there is none yet, be there: the first of them mapped from `code`, to be
    /// read alone, and the others as memory. A guest process is given each of the two at once.
    pub(crate) fn commit_block(
        &self,
        block: &Block,
        code: Option<&crate::code::host::Code>,
    ) -> Result<()> {
        self.maker()?;
        self.has_block(block.clone())?;
        let (all, file_end) = (&block.all, block.file_end);
        if file_end < all.end {
            self.commit(file_end, all.end - file_end)?;
        }
        let mut parts = self.held();
        if let Some(code) = code.filter(|_| file_end > all.start) {
            // SAFETY: the range is inside the view, as `Pool` checked, and nothing uses it yet; the mapping
            // takes its place.
            let view = unsafe {
                libc::mmap(
                    self.view.add(all.start as usize).cast(),
                    (file_end - all.start) as usize,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE | libc::MAP_FIXED,
                    code.descriptor(),
                    block.from as libc::off_t,
                )
            };
            if view == libc::MAP_FAILED {
                return Err(Error::last_os_error());
            }
        }
        for given in [all.start..file_end, file_end..all.end] {
            if given.is_empty() {
                continue;
            }
            let made = NEXT.fetch_add(1, Ordering::Relaxed);
            for (part, ..) in Self::parts_of(given.start, given.end - given.start) {
                (parts.made[part], parts.free[part]) = (made, 0);
                self.mark(&parts, part);
            }
        }
        Ok(())
    }

    /// The maker has these bytes at once.
    pub(crate) fn has_block(&self, block: Block) -> Result<()> {
        let (all, file_end) = (block.all.clone(), block.file_end);
        let whole = [all.start, file_end, all.end]
            .iter()
            .all(|at| at % VIEW == 0);
        let right = whole && !all.is_empty() && (all.start..=all.end).contains(&file_end);
        if !right || self.block.set(block).is_err() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a pool has one block at the most, of whole pieces",
            ));
        }
        Ok(())
    }

    pub(crate) fn block(&self) -> Option<&Block> {
        self.block.get()
    }

    /// How long the part of the block is that this process was given at `at`, if one begins there.
    pub(crate) fn given_block_at(&self, at: u64) -> Option<u64> {
        self.from.as_ref()?;
        (self.block_of(at))
            .filter(|part| part.start == at)
            .map(|part| part.end - part.start)
    }

    /// What is given at once of the block that the byte at `at` is in.
    fn block_of(&self, at: u64) -> Option<Range<u64>> {
        Some(self.block.get()?.part_at(at)?.0)
    }

    /// Whether this process was given the piece that holds `at`, and has it.
    pub(crate) fn has_given(&self, at: u64) -> bool {
        self.from.is_some() && at < self.len as u64 && self.held().made[(at / VIEW) as usize] != 0
    }

    /// What is in the `len` bytes from `at` is lost, and no piece goes. Each of them has another number
    /// after this. Where each was, with the number it had, and whether it has nothing left.
    fn clear(&self, at: u64, len: u64) -> Result<Vec<(u64, u64, bool)>> {
        let (mut gone, mut failed) = (Vec::new(), None);
        let mut parts = self.held();
        for (part, from, to) in Self::parts_of(at, len) {
            if parts.made[part] == 0 {
                continue;
            }
            parts.free[part] |= marks(from, to);
            failed = failed.or(self.let_go(&parts, part, from, to).err());
            let made = NEXT.fetch_add(1, Ordering::Relaxed);
            let had = std::mem::replace(&mut parts.made[part], made);
            let empty = parts.free[part] == marks(0, self.place(part).1);
            gone.push((part as u64 * VIEW, had, empty));
        }
        failed.map_or(Ok(gone), Err)
    }

    /// The parts that the `len` bytes from `at` are in: the number of each, and which of its bytes
    /// they are.
    fn parts_of(at: u64, len: u64) -> impl Iterator<Item = (usize, u64, u64)> {
        (at / VIEW..(at + len).div_ceil(VIEW)).map(move |part| {
            let start = part * VIEW;
            let from = at.max(start) - start;
            (part as usize, from, (at + len - start).min(VIEW))
        })
    }

    /// Where the part `part` is, and how many bytes it has.
    fn place(&self, part: usize) -> (*mut u8, u64) {
        let at = part as u64 * VIEW;
        // SAFETY: inside the view.
        let place = unsafe { self.view.add(at as usize) };
        (place, VIEW.min(self.len as u64 - at))
    }

    /// Has a new piece be the part `part`, in place of what was there. Which of its pages are free
    /// stays as it is. It allocates nothing: a fault's handler calls it.
    fn make(&self, parts: &mut Parts, part: usize) -> Result<()> {
        let (place, len) = self.place(part);
        let entry = Right::of(mach::make_entry(len, true)?);
        // SAFETY: the part is the view's, and what was there is given up for the piece.
        unsafe { mach::map_at(place, entry.port(), len, READ_WRITE, MOST)? };
        parts.made[part] = NEXT.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Unmaps the piece that is the part `part`, whose pages are all free from then on, and returns
    /// its number. The part is not ready before the piece is gone.
    fn unmake(&self, parts: &mut Parts, part: usize) -> Result<u64> {
        let (place, len) = self.place(part);
        parts.free[part] = marks(0, len);
        self.mark(parts, part);
        // SAFETY: the part is the view's, and nobody has a use for what is in it here.
        unsafe { mach::nothing_at(place, len)? };
        Ok(std::mem::take(&mut parts.made[part]))
    }

    /// Sets the bit of the part `part` if there is a piece with no free page, and clears it
    /// otherwise.
    fn mark(&self, parts: &Parts, part: usize) {
        let Some(ready) = &self.ready else {
            return;
        };
        let (word, bit) = (&ready[part / 64], 1 << (part % 64));
        match parts.made[part] != 0 && parts.free[part] == 0 {
            true => word.fetch_or(bit, Ordering::AcqRel),
            false => word.fetch_and(!bit, Ordering::AcqRel),
        };
    }

    /// Maps the piece `port` names, which holds the byte `at`, in this process, a guest's.
    fn put(&self, at: u64, port: &Right) -> Result<()> {
        if at >= self.len as u64 || at % VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "the piece is not one of the pool's",
            ));
        }
        let mut parts = self.held();
        let (place, len) = self.place((at / VIEW) as usize);
        let (len, access) = match self.block_of(at) {
            Some(block) if block.start == at => (block.end - at, mach::VM_PROT_READ),
            Some(_) => {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "the piece is in the middle of a block",
                ))
            }
            None => (len, READ_WRITE),
        };
        // SAFETY: the parts are the view's, and what was there is replaced.
        unsafe { mach::map_at(place, port.port(), len, access, access)? };
        let made = NEXT.fetch_add(1, Ordering::Relaxed);
        for (part, ..) in Self::parts_of(at, len) {
            parts.made[part] = made;
        }
        Ok(())
    }

    /// Maps the piece at `at` that came as number `number`, the next one, in this process, a
    /// guest's.
    pub(crate) fn give(&self, at: u64, number: u64) -> Result<()> {
        let Some(from) = &self.from else {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "the process that made the pool is given no piece of it",
            ));
        };
        let at = at - at % VIEW;
        let mut from = from.lock().unwrap_or_else(|held| held.into_inner());
        self.put(at, &from.next(at, number)?)
    }

    /// Lets go of the piece that holds `at`: nothing is there any more in this process. Returns its
    /// number, if there was one.
    pub(crate) fn take(&self, at: u64) -> Result<Option<u64>> {
        if self.block_of(at).is_some() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the kernel's code stays for as long as its memory",
            ));
        }
        let part = (at / VIEW) as usize;
        let mut parts = self.held();
        match parts.made[part] {
            0 | CODE | LENT => Ok(None),
            _ => self.unmake(&mut parts, part).map(Some),
        }
    }

    /// A port that names the piece that holds `at`, for another process to map it by, and the
    /// piece's number. One that is not there is made: a change that waited may name a page of a
    /// piece that went meanwhile. Its pages are used by nobody then, and stay marked so.
    pub(crate) fn share(&self, at: u64) -> Result<(Right, u64)> {
        self.maker()?;
        let part = (at / VIEW) as usize;
        let mut parts = self.held();
        match parts.made[part] {
            0 => self.make(&mut parts, part)?,
            CODE | LENT => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "the kernel's code and what is lent are shared through their files",
                ))
            }
            _ => {}
        }
        let (place, len) = self.place(part);
        if let Some(block) = self.block_of(at) {
            // SAFETY: inside the view.
            let place = unsafe { self.view.add(block.start as usize) };
            let shared = mach::share(place, block.end - block.start, mach::VM_PROT_READ)?;
            return Ok((shared, parts.made[part]));
        }
        Ok((mach::share(place, len, READ_WRITE)?, parts.made[part]))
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
        self.maker()?;
        let mut parts = self.held();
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
        for (part, ..) in Self::parts_of(at, len) {
            (parts.made[part], parts.free[part]) = (CODE, 0);
            self.mark(&parts, part);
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

    /// Where there is no piece yet in the `len` bytes from `at`, the one to come begins with all its pages
    /// free. For memory that nobody touches before it was told of: a table, unlike the kernel's own.
    fn begin_free(&self, at: u64, len: u64) {
        let mut parts = self.held();
        for (part, ..) in Self::parts_of(at, len) {
            if parts.made[part] == 0 {
                parts.free[part] = marks(0, self.place(part).1);
            }
        }
    }

    /// Has the pages be there: marks them used, and makes the pieces they are in where there is none.
    pub(crate) fn commit(&self, at: u64, len: u64) -> Result<()> {
        self.maker()?;
        let mut parts = self.held();
        for (part, from, to) in Self::parts_of(at, len) {
            if parts.made[part] == 0 {
                self.make(&mut parts, part)?;
            }
            parts.free[part] &= !marks(from, to);
            self.mark(&parts, part);
        }
        Ok(())
    }

    /// Has the piece that holds `at` be there after the host refused a touch of it, with all its
    /// pages marked used: the kernel touches the others then without asking. Whether the touch can
    /// be done now. It allocates nothing: a fault's handler calls it.
    pub(crate) fn touched(&self, at: u64) -> bool {
        if self.from.is_some() {
            return false;
        }
        let part = (at / VIEW) as usize;
        let mut parts = self.held();
        match parts.made[part] {
            // What the kernel's code is not to do to itself is a fault.
            CODE => return false,
            0 => {
                if self.make(&mut parts, part).is_err() {
                    return false;
                }
            }
            // Another thread made it since the touch, or it is there and refused all the same.
            _ => {
                // SAFETY: inside the view.
                let place = unsafe { self.view.add(at as usize) };
                if mach::access_at(place).is_none_or(|access| access & READ_WRITE != READ_WRITE) {
                    return false;
                }
            }
        }
        parts.free[part] = 0;
        self.mark(&parts, part);
        true
    }

    /// Maps `file` from byte `from` in place of the piece at `at` of the view, shared: the piece's
    /// pages are that file's from now on, in this view. They read as zeros, as the file's new pages
    /// do, and are ready ([`Section::parts`]). The pool's own piece there goes. The caller gave it
    /// back first where another process may have it ([`Section::discard`] says which went).
    pub(crate) fn lend_piece(&self, at: u64, file: libc::c_int, from: u64) -> Result<()> {
        self.maker()?;
        let part = (at / VIEW) as usize;
        let mut parts = self.held();
        if matches!(parts.made[part], CODE | LENT) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the piece is not the pool's own memory",
            ));
        }
        self.unmake(&mut parts, part)?;
        // SAFETY: the piece is inside the view, as `Pool` checked, and the mapping takes the place of
        // addresses that reach nothing.
        let mapped =
            unsafe { mach::file_at(self.place(part).0, file as u32, from, VIEW, READ_WRITE) };
        if let Err(error) = mapped {
            // A mapping in place of another that fails may have taken the old one away.
            let _ = self.unmake(&mut parts, part);
            return Err(error);
        }
        (parts.made[part], parts.free[part]) = (LENT, 0);
        self.mark(&parts, part);
        Ok(())
    }

    /// The piece at `at` of the view is the pool's own again, free and of zeros, in place of the
    /// file [`Section::lend_piece`] mapped there. The kernel has it made ready before it touches it.
    pub(crate) fn take_back_piece(&self, at: u64) -> Result<()> {
        self.maker()?;
        let mut parts = self.held();
        self.unmake(&mut parts, (at / VIEW) as usize).map(drop)
    }

    /// The kernel's code is run from the pages of its file only ([`Section::seal_code`]): the
    /// rest of the pool is never run in place, so nothing here changes.
    pub(crate) fn allow_code(&self, _at: u64, _len: u64) -> Result<()> {
        self.maker()
    }

    /// Has the `len` bytes from `at`, whole pages of the host's, be read and run, and written no
    /// more.
    pub(crate) fn seal_code(&self, at: u64, len: u64) -> Result<()> {
        self.maker()?;
        let host_page = mach::host_page();
        if at % host_page != 0 || len % host_page != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "code is sealed in whole pages of the host's",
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

    /// Has the pool's own memory at the `len` bytes from `at` again, whole pieces, in place of the
    /// pages of the kernel's file that [`Section::show_code`] put there, to be read and written: code
    /// the kernel frees once it has started. What the file's pages held is gone; the new pieces read
    /// as zeros.
    pub(crate) fn free_code(&self, at: u64, len: u64) -> Result<()> {
        self.maker()?;
        if at % VIEW != 0 || len % VIEW != 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "code is freed in whole pieces of the pool",
            ));
        }
        let mut parts = self.held();
        for (part, ..) in Self::parts_of(at, len) {
            // Also where the code was copied into a piece, which is sealed as the file's pages are.
            self.make(&mut parts, part)?;
            parts.free[part] = 0;
            self.mark(&parts, part);
        }
        Ok(())
    }

    /// The piece that holds `at` as this process has it: where it is, and its number.
    pub(crate) fn piece(&self, at: u64) -> Option<(usize, u64)> {
        let part = (at / VIEW) as usize;
        match self.held().made[part] {
            0 | CODE | LENT => None,
            made => Some((self.place(part).0 as usize, made)),
        }
    }

    /// Where each piece is that this process has, in order, and how many bytes it has.
    fn pieces(&self) -> Vec<(u64, u64)> {
        let parts = self.held();
        (parts.made.iter().enumerate())
            .filter(|(_, &made)| !matches!(made, 0 | CODE | LENT))
            .map(|(part, _)| (part as u64 * VIEW, self.place(part).1))
            .collect()
    }

    pub(crate) fn taken(&self) -> Option<u64> {
        None
    }

    pub(crate) fn committed(&self) -> u64 {
        self.pieces().iter().map(|(_, len)| len).sum()
    }

    pub(crate) fn committed_pieces(&self) -> Vec<u64> {
        self.pieces().into_iter().map(|(at, _)| at).collect()
    }

    pub(crate) fn shut(&self, at: u64, len: u64, shut: bool) -> Result<()> {
        // A host page holds four of the guest's: one that is shut takes the others with it, so
        // a range that is not whole host pages is left as it is.
        let host_page = mach::host_page();
        let access = match shut {
            true => libc::PROT_NONE,
            false => libc::PROT_READ | libc::PROT_WRITE,
        };
        let parts = self.held();
        for (part, from, to) in Self::parts_of(at, len) {
            let (first, end) = (from.next_multiple_of(host_page), to / host_page * host_page);
            // Addresses with no piece reach nothing, and are to stay so.
            if first >= end || matches!(parts.made[part], 0 | CODE) {
                continue;
            }
            // SAFETY: the range is inside a piece the view has; the pages keep their contents and
            // only this view changes.
            let done = unsafe {
                libc::mprotect(
                    self.place(part).0.add(first as usize).cast(),
                    (end - first) as usize,
                    access,
                )
            };
            if done != 0 {
                return Err(Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Marks the pages free. A piece whose pages are all free goes: where it was reaches nothing,
    /// and the host has its memory once nobody else maps it. Returns where each was, with its
    /// number, for the processes that were given it. The pages in the others read as zeros, and the
    /// host pages that are free as a whole are the host's to take. A piece with a free page is not
    /// ready until the kernel has it made ready again ([`Section::commit`]).
    ///
    /// The kernel's code and a piece that is lent are not the pool's memory, and stay as they are
    /// ([`Section::free_code`], [`Section::take_back_piece`]).
    pub(crate) fn discard(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        self.maker()?;
        let (mut gone, mut failed) = (Vec::new(), None);
        let mut parts = self.held();
        for (part, from, to) in Self::parts_of(at, len) {
            if matches!(parts.made[part], CODE | LENT) {
                continue;
            }
            parts.free[part] |= marks(from, to);
            // Before anything in it goes: the kernel asks for a page of it again from here on.
            self.mark(&parts, part);
            if parts.made[part] == 0 {
                continue;
            }
            if parts.free[part] == marks(0, self.place(part).1) {
                match self.unmake(&mut parts, part) {
                    Ok(made) => gone.push((part as u64 * VIEW, made)),
                    Err(error) => failed = Some(error),
                }
                continue;
            }
            failed = failed.or(self.let_go(&parts, part, from, to).err());
        }
        failed.map_or(Ok(gone), Err)
    }

    /// What is in the pages is lost, and no piece goes: the kernel goes on using them, and nobody has
    /// to be told. It takes no lock that anybody holds while waiting, so the kernel may call it under
    /// one of its own. A host page they cover whole is the host's to take, and is ready all the same.
    /// A page that shares its host page with others is marked free, so that the host page goes with
    /// the last of the four: the kernel has it made ready again ([`Section::commit`]).
    pub(crate) fn empty(&self, at: u64, len: u64) -> Result<()> {
        self.maker()?;
        let host_page = mach::host_page();
        let mut failed = None;
        let mut parts = self.held();
        for (part, from, to) in Self::parts_of(at, len) {
            if matches!(parts.made[part], 0 | CODE | LENT) {
                continue;
            }
            let (first, end) = (from.next_multiple_of(host_page), to / host_page * host_page);
            parts.free[part] |= match first < end {
                true => marks(from, first) | marks(end, to),
                false => marks(from, to),
            };
            self.mark(&parts, part);
            failed = failed.or(self.let_go(&parts, part, from, to).err());
        }
        failed.map_or(Ok(()), Err)
    }

    /// Has the bytes from `from` to `to` of the part `part`, whose piece is there, read as zeros.
    /// Those of its host pages that they cover whole, or whose pages are all free, are the host's to
    /// take ([`mach::give_back`]).
    fn let_go(&self, parts: &Parts, part: usize, from: u64, to: u64) -> Result<()> {
        let host_page = mach::host_page();
        let place = self.place(part).0;
        let mut failed = None;
        let mut page = from - from % host_page;
        while page < to {
            let theirs = marks(page, page + host_page);
            let (first, end) = (page.max(from), (page + host_page).min(to));
            // SAFETY: the bytes are in a piece the view has, whole pages the kernel has no use for
            // and that no address space has any more.
            let done = unsafe {
                if end - first == host_page || parts.free[part] & theirs == theirs {
                    mach::give_back(place.add(page as usize), host_page)
                } else {
                    place
                        .add(first as usize)
                        .write_bytes(0, (end - first) as usize);
                    Ok(())
                }
            };
            failed = failed.or(done.err());
            page += host_page;
        }
        failed.map_or(Ok(()), Err)
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        if self.within {
            return;
        }
        // SAFETY: the range and the pieces mapped in it are this value's own.
        unsafe { libc::munmap(self.view.cast(), self.len + self.room) };
        if !self.shown.is_null() {
            // SAFETY: the words are this value's own.
            unsafe { libc::munmap(self.shown.cast_mut().cast(), self.room / VIEW as usize * 8) };
        }
    }
}
