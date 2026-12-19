//! A compartment as a host's hypervisor holds it: a partition with nothing in it but the memory
//! attached to it, and virtual processors for the threads that run ([`processors`]).
//!
//! What a partition holds of the computer's memory stays while it exists (about 2 MiB on
//! Windows), and most processes wait nearly all the time. So it can go while no thread uses it
//! ([`Compartment::rest`]). What is attached is remembered beside it, and the first thread that
//! runs again makes another, to which each piece of memory is attached when the code first
//! reaches for it.
//!
//! The rules are the same under every hypervisor; the calls that make a partition, attach
//! memory, move registers and run a processor are each host's [`Hypervisor`].
//!
//! [`processors`]: crate::processors

use crate::processors::{Processor, Processors, Seat, Seats};
use crate::x86_64::{Reg, Value, TOP_TABLE};
use crate::{Error, SyscallTrap};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard};
use std::time::Duration;

/// What a host's hypervisor does for a compartment: one partition, and its processors by index.
///
/// # Safety
///
/// An implementation runs code only in the memory it was given with [`Hypervisor::map`].
pub(crate) unsafe trait Hypervisor: Sized + Send + Sync {
    /// A thread's registers, kept beside the processors while another thread has its processor.
    type Saved: Send;

    /// Whether this computer can make partitions at all.
    fn available() -> bool;

    /// The most processors one partition has.
    fn most() -> u32;

    /// A partition with no memory and no processors, whose threads leave it at a `syscall` the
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

    /// Makes processor `index`, one above the last one made.
    fn make(&self, index: u32) -> Result<(), Error>;

    /// Takes the thread on processor `index` out of its run, or has its next run return at once.
    fn cancel(&self, index: u32) -> Result<(), Error>;

    /// The registers of the thread on processor `index`, to be put on another one.
    fn save(&self, index: u32) -> Result<Self::Saved, Error>;

    /// Puts a thread's registers on processor `index`.
    fn put(&self, index: u32, saved: &Self::Saved) -> Result<(), Error>;

    /// Runs processor `index` once, until the hypervisor returns.
    fn run(&self, index: u32) -> Result<Ran, Error>;

    /// The values of `registers` on processor `index`, in their order.
    fn get(&self, index: u32, registers: &[Reg]) -> Result<Vec<u64>, Error>;

    /// Sets each register on processor `index` to its value.
    fn set(&self, index: u32, registers: &[(Reg, Value)]) -> Result<(), Error>;

    /// The XSAVE area of processor `index`, in the compacted form.
    fn area(&self, index: u32) -> Result<Vec<u8>, Error>;

    /// Replaces the XSAVE area of processor `index` with one in the compacted form.
    fn set_area(&self, index: u32, area: &[u8]) -> Result<(), Error>;
}

/// What one run of a processor came to.
pub(crate) enum Ran {
    /// The hypervisor answered something itself (such as `cpuid`): the code runs on.
    Again,
    /// The code left the compartment.
    Left(Left),
    /// The page tables led to `at`, where the partition has no memory.
    Memory { at: u64, reason: i32 },
    /// A cancel took the code out, the thread at `at`.
    Canceled { at: u64 },
}

/// Why a thread's code left its compartment, as the hypervisor says it.
pub enum Left {
    Halted {
        at: u64,
    },
    Exception {
        vector: u8,
        at: u64,
        instruction: [u8; 2],
        code: u32,
        address: u64,
    },
    /// The page tables led to `at`, where the host has no memory.
    Memory {
        at: u64,
        reason: i32,
    },
    Stopped {
        at: u64,
    },
    Broken {
        reason: i32,
    },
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
    ways: Mutex<crate::compartment::Ways>,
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
        self.partition().processors.rest(self.index, self.place);
    }
}

