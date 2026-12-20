//! Reading logd from inside the guest: its reader socket. What logd's requests and entries are
//! is `dsa_logd`'s, which the host reads them with too.

pub use dsa_logd::*;

/// A connection to logd's reader socket.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub struct LogdSocket(std::os::fd::OwnedFd);

#[cfg(any(target_os = "linux", target_os = "android"))]
impl LogdSocket {
    /// Connects to logd at `path` and sends `request`.
    pub fn open(path: &str, request: &str) -> std::io::Result<LogdSocket> {
        use std::io::{Error, ErrorKind};
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        // SAFETY: plain socket creation; the result is checked.
        let fd =
            unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: fd is a new descriptor this function owns from here on.
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: sockaddr_un is plain data; zero is a valid starting value.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = path.as_bytes();
        if bytes.len() >= address.sun_path.len() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the socket path is too long",
            ));
        }
        for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
            *slot = *byte as libc::c_char;
        }
        // SAFETY: address is a valid sockaddr_un of the size given.
        let connected = unsafe {
            libc::connect(
                socket.as_raw_fd(),
                &address as *const libc::sockaddr_un as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
            )
        };
        if connected < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: writes from a valid buffer of the length given.
        let written = unsafe {
            libc::write(
                socket.as_raw_fd(),
                request.as_ptr() as *const libc::c_void,
                request.len(),
            )
        };
        if written < 0 {
            return Err(Error::last_os_error());
        }
        Ok(LogdSocket(socket))
    }

    /// The next packet, waiting at most `timeout_ms`. `Ok(None)` when none came in time; an
    /// empty packet when logd closed the socket (a dump is over).
    pub fn next(&mut self, timeout_ms: i32) -> std::io::Result<Option<Vec<u8>>> {
        use std::os::fd::AsRawFd;
        let mut poll = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, timeout_ms) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(error);
        }
        if ready == 0 {
            return Ok(None);
        }
        let mut packet = vec![0u8; MAX_ENTRY + 64];
        // SAFETY: reads into a buffer of the length given.
        let read = unsafe {
            libc::read(
                self.0.as_raw_fd(),
                packet.as_mut_ptr() as *mut libc::c_void,
                packet.len(),
            )
        };
        if read < 0 {
            return Err(std::io::Error::last_os_error());
        }
        packet.truncate(read as usize);
        Ok(Some(packet))
    }
}
