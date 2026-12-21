//! The address spaces of a guest's processes, as the kernel's host keeps them.
//!
//! The kernel keeps every process's page tables, and no processor reads them. Each address
//! space the kernel makes has a counterpart on the host that holds what is attached for the
//! processes that live in it, and the kernel tells the host of every page that appears,
//! changes or goes. The code of a process runs on the host too: the kernel asks the host to
//! run a thread of a space and hears why the thread left its code. [`Spaces`] is what a host
//! answers those calls with.

use crate::owners::Owners;
use dsx_memory::{Access, Pool};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

/// What the kernel's host does for the address spaces of the guest's processes. The kernel
/// calls it from its own thread, with a space named by the number [`Spaces::open`] gave.
pub trait Spaces: Sync {
    /// The kernel is about to start, with `memory` as its physical memory. What the kernel
    /// later calls a place in its memory is a byte of this pool.
    fn begin(&self, memory: &Arc<Pool>);

    /// The addresses a guest process has on this host, from the first to the one after the
    /// last: what its compartments give. The kernel hands out nothing outside them.
    fn addresses(&self) -> (u64, u64);

    /// A new, empty address space. `None` when the host cannot hold another, which the
    /// kernel reports to whoever asked for the process as being out of memory.
    ///
    /// The kernel gives the space `queue_pages` zeroed pages of its memory from `queue_at`,
    /// which are the host's to use until the space is closed.
    fn open(&self, queue_at: u64, queue_pages: u64) -> Option<u64>;

    /// Where the bytes of each page of the kernel's memory are, on a host that puts some into
    /// the memory of the process that uses them. `None` when all stay in the kernel's.
    fn owners(&self) -> Option<&Owners> {
        None
    }

    /// The kernel is about to touch what is in the page at `at` of its memory. When this
    /// returns, the bytes are there, and they stay there. `thread` waits for the kernel just now
    /// and no other processor runs it, so the host may have it do what is to be done.
    fn bring(&self, _at: u64, _thread: Option<u64>) {}

    /// Reads (`write` false) or writes `len` bytes at `bytes` from byte `at` of the kernel's
    /// memory, inside one page, where the page's bytes are: in the memory of the process that
    /// alone uses it. `false` when the host did not: the page is not such a page, or cannot be
    /// reached there now, and the kernel brings it ([`Spaces::bring`]) and does it itself.
    ///
    /// # Safety
    ///
    /// `bytes` is valid for `len` bytes, for reading or for writing as `write` says.
    unsafe fn own_bytes(&self, _at: u64, _bytes: *mut u8, _len: u64, _write: bool) -> bool {
        false
    }

    /// Puts a copy of the page at `from` of the kernel's memory into the page at `to`, which the
    /// kernel just took for the process of `thread` alone: in that process's memory, so `to`
    /// is its own from here on. `false` when the host did not, and the kernel copies the page
    /// itself.
    fn own_copy(&self, _to: u64, _from: u64, _thread: u64) -> bool {
        false
    }

    /// As [`Spaces::own_copy`], for the space `space` (one the kernel calls 1 and up, less 1):
    /// one whose process does not run now, as the child of a fork. A space with no process yet
    /// has the copy made in the kernel's memory, and taken into its process's memory when that
    /// starts.
    fn own_copy_for(&self, _to: u64, _from: u64, _space: u64) -> bool {
        false
    }

    /// As [`Spaces::own_copy`], for the process whose own page `from` is: the kernel moves the
    /// page to `to` (as it does to put pages together), and the copy stays in that process's
    /// memory. `false` when `from` is not a process's own page, or the host did not.
    fn own_copy_beside(&self, _to: u64, _from: u64) -> bool {
        false
    }

    /// Moves the page at `at` of the kernel's memory, which the process of `space` alone maps,
    /// at `guest`, into that process's memory, where it is its own from then on: the kernel had
    /// the bytes brought to use them, and is done. `false` when the host did not, and the page
    /// stays the kernel's.
    fn own_home(&self, _at: u64, _space: u64, _guest: u64) -> bool {
        false
    }

