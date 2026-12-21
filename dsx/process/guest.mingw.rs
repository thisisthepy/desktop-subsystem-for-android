//! What runs inside the host process of a guest process on Windows: each guest thread's code
//! runs in the process's compartment.
//!
//! Two more host threads wait for the kernel's word while every guest thread may be busy
//! with its code: one sleeps on the process's line of stops, since only this process can take
//! a thread out of its compartment, and one on the process's control channel, to start the
//! threads the kernel asks for, and those that answer names.

use super::{end_with, live, word_op, Failure, EXTENDED_MOST, FAILED};
use crate::registers;
use crate::socket::HostSocket;
use crate::Start;
use crate::{names, proxy};
use dsx_kernel::spaces::WORD_LOAD;
use dsx_memory::{AddressSpace, Changes, Pool, VIEW};
use dsx_syscall::{Channel, Compartment, Reply, Request, Stops, SyscallTrap};
use std::io::BufRead;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A host thread runs a guest thread's code in the compartment and waits; what it needs of
/// its own stack is small and does not grow with the guest's. The threads that sleep on the
/// line of stops and on the control channel have the same: they reach the compartment too, and
/// the one who reaches a compartment that rests makes it again, which takes the host about
/// 70 KiB of the stack. What a thread does not use is address space and no memory.
const HOST_STACK: usize = 256 << 10;

/// How long all threads of the process wait before it gives up its compartment, a few MiB of
/// the computer's memory. It maps only the pieces of the pool it was given, which cost the
/// host page tables for those pieces alone, and keeps them. To make it again takes about
/// 10 ms, so a process that works every few seconds keeps them. That a wait is a long one is
/// nothing that happens: only the time says it, so the wait itself ends once for this, and then
/// goes on for as long as it takes.
const LONG: Duration = Duration::from_secs(30);

/// The whole life of a guest process's host process, from the line the kernel's process
/// started it with to the status it ends with.
pub fn main(input: impl BufRead) -> i32 {
    let now = Instant::now();
    // Keeps the initializer in the program: nothing else names it.
    std::hint::black_box(&CRT_STARTS);
    let loaded = loaded_in().map(|loaded| Loaded {
        loaded,
        runtime: CRT_STARTED.get().map(|at| now.duration_since(*at)),
    });
    live(input, |start| run(start, (now, loaded)))
}

/// When the C runtime ran its first initializer: the system's loader has mapped the program
/// and the libraries it imports by then, and only the runtimes' own start is left before
/// `main`.
static CRT_STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

extern "C" fn crt_started() {
    let _ = CRT_STARTED.set(Instant::now());
}

/// Run by the C runtime among its initializers, before `main`.
#[used]
#[link_section = ".CRT$XCU"]
static CRT_STARTS: extern "C" fn() = crt_started;

/// How long this process took from its creation to `main`, and the part of it after the C
/// runtime's first initializer.
#[derive(Clone, Copy)]
struct Loaded {
    loaded: Duration,
    runtime: Option<Duration>,
}

/// How long this process took from its creation to its own first instruction: the system's
/// loader, the libraries it loads and the runtime's start. `None` when the system does not say.
fn loaded_in() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let none = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (none, none, none, none);
    // SAFETY: four times to write, of this process's own pseudo handle.
    let told = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if told == 0 {
        return None;
    }
    let created = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    // The system counts in 100 ns from 1601, the clock from 1970.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let now = (now.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
    Some(Duration::from_nanos(now.checked_sub(created)? * 100))
}

/// What the first thread's start took on this side, up to its first word to the kernel.
struct Steps {
    loaded: Option<Loaded>,
    line: Duration,
    pool: Duration,
    channels: Duration,
    compartment: Duration,
    threads: Duration,
}

impl Steps {
    /// Said once the kernel answered the first word, so that saying it costs the kernel nothing.
    fn say(&self, seat: Duration, processor: Duration) {
        let us = |step: Duration| step.as_micros();
        eprintln!(
            "guest process {}: to its first word, loader {}, start line {} us, pool {} us, \
             channels {} us, compartment {} us, threads {} us, seat {} us; then its processor {} us",
            std::process::id(),
            self.loaded.map_or_else(
                || "unknown".to_string(),
                |it| match it.runtime {
                    // Created to the first initializer: the time it waited to be resumed, the
                    // system's loader and the libraries it imports; then the runtimes' start.
                    Some(runtime) => format!(
                        "{} us (system {} us, runtime {} us)",
                        us(it.loaded),
                        us(it.loaded.saturating_sub(runtime)),
                        us(runtime)
                    ),
                    None => format!("{} us", us(it.loaded)),
                }
            ),
            us(self.line),
            us(self.pool),
            us(self.channels),
            us(self.compartment),
            us(self.threads),
            us(seat),
            us(processor),
        );
    }
}

