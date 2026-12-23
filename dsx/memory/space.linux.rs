//! An address space on Linux: the guest's code runs in the host process itself, at the guest's
//! addresses, so a change is a change of the process's own memory map.
//!
//! The guest's kernel sets aside the only addresses the host may use in the process (`[host]`):
//! everything else is the guest's, and this maps there only what the kernel says. What the
//! address space needs of its own is in a [`Room`] among the host's addresses: a scratch area,
//! and the shelf, which has a place for each page of the pool (`crate::own`).
//!
//! - A page of the pool is mapped from the pool's file at the guest address, shared: there is one
//!   page in host memory however many processes map it.
//! - A page of a file is mapped from the file's descriptor: it is the host's cache of the file.
//! - A page of the process's own is its private memory, right at the guest address. The first
//!   time it is fresh zeros from the host. When the kernel takes it away but keeps it (to learn
//!   whether it is used, before it drops it), it stays where it is with no access (parked), and
//!   the guest's code faults on it as on nothing. When the kernel maps it again there, it is
//!   only allowed again; when at another address, it moves there with `mremap`, which copies
//!   nothing.
//! - When the kernel maps something else over a parked page, or over a page of the process's own
//!   that it moves away, the page moves onto its place on the shelf, with its bytes and without
//!   a copy, and stays there until the kernel maps it again, brings it or drops it. The shelf is
//!   among the host's own addresses, so nothing is ever mapped outside them for this. The
//!   kernel's process finds the page there too: a place is the page's number in the pool, and an
//!   empty place cannot be read, so it is told from a page that is at its guest address.
//! - Linux has no way to show one page of private memory at two addresses. When the kernel maps a
//!   page of the process's own at a second address while it is at the first, the page moves into
//!   the pool, at its own place there (one copy), and both addresses, and its place on the shelf,
//!   map it from the pool. The process alone still uses it; the kernel still counts it as the
//!   process's, and when it drops the page, the pool's page is free memory of the kernel's, which
//!   it gives back to the host as it does any.
//! - Bringing a page into the pool writes its bytes there with `pwrite` and maps the pool's page
//!   in its place. Taking a page home reads the pool's bytes into fresh private memory in the
//!   scratch area with `pread`, and moves that over the guest address with `mremap`, which
//!   replaces the pool's page in one step: no thread ever sees zeros there. While the bytes are
//!   copied, the page is read-only: a thread that writes it meanwhile waits for the kernel, as
//!   one that touches a page in the middle of a change does on every host.
//!
//! The host's own page tables are the truth for every thread of the process, so no thread has
//! anything to forget, and applying changes needs nothing more once the calls return.
//!
//! The guest's code reaches the address space from a signal handler, which may have stopped the
//! process anywhere, so nothing here takes memory from the program's allocator. What it keeps of
//! the runs, of the process's own pages and of the files it was given is in the room too: a book
//! for each ([`crate::book::Book`]), as large as the most the kernel can make it need, and a
//! table of the files. They are addresses only until an entry is written there.

use super::{Change, Run, Runs, Source};
use crate::book::{Book, Ordered};
use crate::file::{map_at, protection};
use crate::own::{map_fixed, move_pages, protect, unmap, Own};
use crate::{Access, PoolFile, PAGE};
use std::borrow::Borrow;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::sync::Arc;

/// How many pages a page going home moves through the scratch area at once.
const SCRATCH_PAGES: u64 = 16;
const SCRATCH: u64 = SCRATCH_PAGES * PAGE;

/// The numbers a change names a file by ([`AddressSpace::give_file`]) are below this: the most
/// files a process is given at once.
pub const FILE_NUMBERS: u32 = 1 << 20;

/// How many entries a page table of the guest's kernel has. Each run of pages the kernel maps
/// is at least one entry, and its page tables are pages of the pool, so a process has no more
/// runs than this many for each page of the pool.
const ENTRIES_PER_TABLE: u64 = PAGE / 8;

/// What an address space of a guest process keeps among the host's own addresses of the process
/// (`[host]`): the scratch area that pages going home are filled in, the shelf, a place for each
/// page of the pool, then its table of files and its books.
///
/// The kernel's process reads and writes a page of the process's own at its guest address, or at
/// its place on the shelf ([`Room::shelf`]) when it is there: it reads the place first, since a
/// place with no page cannot be read at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    at: u64,
    pool_len: u64,
}

/// Where each part of a room after its shelf is, from the room's start.
struct Parts {
    files: u64,
    owned: u64,
    parked: u64,
    runs: u64,
    end: u64,
}

