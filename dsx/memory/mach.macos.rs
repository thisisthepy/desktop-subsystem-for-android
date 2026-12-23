//! The Mach calls a guest's memory is made of on macOS: named memory entries, their mappings, and
//! what this process tells the host of pages it no longer needs.
//!
//! A named memory entry is a piece of memory with a port that names it. Whoever holds a send
//! right to the port maps the same pages, so the kernel's process and a guest process share
//! memory through it, and the right is all that is handed over. The process that makes an entry
//! "ledger tagged" owns its pages: the host counts them in that process's footprint, once,
//! however many processes map them. Pages nobody touched take no memory.

use std::io::{Error, ErrorKind, Result};

/// A Mach port's name in this process.
pub(crate) type Port = u32;

/// The most one entry holds. The host keeps an object of shared memory at 4 GiB at most, so a
/// larger range is several entries, each a whole number of the pool's pieces.
pub(crate) const ENTRY: u64 = (4 << 30) - crate::VIEW;

const KERN_SUCCESS: i32 = 0;
const KERN_NO_SPACE: i32 = 3;
const KERN_RESOURCE_SHORTAGE: i32 = 6;

pub(crate) const VM_PROT_READ: i32 = 0x1;
pub(crate) const VM_PROT_WRITE: i32 = 0x2;
pub(crate) const VM_PROT_EXECUTE: i32 = 0x4;

/// `MAP_MEM_NAMED_CREATE`: the entry is new memory, not a range of a map.
const NAMED_CREATE: i32 = 0x02_0000;
/// `MAP_MEM_LEDGER_TAGGED`: the task that makes the entry owns its pages.
const LEDGER_TAGGED: i32 = 0x00_2000;

const VM_FLAGS_FIXED: i32 = 0x0000;
const VM_FLAGS_ANYWHERE: i32 = 0x0001;
const VM_FLAGS_OVERWRITE: i32 = 0x4000;
/// A process this one starts gets nothing of the mapping.
const VM_INHERIT_NONE: u32 = 2;

extern "C" {
    static mach_task_self_: Port;
    fn mach_make_memory_entry_64(
        target: Port,
        size: *mut u64,
        offset: u64,
        permission: i32,
        entry: *mut Port,
        parent: Port,
    ) -> i32;
    fn mach_vm_map(
        target: Port,
        address: *mut u64,
        size: u64,
        mask: u64,
        flags: i32,
        object: Port,
        offset: u64,
        copy: i32,
        current: i32,
        most: i32,
        inheritance: u32,
    ) -> i32;
    fn mach_port_deallocate(task: Port, name: Port) -> i32;
}

/// This process's own task.
fn task() -> Port {
    // SAFETY: the host sets the word before the program runs and never changes it.
    unsafe { mach_task_self_ }
}

/// The error a Mach call that returned `code` stands for.
fn failed(call: &str, code: i32) -> Error {
    let kind = match code {
        KERN_NO_SPACE | KERN_RESOURCE_SHORTAGE => ErrorKind::OutOfMemory,
        _ => ErrorKind::Other,
    };
    Error::new(kind, format!("{call} failed with Mach error {code}"))
}

/// The size of the host's page: 16 KiB on Apple silicon.
pub(crate) fn host_page() -> u64 {
    // SAFETY: a plain query.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(size).unwrap_or(16 << 10)
}

/// A new entry of `len` bytes of zeros that this process owns, which may hold code where it is
/// mapped to allow it (`run`). Returns its port, with one send right.
pub(crate) fn make_entry(len: u64, run: bool) -> Result<Port> {
    let mut size = len;
    let mut entry: Port = 0;
    let access = VM_PROT_READ | VM_PROT_WRITE | if run { VM_PROT_EXECUTE } else { 0 };
    // SAFETY: plain values and pointers to locals; the call makes a port of this task's own.
    let code = unsafe {
        mach_make_memory_entry_64(
            task(),
            &mut size,
            0,
            access | NAMED_CREATE | LEDGER_TAGGED,
            &mut entry,
            0,
        )
    };
    if code != KERN_SUCCESS {
        return Err(failed("mach_make_memory_entry_64", code));
    }
    if size < len {
        release(entry);
        return Err(Error::new(
            ErrorKind::OutOfMemory,
            "the host made a smaller memory entry than was asked for",
        ));
    }
    Ok(entry)
}

/// Makes entries for `len` bytes, each [`ENTRY`] bytes but the last, which has the rest.
pub(crate) fn make_entries(len: u64, run: bool) -> Result<Vec<Port>> {
    let mut entries = Vec::new();
    let mut at = 0;
    while at < len {
        match make_entry(ENTRY.min(len - at), run) {
            Ok(entry) => entries.push(entry),
            Err(error) => {
                entries.into_iter().for_each(release);
                return Err(error);
            }
        }
        at += ENTRY;
    }
    Ok(entries)
}

/// Maps the `len` bytes of `entry` from byte `offset` at `at`, in place of what this process had
/// there, shared with every other mapping of the entry. They may be used as `access` says, and
/// given at most `most` later.
///
/// # Safety
///
/// The `len` bytes at `at` are the caller's to replace.
pub(crate) unsafe fn map_at(
    at: *mut u8,
    entry: Port,
    offset: u64,
    len: u64,
    access: i32,
    most: i32,
) -> Result<()> {
    let mut address = at as u64;
    // SAFETY: the caller's contract; the call maps the entry's pages and nothing else.
    let code = unsafe {
        mach_vm_map(
            task(),
            &mut address,
            len,
            0,
            VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE,
            entry,
            offset,
            0,
            access,
            most,
            VM_INHERIT_NONE,
        )
    };
    if code != KERN_SUCCESS {
        return Err(failed("mach_vm_map", code));
    }
    Ok(())
}

