//! What runs inside the host process of a guest process on macOS: each guest thread's code
//! runs in the process's compartment of Hypervisor.framework, as on Windows.
//!
//! The process maps the whole pool, which the kernel's process answers it with when it meets it
//! ([dsx_memory::peer::meet]), and keeps its own pages in one memory entry of its own. The
//! files the kernel's changes name come over the files' socket, each to the descriptor the
//! change names it by; whatever else is handed over comes over the handing socket.
//!
//! Two more host threads wait for the kernel's word while every guest thread may be busy
//! with its code: one sleeps on the process's line of stops, since only this process can take
//! a thread out of its compartment, and one on the process's control channel, to start the
//! threads the kernel asks for, and those that answer names.

use super::{end_with, live, word_op, Failure, EXTENDED_MOST, FAILED};
use crate::kernel::{receive, send, FILES_SOCKET, HAND_SOCKET};
use crate::registers;
use crate::socket::HostSocket;
use crate::Start;
use crate::{names, proxy};
use dsx_kernel::spaces::WORD_LOAD;
use dsx_memory::{AddressSpace, Changes, OwnPages, Pool};
use dsx_syscall::{Channel, Compartment, Reply, Request, Stops, SyscallTrap};
use std::io::BufRead;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    live(input, run)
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
    /// Applies the changes the kernel queued.
    fn apply(&self) -> Result<(), Failure> {
        let _awake = self.compartment.awake()?;
        let mut memory = self.memory.lock().unwrap_or_else(|held| held.into_inner());
        take_files();
        let (space, changes) = &mut *memory;
        Ok(changes.apply(|taken| space.apply(&self.compartment, taken))?)
    }
}

/// Puts the files the kernel's process sent for its queued changes at the descriptors they are
/// named by, and closes those it took back. The kernel sent them before it queued the changes.
fn take_files() {
    while let Some((number, file)) = receive::<4>(FILES_SOCKET, true) {
        let number = u32::from_ne_bytes(number) as i32;
        match file {
            // SAFETY: the number is one the kernel's process keeps for this file alone.
            Some(file) => unsafe {
                libc::dup2(file.as_raw_fd(), number);
                libc::fcntl(number, libc::F_SETFD, libc::FD_CLOEXEC);
            },
            // SAFETY: as above.
            None => unsafe {
                libc::close(number);
            },
        }
    }
}

/// The descriptor the kernel's process handed over just before its request.
fn handed() -> Result<OwnedFd, Failure> {
    match receive::<1>(HAND_SOCKET, false) {
        Some((_, Some(fd))) => Ok(fd),
        _ => Err("the kernel's process handed nothing over".into()),
    }
}

fn run(start: Start) -> Result<i32, Failure> {
    // SAFETY: the kernel's process made these handles for this process alone, and nothing
    // else here uses them.
    crate::tie::follow_parent()?;
    let (channel, control, stops) = unsafe {
        (
            Channel::open([start.channel[0], 0, 0], Channel::SPIN)?,
            Channel::open(start.control, Channel::SPIN)?,
            Stops::open(start.stops)?,
        )
    };
    // The process's own pages are one entry it makes, which the kernel's process maps to read and
    // write them; it is answered with the pool's entries for it.
    let own = OwnPages::new(start.pool_len)?;
    let entries = dsx_memory::peer::meet(own.entry())?;
    let pool = Arc::new(Pool::open(entries, start.pool_len)?);
    let changes = Changes::new(pool.clone(), start.changes_at, start.changes_pages);
    let process = Arc::new(Process {
        compartment: Compartment::new(SyscallTrap::Target)?,
        memory: Mutex::new((AddressSpace::with_own_pages(pool.clone(), own), changes)),
        pool,
    });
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
        .spawn(move || loop {
            let started = match control.request(Request::Spawned) {
                Some(Reply::Spawn(_)) => handed().and_then(|fd| spawn(&starts, fd)),
                // The kernel took something away while a thread of the process runs its code.
                // The thread is taken out of the compartment to forget it, and goes on.
                Some(Reply::Apply) => starts.apply().map(|()| {
                    control.request(Request::Applied);
                }),
                Some(Reply::Names(mut asked)) => handed().map(|pipe| {
                    asked.pipe = pipe.into_raw_fd() as usize;
                    names::answer(asked);
                }),
                Some(Reply::Proxy(_)) => handed().map(|pipe| {
                    proxy::answer(pipe.into_raw_fd() as usize);
                }),
                Some(other) => Err(format!("the kernel asked the control for {other:?}").into()),
                // The kernel's process is gone: there is nothing this process can do alone.
                None => std::process::exit(FAILED),
            };
            if let Err(error) = started {
                eprintln!("the guest process cannot run: {error}");
                std::process::exit(FAILED)
            }
        })?;
    // The process ends when the kernel says so, on whichever thread it says it, or lets go of
    // it. Until then the first thread is a thread like the others, and may end before them;
    // this thread then waits for the end.
    end_with(thread(&process, channel));
    loop {
        std::thread::park();
    }
}

