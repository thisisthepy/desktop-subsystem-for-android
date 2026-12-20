//! A compartment as a host's hypervisor holds it: a partition with nothing in it but the memory
//! attached to it, and virtual processors for the threads that run ([`processors`]).
//!
//! What a partition holds of the computer's memory stays while it exists (about 2 MiB on
//! Windows), and most processes wait nearly all the time. So it can go while no thread uses it
//! ([`Compartment::rest`]). What is attached is remembered beside it, and the first thread that
//! runs again makes another, to which each piece of memory is attached when the code first
//! reaches for it.
//!
//! The process's memory is attached in blocks ([`crate::blocks`]), and the page tables lead from
//! the process's addresses to the pages in them ([`crate::tables`]). How an entry of those tables
//! looks is the processor's own ([`Format`]).
//!
//! The rules are the same under every hypervisor and on every processor; the calls that make a
//! partition, attach memory, move registers and run a processor are each host's [`Hypervisor`].
//!
//! [`processors`]: crate::processors

use crate::blocks::{Blocks, BLOCK};
use crate::processors::{Processor, Processors, Seat, Seats};
use crate::tables::{Format, Tables};
use crate::SyscallTrap;
use dsx_memory::{Access, Memory};
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard};
use std::time::Duration;

/// The size of a page the page tables lead to.
const PAGE: u64 = 0x1000;

/// A call to the host's hypervisor that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    /// The name of the call.
    pub call: &'static str,
    /// The host's own error code.
    pub code: i32,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} failed with {:#010x}", self.call, self.code as u32)
    }
}

impl std::error::Error for Error {}

/// What the host says when it does not give a part of a file to attach.
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self {
            call: "showing a part of a file",
            code: error.raw_os_error().unwrap_or(0),
        }
    }
}

/// What an attach fails with when the compartment has no addresses left.
const FULL: Error = Error {
    call: "making room for more of a process's memory",
    code: 0,
};

/// What an attach fails with when the memory does not start or end where the hypervisor can
/// attach it: at a multiple of [`Hypervisor::GRAIN`].
const UNALIGNED: Error = Error {
    call: "attaching memory that does not start and end on a page of the host's",
    code: 0,
};

/// What a hypervisor does for a compartment: one partition, and its processors by index.
///
/// # Safety
///
/// An implementation runs code only in the memory it was given with [`Hypervisor::map`].
pub(crate) unsafe trait Hypervisor: Sized + Send + Sync {
    /// A thread's registers, kept beside the processors while another thread has its processor.
    type Saved: Send;
    /// A register of the processor, by the name the hypervisor's interface maps.
    type Reg: Copy;
    /// The value of a register.
    type Value;
    /// Why a thread's code left its compartment, as the hypervisor says it.
    type Left;
    /// How the processor reads its page tables.
    type Format: Format;
    /// What a thread of the compartment is tied to: `()` where any host thread may run it, and a
    /// type that is not `Send` where only the host thread that made it may ([`Hypervisor::BOUND`]).
    type Affinity;

    /// Whether a processor answers only the host thread that made it. Then a thread stays on its
    /// host thread, a processor is never taken from another host thread, and each host thread
    /// gives up its own ([`crate::processors`]).
    const BOUND: bool;

    /// Whether a processor that is made has [`Hypervisor::forget`] run before its first code.
    const FORGETS_FIRST: bool;

    /// The size of the host's pages: where memory that [`Hypervisor::map`] takes starts and ends.
    const GRAIN: u64;

    /// Whether this computer can make partitions at all, for this program.
    fn available() -> bool;

    /// The most processors one partition has.
    fn most() -> u32;

    /// A partition with no memory and no processors, whose threads leave it at a system call the
    /// way `trap` says.
    fn new(trap: SyscallTrap) -> Result<Self, Error>;

