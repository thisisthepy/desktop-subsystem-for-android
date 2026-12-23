//! What finding a way takes on macOS: the socket's descriptor, and who answers a proxy that asks
//! who the user is, and which addresses the guest is kept from.

use dsx_kernel::guard::{Guard, Own, Peers};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::Arc;

/// The number the kernel's process fetches `stream` by.
pub(crate) fn value(stream: &TcpStream) -> u64 {
    stream.as_raw_fd() as u64
}

/// Who answers a proxy that asks who the user is: nobody, so the program is told that it asked.
pub(crate) fn signer() -> Box<dyn dsx_proxy::sign::Signer> {
    Box::new(dsx_proxy::sign::Nobody)
}

/// Whether the guest is kept from `to`, one of the host's own services, as the kernel's process
/// keeps every other connection of the guest's. The host is asked for its addresses for this one
/// connection, so this process follows no news of them.
pub(crate) fn refuses(to: SocketAddr) -> bool {
    crate::contain::contained()
        && Guard::new(Arc::new(Own::new(dsx_kernel::networks::own_addresses)))
            .check(to, &Peers::default())
            .is_err()
}
