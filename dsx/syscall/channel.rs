//! The way a system call takes from a guest process to the guest's kernel and back.
//!
//! The kernel is another host process, so a call crosses a process boundary twice. A channel
//! is one call's worth of memory that both processes map, and one channel serves one guest
//! thread: the thread that left the compartment writes into it why it left (a [`Request`]),
//! the kernel's thread for that guest thread reads it and writes what the guest thread does
//! next (a [`Reply`]).
//!
//! Each side first waits for the other by reading the shared memory for a short, bounded time,
//! and only then sleeps until the other side wakes it. While calls follow each other closely,
//! neither side sleeps, and a call costs no trip through the host's scheduler. When they stop,
//! both sides are asleep and nothing runs.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(windows)]
#[path = "channel.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "channel.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "channel.macos.rs"]
mod host;

/// How many arguments a system call carries.
pub const ARGUMENTS: usize = 6;

/// One system call: its number and its arguments, as the guest's code left them in registers,
/// and the address of the instruction behind it. The kernel's filters of calls may ask where a
/// call was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    pub number: u64,
    pub arguments: [u64; ARGUMENTS],
    pub next: u64,
}

/// How many registers a frame has room for: enough for every processor this runs on.
pub const FRAME: usize = 40;

/// A thread's registers, in the order its processor's module gives.
pub type Frame = [u64; FRAME];

/// How many words an ARM64 thread's debug registers are ([`Reply::SetDebugPairs`]).
pub const DEBUG_PAIRS: usize = 64;

/// How many words an ARM64 thread's pointer authentication keys are ([`Reply::SetKeys`]): five
/// keys of two words each.
pub const KEYS: usize = 10;

/// How many words the shared memory has for a request or a reply: room for the longest.
const WORDS: usize = if FRAME > DEBUG_PAIRS {
    FRAME
} else {
    DEBUG_PAIRS
};

/// Why a guest thread left its compartment, or what it has done since the kernel's last
/// reply.
///
/// A frame is carried in the value itself, not behind a pointer: on a host whose guest threads
/// are taken in by a signal (Linux), the thread's side runs in the signal's handler, which takes
/// no memory from the heap.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The thread exists and has no registers yet. `place` is where in the process's
    /// compartment it runs: what the kernel marks on the process's line of stops
    /// ([`crate::Stops::stop`]) to stop this thread.
    Start { place: u32 },
    /// The code made a system call.
    Syscall(Call),
    /// The host's kernel broke off `call`, which it carried out for the code itself, when the
    /// kernel asked to have the thread: the call returned `result` (`-ERESTARTSYS`,
    /// `-ERESTARTNOINTR` or `-ERESTART_RESTARTBLOCK`, negated as a raw call returns it), and the
    /// registers stand after its instruction. The kernel makes it again or ends it as Linux
    /// does with a call a signal broke off: again, it is the host's kernel that makes it.
    Broke { call: Call, result: u64 },
    /// The code touched an address in a way nothing attached there allows.
    Memory {
        address: u64,
        write: bool,
        execute: bool,
    },
    /// The processor raised an exception: an x86-64 one, by its vector.
    Fault { vector: u8 },
    /// The ARM64 processor raised an exception, which `syndrome` says (ESR_EL1, with its
    /// class in bits 26 to 31) and which touched `address` (FAR_EL1) when its class has one.
    Exception { syndrome: u64, address: u64 },
    /// The processor raised the debug exception, and said `status` of it, as the bits of DR6:
    /// which breakpoint the code met, or that it ran one instruction.
    Debug { status: u64 },
    /// Whether the thread took the debug registers the kernel gave ([`Reply::SetDebug`]). It
    /// does not when its processor refuses them, and is then as it was.
    DebugSet { taken: bool },
    /// Whether the ARM64 thread took the pointer authentication keys the kernel gave
    /// ([`Reply::SetKeys`]). It does not when its processor gives it no keys of its own, and is
    /// then as it was.
    KeysSet { taken: bool },
    /// The changes to the address space that the kernel asked to have applied are applied.
    Applied,
    /// The frame the kernel asked for.
    Frame(Frame),
    /// Said on a process's control channel: the process waits for the next thread to start
    /// ([`Reply::Spawn`]). The thread it started before runs, and waits on its own channel.
    Spawned,
    /// The thread's extended state is in the pool where the kernel asked for it, `len` bytes
    /// of an XSAVE area in the standard form, with the parts `features` names (as the bits
    /// of XCR0). `len` is 0 when the place the kernel gave does not hold the area.
    Extended { len: u64, features: u64 },
    /// Whether the thread took the extended state the kernel gave. It does not when the area
    /// is not one the thread can have, and is then as it was.
    ExtendedSet { taken: bool },
    /// The process has nothing in its address space any more and takes its changes from the
    /// queue that [`Reply::Renew`] named.
    Renewed,
    /// The socket the kernel asked for, as a handle of the process, or the host's error number
    /// when it has none. The process closes its handle when it has the next reply.
    Socket(Result<usize, i32>),
    /// What the word the kernel asked about held before the thread changed it
    /// ([`Reply::Word`]), or `None` when no page the process may write is there.
    Word(Option<u32>),
    /// What the host's kernel returned for a call the kernel had the thread make
    /// ([`Reply::Host`]), or for a descriptor it had the thread take
    /// ([`Reply::TakeDescriptor`]) or a filter it had it add ([`Reply::Narrow`]): the value, or the
    /// error's number negated, as a raw system call returns it.
    Done(u64),
    /// The kernel asked the thread to stop, and it left its code between two instructions.
    ///
    /// A stop that meets a thread on its way to the kernel for another reason is not lost:
    /// that request comes first, and this one follows it, at the latest when the thread's
    /// code would run on. So after a stop the kernel always hears from the thread, and may
    /// hear this once more than it still cares for; [`Reply::Resume`] is the answer then.
    Stopped,
}