impl<H: Hypervisor> Partition<H> {
    fn new(trap: SyscallTrap) -> Result<Self, Error> {
        Ok(Partition {
            hypervisor: H::new(trap)?,
            processors: Processors::new(H::most()),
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
    pub fn new(trap: SyscallTrap, ways: crate::compartment::Ways) -> Result<Self, Error> {
        Ok(Compartment {
            trap,
            partition: RwLock::new(Some(Partition::new(trap)?)),
            waking: Mutex::default(),
            regions: Mutex::default(),
            ways: Mutex::new(ways),
            seats: Seats::default(),
            forgets: AtomicU64::new(0),
            followed: (Mutex::new(()), Condvar::new()),
        })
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
    pub fn ways(&self) -> MutexGuard<'_, crate::compartment::Ways> {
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
        let Ok(mut ways) = self.ways.try_lock() else {
            return Ok(false);
        };
        let Ok(mut held) = self.partition.try_write() else {
            return Ok(false);
        };
        let Some(partition) = held.as_ref() else {
            return Ok(false);
        };
        if !partition.processors.unused_for(quiet) {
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

    pub fn thread(&self) -> Result<Thread<'_, H>, Error> {
        Ok(Thread {
            compartment: self,
            seat: self.seats.seat()?,
        })
    }

    /// How many processors the compartment has.
    pub fn processors(&self) -> usize {
        let partition = self.partition();
        partition.as_ref().map_or(0, |one| one.processors.made())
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
            index,
            place: self.seat.place(),
        })
    }

    /// Runs the thread's code until it leaves the compartment for a reason of its own.
    pub fn run(&mut self) -> Result<Left, Error> {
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
            // Giving a processor its top table is what makes it forget, as on real hardware.
            let hypervisor = &held.partition().hypervisor;
            hypervisor.set(held.index, &[(Reg::Cr3, Value::Word(TOP_TABLE))])?;
            processor.outdated.store(false, Ordering::Relaxed);
            processor.forgot.store(told, Ordering::SeqCst);
            self.compartment.moved();
        }
        Ok(())
    }

    fn run_inside(&self, held: &Held<H>) -> Result<Left, Error> {
        let hypervisor = &held.partition().hypervisor;
        let mut tried = None;
        let left = loop {
            self.follow(held)?;
            // The cancel of a stop asked before the thread came to this processor is on
            // another one. That of a stop asked from here on is on this one.
            if self.seat.take_stop() {
                let at = hypervisor.get(held.index, &[Reg::Rip])?[0];
                return Ok(Left::Stopped { at });
            }
            match hypervisor.run(held.index)? {
                Ran::Again => continue,
                Ran::Memory { at, reason } => {
                    match self.compartment.attach_late(held.partition(), at)? {
                        Some(true) => continue,
                        // Another thread may have attached it since this one left. If not, the
                        // code leaves again for the same address.
                        Some(false) if tried.replace(at) != Some(at) => continue,
                        _ => break Left::Memory { at, reason },
                    }
                }
                // A cancel without its mark was for a thread that was on this processor before,
                // or is the second of two that one stop already answered: the code runs on.
                Ran::Canceled { at } => {
                    if self.seat.take_stop() {
                        break Left::Stopped { at };
                    }
                }
                Ran::Left(left) => break left,
            }
        };
        if let Left::Exception { vector, code, .. } = left {
            // A page fault on an entry that is there. The tables may allow more by now than the
            // processor remembers, and an exception that leaves the compartment does not have
            // it look again.
            let outdated = vector == 14 && code & 1 != 0;
            held.processor().outdated.store(outdated, Ordering::Relaxed);
        }
        Ok(left)
    }

    pub fn get(&self, registers: &[Reg]) -> Result<Vec<u64>, Error> {
        let held = self.sit()?;
        held.partition().hypervisor.get(held.index, registers)
    }

    pub fn set(&self, registers: &[(Reg, Value)]) -> Result<(), Error> {
        let held = self.sit()?;
        held.partition().hypervisor.set(held.index, registers)
    }

    /// The thread's XSAVE area, in the compacted form.
    pub fn area(&self) -> Result<Vec<u8>, Error> {
        let held = self.sit()?;
        held.partition().hypervisor.area(held.index)
    }

    /// Replaces the thread's XSAVE area with one in the compacted form.
    pub fn set_area(&self, area: &[u8]) -> Result<(), Error> {
        let held = self.sit()?;
        held.partition().hypervisor.set_area(held.index, area)
    }
}

impl<H: Hypervisor> Drop for Thread<'_, H> {
    fn drop(&mut self) {
        let partition = self.compartment.partition();
        let processors = partition.as_ref().map(|one| &one.processors);
        self.compartment.seats.leave(&self.seat, processors);
    }
}
