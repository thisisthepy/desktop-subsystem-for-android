//! An address space on a host with compartments (Windows, macOS): the process attaches the pages
//! to its compartment, from memory of its own. Nothing here names a host's calls: the pool, the
//! views of files and the process's own pages do.
//!
//! Other threads of the process may run their code meanwhile. They are told to forget what was
//! taken away once for all the changes that come together, and before anything that relies on
//! it.
//!
//! Pages of a host file are attached from views of the file that the address space makes when
//! it needs them and lets go of with their last attached page.
//!
//! The process's own pages have their place in addresses as many as the pool has bytes, where
//! each change says ([`Change::MapOwn`]): on Windows the page the kernel has at byte `at` of the
//! pool is at byte `at` of them, on macOS the pages lie side by side from the first. They stay
//! while they are not attached.
//!
//! On Windows, the pages of the pool that the process does reach are in pieces of the pool it
//! was given ([`Change::Give`]), each memory of its own to the compartment, until it lets go of
//! them ([`Change::Take`]). On macOS the process maps the whole pool, and attaches it a piece
//! at a time all the same.

use super::{Attach, Change, Memory, Run, Runs, Source};
use crate::file::View;
use crate::own::Own;
use crate::{Pool, PAGE, VIEW};
use std::borrow::Borrow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Which view of a file: the file, where the view begins in it, and whether it may be written.
type ViewKey = (u32, u64, bool);

/// The parts of a file's pages that are each in one view: the view, where the part begins in
/// the file, and its bytes.
fn parts(file: u32, run: Run) -> impl Iterator<Item = (ViewKey, u64, u64)> {
    let end = run.at + run.pages * PAGE;
    let mut at = run.at;
    std::iter::from_fn(move || {
        let view = at - at % VIEW;
        let part = (view + VIEW).min(end) - at;
        let here = (at < end).then_some(((file, view, run.access.write), at, part));
        at += part;
        here
    })
}

/// The memory of the view that `key` names.
fn shown(view: &View, key: ViewKey) -> Memory {
    Memory {
        base: view.base(),
        len: view.span(),
        write: key.2,
    }
}

/// What is attached to one compartment, and from where.
pub struct AddressSpace {
    pool: Arc<Pool>,
    // The process's own pages. Where the kernel's process reaches them, they are here from the
    // start and stay when the process goes on with another program: the kernel may have put a
    // page there that this process was told nothing of yet. `None` only where nobody else
    // reaches them, until the process has its first: no place holds anything then.
    own: Option<Own>,
    // By guest address, the ranges that are attached now.
    runs: Runs,
    // The views of files that pages are attached from, each with how many.
    views: BTreeMap<ViewKey, (View, u64)>,
    // Pages of the process's own went and no thread was told yet to forget where they were.
    dropped: bool,
    // How many pages of each piece of the pool are attached. A piece none of whose pages are
    // is no part of the compartment, and the process has no view of it.
    in_pieces: BTreeMap<u64, u64>,
}

/// The places for a process's own pages, made before its address space (macOS).
#[cfg(target_os = "macos")]
pub struct OwnPages(Own);

#[cfg(target_os = "macos")]
impl OwnPages {
    /// Places for the own pages of a process of a pool of `len` bytes. None holds a page yet.
    pub fn new(len: u64) -> std::io::Result<Self> {
        Own::beside(len).map(Self)
    }

    /// The memory entry the places are, which the kernel's process maps to read and write them.
    /// The process keeps its send right.
    pub fn entry(&self) -> u32 {
        self.0.entry()
    }
}

impl AddressSpace {
    /// An empty address space over `pool`.
    pub fn new(pool: Arc<Pool>) -> Self {
        Self::over(pool, None)
    }

    /// An empty address space over `pool`, whose own pages are at `own_at` when the kernel's
    /// process reserved addresses for them there ([`crate::Peer::reserve`]), as many as the pool
    /// has bytes. It reads and writes them there for the kernel, also before this address space
    /// was told of any.
    #[cfg(windows)]
    pub fn with_own(pool: Arc<Pool>, own_at: Option<u64>) -> Self {
        let own = own_at.map(|at| Own::given(at, pool.len()));
        Self::over(pool, own)
    }

