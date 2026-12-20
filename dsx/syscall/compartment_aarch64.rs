//! A compartment: the place one guest process's code runs, the memory attached to it, and the
//! threads that run in it.
//!
//! The compartment holds no kernel and no part of the guest's system. It is an address space
//! that starts empty; the host attaches the process's memory to it at the addresses the guest's
//! kernel chose, and a thread runs the process's own code there until something needs the
//! kernel: a system call, a touch of memory that is not attached, a fault. Then the thread
//! leaves the compartment and [`Thread::run`] returns what happened.
//!
//! This is the compartment of ARM64 processors. What it attaches and how its threads take turns
//! is the same on every processor ([`crate::partition`]). The code runs at EL0, and every
//! exception it raises comes to a vector of the fixed pages at EL1, which leaves the compartment
//! ([`crate::aarch64`]). The thread then stands at that vector's `eret`, and its next run goes
//! back to the code, where its kernel's answer is.

use crate::aarch64::{self, Left, Reg};
pub use crate::partition::Error;
use crate::partition::{Hypervisor, Ways};
pub use dsx_memory::{Access, Memory};

#[cfg(target_os = "macos")]
#[path = "compartment.macosArm64.rs"]
mod host;
#[cfg(windows)]
#[path = "compartment.mingwArm64.rs"]
mod host;

/// The host's part of a compartment, and of a thread: what its hypervisor holds.
type HostCompartment = crate::partition::Compartment<host::Vm>;
type HostThread<'a> = crate::partition::Thread<'a, host::Vm>;

/// Keeps a compartment from resting ([`Compartment::awake`]).
pub struct Awake<'a>(#[allow(dead_code)] crate::partition::Awake<'a, host::Vm>);

/// The most threads a compartment has at a time: the places a line of stops has marks for.
pub(crate) const MAX_THREADS: usize = crate::stop::PLACES;

/// How a system call leaves the compartment. An ARM64 processor takes `svc` from EL0 to EL1
/// always, so there is one way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyscallTrap {
    /// The processor takes the instruction to EL1, whose vector leaves the compartment. The
    /// thread returns through `eret`.
    Target,
}

/// Why a thread left its compartment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The code made a system call (`svc`). Its number and arguments are in the thread's
    /// registers ([`aarch64::SYSCALL`]).
    Syscall,
    /// The code touched an address in a way the memory attached there does not allow, or where
    /// nothing is attached.
    Memory {
        address: u64,
        write: bool,
        execute: bool,
    },
    /// The processor raised another exception: an instruction it does not have, a breakpoint, a
    /// step, a watchpoint, a misaligned stack or program counter, a register EL0 may not read.
    /// `syndrome` is what ESR_EL1 says of it and `address` what FAR_EL1 says, as the processor
    /// tells its kernel. The thread stands where the exception's return address is. The
    /// compartment has no handlers of its own, so every exception leaves it and the guest's
    /// kernel decides what the process gets for it.
    Fault { syndrome: u64, address: u64 },
    /// The host asked the thread to stop running, with [`Compartment::stop`].
    Stopped,
    /// The compartment cannot run any further, for a reason the host's hypervisor gives as its
    /// own code: the processor's state is not one it can run, or the code did something a
    /// compartment has no answer to.
    Broken { reason: i32 },
}

/// One guest process's isolation compartment.
pub struct Compartment {
    host: HostCompartment,
}

impl Compartment {
    /// Whether this computer can make compartments at all: its hypervisor is there and this
    /// program may use it.
    pub fn available() -> bool {
        host::Vm::available()
    }

    /// An empty compartment.
    ///
    /// A host process holds one compartment at a time: each guest process is a host process
    /// of its own, and the hypervisor gives a process one partition.
    pub fn new(trap: SyscallTrap) -> Result<Self, Error> {
        Self::around(HostCompartment::new(trap, Ways::new(host::Vm::end()?))?)
    }

