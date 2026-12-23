//! What tells when a descriptor is ready on macOS: a kqueue, and a user event that wakes it.
//! Also the calls that make and take sockets as this process wants them: closed in a program it
//! starts, not raising a signal when the other side is gone, and, when asked, not waiting in
//! calls. macOS has no flags for those in the calls that make a socket, so each is set after.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// What a descriptor is ready for, as the set says it.
pub(crate) struct Event {
    pub(crate) token: u64,
    pub(crate) read: bool,
    pub(crate) write: bool,
    /// It failed or its other side hung up: whatever waits for it runs.
    pub(crate) broken: bool,
}

/// How many events a wait takes at once.
const EVENTS: usize = 64;

/// The user event's identifier: one per set.
const RING: libc::uintptr_t = 1;

pub(crate) struct Set {
    queue: OwnedFd,
    wake: u64,
}

fn made(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: made just now, and the caller's own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn change(
    ident: libc::uintptr_t,
    filter: i16,
    flags: u16,
    fflags: u32,
    token: u64,
) -> libc::kevent {
    libc::kevent {
        ident,
        filter,
        flags,
        fflags,
        data: 0,
        udata: token as *mut libc::c_void,
    }
}

impl Set {
    /// A set whose [`Set::wake`] says the token `wake`.
    pub(crate) fn new(wake: u64) -> io::Result<Self> {
        // SAFETY: no argument.
        let queue = made(unsafe { libc::kqueue() })?;
        // A kqueue is not inherited by a program this process starts.
        let set = Self { queue, wake };
        set.apply(&[change(
            RING,
            libc::EVFILT_USER,
            libc::EV_ADD | libc::EV_CLEAR,
            0,
            wake,
        )])?;
        Ok(set)
    }

    fn apply(&self, changes: &[libc::kevent]) -> io::Result<()> {
        // SAFETY: the changes are read during the call; no event is taken.
        let done = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                changes.as_ptr(),
                changes.len() as libc::c_int,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if done == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// A kqueue holds a descriptor only while something is asked of it: nothing to do.
    pub(crate) fn add(&self, _fd: RawFd, _token: u64) -> io::Result<()> {
        Ok(())
    }

    /// Has the set say once when `fd` is ready to be read (`read`) or written (`write`). What it
    /// was to say before stays asked; a word for what nobody waits for any more is let pass.
    pub(crate) fn arm(&self, fd: RawFd, token: u64, read: bool, write: bool) {
        let once = libc::EV_ADD | libc::EV_ONESHOT;
        let mut changes = Vec::with_capacity(2);
        if read {
            changes.push(change(fd as _, libc::EVFILT_READ, once, 0, token));
        }
        if write {
            changes.push(change(fd as _, libc::EVFILT_WRITE, once, 0, token));
        }
        if !changes.is_empty() {
            let _ = self.apply(&changes);
        }
    }

    /// Takes `fd` out of the set, before it is closed.
    pub(crate) fn remove(&self, fd: RawFd) {
        // Each on its own: one that is not asked is refused without the other being kept.
        for filter in [libc::EVFILT_READ, libc::EVFILT_WRITE] {
            let _ = self.apply(&[change(fd as _, filter, libc::EV_DELETE, 0, 0)]);
        }
    }

    /// Waits until something is ready, and says what. An interrupted wait says nothing.
    pub(crate) fn wait(&self, found: &mut Vec<Event>) -> io::Result<()> {
        found.clear();
        // SAFETY: zeroed is a valid value of the plain structure.
        let mut events: [libc::kevent; EVENTS] = unsafe { std::mem::zeroed() };
        // SAFETY: room for as many events as said; it waits until there is one.
        let count = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                EVENTS as libc::c_int,
                std::ptr::null(),
            )
        };
        if count == -1 {
            let error = io::Error::last_os_error();
            return match error.kind() {
                io::ErrorKind::Interrupted => Ok(()),
                _ => Err(error),
            };
        }
        for event in &events[..count as usize] {
            let token = event.udata as u64;
            if event.filter == libc::EVFILT_USER {
                found.push(Event {
                    token: self.wake,
                    read: true,
                    write: false,
                    broken: false,
                });
                continue;
            }
            let broken = event.flags & libc::EV_ERROR != 0;
            found.push(Event {
                token,
                // The other side's end reads as the end of what comes.
                read: event.filter == libc::EVFILT_READ,
                write: event.filter == libc::EVFILT_WRITE,
                broken,
            });
        }
        Ok(())
    }

    /// Has the set say the token it was made with, once for any number of calls before it does.
    pub(crate) fn wake(&self) {
        let _ = self.apply(&[change(
            RING,
            libc::EVFILT_USER,
            0,
            libc::NOTE_TRIGGER,
            self.wake,
        )]);
    }

    /// The user event clears itself once said.
    pub(crate) fn woke(&self) {}
}

/// The flags of a send that does not wait. The socket raises no signal when the other side is
/// gone, as [`quiet`] made it.
pub(crate) const SEND: libc::c_int = libc::MSG_DONTWAIT;

