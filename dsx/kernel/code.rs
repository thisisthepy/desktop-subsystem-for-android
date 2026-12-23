// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! Instructions the kernel wrote, brought to the processors that fetch them. An ARM64 processor
//! fetches instructions apart from what its writes leave in its data cache, so code written as
//! data runs only after the bytes are cleaned to where instructions come from and the old
//! instructions there are forgotten, at every processor. Each host has a program do it its own
//! way.

#[cfg_attr(windows, path = "code.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "code.linuxArm64.rs")]
#[cfg_attr(target_os = "macos", path = "code.macosArm64.rs")]
mod host;

/// The `length` bytes at `at`, of the host process's memory, hold instructions from now on.
pub(crate) fn written(at: usize, length: usize) {
    if length != 0 {
        host::written(at, length);
    }
}