    /// As [`Compartment::new`], with the hypervisor's partition made only when a thread first
    /// needs it ([`Compartment::awake`]). Making one takes the host milliseconds, which another
    /// thread can spend while this one does what needs no partition.
    pub fn resting(trap: SyscallTrap) -> Result<Self, Error> {
        Self::around(HostCompartment::resting(trap, Ways::new(host::Vm::end()?)))
    }

    fn around(host: HostCompartment) -> Result<Self, Error> {
        // SAFETY: the fixed pages live as long as `tables`, which the drop order of the fields
        // releases after the compartment.
        unsafe {
            let tables = &mut host.ways().tables;
            let (at, len) = aarch64::TABLES;
            host.attach(at, tables.fixed(at), len as usize, true)?;
            let at = aarch64::ENTRY_PAGE;
            host.attach(at, tables.fixed(at), aarch64::ENTRY_LEN as usize, false)?;
        }
        Ok(Compartment { host })
    }

    /// Attaches `len` bytes of host memory at `guest`, for the code to use as `access` says.
    /// What was attached there is not any more.
    ///
    /// # Safety
    /// `memory` must start and end on a page of the host's and stay valid until it is released
    /// ([`Compartment::release`]) or the compartment is dropped. Code in the compartment reads
    /// and writes it at any time while it is attached.
    pub unsafe fn attach(
        &self,
        guest: u64,
        memory: *mut u8,
        len: usize,
        access: Access,
    ) -> Result<(), Error> {
        let whole = Memory {
            base: memory,
            len: len as u64,
            write: true,
        };
        // SAFETY: the caller's contract is this method's own.
        unsafe { self.host.attach_part(guest, whole, 0, len as u64, access)? };
        self.host.settle()
    }

    /// Detaches what is attached in `len` bytes from `guest`.
    pub fn detach(&self, guest: u64, len: usize) -> Result<(), Error> {
        self.host.detach_part(guest, len as u64);
        self.host.settle()
    }

    /// Lets go of host memory that nothing is attached from any more. It need not stay valid
    /// after this.
    pub fn release(&self, memory: Memory) -> Result<(), Error> {
        self.host.release(memory)
    }

    /// Asks the thread in `place` (its [`Thread::place`]) to leave the compartment, from any
    /// host thread. If its code runs, [`Thread::run`] returns [`Exit::Stopped`] with the
    /// thread between two instructions, as it would stand before the next one. If the thread
    /// is outside the compartment, its next run returns that at once, so a stop is never
    /// lost; several asked before the thread is told count as one.
    ///
    /// A stop is for the thread that holds the place when it is asked. One asked of a thread
    /// that has ended is forgotten, and so is one for a place no thread ever held.
    pub fn stop(&self, place: usize) -> Result<(), Error> {
        self.host.stop(place)
    }

    /// The most threads a compartment has at a time. A guest process with more threads than
    /// this cannot give each of them a place of its own.
    pub const MAX_THREADS: usize = MAX_THREADS;

    /// Gives the host back what the hypervisor holds for the calling host thread's processor,
    /// unless a thread used it within the last `quiet`, and once every host thread did, what it
    /// holds for the compartment and what the page tables have room for beside their entries.
    /// What is attached stays attached and every thread keeps its registers. The next thread
    /// that runs or is looked at has it made again, so this is for a process that waits for
    /// long: each of its waiting host threads calls it. Returns whether the compartment rests
    /// now and did not before.
    pub fn rest(&self, quiet: std::time::Duration) -> Result<bool, Error> {
        self.host.rest(quiet)
    }

