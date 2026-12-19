//! The virtual processors of a partition, and the threads that take turns on them.
//!
//! A virtual processor holds memory of the host's whatever its thread does (about 450 KiB on
//! Windows 11 build 26300), and most threads of a process wait nearly all the time. So a thread
//! has a processor only while it uses it. It leaves its registers there when it stops, and
//! finds them when it comes back, which costs it nothing. A thread that has no processor takes
//! one that rested for a while, and keeps the registers it finds there for the thread they are
//! of; that one gets them back on whichever processor it takes next. The same happens to all of
//! them when the partition goes ([`Processors::clear`]).
//!
//! The rules are the same under every hypervisor. What a hypervisor does for them (make a
//! processor, take a thread's registers off one and put them on another, take a thread out of
//! its run) is [`Hypervisor`]'s.

use crate::partition::Hypervisor;
use crate::Error;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The most processors any hypervisor gives a partition here: what [`Processors`] has room for.
pub const ROOM: usize = 240;

/// The host's code for a partition that has no room for one more thread.
const NO_PLACE_LEFT: i32 = 0xC035_000Eu32 as i32;

/// How long a processor rests before another thread may have it, while one more can be made.
///
/// To move the registers of two threads takes about 35 us, and to make a processor about 3 ms
/// (measured on Windows 11 build 26300). So threads that wake each other in quick turns keep a
/// processor each, and the others share.
const REST: Duration = Duration::from_millis(2);

/// What [`Processor::holder`] is when no thread's registers are there.
const NOBODY: u32 = u32::MAX;
/// What it has beside the thread's place while the thread uses the processor.
const USED: u32 = 1 << 31;

/// What a thread has beside the processors while another thread is on the one it used.
struct Kept<S> {
    registers: Option<Box<S>>,
    /// The thread is over: nobody comes back for anything.
    ended: bool,
}

/// A thread's own: which it is, and where its registers are.
pub struct Seat<S> {
    place: u32,
    /// The processor the thread used last. Its registers are there unless another thread took
    /// the processor since.
    at: AtomicU32,
    /// Whoever takes the processor holds this before it does and until the registers are here,
    /// so their owner waits for them.
    kept: Mutex<Kept<S>>,
    /// Whether the thread was asked to stop and has not been told yet.
    ///
    /// A hypervisor may keep a cancel for a processor that is not running until it runs next,
    /// with no call that takes one back. So a cancel alone cannot say whom it was for: the
    /// processor may have another thread by then. One that arrives without this mark is one
    /// nobody waits for.
    asked: AtomicBool,
}

impl<S> Seat<S> {
    pub fn place(&self) -> usize {
        self.place as usize
    }

    /// Asks the thread to stop, and returns the processor it may be running on.
    pub fn ask_stop(&self) -> Option<u32> {
        // The mark first: a thread that a cancel takes out must find it. A thread says which
        // processor it is on before it looks for the mark, so one that missed it is there.
        self.asked.store(true, Ordering::SeqCst);
        Some(self.at.load(Ordering::SeqCst)).filter(|&at| at != NOBODY)
    }

    /// Whether the thread was asked to stop. It is told by this, once.
    pub fn take_stop(&self) -> bool {
        self.asked.load(Ordering::SeqCst) && self.asked.swap(false, Ordering::SeqCst)
    }

    fn kept(&self) -> MutexGuard<'_, Kept<S>> {
        self.kept.lock().unwrap_or_else(|held| held.into_inner())
    }
}

/// One virtual processor.
pub struct Processor {
    /// The place of the thread whose registers are here, and whether it uses them now.
    holder: AtomicU32,
    /// When it began to rest, in nanoseconds from the moment the partition was made.
    since: AtomicU64,
    /// Whether a thread is inside the hypervisor's run here.
    pub inside: AtomicBool,
    /// The last telling to forget where the page tables led that it followed.
    pub forgot: AtomicU64,
    /// It remembers a way that the page tables do not have any more.
    pub outdated: AtomicBool,
}

impl Processor {
    /// Whether a thread may be using a way here that telling `told` was to have forgotten.
    pub fn behind(&self, told: u64) -> bool {
        self.inside.load(Ordering::SeqCst) && self.forgot.load(Ordering::SeqCst) < told
    }