/// What the threads of a guest process share.
struct Process {
    compartment: Compartment,
    /// The address space, and the queue the kernel's changes to it come through. A thread
    /// takes the queued changes and applies them under the one lock, so they are applied in
    /// the order the kernel made them.
    memory: Mutex<(AddressSpace, Changes)>,
    /// The kernel's memory, where it has a thread's extended state written and read.
    pool: Arc<Pool>,
}

impl Process {
    /// Writes where this process shows the kernel's memory and host files to the pipe the
    /// kernel's process gave it as `pipe`, and closes it. A pipe that breaks is the kernel's to
    /// notice: the process goes on.
    fn tell_views(&self, pipe: usize) {
        use std::io::Write;
        // SAFETY: the kernel's process gave this process the handle, for this alone.
        let mut pipe = unsafe { names::open(pipe) };
        let mut views = self.pool.views();
        views.extend(
            (self.memory.lock().unwrap_or_else(|held| held.into_inner()))
                .0
                .views(),
        );
        let views = dsx_memory::views::joined(views);
        let _ = pipe.write_all(&dsx_memory::views::encode(&views));
    }

    /// Applies the changes the kernel queued.
    fn apply(&self) -> Result<(), Failure> {
        #[cfg(feature = "settle-dump")]
        let began = Instant::now();
        let _awake = self.compartment.awake()?;
        #[cfg(feature = "settle-dump")]
        let woke = began.elapsed();
        let mut memory = self.memory.lock().unwrap_or_else(|held| held.into_inner());
        #[cfg(feature = "settle-dump")]
        let locked = began.elapsed();
        let (space, changes) = &mut *memory;
        let applied = changes.apply(|taken| space.apply(&self.compartment, taken));
        #[cfg(feature = "settle-dump")]
        if began.elapsed() >= std::time::Duration::from_secs(1) {
            eprintln!(
                "settle: process {} applied after {:?}: the compartment awake after {woke:?}, \
                 the memory's lock after {locked:?}",
                std::process::id(),
                began.elapsed()
            );
        }
        Ok(applied?)
    }
}

fn run(start: Start, (entered, loaded): (Instant, Option<Loaded>)) -> Result<i32, Failure> {
    let line = entered.elapsed();
    let step = Instant::now();
    // SAFETY: the kernel's process made these handles for this process alone, and nothing
    // else here uses them.
    let pool = unsafe {
        let pool = Pool::open(start.pool_len)?;
        // The piece that holds the queue is the first one the process has; the queue gives it
        // the others.
        pool.give(start.changes_at - start.changes_at % VIEW, start.pool)?;
        Arc::new(pool)
    };
    let pool_took = step.elapsed();
    let step = Instant::now();
    // SAFETY: as for the pool.
    let (channel, control, stops) = unsafe {
        (
            Channel::open(start.channel, Channel::SPIN)?,
            Channel::open(start.control, Channel::SPIN)?,
            Stops::open(start.stops)?,
        )
    };
    let channels = step.elapsed();
    let step = Instant::now();
    let changes = Changes::new(pool.clone(), start.changes_at, start.changes_pages);
    let process = Arc::new(Process {
        // The kernel waits for the first thread's word before it goes on with the guest process
        // that started this one, and that word needs no partition: the control's thread makes
        // the partition meanwhile.
        compartment: Compartment::resting(SyscallTrap::Target)?,
        memory: Mutex::new((
            AddressSpace::with_own(pool.clone(), (start.own_at != 0).then_some(start.own_at)),
            changes,
        )),
        pool,
    });
    let compartment = step.elapsed();
    let step = Instant::now();
    // The thread lives as long as the process: it has no end of its own to wait for.
    let asked = process.clone();
    std::thread::Builder::new()
        .name("stops".into())
        .stack_size(HOST_STACK)
        .spawn(move || loop {
            for place in stops.next() {
                if let Err(error) = asked.compartment.stop(place) {
                    // The kernel waits to hear from a thread that this process cannot stop.
                    eprintln!("the guest process cannot run: {error}");
                    std::process::exit(FAILED)
                }
            }
        })?;
    // The threads the kernel starts after the first. The thread says it waits, and the
    // kernel's answer is the next thread to start.
    let starts = process.clone();
    std::thread::Builder::new()
        .name("threads".into())
        .stack_size(HOST_STACK)
        .spawn(move || {
            let making = std::time::Instant::now();
            if let Err(error) = starts.compartment.awake() {
                eprintln!("the guest process cannot run: {error}");
                std::process::exit(FAILED)
            }
            eprintln!(
                "guest process {}: compartment made in {} us, while the kernel went on",
                std::process::id(),
                making.elapsed().as_micros()
            );
            control_loop(&starts, &control)
        })?;
    let steps = Steps {
        loaded,
        line,
        pool: pool_took,
        channels,
        compartment,
        threads: step.elapsed(),
    };
    // The process ends when the kernel says so, on whichever thread it says it, or lets go of
    // it. Until then the first thread is a thread like the others, and may end before them;
    // this thread then waits for the end.
    end_with(thread(&process, channel, Some(steps)));
    loop {
        std::thread::park();
    }
}