/// Maps the `len` bytes of `entry` from byte `offset` anywhere the host chooses, as [`map_at`]
/// does, and returns where.
pub(crate) fn map_anywhere(entry: Port, offset: u64, len: u64, access: i32) -> Result<*mut u8> {
    let mut address = 0;
    // SAFETY: a new mapping anywhere the host chooses; nothing of this process is touched.
    let code = unsafe {
        mach_vm_map(
            task(),
            &mut address,
            len,
            0,
            VM_FLAGS_ANYWHERE,
            entry,
            offset,
            0,
            access,
            access,
            VM_INHERIT_NONE,
        )
    };
    if code != KERN_SUCCESS {
        return Err(failed("mach_vm_map", code));
    }
    Ok(address as *mut u8)
}

/// Maps the entries `entries`, which hold `len` bytes one after the other, at `at`, in place of
/// what this process had there.
///
/// # Safety
///
/// As [`map_at`], for the `len` bytes at `at`.
pub(crate) unsafe fn map_entries(
    at: *mut u8,
    entries: &[Port],
    len: u64,
    access: i32,
    most: i32,
) -> Result<()> {
    for (index, &entry) in entries.iter().enumerate() {
        let from = index as u64 * ENTRY;
        let here = ENTRY.min(len - from);
        // SAFETY: the caller's contract; each entry goes after the one before.
        unsafe { map_at(at.add(from as usize), entry, 0, here, access, most)? };
    }
    Ok(())
}

/// Lets go of this process's send right to `port`.
pub(crate) fn release(port: Port) {
    // SAFETY: the call drops one user reference of the right, or fails for a name that is none.
    unsafe { mach_port_deallocate(task(), port) };
}

/// `len` bytes of addresses anywhere the host chooses that reach nothing and take no memory: a
/// touch of them faults.
pub(crate) fn reserve(len: u64) -> Result<*mut u8> {
    // SAFETY: a new range anywhere the host chooses; nothing of this process is touched.
    let at = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        )
    };
    if at == libc::MAP_FAILED {
        return Err(Error::last_os_error());
    }
    Ok(at.cast())
}

/// `len` bytes that reach nothing ([`reserve`]), at a multiple of `block`, which is a power of
/// two and whole pages of the host's.
pub(crate) fn reserve_aligned(len: u64, block: u64) -> Result<*mut u8> {
    // The host aligns to its own page only, so a block more is taken, and what is before and
    // after the aligned part is let go of.
    let whole = len
        .checked_add(block)
        .ok_or_else(|| Error::from(ErrorKind::OutOfMemory))?;
    let taken = reserve(whole)?;
    let before = (taken as u64).next_multiple_of(block) - taken as u64;
    // SAFETY: inside the range taken above, which is a block longer than what is kept.
    let at = unsafe { taken.add(before as usize) };
    // SAFETY: both ends are of the range taken above, and nothing uses them. `before` is less
    // than a block, so the second is never empty.
    unsafe {
        if before != 0 {
            libc::munmap(taken.cast(), before as usize);
        }
        libc::munmap(at.add(len as usize).cast(), (block - before) as usize);
    }
    Ok(at)
}

/// Has the `len` bytes at `at` reach nothing, in place of what was there.
///
/// # Safety
///
/// The `len` bytes at `at` are the caller's to replace.
pub(crate) unsafe fn nothing_at(at: *mut u8, len: u64) -> Result<()> {
    // SAFETY: the caller's contract.
    let done = unsafe {
        libc::mmap(
            at.cast(),
            len as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    if done == libc::MAP_FAILED {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Gives the host the `len` bytes of whole host pages at `at` back: they read as zeros, take no
/// memory and are out of their owner's footprint until [`reuse`]. They are zeroed first, as the
/// host does not say what a page it took back holds. A host that refuses to zero them itself has
/// zeros written.
///
/// # Safety
///
/// The `len` bytes at `at` are memory that may be written, and nothing reads what was in them.
pub(crate) unsafe fn give_back(at: *mut u8, len: u64) -> Result<()> {
    // SAFETY: the caller's contract; the call zeroes the pages and nothing else.
    if unsafe { libc::madvise(at.cast(), len as usize, libc::MADV_ZERO) } != 0 {
        let error = Error::last_os_error();
        match error.raw_os_error() {
            // A host from before the call, or one that refuses it for this memory.
            Some(libc::EINVAL | libc::ENOTSUP) => {
                // SAFETY: the caller's contract.
                unsafe { at.write_bytes(0, len as usize) }
            }
            _ => return Err(error),
        }
    }
    // SAFETY: the caller's contract; the pages are zeros, which the host may drop.
    if unsafe { libc::madvise(at.cast(), len as usize, libc::MADV_FREE_REUSABLE) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Has the `len` bytes of whole host pages at `at`, which [`give_back`] gave back, count in their
/// owner's footprint again, before anything is written to them. What is in them stays.
///
/// # Safety
///
/// The `len` bytes at `at` are mapped memory.
pub(crate) unsafe fn reuse(at: *mut u8, len: u64) -> Result<()> {
    // SAFETY: the caller's contract; the call changes how the pages are counted, nothing else.
    if unsafe { libc::madvise(at.cast(), len as usize, libc::MADV_FREE_REUSE) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}
