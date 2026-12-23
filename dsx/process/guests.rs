//! The guest's processes, as the host of the guest's kernel runs them.
//!
//! The kernel keeps every process's page tables and decides everything about it. This is what
//! answers the kernel's calls ([`Spaces`]) with host processes: an address space of the
//! kernel is one guest process ([`Process`]), a page the kernel maps is a change in that
//! process's queue, and a thread the kernel runs is a thread of that process, run until its
//! code needs the kernel.
//!
//! Each of the kernel's processors is a host thread, and they call at the same time. What one
//! process is asked, only the callers that want something of that process wait for.
//!
//! A page that the kernel hands a process as zeros goes into that process's own memory, where
//! the host counts it as the process's. It comes into the kernel's memory, once and for good,
//! when the kernel reads or writes it or maps it for another process too.
//!
//! Everything here is the same on every host: which space and which thread is which, the queue
//! of changes and what waits to go into it, where each page's bytes are, and what a thread's
//! request means to the kernel. What only a host can do is behind two traits: [`Host`] starts a
//! guest process and says what the host's pool holds, and [`Process`] is one guest process as
//! the kernel's process reaches it. Each host's file implements them and names its own
//! [`Guests`]' default host, `ThisHost`: on Windows, `guests.mingw.rs`, with the process of
//! `kernel.mingw.rs`; on Linux, `guests.linux.rs`, with the process of `kernel.linux.rs`.
//!
//! This file names no host's interface. It is built where the host processes run guest threads'
//! code: Windows' in a compartment, on x86_64 and ARM64, and Linux's in the process itself, on
//! x86_64. What differs between processors is in `registers`.

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "guests.mingw.rs"]
mod host;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "guests.linux.rs"]
mod host;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "guests.macos.rs"]
mod host;
pub use host::*;

use crate::registers::{self, from_frame, to_frame};
use dsx_kernel::owners::{Owner, Owners};
use dsx_kernel::spaces::{self, Left, Registers, Spaces, DEBUG_WORDS, KEY_WORDS, NARROWED_WORDS};
use dsx_memory::slots::Places;
use dsx_memory::{Access, Change, Changes, Pool, PAGE, VIEW};
use dsx_syscall::channel::Socket;
use dsx_syscall::{Channel, Frame, Reply, Request};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// EOPNOTSUPP negated: what a call the host does not make returns.
const NOT_SUPPORTED: i64 = -95;

/// ESRCH negated: what a call for a thread that is gone returns.
const GONE: i64 = -3;

/// One host's way of running the guest's processes, and what it says of all of them.
///
/// Only [`Host::start`] has to be written. Every other call has what a host with nothing to do
/// there answers: its pool shows no files and has no pieces, and its guest processes pass no
/// call to the host's kernel and have no pages of the host's in them.
pub trait Host: Send + Sync + 'static {
    /// A guest process on this host.
    type Process: Process;

    /// Whether a process has memory of its own for a page that its guest does not map yet, which
    /// the kernel's process writes there itself ([`Process::own_write`]). A host whose processes
    /// hold their own pages only where their guest maps them, or on a shelf they fill themselves
    /// (Linux), says `false`: the kernel's process writes such a page into its own memory and has
    /// the process move it into its own ([`Change::Home`]), then lets its copy go.
    const OWN_UNPLACED: bool = true;

    /// Whether a process keeps its own pages side by side in its own memory, each where the
    /// kernel's process chose ([`dsx_memory::slots::Places`]), rather than at the place their
    /// page of the pool names. A host whose page holds several of the guest's (a Mac's 16 KiB)
    /// says `true`: one page of the guest's among many of the pool's would hold a whole page of
    /// the host's.
    const OWN_SLOTS: bool = false;

    /// Starts the host process of a guest process over `pool`. Its queue of changes is in
    /// `queue_pages` committed, zeroed pages of the pool from `queue_at`. `host_at` is where the
    /// host's own pages of the process are ([`Spaces::place_host`]), on a host that has some and
    /// was told so before the process starts.
    ///
    /// The process's first thread says [`Request::Start`] on [`Process::channel`] once it can
    /// run, and waits for its registers. On a host whose threads have pages of the host's
    /// ([`Host::host_thread_pages`]) that is once it has them ([`Process::place_thread_host`]).
    fn start(
        &self,
        pool: &Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        host_at: Option<u64>,
    ) -> std::io::Result<Self::Process>;

    /// The file whose page the byte `at` of `pool` is, by the handle the kernel's process has
    /// of it, and where in the file. `None` when that byte is no file's.
    fn file_at(_pool: &Pool, _at: u64) -> Option<(u32, u64)> {
        None
    }

    /// Where each piece of `pool` is that holds memory now: the parts a guest process is given
    /// one at a time ([`Process::piece_to_give`]). Empty on a host whose processes map the pool
    /// whole.
    fn pieces(_pool: &Pool) -> Vec<u64> {
        Vec::new()
    }

    /// Has the kernel's process fault when it touches the `len` bytes of `pool` from `at`
    /// (`shut`), or not any more. Only a debug build asks, to catch the kernel touching a page
    /// whose bytes are in a process.
    fn shut(_pool: &Pool, _at: u64, _len: u64, _shut: bool) -> std::io::Result<()> {
        Ok(())
    }

    /// As [`Spaces::passes`].
    fn passes(&self) -> bool {
        false
    }

    /// As [`Spaces::pass_judge`].
    fn pass_judge(&self, _program: &[u64], _narrowed: &mut [u64; NARROWED_WORDS]) -> bool {
        true
    }

    /// As [`Spaces::host_pages`], for guest processes over `pool`.
    fn host_pages(&self, _pool: &Pool) -> u64 {
        0
    }

    /// As [`Spaces::host_thread_pages`]. A host that has some starts a thread's code only once
    /// it was told where they are ([`Process::place_thread_host`]).
    fn host_thread_pages(&self) -> u64 {
        0
    }

    /// Whether a thread's code, and the calls the host's kernel makes for it, run with no
    /// processor of the kernel's: the kernel lets the thread go after each answer
    /// ([`Channel::let_go`], [`Left::Away`]) and hears of it again when it asks. Its process
    /// rings a bell then, which the host hands to what [`Host::on_asked`] gave.
    fn runs_free(&self) -> bool {
        false
    }

    /// What the host calls whenever a process rings its bell: a thread that was let go asked
    /// for something, or a process ended. Called once, before any process starts, on a host
    /// whose threads run free.
    fn on_asked(&self, _asked: Box<dyn Fn() + Send + Sync>) {}
}

/// One guest process, as the kernel's process reaches it.
///
/// A call that names a thread is made while that thread waits for the kernel's answer on the
/// channel it gets, which only the caller uses meanwhile.
pub trait Process: Send + Sync + 'static {
    /// The channel of the process's first thread.
    fn channel(&self) -> Arc<Channel>;

    /// How long each step of the process's start took, as the host names its steps.
    fn start_steps(&self) -> &str {
        ""
    }

    /// Starts another thread of the process and returns its channel. The new thread says
    /// [`Request::Start`] on it once it can run, and waits for its registers.
    fn thread(&self) -> std::io::Result<Arc<Channel>>;

    /// Has the process apply every change queued for it, also while its threads' code runs.
    /// `false` when the process is gone.
    fn settle(&self) -> bool;

    /// [`Process::settle`] that calls `note` with where the process's control thread is, each
    /// time a step of it waits longer than `long`.
    #[cfg(feature = "settle-dump")]
    fn settle_noting(&self, _long: std::time::Duration, _note: &dyn Fn(&str)) -> bool {
        self.settle()
    }

    /// The host's number of the process, 0 when the host gives none.
    #[cfg(feature = "settle-dump")]
    fn host_id(&self) -> u32 {
        0
    }

    /// Asks the thread that said `place` in its [`Request::Start`] to leave its code. Its
    /// request is the news that it did.
    fn stop(&self, place: u32);

    /// Reads the bytes of the process's own memory that stand for those from byte `at` of the
    /// pool into `into`, inside one page. `guest` is where the kernel last mapped the page in
    /// the process, 0 when it did not say: a host whose processes hold their own pages at their
    /// guest addresses (Linux) finds the page there when it is not on its shelf.
    fn own_read(&self, at: u64, guest: u64, into: &mut [u8]) -> std::io::Result<()>;

    /// As [`Process::own_read`], writing `bytes` there.
    fn own_write(&self, at: u64, guest: u64, bytes: &[u8]) -> std::io::Result<()>;

    /// Gives the process the file that the kernel's process has as `file`
    /// ([`Host::file_at`]), and returns what the process calls it in a change.
    fn give_file(&self, file: u32) -> std::io::Result<u32>;

    /// Takes back what [`Process::give_file`] gave. The process applied the changes that
    /// detach the last page of the file.
    fn take_file(&self, _file: u32) {}

    /// Whether the process has the piece of `pool` at `piece` as it is now.
    fn holds_piece(&self, _pool: &Pool, _piece: u64) -> bool {
        true
    }

    /// The piece of `pool` at `piece`, as the process is to be given it before a change that
    /// reaches it: its handle in the kernel's process and its number. `None` when the process
    /// has it, or when the host's processes map the pool whole and are given no piece.
    fn piece_to_give(&self, _pool: &Pool, _piece: u64) -> Option<(usize, u64)> {
        None
    }

    /// Gives the process the piece at `piece` that [`Process::piece_to_give`] named, and
    /// returns what the process calls it in the [`Change::Give`] that carries it.
    fn give_piece(&self, _piece: u64, _handle: usize, _made: u64) -> std::io::Result<u64> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Whether the process has a piece at `piece`, whichever it is.
    fn has_any_piece(&self, _piece: u64) -> bool {
        false
    }

    /// Forgets the piece at `piece`, whatever it was: the process lets go of it.
    fn piece_taken(&self, _piece: u64) {}

    /// Forgets the piece at `piece` if it is the one numbered `made`, and says whether it was:
    /// the process is then to let go of it.
    fn piece_gone(&self, _piece: u64, _made: u64) -> bool {
        false
    }

    /// Where each piece of the pool is that the process was given.
    fn given(&self) -> Vec<u64> {
        Vec::new()
    }

    /// Asks for a socket of the process's on `channel`, whose thread waits for the kernel's
    /// answer, and returns a handle of the kernel's process to it ([`Spaces::socket`]).
    fn socket(&self, _channel: &Channel, _kind: Socket) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Has the process answer names, and returns the kernel's end of the pipe they go over
    /// ([`Spaces::names`]).
    fn names(&self, _datagrams: bool) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Has the process find the way for the requests to a proxy, and returns the kernel's end of
    /// the pipe they go over ([`Spaces::proxy`]).
    fn proxy(&self) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The host's number of the process, and where the process says it shows the kernel's
    /// memory and host files (`dsx_memory::views`), asked now.
    fn views(&self) -> (u32, std::io::Result<Vec<dsx_memory::views::View>>) {
        (0, Err(std::io::ErrorKind::Unsupported.into()))
    }

    /// A handle of the kernel's process to what the process has as `handle`.
    fn fetch(&self, _handle: usize) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// The host's pages of the process are at `address` from now on: the process goes on with
    /// a program whose map has them elsewhere ([`Spaces::place_host`]).
    fn place_host(&self, _address: u64) {}

    /// The host's pages of the thread on `thread` are at `address` ([`Spaces::place_thread_host`]).
    /// A thread that did not run yet starts then, and says [`Request::Start`].
    fn place_thread_host(&self, _thread: &Channel, _address: u64) {}

    /// As [`Spaces::pass_file`], for the thread on `thread`.
    fn pass_file(&self, _thread: &Channel, _fd: u64, _file: &std::fs::File, _rights: u8) -> i64 {
        NOT_SUPPORTED
    }

    /// As [`Spaces::map_file`], for the thread on `thread`.
    fn map_file(
        &self,
        _thread: &Channel,
        _address: u64,
        _length: u64,
        _file: &std::fs::File,
        _offset: u64,
        _access: u64,
    ) -> i64 {
        NOT_SUPPORTED
    }

    /// As [`Spaces::give_file`], for the thread on `thread`.
    fn hold_file(&self, _thread: &Channel, _file: &std::fs::File) -> i64 {
        NOT_SUPPORTED
    }

    /// As [`Spaces::drop_own`], for the thread on `thread`.
    fn drop_own(&self, _thread: &Channel, _own: u64) {}

    /// As [`Spaces::fetch_file`]: the process's descriptor `fd`, as a file of the kernel's
    /// process.
    fn fetch_file(&self, _fd: u64) -> std::io::Result<std::fs::File> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// As [`Spaces::pass_rights`].
    fn pass_rights(&self, _fd: u64, _rights: u8) {}

    /// As [`Spaces::pass_close`], for the thread on `thread`.
    fn pass_close(&self, _thread: &Channel, _fd: u64) {}

    /// As [`Spaces::pass_command`].
    fn pass_command(&self, _fd: u64, _command: u32) -> bool {
        false
    }

    /// As [`Spaces::pass_narrow`], for the thread on `thread`.
    fn pass_narrow(
        &self,
        _thread: &Channel,
        _narrowed: &[u64; NARROWED_WORDS],
        _all: bool,
        _all_threads: bool,
    ) {
    }

    /// As [`Spaces::clear_tid`], for the thread on `thread`.
    fn clear_tid(&self, _thread: &Channel, _address: u64) {}

    /// The thread on `thread`, whose pages of the host's are at `host_at` if it was told so,
    /// was told it ended ([`Reply::End`]). A host whose threads have such pages returns once the
    /// host thread is gone from them: the kernel gives the addresses to something else then.
    fn thread_ended(&self, _thread: &Channel, _host_at: Option<u64>) {}

    /// The process went on with another program ([`Reply::Renew`]): what it was given for the
    /// old one goes. Called before its thread runs on.
    fn renewed(&self) {}
}