    /// The piece of the kernel's memory at `at` holds pages of the space `space` alone, which
    /// only its process and the kernel map, or with `None` does not any more. The host counts
    /// such a piece as that process's own memory while no other process was given it.
    fn own_piece(&self, _at: u64, _space: Option<u64>) {}

    /// Has `thread`, which waits in the kernel, do a futex's atomic operation on the word at
    /// `address` of its process, where the word is ([`WORD_CMPXCHG`] or a `FUTEX_OP_*` with
    /// `operand`), and returns what the word held before. `None` when it did not, and the kernel
    /// does it in its own memory.
    fn user_word(
        &self,
        _thread: u64,
        _address: u64,
        _op: u32,
        _operand: u32,
        _expected: u32,
    ) -> Option<u32> {
        None
    }

    /// A socket of the host's, for TCP or for UDP (`datagrams`), that the process of `thread`
    /// made: to the host, what is done with it is done by that process. `thread` waits for the
    /// kernel. The handle is this process's own, and the caller's to close. A guest process may
    /// have given any handle that it has.
    fn socket(&self, _thread: u64, _ipv6: bool, _datagrams: bool) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// A handle of the host's for echo requests of ICMP, for IPv6 or for IPv4, that the process
    /// of `thread` opened: to the host, what is sent with it is sent by that process. `thread`
    /// waits for the kernel. The handle is this process's own, and the caller's to close.
    fn echoes(&self, _thread: u64, _ipv6: bool) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The process of `thread` answers the names that a program of the guest asks for, with the
    /// host's resolver: to the host it is that process that asks. Returns one end of a pipe, this
    /// process's own and the caller's to close, which a DNS message goes over behind its length in
    /// two bytes, and each answer back so. With `datagrams`, an answer is one that the program takes
    /// in a datagram. `thread` may be any thread, also one that runs.
    fn names(&self, _thread: u64, _datagrams: bool) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The process of `thread` finds the way for a program of the guest that speaks to a proxy, as
    /// the host has it for each destination: it is the process that the host sees go there.
    /// Returns one end of a pipe, this process's own and the caller's to close, and what has a
    /// socket that the process gives over it be this process's ([`crate::links::Links::through`]).
    /// `thread` may be any thread, also one that runs.
    fn proxy(&self, _thread: u64) -> std::io::Result<(usize, crate::links::Fetch)> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The `pages` pages from `at` are free: no space has them, and their bytes are lost.
    fn drop_pages(&self, _at: u64, _pages: u64) {}

    /// The pieces of the kernel's memory at these places, each with its number
    /// ([`dsx_memory::Pool::piece`]), are gone: every page of them was free. A process that was
    /// given one lets go of it.
    fn pieces_gone(&self, _gone: &[(u64, u64)]) {}

    /// The kernel has no use for the space any more. Nothing of it is named again. With
    /// `shared`, another space may have pages that this one had, and the bytes of those are
    /// brought into the kernel's memory first.
    fn close(&self, space: u64, shared: bool);

    /// `pages` pages of the kernel's physical memory from byte `at` appear at the address
    /// `guest`, replacing whatever was there, for the process to use as `access` says.
    fn map(&self, space: u64, guest: u64, pages: u64, at: u64, access: Access);

    /// Nothing is at `guest` for `pages` pages any more.
    fn unmap(&self, space: u64, guest: u64, pages: u64);

    /// The kernel took pages away from the space, or some of what a process may do with them,
    /// and needs it to be so now: it uses the pages for something else next. When this
    /// returns, every change before it holds for every thread of the space, also for one
    /// whose code runs on another processor. Without this call such a thread has the changes
    /// when it next leaves its code.
    fn settle(&self, space: u64);

    /// The host is about to let go of a file whose pages it showed the kernel: the one with the
    /// handle `file` in this process ([`Pool::file_at`]). No space has a page of it any more,
    /// and when this returns no guest process holds it, whether its threads run or not: the
    /// host shortens no file that a process holds.
    fn forget_file(&self, file: u32);

