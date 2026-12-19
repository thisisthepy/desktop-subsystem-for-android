//! A compartment: the place one guest process's code runs, the memory attached to it, and the
//! threads that run in it.
//!
//! The compartment holds no kernel and no part of the guest's system. It is an address space
//! that starts empty; the host attaches the process's memory to it at the addresses the guest's
//! kernel chose, and a thread runs the process's own code there until something needs the
//! kernel: a system call, a touch of memory that is not attached, a fault. Then the thread
//! leaves the compartment and [`Thread::run`] returns what happened.

use crate::blocks::{Blocks, BLOCK};
use crate::extended::{self, Layout};
use crate::tables::Tables;
use crate::x86_64::{self, Reg, Value};
pub use dsx_memory::{Access, Memory};
use std::sync::{MutexGuard, OnceLock};

#[cfg(windows)]
#[path = "compartment.mingw.rs"]
mod host;

use crate::partition::{Hypervisor, Left};

/// The host's part of a compartment, and of a thread: what its hypervisor holds.
type HostCompartment = crate::partition::Compartment<host::Partition>;
type HostThread<'a> = crate::partition::Thread<'a, host::Partition>;

/// Keeps a compartment from resting ([`Compartment::awake`]).
pub struct Awake<'a>(#[allow(dead_code)] crate::partition::Awake<'a, host::Partition>);

/// The most threads a compartment has at a time: the places a line of stops has marks for.
pub(crate) const MAX_THREADS: usize = crate::stop::PLACES;

/// The values `cpuid` gives a host program on the processor this runs on: eax, ebx, ecx and
/// edx. A compartment's code gets these, as the host's own programs do.
pub(crate) fn host_cpuid(leaf: u32, subleaf: u32) -> [u32; 4] {
    let host = core::arch::x86_64::__cpuid_count(leaf, subleaf);
    [host.eax, host.ebx, host.ecx, host.edx]
}

/// The bits of DR7 a thread's breakpoints use: each one's local and global switch, the two
/// that make data breakpoints exact, and each one's kind and length.
const DR7_ALLOWED: u64 = 0xFFFF_03FF;

/// How a `syscall` instruction leaves the compartment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyscallTrap {
    /// The processor takes the instruction and enters the two-instruction target in ring 0,
    /// whose `hlt` leaves the compartment. The thread returns through `sysretq`.
    Target,
    /// The instruction is left undefined, and the invalid opcode exception it raises leaves the
    /// compartment. The host steps over the instruction itself.
    Undefined,
}

/// Why a thread left its compartment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The code made a system call. Its number and arguments are in the thread's registers.
    Syscall,
    /// The code touched an address in a way the memory attached there does not allow, or where
    /// nothing is attached.
    Memory {
        address: u64,
        write: bool,
        execute: bool,
    },
    /// The processor raised an exception: a division by zero, an instruction it does not have,
    /// a breakpoint (the thread then stands behind it, as a handler finds it). The compartment
    /// has no handlers of its own, so every exception leaves it and the guest's kernel decides
    /// what the process gets for it.
    Fault { vector: u8 },
    /// The host asked the thread to stop running, with [`Compartment::stop`].
    Stopped,
    /// The compartment cannot run any further, for a reason the host's hypervisor gives as its
    /// own code: the processor's state is not one it can run, or the code did something a
    /// compartment has no answer to.
    Broken { reason: i32 },
}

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

/// Where the room for the process's memory ends: what every processor of this computer can
/// address, and no more than 4 TiB.
fn end() -> u64 {
    // Leaf 0x8000_0008 says in its low byte how many bits a physical address has.
    let bits = core::arch::x86_64::__cpuid(0x8000_0008).eax & 0xFF;
    1 << bits.clamp(36, 42)
}

/// The ways from the process's addresses to its memory.
pub(crate) struct Ways {
    pub(crate) tables: Tables,
    blocks: Blocks,
    /// A processor may remember a way that is not there any more.
    stale: bool,
    /// Entries that are out of the tables while a thread finds which of them it used.
    hidden: Vec<(u64, u64)>,
}

impl Ways {
    /// Has the hidden entries be there again. A thread that did not use them yet hides them
    /// once more.
    fn show(&mut self) {
        for (guest, entry) in self.hidden.drain(..) {
            self.tables.show(guest, entry);
        }
    }
}

/// One guest process's isolation compartment.
pub struct Compartment {
    host: HostCompartment,
    trap: SyscallTrap,
    layout: Layout,
    // The parts the hypervisor keeps in a thread's extended state: the second word of the
    // area's header, which is the same for every thread.
    blank: OnceLock<Vec<u8>>,
}