/// Why a thread left its code, as the kernel hears it, from the thread's `request`. It writes
/// what the kernel reads of a call into `registers`, and what the thread is owed for its next
/// run into `owed`.
fn left(request: Option<Request>, registers: &mut Registers, owed: &mut Owed) -> Left {
    match request {
        Some(Request::Syscall(call)) => {
            registers::take_call(&call, registers);
            *owed = Owed::Result;
            Left::Syscall
        }
        // The host's kernel broke off a call it made for the thread. The registers stand after
        // the call's instruction with the call's result, as Linux's do for a call a signal broke
        // off, and what the kernel answers with is the result, as for a call.
        Some(Request::Broke { call, result }) => {
            registers::take_call(&call, registers);
            registers[registers::RESULT] = result;
            *owed = Owed::Result;
            Left::Broken {
                number: call.number,
                result,
            }
        }
        Some(Request::Memory {
            address,
            write,
            execute,
        }) => Left::Memory {
            address,
            access: Access {
                read: !write && !execute,
                write,
                execute,
            },
        },
        // An interrupt took it out, or one did a while ago and the thread had already
        // left for something else: the kernel looks at what waits and runs it again.
        Some(Request::Stopped) => Left::Interrupt,
        // The processor's own exception, as its kind of processor tells it.
        Some(request) => registers::exception(&request).unwrap_or(Left::Gone),
        None => Left::Gone,
    }
}

/// The runs of pages as a space is to have them ([`Guests::placed`]), and those of them that
/// were new to the kernel.
type Placed = (Vec<(u64, u64, bool)>, Vec<u64>);

/// What a thread that waits for the kernel's answer is owed.
enum Owed {
    /// Its registers: it has none yet, or left for something that is not a call.
    Nothing,
    /// The result of the system call it left for.
    Result,
    /// An answer the kernel gave and the thread has not had, because an interrupt waited
    /// when it was to run: exactly this frame, or this result of its call.
    Frame(Box<Frame>),
    Returned(u64),
}

struct Space<H: Host> {
    memory: Arc<Pool>,
    queue_at: u64,
    queue_pages: u64,
    /// The process's queue of changes, once the process exists.
    queue: Option<Changes>,
    /// The changes that found the queue full or the process not there yet, oldest first.
    /// They go into the queue, in order, before a thread of the process runs. A page of a file
    /// is here as the page of the kernel's that it is ([`Space::for_process`]).
    late: VecDeque<Change>,
    guest: Option<Arc<H::Process>>,
    /// The files whose pages the process may have: the handle here, and the process's own.
    files: BTreeMap<u32, u32>,
    /// How many changes the queue had when the last one that gives back pages of the process's
    /// own went into it ([`Space::own_reachable`]).
    last_drop: Option<u64>,
    /// While the space has no process yet: the pages of its own that the kernel put in its
    /// memory for it, each where the space has it and where the kernel does. They go into the
    /// process's memory when it starts ([`Guests::adopt`]).
    early: Vec<(u64, u64)>,
    /// While the space has no process yet: pages the kernel copied for it alone, to be mapped
    /// there, which are its own as the pages of `early` are.
    copied: BTreeSet<u64>,
    /// Where the host's own pages of the process are ([`Spaces::place_host`]).
    host_at: Option<u64>,
    /// Where every process keeps its own pages, on a host whose processes keep them side by side
    /// ([`Host::OWN_SLOTS`]).
    places: Option<Arc<Mutex<Places>>>,
}

struct Thread<P> {
    guest: Arc<P>,
    channel: Arc<Channel>,
    /// Where in its process the thread runs, from its [`Request::Start`]: `None` until it said
    /// it, on a host that starts a thread's code once it has its pages of the host's.
    place: Option<u32>,
    /// Where the host's own pages of the thread are ([`Spaces::place_thread_host`]).
    host_at: Option<u64>,
    owed: Owed,
}

/// A thread, with the space it is of.
type Known<P> = (u64, Arc<Mutex<Thread<P>>>);

/// The thread whose code runs on each of the kernel's processors: its process, and where in it
/// the thread runs.
type Running<P> = BTreeMap<usize, (Arc<P>, u32)>;

/// A thread that was let go ([`Left::Away`]): its code runs on the host until it asks.
struct Away<P> {
    channel: Arc<Channel>,
    guest: Arc<P>,
    place: u32,
    /// The kernel's task that waits for it, while the host keeps the task ([`Spaces::wait`]).
    task: Option<u64>,
    /// It asked: the kernel's task waits no more, or does not begin to.
    asked: bool,
}

/// The threads that were let go, and the kernel's tasks to wake. Shared with what the host calls
/// when a process rings its bell, which needs nothing else.
struct Aways<P> {
    held: Mutex<AwaysHeld<P>>,
    wake: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

struct AwaysHeld<P> {
    threads: BTreeMap<u64, Away<P>>,
    /// Tasks whose threads asked, for [`Spaces::woken`].
    woken: VecDeque<u64>,
}

impl<P: Process> Aways<P> {
    fn new() -> Self {
        Self {
            held: Mutex::new(AwaysHeld {
                threads: BTreeMap::new(),
                woken: VecDeque::new(),
            }),
            wake: OnceLock::new(),
        }
    }

    /// A process rang its bell: each thread of it that was let go and has asked since has its
    /// task woken. A process that ended has its channels closed, which counts as asking.
    fn rung(&self) {
        let woke = {
            let mut held = locked(&self.held);
            let AwaysHeld { threads, woken } = &mut *held;
            let before = woken.len();
            for away in (threads.values_mut()).filter(|it| !it.asked && it.channel.asked()) {
                away.asked = true;
                woken.extend(away.task.take());
            }
            woken.len() > before
        };
        if woke {
            self.wake();
        }
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    /// Whether a thread of `guest` was let go.
    fn has(&self, guest: &Arc<P>) -> bool {
        (locked(&self.held).threads.values()).any(|away| Arc::ptr_eq(&away.guest, guest))
    }
}

/// The spaces and the threads there are. It is never locked while a process is waited for, and
/// nothing else is locked under it.
struct Held<H: Host> {
    spaces: BTreeMap<u64, Arc<Mutex<Space<H>>>>,
    /// Each with the space it is of.
    threads: BTreeMap<u64, Known<H::Process>>,
    made: u64,
}

impl<H: Host> Default for Held<H> {
    fn default() -> Self {
        Self {
            spaces: BTreeMap::new(),
            threads: BTreeMap::new(),
            made: 0,
        }
    }
}

/// Times a new program's start in a process (`Renew`) or a process's end (`End`), whichever way
/// the call returns.
enum Timed {
    Renew {
        from: u64,
        to: u64,
        started: std::time::Instant,
    },
    End {
        space: u64,
        started: std::time::Instant,
    },
}

impl Drop for Timed {
    fn drop(&mut self) {
        match *self {
            Timed::Renew { from, to, started } => lives::renewed(from, to, started.elapsed()),
            Timed::End { space, started } => lives::ended(space, started),
        }
    }
}

/// The lives of guest processes, said as tallies of their steps, so that one boot's log shows
/// where the time of its thousands of short processes goes and whether they overlap.
mod lives {
    use dsx_kernel::tally::Tally;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static STARTS: Tally = Tally::new("guest process start us");
    static ALIVE: Tally = Tally::new("guest processes alive at a start");
    static SINCE_END: Tally = Tally::new("guest process start after the last end us");
    static RENEWS: Tally = Tally::new("guest process new program us");
    static LIVED: Tally = Tally::new("guest process first word to end us");
    static ENDS: Tally = Tally::new("guest process end us");

    struct Lives {
        /// Each running process's space, with when it said its first word.
        running: BTreeMap<u64, Instant>,
        /// When the last process's end was over.
        last_end: Option<Instant>,
    }

    static LIVES: Mutex<Lives> = Mutex::new(Lives {
        running: BTreeMap::new(),
        last_end: None,
    });

    fn lives() -> std::sync::MutexGuard<'static, Lives> {
        LIVES.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The process of `space` said its first word, `took` after its start began.
    pub(super) fn started(space: u64, took: Duration) {
        let now = Instant::now();
        let (alive, since) = {
            let mut lives = lives();
            let alive = lives.running.len() as u64;
            lives.running.insert(space, now);
            (alive, lives.last_end.map(|end| now - (end.min(now))))
        };
        STARTS.add(took);
        ALIVE.add_value(alive);
        if let Some(since) = since {
            SINCE_END.add(since);
        }
    }

    /// The process of `from` went on in `to` with a new program, which took `took`.
    pub(super) fn renewed(from: u64, to: u64, took: Duration) {
        {
            let mut lives = lives();
            if let Some(first) = lives.running.remove(&from) {
                lives.running.insert(to, first);
            }
        }
        RENEWS.add(took);
    }

    /// The process of `space` ended; its end began at `started`.
    pub(super) fn ended(space: u64, started: Instant) {
        let now = Instant::now();
        // A space that had no running process (one a new program left) ends no process.
        let Some(first) = lives().running.remove(&space) else {
            return;
        };
        lives().last_end = Some(now);
        ENDS.add(now - started);
        LIVED.add(started.saturating_duration_since(first));
    }
}

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(|held| held.into_inner())
}

/// How the kernel's memory is held, in bytes of the pieces that are committed. With the private
/// memory of each guest process (its own pages) this is all the memory the guest uses, each
/// page counted once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KernelMemory {
    /// Pieces no guest process was given: the kernel's own data, mapped by its process alone.
    pub alone: u64,
    /// Pieces one or more guest processes were given: pages they share, and the queues.
    pub shared: u64,
    /// Pieces that hold pages of one guest process alone, which no other was given
    /// ([`Spaces::own_piece`]): that process's own memory, as its private memory is.
    pub own: u64,
}