    /// The process whose only thread is `thread` leaves the space `from` for `to`, in which
    /// nothing has run: it runs another program. The host may go on with what it has for the
    /// process instead of making it anew. Nothing of `from` is in `to`, and the kernel closes
    /// `from` and the thread as it does in any case.
    fn pass(&self, _from: u64, _to: u64, _thread: u64) {}

    /// A new thread to run code in `space`. `None` when the host cannot run one, which ends
    /// the process that asked.
    fn thread_open(&self, space: u64) -> Option<u64>;

    /// The kernel has no use for the thread any more.
    fn thread_close(&self, thread: u64);

    /// Runs the thread's code until it needs the kernel, and says why it left. With `set`
    /// the thread runs on with exactly `registers`; without, as it stands, and if it left
    /// for a system call, with `registers[AX]` as the call's result.
    ///
    /// When it leaves for a system call, the host writes the number at [`ORIG_AX`], the
    /// arguments ([`ARGUMENTS`]) and where the thread goes on ([`IP`]), and nothing else.
    ///
    /// `processor` is the kernel's processor that runs the thread: each runs one thread at
    /// a time, from its own thread of the host process, and several may run at once.
    ///
    /// It returns [`Left::Interrupt`] when an interrupt waits for that processor. `waiting`
    /// is its word of waiting interrupts: the host reads it once it is ready to hear
    /// [`Spaces::interrupt`] for this processor, and does not run the code if it is not 0.
    /// One that arrives later comes through `interrupt`.
    fn run(
        &self,
        processor: usize,
        thread: u64,
        registers: &mut Registers,
        set: bool,
        waiting: &AtomicU64,
    ) -> Left;

    /// An interrupt waits for the kernel's `processor` now. If a thread's code runs on it,
    /// the host takes the thread out of it, and its `run` returns [`Left::Interrupt`]. Called
    /// from a thread of the host that is not that processor's.
    fn interrupt(&self, processor: usize);

    /// The kernel's task `task` is about to wait for `thread`, whose `run` said [`Left::Away`].
    /// [`Waited::Asked`] when the thread has asked for something already (or is gone): the task
    /// runs it again at once. Otherwise the host keeps `task` in mind, and once the thread asks
    /// it calls what [`Spaces::on_wake`] gave and has [`Spaces::woken`] give `task` once:
    /// [`Waited::Kept`] for a task it keeps now, [`Waited::Held`] for one it kept already.
    fn wait(&self, _thread: u64, _task: u64) -> Waited {
        Waited::Asked
    }

    /// The kernel wants `thread`, which is away, back before it asks by itself: the host takes
    /// it out of its code, or out of a call the host's kernel makes for it, and it asks then.
    fn take(&self, _thread: u64) {}

    /// The tasks whose threads asked since the kernel last called, as many as fit in `tasks`.
    /// How many; those left over come with the next call.
    fn woken(&self, _tasks: &mut [u64]) -> usize {
        0
    }

    /// What the host calls once a task waits no more ([`Spaces::wait`]): it has the kernel ask
    /// [`Spaces::woken`] which. Called once, before any thread runs.
    fn on_wake(&self, _wake: Box<dyn Fn() + Send + Sync>) {}

    /// Writes all the thread's registers: every one but [`ORIG_AX`], [`CS`] and [`SS`], which
    /// are the kernel's to say. `false` when the thread is gone.
    fn registers(&self, thread: u64, registers: &mut Registers) -> bool;

    /// Writes the thread's extended state (its floating point and vector registers, as an
    /// XSAVE area in the standard form) into the kernel's memory at offset `at`, where
    /// `capacity` bytes are free for it. Returns the area's length and the parts it has, as
    /// the bits of XCR0. `None` when the thread is gone or the area does not fit.
    fn extended(&self, thread: u64, at: u64, capacity: u64) -> Option<(u64, u64)>;