/// Starts the guest thread whose channel the kernel's process handed over as d.
fn spawn(process: &Arc<Process>, fd: OwnedFd) -> Result<(), Failure> {
    // SAFETY: the kernel's process handed the descriptor over for this process's new thread, and
    // nothing else here uses it.
    let channel = unsafe { Channel::open([fd.into_raw_fd() as usize, 0, 0], Channel::SPIN)? };
    let process = process.clone();
    std::thread::Builder::new()
        .stack_size(HOST_STACK)
        .spawn(move || end_with(thread(&process, channel)))?;
    Ok(())
}

/// One guest thread, from its first request to its end. `Some` is the status the whole
/// process ends with; `None` means only this thread ended.
fn thread(process: &Process, channel: Channel) -> Result<Option<i32>, Failure> {
    let compartment = &process.compartment;
    let mut thread = compartment.thread(registers::START, registers::START)?;

    // The last thread that began to wait finds that the others wait for as long already. A wait
    // may end a little early, so this does not ask for all of it.
    let rest = || {
        if let Err(error) = compartment.rest(LONG * 9 / 10) {
            // It is as it was: the process only keeps more than it has to.
            eprintln!("the guest process cannot rest: {error}");
        }
    };
    let mut request = Request::Start {
        place: thread.place() as u32,
    };
    // The socket the kernel takes a handle of before it answers.
    let mut _made = None;
    loop {
        // The kernel's process is gone: there is nothing this process can do alone.
        let Some(reply) = channel.request_or_after(request, LONG, &rest) else {
            return Ok(Some(FAILED));
        };
        _made = None;
        // Whatever comes next, the code must not run on an address space the kernel has
        // already changed.
        process.apply()?;
        match reply {
            Reply::Return(result) => registers::set_result(&thread, result)?,
            Reply::Resume => {}
            Reply::Apply => {
                request = Request::Applied;
                continue;
            }
            Reply::WantFrame => {
                request = Request::Frame(registers::frame(&thread)?);
                continue;
            }
            Reply::SetFrame(frame) => registers::set_frame(&mut thread, &frame)?,
            Reply::WantExtended { at, len } => {
                let area = thread.extended()?;
                let _awake = compartment.awake()?;
                // A place too small, or not in the pool, holds nothing: the kernel hears 0.
                let fits = area.len() as u64 <= len && process.pool.write(at, &area).is_ok();
                request = Request::Extended {
                    len: if fits { area.len() as u64 } else { 0 },
                    features: registers::features(&thread),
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
                    taken: registers::set_debug(&thread, words),
                };
                continue;
            }
            Reply::SetDebugPairs(pairs) => {
                request = Request::DebugSet {
                    taken: registers::set_debug_pairs(&thread, &pairs),
                };
                continue;
            }
            Reply::SetKeys { keys, enabled } => {
                request = Request::KeysSet {
                    taken: registers::set_keys(&thread, &keys, enabled),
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
                    // SAFETY: the word is aligned, in a page attached for it, which stays
                    // while the address space is held; the process's code reaches it at once,
                    // and an atomic is valid for any bytes.
                    let word = unsafe { &*word.cast::<AtomicU32>() };
                    word_op(word, op, operand, expected)
                });
                request = Request::Word(held);
                continue;
            }
            Reply::Socket(kind) => {
                // The socket goes over the handing socket first, where the kernel's process takes
                // it once it hears this request.
                let made = HostSocket::new(kind).and_then(|socket| {
                    send(HAND_SOCKET, &[0], Some(socket.handle() as i32))?;
                    Ok(socket)
                });
                request = Request::Socket(match made {
                    Ok(socket) => {
                        _made = Some(socket);
                        Ok(0)
                    }
                    Err(error) => Err(error.raw_os_error().unwrap_or_default()),
                });
                continue;
            }
            // Threads start through the control channel, never through a thread's own.
            Reply::Spawn(_) => return Err("the kernel asked a thread to start another".into()),
            Reply::Names(_) => return Err("the kernel asked a thread for names".into()),
            Reply::Proxy(_) => return Err("the kernel asked a thread for a way".into()),
            Reply::Release(_) => return Err("the kernel asked a thread to let go of pages".into()),
            // Only a host whose kernel is Linux runs a guest's code with no compartment, where the
            // host's kernel carries out calls and holds descriptors of the guest's.
            Reply::Pass(_)
            | Reply::Host(_)
            | Reply::TakeDescriptor { .. }
            | Reply::Narrow { .. } => {
                return Err("the kernel asked a compartment's thread to pass a call".into())
            }
            Reply::End => return Ok(None),
            Reply::Exit(status) => return Ok(Some(status)),
        }
        let exit = thread.run()?;
        request = registers::request(&thread, exit)?;
    }
}