    /// Has the partition see the `len` bytes at `memory` at `at`, for writing too with `write`.
    ///
    /// # Safety
    /// The memory stays valid until [`Hypervisor::unmap`] or the partition goes.
    unsafe fn map(&self, at: u64, memory: *mut u8, len: u64, write: bool) -> Result<(), Error>;

    /// Has the partition see nothing at the `len` bytes from `at`, which [`Hypervisor::map`]
    /// attached in one piece.
    fn unmap(&self, at: u64, len: u64) -> Result<(), Error>;

    /// Has the hypervisor take up pages the code was just given, before the code touches them.
    /// A hypervisor that takes them up only at the touch has nothing to do.
    fn populate(&self, _at: u64, _len: u64, _write: bool) {}

    /// Makes processor `index`, one where none is.
    fn make(&self, index: u32) -> Result<(), Error>;

    /// Undoes [`Hypervisor::make`], on the host thread that made the processor. Only a
    /// [`Hypervisor::BOUND`] hypervisor's processors go before their partition.
    fn unmake(&self, index: u32) -> Result<(), Error>;

    /// Takes the thread on processor `index` out of its run, or has its next run return at once.
    /// A processor that is not there any more is not taken out of anything.
    fn cancel(&self, index: u32) -> Result<(), Error>;

    /// The registers of the thread on processor `index`, to be put on another one.
    fn save(&self, index: u32) -> Result<Self::Saved, Error>;

    /// Puts a thread's registers on processor `index`.
    fn put(&self, index: u32, saved: &Self::Saved) -> Result<(), Error>;

    /// Runs processor `index` once, until the hypervisor returns.
    fn run(&self, index: u32) -> Result<Ran<Self::Left>, Error>;

    /// Has processor `index` forget where the page tables led, as the processor does when its
    /// own kernel tells it to. `Some` with an address of the compartment where the partition has
    /// no memory that it needs for that; it forgets once that is attached.
    fn forget(&self, index: u32) -> Result<Option<u64>, Error>;

    /// Why the thread on processor `index` left, when a stop takes it out before its code runs.
    fn stopped(&self, index: u32) -> Result<Self::Left, Error>;

    /// Whether the processor may remember less of the page tables than they allow now, after
    /// the code left for `left`: the processor said the code was refused by an entry that is
    /// there.
    fn outdated(left: &Self::Left) -> bool;

    /// The values of `registers` on processor `index`, in their order.
    fn get(&self, index: u32, registers: &[Self::Reg]) -> Result<Vec<u64>, Error>;

    /// Sets each register on processor `index` to its value.
    fn set(&self, index: u32, registers: &[(Self::Reg, Self::Value)]) -> Result<(), Error>;

    /// The floating point and vector registers of processor `index`, in the hypervisor's form.
    fn area(&self, index: u32) -> Result<Vec<u8>, Error>;

    /// Replaces the floating point and vector registers of processor `index` with ones in the
    /// hypervisor's form.
    fn set_area(&self, index: u32, area: &[u8]) -> Result<(), Error>;
}

/// What one run of a processor came to.
pub(crate) enum Ran<L> {
    /// The hypervisor answered something itself: the code runs on. The Windows Hypervisor
    /// Platform on ARM64 answers everything it does not hand its host without returning.
    #[cfg_attr(all(windows, target_arch = "aarch64"), allow(dead_code))]
    Again,
    /// The code left the compartment.
    Left(L),
    /// The code reached `at` of the compartment, where the partition has no memory. `unless` is
    /// why it left if nothing is attached there.
    Memory { at: u64, unless: L },
    /// A cancel took the code out. `stopped` is why it left if the cancel was for this thread.
    Canceled { stopped: L },
}

/// The ways from the process's addresses to its memory.
pub(crate) struct Ways<F> {
    pub(crate) tables: Tables<F>,
    blocks: Blocks,
    /// A processor may remember a way that is not there any more.
    stale: bool,
    /// Entries that are out of the tables while a thread finds which of them it used.
    pub(crate) hidden: Vec<(u64, u64)>,
}