/// The guest's processes on this host. One of these answers one kernel.
///
/// A thread is locked before its space. Each is locked for as long as something is asked of its
/// process, so others go on meanwhile.
pub struct Guests<H: Host = ThisHost> {
    /// The kernel's memory.
    memory: OnceLock<Arc<Pool>>,
    /// What starts the guest processes.
    host: H,
    held: Mutex<Held<H>>,
    /// The thread whose code runs on each of the kernel's processors now, for an interrupt
    /// of that processor to take out of it.
    running: Mutex<Running<H::Process>>,
    /// Where the bytes of each of the kernel's pages are.
    owners: OnceLock<Owners>,
    /// Held while a page goes to a process or comes back. Taken before a space.
    moving: Mutex<()>,
    /// The pieces that hold pages of one space alone, each with that space
    /// ([`Spaces::own_piece`]). Nothing else is locked under it.
    own_pieces: Mutex<BTreeMap<u64, u64>>,
    /// The threads that were let go, on a host whose threads run free ([`Host::runs_free`]).
    aways: Arc<Aways<H::Process>>,
    /// Where every process keeps its own pages, on a host whose processes keep them side by side
    /// ([`Host::OWN_SLOTS`]).
    places: OnceLock<Arc<Mutex<Places>>>,
}

impl<H: Host> Guests<H> {
    /// Guest processes that `host` starts.
    pub fn with_host(host: H) -> Self {
        Self {
            memory: OnceLock::new(),
            host,
            held: Mutex::default(),
            running: Mutex::default(),
            owners: OnceLock::new(),
            moving: Mutex::default(),
            own_pieces: Mutex::default(),
            aways: Arc::new(Aways::new()),
            places: OnceLock::new(),
        }
    }

    /// Where the bytes at `at` of the pool are in the process of `space`, whose own page holds
    /// them: at `at` itself, or in the slot the page is in. A page whose slot is in a change the
    /// queue had no room for yet has it once the process applied what waits. `None` when the
    /// page is in no slot of the process even then. The caller holds `moving`.
    fn own_place(&self, space: u64, at: u64) -> Option<u64> {
        let Some(places) = self.places.get() else {
            return Some(at);
        };
        let page = at - at % PAGE;
        let slot = locked(places).slot(page);
        let slot = slot.or_else(|| {
            self.applied(space);
            locked(places).slot(page)
        })?;
        Some(slot * PAGE + at % PAGE)
    }

    /// What starts the guest processes.
    pub fn host(&self) -> &H {
        &self.host
    }

    /// How the kernel's memory is held now: what is its own, what guest processes share, and
    /// what is one guest process's own.
    pub fn memory(&self) -> KernelMemory {
        let Some(memory) = self.memory.get() else {
            return KernelMemory::default();
        };
        let spaces: Vec<(u64, Arc<Mutex<Space<H>>>)> = (self.held().spaces.iter())
            .map(|(&number, space)| (number, space.clone()))
            .collect();
        // The spaces whose processes were given each piece.
        let mut given: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for (number, space) in &spaces {
            let Some(guest) = locked(space).guest.clone() else {
                continue;
            };
            for at in guest.given() {
                given.entry(at).or_default().push(*number);
            }
        }
        let own = locked(&self.own_pieces).clone();
        let mut held = KernelMemory::default();
        for at in H::pieces(memory) {
            let len = VIEW.min(memory.len() - at);
            match given.get(&at) {
                None => held.alone += len,
                Some(spaces) if own.get(&at).is_some_and(|whose| spaces[..] == [*whose]) => {
                    held.own += len
                }
                Some(_) => held.shared += len,
            }
        }
        held
    }

    /// Each guest process's host number and where it shows the kernel's memory and host files
    /// now, as it says when asked (`dsx_memory::views`), or why it could not say (it is
    /// ending).
    pub fn views(&self) -> Vec<(u32, std::io::Result<Vec<dsx_memory::views::View>>)> {
        let spaces: Vec<Arc<Mutex<Space<H>>>> = self.held().spaces.values().cloned().collect();
        let mut asked = std::collections::BTreeSet::new();
        // Each is asked outside every lock: its answer comes from another process.
        let mut answers = Vec::new();
        for space in spaces {
            let Some(guest) = locked(&space).guest.clone() else {
                continue;
            };
            // Threads of one process share its space, and spaces may share a process.
            if asked.insert(Arc::as_ptr(&guest) as *const () as usize) {
                answers.push(guest.views());
            }
        }
        answers
    }

    fn held(&self) -> MutexGuard<'_, Held<H>> {
        locked(&self.held)
    }

    fn space(&self, space: u64) -> Option<Arc<Mutex<Space<H>>>> {
        self.held().spaces.get(&space).cloned()
    }

    /// The thread, and the space it is of.
    fn thread(&self, thread: u64) -> Option<Known<H::Process>> {
        self.held().threads.get(&thread).cloned()
    }

    /// The process of the space `space`, once it has one.
    fn process_of(&self, space: u64) -> Option<Arc<H::Process>> {
        let space = self.space(space)?;
        let space = locked(&space);
        space.guest.clone()
    }

    fn running(&self) -> MutexGuard<'_, Running<H::Process>> {
        locked(&self.running)
    }

    fn moving(&self) -> MutexGuard<'_, ()> {
        locked(&self.moving)
    }

    /// Has the process of `space` apply every change queued for it. `false` when it is gone.
    fn applied(&self, space: u64) -> bool {
        let Some(space) = self.space(space) else {
            return false;
        };
        loop {
            let (guest, queued) = {
                let mut space = locked(&space);
                let Some(guest) = space.guest.clone() else {
                    return false;
                };
                (guest, space.queue_late())
            };
            if !guest.settle() {
                return false;
            }
            if queued {
                return true;
            }
        }
    }

    /// As [`Guests::applied`], by `thread`, which waits in the kernel. `false` when the thread is
    /// not the space's, or is gone.
    fn applied_by(&self, thread: u64, space: u64) -> bool {
        let Some((_, known)) = self.thread(thread).filter(|&(whose, _)| whose == space) else {
            return false;
        };
        let known = locked(&known);
        let caught_up =
            (self.space(space)).is_some_and(|space| locked(&space).catch_up(&known.channel));
        if !caught_up {
            return false;
        }
        known.channel.reply(Reply::Apply);
        known.channel.next() == Some(Request::Applied)
    }

    /// The pages from `at` for `pages` pages as `space` is to have them at `guest`: each run
    /// with where it begins, how many pages it has, and whether they are the process's own. The
    /// caller holds `moving`.
    fn placed(&self, space: u64, guest: u64, pages: u64, at: u64) -> Placed {
        let Some(owners) = self.owners.get() else {
            return (vec![(at, pages, false)], Vec::new());
        };
        // A space with no process yet has nowhere to put a page: what the kernel writes for a
        // program before it runs stays in the kernel's memory.
        let has_process = (self.space(space)).is_some_and(|it| locked(&it).guest.is_some());
        let here: Vec<u64> = (0..pages)
            .map(|page| at + page * PAGE)
            .filter(|&at| match owners.of(at) {
                Owner::Kernel => false,
                Owner::New => !has_process,
                Owner::Space { space: whose, .. } => whose != space,
            })
            .collect();
        let fresh: Vec<u64> = (here.iter().copied())
            .filter(|&at| owners.of(at) == Owner::New)
            .collect();
        self.bring_pages(owners, &here, None);
        let mut runs: Vec<(u64, u64, bool)> = Vec::new();
        for page in 0..pages {
            let at = at + page * PAGE;
            let owner = owners.of(at);
            if owner == Owner::New {
                self.shut(at, 1, true);
            }
            let own = owner != Owner::Kernel;
            if own {
                let guest = guest + page * PAGE;
                owners.set(at, Owner::Space { space, guest });
            }
            match runs.last_mut() {
                Some((_, pages, last)) if *last == own => *pages += 1,
                _ => runs.push((at, 1, own)),
            }
        }
        (runs, fresh)
    }

    /// Moves the pages of its own that the kernel put in its memory for `space` before its
    /// process started into that process's memory, and has the queued changes map them from
    /// there. The caller holds `moving` and the space, whose process is there now.
    ///
    /// On a host whose processes have no memory of their own for a page their guest does not map
    /// yet ([`Host::OWN_UNPLACED`]), the queued changes map the pages from the kernel's memory and
    /// the process moves them into its own after. Returns those pages: once the caller lets go of
    /// the space, it lets go of the kernel's copy of them ([`Guests::let_go_homed`]).
    #[must_use]
    fn adopt(&self, space: u64, its: &mut Space<H>) -> Vec<u64> {
        let early = std::mem::take(&mut its.early);
        its.copied.clear();
        let (Some(owners), Some(memory), Some(guest)) =
            (self.owners.get(), self.memory.get(), its.guest.clone())
        else {
            return Vec::new();
        };
        let mut moved: BTreeMap<u64, u64> = BTreeMap::new();
        for (place, at) in early {
            if owners.of(at) != Owner::Kernel {
                continue;
            }
            if H::OWN_UNPLACED {
                let mut page = vec![0u8; PAGE as usize];
                if memory.read(at, &mut page).is_err() || guest.own_write(at, place, &page).is_err()
                {
                    continue;
                }
            }
            owners.set(
                at,
                Owner::Space {
                    space,
                    guest: place,
                },
            );
            moved.insert(at, place);
        }
        if moved.is_empty() {
            return Vec::new();
        }
        if !H::OWN_UNPLACED {
            // Behind the changes that map them: pages that lie together go in one change.
            let mut runs: Vec<(u64, u64, u64)> = Vec::new();
            for (&at, &place) in &moved {
                match runs.last_mut() {
                    Some((first, guest, pages))
                        if *first + *pages * PAGE == at && *guest + *pages * PAGE == place =>
                    {
                        *pages += 1;
                    }
                    _ => runs.push((at, place, 1)),
                }
            }
            for (at, guest, pages) in runs {
                its.change(Change::Home {
                    guest,
                    pages,
                    at,
                    own: at,
                });
            }
            return moved.into_keys().collect();
        }
        let late = std::mem::take(&mut its.late);
        for change in late {
            let Change::Map {
                guest: place,
                pages,
                at,
                access,
            } = change
            else {
                its.late.push_back(change);
                continue;
            };
            let mut first = 0;
            while first < pages {
                let own =
                    |page: u64| moved.get(&(at + page * PAGE)) == Some(&(place + page * PAGE));
                let kind = own(first);
                let mut end = first + 1;
                while end < pages && own(end) == kind {
                    end += 1;
                }
                let (guest, pages, at) = (place + first * PAGE, end - first, at + first * PAGE);
                its.late.push_back(match kind {
                    true => Change::MapOwn {
                        guest,
                        pages,
                        at,
                        own: at,
                        access,
                    },
                    false => Change::Map {
                        guest,
                        pages,
                        at,
                        access,
                    },
                });
                first = end;
            }
        }
        for &at in moved.keys() {
            // The bytes are in the process now; the kernel has them brought when it touches them.
            let _ = memory.discard(at, PAGE);
            self.shut(at, 1, true);
        }
        Vec::new()
    }

    /// Lets go of the kernel's copy of the pages that [`Guests::adopt`] had the process of `space`
    /// move into its own memory, once the process has. The caller holds `moving` and not the
    /// space.
    fn let_go_homed(&self, space: u64, homed: Vec<u64>) {
        if homed.is_empty() {
            return;
        }
        let Some(memory) = self.memory.get() else {
            return;
        };
        // A process that is gone took its pages with it, and needs the kernel's copy no more.
        self.applied(space);
        for at in homed {
            let _ = memory.discard(at, PAGE);
            self.shut(at, 1, true);
        }
    }

    /// Has the bytes of the pages at `pages` be in the kernel's memory. The caller holds
    /// `moving`. `thread` waits in the kernel, if any, and is asked first.
    fn bring_pages(&self, owners: &Owners, pages: &[u64], thread: Option<u64>) {
        let mut coming: Vec<(u64, u64)> = Vec::new();
        // Pages that lie together for both sides, with the space that has them: they come in one
        // change, which costs little more than one page does.
        let mut runs: Vec<(u64, u64, u64, u64)> = Vec::new();
        for &at in pages {
            match owners.of(at) {
                Owner::Kernel => {}
                Owner::New => {
                    self.zero(at);
                    owners.set(at, Owner::Kernel);
                }
                Owner::Space { space, guest } => {
                    self.ready(at, PAGE);
                    self.shut(at, 1, false);
                    match runs.last_mut() {
                        Some((whose, from, pages, first))
                            if *whose == space
                                && *from + *pages * PAGE == guest
                                && *first + *pages * PAGE == at =>
                        {
                            *pages += 1;
                        }
                        _ => runs.push((space, guest, 1, at)),
                    }
                    coming.push((at, space));
                }
            }
        }
        for (space, guest, pages, at) in runs {
            if let Some(space) = self.space(space) {
                locked(&space).change(Change::Bring {
                    guest,
                    pages,
                    at,
                    own: at,
                });
            }
        }
        let asked: BTreeSet<u64> = coming.iter().map(|&(_, space)| space).collect();
        let gone: BTreeSet<u64> = (asked.into_iter())
            .filter(|&space| {
                !thread.is_some_and(|thread| self.applied_by(thread, space)) && !self.applied(space)
            })
            .collect();
        for (at, space) in coming {
            // What was in the memory of a process that ended by itself went with it.
            if gone.contains(&space) {
                self.zero(at);
            }
            owners.set(at, Owner::Kernel);
        }
    }

    /// Has the process of `thread`, which waits in the kernel, have the pieces of the kernel's
    /// memory that hold the `len` bytes from `at`, for it to read or write them itself. `false`
    /// when the thread or its process is gone.
    fn reach(&self, thread: u64, at: u64, len: u64) -> bool {
        let Some((space, _)) = self.thread(thread) else {
            return false;
        };
        let Some(memory) = self.memory.get() else {
            return false;
        };
        let end = at.saturating_add(len).min(memory.len());
        if let Some(its) = self.space(space) {
            let mut its = locked(&its);
            let mut piece = at - at % VIEW;
            // The process is given a piece as a page of it is mapped there; the pages are not
            // mapped, so a change that maps none brings each piece.
            while piece < end {
                its.wants(piece);
                piece += VIEW;
            }
        }
        self.applied_by(thread, space)
    }

    /// The process of `space`, when the kernel's process may read and write its own pages in its
    /// memory ([`Space::own_reachable`]). The caller holds `moving`.
    fn reachable(&self, space: u64) -> Option<Arc<H::Process>> {
        let space = self.space(space)?;
        let space = locked(&space);
        space.own_reachable().then(|| space.guest.clone()).flatten()
    }

    /// Puts a copy of the page at `from` into the page at `to` of the kernel's memory, in the
    /// memory of the process of `space`, where `to` is that process's own from then on. A space
    /// with no process yet keeps `to` in mind as its own, and the kernel makes the copy in its
    /// memory. `false` when the host did not make it. The caller holds `moving`.
    fn copy_into(&self, to: u64, from: u64, space: u64) -> bool {
        let (Some(owners), Some(memory)) = (self.owners.get(), self.memory.get()) else {
            return false;
        };
        // A page of a host file is read where the file is shown, which the kernel does.
        if to % PAGE != 0 || from % PAGE != 0 || to >= memory.len() || from >= memory.len() {
            return false;
        }
        if owners.of(to) != Owner::Kernel {
            return false;
        }
        let Some(its) = self.space(space) else {
            return false;
        };
        {
            let mut its = locked(&its);
            if its.guest.is_none() {
                its.copied.insert(to);
                return false;
            }
        }
        let Some(guest) = self.reachable(space) else {
            return false;
        };

        let mut page = vec![0u8; PAGE as usize];
        let read = match owners.of(from) {
            Owner::New => true,
            Owner::Kernel => {
                self.ready(from, PAGE);
                // SAFETY: the page is the kernel's, committed, and held by the kernel for the
                // copy; whoever else writes it races as the kernel's own copy would.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        memory.address(from),
                        page.as_mut_ptr(),
                        page.len(),
                    )
                };
                true
            }
            Owner::Space {
                space: whose,
                guest: placed,
            } => (self.reachable(whose).zip(self.own_place(whose, from)))
                .is_some_and(|(its, from)| its.own_read(from, placed, &mut page).is_ok()),
        };
        if !read {
            return false;
        }
        if !H::OWN_UNPLACED {
            // The copy goes into the kernel's page, which the process then moves into its own
            // memory, and the kernel lets go of it.
            self.ready(to, PAGE);
            // SAFETY: the page is the kernel's, committed, and nobody else has it yet.
            unsafe { std::ptr::copy_nonoverlapping(page.as_ptr(), memory.address(to), page.len()) };
            locked(&its).change(Change::Home {
                guest: 0,
                pages: 1,
                at: to,
                own: to,
            });
            if !self.applied(space) {
                return false;
            }
            owners.set(to, Owner::Space { space, guest: 0 });
            let _ = memory.discard(to, PAGE);
            self.shut(to, 1, true);
            return true;
        }
        if guest.own_write(to, 0, &page).is_err() {
            return false;
        }
        // Where the process has it is said when the kernel maps it ([`Guests::placed`]).
        owners.set(to, Owner::Space { space, guest: 0 });
        self.shut(to, 1, true);
        true
    }

    /// Writes zeros to the page at `at` in the kernel's memory.
    fn zero(&self, at: u64) {
        self.ready(at, PAGE);
        if let Some(memory) = self.memory.get() {
            // SAFETY: the page is one of the kernel's, was just committed, and nobody has its
            // bytes yet.
            unsafe { memory.address(at).write_bytes(0, PAGE as usize) };
        }
    }

    /// Has the `len` bytes from `at` be there for a process, whose touch of them nobody answers.
    fn ready(&self, at: u64, len: u64) {
        if let Some(memory) = self.memory.get().filter(|it| at < it.len()) {
            // A host that has no more to give refuses the process's touch, which ends it.
            let _ = memory.commit(at, len.min(memory.len() - at));
        }
    }

    /// In a debug build, has the kernel fault when it touches pages whose bytes are in a
    /// process and that it did not have brought.
    fn shut(&self, at: u64, pages: u64, shut: bool) {
        if !cfg!(debug_assertions) {
            return;
        }
        if let Some(memory) = self.memory.get() {
            H::shut(memory, at, pages * PAGE, shut)
                .expect("the host changes the access of a page of the kernel's memory");
        }
    }
}

