//! What a compartment does for an address space, and the memory it attaches pages from. Every
//! host's compartment takes them, whether or not the rest of the address space is built there.

use crate::Access;

/// Memory of this process that pages are attached from: `len` bytes at `base`, which stay there
/// until the compartment is told to release them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub base: *mut u8,
    pub len: u64,
    /// Whether the process may write to it at all.
    pub write: bool,
}

/// What a compartment does for an address space.
pub trait Attach {
    /// What a call fails with. A view of a file that the host refuses becomes one too.
    type Error: From<std::io::Error>;

    /// Attaches the `len` bytes at `at` of `memory` at `guest`, for the code to use as `access`
    /// says. They take the place of what was attached there in one step.
    ///
    /// # Safety
    ///
    /// `memory` is page aligned and stays valid until it is released. The bytes attached are
    /// there until they are detached.
    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Self::Error>;

    /// Detaches what is attached in the `len` bytes at `guest`.
    fn detach(&self, guest: u64, len: u64) -> Result<(), Self::Error>;

    /// Returns once no thread of the process reaches what was detached or replaced before. Until
    /// then one that runs its code may.
    fn settle(&self) -> Result<(), Self::Error>;

    /// `memory`, which nothing is attached from any more, is about to go.
    fn release(&self, memory: Memory) -> Result<(), Self::Error>;
}
