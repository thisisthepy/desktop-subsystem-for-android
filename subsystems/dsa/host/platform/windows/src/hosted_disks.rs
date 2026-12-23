//! The disks Android reads when its kernel is a program of this host, on Windows
//! (`dsa_host_core::hosted_boot` says what they hold and how the kernel is told of them).
//!
//! - The system disk is the uncompressed copy of the image's, which the service makes from the
//!   image's `system.vhdx` at the lowest priority Windows has, after the image was installed or
//!   downloaded, and checks against the hash the image's signed `image.json` gives. It is a raw
//!   disk (`<version>.img`) in the machine's `kernel-disks` folder, where only SYSTEM writes and
//!   users read ([`KERNEL_DISKS_SDDL`]): the kernel runs as the user, and reads it through
//!   Windows' file cache, which is then the only copy of Android's system files.
//! - The user's disk is a sparse file in the user's own folder, beside their other Android
//!   files: only what Android writes takes room on the host's disk
//!   ([`dsa_host_core::kernel_boot`]).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dsa_host_core::direct_mapped_disk::{worker::CurrentImage, DirectMappedImages, Store};

/// The `kernel-disks` folder: SYSTEM writes; administrators read and may delete (an uninstall
/// removes it); users read, since each user's kernel opens its system disk as that user, read
/// only. Inherited by what the folder holds.
pub const KERNEL_DISKS_SDDL: &str =
    "D:P(A;OICI;FA;;;SY)(A;OICI;0x1300e9;;;BA)(A;OICI;0x1200a9;;;BU)";

/// The folder in the user's Android folder that holds the user's disk.
pub const USER_DISK_FOLDER: &str = "kernel-disk";

/// Starts the service's maker of the system disk copies over `folder`, made and closed to all
/// but SYSTEM's writing first ([`KERNEL_DISKS_SDDL`]), for the image `current` names.
pub fn start(
    folder: &Path,
    current: CurrentImage,
    log: dsa_host_core::direct_mapped_disk::worker::Log,
) -> Arc<DirectMappedImages> {
    if let Err(why) = fs::create_dir_all(folder) {
        log(&format!(
            "kernel disks: creating {}: {why}",
            folder.display()
        ));
    }
    if let Err(why) = crate::folder_access::protect_folder_as(folder, KERNEL_DISKS_SDDL) {
        log(&format!("kernel disks: {why}"));
    }
    DirectMappedImages::start(
        Store::raw(folder),
        current,
        Box::new(crate::background_thread::lower_this_thread),
        log,
    )
}

/// The folder of the user's disk, whose Android disk of a VM is `vm_disk`: beside it.
pub fn user_disk_folder(vm_disk: &Path) -> PathBuf {
    vm_disk.parent().map_or_else(
        || PathBuf::from(USER_DISK_FOLDER),
        |dir| dir.join(USER_DISK_FOLDER),
    )
}

/// The user's disk in `folder` as each start prepares it ([`dsa_host_core::kernel_boot`]), made
/// sparse as Windows makes a file so.
pub fn prepare_data_disk(folder: &Path, size_gb: u32, volume_bytes: u64) -> Result<u64, String> {
    dsa_host_core::kernel_boot::prepare_data_disk(
        folder,
        size_gb,
        volume_bytes,
        crate::sparse_file::make_sparse,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::hosted_boot::DATA_FILE;

    #[test]
    fn fr51_the_users_disk_is_made_once_with_its_size_and_kept() {
        let folder = std::env::temp_dir().join(format!("dsa-kernel-disk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let bytes = prepare_data_disk(&folder, 2, 0).unwrap();
        assert_eq!(bytes, 2 << 30);
        assert_eq!(fs::metadata(folder.join(DATA_FILE)).unwrap().len(), 2 << 30);
        assert!(!folder.join(format!("{DATA_FILE}.new")).exists());
        // The kernel's /data finds the folder its files' bytes go to.
        assert!(folder
            .join(dsa_host_core::hosted_boot::CONTENTS_FOLDER)
            .is_dir());
        // A disk that is there keeps its size, whatever the setting says now.
        assert_eq!(prepare_data_disk(&folder, 8, 0).unwrap(), 2 << 30);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn nfr9_the_users_disk_is_made_and_grown_as_large_as_its_volume() {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
        let folder = scratch("volume");
        // A disk as large as the volume, which takes no room for it.
        assert_eq!(prepare_data_disk(&folder, 0, 100 << 30).unwrap(), 100 << 30);
        let made = fs::metadata(folder.join(DATA_FILE)).unwrap();
        assert_eq!(made.len(), 100 << 30);
        assert_ne!(made.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE, 0);
        // The volume grew: so does the disk, at the next start, and still sparse.
        assert_eq!(prepare_data_disk(&folder, 0, 150 << 30).unwrap(), 150 << 30);
        let grown = fs::metadata(folder.join(DATA_FILE)).unwrap();
        assert_eq!(grown.len(), 150 << 30);
        assert_ne!(grown.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE, 0);
        // A smaller volume never shrinks it.
        assert_eq!(prepare_data_disk(&folder, 0, 120 << 30).unwrap(), 150 << 30);
        fs::remove_dir_all(&folder).unwrap();
    }

    /// A folder of its own for one test, empty.
    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dsa-kernel-disk-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fr51_the_users_disk_is_beside_their_android_disk() {
        assert_eq!(
            user_disk_folder(Path::new(r"C:\Users\a\AppData\Local\DSA\data.vhdx")),
            PathBuf::from(r"C:\Users\a\AppData\Local\DSA\kernel-disk")
        );
    }
}