impl Compartment {
    /// Whether this computer can make compartments at all: its hypervisor is on and gives
    /// programs the interface.
    pub fn available() -> bool {
        host::Partition::available()
    }

    /// An empty compartment whose threads leave it at a `syscall` the way `trap` says.
    ///
    /// A host process holds one compartment at a time: each guest process is a host process
    /// of its own. Windows refuses memory for a second one in the same process (measured on
    /// Windows 11 build 26300: the first attach fails with 0xC0370008).
    pub fn new(trap: SyscallTrap) -> Result<Self, Error> {
        let host = HostCompartment::new(
            trap,
            Ways {
                tables: Tables::new(),
                blocks: Blocks::new(x86_64::TABLES_END, end()),
                stale: false,
                hidden: Vec::new(),
            },
        )?;
        // SAFETY: the fixed pages live as long as `tables`, which the drop order of the fields
        // releases after the compartment.
        unsafe {
            let tables = &mut host.ways().tables;
            let (at, len) = x86_64::TABLES;
            host.attach(at, tables.fixed(at), len as usize, true)?;
            let at = x86_64::ENTRY_PAGE;
            host.attach(at, tables.fixed(at), x86_64::PAGE as usize, false)?;
        }
        Ok(Compartment {
            host,
            trap,
            layout: Layout::of_this_processor(),
            blank: OnceLock::new(),
        })
    }

    /// Attaches `len` bytes of host memory at `guest`, for the code to use as `access` says.
    /// What was attached there is not any more.
    ///
    /// # Safety
    /// `memory` must be page aligned and stay valid until it is released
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
        self.attach_part(guest, whole, 0, len as u64, access)?;
        self.settle()
    }

    /// Attaches the `len` bytes at `at` of `memory` at `guest`. What was attached there is not
    /// any more; a thread may reach it until [`Compartment::settle`].
    ///
    /// # Safety
    /// As [`Compartment::attach`], for the whole of `memory`.
    unsafe fn attach_part(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Error> {
        debug_assert!(guest + len <= x86_64::USER_END && at + len <= memory.len);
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
                self.host
                    .attach(place, start, whole as usize, memory.write)?;
            }
            let first = place + within;
            let table = |at, table, len| {
                if at + len as u64 > x86_64::TABLES_END {
                    return Err(FULL);
                }
                // SAFETY: a table's memory lives as long as `tables`, as the fixed pages do, or
                // until a rest, after which the host is told of the new one.
                unsafe { self.host.attach(at, table, len, true) }
            };
            let mut kept = 0;
            tables.put(
                guest + done,
                here / x86_64::PAGE,
                |page| x86_64::page_entry(first + page * x86_64::PAGE, access),
                table,
                |before, now| {
                    *stale |= x86_64::takes_away(before, now);
                    kept += u64::from(x86_64::leads_to(before) == x86_64::leads_to(now));
                },
            )?;
            // Pages that were there already, with another access, were taken up then.
            if kept * x86_64::PAGE < here {
                self.host.fill(first, here, access.write);
            }
            done += here;
        }
        Ok(())
    }

    fn ways(&self) -> MutexGuard<'_, Ways> {
        self.host.ways()
    }

    /// Detaches what is attached in `len` bytes from `guest`.
    pub fn detach(&self, guest: u64, len: usize) -> Result<(), Error> {
        self.detach_part(guest, len as u64);
        self.settle()
    }

    fn detach_part(&self, guest: u64, len: u64) {
        let mut ways = self.ways();
        ways.show();
        let Ways { tables, stale, .. } = &mut *ways;
        tables.take(guest, guest + len, |_| *stale = true);
    }

    /// Returns once no thread reaches what was detached or replaced before. One that runs its
    /// code is taken out for it, and goes on.
    fn settle(&self) -> Result<(), Error> {
        let mut ways = self.ways();
        if std::mem::take(&mut ways.stale) {
            self.host.forget_ways()?;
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
            self.host.detach(place, len)?;
            // Its place is another's only after the processors forgot it.
            ways.stale = true;
        }
        Ok(())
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

    /// Gives the host back what the hypervisor holds for the compartment and what the page
    /// tables have room for beside their entries, unless a thread used
    /// it within the last `quiet`. What is attached stays attached and every thread keeps its
    /// registers. The next thread that runs or is looked at has it all made again, which takes
    /// about 10 ms, so this is for a process that waits for long. Returns whether the
    /// compartment rests now and did not before.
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
    pub fn thread(&self, entry: u64, stack: u64) -> Result<Thread<'_>, Error> {
        let host = self.host.thread()?;
        // A thread's area with nothing in it, as long as the hypervisor's own: the first
        // thread's, cleared. Every thread of the compartment has the same layout.
        let blank = match self.blank.get() {
            Some(blank) => blank,
            None => {
                let mut area = host.area()?;
                assert!(extended::clear(&mut area), "an area has its header");
                self.blank.get_or_init(|| area)
            }
        };
        let (_, held) = extended::header(blank).expect("an area has its header");
        let thread = Thread {
            host,
            compartment: self,
            features: held & extended::USER,
            trap: self.trap,
            in_target: false,
            stop_owed: false,
            debug_status: 0,
        };
        thread.host.set_area(blank).inspect_err(|_| {
            eprintln!(
                "the hypervisor refused a new thread's extended state: {}",
                extended::described(blank)
            );
        })?;
        let start = x86_64::user_start(
            entry,
            stack,
            self.trap == SyscallTrap::Target,
            thread.features,
        );
        // No breakpoint either: whatever the processor held is another thread's.
        let cleared: Vec<(Reg, Value)> = x86_64::FRAME
            .iter()
            .chain(&x86_64::DEBUG)
            .filter(|register| !start.iter().any(|(set, _)| set == *register))
            .map(|&register| {
                let value = if register == Reg::Dr7 {
                    x86_64::DR7_FIXED
                } else {
                    0
                };
                (register, Value::Word(value))
            })
            .collect();
        thread.set(&start)?;
        thread.set(&cleared)?;
        Ok(thread)
    }
}