/// `bytes`, rounded up to whole pages.
fn up(bytes: u64) -> u64 {
    bytes.div_ceil(PAGE) * PAGE
}

/// `entries`, or the most a book holds when that is fewer.
fn capacity(entries: u64) -> u32 {
    entries.min(Book::<()>::MOST) as u32
}

/// How many entries the books of the process's own pages (by their place in the pool) and of
/// its parked pages (each one of those) have for a pool of `pool_len` bytes: a run is at least
/// one page.
fn own_capacity(pool_len: u64) -> u32 {
    capacity(pool_len / PAGE)
}

/// How many entries the book of the runs has for a pool of `pool_len` bytes.
fn runs_capacity(pool_len: u64) -> u32 {
    capacity((pool_len / PAGE).saturating_mul(ENTRIES_PER_TABLE))
}

impl Room {
    /// The room from `at`, for a pool of `pool_len` bytes. Both are whole pages.
    pub fn new(at: u64, pool_len: u64) -> Self {
        assert!(at % PAGE == 0 && pool_len % PAGE == 0);
        Self { at, pool_len }
    }

    fn parts(pool_len: u64) -> Parts {
        let files = SCRATCH + pool_len;
        let owned = files + up(u64::from(FILE_NUMBERS) * 4);
        let parked = owned + up(Book::<(u64, Place)>::bytes_for(own_capacity(pool_len)));
        let runs = parked + up(Book::<(u64, u64)>::bytes_for(own_capacity(pool_len)));
        let end = runs + up(Book::<Run>::bytes_for(runs_capacity(pool_len)));
        Parts {
            files,
            owned,
            parked,
            runs,
            end,
        }
    }

    /// How many bytes the room of a pool of `pool_len` bytes takes. They are addresses only: the
    /// room holds memory for the pages on the shelf, and for what is written in its books.
    pub fn len_for(pool_len: u64) -> u64 {
        Self::parts(pool_len).end
    }

    /// Where the room begins.
    pub fn at(&self) -> u64 {
        self.at
    }

    /// How many bytes it takes.
    pub fn len(&self) -> u64 {
        Self::len_for(self.pool_len)
    }

    /// Whether it takes no bytes. It never does.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Where the place on the shelf is of the process's own page that the kernel has at byte
    /// `at` of the pool.
    pub fn shelf(&self, at: u64) -> u64 {
        assert!(at < self.pool_len, "the page is not one of the pool's");
        self.at + SCRATCH + at
    }

    fn scratch(&self) -> u64 {
        self.at
    }
}

/// Where a page of the process's own is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// At `guest`, as the kernel mapped it, or with no access there (`parked`) after the kernel
    /// took it away and kept it.
    Guest { guest: u64, parked: bool },
    /// On its place on the shelf.
    Shelf,
    /// In the pool, at its own place there, and shown on its place on the shelf.
    Pool,
}

/// A value that goes on page by page with the run it is of.
trait Along: Copy {
    fn along(self, bytes: u64) -> Self;
}

impl Along for u64 {
    fn along(self, bytes: u64) -> Self {
        self + bytes
    }
}

impl Along for Place {
    fn along(self, bytes: u64) -> Self {
        match self {
            Place::Guest { guest, parked } => Place::Guest {
                guest: guest + bytes,
                parked,
            },
            other => other,
        }
    }
}

/// Runs of pages by where they start: how many, and the value of the first.
///
/// What is in the pages a change names is had one part at a time, each from where the last
/// ended (`*_from`), so that the caller can change the runs between two parts and nothing is
/// collected for it.
struct Ranges<V: Copy>(Book<(u64, V)>);

impl<V: Along> Ranges<V> {
    /// The run that holds the page at `at`, or else the first after it that begins before `end`.
    fn first_in(&self, at: u64, end: u64) -> Option<(u64, u64, V)> {
        if at >= end {
            return None;
        }
        if let Some((start, (count, value))) = self.0.floor(at) {
            if start + count * PAGE > at {
                return Some((start, count, value));
            }
        }
        let (start, (count, value)) = self.0.ceiling(at)?;
        (start < end).then_some((start, count, value))
    }

    /// The first part of a run in `pages` pages from `at`, at or after `from`, cut at the ends:
    /// where it begins, how many pages, and the value there.
    fn within_from(&self, at: u64, pages: u64, from: u64) -> Option<(u64, u64, V)> {
        let end = at + pages * PAGE;
        let from = from.max(at);
        let (start, count, value) = self.first_in(from, end)?;
        let (lo, hi) = (start.max(from), (start + count * PAGE).min(end));
        Some((lo, (hi - lo) / PAGE, value.along(lo - start)))
    }

