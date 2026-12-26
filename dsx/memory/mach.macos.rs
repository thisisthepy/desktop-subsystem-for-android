//! The Mach calls a guest's memory is made of on macOS: named memory entries, their mappings, and
//! what this process tells the host of pages it no longer needs.
//!
//! A named memory entry is a piece of memory with a port that names it. Whoever holds a send
//! right to the port maps the same pages, so the kernel's process and a guest process share
//! memory through it, and the right is all that is handed over. The process that makes an entry
//! "ledger tagged" owns its pages, until another takes them over ([`own`]): the host counts them in
//! that process's footprint, once, however many processes map them. Pages nobody touched take no
//! memory, and the memory of the others is the host's again as soon as the last mapping of the entry
//! and the last right to it are gone.
//!
//! What is mapped already is named by another kind of port ([`share`]), which another process maps
//! the same memory by, and is mapped a second time in this process without one ([`remap_at`]).

use std::io::{Error, ErrorKind, Result};

/// A Mach port's name in this process.
pub(crate) type Port = u32;

/// One send right of this process's, let go of when this goes.
pub(crate) struct Right(Port);

impl Right {
    /// The right to `port`, which is the result's from now on.
    pub(crate) fn of(port: Port) -> Self {
        Self(port)
    }

    pub(crate) fn port(&self) -> Port {
        self.0
    }

    /// The port, whose right is the caller's from now on.
    pub(crate) fn into_port(self) -> Port {
        std::mem::ManuallyDrop::new(self).0
    }
}

impl Drop for Right {
    fn drop(&mut self) {
        release(self.0);
    }
}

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
/// `MAP_MEM_VM_SHARE`: the entry is what is mapped in a range of a map, to be mapped again.
const VM_SHARE: i32 = 0x40_0000;
/// What [`access_at`] asks of a mapping (`VM_REGION_BASIC_INFO_64`), and the words of its answer.
const BASIC_INFO: i32 = 9;
const BASIC_INFO_WORDS: usize = 9;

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
    fn mach_vm_remap(
        target: Port,
        address: *mut u64,
        size: u64,
        mask: u64,
        flags: i32,
        source: Port,
        from: u64,
        copy: i32,
        current: *mut i32,
        most: *mut i32,
        inheritance: u32,
    ) -> i32;
    fn mach_vm_region(
        target: Port,
        address: *mut u64,
        size: *mut u64,
        flavor: i32,
        info: *mut i32,
        count: *mut u32,
        object: *mut Port,
    ) -> i32;
    fn mach_port_deallocate(task: Port, name: Port) -> i32;
    fn mach_memory_entry_ownership(entry: Port, owner: Port, tag: i32, flags: i32) -> i32;
}

/// `VM_LEDGER_TAG_DEFAULT`: the pages count in the footprint of the task that owns them.
const LEDGER_TAG_DEFAULT: i32 = 1;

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

/// Has this process own the pages of `entry`, which another process made with [`make_entry`]: the
/// host counts them in this one's footprint from now on, also those the other touches. Any process
/// that holds such an entry may take it for itself.
pub(crate) fn own(entry: Port) -> Result<()> {
    // SAFETY: plain values; a port that names no such entry makes the call fail.
    match unsafe { mach_memory_entry_ownership(entry, task(), LEDGER_TAG_DEFAULT, 0) } {
        KERN_SUCCESS => Ok(()),
        code => Err(failed("mach_memory_entry_ownership", code)),
    }
}

/// A port that names the `len` bytes mapped at `at` in this process, by which another maps the
/// same memory, to use it as `access` says at the most. They stay for whoever holds it, also once nothing is mapped
/// at `at` any more.
pub(crate) fn share(at: *mut u8, len: u64, access: i32) -> Result<Right> {
    let mut size = len;
    let mut entry: Port = 0;
    // SAFETY: plain values and pointers to locals; the call makes a port of this task's own.
    let code = unsafe {
        mach_make_memory_entry_64(
            task(),
            &mut size,
            at as u64,
            access | VM_SHARE,
            &mut entry,
            0,
        )
    };
    if code != KERN_SUCCESS {
        return Err(failed("mach_make_memory_entry_64", code));
    }
    let entry = Right::of(entry);
    if size < len {
        return Err(Error::other(
            "the host named less memory than is mapped there",
        ));
    }
    Ok(entry)
}