impl<F: Format> Ways<F> {
    /// No ways yet, and room for the process's memory up to `end` of the compartment.
    pub(crate) fn new(end: u64) -> Self {
        Ways {
            tables: Tables::new(),
            blocks: Blocks::new(F::TABLES_END, end),
            stale: false,
            hidden: Vec::new(),
        }
    }

    /// Has the hidden entries be there again. A thread that did not use them yet hides them
    /// once more.
    pub(crate) fn show(&mut self) {
        for (guest, entry) in self.hidden.drain(..) {
            self.tables.show(guest, entry);
        }
    }
}

pub struct Compartment<H: Hypervisor> {
    trap: SyscallTrap,
    /// `None` while the compartment rests. Whoever uses the partition holds this for reading,
    /// also for as long as a thread's code runs.
    partition: RwLock<Option<Partition<H>>>,
    /// Held by whoever makes the partition again. Without it a second one would wait to write
    /// until the first one's code leaves, and nobody could stop that code meanwhile.
    waking: Mutex<()>,
    /// The memory that is attached, by where it is in the compartment.
    regions: Mutex<BTreeMap<u64, Region>>,
    /// The page tables, which are folded while the compartment rests. Taken before the
    /// partition and the regions.
    ways: Mutex<Ways<H::Format>>,
    seats: Seats<H::Saved>,
    /// How often the processors were told to forget the ways their page tables led.
    forgets: AtomicU64,
    /// Where the one who tells waits for the threads that were inside.
    followed: (Mutex<()>, Condvar),
}

/// Keeps the compartment from resting.
pub(crate) struct Awake<'a, H: Hypervisor>(
    #[allow(dead_code)] RwLockReadGuard<'a, Option<Partition<H>>>,
);

/// The hypervisor's part of a compartment.
pub(crate) struct Partition<H> {
    pub(crate) hypervisor: H,
    processors: Processors,
}

/// Host memory that is attached to a compartment.
struct Region {
    memory: *mut u8,
    len: u64,
    write: bool,
    /// Whether the partition has it already.
    there: bool,
}

// SAFETY: an address that only the hypervisor is given.
unsafe impl Send for Region {}

/// A processor while a thread uses it, and the partition with it.
pub(crate) struct Held<'a, H: Hypervisor> {
    partition: RwLockReadGuard<'a, Option<Partition<H>>>,
    seats: &'a Seats<H::Saved>,
    pub(crate) index: u32,
    place: usize,
}

impl<H: Hypervisor> Held<'_, H> {
    pub(crate) fn partition(&self) -> &Partition<H> {
        let partition = self.partition.as_ref();
        partition.expect("a thread on a processor has a partition")
    }

    fn processor(&self) -> &Processor {
        self.partition().processors.processor(self.index)
    }
}

impl<H: Hypervisor> Drop for Held<'_, H> {
    fn drop(&mut self) {
        let partition = self.partition();
        let hypervisor = &partition.hypervisor;
        (partition.processors).rest(hypervisor, self.seats, self.index, self.place);
    }
}

impl<H: Hypervisor> Partition<H> {
    fn new(trap: SyscallTrap) -> Result<Self, Error> {
        Ok(Partition {
            hypervisor: H::new(trap)?,
            processors: Processors::new(H::most(), H::BOUND, H::FORGETS_FIRST),
        })
    }

    /// Attaches a region at `at`.
    fn map(&self, at: u64, region: &mut Region) -> Result<(), Error> {
        // SAFETY: whoever attached the memory keeps it valid until it is detached.
        unsafe {
            self.hypervisor
                .map(at, region.memory, region.len, region.write)?;
        }
        region.there = true;
        Ok(())
    }
}

impl<H: Hypervisor> Compartment<H> {
    pub fn new(trap: SyscallTrap, ways: Ways<H::Format>) -> Result<Self, Error> {
        Ok(Self::with(trap, ways, Some(Partition::new(trap)?)))
    }