/// A thread of a guest process, which runs in the process's compartment.
pub struct Thread<'a> {
    host: HostThread<'a>,
    compartment: &'a Compartment,
    // The parts of the extended state the thread's code may use: its XCR0.
    features: u64,
    trap: SyscallTrap,
    // The thread stands inside the system call target, in ring 0, with the caller's
    // instruction pointer in rcx and its flags in r11, as `syscall` left them.
    in_target: bool,
    // A stop took the thread out before the target's `hlt` did. The call was told first, and
    // the stop is told when the thread is run next.
    stop_owed: bool,
    // What the processor said of the thread's last debug exception, as the bits of DR6.
    debug_status: u64,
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
    /// continues the code, with whatever [`Thread::set`] put in its registers as the result.
    ///
    /// A stop can take the thread out inside the system call target, where it stands in
    /// ring 0 for two instructions. The thread is then where the call put it: behind the
    /// call, for [`Thread::frame`] and for the next run alike. If the target's first
    /// instruction had not run yet, the call itself is not told yet, so it is told first
    /// ([`Exit::Syscall`]) and the stop on the next run, before any more code runs.
    pub fn run(&mut self) -> Result<Exit, Error> {
        if self.stop_owed {
            self.stop_owed = false;
            return Ok(Exit::Stopped);
        }
        self.in_target = false;
        match self.run_code()? {
            Left::Halted { at }
                if self.trap == SyscallTrap::Target && at == x86_64::SYSCALL_RETURN =>
            {
                self.in_target = true;
                Ok(Exit::Syscall)
            }
            Left::Halted { .. } => Ok(Exit::Fault { vector: 13 }),
            Left::Exception {
                vector: 6,
                at,
                instruction,
                ..
            } if self.trap == SyscallTrap::Undefined
                && instruction == x86_64::SYSCALL_INSTRUCTION =>
            {
                // The processor did not take the instruction, so the host does what it would
                // have done to the registers the kernel reads and steps over it. The resume
                // flag is the exception's, which the code never sees.
                let flags = self.get(&[Reg::Rflags])?[0] & !x86_64::RESUME_FLAG;
                let next = at + x86_64::SYSCALL_INSTRUCTION.len() as u64;
                self.set(&[
                    (Reg::Rcx, Value::Word(next)),
                    (Reg::R11, Value::Word(flags)),
                    (Reg::Rflags, Value::Word(flags)),
                    (Reg::Rip, Value::Word(next)),
                ])?;
                Ok(Exit::Syscall)
            }
            // A page fault: no entry for the address allows it. The error code says what the
            // code was doing.
            Left::Exception {
                vector: 14,
                code,
                address,
                ..
            } => Ok(Exit::Memory {
                address,
                write: code & 0x2 != 0,
                execute: code & 0x10 != 0,
            }),
            // The hypervisor leaves the thread at a breakpoint's instruction, where running it
            // again would only meet it again. The processor puts a handler behind it.
            Left::Exception {
                vector: 3,
                at,
                instruction,
                ..
            } => {
                let length = if instruction[0] == x86_64::BREAKPOINT {
                    1
                } else {
                    2
                };
                self.set(&[(Reg::Rip, Value::Word(at + length))])?;
                Ok(Exit::Fault { vector: 3 })
            }
            // A debug exception: the hypervisor says why in DR6's form, which the thread's
            // kernel needs to tell a breakpoint from a step.
            Left::Exception {
                vector: 1, address, ..
            } => {
                self.debug_status = self.debug_cause(address)?;
                Ok(Exit::Fault { vector: 1 })
            }
            Left::Exception { vector, .. } => Ok(Exit::Fault { vector }),
            Left::Stopped { at }
                if self.trap == SyscallTrap::Target && at == x86_64::SYSCALL_RETURN =>
            {
                self.in_target = true;
                Ok(Exit::Stopped)
            }
            Left::Stopped { at }
                if self.trap == SyscallTrap::Target && at == x86_64::SYSCALL_ENTRY =>
            {
                // What the `hlt` would have done: the thread stands behind it.
                self.set(&[(Reg::Rip, Value::Word(x86_64::SYSCALL_RETURN))])?;
                self.in_target = true;
                self.stop_owed = true;
                Ok(Exit::Syscall)
            }
            Left::Stopped { .. } => Ok(Exit::Stopped),
            // The tables themselves are not there.
            Left::Memory { reason, .. } | Left::Broken { reason } => Ok(Exit::Broken { reason }),
        }
    }

    /// Runs the thread until it leaves for a reason the kernel can be told.
    ///
    /// Where the host has no memory for a page the code reached for, the kernel is to know
    /// which address of the process's that was. More than one may lead to the page, and AMD's
    /// processors do not say which the code used. So the instruction runs again with no entry
    /// that leads to the page, for which every processor says the address.
    fn run_code(&mut self) -> Result<Left, Error> {
        let mut hid = false;
        let left = loop {
            match self.host.run() {
                Ok(Left::Memory { at, .. }) if at >= x86_64::TABLES_END => {
                    let mut ways = self.compartment.ways();
                    let hidden = ways.tables.hide(at);
                    ways.hidden.extend(hidden);
                    hid = true;
                    self.compartment.host.forget_ways()?;
                }
                left => break left,
            }
        };
        if hid {
            self.compartment.ways().show();
        }
        left
    }

    /// The values of `registers`, in their order.
    pub fn get(&self, registers: &[Reg]) -> Result<Vec<u64>, Error> {
        self.host.get(registers)
    }

    /// Sets each register to its value.
    pub fn set(&self, registers: &[(Reg, Value)]) -> Result<(), Error> {
        self.host.set(registers)
    }

    /// What the processor said of the thread's last debug exception ([`Exit::Fault`] with
    /// vector 1), as the bits of DR6 among [`x86_64::DR6_CAUSES`]: B0 to B3 for the breakpoint
    /// the code met, BS for one instruction run with the trap flag.
    pub fn debug_status(&self) -> u64 {
        self.debug_status
    }

    /// Gives the thread the debug registers DR0 to DR3 and DR7, in the order of
    /// [`x86_64::DEBUG`], from its next run on. `false`, with the thread as it was, when they are
    /// not ones a thread of a process may have: an address outside the process's, or a bit of
    /// DR7 that is not a breakpoint's.
    pub fn set_debug(&self, registers: [u64; 5]) -> Result<bool, Error> {
        let [addresses @ .., control] = registers;
        if addresses.iter().any(|&at| at >= x86_64::USER_END) || control & !DR7_ALLOWED != 0 {
            return Ok(false);
        }
        let [dr0, dr1, dr2, dr3] = addresses;
        let words = [dr0, dr1, dr2, dr3, control | x86_64::DR7_FIXED];
        let values: Vec<(Reg, Value)> = x86_64::DEBUG
            .iter()
            .zip(words)
            .map(|(&register, value)| (register, Value::Word(value)))
            .collect();
        self.set(&values)?;
        Ok(true)
    }

    /// Why the debug exception came, from what the hypervisor said of it. A hypervisor that
    /// said nothing has it in DR6 itself, which is then made ready for the next one.
    fn debug_cause(&self, said: u64) -> Result<u64, Error> {
        if said & x86_64::DR6_CAUSES != 0 {
            return Ok(said & x86_64::DR6_CAUSES);
        }
        let status = self.get(&[Reg::Dr6])?[0];
        self.set(&[(Reg::Dr6, Value::Word(x86_64::DR6_FIXED))])?;
        Ok(status & x86_64::DR6_CAUSES)
    }

    /// The parts of the extended state the thread's code may use, as the bits of XCR0: the
    /// ones among [`extended::USER`] that the host's hypervisor keeps for a thread.
    pub fn features(&self) -> u64 {
        self.features
    }

    /// The thread's extended state: its floating point and vector registers, as an XSAVE area
    /// in the standard form with the parts [`Thread::features`] names. It is what the kernel
    /// puts in a signal's frame and shows a debugger.
    pub fn extended(&self) -> Result<Vec<u8>, Error> {
        let area = self.host.area()?;
        Ok(self
            .compartment
            .layout
            .to_standard(&area, self.features)
            .expect("the hypervisor's area is a whole compacted one"))
    }

    /// Replaces the thread's extended state with a standard XSAVE area, as when a signal's
    /// handler returns. A part the area says holds no values becomes what a processor starts
    /// with.
    ///
    /// `false`, with the thread as it was, when the area is not one the thread can take. The
    /// area comes from the guest process's own memory, so that is the process's error and not
    /// the host's: the area is too short, it names a part outside [`Thread::features`], or it
    /// sets a bit of MXCSR the processor does not know.
    pub fn set_extended(&self, standard: &[u8]) -> Result<bool, Error> {
        let mut area = self.host.area()?;
        // The processor's own word for the bits of MXCSR it knows, beside MXCSR.
        let mxcsr_mask = u32::from_le_bytes(area[28..32].try_into().expect("four bytes"));
        if !self
            .compartment
            .layout
            .into_compacted(standard, self.features, mxcsr_mask, &mut area)
        {
            return Ok(false);
        }
        self.host.set_area(&area).inspect_err(|_| {
            // What a hypervisor takes differs between processors, and the error alone does
            // not say which part of the area it refused.
            eprintln!(
                "the hypervisor refused a thread's extended state: {}",
                extended::described(&area)
            );
        })?;
        Ok(true)
    }

    /// The thread's frame: the registers its code sees, in the order of [`x86_64::FRAME`], as
    /// they are for the code at the point it left the compartment.
    pub fn frame(&self) -> Result<[u64; x86_64::FRAME.len()], Error> {
        let mut frame = [0; x86_64::FRAME.len()];
        frame.copy_from_slice(&self.get(&x86_64::FRAME)?);
        if self.in_target {
            // `syscall` moved the caller's instruction pointer to rcx and its flags to r11.
            frame[x86_64::FRAME_RIP] = frame[1];
            frame[x86_64::FRAME_RFLAGS] = frame[11];
        }
        Ok(frame)
    }

    /// Makes the thread continue in user code with exactly this frame, wherever it stands.
    /// This is how the kernel starts a thread, returns from a signal handler, or resumes a
    /// thread with registers that a plain return from a system call cannot give (`sysretq`
    /// always overwrites rcx and r11).
    pub fn set_frame(&mut self, frame: &[u64; x86_64::FRAME.len()]) -> Result<(), Error> {
        let mut registers: Vec<(Reg, Value)> = x86_64::FRAME
            .iter()
            .zip(frame)
            .map(|(&register, &value)| (register, Value::Word(value)))
            .collect();
        // The thread may stand in the target, in ring 0: the user selectors take it out.
        registers.extend(
            x86_64::user_start(0, 0, self.trap == SyscallTrap::Target, self.features)
                .into_iter()
                .filter(|(register, _)| matches!(register, Reg::Cs | Reg::Ss)),
        );
        self.set(&registers)?;
        self.in_target = false;
        Ok(())
    }
}

/// Page aligned host memory, zeroed, for attaching to a compartment.
pub struct Pages {
    start: *mut u8,
    layout: std::alloc::Layout,
}

impl Pages {
    /// `len` bytes, rounded up to whole pages.
    pub fn new(len: usize) -> Self {
        let page = x86_64::PAGE as usize;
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
        unsafe { self.attach_part(guest, memory, at, len, access) }
    }

    fn detach(&self, guest: u64, len: u64) -> Result<(), Error> {
        self.detach_part(guest, len);
        Ok(())
    }

    fn settle(&self) -> Result<(), Error> {
        Compartment::settle(self)
    }

    fn release(&self, memory: Memory) -> Result<(), Error> {
        Compartment::release(self, memory)
    }
}