/// Maps what is mapped in the `len` bytes at `from` in this process a second time at `at`, in
/// place of what was there, to be used as `access` says. The range at `from` may be of any number
/// of mappings. What is written through one of the two is there through the other.
///
/// # Safety
///
/// The `len` bytes at `at` are the caller's to replace.
pub(crate) unsafe fn remap_at(at: *mut u8, from: *const u8, len: u64, access: i32) -> Result<()> {
    let mut address = at as u64;
    let (mut current, mut most) = (0, 0);
    // SAFETY: the caller's contract; what is at `from` stays as it is.
    let code = unsafe {
        mach_vm_remap(
            task(),
            &mut address,
            len,
            0,
            VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE,
            task(),
            from as u64,
            0,
            &mut current,
            &mut most,
            VM_INHERIT_NONE,
        )
    };
    if code != KERN_SUCCESS {
        return Err(failed("mach_vm_remap", code));
    }
    // The host gives the new mapping the access the old one has.
    if current != access {
        // SAFETY: the mapping made above.
        if unsafe { libc::mprotect(at.cast(), len as usize, access) } != 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

/// How the byte at `at` may be used in this process now. `None` where nothing is mapped. It takes
/// no lock and no memory of this process's: a fault's handler calls it.
pub(crate) fn access_at(at: *const u8) -> Option<i32> {
    let (mut address, mut size, mut object) = (at as u64, 0, 0);
    let mut info = [0i32; BASIC_INFO_WORDS];
    let mut count = BASIC_INFO_WORDS as u32;
    // SAFETY: pointers to locals with room for what the call writes.
    let code = unsafe {
        mach_vm_region(
            task(),
            &mut address,
            &mut size,
            BASIC_INFO,
            info.as_mut_ptr(),
            &mut count,
            &mut object,
        )
    };
    // The host answers with the next mapping where there is none at the address.
    (code == KERN_SUCCESS && address <= at as u64).then_some(info[0])
}

/// Maps the first `len` bytes of `entry` at `at`, in place of what this process had there, shared
/// with every other mapping of the entry. They may be used as `access` says, and given at most
/// `most` later.
///
/// # Safety
///
/// The `len` bytes at `at` are the caller's to replace.
pub(crate) unsafe fn map_at(
    at: *mut u8,
    entry: Port,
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
            0,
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

/// Maps the `len` bytes of `file`, a descriptor of this process's, from byte `from` at `at`, in
/// place of what this process had there, shared with every other mapping of the file, to be used
/// as `access` says.
///
/// # Safety
///
/// The `len` bytes at `at` are the caller's to replace.
pub(crate) unsafe fn file_at(
    at: *mut u8,
    file: u32,
    from: u64,
    len: u64,
    access: i32,
) -> Result<()> {
    // SAFETY: the caller's contract; a value that is no descriptor of a file makes the call fail.
    // The access bits are the same as the ones above.
    let mapped = unsafe {
        libc::mmap(
            at.cast(),
            len as usize,
            access,
            libc::MAP_SHARED | libc::MAP_FIXED,
            file as libc::c_int,
            from as libc::off_t,
        )
    };
    if mapped == libc::MAP_FAILED {
        return Err(Error::last_os_error());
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

/// Has the host drop what is in the `len` bytes of whole host pages at `at`: they read as zeros,
/// and the host takes their memory as soon as something else needs it, without writing it
/// anywhere first. Until it does, the pages are in its memory and count in their owner's
/// footprint. They are zeroed first, as the host does not say what a page it took back holds. A
/// host that refuses to zero them itself has zeros written.
///
/// `MADV_FREE_REUSABLE`, which would take them out of the footprint at once, does nothing and
/// reports success for memory whose pages are counted for the task that owns them
/// ([`LEDGER_TAGGED`]). Memory that is an entry or a mapping of its own goes back at once when its
/// last mapping does ([`nothing_at`], [`own_page`]).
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
    if unsafe { libc::madvise(at.cast(), len as usize, libc::MADV_FREE) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Has the host page at `at`, the page number `page` of a range of such pages, be memory of this
/// process's own that nothing has touched, in place of what was there. The host does both as one:
/// who reads the page meanwhile reads what was there or zeros.
///
/// The host frees the pages of anonymous memory only with the last mapping of the object they are
/// in, and the pages it maps at once or next to each other are one object. So each page is mapped by
/// itself, and tagged unlike its neighbours, which keeps the host from joining them: mapping it
/// again frees the memory in it there and then.
///
/// # Safety
///
/// The host page at `at` is the caller's to replace.
pub(crate) unsafe fn own_page(at: *mut u8, page: u64) -> Result<()> {
    /// The first of the tags the host leaves to programs (`VM_MEMORY_APPLICATION_SPECIFIC_1`).
    const TAG: libc::c_int = 240;
    let tag = (TAG + (page % 2) as libc::c_int) << 24;
    // SAFETY: the caller's contract. For memory of no file the descriptor is the mapping's tag.
    let made = unsafe {
        libc::mmap(
            at.cast(),
            host_page() as usize,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
            tag,
            0,
        )
    };
    if made == libc::MAP_FAILED {
        return Err(Error::last_os_error());
    }
    Ok(())
}
