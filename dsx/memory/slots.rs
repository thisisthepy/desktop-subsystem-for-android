//! Where a guest process keeps each page of its own, on a host that packs them close together.
//!
//! A page of a process's own is a page of the pool that the process alone uses, moved into the
//! process's memory. Kept at the place the pool's page number names (as Windows does), one such
//! page among many of the pool's would hold a whole page of a host whose page is larger than the
//! guest's: a 16 KiB page of a Mac for one 4 KiB page. So on such a host each process keeps its
//! own pages in slots, one after the other from the first: a page goes into the lowest slot that
//! is free, and the host's pages fill up before a new one is touched.
//!
//! The kernel's process chooses the slot when it queues the change that puts a page there, and
//! writes it in the queue's record ([`crate::Changes`]), so the process puts the page exactly
//! there, and both read and write the page at the same place. A slot that is let go of is free
//! again only once the process has applied the change that let go of it: until then the process
//! may still hold the old page there, and a new page written into the slot meanwhile would be
//! lost when the process empties it.
//!
//! The kernel's code in the process's compartment gives the process new pages too, without the kernel's
//! process. So that it knows where, it is offered the next slots by their numbers ([`Places::offer`]). It
//! writes in the place of each what page went there, and this takes that over before anything else is asked
//! of the slots ([`Places::taken`]). A slot that is offered holds nothing and takes no memory.

use crate::PAGE;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// No slot, in the table of pages.
const NONE: u64 = 0;

/// The slots of one process.
#[derive(Default)]
struct Slots {
    /// A number no other process's slots had, which the table of pages names them by.
    number: u32,
    /// The pool's page in each slot, by slot. A slot past its end was never used.
    page: Vec<u64>,
    /// The slots that are free, lowest first.
    free: BTreeSet<u64>,
    /// The slots that are offered, in order. They are neither free nor have a page.
    offered: VecDeque<u64>,
    /// Slots let go of, each with how many changes the queue had once the one that let go of it
    /// was in: they are free once the process has applied that many.
    waiting: VecDeque<(u64, u64)>,
}

impl Slots {
    /// Has the slots that the process let go of be free, now that it applied `applied` changes.
    fn applied(&mut self, applied: u64) {
        // Counters that wrap: what is applied is at or past the change.
        while let Some(&(after, slot)) = self.waiting.front() {
            if applied.wrapping_sub(after) >= 1 << 63 {
                break;
            }
            self.waiting.pop_front();
            self.free.insert(slot);
        }
    }

    /// The slots a page would take next, in order, without taking them.
    fn next(&self) -> impl Iterator<Item = u64> + '_ {
        let fresh = self.page.len() as u64;
        self.free.iter().copied().chain(fresh..)
    }

    /// Puts the pool's page `at` into `slot`, which [`Slots::next`] named.
    fn put(&mut self, slot: u64, at: u64) {
        if !self.free.remove(&slot) {
            debug_assert_eq!(slot, self.page.len() as u64);
            self.page.push(NONE);
        }
        self.page[slot as usize] = at + PAGE;
    }

    /// Lets go of `slot`, in the change after which the queue has had `after` changes.
    fn let_go(&mut self, slot: u64, after: u64) {
        self.page[slot as usize] = NONE;
        self.waiting.push_back((after, slot));
    }

    /// Has the next slot be one that is offered.
    fn offer(&mut self) -> u64 {
        let slot = self.free.pop_first().unwrap_or_else(|| {
            self.page.push(NONE);
            self.page.len() as u64 - 1
        });
        self.offered.push_back(slot);
        slot
    }

    /// Whether `slot` holds the pool's page `at`.
    fn holds(&self, slot: u64, at: u64) -> bool {
        self.page.get(slot as usize) == Some(&(at + PAGE))
    }
}

/// A run of pages that lie together in the pool and in a process's slots: the first page's
/// place in the pool, its slot, and how many pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub at: u64,
    pub slot: u64,
    pub pages: u64,
}

/// The slots of every process over one pool, as the kernel's process keeps them.
pub struct Places {
    /// Each process's, by the place of its queue of changes in the pool.
    queues: BTreeMap<u64, Slots>,
    /// The place of each process's queue, by its slots' number.
    numbers: BTreeMap<u32, u64>,
    /// For each page of the pool, the number of the slots it was last put in, and its slot plus
    /// one, 0 for none. It is checked against those slots: a process that ended need not have
    /// let go of its pages.
    pages: Vec<u64>,
    /// The number the next process's slots get.
    made: u32,
}

impl Places {
    /// No slots yet, for a pool of `len` bytes.
    pub fn new(len: u64) -> Self {
        Self {
            queues: BTreeMap::new(),
            numbers: BTreeMap::new(),
            // Zeroed memory from the host, which it gives as it is touched.
            pages: vec![NONE; (len / PAGE) as usize],
            made: 0,
        }
    }

