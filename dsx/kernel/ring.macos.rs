//! What a processor of the kernel's sleeps on, on macOS: its own word of waiting interrupts, for as long as
//! that is 0. The word is in the kernel's memory, which a guest process has the same pages of, so the
//! kernel's code in its compartment sets the word and the process wakes the processor by it, with nothing
//! else handed over. The host looks at the word as the processor goes to sleep: no wake is lost.

use std::ffi::{c_int, c_void};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// The word is in memory more than one process maps.
const SHARED: u32 = 1;
const LEN: usize = size_of::<AtomicU64>();

extern "C" {
    fn os_sync_wait_on_address(addr: *mut c_void, value: u64, size: usize, flags: u32) -> c_int;
    fn os_sync_wake_by_address_any(addr: *mut c_void, size: usize, flags: u32) -> c_int;
}

pub(crate) struct Ring(*const AtomicU64);

// SAFETY: the word is an atomic, which whoever has the ring keeps as long as it.
unsafe impl Send for Ring {}
// SAFETY: as above.
unsafe impl Sync for Ring {}

impl Ring {
    /// `word` is the processor's word of waiting interrupts, and outlives the ring.
    pub(crate) fn new(word: &AtomicU64) -> io::Result<Ring> {
        Ok(Ring(word))
    }

    /// Wakes who sleeps on it, once the word is not 0.
    pub(crate) fn ring(&self) {
        // SAFETY: the word is there. Nobody asleep on it is no error here.
        unsafe { os_sync_wake_by_address_any(self.0.cast_mut().cast(), LEN, SHARED) };
    }

    /// Where the word is in this process.
    pub(crate) fn number(&self) -> Option<usize> {
        Some(self.0 as usize)
    }

    /// Lets go of `held`, sleeps while the word is 0, and takes `lock` again. It may also return earlier.
    pub(crate) fn wait<'a, T>(
        &self,
        held: MutexGuard<'a, T>,
        lock: &'a Mutex<T>,
    ) -> MutexGuard<'a, T> {
        drop(held);
        // SAFETY: the word is there. The host reads it, and returns at once when it is not 0.
        let slept = unsafe { os_sync_wait_on_address(self.0.cast_mut().cast(), 0, LEN, SHARED) };
        debug_assert!(
            slept >= 0
                || matches!(
                    io::Error::last_os_error().raw_os_error(),
                    Some(libc::EINTR | libc::EFAULT)
                )
                || self.is_set(),
            "the word is the processor's own"
        );
        lock.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn is_set(&self) -> bool {
        // SAFETY: the word is there.
        unsafe { (*self.0).load(Ordering::Acquire) != 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::Ring;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    #[test]
    fn x_fr33_a_processor_is_woken_by_its_word_and_misses_no_wake() {
        let (word, lock) = (AtomicU64::new(0), Mutex::new(0));
        let ring = Ring::new(&word).unwrap();
        assert_eq!(ring.number(), Some(&raw const word as usize));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for turn in 1..=2000 {
                    let mut held = lock.lock().unwrap();
                    while word.load(Ordering::SeqCst) == 0 {
                        held = ring.wait(held, &lock);
                    }
                    *held = turn;
                    word.store(0, Ordering::SeqCst);
                }
            });
            for turn in 1..=2000 {
                word.store(1, Ordering::SeqCst);
                ring.ring();
                while *lock.lock().unwrap() != turn {
                    std::thread::yield_now();
                }
            }
        });
    }
}
