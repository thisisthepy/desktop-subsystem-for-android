//! The queue of changes the kernel has made to one process's address space and the process
//! has not applied yet.
//!
//! It lives in pages of the pool that the kernel sets aside for the process, so it needs no
//! memory or handle of its own. One side writes (the kernel's process) and one side reads
//! (the guest process, before its code runs again).
//!
//! The kernel's process reaches the queue through its view of the pool ([`Changes::new`]). A
//! guest process that has no view of the whole pool (Linux) maps only the queue's pages, from the
//! pool's file, among the host's own pages ([`Changes::map`]).

use crate::{Access, Change, Pool, PAGE};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

// Two counters, then the records. Each counts changes since the queue was made.
const HEADER: u64 = 2;
const RECORD: u64 = 4;
const WORD: u64 = 8;

const READ: u64 = 1;
const WRITE: u64 = 1 << 1;
const EXECUTE: u64 = 1 << 2;
const MAP: u64 = 1 << 8;
// The pages are a file's, whose handle is in the upper half of the flags.
const FILE: u64 = 1 << 9;
// The pages are the process's own.
const OWN: u64 = 1 << 10;
const BRING: u64 = 1 << 11;
const DROP: u64 = 1 << 12;
// A piece of the pool, given with the handle in the first field, or taken back.
const GIVE: u64 = 1 << 13;
const TAKE: u64 = 1 << 14;
/// The pages go into the process's own memory ([`Change::Home`]).
const HOME: u64 = 1 << 15;

/// Where in the process's own memory pages are, in the upper half of the flags, in pages.
fn slot(own: u64) -> u64 {
    (own / PAGE) << 32
}

fn bits(access: Access) -> u64 {
    (if access.read { READ } else { 0 })
        | (if access.write { WRITE } else { 0 })
        | (if access.execute { EXECUTE } else { 0 })
}

/// What keeps the queue's memory there.
enum Keep {
    /// A view of the whole pool, from byte `at`.
    #[cfg_attr(not(windows), allow(dead_code))]
    Pool(Arc<Pool>, u64),
    /// Memory the caller keeps there.
    Given,
    /// The queue's pages, mapped from the pool's file at their address in this process.
    #[cfg(target_os = "linux")]
    Mapped,
}

/// One end of a process's queue of changes.
pub struct Changes {
    base: *mut u8,
    pages: u64,
    capacity: u64,
    keep: Keep,
}

// SAFETY: the queue's memory is shared with another process and only reached through atomics;
// it stays where it is for as long as the value lives.
unsafe impl Send for Changes {}
// SAFETY: as above.
unsafe impl Sync for Changes {}

impl Drop for Changes {
    fn drop(&mut self) {
        match &self.keep {
            #[cfg(windows)]
            Keep::Pool(pool, at) => pool.unpin(*at, self.pages * PAGE),
            #[cfg(not(windows))]
            Keep::Pool(..) => {}
            Keep::Given => {}
            // The addresses stay the host's own: nothing else lands where the queue was.
            #[cfg(target_os = "linux")]
            Keep::Mapped => {
                // SAFETY: the pages are this value's own mapping, which nothing reads any more.
                let _ = unsafe {
                    crate::own::map_fixed(
                        self.base as u64,
                        self.pages * PAGE,
                        libc::PROT_NONE,
                        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                        -1,
                        0,
                    )
                };
            }
        }
    }
}

impl Changes {
    /// The queue in `pages` committed pages of `pool` from `at`. They are zeroed when the
    /// kernel first hands them out, which is an empty queue.
    pub fn new(pool: Arc<Pool>, at: u64, pages: u64) -> Self {
        assert!(at % PAGE == 0 && pages > 0 && at + pages * PAGE <= pool.len());
        // The queue is read where it is whatever the process has attached.
        #[cfg(windows)]
        pool.pin(at, pages * PAGE)
            .expect("the queue's piece of the pool is mapped");
        Self {
            base: pool.address(at),
            pages,
            capacity: Self::capacity_of(pages),
            keep: Keep::Pool(pool, at),
        }
    }

