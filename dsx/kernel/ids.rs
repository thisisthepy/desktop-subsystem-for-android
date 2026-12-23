// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! The ID registers of the host's ARM64 processor, which an ARM64 kernel gives its programs as
//! the processor they run on.
//!
//! They are the 64 registers with op0 3, op1 0 and CRn 0 (MIDR_EL1, MPIDR_EL1, REVIDR_EL1,
//! ID_AA64PFR0_EL1 and the rest), each at CRm * 8 + op2. A program of the host learns them as
//! its system lets it: Windows keeps them in its registry, and Linux answers a program's read of
//! them itself. One it cannot learn is 0, as a register the processor does not have reads.

#[cfg_attr(windows, path = "ids.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "ids.linuxArm64.rs")]
#[cfg_attr(target_os = "macos", path = "ids.macosArm64.rs")]
mod host;

/// How many ID registers there are.
pub(crate) const IDS: usize = 64;

/// The host processor's ID registers, as a program of the host sees them.
pub(crate) fn read() -> [u64; IDS] {
    host::read()
}