    /// The slot that the pool's page `at` is in, if it is in one of the slots `slots`.
    fn slot_in(pages: &[u64], slots: &Slots, at: u64) -> Option<u64> {
        let entry = *pages.get((at / PAGE) as usize)?;
        let (number, slot) = ((entry >> 32) as u32, entry & u64::from(u32::MAX));
        (slot != NONE && number == slots.number && slots.holds(slot - 1, at)).then(|| slot - 1)
    }

    /// The slot of the pool's page `at`, in whichever process's slots it is now. `None` when it
    /// is in none: the process has not been told of it yet, or has let go of it.
    pub fn slot(&self, at: u64) -> Option<u64> {
        let entry = *self.pages.get((at / PAGE) as usize)?;
        let queue = self.numbers.get(&((entry >> 32) as u32))?;
        Self::slot_in(&self.pages, self.queues.get(queue)?, at)
    }

    /// Puts the `pages` pages of the pool from `at` into slots of the process whose queue is at
    /// `queue`, those that are in none of its slots yet, and returns the runs they are in, at most
    /// `most` of them: those that fit in the queue now. Pages that are in its slots already keep
    /// theirs. The queue has had `written` changes, and the process applied `applied`.
    pub fn place(
        &mut self,
        queue: u64,
        (written, applied): (u64, u64),
        (at, pages): (u64, u64),
        most: u64,
    ) -> Vec<Run> {
        let (slots, table) = self.slots(queue, written, applied);
        // Which slot each page has or gets, as the slots stand: one taken here is no free one.
        let planned: Vec<(u64, u64, bool)> = {
            let mut next = slots.next();
            (0..pages)
                .map(|page| at + page * PAGE)
                .map(|at| match Self::slot_in(table, slots, at) {
                    Some(slot) => (at, slot, false),
                    None => (at, next.next().expect("there is always another slot"), true),
                })
                .collect()
        };
        let runs = runs(&planned, most);
        let placed: u64 = runs.iter().map(|run| run.pages).sum();
        for &(at, slot, new) in &planned[..placed as usize] {
            if new {
                slots.put(slot, at);
                table[(at / PAGE) as usize] = (u64::from(slots.number) << 32) | (slot + 1);
            }
        }
        runs
    }

    /// Lets go of the slots that the `pages` pages of the pool from `at` are in, in the process
    /// whose queue is at `queue`, and returns the runs they were in, at most `most` of them. The
    /// change for each is to be the next in the queue, in order: the first makes it `written + 1`
    /// changes. Pages in none of its slots are left out.
    pub fn let_go(
        &mut self,
        queue: u64,
        (written, applied): (u64, u64),
        (at, pages): (u64, u64),
        most: u64,
    ) -> Vec<Run> {
        let (slots, table) = self.slots(queue, written, applied);
        let held: Vec<(u64, u64, bool)> = (0..pages)
            .map(|page| at + page * PAGE)
            .filter_map(|at| Self::slot_in(table, slots, at).map(|slot| (at, slot, false)))
            .collect();
        let runs = runs(&held, most);
        for (index, run) in runs.iter().enumerate() {
            let after = written.wrapping_add(index as u64 + 1);
            for page in 0..run.pages {
                slots.let_go(run.slot + page, after);
                table[((run.at + page * PAGE) / PAGE) as usize] = NONE;
            }
        }
        runs
    }

    /// The kernel's code took the first of the slots that are offered to the process whose queue is at
    /// `queue`, for the pages of the pool at `pages`, in order. Returns how many of those were refused: what
    /// is no page of the pool's, a page that has a slot of the process already, and any past the last slot
    /// that was offered. The slot of one that is refused is free again once the process applied all that
    /// was queued until now, as a change may have put something there.
    pub fn taken(
        &mut self,
        queue: u64,
        (written, applied): (u64, u64),
        pages: impl Iterator<Item = u64>,
    ) -> usize {
        let (slots, table) = self.slots(queue, written, applied);
        let mut refused = 0;
        for at in pages {
            let Some(slot) = slots.offered.pop_front() else {
                refused += 1;
                continue;
            };
            let whole = at % PAGE == 0 && ((at / PAGE) as usize) < table.len();
            if whole && Self::slot_in(table, slots, at).is_none() {
                slots.page[slot as usize] = at + PAGE;
                table[(at / PAGE) as usize] = (u64::from(slots.number) << 32) | (slot + 1);
            } else {
                refused += 1;
                slots.waiting.push_back((written, slot));
            }
        }
        refused
    }

    /// The process whose queue is at `queue` is over, or goes on with another queue: all its slots go, with
    /// those that are offered to it.
    pub fn over(&mut self, queue: u64) {
        if let Some(slots) = self.queues.remove(&queue) {
            self.numbers.remove(&slots.number);
        }
    }

