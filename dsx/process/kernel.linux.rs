//! How the kernel's process starts a guest process on Linux and reaches it: the host process runs
//! the guest's code in itself, at the guest's addresses, from inside the host's own pages that
//! the guest's kernel set aside in its memory map ([`crate::layout`]).
//!
//! The process is started with what it shares with the kernel's process at fixed descriptors
//! ([`PROGRAM`] and on), which it moves among its own before any guest code runs. Everything
//! else comes later over three sockets, since no process can put a descriptor into another:
//!
//! - the trap's socket: the descriptors a guest thread takes into the guest's table
//!   ([`Reply::TakeDescriptor`]), one at a time;
//! - the control's socket: a new thread's channel, just before [`Reply::Spawn`], and the pipe
//!   names or a proxy's way go over, just before [`Reply::Names`] or [`Reply::Proxy`];
//! - the files' socket: the files a change maps pages of ([`dsx_memory::Change::MapFile`]),
//!   which the process takes before it applies its queue.
//!
//! Nothing waits for the process on a thread of its own: its bell, which a thread that was let go
//! rings when it asks, and its end are heard by the loop that carries the guest's connections
//! ([`dsx_kernel::links::hear`]).

use super::{socket_in, wait_of, Asked, Controls};
use crate::alarms::{self, Alarm};
use crate::debug::{self, Ask, Words};
use crate::guests::Handing;
use crate::layout::{Layout, NO_SEQUENCES, PAGE};
use crate::priority::Level;
use crate::Start;
use dsx_kernel::apart::Done;
use dsx_kernel::links::{hear, Fetch, Fetched, Hearing, PipeEnd};
use dsx_kernel::waits::{noted, Wait};
use dsx_memory::{Peer, Pool, Room, FILE_NUMBERS};
use dsx_syscall::channel::{Frame, Names, Socket, OWN_DESCRIPTOR};
use dsx_syscall::pass::{Descriptors, DESCRIPTORS_LEN};
use dsx_syscall::{trap, Call, Channel, Reply, Request};
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{Error, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// The descriptors the host process starts with, past its input, output and error.
///
/// Its own program, which it maps again into the host's pages of the process.
pub const PROGRAM: RawFd = 3;
/// The pool's file.
pub const POOL: RawFd = 4;
/// The control channel's file.
pub const CONTROL: RawFd = 5;
/// The trap's socket ([`dsx_syscall::trap::Setup::socket`]).
pub const TRAP_SOCKET: RawFd = 6;
/// The control's socket, which a new thread's channel comes over.
pub const CONTROL_SOCKET: RawFd = 7;
/// The files' socket.
pub const FILES_SOCKET: RawFd = 8;
/// The file of the table of passed descriptors, which the kernel's process writes.
pub const DESCRIPTORS: RawFd = 9;
/// The process's bell: an eventfd its threads ring.
pub const BELL: RawFd = 10;

/// What a [`Start`] carries on Linux, where the handles are these fixed descriptors.
pub fn start_line(
    pool_len: u64,
    changes_at: u64,
    changes_pages: u64,
    host_at: u64,
    barriers: u64,
) -> Start {
    const NONE: usize = usize::MAX;
    Start {
        pool: POOL as usize,
        pool_len,
        channel: [
            TRAP_SOCKET as usize,
            CONTROL_SOCKET as usize,
            FILES_SOCKET as usize,
        ],
        control: [CONTROL as usize, NONE, NONE],
        stops: [DESCRIPTORS as usize, BELL as usize],
        bell: 0,
        changes_at,
        changes_pages,
        own_at: host_at,
        barriers,
        pool_at: 0,
        block: Default::default(),
        files_end: 0,
        empties: false,
        kernel: [0; crate::start::KERNEL],
        rings: Vec::new(),
        platform: Vec::new(),
    }
}

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(|held| held.into_inner())
}

fn checked(value: libc::c_long) -> Result<libc::c_long> {
    if value < 0 {
        return Err(Error::last_os_error());
    }
    Ok(value)
}

/// The table of passed descriptors of one process, mapped in the kernel's process.
struct Table {
    file: OwnedFd,
    view: *mut u8,
}

// SAFETY: the view is only reached through the table's atomics, and stays mapped while `Table`
// lives.
unsafe impl Send for Table {}
// SAFETY: as above.
unsafe impl Sync for Table {}

impl Table {
    fn new() -> Result<Self> {
        // The process has it too, and may not change the length.
        let file = dsx_memory::fixed_file(c"descriptors", DESCRIPTORS_LEN as u64, false)?;
        // SAFETY: a new shared mapping of the file, wherever the host chooses.
        let view = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                DESCRIPTORS_LEN,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if view == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(Self {
            file,
            view: view.cast(),
        })
    }