    /// Takes the processor for `place` if it rests with the registers of `holder`.
    fn claim(&self, holder: u32, place: u32) -> bool {
        self.holder
            .compare_exchange(holder, place | USED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

/// The threads of the compartment, each at its place until it ends. They outlive the partition.
pub struct Seats<S>(Mutex<Places<S>>);

impl<S> Default for Seats<S> {
    fn default() -> Self {
        Seats(Mutex::new(Places {
            seats: Vec::new(),
            free: Vec::new(),
        }))
    }
}

struct Places<S> {
    seats: Vec<Option<Arc<Seat<S>>>>,
    free: Vec<u32>,
}

impl<S> Seats<S> {
    fn places(&self) -> MutexGuard<'_, Places<S>> {
        self.0.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// A seat for a new thread. It has no registers until it sets them.
    pub fn seat(&self) -> Result<Arc<Seat<S>>, Error> {
        let mut places = self.places();
        let place = match places.free.pop() {
            Some(place) => place,
            None if places.seats.len() == crate::compartment::MAX_THREADS => {
                return Err(Error {
                    call: "making room for one more thread",
                    code: NO_PLACE_LEFT,
                })
            }
            None => {
                places.seats.push(None);
                places.seats.len() as u32 - 1
            }
        };
        let seat = Arc::new(Seat {
            place,
            at: AtomicU32::new(NOBODY),
            kept: Mutex::new(Kept {
                registers: None,
                ended: false,
            }),
            asked: AtomicBool::new(false),
        });
        places.seats[place as usize] = Some(seat.clone());
        Ok(seat)
    }

    /// The thread in `place`, if there is one.
    pub fn at(&self, place: usize) -> Option<Arc<Seat<S>>> {
        self.places().seats.get(place)?.clone()
    }

    /// The thread ended: its place, and its processor if it has one of `processors`, are for
    /// others.
    pub fn leave(&self, seat: &Seat<S>, processors: Option<&Processors>) {
        // Whoever was taking its processor is done with it after this.
        *seat.kept() = Kept {
            registers: None,
            ended: true,
        };
        if let Some(processors) = processors {
            processors.give_up(seat);
        }
        let mut places = self.places();
        places.seats[seat.place()] = None;
        places.free.push(seat.place);
    }
}

pub struct Processors {
    start: Instant,
    /// The most processors the hypervisor gives the partition.
    most: u32,
    /// The processors that were made, from the lowest index up.
    made: [OnceLock<Box<Processor>>; ROOM],
    count: AtomicU32,
    /// Held by the one who looks for a processor that is not its own.
    looking: Mutex<()>,
    /// How many wait for any processor to rest, because every one that can be is used.
    waiting: AtomicU32,
    rested: Condvar,
}

impl Processors {
    pub fn new(most: u32) -> Self {
        Self {
            start: Instant::now(),
            most: most.min(ROOM as u32),
            made: [const { OnceLock::new() }; ROOM],
            count: AtomicU32::new(0),
            looking: Mutex::new(()),
            waiting: AtomicU32::new(0),
            rested: Condvar::new(),
        }
    }

    pub fn made(&self) -> usize {
        self.count.load(Ordering::SeqCst) as usize
    }

    /// Every processor there is, from index 0 up.
    pub fn all(&self) -> impl Iterator<Item = &Processor> {
        self.made[..self.made()]
            .iter()
            .filter_map(|one| one.get().map(|one| &**one))
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    fn looking(&self) -> MutexGuard<'_, ()> {
        self.looking.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The processor with this index, which was made.
    pub fn processor(&self, index: u32) -> &Processor {
        self.made[index as usize]
            .get()
            .expect("the index is one of a processor that was made")
    }

    /// The thread of `seat` needs its processor no more.
    fn give_up<S>(&self, seat: &Seat<S>) {
        if let Some(processor) = self.used_by(seat) {
            let _ = processor.holder.compare_exchange(
                seat.place,
                NOBODY,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            self.rests();
        }
    }

    /// The thread in `place` stops using a processor that [`Processors::take`] gave it.
    pub fn rest(&self, index: u32, place: usize) {
        let processor = self.processor(index);
        processor.since.store(self.now(), Ordering::Relaxed);
        processor.holder.store(place as u32, Ordering::SeqCst);
        self.rests();
    }

    /// Whether no thread used a processor for this long.
    pub fn unused_for(&self, long: Duration) -> bool {
        let last = self.all().map(|one| one.since.load(Ordering::Relaxed));
        self.now().saturating_sub(last.max().unwrap_or(0)) >= long.as_nanos() as u64
    }

    /// Has every thread keep its registers itself, so that the partition can go. No thread uses
    /// a processor meanwhile.
    pub fn clear<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
    ) -> Result<(), Error> {
        for (index, processor) in (0..).zip(self.all()) {
            let holder = processor.holder.load(Ordering::SeqCst);
            debug_assert!(holder == NOBODY || holder & USED == 0);
            let Some(owner) = seats.at(holder as usize) else {
                continue;
            };
            let registers = hypervisor.save(index)?;
            owner.kept().registers = Some(Box::new(registers));
            processor.holder.store(NOBODY, Ordering::SeqCst);
        }
        // Also one whose processor another thread had taken still names it, and the next
        // partition may have none with that index to stop.
        for seat in seats.places().seats.iter().flatten() {
            seat.at.store(NOBODY, Ordering::SeqCst);
        }
        Ok(())
    }

    /// The processor the thread used last.
    fn used_by<S>(&self, seat: &Seat<S>) -> Option<&Processor> {
        let at = seat.at.load(Ordering::SeqCst);
        self.made.get(at as usize)?.get().map(|one| &**one)
    }

    /// Tells those who wait for a processor that one came to rest.
    fn rests(&self) {
        if self.waiting.load(Ordering::SeqCst) != 0 {
            drop(self.looking());
            self.rested.notify_all();
        }
    }

    /// Puts the thread of `seat` on a processor, with its registers, and returns its index. The
    /// thread has it until it says that it rests ([`Processors::rest`]).
    pub fn take<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        seat: &Seat<H::Saved>,
    ) -> Result<u32, Error> {
        if let Some(processor) = self.used_by(seat) {
            if processor.claim(seat.place, seat.place) {
                return Ok(seat.at.load(Ordering::SeqCst));
            }
        }
        let index = self.find(hypervisor, seats, seat)?;
        seat.at.store(index, Ordering::SeqCst);
        // Whoever took the old processor put the registers here, or holds the lock until then.
        let registers = seat.kept().registers.take();
        if let Some(registers) = registers {
            hypervisor
                .put(index, &registers)
                .inspect_err(|_| self.rest(index, seat.place()))?;
        }
        Ok(index)
    }

    /// A processor for a thread that has none.
    fn find<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        seat: &Seat<H::Saved>,
    ) -> Result<u32, Error> {
        let mut looking = self.looking();
        let mut waits = false;
        let found = loop {
            let full = self.made() == self.most as usize;
            let rest = if full { 0 } else { REST.as_nanos() as u64 };
            if let Some((index, processor, holder)) = self.resting(rest) {
                match self.take_from(hypervisor, index, processor, holder, seats, seat) {
                    Ok(true) => break Ok(index),
                    Ok(false) => continue,
                    Err(error) => break Err(error),
                }
            }
            if !full {
                break self.make(hypervisor, seat);
            }
            if !waits {
                // One that came to rest before this was seen is found by looking once more.
                self.waiting.fetch_add(1, Ordering::SeqCst);
                waits = true;
                continue;
            }
            looking = (self.rested.wait(looking)).unwrap_or_else(|held| held.into_inner());
        };
        if waits {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
        }
        drop(looking);
        found
    }

    /// The processor whose registers nobody needs, or the one that rested longest of those that
    /// rested `rest` nanoseconds, and whose registers are there.
    fn resting(&self, rest: u64) -> Option<(u32, &Processor, u32)> {
        let now = self.now();
        (0..)
            .zip(self.all())
            .filter_map(|(index, one)| {
                let holder = one.holder.load(Ordering::SeqCst);
                let since = one.since.load(Ordering::Relaxed);
                match holder {
                    NOBODY => Some((0, index, one, holder)),
                    _ if holder & USED == 0 && since + rest <= now => {
                        Some((since.max(1), index, one, holder))
                    }
                    _ => None,
                }
            })
            .min_by_key(|&(since, ..)| since)
            .map(|(_, index, one, holder)| (index, one, holder))
    }

    /// Takes a resting processor for `seat` and puts its holder's registers where the holder
    /// finds them. `false` when it does not rest any more.
    fn take_from<H: Hypervisor>(
        &self,
        hypervisor: &H,
        index: u32,
        processor: &Processor,
        holder: u32,
        seats: &Seats<H::Saved>,
        seat: &Seat<H::Saved>,
    ) -> Result<bool, Error> {
        if holder == NOBODY {
            return Ok(processor.claim(NOBODY, seat.place));
        }
        let Some(owner) = seats.at(holder as usize) else {
            return Ok(false);
        };
        let mut kept = owner.kept();
        // One that ended gave the processor up, and its place may be another thread's by now.
        if kept.ended || !processor.claim(holder, seat.place) {
            return Ok(false);
        }
        match hypervisor.save(index) {
            Ok(registers) => {
                kept.registers = Some(Box::new(registers));
                Ok(true)
            }
            Err(error) => {
                processor.holder.store(holder, Ordering::SeqCst);
                Err(error)
            }
        }
    }

    /// One more processor, for `seat`. Only the one who looks makes one.
    fn make<H: Hypervisor>(&self, hypervisor: &H, seat: &Seat<H::Saved>) -> Result<u32, Error> {
        let index = self.made() as u32;
        hypervisor.make(index)?;
        self.made[index as usize].get_or_init(|| {
            Box::new(Processor {
                holder: AtomicU32::new(seat.place | USED),
                since: AtomicU64::new(0),
                inside: AtomicBool::new(false),
                forgot: AtomicU64::new(0),
                outdated: AtomicBool::new(false),
            })
        });
        self.count.store(index + 1, Ordering::SeqCst);
        Ok(index)
    }
}
