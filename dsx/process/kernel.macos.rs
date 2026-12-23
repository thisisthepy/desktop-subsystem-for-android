//! How the kernel's process starts a guest process on macOS and reaches it: the host process
//! runs the guest's code in a compartment of Hypervisor.framework, maps the whole pool, and is
//! handed what it shares with the kernel's process in two ways.
//!
//! - Descriptors (its first thread's channel, its control, its line of stops, and two sockets)
//!   are at fixed numbers when it starts ([`start_line`]). Those that come later go over the
//!   sockets: the files the kernel's changes name over the files' socket, which the process reads
//!   when it applies them, and the rest (a new thread's channel, a pipe of names or of a proxy,
//!   a socket the process made) over the handing socket, one at a time.
//! - Memory entries are Mach ports, which the process is answered with when it meets the kernel's
//!   process ([`dsx_memory::Peer::meet`]): the pool's entries, for the entry of its own pages.

use super::{ask_socket, Control};
use crate::tie::Tie;
use crate::Start;
use dsx_memory::{Changes, Peer, Pool};
use dsx_syscall::channel::{Names, Socket};
use dsx_syscall::{Channel, Reply, Stops};
use std::io::{Error, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// The fixed numbers of what a guest process starts with.
pub const CHANNEL: RawFd = 3;
/// The socket the files of the kernel's changes come over, each behind the number it is given.
pub const FILES_SOCKET: RawFd = 4;
/// The socket other descriptors go over, both ways.
pub const HAND_SOCKET: RawFd = 5;
pub const CONTROL: RawFd = 6;
pub const STOPS: RawFd = 7;
/// The numbers the process keeps the files of the kernel's changes at, from this one on: the
/// kernel's process chooses them, so a change names a file by the descriptor it is at.
pub const FIRST_FILE: u32 = 256;
/// How many files a process has at once at most.
pub const FILES: u32 = 8192;

/// The line a guest process starts with.
pub fn start_line(pool_len: u64, changes_at: u64, changes_pages: u64) -> Start {
    Start {
        pool: 0,
        pool_len,
        channel: [
            CHANNEL as usize,
            FILES_SOCKET as usize,
            HAND_SOCKET as usize,
        ],
        control: [CONTROL as usize, 0, 0],
        stops: [STOPS as usize, 0],
        changes_at,
        changes_pages,
        own_at: 0,
    }
}

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(|held| held.into_inner())
}

/// The end of a guest process's host process, watched. When the process ends, for whatever
/// reason, every channel of its threads that the kernel's side still holds is closed: no
/// thread of the kernel that waits for a request of one of them waits for ever.
pub struct Watch {
    /// The channels of the process's threads, for as long as the kernel's side holds them.
    channels: Arc<Mutex<Vec<Weak<Channel>>>>,
    ended: Mutex<Receiver<Result<ExitStatus>>>,
}

impl Watch {
    /// Watches `child`, whose channels so far are `channels`, from a thread of its own.
    pub fn start(mut child: std::process::Child, channels: &[&Arc<Channel>]) -> Result<Self> {
        let channels = Arc::new(Mutex::new(
            (channels.iter())
                .map(|channel| Arc::downgrade(channel))
                .collect::<Vec<_>>(),
        ));
        let (send, ended) = mpsc::channel();
        let watched = channels.clone();
        std::thread::Builder::new()
            .name("guest process watch".into())
            .spawn(move || {
                let status = child.wait();
                for channel in locked(&watched).iter() {
                    if let Some(channel) = channel.upgrade() {
                        channel.close();
                    }
                }
                let _ = send.send(status);
            })?;
        Ok(Self {
            channels,
            ended: Mutex::new(ended),
        })
    }

    /// Closes `channel` too when the process ends. Those the kernel's side let go of are
    /// forgotten here.
    pub fn add(&self, channel: &Arc<Channel>) {
        let mut channels = locked(&self.channels);
        channels.retain(|known| known.strong_count() > 0);
        channels.push(Arc::downgrade(channel));
    }

