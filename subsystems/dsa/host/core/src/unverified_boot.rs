//! The record beside a user's data disk that its data was once booted unverified.
//!
//! KeyMint binds every key blob to the root of trust of the boot that made it. A verified boot
//! may let KeyMint open, and wrap again, the blobs an unverified boot made only for data that
//! was never booted unverified for any reason but an image made before images were signed. This
//! file is how the host remembers that it was: once it is there, KeyMint is never again told it
//! may upgrade keys made in an unverified boot for that data. It belongs to the data, so it goes
//! wherever the data goes.

use std::path::{Path, PathBuf};

/// The file beside a user's data disk that records that the data was booted unverified for a
/// reason other than an image made before signing.
pub fn unverified_boot_record(data_disk: &Path) -> PathBuf {
    let mut name = data_disk
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".unverified-boot");
    data_disk.with_file_name(name)
}
