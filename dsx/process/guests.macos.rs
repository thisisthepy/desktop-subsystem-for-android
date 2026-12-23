//! The guest's processes on macOS: each is a run of the program that holds a compartment
//! ([`crate::kernel::Guest`]), maps the whole pool, and keeps its own pages side by side in a
//! memory entry of its own. A host page there is 16 KiB and holds four of the guest's: a page of
//! the guest's own among the pool's would take a whole page of the host's, so the kernel's
//! process chooses where each goes among the process's own.

use super::{Guests, Host};
use crate::kernel::Guest;
use dsx_memory::Pool;
use std::path::PathBuf;
use std::sync::Arc;

/// The macOS host: guest processes that are each a run of `program`.
pub struct ThisHost {
    program: PathBuf,
}

impl Host for ThisHost {
    type Process = Guest;

    /// The process puts a page into its own places itself: the kernel's process reaches them
    /// only once the process met it.
    const OWN_UNPLACED: bool = false;
    const OWN_SLOTS: bool = true;

    fn start(
        &self,
        pool: &Arc<Pool>,
        queue_at: u64,
        queue_pages: u64,
        // A compartment's process has no pages of the host's among the guest's.
        _host_at: Option<u64>,
    ) -> std::io::Result<Guest> {
        Guest::start(&self.program, pool, queue_at, queue_pages)
    }

    fn file_at(pool: &Pool, at: u64) -> Option<(u32, u64)> {
        pool.file_at(at)
    }

    /// As on Windows. A host page holds four of the guest's, so only the whole host pages inside
    /// the range are shut ([`Pool::shut`]): shutting one would shut its neighbours too.
    fn shut(pool: &Pool, at: u64, len: u64, shut: bool) -> std::io::Result<()> {
        pool.shut(at, len, shut)
    }
}

impl Guests<ThisHost> {
    /// Guest processes that are each a run of `program`.
    pub fn new(program: PathBuf) -> Self {
        Self::with_host(ThisHost { program })
    }
}
