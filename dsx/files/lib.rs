//! Files: where the host keeps its own, safe access to a folder a user can change, and the
//! user's folders shared with the guest.
//!
//! - [`paths`]: where the host keeps its files, a port each host fills in.
//! - [`file_write`]: writing a file so that a reader never sees half of it.
//! - [`file_share`]: the user's host folders in the guest's shared storage, served over 9P,
//!   and each host's way of finding those folders and acting as their user.
//! - [`guest_view`]: the guest's whole file tree, shown to the host's programs by path, served
//!   by a program of the guest with its user's rights.
//! - [`folder`] (Windows, Linux and macOS): the same folders as a file system of the guest's kernel,
//!   which runs as a host process and calls the host for each file.
//! - `safe_fs` (Windows): file operations a service running as SYSTEM makes in a folder its
//!   user can change, and [`safe_paths`], the path comparisons they check with and the names no
//!   file can take on some hosts.

pub mod file_share;
pub mod file_write;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod folder;
pub mod guest_view;
pub mod paths;
#[cfg(windows)]
#[path = "safe_fs.mingw.rs"]
pub mod safe_fs;
pub mod safe_paths;
#[cfg(windows)]
#[path = "winfsp.mingw.rs"]
pub mod winfsp;