    /// The queue in the `pages` pages at `base` of this process, which are the queue's pages of
    /// the pool, shared with the kernel's process.
    ///
    /// # Safety
    ///
    /// `base` is page aligned, and the `pages` pages from it stay mapped and are the queue's for
    /// as long as the value lives.
    pub unsafe fn over(base: *mut u8, pages: u64) -> Self {
        assert!(base as u64 % PAGE == 0 && pages > 0);
        Self {
            base,
            pages,
            capacity: Self::capacity_of(pages),
            keep: Keep::Given,
        }
    }

    /// The queue in `pages` pages of the pool from `at`, mapped from the pool's file `pool` at
    /// `place` in this process and nowhere else: the guest process of a host whose processes
    /// have no view of the whole pool. `place` is among the host's own pages of the process, and
    /// keeps a reservation that takes no memory when the value goes.
    ///
    /// # Safety
    ///
    /// The `pages` pages from `place` are the caller's to replace, and stay the value's until it
    /// goes.
    #[cfg(target_os = "linux")]
    pub unsafe fn map(
        pool: &crate::PoolFile,
        at: u64,
        pages: u64,
        place: u64,
    ) -> std::io::Result<Self> {
        let fits = (pages.checked_mul(PAGE))
            .and_then(|len| at.checked_add(len))
            .is_some_and(|end| end <= pool.len());
        if at % PAGE != 0 || place % PAGE != 0 || pages == 0 || !fits {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: the caller's contract.
        unsafe {
            crate::own::map_fixed(
                place,
                pages * PAGE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                pool.descriptor(),
                at,
            )?
        };
        Ok(Self {
            base: place as *mut u8,
            pages,
            capacity: Self::capacity_of(pages),
            keep: Keep::Mapped,
        })
    }

    fn capacity_of(pages: u64) -> u64 {
        (pages * PAGE / WORD - HEADER) / RECORD
    }

    /// How many changes the queue holds when nothing is read.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    fn word(&self, index: u64) -> &AtomicU64 {
        debug_assert!(index * WORD < self.pages * PAGE);
        // SAFETY: the word is inside the queue's pages, which stay mapped while the value lives;
        // they are page aligned, so every word is aligned, and an atomic is valid for any bytes.
        unsafe { &*self.base.add((index * WORD) as usize).cast::<AtomicU64>() }
    }

    fn record(&self, number: u64, field: u64) -> &AtomicU64 {
        self.word(HEADER + (number % self.capacity) * RECORD + field)
    }

    /// Adds a change. `false` when the queue is full: the process has to apply what is
    /// queued first.
    pub fn push(&self, change: Change) -> bool {
        let (written, read) = (
            self.word(0).load(Ordering::Relaxed),
            self.word(1).load(Ordering::Acquire),
        );
        if written.wrapping_sub(read) >= self.capacity {
            return false;
        }
        let (guest, pages, at, flags) = match change {
            Change::Map {
                guest,
                pages,
                at,
                access,
            } => (guest, pages, at, MAP | bits(access)),
            Change::MapFile {
                guest,
                pages,
                file,
                at,
                access,
            } => (
                guest,
                pages,
                at,
                MAP | FILE | bits(access) | (file as u64) << 32,
            ),
            Change::MapOwn {
                guest,
                pages,
                at,
                own,
                access,
            } => (guest, pages, at, MAP | OWN | bits(access) | slot(own)),
            Change::Unmap { guest, pages } => (guest, pages, 0, 0),
            Change::Bring {
                guest,
                pages,
                at,
                own,
            } => (guest, pages, at, BRING | slot(own)),
            Change::Drop { pages, at, own } => (0, pages, at, DROP | slot(own)),
            Change::Give { at, handle } => (handle, 0, at, GIVE),
            Change::Take { at } => (0, 0, at, TAKE),
            Change::Home {
                guest,
                pages,
                at,
                own,
            } => (guest, pages, at, HOME | slot(own)),
        };
        for (field, value) in [guest, pages, at, flags].into_iter().enumerate() {
            self.record(written, field as u64)
                .store(value, Ordering::Relaxed);
        }
        self.word(0)
            .store(written.wrapping_add(1), Ordering::Release);
        true
    }