    /// A compartment that rests from the start: its partition is made by the first call that
    /// needs it ([`Compartment::awake`]), on whichever thread makes that call first.
    pub fn resting(trap: SyscallTrap, ways: Ways<H::Format>) -> Self {
        Self::with(trap, ways, None)
    }

    fn with(trap: SyscallTrap, ways: Ways<H::Format>, partition: Option<Partition<H>>) -> Self {
        Compartment {
            trap,
            partition: RwLock::new(partition),
            waking: Mutex::default(),
            regions: Mutex::default(),
            ways: Mutex::new(ways),
            seats: Seats::default(),
            forgets: AtomicU64::new(0),
            followed: (Mutex::new(()), Condvar::new()),
        }
    }

    /// The partition, or `None` while the compartment rests.
    fn partition(&self) -> RwLockReadGuard<'_, Option<Partition<H>>> {
        self.partition
            .read()
            .unwrap_or_else(|held| held.into_inner())
    }

    /// The partition, made again if the compartment rested.
    fn standing(&self) -> Result<RwLockReadGuard<'_, Option<Partition<H>>>, Error> {
        loop {
            let held = self.partition();
            if held.is_some() {
                return Ok(held);
            }
            drop(held);
            let _waking = self.waking.lock().unwrap_or_else(|held| held.into_inner());
            if self.rests() {
                drop(self.ways());
                let made = Partition::new(self.trap)?;
                *(self.partition.write()).unwrap_or_else(|held| held.into_inner()) = Some(made);
            }
        }
    }

    /// The page tables, unfolded if the compartment rested since they were last used. No
    /// partition has them while they are folded: the next one is given where they are now.
    pub fn ways(&self) -> MutexGuard<'_, Ways<H::Format>> {
        let mut ways = self.ways.lock().unwrap_or_else(|held| held.into_inner());
        ways.tables.unfold(|at, memory| {
            if let Some(region) = self.regions().get_mut(&at) {
                region.memory = memory;
            }
        });
        ways
    }

    /// Taken after the partition, never before it.
    fn regions(&self) -> MutexGuard<'_, BTreeMap<u64, Region>> {
        self.regions.lock().unwrap_or_else(|held| held.into_inner())
    }

    pub fn rest(&self, quiet: Duration) -> Result<bool, Error> {
        if H::BOUND {
            // Only the host thread that made a processor can take the registers off it, so the
            // one that waited this long gives up its own. The partition goes with the last.
            let partition = self.partition();
            if let Some(partition) = &*partition {
                (partition.processors).give_own(&partition.hypervisor, &self.seats, quiet)?;
            }
        }
        let Ok(mut ways) = self.ways.try_lock() else {
            return Ok(false);
        };
        let Ok(mut held) = self.partition.try_write() else {
            return Ok(false);
        };
        let Some(partition) = held.as_ref() else {
            return Ok(false);
        };
        // A bound processor goes only with the host thread that made it.
        let kept = H::BOUND && partition.processors.live() != 0;
        if kept || !partition.processors.unused_for(quiet) {
            return Ok(false);
        }
        partition
            .processors
            .clear(&partition.hypervisor, &self.seats)?;
        for region in self.regions().values_mut() {
            region.there = false;
        }
        *held = None;
        ways.tables.fold();
        Ok(true)
    }

    pub fn awake(&self) -> Result<Awake<'_, H>, Error> {
        Ok(Awake(self.standing()?))
    }

    pub fn rests(&self) -> bool {
        self.partition().is_none()
    }

    /// # Safety
    /// The `len` bytes at `memory` stay valid until they are detached.
    pub unsafe fn attach(
        &self,
        at: u64,
        memory: *mut u8,
        len: usize,
        write: bool,
    ) -> Result<(), Error> {
        let mut region = Region {
            memory,
            len: len as u64,
            write,
            there: false,
        };
        let partition = self.partition();
        let mut regions = self.regions();
        if let Some(partition) = &*partition {
            partition.map(at, &mut region)?;
        }
        regions.insert(at, region);
        Ok(())
    }

    /// Attaches the region `at` is in, if the partition does not have it yet. `None` when there
    /// is no such region, and `false` when the partition has it.
    fn attach_late(&self, partition: &Partition<H>, at: u64) -> Result<Option<bool>, Error> {
        let mut regions = self.regions();
        let Some((&start, region)) = regions.range_mut(..=at).next_back() else {
            return Ok(None);
        };
        if at - start >= region.len {
            return Ok(None);
        }
        if region.there {
            return Ok(Some(false));
        }
        partition.map(start, region)?;
        Ok(Some(true))
    }

    /// Has the hypervisor take up pages the code was just given, in one call, where it can.
    /// The code's touch settles whatever is left out here, so a failure changes nothing.
    pub fn fill(&self, at: u64, len: u64, write: bool) {
        let partition = self.partition();
        if let Some(partition) = &*partition {
            partition.hypervisor.populate(at, len, write);
        }
    }

    pub fn detach(&self, at: u64, len: u64) -> Result<(), Error> {
        let partition = self.partition();
        let region = self.regions().remove(&at);
        match &*partition {
            Some(partition) if region.is_some_and(|region| region.there) => {
                partition.hypervisor.unmap(at, len)
            }
            _ => Ok(()),
        }
    }

    /// Attaches the `len` bytes at `at` of `memory` at `guest`. What was attached there is not
    /// any more; a thread may reach it until [`Compartment::settle`].
    ///
    /// # Safety
    /// `memory` stays valid until it is released ([`Compartment::release`]) or the compartment
    /// goes. Code in the compartment reads and writes it at any time while it is attached.
    pub unsafe fn attach_part(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Error> {
        debug_assert!(guest + len <= H::Format::USER_END && at + len <= memory.len);
        if memory.base as u64 % H::GRAIN != 0 || memory.len % H::GRAIN != 0 {
            return Err(UNALIGNED);
        }
        let mut ways = self.ways();
        ways.show();
        let Ways {
            tables,
            blocks,
            stale,
            ..
        } = &mut *ways;
        let mut done = 0;
        while done < len {
            let from = at + done;
            let (index, within) = (from / BLOCK, from % BLOCK);
            let here = (BLOCK - within).min(len - done);
            let whole = (memory.len - index * BLOCK).min(BLOCK);
            let base = memory.base as usize;
            let (place, new) = blocks.place(base, index, whole).ok_or(FULL)?;
            if new {
                let start = memory.base.add((index * BLOCK) as usize);
                self.attach(place, start, whole as usize, memory.write)?;
            }
            let first = place + within;
            let table = |at, table, len| {
                if at + len as u64 > H::Format::TABLES_END {
                    return Err(FULL);
                }
                // SAFETY: a table's memory lives as long as `tables`, as the fixed pages do, or
                // until a rest, after which the host is told of the new one.
                unsafe { self.attach(at, table, len, true) }
            };
            let mut kept = 0;
            tables.put(
                guest + done,
                here / PAGE,
                |page| H::Format::page_entry(first + page * PAGE, access),
                table,
                |before, now| {
                    *stale |= H::Format::takes_away(before, now);
                    kept += u64::from(H::Format::leads_to(before) == H::Format::leads_to(now));
                },
            )?;
            // Pages that were there already, with another access, were taken up then.
            if kept * PAGE < here {
                self.fill(first, here, access.write);
            }
            done += here;
        }
        Ok(())
    }

    /// Takes away what is attached in `len` bytes from `guest`; a thread may reach it until
    /// [`Compartment::settle`].
    pub fn detach_part(&self, guest: u64, len: u64) {
        let mut ways = self.ways();
        ways.show();
        let Ways { tables, stale, .. } = &mut *ways;
        tables.take(guest, guest + len, |_| *stale = true);
    }

    /// Returns once no thread reaches what was detached or replaced before. One that runs its
    /// code is taken out for it, and goes on.
    pub fn settle(&self) -> Result<(), Error> {
        let mut ways = self.ways();
        if std::mem::take(&mut ways.stale) {
            self.forget_ways()?;
            ways.tables.forgotten();
            ways.blocks.forgotten();
        }
        Ok(())
    }

    /// Lets go of host memory that nothing is attached from any more. It need not stay valid
    /// after this.
    pub fn release(&self, memory: Memory) -> Result<(), Error> {
        let mut ways = self.ways();
        let blocks = memory.len.div_ceil(BLOCK);
        for (place, len) in ways.blocks.release(memory.base as usize, blocks) {
            self.detach(place, len)?;
            // Its place is another's only after the processors forgot it.
            ways.stale = true;
        }
        Ok(())
    }

    pub fn thread(&self) -> Result<Thread<'_, H>, Error> {
        Ok(Thread {
            compartment: self,
            seat: self.seats.seat()?,
            affinity: PhantomData,
        })
    }

    /// How many processors the compartment has.
    pub fn processors(&self) -> usize {
        let partition = self.partition();
        partition.as_ref().map_or(0, |one| one.processors.live())
    }

    pub fn stop(&self, place: usize) -> Result<(), Error> {
        let partition = self.partition();
        let Some(seat) = self.seats.at(place) else {
            return Ok(());
        };
        match (seat.ask_stop(), &*partition) {
            (Some(index), Some(partition)) => partition.hypervisor.cancel(index),
            _ => Ok(()),
        }
    }

    /// Returns once no processor of the compartment remembers where its page tables led
    /// before this call. A thread that runs its code leaves for it and goes on by itself.
    pub fn forget_ways(&self) -> Result<(), Error> {
        let told = self.forgets.fetch_add(1, Ordering::SeqCst) + 1;
        let partition = self.partition();
        // The processors that a resting compartment gets next have nothing to forget.
        let Some(partition) = &*partition else {
            return Ok(());
        };
        let processors = &partition.processors;
        // A thread says it is inside before it looks for a telling, so one that is not seen
        // inside here follows this one before its code runs again.
        for (index, one) in (0..).zip(processors.all()) {
            if one.behind(told) {
                partition.hypervisor.cancel(index)?;
            }
        }
        let (lock, left) = &self.followed;
        let mut held = lock.lock().unwrap_or_else(|held| held.into_inner());
        while processors.all().any(|one| one.behind(told)) {
            held = left.wait(held).unwrap_or_else(|held| held.into_inner());
        }
        Ok(())
    }

    /// Tells the one who waits in [`Compartment::forget_ways`] that a thread moved.
    fn moved(&self) {
        let (lock, left) = &self.followed;
        drop(lock.lock().unwrap_or_else(|held| held.into_inner()));
        left.notify_all();
    }
}