/// What a guest thread does next. Before it runs code again, it applies the changes the
/// kernel queued for its process's address space. A frame is carried in the value, as in
/// [`Request`].
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Return from the system call with this result.
    Return(u64),
    /// Run on as the thread stands: after a fault the kernel mended.
    Resume,
    /// Apply the queued changes now and say [`Request::Applied`]: the kernel needs room in
    /// the queue before it can go on with the same call. Also sent on a process's control
    /// channel, when what is queued must hold for a thread whose code runs meanwhile.
    Apply,
    /// Send the thread's frame.
    WantFrame,
    /// Run on with exactly this frame.
    SetFrame(Frame),
    /// Write the thread's extended state (its floating point and vector registers, as an
    /// XSAVE area in the standard form) into the pool at `at`, where `len` bytes are free
    /// for it, and say [`Request::Extended`]. It is what a signal's frame holds.
    WantExtended { at: u64, len: u64 },
    /// Replace the thread's extended state with the `len` bytes of a standard XSAVE area in
    /// the pool at `at`, and say [`Request::ExtendedSet`]: a signal's handler returned.
    SetExtended { at: u64, len: u64 },
    /// Give the thread these debug registers, DR0 to DR3 and then DR7, from its next run on,
    /// and say [`Request::DebugSet`]: a debugger set a breakpoint or a watchpoint.
    SetDebug([u64; 5]),
    /// Give the ARM64 thread these debug registers from its next run on, and say
    /// [`Request::DebugSet`]: each breakpoint's value and control register (DBGBVR<n>_EL1,
    /// DBGBCR<n>_EL1) for sixteen, then each watchpoint's (DBGWVR<n>_EL1, DBGWCR<n>_EL1) for
    /// sixteen, with those the processor does not have at 0.
    SetDebugPairs([u64; DEBUG_PAIRS]),
    /// Give the ARM64 thread these pointer authentication keys from its next run on, and say
    /// [`Request::KeysSet`]: each key low then high, APIA, APIB, APDA, APDB and APGA. `enabled`
    /// turns on those of the first four that sign and authenticate, a bit each in that order.
    SetKeys { keys: [u64; KEYS], enabled: u64 },
    /// The process runs another program from here on, in an address space of its own: let go
    /// of everything attached, take changes from the empty queue in `changes_pages` pages of
    /// the pool from `changes_at`, and say [`Request::Renewed`]. The thread is the process's
    /// only one.
    Renew { changes_at: u64, changes_pages: u64 },
    /// Start another thread of the process on the channel these handles open (the process's
    /// own, from [`Channel::handles`] as the kernel's side gave them to it). Sent on the
    /// process's control channel only, which then says [`Request::Spawned`] again. The new
    /// thread asks for its registers with [`Request::Start`].
    ///
    /// On a host whose threads have pages of the host's in the process, which cannot be handed a
    /// handle by another process, the first word is where the thread's pages are instead, and
    /// the channel's file comes over the process's socket to the kernel's process just before.
    Spawn([usize; 3]),
    /// Make a socket of the host's and say [`Request::Socket`]. To the host it is this process
    /// that reaches the network with it, whoever uses it then.
    Socket(Socket),
    /// Answer the names that are asked for over this pipe. Sent on the process's control channel
    /// only, which then says [`Request::Spawned`] again at once.
    Names(Names),
    /// Find the way for the requests to a proxy that come over this pipe, one end of it as a handle
    /// of the process, which is to close it. Sent on the process's control channel only, which then
    /// says [`Request::Spawned`] again at once.
    Proxy(usize),
    /// Write where the process shows the kernel's memory and host files over this pipe, one end
    /// of it as a handle of the process, which is to close it once written (`dsx_memory::views`
    /// says how). Sent on the process's control channel only, which then says
    /// [`Request::Spawned`] again at once.
    ///
    /// macOS counts each process by its own footprint, in which shared memory is once, so its
    /// kernel's process never asks and this is no reply there.
    #[cfg(not(target_os = "macos"))]
    Views(usize),
    /// Do an atomic operation on the 4 bytes at `address` of the process, in its memory, and say
    /// [`Request::Word`]: a futex's operation (`op` 0 to 4: set, add, or, and not, exclusive or,
    /// with `operand`), or with `op` 16 a compare and exchange that writes `operand` where the
    /// word holds `expected`. The changes queued for the process are applied before.
    Word {
        address: u64,
        op: u32,
        operand: u32,
        expected: u32,
    },
    /// The thread ends. The process and its other threads go on.
    End,
    /// Make the call on the host after all, as the guest's code made it or with what the kernel
    /// changed in it, and return to the guest's code with what the host's kernel returns: the
    /// kernel checked it, and the host executes it. Only a host whose kernel is Linux sends it,
    /// where a guest process's code runs with no compartment.
    Pass(Call),
    /// Make this call on the host from the process's own code and say [`Request::Done`]: what the
    /// kernel needs the host process to do for it, such as closing the host's descriptor of a
    /// guest descriptor that is gone. Only a host whose kernel is Linux sends it.
    Host(Call),
    /// Take the host descriptor that comes next over the process's own socket, put it at
    /// `number`, and say [`Request::Done`]: the kernel passes a descriptor of the guest's to the
    /// host. Only a host whose kernel is Linux sends it.
    TakeDescriptor { number: u64 },
    /// Send these calls, which the list passes, to the kernel from now on, on this thread or on
    /// every thread of the process, and say [`Request::Done`]: the guest's own seccomp filter
    /// might not allow them, or a debugger follows the thread. `calls` is a bit for each call's
    /// number, and `all` all calls. Only a host whose kernel is Linux sends it.
    Narrow {
        calls: [u64; NARROWED],
        all: bool,
        all_threads: bool,
    },
    /// The process ends with this status, whatever its other threads are doing.
    Exit(i32),
    /// The thread whose pages of the host's are at this address in the process has ended: the
    /// process waits until its host thread is gone from them and lets go of what it kept there,
    /// so the kernel may give the addresses to something else. Sent on the process's control
    /// channel only, by a host whose threads have such pages. The process answers
    /// [`Request::Applied`] once it is done, as for [`Reply::Apply`], and goes on at
    /// [`Reply::Resume`].
    Release(u64),
}