    /// Waits for the process to end and returns how it ended.
    pub fn wait(self) -> Result<ExitStatus> {
        self.ended
            .into_inner()
            .unwrap_or_else(|held| held.into_inner())
            .recv()
            .unwrap_or_else(|_| Err(Error::other("the watch of the process is gone")))
    }
}

/// Two connected Unix sockets, kept from the programs this process starts, whose writes to an
/// end whose other is gone fail rather than end the process.
pub(crate) fn pair() -> Result<(OwnedFd, OwnedFd)> {
    crate::names::pair()
}

/// Sends `bytes`, with `fd` if there is one, as one message over `socket`.
pub(crate) fn send(socket: RawFd, bytes: &[u8], fd: Option<RawFd>) -> Result<()> {
    let mut io = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    let mut control = [0u64; 4];
    // SAFETY: a zeroed msghdr is valid; the fields set below point at this frame's own buffers.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    if let Some(fd) = fd {
        message.msg_control = control.as_mut_ptr().cast();
        // SAFETY: a plain computation.
        message.msg_controllen = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) };
        // SAFETY: the control buffer has room for one header with one descriptor.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32);
            libc::CMSG_DATA(header).cast::<RawFd>().write_unaligned(fd);
        }
    }
    // SAFETY: the message's buffers live for the call.
    if unsafe { libc::sendmsg(socket, &message, 0) } < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Receives one message of `N` bytes over `socket`, and the descriptor it carries, if any, kept
/// from the programs this process starts. `None` when the other end is gone, or, with `now`,
/// when no message waits.
pub(crate) fn receive<const N: usize>(
    socket: RawFd,
    now: bool,
) -> Option<([u8; N], Option<OwnedFd>)> {
    let mut bytes = [0u8; N];
    let mut io = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: N,
    };
    let mut control = [0u64; 4];
    // SAFETY: as in `send`.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&control) as u32;
    let got = loop {
        // SAFETY: the message's buffers live for the call.
        let got = unsafe {
            libc::recvmsg(
                socket,
                &mut message,
                if now { libc::MSG_DONTWAIT } else { 0 },
            )
        };
        if got < 0 && Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        break got;
    };
    if got <= 0 {
        return None;
    }
    // SAFETY: the host filled the control buffer and its length.
    let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    // SAFETY: `header` points into `control` when it is not null.
    let carried = !header.is_null()
        && unsafe {
            (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS
        };
    let fd = carried.then(|| {
        // SAFETY: an SCM_RIGHTS message carries a descriptor, now this process's.
        let fd = unsafe { libc::CMSG_DATA(header).cast::<RawFd>().read_unaligned() };
        // SAFETY: as above.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        // SAFETY: as above.
        unsafe { OwnedFd::from_raw_fd(fd) }
    });
    Some((bytes, fd))
}

/// The numbers of the files a process has now.
#[derive(Default)]
struct FileNumbers {
    free: Vec<u32>,
    next: u32,
}

/// A guest process, from the kernel's side.
pub struct Guest {
    /// The channel of the process's first thread.
    pub channel: Arc<Channel>,
    /// The process's queue of address space changes.
    pub changes: Changes,
    peer: Peer,
    files_socket: OwnedFd,
    file_numbers: Mutex<FileNumbers>,
    /// The handing socket, held while one descriptor goes over it and its request is answered.
    hand_socket: Mutex<OwnedFd>,
    _tie: Tie,
    control: Control,
    stops: Stops,
    watch: Watch,
}

