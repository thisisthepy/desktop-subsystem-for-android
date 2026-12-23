//! What only the VM structure needs, on every host: the code that runs a user's Android in its
//! own lightweight VM, which the structure where the guest's kernel is a program of the host
//! has no use for. The host core (`dsa-host-core`) knows nothing of it; each platform's VM
//! code calls it, and hands the session what it needs through the core's traits.
//!
//! - [`boot`]: what a host decides before it starts a user's Android: which image, whether
//!   the user's disk holds that image's Android, and how much memory the VM gets.
//! - [`boot_files`]: how long the files of one boot (a copy of the kernel, the initrd with the
//!   boot's secret) stay on the host's disk.
//! - [`idle_vm_trim`]: emptying the working set of a VM that has no app window open each time
//!   its guest settles (into Doze, after giving memory back, when a wake in Doze ends, when
//!   frozen), so what the idle guest does not touch leaves the host's RAM.
//! - [`vm_memory`]: what the VM boots with, what it may grow to, and how it grows and shrinks
//!   while it runs (the session's `GuestMemoryGrowth`).
//! - [`disk`]: each user's Android disk and the pstore disk, kept up to date with the image,
//!   and the disk file kept to what Android uses.
//! - [`vhdx_to_raw`] and [`raw_disk`]: the raw copies of the image's disks that crosvm and
//!   Apple's Virtualization framework attach, and the user's disk as a raw file on those hosts.
//!
//! The disks inside the image's VHDX files (`vhdx`), the system disk the guest maps in place
//! (`direct_mapped`, `direct_mapped_disk`), the kernel bootconfig that carries each boot's secret
//! to the guest (`bootconfig`) and the check of the image's signed disks before a boot
//! (`verified_boot`) are the host core's, since a kernel that is a program of the host boots
//! from them too. They keep their old paths here.

pub use dsa_host_core::{bootconfig, direct_mapped, direct_mapped_disk, verified_boot, vhdx};

pub mod boot;
pub mod boot_files;
pub mod disk;
pub mod idle_vm_trim;
pub mod raw_disk;
pub mod vhdx_to_raw;
pub mod vm_memory;