    /// Keeps the compartment from resting until the result goes. One that rests is made again.
    pub fn awake(&self) -> Result<Awake<'_>, Error> {
        self.host.awake().map(Awake)
    }

    /// Whether the compartment rests ([`Compartment::rest`]).
    pub fn rests(&self) -> bool {
        self.host.rests()
    }

    /// How many of the host's virtual processors the compartment has. Each holds memory of the
    /// host's, so there are as many as the threads whose code runs at once need, and not one
    /// for each thread.
    pub fn processors(&self) -> usize {
        self.host.processors()
    }

    /// A thread that starts at `entry` with its stack at `stack` and every other register its
    /// code sees at zero, the floating point and vector registers among them, whatever ran in
    /// its place before. It fails when the compartment already has
    /// [`Compartment::MAX_THREADS`].
    ///
    /// The hypervisor lets only the host thread that made a processor run it, so a thread runs
    /// on the host thread that made it, and cannot be sent to another one.
    pub fn thread(&self, entry: u64, stack: u64) -> Result<Thread<'_>, Error> {
        self.seat()?.thread(entry, stack)
    }

    /// A place for a thread, which takes no processor and no partition: what a thread says of
    /// itself before its registers are set ([`Seat::thread`]). It fails when the compartment
    /// already has [`Compartment::MAX_THREADS`]. The host thread that takes the place is the one
    /// the thread runs on.
    pub fn seat(&self) -> Result<Seat<'_>, Error> {
        Ok(Seat {
            host: self.host.thread()?,
        })
    }
}

/// A thread's place in its compartment, before the thread is put on a processor.
pub struct Seat<'a> {
    host: HostThread<'a>,
}

impl<'a> Seat<'a> {
    /// As [`Thread::place`].
    pub fn place(&self) -> usize {
        self.host.place()
    }

    /// The thread of this place, as [`Compartment::thread`] makes it. This puts it on a
    /// processor, which makes the compartment's partition if it rests.
    pub fn thread(self, entry: u64, stack: u64) -> Result<Thread<'a>, Error> {
        let host = self.host;
        let thread = Thread {
            host,
            stop_owed: false,
        };
        let mut start: Vec<(Reg, u64)> = aarch64::GENERAL.iter().map(|&reg| (reg, 0)).collect();
        start.extend([
            (Reg::Sp, stack),
            (Reg::Pc, entry),
            (Reg::Pstate, aarch64::EL0),
            (Reg::TpidrEl0, 0),
            (Reg::TpidrroEl0, 0),
            (Reg::SctlrEl1, aarch64::SCTLR),
            // No breakpoint and no step: whatever the processor held is another thread's.
            (Reg::MdscrEl1, 0),
        ]);
        start.extend(thread.debug_registers()?.into_iter().map(|reg| (reg, 0)));
        if thread.authenticates()? {
            start.extend(aarch64::KEYS.iter().map(|&reg| (reg, 0)));
        }
        thread.host.set(&start)?;
        let zero = aarch64::Vectors::zero(host::Vm::sve_length()?);
        thread.host.set_area(&zero.records())?;
        Ok(thread)
    }
}

impl Compartment {
    /// The length in bytes of the SVE vector registers each thread's code has, or `None` where
    /// the hypervisor gives a thread no SVE. Every thread of every compartment has the same.
    pub fn vector_length() -> Result<Option<u16>, Error> {
        host::Vm::sve_length()
    }
}

/// A thread of a guest process, which runs in the process's compartment.
pub struct Thread<'a> {
    host: HostThread<'a>,
    // A stop took the thread out after its code raised an exception and before the vector
    // left the compartment for it. The exception was told first, and the stop is told when
    // the thread is run next.
    stop_owed: bool,
}