impl Guest {
    /// Starts `program`, the host process of a guest process, over `pool`. The process's
    /// queue of changes is in `changes_pages` committed, zeroed pages of the pool from
    /// `changes_at`.
    pub fn start(
        program: &Path,
        pool: &Arc<Pool>,
        changes_at: u64,
        changes_pages: u64,
    ) -> Result<Self> {
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        let control = Arc::new(Channel::create(Channel::SPIN)?);
        let stops = Stops::create()?;
        let (files_socket, files_theirs) = pair()?;
        let (hand_socket, hand_theirs) = pair()?;
        // In the order of the fixed numbers, from CHANNEL.
        let handed: [RawFd; 5] = [
            channel.handles()[0] as RawFd,
            files_theirs.as_raw_fd(),
            hand_theirs.as_raw_fd(),
            control.handles()[0] as RawFd,
            stops.handles()[0] as RawFd,
        ];
        let mut command = Command::new(program);
        command.stdin(Stdio::piped());
        // SAFETY: only calls a child may make between fork and exec: each descriptor goes to its
        // fixed number, there open to the program, and nothing else is.
        unsafe {
            command.pre_exec(move || {
                // Moved above every fixed number first, so that none is put over another's
                // place before it moved.
                let mut high = [0; 5];
                for (place, &fd) in high.iter_mut().zip(&handed) {
                    *place = libc::fcntl(fd, libc::F_DUPFD, 64);
                    if *place < 0 {
                        return Err(Error::last_os_error());
                    }
                }
                for (number, fd) in (CHANNEL..).zip(high) {
                    if libc::dup2(fd, number) < 0 {
                        return Err(Error::last_os_error());
                    }
                }
                Ok(())
            })
        };
        let mut child = command.spawn()?;
        drop((files_theirs, hand_theirs));
        let started = Tie::of(&child).and_then(|tie| {
            let peer = Peer::meet(&child, pool.entries(), pool.len())?;
            let line = start_line(pool.len(), changes_at, changes_pages);
            let mut input =
                (child.stdin.take()).ok_or_else(|| Error::other("the new process has no input"))?;
            input.write_all(line.to_line().as_bytes())?;
            Ok((peer, tie))
        });
        let (peer, tie) = match started {
            Ok(started) => started,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let watch = Watch::start(child, &[&channel, &control])?;
        Ok(Self {
            channel,
            changes: Changes::new(pool.clone(), changes_at, changes_pages),
            peer,
            files_socket,
            file_numbers: Mutex::default(),
            hand_socket: Mutex::new(hand_socket),
            _tie: tie,
            control: Control::new(control),
            stops,
            watch,
        })
    }

    /// Reads the bytes of the process's own memory at `at` of its places into `into`.
    pub fn own_read(&self, at: u64, into: &mut [u8]) -> Result<()> {
        self.peer.read(at, into)
    }

    /// As [`Guest::own_read`], writing `bytes` there.
    pub fn own_write(&self, at: u64, bytes: &[u8]) -> Result<()> {
        self.peer.write(at, bytes)
    }

    /// Asks the thread that said `place` in its [`dsx_syscall::Request::Start`] to stop.
    pub fn stop(&self, place: u32) {
        self.stops.stop(place as usize);
    }

    /// Hands `fd` over the handing socket, then has the control ask `reply`. `false` when the
    /// process is gone.
    fn hand_and_ask(&self, fd: RawFd, reply: Reply) -> bool {
        let socket = locked(&self.hand_socket);
        if send(socket.as_raw_fd(), &[0], Some(fd)).is_err() {
            return false;
        }
        self.control.ask(reply)
    }

    /// Starts another thread of the process and returns its channel.
    pub fn thread(&self) -> Result<Arc<Channel>> {
        let channel = Arc::new(Channel::create(Channel::SPIN)?);
        self.watch.add(&channel);
        let fd = channel.handles()[0] as RawFd;
        if !self.hand_and_ask(fd, Reply::Spawn([0; 3])) {
            return Err(Error::other("the guest process does not take new threads"));
        }
        Ok(channel)
    }

    /// Has the process apply what is queued in [`Guest::changes`] and returns when it did.
    pub fn settle(&self) -> bool {
        self.control.settle()
    }

    /// The process maps pages of the kernel's process's `file` from now on, by the number this
    /// returns: the descriptor it keeps the file at.
    pub fn give_file(&self, file: u32) -> Result<u32> {
        let mut numbers = locked(&self.file_numbers);
        let number = match numbers.free.pop() {
            Some(number) => number,
            None if numbers.next < FILES => {
                numbers.next += 1;
                FIRST_FILE + numbers.next - 1
            }
            None => return Err(Error::from_raw_os_error(libc::EMFILE)),
        };
        // Sent under the lock: the process hears of numbers in the order they were given and
        // taken back.
        if let Err(error) = send(
            self.files_socket.as_raw_fd(),
            &number.to_ne_bytes(),
            Some(file as RawFd),
        ) {
            numbers.free.push(number);
            return Err(error);
        }
        Ok(number)
    }

    /// Takes back what [`Guest::give_file`] gave as `number`.
    pub fn take_file(&self, number: u32) {
        let mut numbers = locked(&self.file_numbers);
        let _ = send(self.files_socket.as_raw_fd(), &number.to_ne_bytes(), None);
        numbers.free.push(number);
    }

    /// Asks for a socket of the process's on `channel`, whose thread waits for the kernel's
    /// answer, and returns a descriptor of this process's own to it.
    pub fn socket(&self, channel: &Channel, kind: Socket) -> Result<usize> {
        let socket = locked(&self.hand_socket);
        ask_socket(channel, kind)?;
        let (_, fd) =
            receive::<1>(socket.as_raw_fd(), false).ok_or(std::io::ErrorKind::BrokenPipe)?;
        let fd = fd.ok_or_else(|| Error::other("the guest process sent no socket"))?;
        Ok(std::os::fd::IntoRawFd::into_raw_fd(fd) as usize)
    }

    /// Has the process answer names, and returns the kernel's end of the pipe they go over.
    pub fn names(&self, datagrams: bool) -> Result<OwnedFd> {
        let (ours, theirs) = pair()?;
        let asked = Reply::Names(Names { pipe: 0, datagrams });
        if !self.hand_and_ask(theirs.as_raw_fd(), asked) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        Ok(ours)
    }

    /// Has the process find the way for the requests to a proxy, and returns the kernel's end of
    /// the pipe they go over.
    pub fn proxy(&self) -> Result<OwnedFd> {
        let (ours, theirs) = pair()?;
        if !self.hand_and_ask(theirs.as_raw_fd(), Reply::Proxy(0)) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        Ok(ours)
    }

    /// Waits for the process to end and returns how it ended.
    pub fn wait(self) -> Result<ExitStatus> {
        self.watch.wait()
    }
}

/// The guest process as the host's bookkeeping of the guest's processes reaches it.
impl crate::guests::Process for Guest {
    fn channel(&self) -> Arc<Channel> {
        self.channel.clone()
    }

    fn thread(&self) -> Result<Arc<Channel>> {
        Guest::thread(self)
    }

    fn settle(&self) -> bool {
        Guest::settle(self)
    }

    fn stop(&self, place: u32) {
        Guest::stop(self, place)
    }

    fn own_read(&self, at: u64, _guest: u64, into: &mut [u8]) -> Result<()> {
        Guest::own_read(self, at, into)
    }

    fn own_write(&self, at: u64, _guest: u64, bytes: &[u8]) -> Result<()> {
        Guest::own_write(self, at, bytes)
    }

    fn give_file(&self, file: u32) -> Result<u32> {
        Guest::give_file(self, file)
    }

    fn take_file(&self, file: u32) {
        Guest::take_file(self, file)
    }

    fn socket(&self, channel: &Channel, kind: Socket) -> Result<usize> {
        Guest::socket(self, channel, kind)
    }

    fn names(&self, datagrams: bool) -> Result<usize> {
        Ok(std::os::fd::IntoRawFd::into_raw_fd(Guest::names(self, datagrams)?) as usize)
    }

    fn proxy(&self) -> Result<usize> {
        Ok(std::os::fd::IntoRawFd::into_raw_fd(Guest::proxy(self)?) as usize)
    }
}