/// The control's thread, from when the compartment is made: it waits for the kernel's word.
fn control_loop(starts: &Arc<Process>, control: &Channel) -> ! {
    loop {
        let started = match control.request(Request::Spawned) {
            Some(Reply::Spawn(handles)) => spawn(starts, handles),
            // The kernel took something away while a thread of the process runs its code.
            // The thread is taken out of the compartment to forget it, and goes on.
            Some(Reply::Apply) => starts.apply().map(|()| {
                control.request(Request::Applied);
            }),
            Some(Reply::Names(asked)) => {
                names::answer(asked);
                Ok(())
            }
            Some(Reply::Proxy(pipe)) => {
                proxy::answer(pipe);
                Ok(())
            }
            Some(Reply::Views(pipe)) => {
                starts.tell_views(pipe);
                Ok(())
            }
            Some(other) => Err(format!("the kernel asked the control for {other:?}").into()),
            // The kernel's process is gone: there is nothing this process can do alone.
            None => std::process::exit(FAILED),
        };
        if let Err(error) = started {
            eprintln!("the guest process cannot run: {error}");
            std::process::exit(FAILED)
        }
    }
}

/// Starts the guest thread whose channel the kernel's process made these handles of.
fn spawn(process: &Arc<Process>, handles: [usize; 3]) -> Result<(), Failure> {
    // SAFETY: the kernel's process made these handles for this process's new thread, and
    // nothing else here uses them.
    let channel = unsafe { Channel::open(handles, Channel::SPIN)? };
    let process = process.clone();
    std::thread::Builder::new()
        .stack_size(HOST_STACK)
        .spawn(move || end_with(thread(&process, channel, None)))?;
    Ok(())
}