/// What [`slotted`] did with a change.
struct Slotted {
    /// The whole change went into the queue.
    all: bool,
    /// How many changes the queue had after the last one that gave back pages of the process's
    /// own, if one did.
    dropped: Option<u64>,
}

/// Puts `change` into `queue`, the queue at `queue_at` of the pool, as the changes of the runs
/// of slots its pages are in, on a host whose processes keep their own pages in slots
/// ([`Host::OWN_SLOTS`]). A page that comes into the process's own memory takes the lowest free
/// slot, and one that leaves it lets go of its slot. As many runs go in as the queue has room
/// for; what is left of the change stays in `change`. `None` for a change of no page of the
/// process's own, which goes in as it is.
fn slotted(
    queue: &Changes,
    queue_at: u64,
    places: &Mutex<Places>,
    change: &mut Change,
) -> Option<Slotted> {
    let (guest, pages, at, comes) = match *change {
        Change::MapOwn {
            guest, pages, at, ..
        }
        | Change::Home {
            guest, pages, at, ..
        } => (guest, pages, at, true),
        Change::Bring {
            guest, pages, at, ..
        } => (guest, pages, at, false),
        Change::Drop { pages, at, .. } => (0, pages, at, false),
        _ => return None,
    };
    let room = queue.room();
    if room == 0 {
        return Some(Slotted {
            all: false,
            dropped: None,
        });
    }
    let counts = (queue.written(), queue.applied());
    let runs = match comes {
        true => locked(places).place(queue_at, counts, (at, pages), room),
        false => locked(places).let_go(queue_at, counts, (at, pages), room),
    };
    let mut dropped = None;
    for run in &runs {
        let own = run.slot * PAGE;
        // Where the run's first page is at the guest's addresses: 0 stays "not said".
        let guest = match guest {
            0 => 0,
            guest => guest + (run.at - at),
        };
        let (at, pages) = (run.at, run.pages);
        let one = match *change {
            Change::MapOwn { access, .. } => Change::MapOwn {
                guest,
                pages,
                at,
                own,
                access,
            },
            Change::Home { .. } => Change::Home {
                guest,
                pages,
                at,
                own,
            },
            Change::Bring { .. } => Change::Bring {
                guest,
                pages,
                at,
                own,
            },
            _ => Change::Drop { pages, at, own },
        };
        let pushed = queue.push(one);
        debug_assert!(pushed, "the queue had room for every run");
        if matches!(one, Change::Drop { .. }) {
            dropped = Some(queue.written());
        }
    }
    let end = at + pages * PAGE;
    let reached = (runs.last()).map_or(end, |run| run.at + run.pages * PAGE);
    if runs.len() as u64 == room && reached < end {
        let left = (end - reached) / PAGE;
        let guest = match guest {
            0 => 0,
            guest => guest + (reached - at),
        };
        // Its slots are chosen when it goes in: until then `own` says nothing more than `at`.
        match change {
            Change::MapOwn {
                guest: g,
                pages: p,
                at: a,
                own: o,
                ..
            }
            | Change::Home {
                guest: g,
                pages: p,
                at: a,
                own: o,
            }
            | Change::Bring {
                guest: g,
                pages: p,
                at: a,
                own: o,
            } => (*g, *p, *a, *o) = (guest, left, reached, reached),
            Change::Drop {
                pages: p,
                at: a,
                own: o,
            } => (*p, *a, *o) = (left, reached, reached),
            _ => {}
        }
        return Some(Slotted {
            all: false,
            dropped,
        });
    }
    Some(Slotted { all: true, dropped })
}

impl<H: Host> Space<H> {
    /// An empty space whose queue of changes will be in `queue_pages` pages of `memory` from
    /// `queue_at`, with no process yet.
    fn new(
        memory: Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        places: Option<Arc<Mutex<Places>>>,
    ) -> Self {
        Self {
            memory,
            queue_at,
            queue_pages,
            queue: None,
            late: VecDeque::new(),
            last_drop: None,
            early: Vec::new(),
            copied: BTreeSet::new(),
            guest: None,
            files: BTreeMap::new(),
            host_at: None,
            places,
        }
    }

    /// Queues a change behind every change before it.
    fn change(&mut self, change: Change) {
        // A page of its own that is replaced or taken away before the process starts may be
        // freed and be another's.
        if self.guest.is_none() && !self.early.is_empty() {
            if let Change::Map { guest, pages, .. }
            | Change::MapOwn { guest, pages, .. }
            | Change::Unmap { guest, pages } = change
            {
                let end = guest + pages * PAGE;
                self.early.retain(|&(at, _)| at < guest || at >= end);
            }
        }
        // Much is freed page by page, and one call to the host frees what lies together.
        if let (
            Some(Change::Drop { pages, at, own }),
            Change::Drop {
                pages: more,
                at: next,
                own: next_own,
            },
        ) = (self.late.back_mut(), change)
        {
            if *at + *pages * PAGE == next && *own + *pages * PAGE == next_own {
                *pages += more;
                return;
            }
        }
        let mut change = change;
        if !self.late.is_empty() || !self.queue(&mut change) {
            self.late.push_back(change);
        }
    }

    /// Puts a change into the queue. `false` when that has no room or is not there yet. A change
    /// of which only a part went in, as the runs of slots it is in did not all fit, is left as
    /// the part that did not.
    fn queue(&mut self, wanted: &mut Change) -> bool {
        if self.queue.is_none() {
            return false;
        }
        // A page that shows nothing any more was taken away by a change behind this one.
        let Some(change) = self.for_process(*wanted) else {
            return true;
        };
        if !self.give_for(change) {
            return false;
        }
        // A piece asked for alone went in with what `give_for` queued.
        if matches!(change, Change::Give { .. }) {
            return true;
        }
        let Some(queue) = &self.queue else {
            return false;
        };
        if let Some(places) = &self.places {
            if let Some(done) = slotted(queue, self.queue_at, places, wanted) {
                if let Some(written) = done.dropped {
                    self.last_drop = Some(written);
                }
                return done.all;
            }
        }
        if !queue.push(change) {
            return false;
        }
        if matches!(change, Change::Drop { .. }) {
            self.last_drop = Some(queue.written());
        }
        true
    }

