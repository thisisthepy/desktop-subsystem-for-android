//! What finding a way takes Windows' way: the socket's handle, and who answers a proxy that asks
//! who the user is.

use std::net::TcpStream;
use std::os::windows::io::AsRawSocket;

/// The number the kernel's process fetches `stream` by.
pub(crate) fn value(stream: &TcpStream) -> u64 {
    stream.as_raw_socket()
}

/// Who answers a proxy that asks who the user is: the user, through the program outside the
/// container when there is one.
pub(crate) fn signer() -> Box<dyn dsx_proxy::sign::Signer> {
    crate::sign::signer()
}

/// Whether this process keeps the guest from `_to`: never, as the app container has the host refuse
/// what goes to the host's own services.
pub(crate) fn refuses(_to: std::net::SocketAddr) -> bool {
    false
}