    fn over(pool: Arc<Pool>, own: Option<Own>) -> Self {
        Self {
            pool,
            own,
            runs: Runs::default(),
            views: BTreeMap::new(),
            dropped: false,
            in_pieces: BTreeMap::new(),
        }
    }

    /// Counts the pages of the pool in `run` as attached, or as attached no more.
    fn count(&mut self, run: Run, attached: bool) {
        if run.from != Source::Pool {
            return;
        }
        let end = run.at + run.pages * PAGE;
        let mut at = run.at;
        while at < end {
            let piece = at - at % VIEW;
            let pages = ((piece + VIEW).min(end) - at) / PAGE;
            let count = self.in_pieces.entry(piece).or_default();
            if attached {
                *count += pages;
            } else {
                *count = count.saturating_sub(pages);
                if *count == 0 {
                    self.in_pieces.remove(&piece);
                }
            }
            at = piece + VIEW;
        }
    }

    /// Lets go of the pieces of the pool that `runs` were in, where no page of them is attached
    /// any more: the compartment releases them, and the process keeps them without a view.
    fn idle<T: Attach>(&mut self, to: &T, runs: &[(u64, Run)]) -> Result<(), T::Error> {
        let mut idle = BTreeSet::new();
        for (_, run) in runs.iter().filter(|(_, run)| run.from == Source::Pool) {
            let mut at = run.at - run.at % VIEW;
            while at < run.at + run.pages * PAGE {
                if !self.in_pieces.contains_key(&at) {
                    idle.insert(at);
                }
                at += VIEW;
            }
        }
        for piece in idle {
            to.release(Memory {
                base: self.pool.address(piece),
                len: VIEW.min(self.pool.len() - piece),
                write: true,
            })?;
            #[cfg(windows)]
            self.pool.hide(piece)?;
        }
        Ok(())
    }

    /// Attaches `run`, whose views are there.
    fn attach<T: Attach>(&self, to: &T, start: u64, run: Run) -> Result<(), T::Error> {
        let len = run.pages * PAGE;
        match run.from {
            // SAFETY: the pages are inside the pool, which this address space keeps alive,
            // and the pool's view does not move.
            Source::Pool => {
                // Each piece of the pool is memory of its own, which the process was given.
                // A piece whose view went with its last attached page has one again.
                #[cfg(windows)]
                self.pool.show(run.at, len)?;
                let mut done = 0;
                while done < len {
                    let at = run.at + done;
                    let piece = at - at % VIEW;
                    let here = (piece + VIEW - at).min(len - done);
                    let memory = Memory {
                        base: self.pool.address(piece),
                        len: VIEW.min(self.pool.len() - piece),
                        write: true,
                    };
                    // SAFETY: the piece is mapped here until the process lets go of it, which
                    // detaches its pages first.
                    unsafe { to.attach(start + done, memory, at - piece, here, run.access) }?;
                    done += here;
                }
                Ok(())
            }
            Source::Own => {
                let Some(own) = &self.own else {
                    return Err(std::io::Error::other("the process has no pages of its own").into());
                };
                // SAFETY: the pages were made when the run was, and stay until the kernel drops
                // them or has them brought, which detaches them first.
                unsafe { to.attach(start, own.memory(), run.at, len, run.access) }
            }
            Source::File(file) => {
                for (key, at, len) in parts(file, run) {
                    let view = shown(&self.views[&key].0, key);
                    // SAFETY: the bytes are inside the view, which was checked when its pages
                    // were counted, and which is kept until its last page is detached.
                    unsafe {
                        to.attach(start + (at - run.at), view, at - key.1, len, run.access)?;
                    }
                }
                Ok(())
            }
        }
    }