    fn descriptors(&self) -> Descriptors<'_> {
        // SAFETY: the view is mapped for as long as `self`, page aligned, and only reached
        // through the table's atomics.
        unsafe { Descriptors::at(self.view) }
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        // SAFETY: the view is this value's own mapping.
        unsafe { libc::munmap(self.view.cast(), DESCRIPTORS_LEN) };
    }
}

/// A pair of connected Unix sockets that keep each message whole.
fn pair() -> Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for the two descriptors.
    checked(unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            0,
            ends.as_mut_ptr(),
        )
    } as libc::c_long)?;
    // SAFETY: made just now, and this function's own.
    Ok(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
}

/// Sends `bytes`, and `fd` with them when there is one, over `socket`, whose other end is a guest
/// process's. When that has not taken what was sent before and there is no room, this does not wait
/// for it: [`std::io::ErrorKind::WouldBlock`].
fn send(socket: &OwnedFd, bytes: &[u8], fd: Option<RawFd>) -> Result<()> {
    let mut io = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    // Room for one descriptor's control message, aligned as the host's kernel reads it.
    let mut control = [0u64; 4];
    // SAFETY: a zeroed msghdr is valid; the fields set below point at this frame's own buffers.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    if let Some(fd) = fd {
        message.msg_control = control.as_mut_ptr().cast();
        // SAFETY: plain arithmetic of the host's C library.
        message.msg_controllen = unsafe { libc::CMSG_SPACE(4) } as usize;
        // SAFETY: the control buffer has room for one header and one descriptor.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(4) as usize;
            libc::CMSG_DATA(header).cast::<RawFd>().write_unaligned(fd);
        }
    }
    // SAFETY: the message's buffers live for the call.
    let sent = unsafe {
        libc::sendmsg(
            socket.as_raw_fd(),
            &message,
            libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
        )
    };
    checked(sent as libc::c_long)?;
    Ok(())
}

/// A guest process, from the kernel's side.
pub struct Guest {
    /// The channel of the process's first thread, which starts once it is told where its pages
    /// of the host's are ([`Guest::place_thread_host`]).
    pub channel: Arc<Channel>,
    pid: libc::pid_t,
    child: Arc<Mutex<Child>>,
    peer: Arc<Peer>,
    /// Where the process keeps the pages of its own that are at no guest address.
    room: Room,
    /// Where the host's pages of the process are.
    host_at: u64,
    /// How many bytes the program takes there, from the first.
    #[cfg(feature = "settle-dump")]
    image: u64,
    control: Controls,
    trap_socket: OwnedFd,
    control_socket: OwnedFd,
    files_socket: OwnedFd,
    /// The numbers the process has files by ([`Guest::give_file`]).
    file_numbers: Mutex<FileNumbers>,
    table: Table,
    /// Where the guest's descriptors are among the process's ([`trap::guests_from`]).
    guests_from: u64,
    /// One descriptor at a time goes over the trap's socket, to the thread that takes it.
    passing: Mutex<()>,
    /// One descriptor at a time goes over the control's socket, with what the control is asked
    /// for it.
    handing: Mutex<()>,
    /// The channels of the process's threads, closed when it ends.
    channels: Arc<Mutex<Vec<Weak<Channel>>>>,
    /// The kernel lets go of the process: its end is no news.
    let_go: Arc<AtomicBool>,
    /// Those the kernel has set on what the process runs, by whose they are ([`Guest::alarm`]).
    alarms: Mutex<BTreeMap<u64, Alarm>>,
    _bell: Hearing,
    _end: Hearing,
    /// What is let go of once the process ended ([`Guest::keep`]). `None` from then on.
    kept: Kept,
}

type Kept = Arc<Mutex<Option<Vec<Box<dyn Send + Sync>>>>>;

/// Lets go of what was kept until the process ended, which it did.
fn let_go_of(kept: &Kept) {
    let gone = locked(kept).take();
    drop(gone);
}

/// The numbers a process has the files it was given by.
#[derive(Default)]
struct FileNumbers {
    /// Those below are given or free; none above is given.
    next: u32,
    /// Those taken back, to be given again first.
    free: Vec<u32>,
    /// Those taken back that the process has not been told of, oldest first: there was no room.
    untold: VecDeque<u32>,
    /// How many messages were sent.
    sent: u64,
}

