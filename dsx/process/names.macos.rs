//! The pipes names and proxies go over on macOS: a pair of connected Unix sockets, one end the
//! kernel's process keeps and the other the guest process is given over its control's socket.

/// The host's resolver, which the guest's names are asked of.
pub(crate) use dsx_names::host::SystemResolver as Resolver;
use std::fs::File;
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// Both ends of a pipe that nobody else has. The kernel's end, the first, is read and written
/// while others are.
pub(crate) fn pair() -> Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for the two descriptors.
    let made = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, ends.as_mut_ptr()) };
    if made != 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: made just now, and this function's own.
    let ends = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    // The host makes no socket that a started program does not get: each end is kept from them.
    for end in [&ends.0, &ends.1] {
        // SAFETY: a descriptor of this function's own.
        if unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(Error::last_os_error());
        }
        // A write to an end whose other is gone fails, and does not end the process.
        let on: libc::c_int = 1;
        // SAFETY: an option of the size said.
        unsafe {
            libc::setsockopt(
                end.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                std::ptr::from_ref(&on).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
    }
    Ok(ends)
}

/// The process's end of a pipe, by the descriptor of it that it was given.
///
/// # Safety
///
/// `handle` is this process's, open, and nobody else here has it.
pub(crate) unsafe fn open(handle: usize) -> File {
    // SAFETY: the caller's contract.
    unsafe { File::from_raw_fd(handle as RawFd) }
}