    /// Where the page at `guest` is in what it comes from (the pool, or a file), and the access,
    /// if a page is there.
    /// Where in this process the 4 bytes at `guest` are, when a page the process may write is
    /// attached there and they are aligned: in the pool, in its own memory, or in a view of a
    /// file.
    pub fn word(&self, guest: u64, write: bool) -> Option<*mut u32> {
        if guest % 4 != 0 {
            return None;
        }
        let (start, run) = self.runs.holding(guest)?;
        if write && !run.access.write {
            return None;
        }
        let at = run.at + (guest - start);
        let address = match run.from {
            Source::Pool => {
                #[cfg(windows)]
                self.pool.show(at - at % PAGE, PAGE).ok()?;
                self.pool.address(at)
            }
            Source::Own => self.own.as_ref()?.address(at),
            Source::File(file) => {
                let (view, _) = self.views.get(&(file, at - at % VIEW, run.access.write))?;
                view.base().wrapping_add((at % VIEW) as usize)
            }
        };
        Some(address.cast())
    }

    pub fn lookup(&self, guest: u64) -> Option<(u64, crate::Access)> {
        self.runs.lookup(guest)
    }

    /// How many pages are attached.
    pub fn pages(&self) -> u64 {
        self.runs.pages()
    }

    /// The views of files this process has now, each with where it begins in its file, for a
    /// count of the host's memory ([`crate::views`]). The pool's pieces are the pool's to say
    /// ([`Pool::views`]).
    pub fn views(&self) -> Vec<crate::views::View> {
        (self.views.iter())
            .map(|(&(_, at, _), (view, _))| crate::views::View {
                address: view.base() as u64,
                length: view.len().div_ceil(PAGE) * PAGE,
                key: crate::views::Key::File(at),
            })
            .collect()
    }

    /// Applies the kernel's changes, in order, to the compartment `to`.
    ///
    /// A mapping over pages that are attached replaces them. Pages the mapping finds already
    /// there, with the same access, stay as they are. When this returns, no thread of the
    /// process reaches what the changes took away.
    ///
    /// # Panics
    ///
    /// When a change is not in whole pages or names pages outside the pool. The kernel's
    /// process sends neither, so the queue it came from is broken and the process cannot go
    /// on.
    pub fn apply<T: Attach>(
        &mut self,
        to: &T,
        changes: impl IntoIterator<Item = impl Borrow<Change>>,
    ) -> Result<(), T::Error> {
        for change in changes {
            let change = *change.borrow();
            change.check(self.pool.len());
            match change {
                Change::Map {
                    guest,
                    pages,
                    at,
                    access,
                } => {
                    let from = Source::Pool;
                    self.put(
                        to,
                        guest,
                        Run {
                            pages,
                            from,
                            at,
                            access,
                        },
                    )?;
                }
                Change::MapFile {
                    guest,
                    pages,
                    file,
                    at,
                    access,
                } => {
                    let from = Source::File(file);
                    self.put(
                        to,
                        guest,
                        Run {
                            pages,
                            from,
                            at,
                            access,
                        },
                    )?;
                }
                Change::MapOwn {
                    guest,
                    pages,
                    own,
                    access,
                    ..
                } => {
                    let from = Source::Own;
                    self.put(
                        to,
                        guest,
                        Run {
                            pages,
                            from,
                            at: own,
                            access,
                        },
                    )?;
                }
                Change::Bring {
                    guest,
                    pages,
                    at,
                    own,
                } => self.bring(to, guest, pages, at, own)?,
                Change::Home {
                    guest,
                    pages,
                    at,
                    own,
                } => self.home(to, guest, pages, at, own)?,
                Change::Drop { pages, own: at, .. } => {
                    // The page may be one the kernel put there and never mapped: a copy for this
                    // process that turned out not to be needed. With no places made yet, nobody
                    // put one there.
                    if let Some(own) = &self.own {
                        own.drop_pages(at, pages * PAGE)?;
                        self.dropped = true;
                    }
                }
                // A process that maps the whole pool is given no piece of it (macOS).
                #[cfg_attr(not(windows), allow(unused_variables))]
                Change::Give { at, handle } => {
                    // SAFETY: the kernel's process made the handle for this process alone.
                    #[cfg(windows)]
                    unsafe { self.pool.give(at, handle as usize) }?;
                }
                Change::Take { at } => {
                    let memory = Memory {
                        base: self.pool.address(at),
                        len: VIEW.min(self.pool.len() - at),
                        write: true,
                    };
                    to.release(memory)?;
                    self.in_pieces.remove(&at);
                    #[cfg(windows)]
                    self.pool.take(at)?;
                }
                Change::Unmap { guest, pages } => self.take(to, guest, pages)?,
            }
        }
        self.settle(to)
    }