    /// Whether the kernel's process may read and write the process's own pages in its memory:
    /// the process has applied every change that gives back pages of its own. Before that, a
    /// page there may be one whose memory goes back when the change is applied, with what was
    /// written to it since. A thread of the process applies them before its code runs on, so
    /// this is soon the case again.
    fn own_reachable(&self) -> bool {
        if (self.late.iter()).any(|change| matches!(change, Change::Drop { .. })) {
            return false;
        }
        match (self.last_drop, &self.queue) {
            (None, _) => true,
            // Counters that wrap: what is applied is at or past the last drop.
            (Some(last), Some(queue)) => queue.applied().wrapping_sub(last) < 1 << 63,
            (Some(_), None) => false,
        }
    }

    /// The change as the process takes it. To the kernel a page of a file is one of its own, in
    /// the room behind its memory. The process has no such room: it attaches the page from the
    /// file itself, of which it is given a handle when it gets the first page.
    fn for_process(&mut self, change: Change) -> Option<Change> {
        let Change::Map {
            guest,
            pages,
            at,
            access,
        } = change
        else {
            return Some(change);
        };
        // The kernel's image file's pages are of a file too ([`Pool::show_code`]).
        if at < self.memory.len() && H::file_at(&self.memory, at).is_none() {
            return Some(change);
        }
        let (file, at) = H::file_at(&self.memory, at)?;
        let file = match self.files.entry(file) {
            Entry::Occupied(given) => *given.get(),
            // It fails for a process that has ended, which needs no page.
            Entry::Vacant(place) => *place.insert(self.guest.as_ref()?.give_file(file).ok()?),
        };
        Some(Change::MapFile {
            guest,
            pages,
            file,
            at,
            access,
        })
    }

    /// Has the process be given the piece at `piece` of the kernel's memory, behind every change
    /// before.
    fn wants(&mut self, piece: u64) {
        let has = (self.guest.as_ref()).is_some_and(|guest| guest.holds_piece(&self.memory, piece));
        if !has {
            self.change(Change::Give {
                at: piece,
                handle: 0,
            });
        }
    }

    /// Queues the pieces of the kernel's memory that the process needs for `change` and does
    /// not have: it maps only the pieces that hold pages it reaches. `false` when the queue has
    /// no room for them and the change.
    fn give_for(&mut self, change: Change) -> bool {
        let (at, pages) = match change {
            Change::Map { at, pages, .. }
            | Change::Bring { at, pages, .. }
            | Change::Home { at, pages, .. } => (at, pages),
            // One the kernel's side asked for ([`Space::wants`]): the piece itself comes here.
            Change::Give { at, .. } => (at, 1),
            _ => return true,
        };
        let (Some(guest), Some(queue)) = (self.guest.clone(), &self.queue) else {
            return false;
        };
        let end = (at + pages * PAGE).min(self.memory.len());
        let mut wanted = Vec::new();
        let mut piece = at - at % VIEW;
        while piece < end {
            if let Some((handle, made)) = guest.piece_to_give(&self.memory, piece) {
                wanted.push((piece, handle, made));
            }
            piece += VIEW;
        }
        if wanted.is_empty() {
            return true;
        }
        // A piece and a stale one it replaces take two places each, and the change one more.
        if queue.room() < wanted.len() as u64 * 2 + 1 {
            return false;
        }
        for (piece, handle, made) in wanted {
            if guest.has_any_piece(piece) {
                guest.piece_taken(piece);
                queue.push(Change::Take { at: piece });
            }
            // A process that ended needs no piece; its change goes nowhere either.
            if let Ok(theirs) = guest.give_piece(piece, handle, made) {
                queue.push(Change::Give {
                    at: piece,
                    handle: theirs,
                });
            }
        }
        true
    }

    /// Moves late changes into the queue while it has room. `true` when none is left.
    fn queue_late(&mut self) -> bool {
        while let Some(&change) = self.late.front() {
            let mut change = change;
            if !self.queue(&mut change) {
                if let Some(front) = self.late.front_mut() {
                    *front = change;
                }
                return false;
            }
            self.late.pop_front();
        }
        true
    }

    /// Gets every late change into the queue through `channel`, on which a thread of the
    /// process waits for the kernel's answer. `false` when the process is gone.
    fn catch_up(&mut self, channel: &Channel) -> bool {
        if self.queue.is_none() {
            return self.late.is_empty();
        }
        while !self.queue_late() {
            // The queue is full: the process applies what is queued and says so.
            channel.reply(Reply::Apply);
            if channel.next() != Some(Request::Applied) {
                return false;
            }
        }
        true
    }
}

impl<H: Host> Spaces for Guests<H> {
    fn begin(&self, memory: &Arc<Pool>) {
        let _ = self.memory.set(memory.clone());
        let _ = self.owners.set(Owners::new(memory.len()));
        // A page that is to go into a slot is put there by its process: the kernel's process has
        // nowhere to write it beforehand.
        assert!(
            !(H::OWN_SLOTS && H::OWN_UNPLACED),
            "a host whose processes keep their own pages in slots has the process put them there"
        );
        if H::OWN_SLOTS {
            let _ = (self.places).set(Arc::new(Mutex::new(Places::new(memory.len()))));
        }
    }

    fn addresses(&self) -> (u64, u64) {
        registers::ADDRESSES
    }

    fn open(&self, queue_at: u64, queue_pages: u64) -> Option<u64> {
        let memory = self.memory.get()?.clone();
        let places = self.places.get().cloned();
        let mut held = self.held();
        held.made += 1;
        let space = held.made;
        // The process starts with the space's first thread: a space the kernel makes and
        // never runs costs no host process.
        let made = Space::new(memory, queue_at, queue_pages, places);
        held.spaces.insert(space, Arc::new(Mutex::new(made)));
        Some(space)
    }

    fn owners(&self) -> Option<&Owners> {
        self.owners.get()
    }

    fn bring(&self, at: u64, thread: Option<u64>) {
        if let Some(owners) = self.owners.get() {
            let _moving = self.moving();
            self.bring_pages(owners, &[at], thread);
        }
    }

    fn socket(&self, thread: u64, ipv6: bool, datagrams: bool) -> std::io::Result<usize> {
        let (_, known) = (self.thread(thread)).ok_or(std::io::ErrorKind::NotFound)?;
        let known = locked(&known);
        let kind = Socket {
            ipv6,
            datagrams,
            echoes: false,
        };
        known.guest.socket(&known.channel, kind)
    }

    fn echoes(&self, thread: u64, ipv6: bool) -> std::io::Result<usize> {
        let (_, known) = (self.thread(thread)).ok_or(std::io::ErrorKind::NotFound)?;
        let known = locked(&known);
        let kind = Socket {
            ipv6,
            datagrams: false,
            echoes: true,
        };
        known.guest.socket(&known.channel, kind)
    }

    fn names(&self, thread: u64, datagrams: bool) -> std::io::Result<usize> {
        let gone = std::io::ErrorKind::NotFound;
        let space = self.held().threads.get(&thread).map(|(space, _)| *space);
        let space = space.and_then(|space| self.space(space)).ok_or(gone)?;
        // The thread may be one that runs now, so it is not asked.
        let guest = locked(&space).guest.clone().ok_or(gone)?;
        guest.names(datagrams)
    }

    fn proxy(&self, thread: u64) -> std::io::Result<(usize, dsx_kernel::links::Fetch)> {
        let gone = std::io::ErrorKind::NotFound;
        let space = self.held().threads.get(&thread).map(|(space, _)| *space);
        let space = space.and_then(|space| self.space(space)).ok_or(gone)?;
        // The thread may be one that runs now, so it is not asked.
        let guest = locked(&space).guest.clone().ok_or(gone)?;
        let pipe = guest.proxy()?;
        let fetch = Box::new(move |socket| guest.fetch(socket));
        Ok((pipe, fetch))
    }

    unsafe fn own_bytes(&self, at: u64, bytes: *mut u8, len: u64, write: bool) -> bool {
        let Some(owners) = self.owners.get() else {
            return false;
        };
        let page = at / PAGE * PAGE;
        if at - page + len > PAGE {
            return false;
        }
        let _moving = self.moving();
        let Owner::Space {
            space,
            guest: placed,
        } = owners.of(page)
        else {
            return false;
        };
        let Some(guest) = self.reachable(space) else {
            return false;
        };
        let Some(at) = self.own_place(space, at) else {
            return false;
        };
        let len = len as usize;
        if write {
            // SAFETY: the caller's contract.
            let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
            guest.own_write(at, placed, bytes).is_ok()
        } else {
            // SAFETY: the caller's contract.
            let bytes = unsafe { std::slice::from_raw_parts_mut(bytes, len) };
            guest.own_read(at, placed, bytes).is_ok()
        }
    }

    fn own_copy(&self, to: u64, from: u64, thread: u64) -> bool {
        let Some((space, _)) = self.thread(thread) else {
            return false;
        };
        let _moving = self.moving();
        self.copy_into(to, from, space)
    }

    fn own_copy_for(&self, to: u64, from: u64, space: u64) -> bool {
        let _moving = self.moving();
        self.copy_into(to, from, space)
    }

    fn own_copy_beside(&self, to: u64, from: u64) -> bool {
        let Some(owners) = self.owners.get() else {
            return false;
        };
        let _moving = self.moving();
        let Owner::Space { space, .. } = owners.of(from) else {
            return false;
        };
        self.copy_into(to, from, space)
    }

    fn own_home(&self, at: u64, space: u64, guest: u64) -> bool {
        let (Some(owners), Some(memory)) = (self.owners.get(), self.memory.get()) else {
            return false;
        };
        if at % PAGE != 0 || guest % PAGE != 0 || at >= memory.len() {
            return false;
        }
        let _moving = self.moving();
        if owners.of(at) != Owner::Kernel || self.reachable(space).is_none() {
            return false;
        }
        let Some(its) = self.space(space) else {
            return false;
        };
        locked(&its).change(Change::Home {
            guest,
            pages: 1,
            at,
            own: at,
        });
        // The process copies the page while the kernel holds it still, and has it from its own
        // memory after.
        if !self.applied(space) {
            return false;
        }
        owners.set(at, Owner::Space { space, guest });
        let _ = memory.discard(at, PAGE);
        self.shut(at, 1, true);
        true
    }

    fn own_piece(&self, at: u64, space: Option<u64>) {
        if at % VIEW != 0 {
            return;
        }
        let mut own = locked(&self.own_pieces);
        match space {
            Some(space) => own.insert(at, space),
            None => own.remove(&at),
        };
    }

    fn user_word(
        &self,
        thread: u64,
        address: u64,
        op: u32,
        operand: u32,
        expected: u32,
    ) -> Option<u32> {
        let (space, _) = self.thread(thread)?;
        // The thread applies what is queued before it does it, so its pages are as the
        // kernel's tables say.
        if !self.applied_by(thread, space) {
            return None;
        }
        let (_, known) = self.thread(thread)?;
        let known = locked(&known);
        known.channel.reply(Reply::Word {
            address,
            op,
            operand,
            expected,
        });
        match known.channel.next()? {
            Request::Word(held) => held,
            _ => None,
        }
    }

    fn pieces_gone(&self, gone: &[(u64, u64)]) {
        let spaces: Vec<Arc<Mutex<Space<H>>>> = self.held().spaces.values().cloned().collect();
        for space in spaces {
            let mut space = locked(&space);
            let Some(guest) = space.guest.clone() else {
                continue;
            };
            for &(at, made) in gone {
                // The process lets go of it once it has detached what it had of it: the host
                // has the memory back then.
                if guest.piece_gone(at, made) {
                    space.change(Change::Take { at });
                }
            }
        }
    }

