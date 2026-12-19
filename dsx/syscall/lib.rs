//! A guest process's isolation compartment, and the delivery of its system calls to the
//! guest's kernel.
//!
//! Each guest process is one host process, and its code runs unmodified inside a compartment
//! the host's hypervisor keeps: the Windows Hypervisor Platform on Windows,
//! Hypervisor.framework on macOS. The compartment sees only the memory attached to it. When
//! the code makes a system call, the processor leaves the compartment and the call goes to the
//! guest's kernel, which runs as a host process of its own.
//!
//! - [`channel`]: the way a call takes from the guest process to the kernel's process and
//!   back.
//! - [`compartment`]: a compartment, the memory attached to it, and the threads that run in
//!   it.
//! - [`stop`]: the way the kernel's process asks a guest process to stop some of its threads.
//! - [`x86_64`]: what an x86-64 processor needs before it runs 64-bit user code with no
//!   kernel beside it, the same under every hypervisor.

// A compartment exists on the hosts whose hypervisor this package drives so far, and for x86-64
// processors: one of ARM64 starts, traps and describes itself otherwise. A Linux host
// needs none: there the guest's kernel checks each call and passes it to the host's kernel.
// What a compartment is and how its threads take turns is the same under every hypervisor
// (`partition`, `processors`); each host's file holds only its hypervisor's calls.
// The channel and the line of stops are memory two processes share, the same on every processor,
// so they are built and tested on ARM64 too, which orders what others see of it less strictly.
#[cfg(all(windows, target_arch = "x86_64"))]
mod blocks;
#[cfg(windows)]
pub mod channel;
#[cfg(all(windows, target_arch = "x86_64"))]
pub mod compartment;
pub mod extended;
#[cfg(all(windows, target_arch = "x86_64"))]
mod partition;
#[cfg(all(windows, target_arch = "x86_64"))]
mod processors;
#[cfg(windows)]
pub mod stop;
#[cfg(all(windows, target_arch = "x86_64"))]
mod tables;
pub mod x86_64;

#[cfg(windows)]
pub use channel::{Call, Channel, Frame, Reply, Request};
#[cfg(all(windows, target_arch = "x86_64"))]
pub use compartment::{Access, Compartment, Error, Exit, Pages, SyscallTrap, Thread};
#[cfg(windows)]
pub use stop::Stops;