pub struct Thread<'a, H: Hypervisor> {
    compartment: &'a Compartment<H>,
    /// Where the thread stands: on a processor, or beside them all with its registers kept.
    seat: Arc<Seat<H::Saved>>,
    affinity: PhantomData<H::Affinity>,
}

impl<H: Hypervisor> Thread<'_, H> {
    pub fn place(&self) -> usize {
        self.seat.place()
    }

    /// Puts the thread on a processor until the result goes.
    pub(crate) fn sit(&self) -> Result<Held<'_, H>, Error> {
        let compartment = self.compartment;
        let partition = compartment.standing()?;
        let one = partition.as_ref().expect("it stands");
        let index = one
            .processors
            .take(&one.hypervisor, &compartment.seats, &self.seat)?;
        Ok(Held {
            partition,
            seats: &compartment.seats,
            index,
            place: self.seat.place(),
        })
    }

    /// Runs the thread's code until it leaves the compartment for a reason of its own.
    pub fn run(&mut self) -> Result<H::Left, Error> {
        let compartment = self.compartment;
        let held = self.sit()?;
        let processor = held.processor();
        processor.inside.store(true, Ordering::SeqCst);
        let left = self.run_inside(&held);
        processor.inside.store(false, Ordering::SeqCst);
        if compartment.forgets.load(Ordering::SeqCst) != processor.forgot.load(Ordering::Relaxed) {
            compartment.moved();
        }
        left
    }

    /// Has the processor follow the last telling to forget where the page tables led, if it
    /// has not yet.
    fn follow(&self, held: &Held<H>) -> Result<(), Error> {
        let processor = held.processor();
        let told = self.compartment.forgets.load(Ordering::SeqCst);
        if processor.outdated.load(Ordering::Relaxed)
            || processor.forgot.load(Ordering::Relaxed) != told
        {
            let hypervisor = &held.partition().hypervisor;
            while let Some(at) = hypervisor.forget(held.index)? {
                // The fixed pages are attached for as long as the compartment exists.
                if self.compartment.attach_late(held.partition(), at)? != Some(true) {
                    return Err(Error {
                        call: "forgetting the ways of the page tables",
                        code: 0,
                    });
                }
            }
            processor.outdated.store(false, Ordering::Relaxed);
            processor.forgot.store(told, Ordering::SeqCst);
            self.compartment.moved();
        }
        Ok(())
    }

    fn run_inside(&self, held: &Held<H>) -> Result<H::Left, Error> {
        let hypervisor = &held.partition().hypervisor;
        let mut tried = None;
        let left = loop {
            self.follow(held)?;
            // The cancel of a stop asked before the thread came to this processor is on
            // another one. That of a stop asked from here on is on this one.
            if self.seat.take_stop() {
                return hypervisor.stopped(held.index);
            }
            match hypervisor.run(held.index)? {
                Ran::Again => continue,
                Ran::Memory { at, unless } => {
                    match self.compartment.attach_late(held.partition(), at)? {
                        Some(true) => continue,
                        // Another thread may have attached it since this one left. If not, the
                        // code leaves again for the same address.
                        Some(false) if tried.replace(at) != Some(at) => continue,
                        _ => break unless,
                    }
                }
                // A cancel without its mark was for a thread that was on this processor before,
                // or is the second of two that one stop already answered: the code runs on.
                Ran::Canceled { stopped } => {
                    if self.seat.take_stop() {
                        break stopped;
                    }
                }
                Ran::Left(left) => break left,
            }
        };
        // An entry that is there refused the code. The tables may allow more by now than the
        // processor remembers, and an exception that leaves the compartment does not have it
        // look again.
        let outdated = H::outdated(&left);
        held.processor().outdated.store(outdated, Ordering::Relaxed);
        Ok(left)
    }

    pub fn get(&self, registers: &[H::Reg]) -> Result<Vec<u64>, Error> {
        let held = self.sit()?;
        held.partition().hypervisor.get(held.index, registers)
    }

    pub fn set(&self, registers: &[(H::Reg, H::Value)]) -> Result<(), Error> {
        let held = self.sit()?;
        held.partition().hypervisor.set(held.index, registers)
    }

    /// The thread's floating point and vector registers, in the hypervisor's form.
    pub fn area(&self) -> Result<Vec<u8>, Error> {
        let held = self.sit()?;
        held.partition().hypervisor.area(held.index)
    }

    /// Replaces the thread's floating point and vector registers with ones in the
    /// hypervisor's form.
    pub fn set_area(&self, area: &[u8]) -> Result<(), Error> {
        let held = self.sit()?;
        held.partition().hypervisor.set_area(held.index, area)
    }
}

impl<H: Hypervisor> Drop for Thread<'_, H> {
    fn drop(&mut self) {
        let partition = self.compartment.partition();
        let processors = partition
            .as_ref()
            .map(|one| (&one.processors, &one.hypervisor));
        self.compartment.seats.leave(&self.seat, processors);
    }
}