impl Thread<'_> {
    /// The host's part of the thread, for this package's own tests of a hypervisor.
    #[cfg(test)]
    pub(crate) fn host(&self) -> &HostThread<'_> {
        &self.host
    }

    /// Where in its compartment the thread runs: a number below
    /// [`Compartment::MAX_THREADS`] that no other thread of the compartment has while this
    /// one exists. It is what [`Compartment::stop`] takes.
    pub fn place(&self) -> usize {
        self.host.place()
    }

    /// Runs the thread until it leaves the compartment, and says why it left.
    ///
    /// After [`Exit::Syscall`] the thread stands just behind the call: running it again
    /// continues the code, with whatever [`Thread::set`] put in X0 as the result.
    ///
    /// A stop can take the thread out after its code raised an exception and before the vector
    /// at EL1 left the compartment. The exception is then told first, with the thread where it
    /// put it, and the stop on the next run, before any more code runs.
    pub fn run(&mut self) -> Result<Exit, Error> {
        if self.stop_owed {
            self.stop_owed = false;
            return Ok(Exit::Stopped);
        }
        let left = self.host.run()?;
        self.told(left)
    }

    /// What `left` comes to for the thread's kernel.
    fn told(&mut self, left: Left) -> Result<Exit, Error> {
        match left {
            Left::Vector {
                entry: aarch64::FROM_EL0,
                syndrome,
                address,
            } => Ok(exception(syndrome, address)),
            // An interrupt the compartment never asks for, or an exception at EL1, in the fixed
            // pages: nothing the code did can be told for it.
            Left::Vector { entry, .. } => Ok(Exit::Broken {
                reason: i32::from(entry),
            }),
            Left::Trapped { syndrome } => {
                let at = self.get(&[Reg::Pc])?[0];
                Ok(Exit::Fault {
                    syndrome,
                    address: at,
                })
            }
            // The page tables themselves are not there.
            Left::Memory { syndrome, .. }
                if aarch64::abort(syndrome).is_none_or(|abort| abort.walk) =>
            {
                Ok(Exit::Broken {
                    reason: syndrome as i32,
                })
            }
            Left::Memory {
                address, syndrome, ..
            } => {
                let abort = aarch64::abort(syndrome).expect("an abort");
                Ok(Exit::Memory {
                    address,
                    write: abort.write,
                    execute: abort.execute,
                })
            }
            Left::Stopped { at } if is_vector_entry(at) => {
                // The code's exception came to EL1, and the vector's `hvc` did not run yet: the
                // exception is told now, as the `hvc` would have, and the stop next.
                let entry = ((at - aarch64::VECTORS) / aarch64::ENTRY) as u8;
                let [syndrome, address] = self.get(&[Reg::EsrEl1, Reg::FarEl1])?[..] else {
                    unreachable!("two registers")
                };
                self.set(&[(Reg::Pc, at + 4)])?;
                self.stop_owed = true;
                self.told(Left::Vector {
                    entry,
                    syndrome,
                    address,
                })
            }
            Left::Stopped { .. } => Ok(Exit::Stopped),
            Left::Broken { reason } => Ok(Exit::Broken { reason }),
        }
    }

    /// The values of `registers`, in their order.
    pub fn get(&self, registers: &[Reg]) -> Result<Vec<u64>, Error> {
        self.host.get(registers)
    }

    /// Sets each register to its value.
    pub fn set(&self, registers: &[(Reg, u64)]) -> Result<(), Error> {
        self.host.set(registers)
    }

    /// The breakpoints' and the watchpoints' registers this processor has.
    fn debug_registers(&self) -> Result<Vec<Reg>, Error> {
        let (breakpoints, watchpoints) = self.debug_counts()?;
        let mut registers = Vec::new();
        for number in 0..breakpoints {
            registers.extend([Reg::Bvr(number), Reg::Bcr(number)]);
        }
        for number in 0..watchpoints {
            registers.extend([Reg::Wvr(number), Reg::Wcr(number)]);
        }
        Ok(registers)
    }

    /// How many breakpoints and watchpoints the thread can have.
    pub fn debug_counts(&self) -> Result<(u8, u8), Error> {
        let dfr0 = self.get(&[Reg::IdAa64Dfr0])?[0];
        Ok(aarch64::debug_counts(dfr0))
    }

    /// Whether the processor has pointer authentication, whose keys are then each thread's own.
    fn authenticates(&self) -> Result<bool, Error> {
        let [isar1, isar2] = self.get(&[Reg::IdAa64Isar1, Reg::IdAa64Isar2])?[..] else {
            unreachable!("two registers")
        };
        Ok(aarch64::authenticates(isar1, isar2))
    }

    /// What the processor says of itself, in the order of [`aarch64::IDENTITY`]: the host
    /// processor's own registers, as the code in the compartment reads them at EL1. The guest's
    /// kernel answers its programs' questions about the processor from these, so they see the
    /// computer they run on.
    pub fn identity(&self) -> Result<[u64; aarch64::IDENTITY.len()], Error> {
        let mut identity = [0; aarch64::IDENTITY.len()];
        identity.copy_from_slice(&self.get(&aarch64::IDENTITY)?);
        Ok(identity)
    }

    /// Gives the thread these breakpoints and watchpoints, each an address and its control
    /// register (DBGBCR or DBGWCR), from its next run on. A breakpoint or watchpoint the list
    /// does not reach is off. `false`, with the thread as it was, when they are not ones a
    /// thread of a process may have: more than the processor has, an address outside the
    /// process's, or a control that reaches EL1 or links to another.
    pub fn set_debug(
        &self,
        breakpoints: &[(u64, u64)],
        watchpoints: &[(u64, u64)],
    ) -> Result<bool, Error> {
        let (most_breakpoints, most_watchpoints) = self.debug_counts()?;
        let allowed = breakpoints.len() <= usize::from(most_breakpoints)
            && watchpoints.len() <= usize::from(most_watchpoints)
            && breakpoints
                .iter()
                .all(|&(at, control)| aarch64::breakpoint_allowed(at, control))
            && watchpoints
                .iter()
                .all(|&(at, control)| aarch64::watchpoint_allowed(at, control));
        if !allowed {
            return Ok(false);
        }
        let mut values = Vec::new();
        for number in 0..most_breakpoints {
            let (at, control) = breakpoints
                .get(usize::from(number))
                .copied()
                .unwrap_or((0, 0));
            values.extend([(Reg::Bvr(number), at), (Reg::Bcr(number), control)]);
        }
        for number in 0..most_watchpoints {
            let (at, control) = watchpoints
                .get(usize::from(number))
                .copied()
                .unwrap_or((0, 0));
            values.extend([(Reg::Wvr(number), at), (Reg::Wcr(number), control)]);
        }
        let on = breakpoints
            .iter()
            .chain(watchpoints)
            .any(|&(_, control)| control & 1 != 0);
        let mdscr = self.get(&[Reg::MdscrEl1])?[0] & aarch64::MDSCR_STEP;
        let breakpoints_on = if on { aarch64::MDSCR_BREAKPOINTS } else { 0 };
        values.push((Reg::MdscrEl1, mdscr | breakpoints_on));
        self.set(&values)?;
        Ok(true)
    }

    /// Has the thread raise a step exception after each instruction from its next run on, or
    /// not. The step also needs the SS bit of the state its code returns to ([`Thread::frame`]),
    /// as a kernel sets it for each step.
    pub fn set_step(&self, on: bool) -> Result<(), Error> {
        let mdscr = self.get(&[Reg::MdscrEl1])?[0] & !aarch64::MDSCR_STEP;
        let step = if on { aarch64::MDSCR_STEP } else { 0 };
        self.set(&[(Reg::MdscrEl1, mdscr | step)])
    }

    /// The thread's floating point and vector registers, and its SVE registers where its
    /// processor has them, as the records of a signal's frame ([`aarch64::Vectors::records`]):
    /// what the kernel puts in a signal's frame and shows a debugger.
    pub fn extended(&self) -> Result<Vec<u8>, Error> {
        self.host.area()
    }

    /// Replaces the thread's floating point and vector registers with ones in the form of
    /// [`Thread::extended`], as when a signal's handler returns. `false`, with the thread as it
    /// was, when the area is not one the thread can have ([`aarch64::Vectors::from_records`]): it
    /// comes from the guest process's own memory, so that is the process's error and not the
    /// host's.
    pub fn set_extended(&self, area: &[u8]) -> Result<bool, Error> {
        if aarch64::Vectors::from_records(area, host::Vm::sve_length()?).is_none() {
            return Ok(false);
        }
        self.host.set_area(area)?;
        Ok(true)
    }

    /// Gives the thread the breakpoints and watchpoints of `pairs`, as its kernel keeps them:
    /// each breakpoint's address and control (DBGBVR<n>_EL1, DBGBCR<n>_EL1) for sixteen, then
    /// each watchpoint's (DBGWVR<n>_EL1, DBGWCR<n>_EL1) for sixteen. Those the processor does not
    /// have are to be 0. `false`, with the thread as it was, as for [`Thread::set_debug`].
    pub fn set_debug_pairs(&self, pairs: &[u64; 64]) -> Result<bool, Error> {
        let (breakpoints, watchpoints) = self.debug_counts()?;
        let pair = |at: usize| (pairs[at], pairs[at + 1]);
        let breakpoint = |number: usize| pair(number * 2);
        let watchpoint = |number: usize| pair(32 + number * 2);
        let (breakpoints, watchpoints) = (usize::from(breakpoints), usize::from(watchpoints));
        let mut beyond = (breakpoints..16)
            .map(breakpoint)
            .chain((watchpoints..16).map(watchpoint));
        if beyond.any(|pair| pair != (0, 0)) {
            return Ok(false);
        }
        let breakpoints: Vec<(u64, u64)> = (0..breakpoints).map(breakpoint).collect();
        let watchpoints: Vec<(u64, u64)> = (0..watchpoints).map(watchpoint).collect();
        self.set_debug(&breakpoints, &watchpoints)
    }

    /// Gives the thread the pointer authentication keys its kernel chose, in the order of
    /// [`aarch64::KEYS`], and turns on those of the first four that `enabled` names
    /// ([`aarch64::sctlr_keys`]). It has them from its next run on. `false`, with the thread as
    /// it was, when its processor has no pointer authentication.
    pub fn set_keys(&self, keys: &[u64; aarch64::KEYS.len()], enabled: u64) -> Result<bool, Error> {
        if !self.authenticates()? {
            return Ok(false);
        }
        let mut registers: Vec<(Reg, u64)> = aarch64::KEYS.iter().copied().zip(*keys).collect();
        registers.push((Reg::SctlrEl1, aarch64::sctlr_keys(enabled)));
        self.set(&registers)?;
        Ok(true)
    }

    /// The thread's frame: the registers its code sees, in the order of [`aarch64::FRAME`], as
    /// they are for the code at the point it left the compartment.
    pub fn frame(&self) -> Result<[u64; aarch64::FRAME.len()], Error> {
        let mut registers = aarch64::FRAME.to_vec();
        registers.extend([Reg::ElrEl1, Reg::SpsrEl1]);
        let values = self.get(&registers)?;
        let mut frame = [0; aarch64::FRAME.len()];
        frame.copy_from_slice(&values[..aarch64::FRAME.len()]);
        if is_vector(frame[aarch64::FRAME_PC]) {
            // The thread stands in a vector at EL1: its code goes on where the exception left it.
            let [elr, spsr] = values[aarch64::FRAME.len()..] else {
                unreachable!("two registers")
            };
            frame[aarch64::FRAME_PC] = elr;
            frame[aarch64::FRAME_PSTATE] = spsr;
        }
        Ok(frame)
    }

    /// Makes the thread continue in user code with exactly this frame, wherever it stands. This
    /// is how the kernel starts a thread, returns from a signal handler, or resumes a thread
    /// with registers that a plain return from a system call does not give. The state keeps
    /// only what a process's code may have: the code runs at EL0 with no exception masked.
    /// A state with the single step's bit (SS) steps one instruction, as a kernel that steps a
    /// thread sets it before each run: the step is on in MDSCR_EL1 exactly while it is set,
    /// since a step left on with the bit clear would stop the code before its first instruction.
    pub fn set_frame(&mut self, frame: &[u64; aarch64::FRAME.len()]) -> Result<(), Error> {
        let mut registers: Vec<(Reg, u64)> = aarch64::FRAME
            .iter()
            .zip(frame)
            .map(|(&register, &value)| (register, value))
            .collect();
        let state = frame[aarch64::FRAME_PSTATE] & aarch64::PSTATE_USER;
        registers[aarch64::FRAME_PSTATE].1 = state | aarch64::EL0;
        let mdscr = self.get(&[Reg::MdscrEl1])?[0];
        if (mdscr & aarch64::MDSCR_STEP != 0) != (state & aarch64::PSTATE_SS != 0) {
            registers.push((Reg::MdscrEl1, mdscr ^ aarch64::MDSCR_STEP));
        }
        self.set(&registers)
    }
}

