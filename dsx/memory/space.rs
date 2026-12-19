//! One guest process's address space, as its compartment holds it.
//!
//! The guest's kernel keeps the process's page tables, as on real hardware. They never reach a
//! processor: each entry the kernel writes becomes a [`Change`], and the guest process applies
//! the changes to its compartment before its code runs again.
//!
//! An [`AddressSpace`] remembers what is attached, and leaves alone what a change finds as it
//! should be: the kernel tells of whole ranges when one page in them changed, as it does of a
//! process that forked. Other threads of the process may run their code meanwhile. They are
//! told to forget what was taken away once for all the changes that come together, and before
//! anything that relies on it.
//!
//! Pages of a host file are attached from views of the file that the address space makes when
//! it needs them and lets go of with their last attached page.
//!
//! A page that only this process uses may be its own memory instead of the pool's. The kernel
//! says so when it maps the page, has it brought into the pool before anybody else reaches it,
//! and says when it is free. Such a page stays while it is not attached: the kernel also
//! detaches a page to learn whether it is used.
//!
//! The pages of the pool that the process does reach are in pieces of the pool it was given
//! ([`Change::Give`]), each memory of its own to the compartment, until it lets go of them
//! ([`Change::Take`]).

pub use crate::attach::{Attach, Memory};
use crate::file::View;
use crate::own::Own;
use crate::{Access, Pool, PAGE, VIEW};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// One change the kernel makes to a process's address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// `pages` pages of the pool from `at` appear at `guest`, replacing what was there. The
    /// same change with another `access` is how a page becomes read-only or writable again.
    Map {
        guest: u64,
        pages: u64,
        at: u64,
        access: Access,
    },
    /// `pages` pages of a host file from byte `at` appear at `guest`, replacing what was there.
    /// `file` is this process's handle of the file's memory ([`crate::FileMemory`]).
    MapFile {
        guest: u64,
        pages: u64,
        file: u32,
        at: u64,
        access: Access,
    },
    /// `pages` pages appear at `guest`, replacing what was there, and are this process's own
    /// memory. `at` is where the kernel has them in the pool, whose memory they do not use. The
    /// first time, and after a [`Change::Bring`] or a [`Change::Drop`], they are zeros.
    MapOwn {
        guest: u64,
        pages: u64,
        at: u64,
        access: Access,
    },
    /// Nothing is at `guest` for `pages` pages any more.
    Unmap { guest: u64, pages: u64 },
    /// The process's own pages that the kernel has at `at` move into the pool, with what is in
    /// them. Those that are attached are at `guest`, and stay so, from the pool. The pool's
    /// pages are committed. This comes before anybody but the process uses them, and before
    /// the process ends or runs another program, which its own pages do not outlive.
    Bring { guest: u64, pages: u64, at: u64 },
    /// The process's own pages that the kernel has at `at` are free, and what is in them is
    /// lost. They are not attached any more.
    Drop { pages: u64, at: u64 },
    /// The opposite of [`Change::Bring`]: the pool's pages at `at`, which this process alone
    /// uses, move into its own memory at `at`, with what is in them. Those that are attached are
    /// at `guest`, and stay so, from its own memory. The kernel does not touch the pages meanwhile.
    Home { guest: u64, pages: u64, at: u64 },
    /// The process is given the piece of the pool that holds `at` ([`Pool::piece`]): `handle`
    /// is its own handle of it, which it is to close. It comes before any change that has the
    /// process reach a page of that piece.
    Give { at: u64, handle: u64 },
    /// The process lets go of the piece of the pool that holds `at`. Nothing of it is attached
    /// any more.
    Take { at: u64 },
}

/// What an attached page is a page of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Pool,
    Own,
    File(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    pages: u64,
    from: Source,
    at: u64,
    access: Access,
}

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
        len: view.len(),
        write: key.2,
    }
}

/// What is attached to one compartment, and from where.
pub struct AddressSpace {
    pool: Arc<Pool>,
    // The process's own pages, once it has one.
    own: Option<Own>,
    // Where the kernel's process reserved the addresses for them, if it did.
    own_at: Option<u64>,
    // By guest address, the ranges that are attached now.
    runs: BTreeMap<u64, Run>,
    // The views of files that pages are attached from, each with how many.
    views: BTreeMap<ViewKey, (View, u64)>,
    // Pages of the process's own went and no thread was told yet to forget where they were.
    dropped: bool,
    // How many pages of each piece of the pool are attached. A piece none of whose pages are
    // is no part of the compartment, and the process has no view of it.
    in_pieces: BTreeMap<u64, u64>,
}

impl AddressSpace {
    /// An empty address space over `pool`.
    pub fn new(pool: Arc<Pool>) -> Self {
        Self::with_own(pool, None)
    }