    /// Has `most` slots be offered to the process whose queue is at `queue`: those that are already, and the
    /// lowest free ones after them. Says each to `say`, in order.
    pub fn offer(
        &mut self,
        queue: u64,
        (written, applied): (u64, u64),
        most: usize,
        mut say: impl FnMut(usize, u64),
    ) {
        let (slots, _) = self.slots(queue, written, applied);
        while slots.offered.len() < most {
            slots.offer();
        }
        for (index, &slot) in slots.offered.iter().enumerate() {
            say(index, slot);
        }
    }

    /// The slots of the process whose queue is at `queue`, and the table of pages. A queue that
    /// nothing was ever written to is a new one, also where an old one was: its process has no
    /// slots yet.
    fn slots(&mut self, queue: u64, written: u64, applied: u64) -> (&mut Slots, &mut Vec<u64>) {
        let Places {
            queues,
            numbers,
            pages,
            made,
        } = self;
        if written == 0 {
            if let Some(old) = queues.remove(&queue) {
                numbers.remove(&old.number);
            }
        }
        let slots = queues.entry(queue).or_insert_with(|| {
            *made = made.wrapping_add(1);
            numbers.insert(*made, queue);
            Slots {
                number: *made,
                ..Slots::default()
            }
        });
        slots.applied(applied);
        (slots, pages)
    }
}

