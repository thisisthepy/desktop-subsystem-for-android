//! What tells when a descriptor is ready on Linux: an epoll set, and an eventfd that wakes it.
//! Also the calls that make and take sockets as this process wants them: closed in a program it
//! starts, and, when asked, not waiting in calls.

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

pub(crate) struct Set {
    epoll: OwnedFd,
    /// An eventfd: [`Set::wake`] was called.
    wake: OwnedFd,
}

fn made(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: made just now, and the caller's own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

impl Set {
    /// A set whose [`Set::wake`] says the token `wake`.
    pub(crate) fn new(wake: u64) -> io::Result<Self> {
        // SAFETY: plain values.
        let epoll = made(unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) })?;
        // SAFETY: plain values.
        let ring = made(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) })?;
        let set = Self { epoll, wake: ring };
        set.control(
            libc::EPOLL_CTL_ADD,
            set.wake.as_raw_fd(),
            libc::EPOLLIN as u32,
            wake,
        )?;
        Ok(set)
    }

    fn control(&self, how: libc::c_int, fd: RawFd, events: u32, token: u64) -> io::Result<()> {
        let mut event = libc::epoll_event { events, u64: token };
        // SAFETY: both descriptors are open, and the event is read during the call.
        if unsafe { libc::epoll_ctl(self.epoll.as_raw_fd(), how, fd, &mut event) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Puts `fd` in the set, which says nothing of it until it is armed.
    pub(crate) fn add(&self, fd: RawFd, token: u64) -> io::Result<()> {
        self.control(libc::EPOLL_CTL_ADD, fd, libc::EPOLLONESHOT as u32, token)
    }

    /// Has the set say once when `fd` is ready to be read (`read`) or written (`write`), in
    /// place of what it was to say before.
    pub(crate) fn arm(&self, fd: RawFd, token: u64, read: bool, write: bool) {
        let mut events = libc::EPOLLONESHOT as u32;
        if read {
            events |= (libc::EPOLLIN | libc::EPOLLRDHUP) as u32;
        }
        if write {
            events |= libc::EPOLLOUT as u32;
        }
        if read || write {
            let _ = self.control(libc::EPOLL_CTL_MOD, fd, events, token);
        }
    }

    /// Takes `fd` out of the set, before it is closed.
    pub(crate) fn remove(&self, fd: RawFd) {
        // SAFETY: the descriptor is open; the call reads no event for this.
        unsafe {
            libc::epoll_ctl(
                self.epoll.as_raw_fd(),
                libc::EPOLL_CTL_DEL,
                fd,
                std::ptr::null_mut(),
            )
        };
    }

    /// Waits until something is ready, and says what. An interrupted wait says nothing.
    pub(crate) fn wait(&self, found: &mut Vec<Event>) -> io::Result<()> {
        found.clear();
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; EVENTS];
        // SAFETY: room for as many events as said; it waits until there is one.
        let count = unsafe {
            libc::epoll_wait(
                self.epoll.as_raw_fd(),
                events.as_mut_ptr(),
                EVENTS as i32,
                -1,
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
            let flags = event.events;
            found.push(Event {
                token: event.u64,
                read: flags & (libc::EPOLLIN | libc::EPOLLRDHUP) as u32 != 0,
                write: flags & libc::EPOLLOUT as u32 != 0,
                broken: flags & (libc::EPOLLERR | libc::EPOLLHUP) as u32 != 0,
            });
        }
        Ok(())
    }

    /// Has the set say the token it was made with, once for any number of calls before it does.
    pub(crate) fn wake(&self) {
        let one = 1u64;
        // SAFETY: eight bytes of this frame's, which the eventfd adds to its count.
        unsafe { libc::write(self.wake.as_raw_fd(), std::ptr::from_ref(&one).cast(), 8) };
    }

    /// Has the set say the wake's token again only after the next [`Set::wake`].
    pub(crate) fn woke(&self) {
        let mut count = 0u64;
        // SAFETY: eight bytes of this frame's, which an eventfd writes.
        unsafe {
            libc::read(
                self.wake.as_raw_fd(),
                std::ptr::from_mut(&mut count).cast(),
                8,
            )
        };
    }
}

/// The flags of a send that neither waits nor raises a signal when the other side is gone.
pub(crate) const SEND: libc::c_int = libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;

/// A new socket of this process's, closed in a program it starts, which does not wait in calls
/// when `at_once`.
pub(crate) fn socket(
    domain: libc::c_int,
    kind: libc::c_int,
    protocol: libc::c_int,
    at_once: bool,
) -> io::Result<OwnedFd> {
    let kind = kind | libc::SOCK_CLOEXEC | if at_once { libc::SOCK_NONBLOCK } else { 0 };
    // SAFETY: plain values.
    made(unsafe { libc::socket(domain, kind, protocol) })
}

/// Takes who connected to the listening `fd`, as [`socket`] makes a socket. -1 and the error, as
/// the call says it.
pub(crate) fn accept(fd: RawFd, at_once: bool) -> isize {
    let flags = libc::SOCK_CLOEXEC | if at_once { libc::SOCK_NONBLOCK } else { 0 };
    // SAFETY: plain values; who came is not asked for.
    (unsafe { libc::accept4(fd, std::ptr::null_mut(), std::ptr::null_mut(), flags) }) as isize
}

/// Has a write to `fd` raise no signal when the other side is gone: Linux's sends say so each
/// time ([`SEND`]), so nothing is needed.
pub(crate) fn quiet(_fd: RawFd) -> io::Result<()> {
    Ok(())
}

/// The user of the process at the other side of the connected Unix socket `fd`.
pub(crate) fn peer_user(fd: RawFd) -> Option<u32> {
    let mut who = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: room of the size given.
    let known = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut who).cast(),
            &mut length,
        )
    } == 0;
    known.then_some(who.uid)
}

/// Linux's error numbers are the guest kernel's.
pub(crate) fn guest(number: i32) -> i32 {
    number
}
/// The guest kernel's numbers of the errors this crate's host code looks for, which a host's
/// numbers are told as ([`guest`]).
pub(crate) mod errno {
    pub(crate) const EINTR: i32 = 4;
    pub(crate) const EAGAIN: i32 = 11;
    pub(crate) const ENOTSOCK: i32 = 88;
    pub(crate) const EINPROGRESS: i32 = 115;
}