    /// Replaces the thread's extended state with the `len` bytes of a standard XSAVE area in
    /// the kernel's memory at offset `at`. `false`, with the thread as it was, when the
    /// thread is gone or the area is not one it can have.
    fn set_extended(&self, thread: u64, at: u64, len: u64) -> bool;

    /// Gives the thread the debug registers `registers` ([`DEBUG_WORDS`]): on x86-64 DR0 to
    /// DR3, then DR7; on ARM64 each breakpoint's value and control register for sixteen, then
    /// each watchpoint's, in pairs. It has them from its next run on. `false`, with the thread
    /// as it was, when the thread is gone or its processor does not take them.
    fn set_debug(&self, _thread: u64, _registers: [u64; DEBUG_WORDS]) -> bool {
        false
    }

    /// Gives the ARM64 thread its pointer authentication keys ([`KEY_WORDS`]: each key low then
    /// high, APIA, APIB, APDA, APDB and APGA) and turns on those of the first four that `enabled`
    /// names, a bit each in that order. It has them from its next run on. `false`, with the
    /// thread as it was, when the thread is gone or its processor gives it no keys of its own.
    fn set_keys(&self, _thread: u64, _keys: [u64; KEY_WORDS], _enabled: u64) -> bool {
        false
    }

    /// The length in bytes of the SVE vector registers a guest thread has: one for every
    /// thread, 0 when a thread has no SVE.
    fn vector_length(&self) -> u64 {
        0
    }

    /// Whether the host's kernel carries out some of a guest process's calls itself, once the
    /// kernel checked what they use: a host whose kernel is Linux, where a guest process runs
    /// as an ordinary process of it. The calls below are only made when it does.
    ///
    /// A process that does keeps a table of the rights each of its descriptors has, which its
    /// own threads read before each call (`dsx_syscall::pass`). A new process starts with no
    /// rights and no host descriptors of the guest's, also one made by fork or one whose host
    /// process goes on with a new program (`pass`): everything the old one was given goes.
    fn passes(&self) -> bool {
        false
    }

    /// The process of guest thread `thread` holds `file` at its descriptor `fd` as well, and the
    /// host's kernel carries out the calls on it that `rights` name (`dsx_syscall::pass`'s
    /// rights). The thread puts the descriptor in place before it runs on, and the rights hold
    /// only from then: until then no thread of the process uses them. 0, or the error's number
    /// negated.
    fn pass_file(&self, _thread: u64, _fd: u64, _file: &std::fs::File, _rights: u8) -> i64 {
        NOT_SUPPORTED
    }

    /// The process of guest thread `thread` maps `length` bytes of `file` from `offset` at its
    /// address `address`, shared, with `access` (`HOSTED_ACCESS_*`), as the host's kernel maps
    /// that file: a device's memory, such as a GPU's buffer, which only the host's kernel can
    /// map. The kernel has set the range aside for it and maps no page there itself; the
    /// mapping goes with the range ([`Spaces::unmap`]). 0, or the error's number negated.
    fn map_file(
        &self,
        _thread: u64,
        _address: u64,
        _length: u64,
        _file: &std::fs::File,
        _offset: u64,
        _access: u64,
    ) -> i64 {
        NOT_SUPPORTED
    }

    /// The process of guest thread `thread` holds `file` among its own descriptors, where no
    /// descriptor of the guest's is, for a call the thread then makes with it
    /// ([`Spaces::call_away`]): its number there, or the error's number negated. It is there
    /// until [`Spaces::drop_own`].
    fn give_file(&self, _thread: u64, _file: &std::fs::File) -> i64 {
        NOT_SUPPORTED
    }

    /// Guest thread `thread`, which is in a system call the kernel carries out, makes the call
    /// `number` with `arguments` on the host itself: one the kernel checked and that only the
    /// host's kernel can carry out where the guest's code is, as a request on a device whose
    /// argument points into the process's memory. 1 when the thread is let go meanwhile, as
    /// after [`Spaces::run`] said [`Left::Away`]: the kernel's task waits for it with
    /// [`Spaces::wait`], holding no processor, and then takes what the call returned with
    /// [`Spaces::called`]. 0 when [`Spaces::called`] waits for it itself, on a host whose
    /// threads are not let go. The error's number negated when the call was not made.
    fn call_away(&self, _thread: u64, _number: u64, _arguments: [u64; 6]) -> i64 {
        NOT_SUPPORTED
    }