/// The runs of pages that lie together both in the pool and in the slots, at most `most` of
/// them, in order.
fn runs(pages: &[(u64, u64, bool)], most: u64) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for &(at, slot, _) in pages {
        let full = runs.len() as u64 == most;
        match runs.last_mut() {
            Some(run) if run.at + run.pages * PAGE == at && run.slot + run.pages == slot => {
                run.pages += 1;
            }
            _ if full => break,
            _ => runs.push(Run { at, slot, pages: 1 }),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUEUE: u64 = 1 << 20;

    #[test]
    fn fr48_own_pages_fill_the_lowest_slots_first() {
        let mut places = Places::new(1 << 30);
        // Pages far apart in the pool lie side by side in the slots.
        let first = places.place(QUEUE, (0, 0), (900 * PAGE, 1), 8);
        let second = places.place(QUEUE, (1, 0), (7 * PAGE, 2), 8);
        assert_eq!(
            [first, second].concat(),
            [
                Run {
                    at: 900 * PAGE,
                    slot: 0,
                    pages: 1
                },
                Run {
                    at: 7 * PAGE,
                    slot: 1,
                    pages: 2
                }
            ]
        );
        assert_eq!(places.slot(8 * PAGE), Some(2));
        // A page that has a slot keeps it.
        assert_eq!(
            places.place(QUEUE, (2, 0), (7 * PAGE, 1), 8),
            [Run {
                at: 7 * PAGE,
                slot: 1,
                pages: 1
            }]
        );
        // A slot let go of is free once the process applied the change that let go of it.
        let gone = places.let_go(QUEUE, (3, 0), (900 * PAGE, 1), 8);
        assert_eq!(gone.len(), 1);
        assert_eq!(places.slot(900 * PAGE), None);
        assert_eq!(
            places.place(QUEUE, (4, 3), (40 * PAGE, 1), 8)[0].slot,
            3,
            "the process has not applied the change that let go of slot 0"
        );
        assert_eq!(places.place(QUEUE, (5, 4), (41 * PAGE, 1), 8)[0].slot, 0);
    }

    #[test]
    fn fr48_a_run_is_cut_where_its_slots_do_not_follow() {
        let mut places = Places::new(1 << 30);
        places.place(QUEUE, (0, 0), (0, 4), 8);
        places.let_go(QUEUE, (1, 0), (PAGE, 1), 8);
        places.let_go(QUEUE, (2, 0), (3 * PAGE, 1), 8);
        let runs = places.place(QUEUE, (3, 3), (100 * PAGE, 3), 8);
        let slots: Vec<(u64, u64)> = runs.iter().map(|run| (run.slot, run.pages)).collect();
        assert_eq!(slots, [(1, 1), (3, 2)]);
        // As many runs as fit, and the pages after them are not placed.
        let runs = places.place(QUEUE, (4, 3), (200 * PAGE, 1), 0);
        assert!(runs.is_empty());
        assert_eq!(places.slot(200 * PAGE), None);
    }

    #[test]
    fn fr48_a_new_queue_at_an_old_place_starts_with_no_slots() {
        let mut places = Places::new(1 << 30);
        places.place(QUEUE, (0, 0), (5 * PAGE, 1), 8);
        assert_eq!(places.slot(5 * PAGE), Some(0));
        let runs = places.place(QUEUE, (0, 0), (6 * PAGE, 1), 8);
        assert_eq!(runs[0].slot, 0);
        assert_eq!(
            places.slot(5 * PAGE),
            None,
            "the old process's slots are gone"
        );
        // Two processes have slots of their own.
        let other = places.place(2 * QUEUE, (0, 0), (5 * PAGE, 1), 8);
        assert_eq!(other[0].slot, 0);
        assert_eq!(places.slot(5 * PAGE), Some(0));
        assert_eq!(places.slot(6 * PAGE), Some(0));
    }

    #[test]
    fn x_fr33_the_kernels_code_takes_slots_that_are_offered_to_it() {
        let offered = |places: &mut Places, counts| {
            let mut all = Vec::new();
            places.offer(QUEUE, counts, 3, |index, slot| {
                assert_eq!(index, all.len());
                all.push(slot);
            });
            all
        };
        let mut places = Places::new(1 << 30);
        places.place(QUEUE, (0, 0), (0, 2), 8);
        assert_eq!(offered(&mut places, (1, 0)), [2, 3, 4]);
        assert_eq!(offered(&mut places, (1, 0)), [2, 3, 4], "they stay");
        // The kernel's process places one meanwhile, behind those.
        assert_eq!(places.place(QUEUE, (1, 0), (50 * PAGE, 1), 8)[0].slot, 5);
        assert_eq!(places.slot(70 * PAGE), None);
        places.taken(QUEUE, (3, 0), [70 * PAGE, 60 * PAGE].into_iter());
        assert_eq!(places.slot(70 * PAGE), Some(2));
        assert_eq!(places.slot(60 * PAGE), Some(3));
        assert_eq!(offered(&mut places, (3, 0)), [4, 6, 7]);
        // One that is let go of is offered once the process applied that, and before any behind it.
        assert_eq!(places.let_go(QUEUE, (3, 3), (70 * PAGE, 1), 8).len(), 1);
        places.taken(QUEUE, (5, 3), [80 * PAGE].into_iter());
        assert_eq!(offered(&mut places, (5, 3)), [6, 7, 8]);
        places.taken(QUEUE, (6, 5), [81 * PAGE].into_iter());
        assert_eq!(offered(&mut places, (6, 5)), [7, 8, 2]);
        // What is no page of the pool's, or has a slot already, is refused, and its slot comes back once the
        // process applied what was queued until then.
        let wrong = [1 << 40, 82 * PAGE + 1, 80 * PAGE];
        assert_eq!(places.taken(QUEUE, (7, 5), wrong.into_iter()), 3);
        assert_eq!(places.slot(80 * PAGE), Some(4), "it stays where it is");
        assert_eq!(offered(&mut places, (7, 5)), [9, 10, 11]);
        // One page twice at once.
        let twice = [90 * PAGE, 90 * PAGE];
        assert_eq!(places.taken(QUEUE, (9, 7), twice.into_iter()), 1);
        assert_eq!(places.slot(90 * PAGE), Some(9));
        assert_eq!(offered(&mut places, (9, 7)), [11, 2, 7]);
        // No more is taken than was offered.
        let pages = (91..96).map(|page| page * PAGE);
        assert_eq!(places.taken(QUEUE, (10, 7), pages), 2);
        assert_eq!(places.slot(93 * PAGE), Some(7));
        assert_eq!(places.slot(94 * PAGE), None);
        assert_eq!(offered(&mut places, (10, 7)), [8, 12, 13]);
        // A new queue there offers from the first.
        assert_eq!(offered(&mut places, (0, 0)), [0, 1, 2]);
    }

    #[test]
    fn x_fr33_the_slots_that_were_offered_go_with_the_process_or_its_program() {
        let mut places = Places::new(1 << 30);
        let offered = |places: &mut Places, queue| {
            let mut all = Vec::new();
            places.offer(queue, (1, 0), 4, |_, slot| all.push(slot));
            all
        };
        let next = 2 * QUEUE;
        assert_eq!(offered(&mut places, QUEUE), [0, 1, 2, 3]);
        assert_eq!(places.taken(QUEUE, (2, 0), [7 * PAGE].into_iter()), 0);
        // The program is another one, whose queue is elsewhere: its slots are all free, and what the old one
        // had is nowhere.
        places.over(QUEUE);
        assert_eq!(places.slot(7 * PAGE), None);
        assert!(places.queues.is_empty() && places.numbers.is_empty());
        assert_eq!(offered(&mut places, next), [0, 1, 2, 3]);
        // The page may be the new one's, and an end that is heard of twice takes nothing of its.
        assert_eq!(places.taken(next, (2, 0), [7 * PAGE].into_iter()), 0);
        places.over(QUEUE);
        assert_eq!(places.slot(7 * PAGE), Some(0));
        // A queue at the old place, which may have been written to before this hears of it.
        assert_eq!(offered(&mut places, QUEUE), [0, 1, 2, 3]);
        assert_eq!(places.slot(7 * PAGE), Some(0));
    }
}