    fn drop_pages(&self, at: u64, pages: u64) {
        let Some(owners) = self.owners.get() else {
            return;
        };
        // A bring under way decided from the page's owner what to do with the page once the
        // process has given its bytes back, and may zero it then. The kernel may fill a page it
        // freed with a file's bytes at once, so the page is not freed before that bring is over.
        // Lock order: `moving`, then a space, then `held`.
        let _moving = self.moving();
        for page in 0..pages {
            let at = at + page * PAGE;
            let owner = owners.of(at);
            owners.set(at, Owner::Kernel);
            if let Owner::Space { space, .. } = owner {
                self.shut(at, 1, false);
                // A space whose process went on with another program, or that is closed, has
                // none of its pages any more.
                if let Some(space) = self.space(space) {
                    let mut space = locked(&space);
                    if space.guest.is_some() {
                        space.change(Change::Drop {
                            pages: 1,
                            at,
                            own: at,
                        });
                    }
                }
            }
        }
    }

    fn close(&self, space: u64, shared: bool) {
        let _timed = Timed::End {
            space,
            started: std::time::Instant::now(),
        };
        if let (true, Some(owners)) = (shared, self.owners.get()) {
            let _moving = self.moving();
            self.bring_pages(owners, &owners.held_by(space), None);
        }
        // The process ends when the last hold on it goes: its threads' and this one. That is
        // after the others can go on.
        let gone = {
            let mut held = self.held();
            let (gone, left) = (std::mem::take(&mut held.threads).into_iter())
                .partition::<BTreeMap<_, _>, _>(|(_, (whose, _))| *whose == space);
            held.threads = left;
            (gone, held.spaces.remove(&space))
        };
        drop(gone);
    }

    fn map(&self, space: u64, guest: u64, pages: u64, at: u64, access: Access) {
        let Some(memory) = self.memory.get() else {
            return;
        };
        if at < memory.len() && H::file_at(memory, at).is_some() {
            // Pages of the kernel's image file, which the process maps from the file as it does
            // any file's ([`Space::for_process`]): the kernel's description of its types (BTF),
            // which a program may map. They are no pages of the pool, so nothing is given or
            // made ready for them.
            let space_of = space;
            let Some(space) = self.space(space) else {
                return;
            };
            let end = at + pages * PAGE;
            let mut from = at;
            {
                let mut space = locked(&space);
                while from < end && H::file_at(memory, from).is_some() {
                    let to = (from - from % VIEW + VIEW).min(end);
                    space.change(Change::Map {
                        guest: guest + (from - at),
                        pages: (to - from) / PAGE,
                        at: from,
                        access,
                    });
                    from = to;
                }
            }
            if from < end {
                self.map(
                    space_of,
                    guest + (from - at),
                    (end - from) / PAGE,
                    from,
                    access,
                );
            }
            return;
        }
        if at < memory.len() {
            // Held until the changes are queued: the page is then where its entry says.
            let _moving = self.moving();
            let (runs, fresh) = self.placed(space, guest, pages, at);
            for &(from, pages, _) in runs.iter().filter(|(.., own)| !own) {
                self.ready(from, pages * PAGE);
            }
            let Some(space) = self.space(space) else {
                return;
            };
            let mut space = locked(&space);
            let early: Vec<(u64, u64)> = match space.guest.is_none() {
                true => (0..pages)
                    .map(|page| (guest + page * PAGE, at + page * PAGE))
                    .filter(|(_, at)| fresh.contains(at) || space.copied.remove(at))
                    .collect(),
                false => Vec::new(),
            };
            for (from, pages, own) in runs {
                let guest = guest + (from - at);
                space.change(if own {
                    Change::MapOwn {
                        guest,
                        pages,
                        at: from,
                        own: from,
                        access,
                    }
                } else {
                    Change::Map {
                        guest,
                        pages,
                        at: from,
                        access,
                    }
                });
            }
            // After the changes, which forget what they replace.
            space.early.extend(early);
            return;
        }
        let Some(space) = self.space(space) else {
            return;
        };
        let mut space = locked(&space);
        let end = at + pages * PAGE;
        let mut from = at;
        while from < end {
            // Pieces side by side in the room may be of different files.
            let to = (from - from % VIEW + VIEW).min(end);
            space.change(Change::Map {
                guest: guest + (from - at),
                pages: (to - from) / PAGE,
                at: from,
                access,
            });
            from = to;
        }
    }

    fn unmap(&self, space: u64, guest: u64, pages: u64) {
        if let Some(space) = self.space(space) {
            locked(&space).change(Change::Unmap { guest, pages });
        }
    }

    fn settle(&self, space: u64) {
        #[cfg(feature = "settle-dump")]
        let space_number = space;
        let Some(space) = self.space(space) else {
            return;
        };
        loop {
            // A thread that is not in its code has the changes before it runs on, so only a
            // process with one that runs is asked. A thread that starts to run meanwhile is
            // put in `running` before it looks for changes: either it is seen here, or it
            // sees the changes.
            let (guest, settled) = {
                let mut space = locked(&space);
                let Some(guest) = space.guest.clone() else {
                    return;
                };
                let runs = |(running, _): &(Arc<H::Process>, u32)| Arc::ptr_eq(running, &guest);
                if !self.running().values().any(runs) && !self.aways.has(&guest) {
                    return;
                }
                (guest, space.queue_late())
            };
            #[cfg(feature = "settle-dump")]
            let answered = {
                let counted = (self.running().values())
                    .filter(|(running, _)| Arc::ptr_eq(running, &guest))
                    .count();
                let away = self.aways.has(&guest);
                let process = guest.host_id();
                guest.settle_noting(std::time::Duration::from_secs(10), &|doing| {
                    eprintln!(
                        "settle: space {space_number} (host process {process}, {counted} thread(s) \
                         counted running, one let go: {away}) has not answered for 10 s: {doing}"
                    )
                })
            };
            #[cfg(not(feature = "settle-dump"))]
            let answered = guest.settle();
            if !answered || settled {
                return;
            }
        }
    }

    fn forget_file(&self, file: u32) {
        let spaces: Vec<(u64, Arc<Mutex<Space<H>>>)> = (self.held().spaces.iter())
            .map(|(&number, space)| (number, space.clone()))
            .collect();
        let had: Vec<(u64, Arc<H::Process>, u32)> = (spaces.into_iter())
            .filter_map(|(number, space)| {
                let mut space = locked(&space);
                let theirs = space.files.remove(&file)?;
                Some((number, space.guest.clone()?, theirs))
            })
            .collect();
        for (space, guest, theirs) in had {
            // Also a process none of whose threads runs holds the file until it has applied the
            // changes that took the pages away.
            self.applied(space);
            guest.take_file(theirs);
        }
    }

    fn pass(&self, from: u64, to: u64, thread: u64) {
        let _timed = Timed::Renew {
            from,
            to,
            started: std::time::Instant::now(),
        };
        let Some(memory) = self.memory.get() else {
            return;
        };
        let (known, old, next) = {
            let held = self.held();
            let mut theirs = held.threads.iter().filter(|(_, (space, _))| *space == from);
            let (Some((&only, (_, known))), None) = (theirs.next(), theirs.next()) else {
                return;
            };
            let (Some(old), Some(next)) = (held.spaces.get(&from), held.spaces.get(&to)) else {
                return;
            };
            if only != thread {
                return;
            }
            (known.clone(), old.clone(), next.clone())
        };
        // Pages move into the process's memory only while no other page moves.
        let early = { !locked(&next).early.is_empty() };
        let _moving = early.then(|| self.moving());
        let known = locked(&known);
        let (mut old, mut next) = (locked(&old), locked(&next));
        if next.guest.is_some() {
            return;
        }
        let (changes_at, changes_pages) = (next.queue_at, next.queue_pages);
        // The process has the new queue's piece through the old queue, before it reads the new
        // one.
        old.wants(changes_at - changes_at % VIEW);
        if !old.catch_up(&known.channel) {
            return;
        }
        known.channel.reply(Reply::Apply);
        if known.channel.next() != Some(Request::Applied) {
            return;
        }
        // The thread waits in the kernel, in the call that brings the new program.
        known.channel.reply(Reply::Renew {
            changes_at,
            changes_pages,
        });
        if known.channel.next() != Some(Request::Renewed) {
            return;
        }
        old.queue = None;
        next.queue = Some(Changes::new(memory.clone(), changes_at, changes_pages));
        next.guest = old.guest.take();
        if let Some(guest) = &next.guest {
            guest.renewed();
        }
        // The new program's map may have the host's pages elsewhere.
        if let (Some(guest), Some(address)) = (&next.guest, next.host_at) {
            if old.host_at != Some(address) {
                guest.place_host(address);
            }
        }
        let homed = self.adopt(to, &mut next);
        next.files = std::mem::take(&mut old.files);
        if let Some((space, _)) = self.held().threads.get_mut(&thread) {
            *space = to;
        }
        drop((known, old, next));
        self.let_go_homed(to, homed);
    }

    fn thread_open(&self, space: u64) -> Option<u64> {
        let memory = self.memory.get()?.clone();
        let its_space = self.space(space)?;
        let mut started = None;
        // A space with no process yet has its host process started while nothing is held:
        // the host takes milliseconds to make a process, and every other process's pages
        // would wait for it under `moving`.
        let (guest, channel, homed, _moving) = loop {
            let unstarted = {
                let known = locked(&its_space);
                (known.guest.is_none()).then_some((
                    known.queue_at,
                    known.queue_pages,
                    known.host_at,
                ))
            };
            let mut fresh = match unstarted {
                Some((queue_at, queue_pages, host_at)) => {
                    let starting = std::time::Instant::now();
                    let guest = (self.host)
                        .start(&memory, queue_at, queue_pages, host_at)
                        .ok()?;
                    started = Some(starting);
                    Some((Arc::new(guest), host_at))
                }
                None => None,
            };
            // Pages move into the new process's memory only while no other page moves.
            let early = fresh.is_some() && !locked(&its_space).early.is_empty();
            let moving = early.then(|| self.moving());
            let mut known = locked(&its_space);
            // Another thread of the space may have started its process meanwhile: that one
            // stays, and the one started here ends when it is let go of.
            match (known.guest.clone(), fresh.take()) {
                (None, Some((guest, host_at))) => {
                    // Its queue does not move while it has no process; where the host's pages
                    // are may have.
                    known.queue = Some(Changes::new(
                        memory.clone(),
                        known.queue_at,
                        known.queue_pages,
                    ));
                    known.guest = Some(guest.clone());
                    if let Some(address) = known.host_at.filter(|&now| Some(now) != host_at) {
                        guest.place_host(address);
                    }
                    let homed = self.adopt(space, &mut known);
                    let channel = guest.channel();
                    break (guest, channel, homed, moving);
                }
                // Its process went on with another program meanwhile: it has none again.
                (None, None) => continue,
                // Also when every thread of it has ended: the kernel starts a thread here when
                // it first runs it, and those before it may have ended by then.
                (Some(guest), _) => {
                    let channel = guest.thread().ok()?;
                    break (guest, channel, Vec::new(), moving);
                }
            }
        };
        self.let_go_homed(space, homed);
        drop(_moving);
        // A thread whose code needs pages of the host's starts once it has them
        // ([`Spaces::place_thread_host`]), and says where it runs then.
        let place = match self.host.host_thread_pages() {
            0 => {
                let asked = std::time::Instant::now();
                let Some(Request::Start { place }) = channel.next() else {
                    return None;
                };
                if let Some(starting) = started {
                    let now = std::time::Instant::now();
                    lives::started(space, now - starting);
                    eprintln!(
                        "guest process started in {} us: {}, first word {} us",
                        (now - starting).as_micros(),
                        guest.start_steps(),
                        (now - asked).as_micros()
                    );
                }
                Some(place)
            }
            _ => None,
        };
        let mut held = self.held();
        held.made += 1;
        let thread = held.made;
        let made = Thread {
            guest,
            channel,
            place,
            host_at: None,
            owed: Owed::Nothing,
        };
        held.threads
            .insert(thread, (space, Arc::new(Mutex::new(made))));
        Some(thread)
    }

    fn thread_close(&self, thread: u64) {
        // The kernel's task closes its thread itself, so it does not wait for it meanwhile.
        locked(&self.aways.held).threads.remove(&thread);
        let gone = self.held().threads.remove(&thread);
        if let Some((_, thread)) = gone {
            let thread = locked(&thread);
            thread.channel.reply(Reply::End);
            thread.guest.thread_ended(&thread.channel, thread.host_at);
        }
    }