    /// What the call that [`Spaces::call_away`] had guest thread `thread` make returned, as a
    /// raw system call returns it. Called once the thread asked.
    fn called(&self, _thread: u64) -> i64 {
        NOT_SUPPORTED
    }

    /// The process of guest thread `thread` closes its own descriptor `own`
    /// ([`Spaces::give_file`]), or one the host's kernel made for it in a call
    /// ([`Spaces::fetch_file`]).
    fn drop_own(&self, _thread: u64, _own: u64) {}

    /// The file that the host's kernel made at descriptor `fd` of the process of guest thread
    /// `thread`, in a call the thread made for the kernel ([`Spaces::call_away`]), as a file of
    /// this process's. The process keeps its descriptor until [`Spaces::drop_own`].
    fn fetch_file(&self, _thread: u64, _fd: u64) -> std::io::Result<std::fs::File> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The rights descriptor `fd` of the process of `space` has from now on. Rights taken
    /// away are gone when this returns.
    fn pass_rights(&self, _space: u64, _fd: u64, _rights: u8) {}

    /// The process of guest thread `thread` closes its host descriptor `fd` before the thread
    /// runs on.
    fn pass_close(&self, _thread: u64, _fd: u64) {}

    /// The device request `command` on descriptor `fd` of the process of `space` passes from
    /// now on. `false` when the process's table holds no more requests.
    fn pass_command(&self, _space: u64, _fd: u64, _command: u32) -> bool {
        false
    }

    /// Which calls that may pass the guest's own seccomp filter `program` (classic BPF, one
    /// instruction a word) does not let through whatever their arguments: the bits it sets in
    /// `narrowed`, by number. `true` when that is every call, or when the host cannot tell.
    fn pass_judge(&self, _program: &[u64], _narrowed: &mut [u64; NARROWED_WORDS]) -> bool {
        true
    }

    /// Guest thread `thread`, and with `all_threads` every thread of its process, sends the
    /// calls `narrowed` names, and with `all` every call, to the kernel from before it runs on.
    fn pass_narrow(
        &self,
        _thread: u64,
        _narrowed: &[u64; NARROWED_WORDS],
        _all: bool,
        _all_threads: bool,
    ) {
    }

    /// Where guest thread `thread`'s id is cleared when it ends, 0 for nowhere. The kernel
    /// clears it; the host wakes whoever waits on the word in its own futex queues.
    fn clear_tid(&self, _thread: u64, _address: u64) {}

    /// How many pages of its own the host has in each guest process: where a process's own code
    /// hands its calls to the kernel (a host that [`Spaces::passes`]), that code is at addresses
    /// of the process. The kernel sets them aside in every program's memory map, where it gives
    /// the program nothing, and says where ([`Spaces::place_host`]). 0 for a host that has none
    /// there, as one with compartments.
    fn host_pages(&self) -> u64 {
        0
    }

    /// As [`Spaces::host_pages`], for each thread of a guest process
    /// ([`Spaces::place_thread_host`]).
    fn host_thread_pages(&self) -> u64 {
        0
    }

    /// The host's pages of the process of `space` are at `address` from now on. The kernel
    /// never maps a page there, and the host keeps its own there whatever [`Spaces::unmap`]
    /// names.
    fn place_host(&self, _space: u64, _address: u64) {}

    /// The host's pages of guest thread `thread` are at `address`, from before the thread first
    /// runs, until it is closed.
    fn place_thread_host(&self, _thread: u64, _address: u64) {}
}

/// How many words a set of calls takes, a bit for each by its number (`HOSTED_NARROWED_WORDS`).
pub const NARROWED_WORDS: usize = 8;

/// EOPNOTSUPP negated, for a host that passes no call.
const NOT_SUPPORTED: i64 = -95;