/// What an exception of the code at EL0 is for its kernel, from ESR_EL1 and FAR_EL1.
fn exception(syndrome: u64, address: u64) -> Exit {
    if aarch64::class(syndrome) == aarch64::EC_SVC {
        return Exit::Syscall;
    }
    match aarch64::abort(syndrome) {
        // No entry for the address allows it.
        Some(abort) if (abort.translation || abort.permission) && !abort.walk => Exit::Memory {
            address,
            write: abort.write,
            execute: abort.execute,
        },
        _ => Exit::Fault { syndrome, address },
    }
}

/// Whether `at` is in the vectors, where a thread stands at EL1 for its code's exception.
fn is_vector(at: u64) -> bool {
    (aarch64::VECTORS..aarch64::VECTORS + aarch64::ENTRIES * aarch64::ENTRY).contains(&at)
}

/// Whether `at` is the first instruction of a vector: the processor took the code's exception,
/// and the vector did not leave the compartment for it yet.
fn is_vector_entry(at: u64) -> bool {
    is_vector(at) && (at - aarch64::VECTORS) % aarch64::ENTRY == 0
}

/// Host memory, zeroed, for attaching to a compartment: it starts and ends on a page of the
/// host's, which is all the hypervisor attaches.
pub struct Pages {
    start: *mut u8,
    layout: std::alloc::Layout,
}