    fn run(
        &self,
        processor: usize,
        thread: u64,
        registers: &mut Registers,
        set: bool,
        waiting: &AtomicU64,
    ) -> Left {
        let Some((space, known)) = self.thread(thread) else {
            return Left::Gone;
        };
        // The thread is this processor's until it is back: nobody else has a word for it.
        let mut known = locked(&known);
        // A thread that never started has no code to run: the host was not told where its
        // pages of the host's are.
        let Some(place) = known.place else {
            return Left::Gone;
        };
        // The kernel's newest word about the registers replaces an answer not yet had.
        if set {
            known.owed = Owed::Frame(to_frame(registers));
        } else if matches!(known.owed, Owed::Result) {
            known.owed = Owed::Returned(registers[registers::RESULT]);
        }
        // A thread that was let go and asked: what it asked is taken first, and nothing is
        // answered before.
        let away = locked(&self.aways.held).threads.remove(&thread);
        if away.is_some() {
            let request = known.channel.next();
            return left(request, registers, &mut known.owed);
        }
        // Before it looks for changes, for `settle`. From here an interrupt takes the
        // thread out of its code, too.
        self.running()
            .insert(processor, (known.guest.clone(), place));
        let caught_up =
            (self.space(space)).is_some_and(|space| locked(&space).catch_up(&known.channel));
        if !caught_up {
            self.running().remove(&processor);
            return Left::Gone;
        }
        // An interrupt that waits already is seen now, and the thread keeps what it is owed
        // for its next run.
        if waiting.load(Ordering::Acquire) != 0 {
            self.running().remove(&processor);
            return Left::Interrupt;
        }
        let owed = std::mem::replace(&mut known.owed, Owed::Nothing);
        let reply = match owed {
            Owed::Frame(frame) => Reply::SetFrame(*frame),
            Owed::Returned(result) => Reply::Return(result),
            Owed::Nothing | Owed::Result => Reply::Resume,
        };
        if self.host.runs_free() {
            // Kept before the thread can ask, so its bell finds it.
            locked(&self.aways.held).threads.insert(
                thread,
                Away {
                    channel: known.channel.clone(),
                    guest: known.guest.clone(),
                    place,
                    task: None,
                    asked: false,
                },
            );
            known.channel.let_go(reply);
            self.running().remove(&processor);
            return Left::Away;
        }
        known.channel.reply(reply);
        let request = known.channel.next();
        self.running().remove(&processor);
        left(request, registers, &mut known.owed)
    }

    fn interrupt(&self, processor: usize) {
        if let Some((guest, place)) = self.running().get(&processor) {
            guest.stop(*place);
        }
    }

    fn wait(&self, thread: u64, task: u64) -> spaces::Waited {
        let mut held = locked(&self.aways.held);
        let AwaysHeld { threads, woken } = &mut *held;
        let Some(away) = threads.get_mut(&thread) else {
            return spaces::Waited::Asked;
        };
        if away.asked || away.channel.asked() {
            away.asked = true;
            // A task kept before the thread's bell was heard is given back, to be let go of.
            if let Some(kept) = away.task.take() {
                woken.push_back(kept);
                drop(held);
                self.aways.wake();
            }
            return spaces::Waited::Asked;
        }
        if away.task.is_some() {
            return spaces::Waited::Held;
        }
        away.task = Some(task);
        spaces::Waited::Kept
    }

    fn take(&self, thread: u64) {
        let held = locked(&self.aways.held);
        if let Some(away) = held.threads.get(&thread).filter(|away| !away.asked) {
            away.guest.stop(away.place);
        }
    }

    fn woken(&self, tasks: &mut [u64]) -> usize {
        let mut held = locked(&self.aways.held);
        let count = tasks.len().min(held.woken.len());
        for (place, task) in tasks.iter_mut().zip(held.woken.drain(..count)) {
            *place = task;
        }
        count
    }

    fn on_wake(&self, wake: Box<dyn Fn() + Send + Sync>) {
        if !self.host.runs_free() || self.aways.wake.set(wake).is_err() {
            return;
        }
        let aways = self.aways.clone();
        self.host.on_asked(Box::new(move || aways.rung()));
    }

    fn registers(&self, thread: u64, registers: &mut Registers) -> bool {
        let Some((_, known)) = self.thread(thread) else {
            return false;
        };
        let known = locked(&known);
        // A frame the thread has not had yet is what its registers are.
        if let Owed::Frame(frame) = &known.owed {
            from_frame(frame, registers);
            return true;
        }
        known.channel.reply(Reply::WantFrame);
        let Some(Request::Frame(frame)) = known.channel.next() else {
            return false;
        };
        from_frame(&frame, registers);
        if let Owed::Returned(result) = known.owed {
            registers[registers::RESULT] = result;
        }
        true
    }

    fn extended(&self, thread: u64, at: u64, capacity: u64) -> Option<(u64, u64)> {
        self.ready(at, capacity);
        if !self.reach(thread, at, capacity) {
            return None;
        }
        let (_, known) = self.thread(thread)?;
        let known = locked(&known);
        known
            .channel
            .reply(Reply::WantExtended { at, len: capacity });
        match known.channel.next()? {
            Request::Extended { len, features } if len != 0 => Some((len, features)),
            _ => None,
        }
    }

    fn set_extended(&self, thread: u64, at: u64, len: u64) -> bool {
        if !self.reach(thread, at, len) {
            return false;
        }
        let Some((_, known)) = self.thread(thread) else {
            return false;
        };
        let known = locked(&known);
        known.channel.reply(Reply::SetExtended { at, len });
        known.channel.next() == Some(Request::ExtendedSet { taken: true })
    }

    fn set_debug(&self, thread: u64, words: [u64; DEBUG_WORDS]) -> bool {
        let Some((_, known)) = self.thread(thread) else {
            return false;
        };
        let known = locked(&known);
        known.channel.reply(registers::debug_reply(words));
        known.channel.next() == Some(Request::DebugSet { taken: true })
    }

    fn set_keys(&self, thread: u64, keys: [u64; KEY_WORDS], enabled: u64) -> bool {
        let Some(reply) = registers::keys_reply(keys, enabled) else {
            return false;
        };
        let Some((_, known)) = self.thread(thread) else {
            return false;
        };
        let known = locked(&known);
        known.channel.reply(reply);
        known.channel.next() == Some(Request::KeysSet { taken: true })
    }

    fn vector_length(&self) -> u64 {
        registers::vector_length()
    }

    fn passes(&self) -> bool {
        self.host.passes()
    }

    fn pass_file(&self, thread: u64, fd: u64, file: &std::fs::File, rights: u8) -> i64 {
        let Some((_, known)) = self.thread(thread) else {
            return GONE;
        };
        let known = locked(&known);
        known.guest.pass_file(&known.channel, fd, file, rights)
    }

    fn map_file(
        &self,
        thread: u64,
        address: u64,
        length: u64,
        file: &std::fs::File,
        offset: u64,
        access: u64,
    ) -> i64 {
        let Some((_, known)) = self.thread(thread) else {
            return GONE;
        };
        let known = locked(&known);
        (known.guest).map_file(&known.channel, address, length, file, offset, access)
    }

    fn give_file(&self, thread: u64, file: &std::fs::File) -> i64 {
        let Some((_, known)) = self.thread(thread) else {
            return GONE;
        };
        let known = locked(&known);
        known.guest.hold_file(&known.channel, file)
    }

    fn call_away(&self, thread: u64, number: u64, arguments: [u64; 6]) -> i64 {
        let Some((_, known)) = self.thread(thread) else {
            return GONE;
        };
        let known = locked(&known);
        let Some(place) = known.place else {
            return GONE;
        };
        let call = Reply::Host(dsx_syscall::Call {
            number,
            arguments,
            next: 0,
        });
        if self.host.runs_free() {
            // Kept before the thread can ask, so its bell finds it.
            locked(&self.aways.held).threads.insert(
                thread,
                Away {
                    channel: known.channel.clone(),
                    guest: known.guest.clone(),
                    place,
                    task: None,
                    asked: false,
                },
            );
            known.channel.let_go(call);
            1
        } else {
            // Its answer waits on the channel for `called`.
            known.channel.reply(call);
            0
        }
    }

    fn called(&self, thread: u64) -> i64 {
        locked(&self.aways.held).threads.remove(&thread);
        let Some((_, known)) = self.thread(thread) else {
            return GONE;
        };
        let known = locked(&known);
        match known.channel.next() {
            Some(Request::Done(result)) => result as i64,
            _ => GONE,
        }
    }

    fn drop_own(&self, thread: u64, own: u64) {
        if let Some((_, known)) = self.thread(thread) {
            let known = locked(&known);
            known.guest.drop_own(&known.channel, own);
        }
    }

    fn fetch_file(&self, thread: u64, fd: u64) -> std::io::Result<std::fs::File> {
        let (_, known) = self
            .thread(thread)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
        let guest = locked(&known).guest.clone();
        guest.fetch_file(fd)
    }

    fn pass_rights(&self, space: u64, fd: u64, rights: u8) {
        if let Some(guest) = self.process_of(space) {
            guest.pass_rights(fd, rights);
        }
    }

    fn pass_close(&self, thread: u64, fd: u64) {
        if let Some((_, known)) = self.thread(thread) {
            let known = locked(&known);
            known.guest.pass_close(&known.channel, fd);
        }
    }

    fn pass_command(&self, space: u64, fd: u64, command: u32) -> bool {
        (self.process_of(space)).is_some_and(|guest| guest.pass_command(fd, command))
    }

    fn pass_judge(&self, program: &[u64], narrowed: &mut [u64; NARROWED_WORDS]) -> bool {
        self.host.pass_judge(program, narrowed)
    }

    fn pass_narrow(
        &self,
        thread: u64,
        narrowed: &[u64; NARROWED_WORDS],
        all: bool,
        all_threads: bool,
    ) {
        if let Some((_, known)) = self.thread(thread) {
            let known = locked(&known);
            (known.guest).pass_narrow(&known.channel, narrowed, all, all_threads);
        }
    }

    fn clear_tid(&self, thread: u64, address: u64) {
        if let Some((_, known)) = self.thread(thread) {
            let known = locked(&known);
            known.guest.clear_tid(&known.channel, address);
        }
    }

    fn host_pages(&self) -> u64 {
        (self.memory.get()).map_or(0, |memory| self.host.host_pages(memory))
    }

    fn host_thread_pages(&self) -> u64 {
        self.host.host_thread_pages()
    }

    fn place_host(&self, space: u64, address: u64) {
        let Some(space) = self.space(space) else {
            return;
        };
        let guest = {
            let mut space = locked(&space);
            // A space with no process yet starts it knowing this ([`Host::start`]).
            space.host_at = Some(address);
            space.guest.clone()
        };
        if let Some(guest) = guest {
            guest.place_host(address);
        }
    }