/// One guest thread, from its first request to its end. `Some` is the status the whole
/// process ends with; `None` means only this thread ended.
///
/// The thread says where it is before it is put on a processor: the kernel waits for that word,
/// and the processor (and the compartment's partition, for the first thread) is made while the
/// kernel goes on. `steps` is what the first thread's start took before.
fn thread(
    process: &Process,
    channel: Channel,
    steps: Option<Steps>,
) -> Result<Option<i32>, Failure> {
    let compartment = &process.compartment;
    let step = Instant::now();
    let seat = compartment.seat()?;
    let seated = step.elapsed();

    // The last thread that began to wait finds that the others wait for as long already. A wait
    // may end a little early, so this does not ask for all of it.
    let rest = || {
        if let Err(error) = compartment.rest(LONG * 9 / 10) {
            // It is as it was: the process only keeps more than it has to.
            eprintln!("the guest process cannot rest: {error}");
        }
    };
    let mut request = Request::Start {
        place: seat.place() as u32,
    };
    let mut seat = Some(seat);
    let mut steps = steps;
    let mut running = None;
    // The socket the kernel takes a handle of before it answers.
    let mut spent = Spent::new();
    let mut _made = None;
    loop {
        // The kernel's process is gone: there is nothing this process can do alone.
        let kind = Spent::kind(&request);
        let asked = Instant::now();
        let reply = channel.request_or_after(request, LONG, &rest);
        spent.waited(kind, asked.elapsed());
        let Some(reply) = reply else {
            return Ok(Some(FAILED));
        };
        _made = None;
        if let Some(seat) = seat.take() {
            let step = Instant::now();
            running = Some(seat.thread(registers::START, registers::START)?);
            if let Some(steps) = steps.take() {
                steps.say(seated, step.elapsed());
            }
        }
        let Some(thread) = running.as_mut() else {
            return Err("a thread lost its place".into());
        };
        // Whatever comes next, the code must not run on an address space the kernel has
        // already changed.
        let applying = Instant::now();
        process.apply()?;
        spent.applied += applying.elapsed();
        match reply {
            Reply::Return(result) => registers::set_result(thread, result)?,
            Reply::Resume => {}
            Reply::Apply => {
                request = Request::Applied;
                continue;
            }
            Reply::WantFrame => {
                request = Request::Frame(registers::frame(thread)?);
                continue;
            }
            Reply::SetFrame(frame) => registers::set_frame(thread, &frame)?,
            Reply::WantExtended { at, len } => {
                let area = thread.extended()?;
                let _awake = compartment.awake()?;
                // A place too small, or not in the pool, holds nothing: the kernel hears 0.
                let fits = area.len() as u64 <= len && process.pool.write(at, &area).is_ok();
                request = Request::Extended {
                    len: if fits { area.len() as u64 } else { 0 },
                    features: registers::features(thread),
                };
                continue;
            }
            Reply::SetExtended { at, len } => {
                let mut area = vec![0; len.min(EXTENDED_MOST) as usize];
                let _awake = compartment.awake()?;
                let taken = len <= EXTENDED_MOST
                    && process.pool.read(at, &mut area).is_ok()
                    && thread.set_extended(&area)?;
                request = Request::ExtendedSet { taken };
                continue;
            }
            // A processor that refuses them leaves the thread as it was: the kernel hears so. Each
            // kind of processor takes its own kernel's registers alone.
            Reply::SetDebug(words) => {
                request = Request::DebugSet {
                    taken: registers::set_debug(thread, words),
                };
                continue;
            }
            Reply::SetDebugPairs(pairs) => {
                request = Request::DebugSet {
                    taken: registers::set_debug_pairs(thread, &pairs),
                };
                continue;
            }
            Reply::SetKeys { keys, enabled } => {
                request = Request::KeysSet {
                    taken: registers::set_keys(thread, &keys, enabled),
                };
                continue;
            }
            Reply::Renew {
                changes_at,
                changes_pages,
            } => {
                let _awake = compartment.awake()?;
                let mut memory = process
                    .memory
                    .lock()
                    .unwrap_or_else(|held| held.into_inner());
                memory.0.clear(compartment)?;
                // The old queue's pages are the kernel's again once this is answered.
                memory.1 = Changes::new(process.pool.clone(), changes_at, changes_pages);
                request = Request::Renewed;
                continue;
            }
            Reply::Word {
                address,
                op,
                operand,
                expected,
            } => {
                let _awake = compartment.awake()?;
                let mut memory = process
                    .memory
                    .lock()
                    .unwrap_or_else(|held| held.into_inner());
                let (space, changes) = &mut *memory;
                changes.apply(|taken| space.apply(compartment, taken))?;
                let held = space.word(address, op != WORD_LOAD).and_then(|word| {
                    // SAFETY: the word is aligned, in a page attached for writing, which stays
                    // while the address space is held; the process's code reaches it at once,
                    // and an atomic is valid for any bytes.
                    let word = unsafe { &*word.cast::<AtomicU32>() };
                    word_op(word, op, operand, expected)
                });
                request = Request::Word(held);
                continue;
            }
            Reply::Socket(kind) => {
                request = Request::Socket(match HostSocket::new(kind) {
                    Ok(socket) => {
                        let handle = socket.handle();
                        _made = Some(socket);
                        Ok(handle)
                    }
                    Err(error) => Err(error.raw_os_error().unwrap_or_default()),
                });
                continue;
            }
            // Threads start through the control channel, never through a thread's own.
            Reply::Spawn(_) => return Err("the kernel asked a thread to start another".into()),
            Reply::Names(_) => return Err("the kernel asked a thread for names".into()),
            Reply::Proxy(_) => return Err("the kernel asked a thread for a way".into()),
            Reply::Views(_) => return Err("the kernel asked a thread for its views".into()),
            Reply::Release(_) => return Err("the kernel asked a thread to let go of pages".into()),
            // Only a host whose kernel is Linux runs a guest's code with no compartment, where the
            // host's kernel carries out calls and holds descriptors of the guest's.
            Reply::Pass(_)
            | Reply::Host(_)
            | Reply::TakeDescriptor { .. }
            | Reply::Narrow { .. } => {
                return Err("the kernel asked a compartment's thread to pass a call".into())
            }
            Reply::End => {
                spent.say();
                return Ok(None);
            }
            Reply::Exit(status) => {
                spent.say();
                return Ok(Some(status));
            }
        }
        let running = Instant::now();
        let exit = thread.run()?;
        let ran = running.elapsed();
        spent.code += ran;
        spent.runs += 1;
        spent.longest_run = spent.longest_run.max(ran);
        request = registers::request(thread, exit)?;
    }
}