    /// An empty address space over `pool`, whose own pages are at `own_at` when the kernel's
    /// process reserved addresses for them there ([`crate::Peer::reserve`]), as many as the pool
    /// has bytes. It reads and writes them there for the kernel.
    pub fn with_own(pool: Arc<Pool>, own_at: Option<u64>) -> Self {
        Self {
            pool,
            own: None,
            own_at,
            runs: BTreeMap::new(),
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
    pub fn word(&self, guest: u64) -> Option<*mut u32> {
        if guest % 4 != 0 {
            return None;
        }
        let page = guest - guest % PAGE;
        let (&start, run) = self.runs.range(..=page).next_back()?;
        if page >= start + run.pages * PAGE || !run.access.write {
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
                let (view, _) = self.views.get(&(file, at - at % VIEW, true))?;
                view.base().wrapping_add((at % VIEW) as usize)
            }
        };
        Some(address.cast())
    }

    pub fn lookup(&self, guest: u64) -> Option<(u64, Access)> {
        let page = guest - guest % PAGE;
        let (&start, run) = self.runs.range(..=page).next_back()?;
        (page < start + run.pages * PAGE).then(|| (run.at + (page - start), run.access))
    }

    /// How many pages are attached.
    pub fn pages(&self) -> u64 {
        self.runs.values().map(|run| run.pages).sum()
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
    pub fn apply<T: Attach>(&mut self, to: &T, changes: &[Change]) -> Result<(), T::Error> {
        for &change in changes {
            match change {
                Change::Map {
                    guest,
                    pages,
                    at,
                    access,
                } => {
                    assert!(guest % PAGE == 0 && at % PAGE == 0 && pages > 0);
                    let end = pages.checked_mul(PAGE).and_then(|len| at.checked_add(len));
                    assert!(end.is_some_and(|end| end <= self.pool.len()));
                    assert!(guest.checked_add(pages * PAGE).is_some());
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
                    assert!(guest % PAGE == 0 && at % PAGE == 0 && pages > 0);
                    let len = pages.checked_mul(PAGE);
                    assert!(len.is_some_and(|len| {
                        at.checked_add(len).is_some() && guest.checked_add(len).is_some()
                    }));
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
                    at,
                    access,
                } => {
                    assert!(guest % PAGE == 0 && pages > 0);
                    assert!(self.in_pool(at, pages));
                    assert!(guest.checked_add(pages * PAGE).is_some());
                    let from = Source::Own;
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
                Change::Bring { guest, pages, at } => {
                    assert!(guest % PAGE == 0 && self.in_pool(at, pages));
                    assert!(guest.checked_add(pages * PAGE).is_some());
                    self.bring(to, guest, pages, at)?;
                }
                Change::Home { guest, pages, at } => {
                    assert!(guest % PAGE == 0 && self.in_pool(at, pages));
                    assert!(guest.checked_add(pages * PAGE).is_some());
                    self.home(to, guest, pages, at)?;
                }
                Change::Drop { pages, at } => {
                    assert!(self.in_pool(at, pages));
                    if let Some(own) = &self.own {
                        own.drop_pages(at, pages * PAGE)?;
                        self.dropped = true;
                    }
                }
                Change::Give { at, handle } => {
                    assert!(at % VIEW == 0 && at < self.pool.len());
                    // SAFETY: the kernel's process made the handle for this process alone.
                    #[cfg(windows)]
                    unsafe { self.pool.give(at, handle as usize) }?;
                    // A host whose processes map the pool whole has every piece.
                    #[cfg(not(windows))]
                    let _ = handle;
                }
                Change::Take { at } => {
                    assert!(at % VIEW == 0 && at < self.pool.len());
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
                Change::Unmap { guest, pages } => {
                    assert!(guest % PAGE == 0 && pages > 0);
                    assert!(pages
                        .checked_mul(PAGE)
                        .and_then(|len| guest.checked_add(len))
                        .is_some());
                    self.take(to, guest, pages)?;
                }
            }
        }
        self.settle(to)
    }

    /// Has every thread of the process forget what was taken away.
    fn settle<T: Attach>(&mut self, to: &T) -> Result<(), T::Error> {
        self.dropped = false;
        to.settle()
    }

    fn in_pool(&self, at: u64, pages: u64) -> bool {
        let end = pages.checked_mul(PAGE).and_then(|len| at.checked_add(len));
        at % PAGE == 0 && pages > 0 && end.is_some_and(|end| end <= self.pool.len())
    }

    /// Moves the process's own pages at `at` into the pool. Those that are attached are at
    /// `guest`.
    fn bring<T: Attach>(
        &mut self,
        to: &T,
        guest: u64,
        pages: u64,
        at: u64,
    ) -> Result<(), T::Error> {
        let Some(own) = &self.own else {
            return Err(std::io::Error::other("the process has no pages of its own").into());
        };
        let len = pages * PAGE;
        // A page the process was told of and never had attached is zeros.
        own.have(at, len)?;
        #[cfg(windows)]
        self.pool.show(at, len)?;
        let attached: Vec<(u64, Run)> = self
            .attached(guest, pages)
            .into_iter()
            .filter(|(start, run)| run.from == Source::Own && run.at == at + (start - guest))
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
                std::ptr::copy_nonoverlapping(own.address(at), self.pool.address(at), len as usize);
            }
            own.drop_pages(at, len)?;
            self.dropped = true;
            // The copy made this process hold the pool's pages. It holds those it attaches.
            self.pool.let_go(at, len);
        }
        for (start, run) in attached {
            let from = Source::Pool;
            self.put(to, start, Run { from, ..run })?;
        }
        Ok(())
    }

    /// Moves the pool's pages at `at` into the process's own memory. Those that are attached
    /// from the pool at `guest` are attached from its own memory after.
    ///
    /// The pages a process alone uses may come home before it had any of its own, so the
    /// addresses for them are made here as for a first page of its own.
    fn home<T: Attach>(&mut self, to: &T, guest: u64, pages: u64, at: u64) -> Result<(), T::Error> {
        let len = pages * PAGE;
        self.own_pages()?.have(at, len)?;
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
                std::ptr::copy_nonoverlapping(self.pool.address(at), own.address(at), len as usize);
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
            self.put(to, start, Run { from, ..run })?;
        }
        Ok(())
    }

    /// What is attached in `pages` pages from `guest`, cut at the ends.
    fn attached(&self, guest: u64, pages: u64) -> Vec<(u64, Run)> {
        let end = guest + pages * PAGE;
        let first = self.runs.range(..=guest).next_back();
        let first = first.map_or(guest, |(&start, _)| start);
        self.runs
            .range(first..end)
            .filter_map(|(&start, run)| {
                let (from, to) = (start.max(guest), (start + run.pages * PAGE).min(end));
                let part = |to: u64| Run {
                    pages: (to - from) / PAGE,
                    at: run.at + (from - start),
                    ..*run
                };
                (from < to).then(|| (from, part(to)))
            })
            .collect()
    }

    /// The addresses for the process's own pages, made the first time it has one.
    fn own_pages(&mut self) -> std::io::Result<&Own> {
        Ok(match &mut self.own {
            Some(own) => own,
            none => none.insert(match self.own_at {
                Some(at) => Own::given(at, self.pool.len()),
                None => Own::beside(self.pool.len())?,
            }),
        })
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
            self.runs.insert(start, run);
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

    /// Detaches everything from the compartment `to`. The process's own pages are gone with it.
    pub fn clear<T: Attach>(&mut self, to: &T) -> Result<(), T::Error> {
        let attached = std::mem::take(&mut self.runs);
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
        if let Some(own) = self.own.take() {
            to.release(own.memory())?;
        }
        Ok(())
    }

    /// The parts of `wanted` at `guest` that are not attached just so already.
    fn differing(&self, guest: u64, wanted: Run) -> Vec<(u64, Run)> {
        let end = guest + wanted.pages * PAGE;
        let first = self
            .runs
            .range(..=guest)
            .next_back()
            .map_or(guest, |(&start, _)| start);
        let part = |from: u64, to: u64| {
            let run = Run {
                pages: (to - from) / PAGE,
                at: wanted.at + (from - guest),
                ..wanted
            };
            (from, run)
        };
        let mut parts = Vec::new();
        let mut from = guest;
        for (&start, run) in self.runs.range(first..end) {
            let (same_from, same_to) = (start.max(guest), (start + run.pages * PAGE).min(end));
            let same = same_from < same_to
                && (run.from, run.access) == (wanted.from, wanted.access)
                && run.at + (same_from - start) == wanted.at + (same_from - guest);
            if same {
                if from < same_from {
                    parts.push(part(from, same_from));
                }
                from = same_to;
            }
        }
        if from < end {
            parts.push(part(from, end));
        }
        parts
    }

    /// Forgets what is attached in `pages` pages from `guest`, and returns the pieces that
    /// were, each with where it starts.
    fn forget(&mut self, guest: u64, pages: u64) -> Vec<(u64, Run)> {
        let end = guest + pages * PAGE;
        let first = self
            .runs
            .range(..guest)
            .next_back()
            .filter(|(&start, run)| start + run.pages * PAGE > guest)
            .map_or(guest, |(&start, _)| start);
        let touched: Vec<(u64, Run)> = self
            .runs
            .range(first..end)
            .map(|(&start, &run)| (start, run))
            .collect();
        let mut pieces = Vec::with_capacity(touched.len());
        for (start, run) in touched {
            self.runs.remove(&start);
            let run_end = start + run.pages * PAGE;
            if start < guest {
                let left = Run {
                    pages: (guest - start) / PAGE,
                    ..run
                };
                self.runs.insert(start, left);
            }
            if run_end > end {
                let right = Run {
                    pages: (run_end - end) / PAGE,
                    at: run.at + (end - start),
                    ..run
                };
                self.runs.insert(end, right);
            }
            let (from, to) = (start.max(guest), run_end.min(end));
            let piece = Run {
                pages: (to - from) / PAGE,
                at: run.at + (from - start),
                ..run
            };
            self.count(piece, false);
            pieces.push((from, piece));
        }
        pieces
    }
}
