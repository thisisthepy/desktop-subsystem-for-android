//! The sockets of the host's that a guest process makes, and the pipes that its echo requests
//! come over.
//!
//! The kernel's process connects them and carries their bytes. They are made here because the
//! host knows a connection by the program that made its socket, from the first packet to the
//! last: so its firewall and its filters see the guest's program, not its kernel.

#[cfg(windows)]
#[path = "socket.mingw.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "socket.macos.rs"]
mod host;

use dsx_syscall::channel::Socket;
use std::io::Result;

/// A socket this process made. It closes this process's handle when it goes, and nothing else.
pub(crate) struct HostSocket(host::Socket);

impl HostSocket {
    pub(crate) fn new(kind: Socket) -> Result<Self> {
        host::Socket::new(kind).map(Self)
    }

    pub(crate) fn handle(&self) -> usize {
        self.0.handle()
    }
}