/// The number of [`Reply::TakeDescriptor`] that has the process keep the descriptor among its
/// own, where no descriptor of the guest's is, and say its number in [`Request::Done`]: for a
/// call the kernel then has the process make with it ([`Reply::Host`]), such as mapping a file.
pub const OWN_DESCRIPTOR: u64 = u64::MAX;

/// How many words [`Reply::Narrow`] names its calls in.
pub const NARROWED: usize = 8;

/// What a socket of the host's is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Socket {
    pub ipv6: bool,
    /// UDP, not TCP.
    pub datagrams: bool,
    /// No socket: a handle for echo requests of ICMP, which the host sends for any program.
    pub echoes: bool,
}

/// Where the names that a program asks for come from, and their answers go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Names {
    /// One end of a pipe, as a handle of the process, which is to close it.
    pub pipe: usize,
    /// The program asks in datagrams, so an answer is no longer than one it takes.
    pub datagrams: bool,
}

const START: u32 = 1;
const SYSCALL: u32 = 2;
const MEMORY: u32 = 3;
const FAULT: u32 = 4;
const APPLIED: u32 = 5;
const FRAME_SENT: u32 = 6;
const SPAWNED: u32 = 7;
const STOPPED: u32 = 8;
const EXTENDED: u32 = 9;
const EXTENDED_SET: u32 = 10;
const RENEWED: u32 = 11;
const SOCKET_MADE: u32 = 12;
const NO_SOCKET: u32 = 13;
const WORD_HELD: u32 = 14;
const NO_WORD: u32 = 15;
const DEBUG: u32 = 16;
const DEBUG_SET: u32 = 17;
const DONE: u32 = 18;
const BROKE: u32 = 19;
const EXCEPTION: u32 = 20;
const KEYS_SET: u32 = 21;