impl Pages {
    /// `len` bytes, rounded up to whole pages of the host's.
    pub fn new(len: usize) -> Self {
        let page = <host::Vm as Hypervisor>::GRAIN as usize;
        let len = len.div_ceil(page).max(1) * page;
        let layout = std::alloc::Layout::from_size_align(len, page).expect("a page aligned layout");
        // SAFETY: the layout has a size above zero.
        let start = unsafe { std::alloc::alloc_zeroed(layout) };
        if start.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Pages { start, layout }
    }

    pub fn len(&self) -> usize {
        self.layout.size()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the allocation is `len` bytes and initialised (zeroed).
        unsafe { std::slice::from_raw_parts(self.start, self.layout.size()) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and `self` is borrowed for writing.
        unsafe { std::slice::from_raw_parts_mut(self.start, self.layout.size()) }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: `start` came from `alloc_zeroed` with this layout.
        unsafe { std::alloc::dealloc(self.start, self.layout) }
    }
}

// SAFETY: the memory is owned and has no thread affinity.
unsafe impl Send for Pages {}
// SAFETY: a shared reference only reads the memory, as a shared slice does.
unsafe impl Sync for Pages {}

impl dsx_memory::Attach for Compartment {
    type Error = Error;

    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Error> {
        // SAFETY: the caller's contract is this method's own.
        unsafe { self.host.attach_part(guest, memory, at, len, access) }
    }

    fn detach(&self, guest: u64, len: u64) -> Result<(), Error> {
        self.host.detach_part(guest, len);
        Ok(())
    }

    fn settle(&self) -> Result<(), Error> {
        self.host.settle()
    }

    fn release(&self, memory: Memory) -> Result<(), Error> {
        Compartment::release(self, memory)
    }
}