    fn place_thread_host(&self, thread: u64, address: u64) {
        let Some((_, known)) = self.thread(thread) else {
            return;
        };
        let mut known = locked(&known);
        // A thread that runs with its pages there already, as after it went on with another
        // program, has nothing to do.
        if known.host_at == Some(address) {
            return;
        }
        known.host_at = Some(address);
        known.guest.place_thread_host(&known.channel, address);
        if known.place.is_none() {
            if let Some(Request::Start { place }) = known.channel.next() {
                known.place = Some(place);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_arch = "x86_64")]
    use dsx_kernel::spaces;
    #[cfg(target_arch = "x86_64")]
    use dsx_syscall::Call;

    /// A host that starts no process: what these tests ask of a space needs none.
    struct NoHost;

    /// A process that is never started.
    struct NoProcess;

    impl Host for NoHost {
        type Process = NoProcess;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            _host_at: Option<u64>,
        ) -> std::io::Result<NoProcess> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    impl Process for NoProcess {
        fn channel(&self) -> Arc<Channel> {
            unreachable!("no process starts in these tests")
        }

        fn thread(&self) -> std::io::Result<Arc<Channel>> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn settle(&self) -> bool {
            false
        }

        fn stop(&self, _place: u32) {}

        fn own_read(&self, _at: u64, _guest: u64, _into: &mut [u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn own_write(&self, _at: u64, _guest: u64, _bytes: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }

        fn give_file(&self, _file: u32) -> std::io::Result<u32> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    fn space(queue: bool) -> Space<NoHost> {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let mut space = Space::new(pool.clone(), 0, 1, None);
        if queue {
            space.queue = Some(Changes::new(pool, 0, 1));
        }
        space
    }

    /// The guest processes of [`ProbeHost`], which it looks at while it starts a process.
    static PROBED: OnceLock<&'static Guests<ProbeHost>> = OnceLock::new();

    /// A host that starts no process, and says whether any page could move while it was
    /// asked to start one.
    struct ProbeHost(Mutex<Option<bool>>);

    impl Host for ProbeHost {
        type Process = NoProcess;

        fn start(
            &self,
            _pool: &Arc<Pool>,
            _queue_at: u64,
            _queue_pages: u64,
            _host_at: Option<u64>,
        ) -> std::io::Result<NoProcess> {
            let free = PROBED.get().unwrap().moving.try_lock().is_ok();
            *locked(&self.0) = Some(free);
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    /// A space with its queue, on a host whose processes keep their own pages in slots.
    fn slotted_space() -> Space<NoHost> {
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        let places = Arc::new(Mutex::new(Places::new(pool.len())));
        let mut space = Space::new(pool.clone(), 0, 1, Some(places));
        space.queue = Some(Changes::new(pool, 0, 1));
        space
    }

    fn own(guest: u64, pages: u64, at: u64) -> Change {
        Change::MapOwn {
            guest,
            pages,
            at,
            own: at,
            access: Access::READ_WRITE,
        }
    }

    #[test]
    fn fr48_pages_move_while_a_host_process_starts() {
        let guests: &'static Guests<ProbeHost> =
            Box::leak(Box::new(Guests::with_host(ProbeHost(Mutex::new(None)))));
        assert!(PROBED.set(guests).is_ok());
        let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        guests.begin(&pool);
        let space = guests.open(0, 1).unwrap();
        // A page the kernel put in the space's memory before its process started.
        locked(&guests.space(space).unwrap()).early.push((0, PAGE));
        assert_eq!(guests.thread_open(space), None);
        assert_eq!(
            *locked(&guests.host.0),
            Some(true),
            "nothing that moves pages waits for the host to make a process"
        );
    }

    #[test]
    fn fr48_own_pages_far_apart_in_the_pool_lie_side_by_side_in_the_process() {
        let mut space = slotted_space();
        space.change(own(0x10000, 1, 5 * PAGE));
        space.change(own(0x20000, 2, 40 * PAGE));
        space.change(Change::Drop {
            pages: 1,
            at: 5 * PAGE,
            own: 5 * PAGE,
        });
        // The slot let go of is not free before the process applied the change that let go.
        space.change(own(0x30000, 1, 9 * PAGE));
        let queue = space.queue.as_ref().unwrap();
        let sent = queue.take();
        assert_eq!(
            sent,
            [
                Change::MapOwn {
                    guest: 0x10000,
                    pages: 1,
                    at: 5 * PAGE,
                    own: 0,
                    access: Access::READ_WRITE,
                },
                Change::MapOwn {
                    guest: 0x20000,
                    pages: 2,
                    at: 40 * PAGE,
                    own: PAGE,
                    access: Access::READ_WRITE,
                },
                Change::Drop {
                    pages: 1,
                    at: 5 * PAGE,
                    own: 0,
                },
                Change::MapOwn {
                    guest: 0x30000,
                    pages: 1,
                    at: 9 * PAGE,
                    own: 3 * PAGE,
                    access: Access::READ_WRITE,
                },
            ]
        );
        // Applied now: the lowest slot is free again, and the next page takes it.
        space.change(own(0x40000, 1, 50 * PAGE));
        assert_eq!(
            space.queue.as_ref().unwrap().take(),
            [Change::MapOwn {
                guest: 0x40000,
                pages: 1,
                at: 50 * PAGE,
                own: 0,
                access: Access::READ_WRITE,
            }]
        );
    }

    #[test]
    fn fr48_own_pages_that_do_not_lie_together_in_slots_go_as_several_changes() {
        let mut space = slotted_space();
        // A page is brought from a process that is there: a change that reaches the kernel's
        // memory waits for the process to have the pieces it needs ([`Space::give_for`]).
        space.guest = Some(Arc::new(NoProcess));
        space.change(own(0x10000, 1, 6 * PAGE));
        space.change(own(0x20000, 1, 8 * PAGE));
        space.queue.as_ref().unwrap().take();
        // Pages 6 to 8 of the pool: 6 and 8 have slots 0 and 1, 7 takes slot 2.
        space.change(Change::Bring {
            guest: 0x50000,
            pages: 3,
            at: 6 * PAGE,
            own: 6 * PAGE,
        });
        let sent = space.queue.as_ref().unwrap().take();
        assert_eq!(
            sent,
            [
                Change::Bring {
                    guest: 0x50000,
                    pages: 1,
                    at: 6 * PAGE,
                    own: 0,
                },
                Change::Bring {
                    guest: 0x50000 + 2 * PAGE,
                    pages: 1,
                    at: 8 * PAGE,
                    own: PAGE,
                },
            ],
            "a page in no slot is not the process's to bring"
        );
    }

    #[test]
    fn fr48_a_change_whose_runs_do_not_fit_waits_with_what_is_left_of_it() {
        let mut space = slotted_space();
        space.change(own(0x10000, 1, 21 * PAGE));
        space.queue.as_ref().unwrap().take();
        // Room for one change alone.
        while space.queue.as_ref().unwrap().room() > 1 {
            space.change(Change::Unmap {
                guest: 0x90000,
                pages: 1,
            });
        }
        // Pages 20 to 22: 21 keeps slot 0, 20 and 22 take slots 1 and 2, so three runs.
        space.change(own(0x20000, 3, 20 * PAGE));
        assert_eq!(
            space.late.iter().copied().collect::<Vec<_>>(),
            [own(0x20000 + PAGE, 2, 21 * PAGE)],
            "what did not fit waits"
        );
        let sent = space.queue.as_ref().unwrap().take();
        assert_eq!(
            sent.last(),
            Some(&Change::MapOwn {
                guest: 0x20000,
                pages: 1,
                at: 20 * PAGE,
                own: PAGE,
                access: Access::READ_WRITE,
            })
        );
        assert!(space.queue_late());
        let rest = space.queue.as_ref().unwrap().take();
        let slots: Vec<u64> = (rest.iter())
            .map(|change| match change {
                Change::MapOwn { at, own, .. } => (at / PAGE) * 100 + own / PAGE,
                _ => u64::MAX,
            })
            .collect();
        assert_eq!(slots, [2100, 2202]);
    }

    #[test]
    fn fr48_pages_freed_side_by_side_go_to_the_process_as_one_change() {
        let mut space = space(false);
        space.change(Change::Drop {
            pages: 1,
            at: 0,
            own: 0,
        });
        space.change(Change::Drop {
            pages: 2,
            at: PAGE,
            own: PAGE,
        });
        space.change(Change::Drop {
            pages: 1,
            at: 3 * PAGE,
            own: 3 * PAGE,
        });
        // Not beside the run before it.
        space.change(Change::Drop {
            pages: 1,
            at: 8 * PAGE,
            own: 8 * PAGE,
        });
        space.change(Change::Unmap { guest: 0, pages: 1 });
        // A change between them keeps them apart.
        space.change(Change::Drop {
            pages: 1,
            at: 9 * PAGE,
            own: 9 * PAGE,
        });
        let late: Vec<Change> = space.late.iter().copied().collect();
        assert_eq!(
            late,
            [
                Change::Drop {
                    pages: 4,
                    at: 0,
                    own: 0
                },
                Change::Drop {
                    pages: 1,
                    at: 8 * PAGE,
                    own: 8 * PAGE,
                },
                Change::Unmap { guest: 0, pages: 1 },
                Change::Drop {
                    pages: 1,
                    at: 9 * PAGE,
                    own: 9 * PAGE,
                },
            ]
        );
    }

    #[test]
    fn fr48_own_pages_are_reachable_once_every_drop_before_is_applied() {
        let mut space = space(true);
        assert!(space.own_reachable(), "nothing was given back");

        space.change(Change::Drop {
            pages: 1,
            at: VIEW,
            own: VIEW,
        });
        assert!(space.late.is_empty(), "the drop went into the queue");
        assert!(!space.own_reachable(), "the drop is not applied");

        space.queue.as_ref().unwrap().apply(|_| ());
        assert!(space.own_reachable(), "the drop is applied");

        // The counters wrap: what is applied is past the last drop.
        space.last_drop = Some(u64::MAX);
        assert!(space.own_reachable());

        // A drop that waits to go into the queue is not applied either.
        space.last_drop = None;
        space.late.push_back(Change::Drop {
            pages: 1,
            at: VIEW,
            own: VIEW,
        });
        assert!(!space.own_reachable());

        // With no queue, the process has applied nothing.
        let mut gone = self::space(false);
        gone.last_drop = Some(0);
        assert!(!gone.own_reachable());
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn fr48_a_threads_request_is_why_it_left_its_code_for_the_kernel() {
        let call = Call {
            number: 202,
            arguments: [1, 2, 3, 4, 5, 6],
            next: 0x4000,
        };
        let mut registers: Registers = [0; spaces::REGISTERS];
        let mut owed = Owed::Nothing;
        let left_with = left(Some(Request::Syscall(call)), &mut registers, &mut owed);
        assert_eq!(left_with, Left::Syscall);
        assert_eq!(registers[spaces::ORIG_AX], 202);
        let arguments: Vec<u64> = spaces::ARGUMENTS.iter().map(|&at| registers[at]).collect();
        assert_eq!(arguments, [1, 2, 3, 4, 5, 6]);
        assert_eq!(registers[spaces::IP], 0x4000);
        assert!(matches!(owed, Owed::Result), "a call is owed its result");

        let mut owed = Owed::Nothing;
        let mut registers: Registers = [0; spaces::REGISTERS];
        let broke = Request::Broke {
            call,
            result: 512u64.wrapping_neg(),
        };
        assert_eq!(
            left(Some(broke), &mut registers, &mut owed),
            Left::Broken {
                number: 202,
                result: 512u64.wrapping_neg()
            }
        );
        assert_eq!(registers[spaces::AX], 512u64.wrapping_neg());
        assert_eq!(registers[spaces::ORIG_AX], 202);
        assert!(matches!(owed, Owed::Result));

        let mut owed = Owed::Nothing;
        let touched = |write, execute| Request::Memory {
            address: 0x1000,
            write,
            execute,
        };
        let access = |read, write, execute| Left::Memory {
            address: 0x1000,
            access: Access {
                read,
                write,
                execute,
            },
        };
        let mut left_for = |request| left(Some(request), &mut registers, &mut owed);
        assert_eq!(left_for(touched(false, false)), access(true, false, false));
        assert_eq!(left_for(touched(true, false)), access(false, true, false));
        assert_eq!(left_for(touched(false, true)), access(false, false, true));
        assert_eq!(
            left_for(Request::Fault { vector: 14 }),
            Left::Fault { vector: 14 }
        );
        assert_eq!(
            left_for(Request::Debug { status: 0x4000 }),
            Left::Debug { status: 0x4000 }
        );
        assert_eq!(left_for(Request::Stopped), Left::Interrupt);
        // Nothing a thread says on its way back from its code means anything else.
        assert_eq!(left_for(Request::Applied), Left::Gone);
        assert_eq!(left_for(Request::Start { place: 0 }), Left::Gone);
        assert!(
            matches!(owed, Owed::Nothing),
            "only a call is owed a result"
        );
        assert_eq!(left(None, &mut registers, &mut owed), Left::Gone);
    }
}