const RETURN: u32 = 1;
const RESUME: u32 = 2;
const APPLY: u32 = 3;
const WANT_FRAME: u32 = 4;
const SET_FRAME: u32 = 5;
const EXIT: u32 = 6;
const SPAWN: u32 = 7;
const END: u32 = 8;
const WANT_EXTENDED: u32 = 9;
const SET_EXTENDED: u32 = 10;
const RENEW: u32 = 11;
const SOCKET: u32 = 12;
const NAMES: u32 = 13;
const PROXY: u32 = 14;
const WORD: u32 = 15;
const SET_DEBUG: u32 = 16;
const PASS: u32 = 17;
const HOST: u32 = 18;
const TAKE_DESCRIPTOR: u32 = 19;
const NARROW: u32 = 20;
const RELEASE: u32 = 21;
const SET_DEBUG_PAIRS: u32 = 22;
const SET_KEYS: u32 = 23;
#[cfg(not(target_os = "macos"))]
const VIEWS: u32 = 24;

const IDLE: u32 = 0;
const CALLED: u32 = 1;
const TAKEN: u32 = 2;
const ANSWERED: u32 = 3;
const CLOSED: u32 = 4;

/// What the kernel's word of sleep holds while the thread runs free ([`Channel::let_go`]): the
/// thread's side rings its process's bell when it asks, rather than waking a sleeper. A thread
/// whose side cannot ring a bell is never let go.
pub const AWAY: u32 = 2;

/// What both processes map. A fresh mapping is all zeroes, which is an idle channel.
#[repr(C, align(64))]
pub(crate) struct Slot {
    state: AtomicU32,
    kernel_asleep: AtomicU32,
    caller_asleep: AtomicU32,
    // Which request, then which reply, and the words that belong to it.
    kind: AtomicU32,
    words: [AtomicU64; WORDS],
}

/// Which of the two sleepers a wake is for.
#[derive(Clone, Copy)]
pub(crate) enum Side {
    Kernel,
    Caller,
}

/// One end of a channel. The same type serves both ends: the guest thread's side uses
/// [`Channel::request`], the kernel's side [`Channel::next`] and [`Channel::reply`].
pub struct Channel {
    shared: host::Shared,
    spin: Duration,
}

impl Channel {
    /// How long a side reads the shared memory before it sleeps, unless told otherwise. It is
    /// a few times what the other side needs to answer a call that does not block.
    pub const SPIN: Duration = Duration::from_micros(20);

    /// Makes a channel. `spin` is how long this end waits awake before it sleeps.
    pub fn create(spin: Duration) -> std::io::Result<Self> {
        Ok(Self {
            shared: host::Shared::create()?,
            spin,
        })
    }

    /// This process's handles of the channel. Another process opens the channel's other end
    /// from handles of its own to the same three things, which whoever started it gives it.
    pub fn handles(&self) -> [usize; 3] {
        self.shared.handles()
    }

    /// Opens a channel from the handles its maker gave.
    ///
    /// # Safety
    ///
    /// `handles` are this process's own handles of a channel, from [`Channel::handles`] of the
    /// process that made it, and nothing else uses or closes them.
    pub unsafe fn open(handles: [usize; 3], spin: Duration) -> std::io::Result<Self> {
        Ok(Self {
            // SAFETY: the caller's contract.
            shared: unsafe { host::Shared::open(handles)? },
            spin,
        })
    }

