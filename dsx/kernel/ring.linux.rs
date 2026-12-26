//! What a processor of the kernel's sleeps on, on Linux: a condition variable, which only the kernel's
//! process rings.

use std::io;
use std::sync::atomic::AtomicU64;
use std::sync::{Condvar, Mutex, MutexGuard};

/// What one of the kernel's processors sleeps on while it has nothing to do.
pub(crate) struct Ring(Condvar);

impl Ring {
    pub(crate) fn new(_word: &AtomicU64) -> io::Result<Ring> {
        Ok(Ring(Condvar::new()))
    }

    /// Wakes who sleeps on it. The caller has the lock that whoever sleeps waits with.
    pub(crate) fn ring(&self) {
        self.0.notify_one();
    }

    /// No other process rings it: no kernel's code runs in a compartment on this host.
    pub(crate) fn number(&self) -> Option<usize> {
        None
    }

    /// Lets go of `held`, sleeps until [`Ring::ring`], and takes the lock again. It may also return
    /// earlier.
    pub(crate) fn wait<'a, T>(
        &self,
        held: MutexGuard<'a, T>,
        _lock: &'a Mutex<T>,
    ) -> MutexGuard<'a, T> {
        self.0.wait(held).unwrap_or_else(|held| held.into_inner())
    }
}