impl Guest {
    /// Starts `program`, the host process of a guest process, over `pool`, with what `start`
    /// ([`start_line`]) says and the host's pages of the process as `layout` says. `asked` is
    /// called whenever it rings its bell or ends.
    pub fn start(
        program: &Path,
        pool: &Arc<Pool>,
        start: Start,
        layout: Layout,
        asked: Asked,
    ) -> Result<Self> {
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        let control = Arc::new(Channel::create(Channel::SPIN)?);
        let (trap_socket, trap_theirs) = pair()?;
        let (control_socket, control_theirs) = pair()?;
        let (files_socket, files_theirs) = pair()?;
        let table = Table::new()?;
        let guests_from = trap::guests_from()?;
        // SAFETY: plain values; the result is a new descriptor of this process's.
        let bell = checked(
            unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) } as libc::c_long,
        )?;
        // SAFETY: made just now, and this function's own.
        let bell = unsafe { OwnedFd::from_raw_fd(bell as RawFd) };
        let image = File::open(program)?;
        // In the order of the fixed descriptors, from PROGRAM.
        let handed: Vec<RawFd> = vec![
            image.as_raw_fd(),
            pool.handle() as RawFd,
            control.handles()[0] as RawFd,
            trap_theirs.as_raw_fd(),
            control_theirs.as_raw_fd(),
            files_theirs.as_raw_fd(),
            table.file.as_raw_fd(),
            bell.as_raw_fd(),
        ];
        let mut command = Command::new(program);
        command.stdin(Stdio::piped());
        let (name, value) = NO_SEQUENCES;
        command.env(name, value);
        command.envs(crate::crash::for_guests());
        // SAFETY: only calls the host's C library allows between fork and exec.
        unsafe {
            command.pre_exec(move || {
                // The process ends with the kernel's: it runs nothing of a guest it could go on
                // with alone.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(Error::last_os_error());
                }
                crate::registers::before_program()?;
                // Out of the way of the numbers they go to first, then where they go, without
                // the flag that closes them in the program.
                let mut high = [0; 8];
                for (index, &fd) in handed.iter().enumerate() {
                    high[index] = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 64);
                    if high[index] < 0 {
                        return Err(Error::last_os_error());
                    }
                }
                for (index, &fd) in high.iter().enumerate() {
                    if libc::dup2(fd, PROGRAM + index as RawFd) < 0 {
                        return Err(Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        drop((image, trap_theirs, control_theirs, files_theirs));
        let pid = child.id() as libc::pid_t;
        let ready = Peer::of(&child).and_then(|peer| {
            let mut input =
                (child.stdin.take()).ok_or_else(|| Error::other("the new process has no input"))?;
            input.write_all(start.to_line().as_bytes())?;
            Ok(peer)
        });
        let peer = match ready {
            Ok(peer) => peer,
            Err(error) => {
                // A process that was not told what it is has nothing to run.
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let child = Arc::new(Mutex::new(child));
        let channels = Arc::new(Mutex::new(vec![
            Arc::downgrade(&channel),
            Arc::downgrade(&control),
        ]));
        // SAFETY: plain values; the call makes a descriptor of the process, which it then is.
        let process = checked(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) })?;
        // SAFETY: made just now, and this function's own.
        let process = unsafe { OwnedFd::from_raw_fd(process as RawFd) };
        let rung = asked.clone();
        let bell = hear(bell, move |fd| {
            let mut count = 0u64;
            // SAFETY: eight bytes of this frame's, which an eventfd writes; it waits for nothing.
            unsafe { libc::read(fd, std::ptr::from_mut(&mut count).cast(), 8) };
            crate::crash::host::rung(pid as u32, count);
            if let Some(asked) = rung.get() {
                asked();
            }
            true
        })?;
        let let_go = Arc::new(AtomicBool::new(false));
        let (ended, watched, expected) = (child.clone(), channels.clone(), let_go.clone());
        let kept: Kept = Arc::new(Mutex::new(Some(Vec::new())));
        let left = kept.clone();
        let end = hear(process, move |_| {
            // Whatever the process held is gone: nobody waits for its threads any more.
            for channel in locked(&watched).iter() {
                if let Some(channel) = channel.upgrade() {
                    channel.close();
                }
            }
            let_go_of(&left);
            // A process that ends by itself takes the guest's with it, and the guest's kernel can
            // only say that it was killed: how the host's ended is said here.
            if let Ok(Some(status)) = locked(&ended).try_wait() {
                if !expected.load(Ordering::Acquire) {
                    eprintln!(
                        "the host process {pid} of a guest process ended by itself: {status}"
                    );
                }
            }
            if let Some(asked) = asked.get() {
                asked();
            }
            false
        })?;
        Ok(Self {
            channel,
            pid,
            child: child.clone(),
            peer: Arc::new(peer),
            room: Room::new(start.own_at + layout.room, pool.len()),
            host_at: start.own_at,
            #[cfg(feature = "settle-dump")]
            image: layout.stack,
            control: Controls::new(control, child),
            trap_socket,
            control_socket,
            files_socket,
            file_numbers: Mutex::default(),
            table,
            guests_from,
            passing: Mutex::new(()),
            handing: Mutex::new(()),
            channels,
            let_go,
            alarms: Mutex::default(),
            _bell: bell,
            _end: end,
            kept,
        })
    }

    /// Where the bytes of the process's own memory for byte `at` of the pool are, inside one
    /// page: on its shelf, and at `guest` when the kernel said where it mapped the page.
    fn own_places(&self, at: u64, guest: u64) -> [Option<u64>; 2] {
        let inside = at % PAGE;
        [
            Some(self.room.shelf(at - inside) + inside),
            (guest != 0).then(|| guest - guest % PAGE + inside),
        ]
    }

    /// Reads the bytes of the process's own memory that stand for those from byte `at` of the
    /// pool into `into`: from the page's place on the shelf, which cannot be read when the page
    /// is not there, or else from where the guest has it. The caller sees to it that the process
    /// has no change to apply that moves the page or what is at `guest`, and gets none meanwhile
    /// (`Host::OWN_MOVES`): between two of the process's calls to its host either address may
    /// show zeros, and `guest` another page.
    pub fn own_read(&self, at: u64, guest: u64, into: &mut [u8]) -> Result<()> {
        let mut places = self.own_places(at, guest).into_iter().flatten();
        if places.any(|place| self.peer.read(place, into).is_ok()) {
            return Ok(());
        }
        Err(Error::other("the process has no such page of its own"))
    }

    /// As [`Guest::own_read`], writing `bytes` there.
    pub fn own_write(&self, at: u64, guest: u64, bytes: &[u8]) -> Result<()> {
        let mut places = self.own_places(at, guest).into_iter().flatten();
        if places.any(|place| self.peer.write(place, bytes).is_ok()) {
            return Ok(());
        }
        Err(Error::other(
            "the process has no such page of its own that it may write",
        ))
    }

    /// Asks the thread that said `place` in its [`Request::Start`] (its host thread's id) to
    /// leave its code. Its request is the news that it did.
    pub fn stop(&self, place: u32) {
        // SAFETY: plain values; the signal goes to that thread of the process alone.
        unsafe {
            libc::syscall(
                libc::SYS_tgkill,
                self.pid,
                place as libc::pid_t,
                dsx_syscall::trap::kick_signal(),
            )
        };
    }

    /// Makes the channel of another thread of the process, which starts once it is told where
    /// its pages of the host's are ([`Guest::place_thread_host`]).
    pub fn thread(&self) -> Result<Arc<Channel>> {
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        let mut channels = locked(&self.channels);
        channels.retain(|known| known.strong_count() > 0);
        channels.push(Arc::downgrade(&channel));
        Ok(channel)
    }

    /// Starts the thread on `thread`, whose pages of the host's are at `address`: its channel's
    /// file goes over the control's socket, and the control starts the thread there.
    pub fn place_thread_host(&self, thread: &Channel, address: u64) {
        let file = thread.handles()[0] as RawFd;
        let started = self.hand(file, Reply::Spawn([address as usize, 0, 0]));
        if !started {
            // The kernel waits for the thread's first request: it hears that there is none.
            thread.close();
        }
    }

    /// Gives the process `file` over the control's socket and asks the control for `reply`,
    /// which takes it.
    fn hand(&self, file: RawFd, reply: Reply) -> bool {
        // As the control does, before the lock that others hold while they wait.
        let _waits = noted(self.pid as u32, wait_of(&reply));
        let _handing = locked(&self.handing);
        self.send(&self.control_socket, file).is_ok() && self.control.ask(reply)
    }

    /// Has the process answer names, and returns the kernel's end of the pipe they go over.
    pub fn names(&self, datagrams: bool) -> Result<OwnedFd> {
        let (ours, theirs) = crate::names::pair()?;
        let asked = Reply::Names(Names {
            pipe: OWN_DESCRIPTOR as usize,
            datagrams,
        });
        if !self.hand(crate::names::value(&theirs) as RawFd, asked) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        Ok(ours)
    }

    /// Has the process find the way for the requests that a program sends to a proxy, and returns
    /// the kernel's end of the pipe they go over ([`dsx_kernel::links::Links::through`]).
    pub fn proxy(&self) -> Result<OwnedFd> {
        let (ours, theirs) = crate::names::pair()?;
        if !self.hand(
            crate::names::value(&theirs) as RawFd,
            Reply::Proxy(OWN_DESCRIPTOR as usize),
        ) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        Ok(ours)
    }

    /// Has the process apply what is queued for it and returns when it did.
    pub fn settle(&self) -> bool {
        let settled = self.control.settle();
        if settled {
            let _ = self.tell_taken(&mut locked(&self.file_numbers));
        }
        settled
    }

    /// The process maps pages of the kernel's process's `file` from now on
    /// ([`dsx_memory::Change::MapFile`]), by the number this returns: one no other file of the
    /// process has now, below [`FILE_NUMBERS`], so that the process finds the file by it in a
    /// table and keeps no map of its own. A process that maps more files at a time than it has
    /// descriptors for ([`trap::files_most`]) is ended.
    pub fn give_file(&self, file: u32) -> Result<u32> {
        let mut numbers = locked(&self.file_numbers);
        self.tell_taken(&mut numbers)?;
        let number = match numbers.free.pop() {
            Some(number) => number,
            None if numbers.next < FILE_NUMBERS.min(trap::files_most(self.guests_from)) => {
                numbers.next += 1;
                numbers.next - 1
            }
            None => {
                super::end(
                    &self.child,
                    "it maps more files than the host allows it descriptors for",
                );
                return Err(Error::from_raw_os_error(libc::EMFILE));
            }
        };
        // Sent under the lock: the process hears of a number in the order it was given and
        // taken back.
        if let Err(error) = send(
            &self.files_socket,
            &number.to_ne_bytes(),
            Some(file as RawFd),
        ) {
            numbers.free.push(number);
            return Err(error);
        }
        numbers.sent += 1;
        Ok(number)
    }

    /// Takes back what [`Guest::give_file`] gave as `number`.
    pub fn take_file(&self, number: u32) {
        let mut numbers = locked(&self.file_numbers);
        numbers.untold.push_back(number);
        // What has no room is told once the process took what is there ([`Guest::settle`]).
        let _ = self.tell_taken(&mut numbers);
    }

    /// Tells the process of the files that were taken back, as far as there is room. A number is
    /// another file's only after.
    fn tell_taken(&self, numbers: &mut FileNumbers) -> Result<()> {
        while let Some(&number) = numbers.untold.front() {
            send(&self.files_socket, &number.to_ne_bytes(), None)?;
            numbers.sent += 1;
            numbers.untold.pop_front();
            numbers.free.push(number);
        }
        Ok(())
    }

    /// Puts `file` into the process at the guest's descriptor `fd`, or among its own with
    /// [`OWN_DESCRIPTOR`], on the thread on `thread`. Its number, or an error's number negated.
    fn take(&self, thread: &Channel, fd: u64, file: RawFd) -> i64 {
        let _waits = noted(self.pid as u32, Wait::Call);
        let _passing = locked(&self.passing);
        if let Err(error) = self.send(&self.trap_socket, file) {
            return -i64::from(error.raw_os_error().unwrap_or(libc::EIO));
        }
        self.done(thread, Reply::TakeDescriptor { number: fd })
    }

    /// Sends `file` over `socket`, over which one goes at a time. The process took the one before
    /// when it answered for it, so one with no room for this did not.
    fn send(&self, socket: &OwnedFd, file: RawFd) -> Result<()> {
        let sent = send(socket, &[0], Some(file));
        if matches!(&sent, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock) {
            super::end(
                &self.child,
                "it was handed a descriptor, and did not take the one before",
            );
        }
        sent
    }

    /// Has the thread on `thread` make `call` on the host and returns what it returned.
    fn host(&self, thread: &Channel, number: libc::c_long, arguments: [u64; 6]) -> i64 {
        let call = Call {
            number: number as u64,
            arguments,
            next: 0,
        };
        self.done(thread, Reply::Host(call))
    }

    /// What the thread on `thread` says it did when it is told `reply`, as the host's kernel returns
    /// it. A process whose thread says anything else is ended.
    fn done(&self, thread: &Channel, reply: Reply) -> i64 {
        let _waits = noted(self.pid as u32, wait_of(&reply));
        let asked = reply.name();
        thread.reply(reply);
        match thread.next() {
            Some(Request::Done(result)) => return result as i64,
            Some(said) => {
                let said = said.told();
                super::end(
                    &self.child,
                    &format!("a thread was told {asked}, and said {said}"),
                );
            }
            None => {}
        }
        -i64::from(libc::ESRCH)
    }

    /// What `what` says of the process, as the host names it: its number is no other process's as
    /// long as nobody waited for its end.
    fn while_it_is<T>(&self, what: impl FnOnce(libc::pid_t) -> Result<T>) -> Result<T> {
        let mut child = locked(&self.child);
        match child.try_wait()? {
            Some(_) => Err(Error::from_raw_os_error(libc::ESRCH)),
            None => what(self.pid),
        }
    }

    /// Has `rings` run once the process ran for `at` nanoseconds, for `owner`, whose alarm goes
    /// with 0 for `at`.
    fn alarm(&self, owner: u64, at: u64, rings: Arc<dyn Fn() + Send + Sync>) -> Result<()> {
        let mut alarms = locked(&self.alarms);
        if at == 0 {
            alarms.remove(&owner);
            return Ok(());
        }
        if let Some(alarm) = alarms.get(&owner) {
            return alarm.set(at);
        }
        alarms::ready()?;
        let alarm = self.while_it_is(|pid| Alarm::new(pid, rings))?;
        alarm.set(at)?;
        alarms.insert(owner, alarm);
        Ok(())
    }

    /// Keeps `held` until the process has ended, and lets go of it at once when it has: the host
    /// says so ([`hear`]), whoever has this value still.
    pub fn keep(&self, held: Box<dyn Send + Sync>) {
        let mut held = Some(held);
        if let Some(kept) = &mut *locked(&self.kept) {
            kept.extend(held.take());
        }
        drop(held);
    }

    /// Waits for the process to end and returns how it ended.
    pub fn wait(&self) -> Result<std::process::ExitStatus> {
        locked(&self.child).wait()
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        // The kernel lets go of the process: it ends here, whatever its threads are doing.
        self.let_go.store(true, Ordering::Release);
        {
            let mut child = locked(&self.child);
            let _ = child.kill();
            let _ = child.wait();
        }
        // The host's word of the end goes unheard once this value is gone.
        let_go_of(&self.kept);
    }
}

/// The guest process as the host's bookkeeping of the guest's processes reaches it.
impl crate::guests::Process for Guest {
    fn channel(&self) -> Arc<Channel> {
        self.channel.clone()
    }

    #[cfg(feature = "settle-dump")]
    fn channels(&self) -> Vec<Arc<Channel>> {
        (locked(&self.channels).iter())
            .filter_map(Weak::upgrade)
            .collect()
    }

    fn thread(&self) -> Result<Arc<Channel>> {
        Guest::thread(self)
    }

    fn set_debug(&self, place: u32, words: &Words) -> Option<bool> {
        let set = debug::ask(place, &Ask::Set(*words));
        if let Err(why) = &set {
            eprintln!("the host did not take a debugger's breakpoints: {why}");
        }
        Some(set.is_ok())
    }

    fn stands_at(&self, words: &Words, frame: &Frame) -> Option<Request> {
        debug::stands_at(words, frame)
    }

    fn met(&self, place: u32, words: &Words, request: Request) -> Request {
        debug::met(request, words, || debug::ask(place, &Ask::Status).ok())
    }

    fn settle(&self) -> bool {
        Guest::settle(self)
    }

    #[cfg(feature = "settle-dump")]
    fn passes(&self) -> [u64; 3] {
        self.control.passes()
    }

    #[cfg(feature = "settle-dump")]
    fn settle_noting(&self, long: std::time::Duration, note: &dyn Fn(&str)) -> bool {
        self.control.settle_noting(long, note)
    }

    fn keep(&self, held: Box<dyn Send + Sync>) {
        Guest::keep(self, held)
    }

    fn host_id(&self) -> u32 {
        self.pid as u32
    }

    fn end(&self, why: &str) {
        super::end(&self.child, why)
    }

    fn leave(&self) {
        // The kernel's code runs in its own process alone: nothing of its work is in this one.
        super::over(&self.child)
    }

    fn end_now(&self) {
        // Nobody goes on with what a thread of it was at: that is none of the kernel's work here.
        super::over(&self.child)
    }

    fn on_thread_end(&self, _thread: u32) -> Option<Box<dyn Send + Sync>> {
        None
    }

    fn doing(&self) -> String {
        let mut says = self.control.doing();
        if self.handing.try_lock().is_err() {
            says += "; somebody hands the control a descriptor";
        }
        // Each channel is a thread's, but for the control's.
        match self.channels.try_lock() {
            Ok(channels) => {
                let mut stand: BTreeMap<_, usize> = BTreeMap::new();
                for channel in channels.iter().filter_map(Weak::upgrade) {
                    let with = channel.answer_had().unwrap_or("nothing");
                    *stand
                        .entry((channel.stage(), with, channel.kernel_side()))
                        .or_default() += 1;
                }
                for ((stage, with, side), count) in stand {
                    says += &format!(
                        "; {count} channel(s) {stage}, with {with}, the kernel's side {side}"
                    );
                }
            }
            Err(_) => says += "; somebody holds the list of its channels",
        }
        #[cfg(feature = "settle-dump")]
        crate::standing::tell(self.pid, self.host_at..self.host_at + self.image);
        says
    }

    fn over(&self) {
        // The kernel ends it: nothing is said of it as of one that ended by itself.
        self.let_go.store(true, Ordering::Release);
        super::over(&self.child)
    }

    fn files_sent(&self) -> u64 {
        locked(&self.file_numbers).sent
    }

    fn stop(&self, place: u32) {
        Guest::stop(self, place)
    }

    fn clock(&self) -> u64 {
        self.while_it_is(alarms::ran).unwrap_or(0)
    }

    fn thread_clock(&self, place: u32) -> Option<u64> {
        self.while_it_is(|pid| alarms::thread_ran(pid, place)).ok()
    }

    fn alarm(&self, owner: u64, at: u64, rings: Arc<dyn Fn() + Send + Sync>) -> Result<()> {
        Guest::alarm(self, owner, at, rings)
    }

    fn give_level(&self, level: Level) -> Result<()> {
        // Its number is no other process's as long as nobody waited for its end.
        let mut child = locked(&self.child);
        match child.try_wait()? {
            Some(_) => Ok(()),
            None => crate::priority::give(self.pid, level),
        }
    }

    fn own_read(&self, at: u64, guest: u64, into: &mut [u8]) -> Result<()> {
        Guest::own_read(self, at, guest, into)
    }

    fn own_write(&self, at: u64, guest: u64, bytes: &[u8]) -> Result<()> {
        Guest::own_write(self, at, guest, bytes)
    }

    fn device_read(&self, address: u64, into: &mut [u8]) -> Result<()> {
        self.peer.read(address, into)
    }

    fn device_write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        self.peer.write(address, bytes)
    }

    fn give_file(&self, file: u32, _write: bool) -> Result<u32> {
        Guest::give_file(self, file)
    }

    fn take_file(&self, file: u32) {
        Guest::take_file(self, file)
    }

    fn socket_said(&self, _place: u32, said: Option<Request>) -> Result<Handing> {
        let theirs = socket_in(said, &self.child)?;
        self.peer.fetch(theirs).map(Handing::Made)
    }

    fn make_socket(&self, kind: Socket, done: Done) {
        // The process is let go of meanwhile when the kernel has no use for it.
        let peer = self.peer.clone();
        self.control.later(move |control| {
            done(control.and_then(|it| it.make(kind, |socket| peer.fetch(socket))));
        });
    }

    fn is_there(&self) -> bool {
        self.control.is_there()
    }

    fn names(&self, datagrams: bool) -> Result<PipeEnd> {
        Ok((Guest::names(self, datagrams)?.into_raw_fd() as usize).into())
    }

    fn proxy(self: Arc<Self>) -> Result<(PipeEnd, Fetch)> {
        let pipe = Guest::proxy(&self)?.into_raw_fd() as usize;
        let fetch = Box::new(move |socket| self.peer.fetch(socket).map(Fetched::Own));
        Ok((pipe.into(), fetch))
    }

    fn place_host(&self, address: u64) {
        if address == self.host_at {
            return;
        }
        // The host's code runs in those pages and cannot move: the guest's kernel keeps them
        // where they are for a program the process goes on with, so this is a process whose map
        // it could not keep. It ends, and the kernel hears so.
        eprintln!("a guest process's host pages moved to {address:#x}, where its code cannot go");
        let _ = locked(&self.child).kill();
    }

    fn place_thread_host(&self, thread: &Channel, address: u64) {
        Guest::place_thread_host(self, thread, address)
    }

    fn pass_file(&self, thread: &Channel, fd: u64, file: &File, rights: u8) -> i64 {
        let taken = self.take(thread, fd, file.as_raw_fd());
        if taken < 0 {
            return taken;
        }
        // From now on, when the descriptor is in place.
        self.table.descriptors().set(fd, rights);
        0
    }

    fn map_file(
        &self,
        thread: &Channel,
        address: u64,
        length: u64,
        file: &File,
        offset: u64,
        access: u64,
    ) -> i64 {
        let own = self.take(thread, OWN_DESCRIPTOR, file.as_raw_fd());
        if own < 0 {
            return own;
        }
        let mut protection = 0;
        for (bit, prot) in [
            (1, libc::PROT_READ),
            (2, libc::PROT_WRITE),
            (4, libc::PROT_EXEC),
        ] {
            if access & bit != 0 {
                protection |= prot;
            }
        }
        let mapped = self.host(
            thread,
            libc::SYS_mmap,
            [
                address,
                length,
                protection as u64,
                (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                own as u64,
                offset,
            ],
        );
        // The mapping holds the file; the process's descriptor of it goes.
        self.host(thread, libc::SYS_close, [own as u64, 0, 0, 0, 0, 0]);
        if mapped < 0 {
            return mapped;
        }
        0
    }

    fn hold_file(&self, thread: &Channel, file: &File) -> i64 {
        self.take(thread, OWN_DESCRIPTOR, file.as_raw_fd())
    }

    fn drop_own(&self, thread: &Channel, own: u64) {
        self.host(thread, libc::SYS_close, [own, 0, 0, 0, 0, 0]);
    }

    fn fetch_file(&self, fd: u64) -> Result<File> {
        let fd = i32::try_from(fd).map_err(|_| Error::from_raw_os_error(libc::EBADF))?;
        // SAFETY: plain values; the call makes a descriptor of the process, or fails.
        let process = checked(unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0) })?;
        // SAFETY: made just now, and this function's own.
        let process = unsafe { OwnedFd::from_raw_fd(process as RawFd) };
        // SAFETY: plain values; the call makes a descriptor of this process's, or fails.
        let got = checked(unsafe {
            libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), fd, 0u32)
        })?;
        // SAFETY: made just now, and this function's own.
        Ok(unsafe { File::from_raw_fd(got as RawFd) })
    }

    fn pass_rights(&self, fd: u64, rights: u8) {
        self.table.descriptors().set(fd, rights);
    }

    fn pass_close(&self, thread: &Channel, fd: u64) {
        let theirs = self.guests_from + fd;
        self.host(thread, libc::SYS_close, [theirs, 0, 0, 0, 0, 0]);
    }

    fn pass_command(&self, fd: u64, command: u32) -> bool {
        self.table.descriptors().allow_command(fd, command)
    }

    fn pass_narrow(
        &self,
        thread: &Channel,
        narrowed: &[u64; dsx_kernel::spaces::NARROWED_WORDS],
        all: bool,
        monotonic: bool,
        all_threads: bool,
    ) {
        let narrow = Reply::Narrow {
            calls: *narrowed,
            all,
            monotonic,
            all_threads,
        };
        self.done(thread, narrow);
    }

    fn thread_ended(&self, _thread: &Channel, host_at: Option<u64>) {
        if let Some(at) = host_at {
            self.control.release(at);
        }
    }

    fn renewed(&self) {
        self.table.descriptors().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Sender};
    use std::time::Duration;

    /// Says when it is let go of.
    struct Told(Sender<()>);

    impl Drop for Told {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    /// A process that ends by itself once it has read what it is started with. It is no host
    /// process of a guest, and its end is all that is asked of it.
    fn process() -> Guest {
        let pool = Arc::new(Pool::create(4 * dsx_memory::VIEW).unwrap());
        let start = start_line(pool.len(), 0, 1, 0x7000_0000_0000, 0);
        let layout = Layout::new(PAGE, Room::len_for(pool.len()));
        Guest::start(
            Path::new("/bin/cat"),
            &pool,
            start,
            layout,
            Asked::default(),
        )
        .unwrap()
    }

    /// The queue of a process that ended by itself is the kernel's again by its end, whoever still
    /// has the process, such as a thread that waits for it.
    #[test]
    fn nfr5_what_a_process_keeps_goes_with_its_end_and_not_with_its_last_user() {
        let guest = process();
        let (tell, told) = channel();
        guest.keep(Box::new(Told(tell.clone())));
        told.recv_timeout(Duration::from_secs(20))
            .expect("kept past the end of the process");
        guest.keep(Box::new(Told(tell)));
        told.try_recv().expect("kept for a process that had ended");
        drop(guest);
    }

    #[test]
    fn nfr5_what_a_process_keeps_is_gone_once_the_kernel_let_go_of_it() {
        let guest = process();
        let (tell, told) = channel();
        guest.keep(Box::new(Told(tell)));
        drop(guest);
        told.recv_timeout(Duration::from_secs(20))
            .expect("kept past the end of the process");
    }
}
