//! A guest's memory: the pool its kernel hands out pages from, and each process's address
//! space.
//!
//! The guest's kernel decides everything about memory, as it does on real hardware: which page
//! a process gets, when two processes share one, when a write makes a private copy. What it
//! calls physical memory is a [`Pool`], host memory that the kernel's process and every guest
//! process map. Where the kernel would write a page table entry, it sends a [`Change`]
//! instead, and the guest process's [`AddressSpace`] attaches that page of the pool to its
//! compartment at the address the kernel chose.
//!
//! - [`changes`]: the queue that carries the kernel's changes to a process.
//! - [`code`]: the kernel's image file, whose code and read-only data the pool shows as pages of
//!   the host's cache of the file.
//! - [`file`]: a host file as memory, for a process that maps the file.
//! - [`gather`]: pieces of the pool side by side in one more view, for a device of the host.
//! - [`host_facts`]: what the host computer says about its own memory, read by each host.
//! - `own`: the pages of a guest process that live in its own host process.
//! - [`peer`]: a process the kernel's process started, to hand it what both share.
//! - [`pool`]: the pool, and a process's view of it.
//! - `attach`: what a compartment must be able to do to take an address space's changes, on
//!   every host.
//! - [`space`]: an address space, the changes the kernel sends for it, and what a compartment
//!   must be able to do to take them.

mod access;
mod attach;
#[cfg(windows)]
pub mod changes;
#[cfg(any(windows, target_os = "linux"))]
pub mod code;
#[cfg(windows)]
pub mod file;
#[cfg(windows)]
pub mod gather;
pub mod host_facts;
#[cfg(windows)]
mod own;
#[cfg(windows)]
pub mod peer;
#[cfg(any(windows, target_os = "linux"))]
pub mod pool;
#[cfg(windows)]
pub mod space;
#[cfg(any(windows, target_os = "linux"))]
pub mod window;

pub use access::Access;
pub use attach::{Attach, Memory};
#[cfg(windows)]
pub use changes::Changes;
#[cfg(any(windows, target_os = "linux"))]
pub use code::{CodeFile, CodePages};
#[cfg(windows)]
pub use file::FileMemory;
#[cfg(windows)]
pub use gather::Gathered;
#[cfg(windows)]
pub use peer::Peer;
#[cfg(any(windows, target_os = "linux"))]
pub use pool::Pool;
#[cfg(windows)]
pub use space::{AddressSpace, Change};
#[cfg(any(windows, target_os = "linux"))]
pub use window::Window;

/// The size of a page of guest memory, in bytes.
pub const PAGE: u64 = 4096;

/// How much of a file one view shows, and one piece of a pool's room for files. The host places
/// a view only at a multiple of it.
pub const VIEW: u64 = 64 << 10;