/// A thread's registers as the kernel keeps them: its `struct pt_regs`, in the order the
/// processor's programs and debuggers know, then its thread pointers. On x86-64 those are the
/// FS base and the GS base; on ARM64 TPIDR_EL0 and TPIDR2_EL0.
pub type Registers = [u64; REGISTERS];
#[cfg(target_arch = "x86_64")]
pub const REGISTERS: usize = 23;
#[cfg(target_arch = "aarch64")]
pub const REGISTERS: usize = 38;

/// How many words of debug registers the kernel gives a thread ([`Spaces::set_debug`]): DR0 to
/// DR3 and DR7 on x86-64, and on ARM64 the value and control registers of sixteen breakpoints
/// and of sixteen watchpoints.
#[cfg(target_arch = "x86_64")]
pub const DEBUG_WORDS: usize = 5;
#[cfg(target_arch = "aarch64")]
pub const DEBUG_WORDS: usize = 64;

/// How many words of pointer authentication keys the kernel gives an ARM64 thread
/// ([`Spaces::set_keys`]): five keys of two words each.
pub const KEY_WORDS: usize = 10;

/// The operations on a word of a process ([`Spaces::user_word`]): the futex's own (`FUTEX_OP_*`),
/// and a compare and exchange.
pub const WORD_SET: u32 = 0;
pub const WORD_ADD: u32 = 1;
pub const WORD_OR: u32 = 2;
pub const WORD_ANDN: u32 = 3;
pub const WORD_XOR: u32 = 4;
pub const WORD_CMPXCHG: u32 = 16;
/// Reads the word as the process sees it, writing nothing: a check of what the process has
/// mapped against the kernel's page.
pub const WORD_LOAD: u32 = 17;

#[cfg(target_arch = "x86_64")]
pub const R15: usize = 0;
#[cfg(target_arch = "x86_64")]
pub const R14: usize = 1;
#[cfg(target_arch = "x86_64")]
pub const R13: usize = 2;
#[cfg(target_arch = "x86_64")]
pub const R12: usize = 3;
#[cfg(target_arch = "x86_64")]
pub const BP: usize = 4;
#[cfg(target_arch = "x86_64")]
pub const BX: usize = 5;
#[cfg(target_arch = "x86_64")]
pub const R11: usize = 6;
#[cfg(target_arch = "x86_64")]
pub const R10: usize = 7;
#[cfg(target_arch = "x86_64")]
pub const R9: usize = 8;
#[cfg(target_arch = "x86_64")]
pub const R8: usize = 9;
#[cfg(target_arch = "x86_64")]
pub const AX: usize = 10;
#[cfg(target_arch = "x86_64")]
pub const CX: usize = 11;
#[cfg(target_arch = "x86_64")]
pub const DX: usize = 12;
#[cfg(target_arch = "x86_64")]
pub const SI: usize = 13;
#[cfg(target_arch = "x86_64")]
pub const DI: usize = 14;
/// The number of the system call the thread left for.
#[cfg(target_arch = "x86_64")]
pub const ORIG_AX: usize = 15;
#[cfg(target_arch = "x86_64")]
pub const IP: usize = 16;
#[cfg(target_arch = "x86_64")]
pub const CS: usize = 17;
#[cfg(target_arch = "x86_64")]
pub const FLAGS: usize = 18;
#[cfg(target_arch = "x86_64")]
pub const SP: usize = 19;
#[cfg(target_arch = "x86_64")]
pub const SS: usize = 20;
#[cfg(target_arch = "x86_64")]
pub const FS_BASE: usize = 21;
#[cfg(target_arch = "x86_64")]
pub const GS_BASE: usize = 22;

/// Where a system call's six arguments are, in their order.
#[cfg(target_arch = "x86_64")]
pub const ARGUMENTS: [usize; 6] = [DI, SI, DX, R10, R8, R9];

