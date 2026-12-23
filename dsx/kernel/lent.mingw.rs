//! The pieces a program of the host is given, on Windows: each piece of the kernel's memory is a
//! section of the paging file of its own. The kernel's process runs in a container that may not
//! reach other programs' processes, so it does not put the handles in the program's process: it
//! makes handles of its own with only the access the program takes, and the program, which may
//! reach the kernel's process, duplicates those. The program knows the kernel's process from its
//! pipe: Windows says who opened it.

use super::{Access, Head, Lent};
use dsx_memory::Gathered;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows_sys::Win32::System::Memory::{FILE_MAP_READ, FILE_MAP_WRITE};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

/// Handles of this process's own, closed when this goes.
struct Handles(Vec<u64>);

impl Lent for Handles {
    fn values(&self) -> &[u64] {
        &self.0
    }
}

impl Drop for Handles {
    fn drop(&mut self) {
        for &handle in &self.0 {
            // SAFETY: a handle this value made and nobody else closes.
            unsafe { CloseHandle(handle as HANDLE) };
        }
    }
}

/// The section access a program with `access` is given.
fn section_access(access: Access) -> u32 {
    match access {
        Access::Read => FILE_MAP_READ,
        Access::Write => FILE_MAP_READ | FILE_MAP_WRITE,
    }
}

/// Handles of this process's own of `sections`, which stay open here, with only `access`.
pub fn lend_sections(sections: &[usize], access: Access) -> io::Result<Box<dyn Lent>> {
    let mut lent = Handles(Vec::with_capacity(sections.len()));
    for &section in sections {
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: an open section of this process's, and room for the new handle.
        let made = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                section as HANDLE,
                GetCurrentProcess(),
                &mut handle,
                section_access(access),
                0,
                0,
            )
        };
        if made == 0 {
            return Err(io::Error::last_os_error());
        }
        lent.0.push(handle as u64);
    }
    Ok(Box::new(lent))
}

/// What a program of the host reads and writes the kernel's connection through: a pipe it serves.
pub trait Stream: io::Read + io::Write + AsHandle {}

impl<T: io::Read + io::Write + AsHandle + ?Sized> Stream for T {}

/// Reads the kernel's head from `stream`. Nothing comes with it on Windows.
pub(super) fn read_head<S: Stream + ?Sized>(stream: &mut S) -> io::Result<Option<(Head, ())>> {
    Ok(Head::read(stream)?.map(|head| (head, ())))
}

/// The pieces a program of the host took, not mapped yet: a section handle of its own of each,
/// in their order. A program that maps each piece where it wants it (the renderer, into ranges it
/// reserved) takes the handles; [`Pieces::map`] maps them side by side.
pub struct Pieces {
    sections: Vec<OwnedHandle>,
    places: Vec<u64>,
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

    /// Each piece's section, of [`super::super::SHARED_PIECE`] bytes, in their order.
    pub fn sections(&self) -> impl Iterator<Item = BorrowedHandle<'_>> {
        self.sections.iter().map(AsHandle::as_handle)
    }

    /// Each piece's place in the kernel's memory, in their order, as the head says: what the
    /// program says it shows where, when the host counts each page that processes share once
    /// (`dsx_memory::views`).
    pub fn places(&self) -> &[u64] {
        &self.places
    }

    /// The sections themselves, for a program that keeps them.
    pub fn into_sections(self) -> Vec<OwnedHandle> {
        self.sections
    }

    /// The sections themselves, each with its place in the kernel's memory ([`Pieces::places`]),
    /// for a program that keeps them and maps them where it wants.
    pub fn into_placed(self) -> Vec<(OwnedHandle, u64)> {
        self.sections.into_iter().zip(self.places).collect()
    }

    /// Maps the pieces side by side. The views keep the sections once the handles are closed.
    pub fn map(self) -> io::Result<Taken> {
        let sections: Vec<usize> = (self.sections.iter())
            .map(|handle| handle.as_raw_handle() as usize)
            .collect();
        let view = Gathered::of_sections(&sections, &self.places, self.access == Access::Write)?;
        Ok(Taken {
            view,
            length: self.length,
            access: self.access,
        })
    }
}

/// The memory a program of the host took, mapped side by side in its process. It stays its own,
/// whatever becomes of the connection, until this is dropped.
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

/// Takes the pieces `head` names from the kernel's process at the other end of `pipe`, a pipe a
/// program of the host serves, and maps them. The program says [`super::TAKEN`] on the pipe next,
/// before anything else it sends.
pub fn take(pipe: BorrowedHandle<'_>, head: &Head) -> io::Result<Taken> {
    duplicate(pipe, head)?.map()
}

pub(super) fn take_pieces<S: Stream + ?Sized>(
    stream: &mut S,
    head: &Head,
    _given: (),
) -> io::Result<Pieces> {
    duplicate(stream.as_handle(), head)
}

/// Duplicates the sections `head` names out of the kernel's process at the other end of `pipe`.
fn duplicate(pipe: BorrowedHandle<'_>, head: &Head) -> io::Result<Pieces> {
    let mut kernel = 0;
    // SAFETY: an open pipe of this process's, and room for the number.
    if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut kernel) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: plain values; the handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, kernel) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut sections = Vec::with_capacity(head.handles.len());
    let mut taken = Ok(());
    for &handle in &head.handles {
        let mut mine: HANDLE = std::ptr::null_mut();
        // SAFETY: the kernel's process, opened above, and room for the new handle. The kernel
        // keeps its handle open until this program says it took it.
        let made = unsafe {
            DuplicateHandle(
                process,
                handle as HANDLE,
                GetCurrentProcess(),
                &mut mine,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if made == 0 {
            taken = Err(io::Error::last_os_error());
            break;
        }
        // SAFETY: a handle made above that nothing else owns.
        sections.push(unsafe { OwnedHandle::from_raw_handle(mine) });
    }
    // SAFETY: opened above.
    unsafe { CloseHandle(process) };
    taken?;
    Ok(Pieces {
        sections,
        places: head.places.clone(),
        length: head.length as usize,
        access: head.access,
    })
}
