//! The two programs a subsystem ships to run its guest: the kernel's process and the host
//! process of each guest process. Each subsystem names them as its own, so its programs carry
//! its name and its version information, and each of its binaries is a `fn main` that calls
//! [`kernel`] or [`guest`].
//!
//! The program of a guest process is linked as `link_guest_program.rs` says: a subsystem's
//! build script includes that file (`include!`) and calls it with its binary's name.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// What a subsystem calls its kernel's program and the program of a guest process.
pub struct Kernel<'a> {
    /// The kernel's program, as its usage line and the devices' handshakes name it.
    pub name: &'a str,
    /// Its version, which the devices' handshakes give.
    pub version: &'a str,
    /// The file name of the program of a guest process, without the host's suffix for
    /// programs: the one beside the kernel's program, which the kernel starts when no
    /// `--guest-program` names another.
    pub guest_program: &'a str,
}

impl Kernel<'_> {
    /// The program of a guest process beside the kernel's program `own`.
    pub fn guest_program(&self, own: &Path) -> PathBuf {
        own.with_file_name(format!(
            "{}{}",
            self.guest_program,
            std::env::consts::EXE_SUFFIX
        ))
    }
}

/// The kernel's process, as `program` names it: what its `main` returns.
pub fn kernel(program: &Kernel<'_>) -> ExitCode {
    #[cfg(any(
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    return crate::kernel_main::run(program);
    #[cfg(not(any(
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    {
        let _ = program;
        eprintln!("this host has no compartments to run a guest's processes in yet");
        ExitCode::from(2)
    }
}

/// The host process of one guest process: the status it ends with.
///
/// On Linux the program is built static and position-independent, as it moves itself where the
/// guest's kernel sets aside the host's pages of the process:
/// `cargo rustc --bin <its name> -- -C target-feature=+crt-static`.
pub fn guest() -> i32 {
    #[cfg(any(
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    return crate::guest::main(std::io::stdin().lock());
    #[cfg(not(any(
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    {
        eprintln!("this host runs a guest process without a host process of its own");
        1
    }
}

#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub use crate::kernel_main::{usage, Command};