    /// Has every thread of the process forget what was taken away.
    fn settle<T: Attach>(&mut self, to: &T) -> Result<(), T::Error> {
        self.dropped = false;
        to.settle()
    }

    /// Moves the process's own pages at `place` of its own memory into the pool at `at`. Those
    /// that are attached are at `guest`.
    fn bring<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        pages: u64,
        at: u64,
        place: u64,
    ) -> Result<(), T::Error> {
        let Some(own) = &self.own else {
            return Err(std::io::Error::other("the process has no pages of its own").into());
        };
        let len = pages * PAGE;
        // A page the process was told of and never had attached is zeros.
        own.have(place, len)?;
        #[cfg(windows)]
        self.pool.show(at, len)?;
        let attached: Vec<(u64, Run)> = self
            .attached(guest, pages)
            .into_iter()
            .filter(|(start, run)| run.from == Source::Own && run.at == place + (start - guest))
            .collect();
        // Detached first, so that no thread of the process writes to what is copied.
        for &(start, run) in &attached {
            self.take(to, start, run.pages)?;
        }
        self.settle(to)?;
        if let Some(own) = &self.own {
            // SAFETY: both are `len` bytes of whole pages that are there, one in the pool and
            // one not, and nothing is attached to write to them meanwhile.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    own.address(place),
                    self.pool.address(at),
                    len as usize,
                );
            }
            own.drop_pages(place, len)?;
            self.dropped = true;
            // The copy made this process hold the pool's pages. It holds those it attaches.
            self.pool.let_go(at, len);
        }
        for (start, run) in attached {
            let from = Source::Pool;
            let at = at + (start - guest);
            self.put(to, start, Run { from, at, ..run })?;
        }
        Ok(())
    }

    /// Moves the pool's pages at `at` into the process's own memory at `place`. Those that are
    /// attached from the pool at `guest` are attached from its own memory after.
    ///
    /// The pages a process alone uses may come home before it had any of its own, so the
    /// addresses for them are made here as for a first page of its own.
    fn home<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        pages: u64,
        at: u64,
        place: u64,
    ) -> Result<(), T::Error> {
        let len = pages * PAGE;
        self.own_pages()?.have(place, len)?;
        let attached: Vec<(u64, Run)> = self
            .attached(guest, pages)
            .into_iter()
            .filter(|(start, run)| run.from == Source::Pool && run.at == at + (start - guest))
            .collect();
        // Detached first, so that no thread of the process writes to what is copied.
        for &(start, run) in &attached {
            self.take(to, start, run.pages)?;
        }
        self.settle(to)?;
        #[cfg(windows)]
        self.pool.show(at, len)?;
        if let Some(own) = &self.own {
            // SAFETY: both are `len` bytes of whole pages that are there, one in the pool and
            // one not, and nothing is attached to write to them meanwhile.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.pool.address(at),
                    own.address(place),
                    len as usize,
                );
            }
        }
        // A piece none of whose pages is attached any more was shown for the copy alone.
        #[cfg(windows)]
        {
            let mut piece = at - at % VIEW;
            while piece < at + len {
                if !self.in_pieces.contains_key(&piece) {
                    self.pool.hide(piece)?;
                }
                piece += VIEW;
            }
        }
        for (start, run) in attached {
            let from = Source::Own;
            let at = place + (start - guest);
            self.put(to, start, Run { from, at, ..run })?;
        }
        Ok(())
    }

    /// The addresses for the process's own pages, made the first time it has one.
    fn own_pages(&mut self) -> std::io::Result<&Own> {
        Ok(match &mut self.own {
            Some(own) => own,
            none => none.insert(Own::beside(self.pool.len())?),
        })
    }

    /// An empty address space over pool, whose own pages are own (macOS): the process made
    /// them before it had the pool, to hand the kernel's process their entry for it.
    #[cfg(target_os = "macos")]
    pub fn with_own_pages(pool: Arc<Pool>, own: OwnPages) -> Self {
        Self::over(pool, Some(own.0))
    }

    /// Attaches what of `wanted` is not at `guest` yet.
    fn put<T: Attach>(&mut self, to: &T, guest: u64, wanted: Run) -> Result<(), T::Error> {
        for (start, run) in self.differing(guest, wanted) {
            match run.from {
                Source::Pool => {}
                Source::Own => {
                    // A page may be there again at a place where one went. A thread that still
                    // knew the way to that one would reach this one by it.
                    if self.dropped {
                        self.settle(to)?;
                    }
                    self.own_pages()?.have(run.at, run.pages * PAGE)?;
                }
                Source::File(file) => {
                    for (key, at, len) in parts(file, run) {
                        self.view(key, at - key.1, len)?;
                    }
                }
            }
            self.attach(to, start, run)?;
            let mut gone = self.forget(start, run.pages);
            self.runs.add(start, run);
            self.count(run, true);
            // A page of the pool that is there with another access is not gone.
            let moved = |from: u64, was: &Run| was.at != run.at + (from - start);
            gone.retain(|(from, was)| {
                (was.from, run.from) != (Source::Pool, Source::Pool) || moved(*from, was)
            });
            self.leave(to, gone)?;
        }
        Ok(())
    }

    /// Detaches what is attached in `pages` pages from `guest`.
    fn take<T: Attach>(&mut self, to: &T, guest: u64, pages: u64) -> Result<(), T::Error> {
        let gone = self.forget(guest, pages);
        for (start, run) in &gone {
            to.detach(*start, run.pages * PAGE)?;
        }
        self.leave(to, gone)
    }

    /// Lets go of what the runs `gone`, which are not attached any more, were of.
    fn leave<T: Attach>(&mut self, to: &T, gone: Vec<(u64, Run)>) -> Result<(), T::Error> {
        self.idle(to, &gone)?;
        let mut unused = Vec::new();
        for (_, run) in gone {
            let file = match run.from {
                Source::File(file) => file,
                Source::Pool => {
                    self.pool.let_go(run.at, run.pages * PAGE);
                    continue;
                }
                // The page is there until the kernel drops it.
                Source::Own => continue,
            };
            for (key, _, len) in parts(file, run) {
                if let Entry::Occupied(mut view) = self.views.entry(key) {
                    view.get_mut().1 -= len / PAGE;
                    if view.get().1 == 0 {
                        unused.push((key, view.remove().0));
                    }
                }
            }
        }
        for (key, view) in unused {
            to.release(shown(&view, key))?;
        }
        Ok(())
    }

    /// Counts the `len` bytes at `at` of a view as attached, and makes the view if it is the
    /// first to need it.
    fn view(&mut self, key: ViewKey, at: u64, len: u64) -> std::io::Result<()> {
        let inside = |view: &View| {
            if at + len <= view.len() {
                return Ok(());
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the pages are past the end of the file",
            ))
        };
        // A view is kept only with a page attached from it: it keeps the host from shortening
        // the file.
        let pages = match self.views.entry(key) {
            Entry::Occupied(view) => {
                inside(&view.get().0)?;
                &mut view.into_mut().1
            }
            Entry::Vacant(place) => {
                let view = View::of(key.0, key.1, key.2)?;
                inside(&view)?;
                &mut place.insert((view, 0)).1
            }
        };
        *pages += len / PAGE;
        Ok(())
    }

    /// Detaches everything from the compartment `to`. The process's own pages are gone with it,
    /// also those it was never told of. Their places stay the same ones: the kernel's process
    /// goes on reading and writing the pages of the next program there.
    pub fn clear<T: Attach>(&mut self, to: &T) -> Result<(), T::Error> {
        let attached = self.runs.take_all();
        for (&start, run) in &attached {
            to.detach(start, run.pages * PAGE)?;
        }
        self.settle(to)?;
        for run in attached.values().filter(|run| run.from == Source::Pool) {
            self.pool.let_go(run.at, run.pages * PAGE);
        }
        self.in_pieces.clear();
        let attached: Vec<(u64, Run)> = attached.into_iter().collect();
        self.idle(to, &attached)?;
        for (key, (view, _)) in std::mem::take(&mut self.views) {
            to.release(shown(&view, key))?;
        }
        if let Some(own) = &self.own {
            to.release(own.memory())?;
            own.empty()?;
        }
        Ok(())
    }

    /// What is attached in `pages` pages from `guest`, cut at the ends.
    fn attached(&self, guest: u64, pages: u64) -> Vec<(u64, Run)> {
        self.runs.attached(guest, pages).collect()
    }

    /// The parts of `wanted` at `guest` that are not attached just so already.
    fn differing(&self, guest: u64, wanted: Run) -> Vec<(u64, Run)> {
        self.runs.differing(guest, wanted).collect()
    }

    /// Forgets what is attached in `pages` pages from `guest`, and returns the pieces that
    /// were, each with where it starts.
    fn forget(&mut self, guest: u64, pages: u64) -> Vec<(u64, Run)> {
        let pieces = self.runs.forget(guest, pages);
        for &(_, piece) in &pieces {
            self.count(piece, false);
        }
        pieces
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::{mach, Access};
    use std::io::Result;

    /// A compartment that no code runs in.
    struct Still;

    impl Attach for Still {
        type Error = std::io::Error;

        unsafe fn attach(&self, _: u64, _: Memory, _: u64, _: u64, _: Access) -> Result<()> {
            Ok(())
        }

        fn detach(&self, _: u64, _: u64) -> Result<()> {
            Ok(())
        }

        fn settle(&self) -> Result<()> {
            Ok(())
        }

        fn release(&self, _: Memory) -> Result<()> {
            Ok(())
        }
    }

    /// The kernel's process maps the entry of a process's own pages once. The next program's
    /// pages are in it too, and nothing of the first program's is.
    #[test]
    fn fr44_the_kernel_reaches_the_own_pages_of_the_next_program_too() {
        let pool = Arc::new(Pool::create(64 * PAGE).unwrap());
        let own = OwnPages::new(pool.len()).unwrap();
        let access = mach::VM_PROT_READ | mach::VM_PROT_WRITE;
        let kernel = mach::map_anywhere(own.entry(), 0, pool.len(), access).unwrap();
        // SAFETY: inside the mapping made above, which stays for the test.
        let seen = |at: u64| unsafe { kernel.add(at as usize).read_volatile() };
        let mut space = AddressSpace::with_own_pages(pool, own);
        let map = Change::MapOwn {
            guest: 0x40_0000,
            pages: 5,
            at: 9 * PAGE,
            own: 0,
            access: Access::READ_WRITE,
        };
        let place = |space: &AddressSpace, at: u64| space.own.as_ref().unwrap().address(at);
        space.apply(&Still, [map]).unwrap();
        for page in 0..5 {
            // SAFETY: the page is there, and only the test uses it.
            unsafe { place(&space, page * PAGE).write_volatile(7) };
            assert_eq!(seen(page * PAGE), 7);
        }

        space.clear(&Still).unwrap();
        for page in 0..5 {
            assert_eq!(seen(page * PAGE), 0, "a page of the program before");
        }
        space.apply(&Still, [map]).unwrap();
        // SAFETY: as above.
        unsafe { place(&space, 4 * PAGE).write_volatile(9) };
        assert_eq!(seen(4 * PAGE), 9, "the kernel reads another memory");
    }
}