    fn slot(&self) -> &Slot {
        self.shared.slot()
    }

    fn put(&self, kind: u32, words: &[u64]) {
        let slot = self.slot();
        for (to, &from) in slot.words.iter().zip(words) {
            to.store(from, Ordering::Relaxed);
        }
        slot.kind.store(kind, Ordering::Relaxed);
    }

    fn word(&self, index: usize) -> u64 {
        self.slot().words[index].load(Ordering::Relaxed)
    }

    /// Writes a call: its number, its arguments, and where it goes on.
    fn put_call(&self, kind: u32, call: &Call) {
        let mut words = [0; 2 + ARGUMENTS];
        words[0] = call.number;
        words[1..=ARGUMENTS].copy_from_slice(&call.arguments);
        words[1 + ARGUMENTS] = call.next;
        self.put(kind, &words);
    }

    /// Reads what [`Channel::put_call`] wrote.
    fn read_call(&self) -> Call {
        Call {
            number: self.word(0),
            arguments: std::array::from_fn(|index| self.word(index + 1)),
            next: self.word(1 + ARGUMENTS),
        }
    }

    fn frame(&self) -> Frame {
        std::array::from_fn(|index| self.word(index))
    }

    /// Tells the kernel's side why the thread left its compartment and waits for what it does
    /// next. `None` when the channel is closed, before or during the wait.
    pub fn request(&self, request: Request) -> Option<Reply> {
        self.ask(request, None)
    }

    /// [`Channel::request`] that calls `meanwhile` once if the answer takes longer than `long`.
    pub fn request_or_after(
        &self,
        request: Request,
        long: Duration,
        meanwhile: &dyn Fn(),
    ) -> Option<Reply> {
        self.ask(request, Some((long, meanwhile)))
    }