    /// How many more changes the queue takes now.
    pub fn room(&self) -> u64 {
        let (written, read) = (
            self.word(0).load(Ordering::Relaxed),
            self.word(1).load(Ordering::Acquire),
        );
        self.capacity.saturating_sub(written.wrapping_sub(read))
    }

    /// How many changes were queued since the queue was made.
    pub fn written(&self) -> u64 {
        self.word(0).load(Ordering::Acquire)
    }

    /// How many changes the process has applied since the queue was made: those it took with
    /// [`Changes::apply`] and is done with. The first [`Changes::written`] ones, when it is that
    /// many or more, as counters that wrap compare.
    pub fn applied(&self) -> u64 {
        self.word(1).load(Ordering::Acquire)
    }

    /// Has `apply` apply every queued change, oldest first, then says they are applied. One
    /// caller at a time. Until `apply` returns, the kernel's side still counts them as queued:
    /// it reads or writes a page of the process's own only once the change that gave back the
    /// memory the page was in before is applied.
    ///
    /// The changes are read from the queue's records one at a time as `apply` goes through them,
    /// into no memory of their own: a guest process applies them from a signal handler, which
    /// may not ask the program's allocator for any.
    pub fn apply<R>(&self, apply: impl FnOnce(Taken<'_>) -> R) -> R {
        let taken = self.taken();
        let read = taken.end;
        let applied = apply(taken);
        self.word(1).store(read, Ordering::Release);
        applied
    }

    /// Takes every queued change, oldest first.
    ///
    /// The values come from memory another process writes. A record that is no change the
    /// writer could have queued (not whole pages, or pages outside the pool) ends the
    /// process's run through [`crate::AddressSpace::apply`], which refuses it.
    pub fn take(&self) -> Vec<Change> {
        self.apply(|taken| taken.collect())
    }

    /// The queued changes, oldest first: no more than a full queue, whatever the counters say.
    fn taken(&self) -> Taken<'_> {
        let (written, read) = (
            self.word(0).load(Ordering::Acquire),
            self.word(1).load(Ordering::Relaxed),
        );
        let count = written.wrapping_sub(read).min(self.capacity);
        Taken {
            queue: self,
            next: read,
            end: read.wrapping_add(count),
        }
    }

    /// The change in the record of `number`.
    fn change(&self, number: u64) -> Change {
        let field = |field| self.record(number, field).load(Ordering::Relaxed);
        let (guest, pages, at, flags) = (field(0), field(1), field(2), field(3));
        let own = (flags >> 32) * PAGE;
        let access = Access {
            read: flags & READ != 0,
            write: flags & WRITE != 0,
            execute: flags & EXECUTE != 0,
        };
        if flags & MAP != 0 && flags & FILE != 0 {
            Change::MapFile {
                guest,
                pages,
                file: (flags >> 32) as u32,
                at,
                access,
            }
        } else if flags & MAP != 0 && flags & OWN != 0 {
            Change::MapOwn {
                guest,
                pages,
                at,
                own,
                access,
            }
        } else if flags & MAP != 0 {
            Change::Map {
                guest,
                pages,
                at,
                access,
            }
        } else if flags & BRING != 0 {
            Change::Bring {
                guest,
                pages,
                at,
                own,
            }
        } else if flags & HOME != 0 {
            Change::Home {
                guest,
                pages,
                at,
                own,
            }
        } else if flags & DROP != 0 {
            Change::Drop { pages, at, own }
        } else if flags & GIVE != 0 {
            Change::Give { at, handle: guest }
        } else if flags & TAKE != 0 {
            Change::Take { at }
        } else {
            Change::Unmap { guest, pages }
        }
    }
}

/// The changes [`Changes::apply`] has applied, read from the queue's records as they are gone
/// through, oldest first.
pub struct Taken<'a> {
    queue: &'a Changes,
    next: u64,
    end: u64,
}

impl Iterator for Taken<'_> {
    type Item = Change;

    fn next(&mut self) -> Option<Change> {
        if self.next == self.end {
            return None;
        }
        let change = self.queue.change(self.next);
        self.next = self.next.wrapping_add(1);
        Some(change)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.end.wrapping_sub(self.next) as usize;
        (left, Some(left))
    }
}

impl ExactSizeIterator for Taken<'_> {}
