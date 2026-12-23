//! The initrd of one boot: the image's initrd, Android's ramdisk properties when there are any,
//! and the boot's secret with more lines appended as the kernel's bootconfig ([`crate::bootconfig`]).
//! It is written for the boot alone and removed when the boot no longer needs it.

use std::path::{Path, PathBuf};

use dsa_protocol::auth::{bootconfig_entry, BootSecret};

use crate::bootconfig;
use crate::device_identity::{append_overlay, ramdisk_overlay};

/// A file that is removed when this is dropped.
pub struct TransientFile(pub PathBuf);

impl Drop for TransientFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Writes `initrd`, then `properties` as Android's ramdisk property file when there are any,
/// with `secret` and `more` appended as bootconfig, to `path`, readable only by the account
/// the host runs as until the VM is let in.
pub fn write_boot_initrd(
    initrd: &Path,
    properties: Option<&str>,
    secret: &BootSecret,
    more: &str,
    path: &Path,
) -> Result<TransientFile, String> {
    let mut image = crate::start_failure::read_image_initrd(initrd)?;
    if let Some(properties) = properties {
        image = append_overlay(&image, &ramdisk_overlay(properties));
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("could not create {}: {e}", folder.display()))?;
    }
    let file = TransientFile(path.to_path_buf());
    let text = format!("{}{more}", bootconfig_entry(secret));
    std::fs::write(path, bootconfig::append(&image, &text))
        .map_err(|e| format!("could not write the boot's initrd {}: {e}", path.display()))?;
    Ok(file)
}
