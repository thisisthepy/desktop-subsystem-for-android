//! A socket of the host's on macOS, or one for echo requests of ICMP, for a process that hands
//! it to another.

use dsx_syscall::channel::Socket as Kind;
use std::io::{Error, Result};

pub(crate) struct Socket(libc::c_int);

impl Socket {
    pub(crate) fn new(kind: Kind) -> Result<Self> {
        let family = if kind.ipv6 {
            libc::AF_INET6
        } else {
            libc::AF_INET
        };
        let (sort, protocol) = match (kind.echoes, kind.datagrams) {
            (true, _) if kind.ipv6 => (libc::SOCK_DGRAM, libc::IPPROTO_ICMPV6),
            (true, _) => (libc::SOCK_DGRAM, libc::IPPROTO_ICMP),
            (false, true) => (libc::SOCK_DGRAM, libc::IPPROTO_UDP),
            (false, false) => (libc::SOCK_STREAM, libc::IPPROTO_TCP),
        };
        // SAFETY: plain values.
        let socket = unsafe { libc::socket(family, sort, protocol) };
        if socket < 0 {
            return Err(Error::last_os_error());
        }
        let made = Self(socket);
        // SAFETY: a descriptor of this value's own.
        if unsafe { libc::fcntl(socket, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(Error::last_os_error());
        }
        Ok(made)
    }

    pub(crate) fn handle(&self) -> usize {
        self.0 as usize
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        // SAFETY: this value's own, open.
        unsafe { libc::close(self.0) };
    }
}