/// The places of an ARM64 thread's registers: x0 to x30 at their own number, then these.
#[cfg(target_arch = "aarch64")]
pub const SP: usize = 31;
#[cfg(target_arch = "aarch64")]
pub const PC: usize = 32;
#[cfg(target_arch = "aarch64")]
pub const PSTATE: usize = 33;
/// The first argument of the system call the thread left for, which its result replaces in x0.
/// The kernel keeps it; the host never writes it.
#[cfg(target_arch = "aarch64")]
pub const ORIG_X0: usize = 34;
/// The number of that call, or -1. The kernel keeps it too.
#[cfg(target_arch = "aarch64")]
pub const SYSCALLNO: usize = 35;
#[cfg(target_arch = "aarch64")]
pub const TPIDR: usize = 36;
#[cfg(target_arch = "aarch64")]
pub const TPIDR2: usize = 37;
/// Where an ARM64 system call's number is: x8.
#[cfg(target_arch = "aarch64")]
pub const NUMBER: usize = 8;
/// Where an ARM64 system call's six arguments are, in their order: x0 to x5.
#[cfg(target_arch = "aarch64")]
pub const ARGUMENTS: [usize; 6] = [0, 1, 2, 3, 4, 5];

/// Why a thread left its code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// It made a system call.
    Syscall,
    /// It touched `address` in a way nothing attached there allows.
    Memory { address: u64, access: Access },
    /// The processor raised the exception `vector`.
    #[cfg(target_arch = "x86_64")]
    Fault { vector: u64 },
    /// The processor raised the debug exception (vector 1), and said of it `status`, as the
    /// bits of DR6: which breakpoint it met, or that it ran one instruction.
    #[cfg(target_arch = "x86_64")]
    Debug { status: u64 },
    /// The processor raised an exception, and said of it `syndrome` (ESR) and the address it
    /// was about, `address` (FAR), 0 where the exception has none. Breakpoints, watchpoints and
    /// steps are such exceptions too, told apart by their syndrome.
    #[cfg(target_arch = "aarch64")]
    Fault { syndrome: u64, address: u64 },
    /// An interrupt waits for the kernel.
    Interrupt,
    /// The thread was let go: its code runs on the host with no processor of the kernel's, and
    /// so do the calls the host's kernel makes for it. The kernel's task waits until the thread
    /// asks for something ([`Spaces::wait`]) and runs it again then, which brings what it asked.
    Away,
    /// The host's kernel broke off the call `number`, which it carried out for the thread
    /// itself, when the kernel asked to have the thread. The call returned `result` (one of
    /// Linux's codes for a call to make again, negated), and the registers stand after its
    /// instruction.
    Broken { number: u64, result: u64 },
    /// The host cannot run the thread any more.
    Gone,
}

/// What [`Spaces::wait`] says of a thread that is away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    /// It asked for something, or is gone: the task runs it again now.
    Asked,
    /// The host keeps the task in mind from now on, and gives it once the thread asks.
    Kept,
    /// The host kept the task in mind already.
    Held,
}

/// A host that holds no guest processes. The kernel starts and runs its own threads; a
/// process it is asked for fails as out of memory.
pub struct NoSpaces;

/// The addresses of a process with 48 bits of addresses (four levels of page table on x86-64,
/// and on ARM64 with 4 KiB pages): what a host without compartments says it gives.
#[cfg(target_arch = "x86_64")]
pub const WHOLE: (u64, u64) = (0, 0x7fff_ffff_f000);
#[cfg(target_arch = "aarch64")]
pub const WHOLE: (u64, u64) = (0, 1 << 48);

impl Spaces for NoSpaces {
    fn begin(&self, _memory: &Arc<Pool>) {}

    fn addresses(&self) -> (u64, u64) {
        WHOLE
    }

    fn open(&self, _queue_at: u64, _queue_pages: u64) -> Option<u64> {
        None
    }

    fn close(&self, _space: u64, _shared: bool) {}

    fn map(&self, _space: u64, _guest: u64, _pages: u64, _at: u64, _access: Access) {}

    fn unmap(&self, _space: u64, _guest: u64, _pages: u64) {}

    fn settle(&self, _space: u64) {}

    fn forget_file(&self, _file: u32) {}