    fn ask(&self, request: Request, late: Option<(Duration, &dyn Fn())>) -> Option<Reply> {
        let slot = self.slot();
        match &request {
            Request::Start { place } => self.put(START, &[*place as u64]),
            Request::Syscall(call) => self.put_call(SYSCALL, call),
            Request::Broke { call, result } => {
                let mut words = [0; 3 + ARGUMENTS];
                words[0] = call.number;
                words[1..=ARGUMENTS].copy_from_slice(&call.arguments);
                words[1 + ARGUMENTS] = call.next;
                words[2 + ARGUMENTS] = *result;
                self.put(BROKE, &words);
            }
            Request::Memory {
                address,
                write,
                execute,
            } => self.put(MEMORY, &[*address, *write as u64, *execute as u64]),
            Request::Fault { vector } => self.put(FAULT, &[*vector as u64]),
            Request::Exception { syndrome, address } => {
                self.put(EXCEPTION, &[*syndrome, *address]);
            }
            Request::Debug { status } => self.put(DEBUG, &[*status]),
            Request::DebugSet { taken } => self.put(DEBUG_SET, &[*taken as u64]),
            Request::KeysSet { taken } => self.put(KEYS_SET, &[*taken as u64]),
            Request::Applied => self.put(APPLIED, &[]),
            Request::Frame(frame) => self.put(FRAME_SENT, frame),
            Request::Spawned => self.put(SPAWNED, &[]),
            Request::Stopped => self.put(STOPPED, &[]),
            Request::Renewed => self.put(RENEWED, &[]),
            Request::Extended { len, features } => self.put(EXTENDED, &[*len, *features]),
            Request::ExtendedSet { taken } => self.put(EXTENDED_SET, &[*taken as u64]),
            Request::Socket(Ok(socket)) => self.put(SOCKET_MADE, &[*socket as u64]),
            Request::Socket(Err(error)) => self.put(NO_SOCKET, &[*error as u32 as u64]),
            Request::Word(Some(held)) => self.put(WORD_HELD, &[u64::from(*held)]),
            Request::Word(None) => self.put(NO_WORD, &[]),
            Request::Done(result) => self.put(DONE, &[*result]),
        }
        slot.state
            .compare_exchange(IDLE, CALLED, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        self.wake(Side::Kernel);
        if self.wait(Side::Caller, late, |state| {
            state == ANSWERED || state == CLOSED
        }) == CLOSED
        {
            return None;
        }
        let reply = match slot.kind.load(Ordering::Relaxed) {
            RETURN => Reply::Return(self.word(0)),
            RESUME => Reply::Resume,
            APPLY => Reply::Apply,
            WANT_FRAME => Reply::WantFrame,
            SET_FRAME => Reply::SetFrame(self.frame()),
            EXIT => Reply::Exit(self.word(0) as i32),
            SPAWN => Reply::Spawn(std::array::from_fn(|index| self.word(index) as usize)),
            END => Reply::End,
            WANT_EXTENDED => Reply::WantExtended {
                at: self.word(0),
                len: self.word(1),
            },
            SET_EXTENDED => Reply::SetExtended {
                at: self.word(0),
                len: self.word(1),
            },
            RENEW => Reply::Renew {
                changes_at: self.word(0),
                changes_pages: self.word(1),
            },
            SOCKET => Reply::Socket(Socket {
                ipv6: self.word(0) != 0,
                datagrams: self.word(1) != 0,
                echoes: self.word(2) != 0,
            }),
            NAMES => Reply::Names(Names {
                pipe: self.word(0) as usize,
                datagrams: self.word(1) != 0,
            }),
            PROXY => Reply::Proxy(self.word(0) as usize),
            #[cfg(not(target_os = "macos"))]
            VIEWS => Reply::Views(self.word(0) as usize),
            RELEASE => Reply::Release(self.word(0)),
            SET_DEBUG => Reply::SetDebug(std::array::from_fn(|index| self.word(index))),
            SET_DEBUG_PAIRS => Reply::SetDebugPairs(std::array::from_fn(|index| self.word(index))),
            SET_KEYS => Reply::SetKeys {
                keys: std::array::from_fn(|index| self.word(index)),
                enabled: self.word(KEYS),
            },
            PASS => Reply::Pass(self.read_call()),
            HOST => Reply::Host(self.read_call()),
            TAKE_DESCRIPTOR => Reply::TakeDescriptor {
                number: self.word(0),
            },
            NARROW => Reply::Narrow {
                calls: std::array::from_fn(|index| self.word(index)),
                all: self.word(NARROWED) & 1 != 0,
                all_threads: self.word(NARROWED) & 2 != 0,
            },
            WORD => Reply::Word {
                address: self.word(0),
                op: self.word(1) as u32,
                operand: self.word(2) as u32,
                expected: self.word(3) as u32,
            },
            // The kernel's side writes nothing else; if it did, the thread cannot go on.
            _ => return None,
        };
        slot.state
            .compare_exchange(ANSWERED, IDLE, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        Some(reply)
    }

    /// Waits for the guest thread's next request. `None` when the channel is closed.
    pub fn next(&self) -> Option<Request> {
        self.take(None)
    }

    /// [`Channel::next`] that calls `meanwhile` once if the request takes longer than `long`.
    pub fn next_or_after(&self, long: Duration, meanwhile: &dyn Fn()) -> Option<Request> {
        self.take(Some((long, meanwhile)))
    }

    /// Where the channel is, in words: what a side that waits on it longer than it should can
    /// say about the other side.
    pub fn stage(&self) -> &'static str {
        match self.slot().state.load(Ordering::SeqCst) {
            IDLE => "idle: the thread took the last answer and has not asked again",
            CALLED => "called: the thread asked and the kernel's side has not taken it",
            TAKEN => "taken: the kernel's side took the request and has not answered",
            ANSWERED => "answered: the thread has not taken the answer yet",
            CLOSED => "closed",
            _ => "in no known state",
        }
    }

    fn take(&self, late: Option<(Duration, &dyn Fn())>) -> Option<Request> {
        let slot = self.slot();
        if self.wait(Side::Kernel, late, |state| {
            state == CALLED || state == CLOSED
        }) == CLOSED
        {
            return None;
        }
        // A request is taken once: until it is answered, the next wait is for the one after.
        slot.state
            .compare_exchange(CALLED, TAKEN, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        Some(match slot.kind.load(Ordering::Relaxed) {
            START => Request::Start {
                place: self.word(0) as u32,
            },
            SYSCALL => Request::Syscall(self.read_call()),
            BROKE => Request::Broke {
                call: self.read_call(),
                result: self.word(2 + ARGUMENTS),
            },
            DONE => Request::Done(self.word(0)),
            MEMORY => Request::Memory {
                address: self.word(0),
                write: self.word(1) != 0,
                execute: self.word(2) != 0,
            },
            APPLIED => Request::Applied,
            FRAME_SENT => Request::Frame(self.frame()),
            SPAWNED => Request::Spawned,
            STOPPED => Request::Stopped,
            RENEWED => Request::Renewed,
            EXTENDED => Request::Extended {
                len: self.word(0),
                features: self.word(1),
            },
            EXTENDED_SET => Request::ExtendedSet {
                taken: self.word(0) != 0,
            },
            SOCKET_MADE => Request::Socket(Ok(self.word(0) as usize)),
            NO_SOCKET => Request::Socket(Err(self.word(0) as i32)),
            WORD_HELD => Request::Word(Some(self.word(0) as u32)),
            NO_WORD => Request::Word(None),
            DEBUG => Request::Debug {
                status: self.word(0),
            },
            DEBUG_SET => Request::DebugSet {
                taken: self.word(0) != 0,
            },
            KEYS_SET => Request::KeysSet {
                taken: self.word(0) != 0,
            },
            // A guest process writes what it likes into its own channel: what is no request
            // is treated as the fault it is.
            FAULT => Request::Fault {
                vector: self.word(0) as u8,
            },
            EXCEPTION => Request::Exception {
                syndrome: self.word(0),
                address: self.word(1),
            },
            _ => Request::Fault { vector: u8::MAX },
        })
    }

    /// Answers the request [`Channel::next`] returned.
    pub fn reply(&self, reply: Reply) {
        match &reply {
            Reply::Return(result) => self.put(RETURN, &[*result]),
            Reply::Resume => self.put(RESUME, &[]),
            Reply::Apply => self.put(APPLY, &[]),
            Reply::WantFrame => self.put(WANT_FRAME, &[]),
            Reply::SetFrame(frame) => self.put(SET_FRAME, frame),
            Reply::Exit(status) => self.put(EXIT, &[*status as u64]),
            Reply::Release(at) => self.put(RELEASE, &[*at]),
            Reply::Spawn(handles) => self.put(SPAWN, &handles.map(|handle| handle as u64)),
            Reply::End => self.put(END, &[]),
            Reply::Socket(socket) => {
                let words = [socket.ipv6, socket.datagrams, socket.echoes].map(u64::from);
                self.put(SOCKET, &words);
            }
            Reply::Names(names) => {
                self.put(NAMES, &[names.pipe as u64, names.datagrams as u64]);
            }
            Reply::Proxy(pipe) => self.put(PROXY, &[*pipe as u64]),
            #[cfg(not(target_os = "macos"))]
            Reply::Views(pipe) => self.put(VIEWS, &[*pipe as u64]),
            Reply::SetDebug(registers) => self.put(SET_DEBUG, &registers[..]),
            Reply::SetDebugPairs(registers) => self.put(SET_DEBUG_PAIRS, &registers[..]),
            Reply::SetKeys { keys, enabled } => {
                let mut words = [0; KEYS + 1];
                words[..KEYS].copy_from_slice(keys);
                words[KEYS] = *enabled;
                self.put(SET_KEYS, &words);
            }
            Reply::Word {
                address,
                op,
                operand,
                expected,
            } => self.put(
                WORD,
                &[
                    *address,
                    u64::from(*op),
                    u64::from(*operand),
                    u64::from(*expected),
                ],
            ),
            Reply::WantExtended { at, len } => self.put(WANT_EXTENDED, &[*at, *len]),
            Reply::SetExtended { at, len } => self.put(SET_EXTENDED, &[*at, *len]),
            Reply::Renew {
                changes_at,
                changes_pages,
            } => self.put(RENEW, &[*changes_at, *changes_pages]),
            Reply::Pass(call) => self.put_call(PASS, call),
            Reply::Host(call) => self.put_call(HOST, call),
            Reply::TakeDescriptor { number } => self.put(TAKE_DESCRIPTOR, &[*number]),
            Reply::Narrow {
                calls,
                all,
                all_threads,
            } => {
                let mut words = [0; NARROWED + 1];
                words[..NARROWED].copy_from_slice(calls);
                words[NARROWED] = u64::from(*all) | u64::from(*all_threads) << 1;
                self.put(NARROW, &words);
            }
        }
        if self
            .slot()
            .state
            .compare_exchange(TAKEN, ANSWERED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.wake(Side::Caller);
        }
    }

    /// [`Channel::reply`], after which the kernel's side does not wait for the thread's next
    /// request: the thread runs free. When the thread next asks, its side sees [`AWAY`] in the
    /// kernel's word of sleep and rings its process's bell instead of waking a sleeper, and
    /// the kernel's process looks at [`Channel::asked`] then.
    pub fn let_go(&self, reply: Reply) {
        // Before the reply: the thread may ask again as soon as it has it.
        self.asleep(Side::Kernel).store(AWAY, Ordering::SeqCst);
        self.reply(reply);
    }

    /// Whether the thread asked for something that the kernel's side has not taken yet, or the
    /// channel is closed: [`Channel::next`] does not wait then.
    pub fn asked(&self) -> bool {
        matches!(self.slot().state.load(Ordering::SeqCst), CALLED | CLOSED)
    }

    /// Sends a system call and waits for its result: [`Channel::request`] for a kernel's side
    /// that answers a call with [`Reply::Return`] alone. `None` for any other reply.
    pub fn call(&self, call: Call) -> Option<u64> {
        match self.request(Request::Syscall(call))? {
            Reply::Return(result) => Some(result),
            _ => None,
        }
    }

    /// Answers a system call with its result.
    pub fn answer(&self, result: u64) {
        self.reply(Reply::Return(result));
    }

    /// Closes the channel for both ends: a side that waits returns, and no call is taken any
    /// more. Either end may close it, and so may whoever sees the other process end.
    pub fn close(&self) {
        let slot = self.slot();
        slot.state.store(CLOSED, Ordering::SeqCst);
        slot.kernel_asleep.store(0, Ordering::SeqCst);
        slot.caller_asleep.store(0, Ordering::SeqCst);
        self.shared.wake(Side::Kernel);
        self.shared.wake(Side::Caller);
    }

    fn asleep(&self, side: Side) -> &AtomicU32 {
        match side {
            Side::Kernel => &self.slot().kernel_asleep,
            Side::Caller => &self.slot().caller_asleep,
        }
    }

    /// Wakes `side` if it sleeps, or rings the process's bell when the kernel let the thread go
    /// ([`AWAY`]). It costs a call into the host only then.
    fn wake(&self, side: Side) {
        match self.asleep(side).swap(0, Ordering::SeqCst) {
            1 => self.shared.wake(side),
            AWAY => self.shared.ring(),
            _ => {}
        }
    }

    /// Has the thread's side ring `bell`, a descriptor of the process's own, when it asks while
    /// the kernel let it go ([`Channel::let_go`]). On a host whose threads are never let go it
    /// does nothing.
    ///
    /// # Safety
    ///
    /// `bell` stays open for as long as the channel is used.
    pub unsafe fn rings(&self, bell: usize) {
        self.shared.rings(bell);
    }

    /// Waits as `side` until the state is one `ready` accepts, and returns it. `late` is what to
    /// do once if that takes longer than the time with it.
    fn wait(
        &self,
        side: Side,
        mut late: Option<(Duration, &dyn Fn())>,
        ready: impl Fn(u32) -> bool,
    ) -> u32 {
        let state = &self.slot().state;
        let now = state.load(Ordering::SeqCst);
        if ready(now) {
            return now;
        }
        if !self.spin.is_zero() {
            let start = Instant::now();
            loop {
                for _ in 0..32 {
                    let now = state.load(Ordering::SeqCst);
                    if ready(now) {
                        return now;
                    }
                    std::hint::spin_loop();
                }
                if start.elapsed() >= self.spin {
                    break;
                }
            }
        }
        let asleep = self.asleep(side);
        loop {
            // The other side stores the state and then reads this flag; this side stores the
            // flag and then reads the state. One of the two always sees the other.
            asleep.store(1, Ordering::SeqCst);
            let now = state.load(Ordering::SeqCst);
            if ready(now) {
                asleep.store(0, Ordering::SeqCst);
                return now;
            }
            if !self.shared.sleep(side, late.map(|(long, _)| long)) {
                if let Some((_, meanwhile)) = late.take() {
                    meanwhile();
                }
            }
        }
    }
}