/// Has `fd` closed in a program this process starts, and not wait in calls when `at_once`.
fn set_flags(fd: &OwnedFd, at_once: bool) -> io::Result<()> {
    // SAFETY: an open descriptor of the caller's.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    if at_once {
        // SAFETY: as above.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        // SAFETY: as above.
        if flags == -1
            || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// A new socket of this process's, closed in a program it starts and raising no signal, which
/// does not wait in calls when `at_once`.
pub(crate) fn socket(
    domain: libc::c_int,
    kind: libc::c_int,
    protocol: libc::c_int,
    at_once: bool,
) -> io::Result<OwnedFd> {
    // SAFETY: plain values.
    let fd = made(unsafe { libc::socket(domain, kind, protocol) })?;
    set_flags(&fd, at_once)?;
    quiet(fd.as_raw_fd())?;
    Ok(fd)
}

/// Takes who connected to the listening `fd`, as [`socket`] makes a socket. -1 and the error, as
/// the call says it.
pub(crate) fn accept(fd: RawFd, at_once: bool) -> isize {
    // SAFETY: plain values; who came is not asked for.
    let taken = unsafe { libc::accept(fd, std::ptr::null_mut(), std::ptr::null_mut()) };
    if taken == -1 {
        return -1;
    }
    // SAFETY: made just now, and this function's own until it is given back.
    let owned = unsafe { OwnedFd::from_raw_fd(taken) };
    match set_flags(&owned, at_once).and_then(|()| quiet(owned.as_raw_fd())) {
        Ok(()) => {
            std::mem::forget(owned);
            taken as isize
        }
        Err(error) => {
            drop(owned);
            // The error stays the thread's last, as the caller reads it.
            // SAFETY: the thread's own error number.
            unsafe { *libc::__error() = error.raw_os_error().unwrap_or(libc::EIO) };
            -1
        }
    }
}

/// macOS's `fcntl` command that has a write to a descriptor raise no `SIGPIPE`
/// (`<sys/fcntl.h>`).
const F_SETNOSIGPIPE: libc::c_int = 73;

/// Has a write to `fd` raise no signal when the other side is gone: a socket says so as an
/// option, and any descriptor, a pipe too, as a flag of its own.
pub(crate) fn quiet(fd: RawFd) -> io::Result<()> {
    // SAFETY: a plain value; a descriptor of any kind takes the flag.
    if unsafe { libc::fcntl(fd, F_SETNOSIGPIPE, 1) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The user of the process at the other side of the connected Unix socket `fd`.
pub(crate) fn peer_user(fd: RawFd) -> Option<u32> {
    let (mut user, mut group) = (u32::MAX, u32::MAX);
    // SAFETY: two numbers of this frame's that the call fills.
    let known = unsafe { libc::getpeereid(fd, &mut user, &mut group) } == 0;
    known.then_some(user)
}

/// The guest kernel's number for the host's error `number`. macOS numbers its errors as Linux
/// does up to 34 only; past that, each is told as Linux numbers it, and one Linux has no word
/// for as `EIO`.
pub(crate) fn guest(number: i32) -> i32 {
    match number {
        0..=34 => number,
        libc::EAGAIN => errno::EAGAIN,
        libc::EINPROGRESS => errno::EINPROGRESS,
        libc::EALREADY => 114,
        libc::ENOTSOCK => errno::ENOTSOCK,
        libc::EDESTADDRREQ => 89,
        libc::EMSGSIZE => errno::EMSGSIZE,
        libc::EPROTOTYPE => 91,
        libc::ENOPROTOOPT => 92,
        libc::EPROTONOSUPPORT => 93,
        libc::ESOCKTNOSUPPORT => 94,
        libc::ENOTSUP | libc::EOPNOTSUPP => 95,
        libc::EPFNOSUPPORT => 96,
        libc::EAFNOSUPPORT => 97,
        libc::EADDRINUSE => 98,
        libc::EADDRNOTAVAIL => 99,
        libc::ENETDOWN => 100,
        libc::ENETUNREACH => 101,
        libc::ENETRESET => 102,
        libc::ECONNABORTED => 103,
        libc::ECONNRESET => 104,
        libc::ENOBUFS => errno::ENOBUFS,
        libc::EISCONN => 106,
        libc::ENOTCONN => 107,
        libc::ESHUTDOWN => 108,
        libc::ETOOMANYREFS => 109,
        libc::ETIMEDOUT => 110,
        libc::ECONNREFUSED => 111,
        libc::ELOOP => 40,
        libc::ENAMETOOLONG => 36,
        libc::EHOSTDOWN => 112,
        libc::EHOSTUNREACH => 113,
        libc::ENOTEMPTY => 39,
        libc::EDQUOT => 122,
        libc::ENOLCK => 37,
        libc::ENOSYS => 38,
        libc::EOVERFLOW => 75,
        libc::ECANCELED => 125,
        libc::EPROTO => 71,
        _ => 5,
    }
}
/// The guest kernel's numbers of the errors this crate's host code looks for, which a host's
/// numbers are told as ([`guest`]).
pub(crate) mod errno {
    pub(crate) const EINTR: i32 = 4;
    pub(crate) const EAGAIN: i32 = 11;
    pub(crate) const ENOTSOCK: i32 = 88;
    pub(crate) const EMSGSIZE: i32 = 90;
    pub(crate) const ENOBUFS: i32 = 105;
    pub(crate) const EINPROGRESS: i32 = 115;
}