    /// The first part of the pages in `pages` pages from `at`, at or after `from`: of a run, with
    /// its value, or of none, with `None`.
    fn part_from(&self, at: u64, pages: u64, from: u64) -> Option<(u64, u64, Option<V>)> {
        let end = at + pages * PAGE;
        let from = from.max(at);
        if from >= end {
            return None;
        }
        Some(match self.within_from(at, pages, from) {
            Some((lo, count, value)) if lo == from => (lo, count, Some(value)),
            Some((lo, _, _)) => (from, (lo - from) / PAGE, None),
            None => (from, (end - from) / PAGE, None),
        })
    }

    /// Takes away the first part of a run in `pages` pages from `at`, at or after `from`, and
    /// returns it as [`Ranges::within_from`] does. What the run has outside it stays.
    fn cut_from(&mut self, at: u64, pages: u64, from: u64) -> Result<Option<(u64, u64, V)>> {
        let Some((lo, count, value)) = self.within_from(at, pages, from) else {
            return Ok(None);
        };
        let Some((start, (run_count, run_value))) = self.0.floor(lo) else {
            return Ok(None);
        };
        self.0.remove(start);
        let (hi, run_end) = (lo + count * PAGE, start + run_count * PAGE);
        if start < lo {
            self.0.insert(start, ((lo - start) / PAGE, run_value))?;
        }
        if run_end > hi {
            let rest = ((run_end - hi) / PAGE, run_value.along(hi - start));
            self.0.insert(hi, rest)?;
        }
        Ok(Some((lo, count, value)))
    }

    /// Takes away what is in `pages` pages from `at`.
    fn cut(&mut self, at: u64, pages: u64) -> Result<()> {
        let mut next = at;
        while let Some((lo, count, _)) = self.cut_from(at, pages, next)? {
            next = lo + count * PAGE;
        }
        Ok(())
    }

    /// Has `pages` pages from `at` be `value` and on, whatever they were.
    fn put(&mut self, at: u64, pages: u64, value: V) -> Result<()> {
        self.cut(at, pages)?;
        self.0.insert(at, (pages, value))
    }

    /// Every run, by where it starts.
    fn all(&self) -> impl Iterator<Item = (u64, u64, V)> + '_ {
        let mut next = Some(0);
        std::iter::from_fn(move || {
            let (start, (count, value)) = self.0.ceiling(next?)?;
            next = start.checked_add(1);
            Some((start, count, value))
        })
    }
}

/// What is mapped at a guest process's addresses, and from where.
pub struct AddressSpace {
    pool: Arc<PoolFile>,
    room: Room,
    shelf: Own,
    // By guest address, the ranges that are mapped as the kernel said.
    runs: Runs<Book<Run>>,
    // By their place in the pool, the process's own pages, wherever they are.
    owned: Ranges<Place>,
    // By guest address, the process's own pages that are kept there with no access, each with its
    // place in the pool.
    parked: Ranges<u64>,
    // The files a change names by a number the kernel's process gave ([`AddressSpace::give_file`]):
    // for each number, this process's own descriptor of the file and one, or 0 for none.
    files: *mut u32,
    // The numbers below this one are all a file was ever given as.
    files_given: u32,
}

// SAFETY: the room's memory is the value's own, reached only through `&self` and `&mut self`.
unsafe impl Send for AddressSpace {}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        for number in 0..self.files_given {
            self.take_file(number);
        }
    }
}