    fn thread_open(&self, _space: u64) -> Option<u64> {
        None
    }

    fn thread_close(&self, _thread: u64) {}

    fn run(
        &self,
        _processor: usize,
        _thread: u64,
        _registers: &mut Registers,
        _set: bool,
        _waiting: &AtomicU64,
    ) -> Left {
        Left::Gone
    }

    fn interrupt(&self, _processor: usize) {}

    fn registers(&self, _thread: u64, _registers: &mut Registers) -> bool {
        false
    }

    fn extended(&self, _thread: u64, _at: u64, _capacity: u64) -> Option<(u64, u64)> {
        None
    }

    fn set_extended(&self, _thread: u64, _at: u64, _len: u64) -> bool {
        false
    }
}

/// One page of an address space: where in the kernel's physical memory it is, and what the
/// process may do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub at: u64,
    pub access: Access,
}

/// Address spaces kept as a record only: what the kernel said is where, with no process
/// behind it. It shows what a kernel asks of its host, and is what a host without
/// compartments has.
#[derive(Default)]
pub struct Recorded {
    spaces: Mutex<Record>,
}

#[derive(Default)]
struct Record {
    made: u64,
    open: BTreeMap<u64, BTreeMap<u64, Page>>,
}

impl Recorded {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many spaces were ever opened.
    pub fn made(&self) -> u64 {
        self.record().made
    }

    /// The spaces that are open now.
    pub fn open_now(&self) -> Vec<u64> {
        self.record().open.keys().copied().collect()
    }

    /// The pages of `space` by their address, or `None` when no such space is open.
    pub fn pages(&self, space: u64) -> Option<Vec<(u64, Page)>> {
        let record = self.record();
        let pages = record.open.get(&space)?;
        Some(pages.iter().map(|(guest, page)| (*guest, *page)).collect())
    }

    fn record(&self) -> std::sync::MutexGuard<'_, Record> {
        self.spaces.lock().unwrap_or_else(|held| held.into_inner())
    }
}

const PAGE: u64 = dsx_memory::PAGE;

impl Spaces for Recorded {
    fn begin(&self, _memory: &Arc<Pool>) {}

    fn addresses(&self) -> (u64, u64) {
        WHOLE
    }

    fn open(&self, _queue_at: u64, _queue_pages: u64) -> Option<u64> {
        let mut record = self.record();
        record.made += 1;
        let space = record.made;
        record.open.insert(space, BTreeMap::new());
        Some(space)
    }

    fn close(&self, space: u64, _shared: bool) {
        self.record().open.remove(&space);
    }

    fn map(&self, space: u64, guest: u64, pages: u64, at: u64, access: Access) {
        if let Some(held) = self.record().open.get_mut(&space) {
            for page in 0..pages {
                held.insert(
                    guest + page * PAGE,
                    Page {
                        at: at + page * PAGE,
                        access,
                    },
                );
            }
        }
    }

    fn unmap(&self, space: u64, guest: u64, pages: u64) {
        if let Some(held) = self.record().open.get_mut(&space) {
            for page in 0..pages {
                held.remove(&(guest + page * PAGE));
            }
        }
    }

    // A record runs no code.
    fn settle(&self, _space: u64) {}

    fn forget_file(&self, _file: u32) {}

    fn thread_open(&self, _space: u64) -> Option<u64> {
        None
    }

    fn thread_close(&self, _thread: u64) {}

    fn run(
        &self,
        _processor: usize,
        _thread: u64,
        _registers: &mut Registers,
        _set: bool,
        _waiting: &AtomicU64,
    ) -> Left {
        Left::Gone
    }

    fn interrupt(&self, _processor: usize) {}

    fn registers(&self, _thread: u64, _registers: &mut Registers) -> bool {
        false
    }

    fn extended(&self, _thread: u64, _at: u64, _capacity: u64) -> Option<(u64, u64)> {
        None
    }

    fn set_extended(&self, _thread: u64, _at: u64, _len: u64) -> bool {
        false
    }
}
