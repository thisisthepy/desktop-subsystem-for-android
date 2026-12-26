//! What the kernel's code in a guest process's compartment needs of macOS.

use crate::guest::host::{Failure, Process};
use dsx_memory::Pool;
use dsx_syscall::Compartment;
use std::ffi::{c_int, c_void};

/// The word is in memory more than one process maps.
const SHARED: u32 = 1;

extern "C" {
    fn os_sync_wake_by_address_any(addr: *mut c_void, size: usize, flags: u32) -> c_int;
}

/// Attaches the piece from byte `from` of the kernel's memory. The framework attaches memory that is there
/// alone, so each piece is by itself.
///
/// # Safety
///
/// The process has the piece, and nobody takes it away meanwhile.
pub(super) unsafe fn attach(
    compartment: &Compartment,
    pool: &Pool,
    from: u64,
) -> Result<(), dsx_syscall::Error> {
    // SAFETY: the caller's contract.
    unsafe { compartment.attach_kernel(from, pool.address(from), pool.piece_len(from) as usize) }
}

/// Wakes the kernel's processor that sleeps while its word of interrupts is 0, which is at `ring` in the
/// kernel's process. The kernel's code here just wrote there, so this process has the piece.
pub(super) fn ring(process: &Process, ring: usize) -> Result<(), Failure> {
    let at = (ring as u64)
        .checked_sub(process.kernel[0])
        .filter(|&at| process.pool.has_given(at))
        .ok_or("the kernel's processor sleeps in no memory of this process")?;
    // SAFETY: a word of the kernel's memory, which stays: the kernel never frees it. Nobody asleep on it is
    // no error here.
    unsafe { os_sync_wake_by_address_any(process.pool.address(at).cast(), 8, SHARED) };
    Ok(())
}

/// Not 0, which would say that the thread did not enter. Nothing on this host ends one thread of a process
/// alone, so nobody asks which one it is.
pub(super) fn this_thread() -> u64 {
    1
}