impl AddressSpace {
    /// An empty address space over the pool's file `pool`, which keeps what it needs of its own
    /// in `room`.
    ///
    /// # Safety
    ///
    /// The room's bytes are among the host's own addresses of the process, and the value's from
    /// now on: whatever was mapped there goes. Every address of the process outside the host's
    /// own is the guest's, where nothing of this process's own is: the kernel's changes replace
    /// whatever is there.
    pub unsafe fn new(pool: Arc<PoolFile>, room: Room) -> Result<Self> {
        if room.pool_len != pool.len() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the room is for a pool of another length",
            ));
        }
        let parts = Room::parts(room.pool_len);
        // SAFETY: the caller's contract. The scratch area takes no memory until it is filled,
        // and the table and the books none until they are written.
        unsafe {
            map_fixed(
                room.scratch(),
                SCRATCH,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )?;
            map_fixed(
                room.at + parts.files,
                parts.end - parts.files,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )?;
        }
        let part = |part: u64| (room.at + part) as *mut u8;
        let (owns, runs) = (own_capacity(room.pool_len), runs_capacity(room.pool_len));
        Ok(Self {
            // SAFETY: the caller's contract; the shelf is the room after the scratch area.
            shelf: unsafe { Own::shelf(room.scratch() + SCRATCH, pool.len())? },
            pool,
            room,
            // SAFETY: each book's part of the room is its own, writable and page aligned.
            runs: Runs::over(unsafe { Book::new(part(parts.runs), runs) }),
            // SAFETY: as above.
            owned: Ranges(unsafe { Book::new(part(parts.owned), owns) }),
            // SAFETY: as above.
            parked: Ranges(unsafe { Book::new(part(parts.parked), owns) }),
            files: part(parts.files).cast(),
            files_given: 0,
        })
    }

    /// The place in the table of files of the number `number`.
    fn file_place(&self, number: u32) -> Option<*mut u32> {
        // SAFETY: inside the table, which is the value's.
        (number < FILE_NUMBERS).then(|| unsafe { self.files.add(number as usize) })
    }

    /// Has a change that names the file `number` ([`Change::MapFile`]) map it from `file`, this
    /// process's own descriptor of it, from now on. The kernel's process gives the number, below
    /// [`FILE_NUMBERS`]: it has no way to name a descriptor of this process's.
    pub fn give_file(&mut self, number: u32, file: OwnedFd) -> Result<()> {
        let Some(place) = self.file_place(number) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        self.take_file(number);
        // SAFETY: the place is the table's; a descriptor is below `i32::MAX`.
        unsafe { place.write(file.into_raw_fd() as u32 + 1) };
        self.files_given = self.files_given.max(number + 1);
        Ok(())
    }

    /// Lets go of what [`AddressSpace::give_file`] gave as `number`. The pages already mapped
    /// from it stay: the host keeps the file open for them.
    pub fn take_file(&mut self, number: u32) {
        let Some(place) = self.file_place(number) else {
            return;
        };
        // SAFETY: the place is the table's, and what is there is a descriptor of the value's.
        unsafe {
            let given = place.read();
            if given != 0 {
                libc::close((given - 1) as libc::c_int);
                place.write(0);
            }
        }
    }

    /// This process's descriptor of the file `number`.
    fn file(&self, number: u32) -> Result<u32> {
        // SAFETY: the place is the table's.
        match self.file_place(number).map(|place| unsafe { place.read() }) {
            Some(given) if given != 0 => Ok(given - 1),
            _ => Err(Error::from_raw_os_error(libc::EBADF)),
        }
    }

    /// The room the address space keeps what it needs of its own in.
    pub fn room(&self) -> Room {
        self.room
    }

    /// Where in this process the 4 bytes at `guest` are, when a page the process may write is
    /// mapped there and they are aligned: at `guest` itself.
    pub fn word(&self, guest: u64, write: bool) -> Option<*mut u32> {
        if guest % 4 != 0 {
            return None;
        }
        let (_, run) = self.runs.holding(guest)?;
        (!write || run.access.write).then_some(guest as *mut u32)
    }

    /// Where the page at `guest` is in what it comes from (the pool, or a file), and the access,
    /// if a page is there.
    pub fn lookup(&self, guest: u64) -> Option<(u64, Access)> {
        self.runs.lookup(guest)
    }

    /// How many pages are mapped as the kernel said.
    pub fn pages(&self) -> u64 {
        self.runs.pages()
    }

    /// The views of files this process has, for a count of the host's memory
    /// ([`crate::views`]). On Linux a file's pages are mapped at their guest addresses from the
    /// file itself, and the host counts the pages processes share itself: none are said here.
    pub fn views(&self) -> Vec<crate::views::View> {
        Vec::new()
    }

    /// Applies the kernel's changes, in order, to this process's memory map.
    ///
    /// A mapping over pages that are mapped replaces them. Pages the mapping finds already
    /// there, with the same access, stay as they are. When this returns, every thread of the
    /// process sees the changes: the host's page tables are the process's.
    ///
    /// Nothing here takes memory from the program's allocator, so a signal handler applies
    /// changes whatever the process was doing when it stopped.
    ///
    /// A change that is not in whole pages or names pages outside the pool is an error: the
    /// kernel's process sends none, so the queue it came from is broken and the process cannot
    /// go on.
    pub fn apply(&mut self, changes: impl IntoIterator<Item = impl Borrow<Change>>) -> Result<()> {
        for change in changes {
            let change = *change.borrow();
            if !change.valid(self.pool.len()) {
                return Err(ErrorKind::InvalidData.into());
            }
            match change {
                Change::Map {
                    guest,
                    pages,
                    at,
                    access,
                } => self.put(guest, run(pages, Source::Pool, at, access))?,
                Change::MapFile {
                    guest,
                    pages,
                    file,
                    at,
                    access,
                } => self.put(guest, run(pages, Source::File(file), at, access))?,
                Change::MapOwn {
                    guest,
                    pages,
                    at,
                    access,
                    ..
                } => self.put(guest, run(pages, Source::Own, at, access))?,
                Change::Unmap { guest, pages } => self.take(guest, pages)?,
                // The shelf has a place for each page of the pool, at the page's own byte: the
                // kernel's process of this host says `own` is `at`.
                Change::Bring { pages, at, .. } => self.bring(pages, at)?,
                Change::Home {
                    guest, pages, at, ..
                } => self.home(guest, pages, at)?,
                Change::Drop { pages, at, .. } => self.drop_own(at, pages)?,
                // Every page of the pool is reached through the pool's file: there are no pieces.
                Change::Give { .. } | Change::Take { .. } => {}
            }
        }
        Ok(())
    }

    /// Lets go of everything: nothing of the guest is mapped any more, and the process's own
    /// pages are gone. The room stays the address space's, and the books give back the memory
    /// they were written in.
    pub fn clear(&mut self) -> Result<()> {
        for (start, run) in self.runs.all() {
            // SAFETY: the guest's addresses, which the kernel lets go of.
            unsafe { unmap(start, run.pages * PAGE)? };
        }
        for (guest, pages, _) in self.parked.all() {
            // SAFETY: as above.
            unsafe { unmap(guest, pages * PAGE)? };
        }
        let touched = [
            self.runs.map().touched(),
            self.owned.0.touched(),
            self.parked.0.touched(),
        ];
        self.runs.clear();
        self.owned.0.clear();
        self.parked.0.clear();
        for (at, len) in touched.into_iter().filter(|&(_, len)| len != 0) {
            // SAFETY: the books' own memory, which nothing reads after they were cleared.
            if unsafe { libc::madvise(at.cast(), len as usize, libc::MADV_DONTNEED) } != 0 {
                return Err(Error::last_os_error());
            }
        }
        self.shelf.clear(0, self.pool.len())
    }

    /// Maps what of `wanted` is not at `guest` yet.
    fn put(&mut self, guest: u64, wanted: Run) -> Result<()> {
        let mut next = guest;
        while let Some((start, run)) = self.runs.differing_from(guest, wanted, next) {
            next = start + run.pages * PAGE;
            let len = run.pages * PAGE;
            let prot = protection(run.access);
            // The same pages with another access: only the access changes.
            let same = {
                let mut gone = self.runs.attached(start, run.pages);
                match (gone.next(), gone.next()) {
                    (Some((at, was)), None) => {
                        at == start
                            && (was.from, was.at, was.pages) == (run.from, run.at, run.pages)
                    }
                    _ => false,
                }
            };
            let mut gone = start;
            while let Some((from, was)) = self.runs.forget_from(start, run.pages, gone)? {
                gone = from + was.pages * PAGE;
                self.clear_own(start, run, from, was)?;
            }
            self.clear_parked(start, run)?;
            match run.from {
                Source::Pool | Source::File(_) if same => {
                    // SAFETY: the guest's addresses, as the kernel said.
                    unsafe { protect(start, len, prot)? }
                }
                Source::Pool => {
                    // SAFETY: as above.
                    unsafe {
                        map_fixed(
                            start,
                            len,
                            prot,
                            libc::MAP_SHARED,
                            self.pool.descriptor(),
                            run.at,
                        )?
                    }
                }
                Source::File(file) => {
                    let file = self.file(file)?;
                    // SAFETY: as above.
                    unsafe { map_at(file, run.at, start, len, run.access)? }
                }
                Source::Own => self.place_own(start, run)?,
            }
            self.runs.insert(start, run)?;
        }
        Ok(())
    }

    /// Moves the process's own pages that were mapped at `from` (`was`), where `run` goes at
    /// `start`, and that are not the ones that go there, onto their places on the shelf.
    fn clear_own(&mut self, start: u64, run: Run, from: u64, was: Run) -> Result<()> {
        if was.from != Source::Own {
            return Ok(());
        }
        let mut next = was.at;
        while let Some((at, pages, place)) = self.owned.within_from(was.at, was.pages, next) {
            next = at + pages * PAGE;
            let guest = from + (at - was.at);
            let mapped = Place::Guest {
                guest,
                parked: false,
            };
            if place != mapped || stays(start, run, guest, at) {
                continue;
            }
            // SAFETY: the pages are this process's own private memory at the guest's
            // addresses; what goes there next takes the place of the empty mapping left.
            unsafe { self.shelf.put(guest, at, pages * PAGE)? };
            self.owned.put(at, pages, Place::Shelf)?;
        }
        Ok(())
    }

    /// Moves the process's own pages that are parked where `run` goes at `start`, and that are
    /// not the ones that go there, onto their places on the shelf.
    fn clear_parked(&mut self, start: u64, run: Run) -> Result<()> {
        let mut next = start;
        while let Some((guest, pages, at)) = self.parked.within_from(start, run.pages, next) {
            next = guest + pages * PAGE;
            if stays(start, run, guest, at) {
                continue;
            }
            // SAFETY: as above.
            unsafe { self.shelf.put(guest, at, pages * PAGE)? };
            self.parked.cut(guest, pages)?;
            self.owned.put(at, pages, Place::Shelf)?;
        }
        Ok(())
    }

    /// Has the process's own pages of `run` be at `start`, where nothing else of its own is.
    fn place_own(&mut self, start: u64, run: Run) -> Result<()> {
        let prot = protection(run.access);
        let mut next = run.at;
        while let Some((at, pages, place)) = self.owned.part_from(run.at, run.pages, next) {
            next = at + pages * PAGE;
            let (to, len) = (start + (at - run.at), pages * PAGE);
            match place {
                // SAFETY (every arm): the guest's addresses, as the kernel said, and the
                // process's own private memory, which nothing but its guest code uses.
                None => unsafe {
                    map_fixed(
                        to,
                        len,
                        prot,
                        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                        -1,
                        0,
                    )?
                },
                Some(Place::Guest { guest, parked }) if guest == to => {
                    unsafe { protect(to, len, prot)? };
                    if parked {
                        self.parked.cut(to, pages)?;
                    }
                }
                Some(Place::Guest {
                    guest,
                    parked: true,
                }) => {
                    // The guest had nothing at the parked page's address: it stays so.
                    unsafe {
                        move_pages(guest, len, to, false)?;
                        protect(to, len, prot)?;
                    }
                    self.parked.cut(guest, pages)?;
                }
                Some(Place::Guest { guest, .. }) => {
                    // The page is mapped at `guest` and is to be at `to` as well.
                    self.hold_in_pool(at, pages, guest)?;
                    unsafe {
                        map_fixed(to, len, prot, libc::MAP_SHARED, self.pool.descriptor(), at)?
                    };
                    continue;
                }
                Some(Place::Shelf) => unsafe {
                    self.shelf.move_to(at, len, to)?;
                    protect(to, len, prot)?;
                },
                Some(Place::Pool) => {
                    unsafe {
                        map_fixed(to, len, prot, libc::MAP_SHARED, self.pool.descriptor(), at)?
                    };
                    continue;
                }
            }
            let place = Place::Guest {
                guest: to,
                parked: false,
            };
            self.owned.put(at, pages, place)?;
        }
        Ok(())
    }

    /// Moves the process's own pages from `at`, which are mapped at `guest`, into the pool at
    /// their place there, mapped from the pool at `guest` as they were and on the shelf.
    fn hold_in_pool(&mut self, at: u64, pages: u64, guest: u64) -> Result<()> {
        let len = pages * PAGE;
        let access = (self.runs.holding(guest)).map_or(Access::READ_WRITE, |(_, run)| run.access);
        // SAFETY: the guest's addresses, where the process's own pages are: read-only while they
        // are copied, so no thread writes what is copied; the pool's page then replaces each.
        unsafe {
            protect(guest, len, libc::PROT_READ)?;
            self.pool.write_from(at, guest as *const u8, len)?;
            map_fixed(
                guest,
                len,
                protection(access),
                libc::MAP_SHARED,
                self.pool.descriptor(),
                at,
            )?;
        }
        self.shelf.show_pool(&self.pool, at, len)?;
        self.owned.put(at, pages, Place::Pool)
    }

    /// Takes away what is mapped in `pages` pages from `guest`. The process's own pages stay
    /// there, parked.
    fn take(&mut self, guest: u64, pages: u64) -> Result<()> {
        // What the process mapped there at the kernel's word and keeps no account of (a device's
        // memory, `Spaces::map_file`) goes with the range: every part that no run holds and that
        // holds no parked page of the process's own.
        let end = guest + pages * PAGE;
        let mut next = guest;
        loop {
            let found = self.runs.attached_from(guest, pages, next);
            let gap_end = found.map_or(end, |(start, _)| start);
            if next < gap_end {
                self.unmap_unparked(next, gap_end)?;
            }
            let Some((start, run)) = found else {
                break;
            };
            next = start + run.pages * PAGE;
        }
        let mut next = guest;
        while let Some((start, run)) = self.runs.forget_from(guest, pages, next)? {
            next = start + run.pages * PAGE;
            if run.from != Source::Own {
                // SAFETY: the guest's addresses, as the kernel said.
                unsafe { unmap(start, run.pages * PAGE)? };
                continue;
            }
            let mut part = run.at;
            while let Some((at, count, place)) = self.owned.part_from(run.at, run.pages, part) {
                part = at + count * PAGE;
                let here = start + (at - run.at);
                let mapped = Some(Place::Guest {
                    guest: here,
                    parked: false,
                });
                if place == mapped {
                    // SAFETY: as above. The page stays, and the guest's code faults on it as on
                    // nothing.
                    unsafe { protect(here, count * PAGE, libc::PROT_NONE)? };
                    let parked = Place::Guest {
                        guest: here,
                        parked: true,
                    };
                    self.owned.put(at, count, parked)?;
                    self.parked.put(here, count, at)?;
                } else {
                    // A page of the pool (one the process holds there, or one brought) has its
                    // bytes in the pool.
                    // SAFETY: as above.
                    unsafe { unmap(here, count * PAGE)? };
                }
            }
        }
        Ok(())
    }

    /// Unmaps the parts of the guest's addresses from `from` to `to` that hold no parked page.
    fn unmap_unparked(&self, from: u64, to: u64) -> Result<()> {
        let pages = (to - from) / PAGE;
        let mut next = from;
        while let Some((start, count, parked)) = self.parked.part_from(from, pages, next) {
            next = start + count * PAGE;
            if parked.is_none() {
                // SAFETY: the guest's addresses, as the kernel said.
                unsafe { unmap(start, count * PAGE)? };
            }
        }
        Ok(())
    }

    /// The process's own pages from `at` are free: they go, with what is in them.
    fn drop_own(&mut self, at: u64, pages: u64) -> Result<()> {
        let mut next = at;
        while let Some((part, count, place)) = self.owned.cut_from(at, pages, next)? {
            next = part + count * PAGE;
            let len = count * PAGE;
            match place {
                Place::Guest { guest, parked } => {
                    if !parked {
                        self.runs.forget_all(guest, count)?;
                    }
                    self.parked.cut(guest, count)?;
                    // SAFETY: the guest's addresses, where nothing is any more for the guest.
                    unsafe { unmap(guest, len)? };
                }
                // The pool's page is the kernel's again, which gives it back with its free memory.
                Place::Shelf | Place::Pool => self.shelf.clear(part, len)?,
            }
        }
        Ok(())
    }

    /// Moves the process's own pages from `at` into the pool, with what is in them. Those that
    /// are mapped stay so, from the pool.
    fn bring(&mut self, pages: u64, at: u64) -> Result<()> {
        let mut next = at;
        while let Some((part, count, place)) = self.owned.part_from(at, pages, next) {
            next = part + count * PAGE;
            let len = count * PAGE;
            match place {
                // A page the process was told of and never had is zeros, with no memory behind.
                None => self.pool.zero(part, len)?,
                Some(Place::Guest { guest, parked }) => {
                    // SAFETY: the guest's addresses, where the process's own pages are:
                    // read-only while they are copied, so no thread writes what is copied.
                    unsafe {
                        protect(guest, len, libc::PROT_READ)?;
                        self.pool.write_from(part, guest as *const u8, len)?;
                    }
                    if parked {
                        // SAFETY: as above; the guest had nothing there.
                        unsafe { unmap(guest, len)? };
                        self.parked.cut(guest, count)?;
                        continue;
                    }
                    let mut mapped = guest;
                    while let Some((start, run)) = self.runs.forget_from(guest, count, mapped)? {
                        mapped = start + run.pages * PAGE;
                        let prot = protection(run.access);
                        let pool = self.pool.descriptor();
                        // SAFETY: as above; the pool's pages replace them in one step.
                        unsafe {
                            map_fixed(
                                start,
                                run.pages * PAGE,
                                prot,
                                libc::MAP_SHARED,
                                pool,
                                run.at,
                            )?
                        };
                        let from = Source::Pool;
                        self.runs.insert(start, Run { from, ..run })?;
                    }
                }
                Some(Place::Shelf) => {
                    let place = self.shelf.address(part);
                    // SAFETY: the page is on its place, which may be read.
                    unsafe { self.pool.write_from(part, place, len)? };
                    self.shelf.clear(part, len)?;
                }
                // Its bytes are in the pool already.
                Some(Place::Pool) => self.shelf.clear(part, len)?,
            }
        }
        self.owned.cut(at, pages)
    }

    /// Moves the pool's pages from `at` into the process's own memory, with what is in them.
    /// Those that are mapped from the pool at `guest` are the process's own there after; the
    /// others go onto their places on the shelf.
    fn home(&mut self, guest: u64, pages: u64, at: u64) -> Result<()> {
        // Pages the process has of its own there already have the pool's bytes after.
        self.drop_own(at, pages)?;
        // Whether the run from `start` maps the pool's pages that go home, each where it goes.
        let mapped =
            |start: u64, run: &Run| run.from == Source::Pool && run.at == at + (start - guest);
        let attached = self.runs.attached(guest, pages);
        for (start, run) in attached.filter(|(start, run)| mapped(*start, run)) {
            // SAFETY: the guest's addresses, as the kernel said: read-only while the bytes are
            // copied, so no thread writes what is copied.
            unsafe { protect(start, run.pages * PAGE, libc::PROT_READ)? };
        }
        // Where each page goes: its guest address and access, or its place on the shelf.
        let runs = &self.runs;
        let target = |page: u64| {
            let to = guest + (page - at);
            (runs.holding(to))
                .filter(|(start, run)| run.from == Source::Pool && run.at + (to - start) == page)
                .map(|(_, run)| (to, run.access))
        };
        let scratch = self.room.scratch();
        let mut chunk = at;
        while chunk < at + pages * PAGE {
            let len = SCRATCH.min(at + pages * PAGE - chunk);
            // SAFETY: the scratch area is the address space's; fresh private memory replaces it.
            unsafe {
                map_fixed(
                    scratch,
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )?;
                self.pool.read_to(chunk, scratch as *mut u8, len)?;
            }
            let mut page = chunk;
            while page < chunk + len {
                // Pages that go side by side to the same kind of place, with the same access.
                let first = target(page);
                let mut end = page + PAGE;
                while end < chunk + len {
                    let next = target(end);
                    let together = match (first, next) {
                        (Some((from, access)), Some((to, more))) => {
                            to == from + (end - page) && access == more
                        }
                        (None, None) => true,
                        _ => false,
                    };
                    if !together {
                        break;
                    }
                    end += PAGE;
                }
                let (from, count) = (scratch + (page - chunk), (end - page) / PAGE);
                match first {
                    Some((to, access)) => {
                        // SAFETY: the scratch area holds the bytes; they take the place of the
                        // pool's page at the guest address in one step, and the scratch area
                        // keeps an empty mapping.
                        unsafe {
                            protect(from, end - page, protection(access))?;
                            move_pages(from, end - page, to, true)?;
                        }
                        let place = Place::Guest {
                            guest: to,
                            parked: false,
                        };
                        self.owned.put(page, count, place)?;
                    }
                    None => {
                        // SAFETY: as above, onto the places on the shelf.
                        unsafe { self.shelf.put(from, page, end - page)? };
                        self.owned.put(page, count, Place::Shelf)?;
                    }
                }
                page = end;
            }
            chunk += len;
        }
        let mut next = guest;
        while let Some((start, run)) = self.runs.attached_from(guest, pages, next) {
            next = start + run.pages * PAGE;
            if mapped(start, &run) {
                self.runs.forget_all(start, run.pages)?;
                let from = Source::Own;
                self.runs.insert(start, Run { from, ..run })?;
            }
        }
        Ok(())
    }
}

/// Whether the page of the pool at `at` is the one that `run`, which goes at `start`, has at
/// `guest`.
fn stays(start: u64, run: Run, guest: u64, at: u64) -> bool {
    run.from == Source::Own && run.at + (guest - start) == at
}

fn run(pages: u64, from: Source, at: u64, access: Access) -> Run {
    Run {
        pages,
        from,
        at,
        access,
    }
}
