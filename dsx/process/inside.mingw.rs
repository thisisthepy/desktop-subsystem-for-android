//! What the kernel's code in a guest process's compartment needs of Windows.

use crate::guest::host::{Failure, Process};
use dsx_memory::Pool;
use dsx_syscall::Compartment;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{GetCurrentThreadId, SetEvent};

/// The process's part of the kernel's memory, at `at` where that is not 0.
///
/// # Safety
///
/// `at` is [`crate::Start::pool_at`], which nothing else uses.
pub(crate) unsafe fn pool(
    at: u64,
    len: u64,
    kernel: &[u64; crate::start::KERNEL],
) -> std::io::Result<Pool> {
    let reach = kernel[1].max(len);
    match at {
        0 => Pool::open_with_window(len, reach),
        // SAFETY: the kernel's process reserved that much there for this pool.
        at => unsafe { Pool::open_at(at, len, reach) },
    }
}

/// Attaches the piece from byte `from` of the kernel's memory, with what is near it: this host takes
/// addresses that have no memory yet.
///
/// # Safety
///
/// The process has the piece, and nobody takes it away meanwhile.
pub(super) unsafe fn attach(
    compartment: &Compartment,
    pool: &Pool,
    from: u64,
) -> Result<(), dsx_syscall::Error> {
    // SAFETY: the pool has all addresses of the kernel's memory for as long as the process lives, and a
    // piece that goes leaves its own reserved.
    unsafe { compartment.attach_kernel_around(from, pool.address(0)) }
}

/// Wakes the kernel's processor that sleeps on `ring`, whose interrupt is in the kernel's memory.
pub(super) fn ring(_process: &Process, ring: usize) -> Result<(), Failure> {
    // SAFETY: the handle of an event, which the kernel's process gave this one and nothing here closes.
    if unsafe { SetEvent(ring as HANDLE) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

/// The host's number of the calling thread, by which the kernel's process hears of its end.
pub(super) fn this_thread() -> u64 {
    // SAFETY: the function only reads what this thread's number is.
    unsafe { GetCurrentThreadId() }.into()
}