/// Where one guest thread's time went, said when it ends, so that a boot's log shows what a
/// short program (a shell's `cp` or `mv`) spends its life on: its own code, waiting for the
/// kernel's answer to a system call, to a touch of memory it had no page for, or to anything
/// else, and applying the kernel's changes to its address space.
struct Spent {
    started: Instant,
    calls: (u64, Duration),
    touches: (u64, Duration),
    other: (u64, Duration),
    applied: Duration,
    code: Duration,
    /// How many times its code ran until it stopped, and the longest of those.
    runs: u64,
    longest_run: Duration,
    /// For each call number: how many, their time, and the longest one.
    numbers: Vec<(u64, u64, Duration, Duration)>,
}

#[derive(Clone, Copy)]
enum Asked {
    Call(u64),
    Touch,
    Other,
}

impl Spent {
    fn new() -> Self {
        Spent {
            started: Instant::now(),
            calls: (0, Duration::ZERO),
            touches: (0, Duration::ZERO),
            other: (0, Duration::ZERO),
            applied: Duration::ZERO,
            code: Duration::ZERO,
            runs: 0,
            longest_run: Duration::ZERO,
            numbers: Vec::new(),
        }
    }

    fn kind(request: &Request) -> Asked {
        match request {
            Request::Syscall(call) | Request::Broke { call, .. } => Asked::Call(call.number),
            Request::Memory { .. } => Asked::Touch,
            _ => Asked::Other,
        }
    }

    fn waited(&mut self, kind: Asked, took: Duration) {
        let count = match kind {
            Asked::Call(number) => {
                match self.numbers.iter_mut().find(|n| n.0 == number) {
                    Some(n) => {
                        n.1 += 1;
                        n.2 += took;
                        n.3 = n.3.max(took);
                    }
                    None => self.numbers.push((number, 1, took, took)),
                }
                &mut self.calls
            }
            Asked::Touch => &mut self.touches,
            Asked::Other => &mut self.other,
        };
        count.0 += 1;
        count.1 += took;
    }

    fn say(&mut self) {
        // The calls that took longest in all, each as number x count = time (longest one).
        self.numbers.sort_by_key(|a| std::cmp::Reverse(a.2));
        let longest = self
            .numbers
            .iter()
            .take(4)
            .map(|(number, count, all, one)| {
                format!(
                    "{number}x{count}={}us(max {}us)",
                    all.as_micros(),
                    one.as_micros()
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        eprintln!(
            "guest thread of process {}: ended {} us after its start: {} calls ({} us waiting \
             for the kernel; by call number {longest}), {} touches ({} us), {} other ({} us), {} \
             us applying changes, {} us in its own code over {} runs (longest {} us)",
            std::process::id(),
            self.started.elapsed().as_micros(),
            self.calls.0,
            self.calls.1.as_micros(),
            self.touches.0,
            self.touches.1.as_micros(),
            self.other.0,
            self.other.1.as_micros(),
            self.applied.as_micros(),
            self.code.as_micros(),
            self.runs,
            self.longest_run.as_micros(),
        );
    }
}
