//! The pieces a program of the host is given, on Linux: the kernel's memory is one file, so a
//! connection's pieces are moved into a file of their own (`dsx_memory::Pool::lend`), one after
//! another from its start, and the kernel's process maps that file where the pieces were. The
//! program is given a descriptor of that file, with only the access it takes, as the socket
//! carries descriptors: with the head's first byte. Each piece's handle in the head is where it
//! is in the file.

use super::{Access, Head, Lent, HEAD_LEN};
use dsx_memory::Gathered;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

/// The kernel's descriptor of the file it gives a program, and where each piece is in it.
struct File {
    file: OwnedFd,
    values: Vec<u64>,
}

impl Lent for File {
    fn values(&self) -> &[u64] {
        &self.values
    }

    fn file(&self) -> Option<BorrowedFd<'_>> {
        Some(self.file.as_fd())
    }
}

/// What the kernel gives a program of the host that takes `pieces` pieces of `file`, one after
/// another from its start, with `access`: a descriptor of its own of the file, which only reads
/// when the program only reads.
pub fn lend_file(file: BorrowedFd<'_>, pieces: usize, access: Access) -> io::Result<Box<dyn Lent>> {
    let file = match access {
        Access::Write => file.try_clone_to_owned()?,
        Access::Read => {
            // A descriptor of the same file that may not write: opened anew, for reading.
            let path = format!("/proc/self/fd/{}\0", file.as_raw_fd());
            // SAFETY: a path that ends in a zero byte, and plain flags.
            let opened =
                unsafe { libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
            if opened < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: a descriptor made above that nothing else owns.
            unsafe { OwnedFd::from_raw_fd(opened) }
        }
    };
    let values = (0..pieces as u64)
        .map(|piece| piece * super::super::SHARED_PIECE)
        .collect();
    Ok(Box::new(File { file, values }))
}

/// What a program of the host reads and writes the kernel's connection through: the Unix socket
/// it accepted.
pub trait Stream: io::Read + io::Write + AsFd {}

impl<T: io::Read + io::Write + AsFd + ?Sized> Stream for T {}

/// Waits until `socket` has something to read, or has ended.
fn wait_readable(socket: BorrowedFd<'_>) -> io::Result<()> {
    let mut wait = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one structure, as many as said.
    match unsafe { libc::poll(&mut wait, 1, -1) } {
        -1 => {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => Ok(()),
                _ => Err(error),
            }
        }
        _ => Ok(()),
    }
}

/// Reads the kernel's head from `stream`, and the descriptor that comes with its first byte.
pub(super) fn read_head<S: Stream + ?Sized>(
    stream: &mut S,
) -> io::Result<Option<(Head, Option<OwnedFd>)>> {
    let mut fixed = [0u8; HEAD_LEN];
    let mut got = 0;
    let mut given: Option<OwnedFd> = None;
    // Room for the control message of one descriptor, aligned as the call wants it.
    let mut control = [0u64; 8];
    while got < HEAD_LEN {
        let mut part = libc::iovec {
            iov_base: fixed[got..].as_mut_ptr().cast(),
            iov_len: HEAD_LEN - got,
        };
        // SAFETY: the structure is plain data, and zero is a valid value of it.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of_val(&control) as _;
        let socket = stream.as_fd();
        // SAFETY: the message names memory of this function's, as much as it says.
        let count =
            unsafe { libc::recvmsg(socket.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
        if count < 0 {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => {
                    wait_readable(socket)?;
                    continue;
                }
                _ => return Err(error),
            }
        }
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        got += count as usize;
        // SAFETY: the message as the call filled it.
        let mut header = unsafe { libc::CMSG_FIRSTHDR(&message) };
        while !header.is_null() {
            // SAFETY: a header the call wrote, inside the control memory.
            let (level, kind, len) = unsafe {
                (
                    (*header).cmsg_level,
                    (*header).cmsg_type,
                    (*header).cmsg_len,
                )
            };
            if level == libc::SOL_SOCKET && kind == libc::SCM_RIGHTS {
                // SAFETY: as above; the data follows the header.
                let data = unsafe { libc::CMSG_DATA(header) };
                // The length's type differs between C libraries.
                #[allow(clippy::unnecessary_cast)]
                // SAFETY: plain arithmetic of the header's own size.
                let room = len as usize - unsafe { libc::CMSG_LEN(0) } as usize;
                for index in 0..room / std::mem::size_of::<libc::c_int>() {
                    // SAFETY: inside the data the header says it has.
                    let fd = unsafe { data.cast::<libc::c_int>().add(index).read_unaligned() };
                    // SAFETY: a descriptor the call put into this process for this function.
                    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                    // Only the first is the kernel's file; any other is closed.
                    if given.is_none() {
                        given = Some(fd);
                    }
                }
            }
            // SAFETY: the message and a header of it.
            header = unsafe { libc::CMSG_NXTHDR(&message, header) };
        }
    }
    Ok(Head::read_after(fixed, stream)?.map(|head| (head, given)))
}

pub(super) fn take_pieces<S: Stream + ?Sized>(
    _stream: &mut S,
    head: &Head,
    given: Option<OwnedFd>,
) -> io::Result<Pieces> {
    let file = given.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the kernel's head named memory but no file came with it",
        )
    })?;
    let in_order = (head.handles.iter().enumerate())
        .all(|(index, &at)| at == index as u64 * super::super::SHARED_PIECE);
    if !in_order {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the pieces are not one after another in the kernel's file",
        ));
    }
    Ok(Pieces {
        file,
        length: head.length as usize,
        access: head.access,
    })
}

/// The pieces a program of the host took, not mapped yet: its own descriptor of the file that
/// holds them, one after another from its start. A program that maps each piece where it wants it
/// maps that file at `index * SHARED_PIECE`; [`Pieces::map`] maps them side by side.
pub struct Pieces {
    file: OwnedFd,
    length: usize,
    access: Access,
}

impl Pieces {
    /// How many bytes the guest's program mapped, as the head says.
    pub fn len(&self) -> usize {
        self.length
    }

    /// Whether there is nothing. There always is something.
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// What this process may do with them.
    pub fn access(&self) -> Access {
        self.access
    }

    /// The file that holds the pieces.
    pub fn file(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }

    /// The file itself, for a program that keeps it.
    pub fn into_file(self) -> OwnedFd {
        self.file
    }

    /// Maps the pieces side by side. The view keeps the file once the descriptor is closed.
    pub fn map(self) -> io::Result<Taken> {
        let view = Gathered::of_file(self.file.as_fd(), self.length, self.access == Access::Write)?;
        Ok(Taken {
            view,
            length: self.length,
            access: self.access,
        })
    }
}

/// The memory a program of the host took, mapped in its process. It stays its own, whatever
/// becomes of the connection, until this is dropped.
pub struct Taken {
    view: Gathered,
    length: usize,
    access: Access,
}

impl Taken {
    /// The first byte, in this process.
    pub fn as_ptr(&self) -> *mut u8 {
        self.view.as_ptr()
    }

    /// How many bytes the guest's program mapped, as the head says.
    pub fn len(&self) -> usize {
        self.length
    }

    /// Whether there is nothing. There always is something.
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// What this process may do with it.
    pub fn access(&self) -> Access {
        self.access
    }
}

impl dsx_transport::SharedMemory for Taken {
    fn as_ptr(&self) -> *mut u8 {
        self.view.as_ptr()
    }

    fn len(&self) -> usize {
        self.length
    }
}
