//! Resetting a user's Android data on Windows: the kernel's disk of their data is replaced by an
//! empty one.
//!
//! The disk is `data.img` in the user's disk folder, beside their old disk of a VM (their
//! profile's `DSA` folder, or the configuration's `data_dir`), as [`HostConfig::user_guest`]
//! finds it through the paths module. The empty disk is made the way a new user's is, and
//! Android makes its file system at the next start. With a disk there, the data of an old VM
//! disk is never carried in again. The image store, the system disks and the settings folder are
//! not touched. The disk and the folder beside it that holds what `/data`'s files hold are erased
//! first; the next start makes them anew.

use std::path::{Path, PathBuf};

use dsa_host_core::data_migration::VERSION_EXTENSION;
use dsa_host_core::data_reset::{TemplateDataDisk, UserDataReset};
use dsa_host_core::hosted_boot::DATA_FILE;

use crate::host_config::HostConfig;
use crate::hosted_disks::{prepare_data_disk, user_disk_folder};

/// The data reset of the service. A disk in the user's own folder is reset with that folder
/// held and each file checked first (see `crate::safe_fs`).
pub fn windows_data_reset(config: HostConfig) -> GuardedReset {
    GuardedReset {
        config: config.clone(),
        reset: template_reset(config),
    }
}

/// [`TemplateDataDisk`], run while the folders of a disk in the user's own folder are held.
pub struct GuardedReset {
    config: HostConfig,
    reset: TemplateDataDisk,
}

/// The user's disk of the kernel, in the folder beside their VM's disk `android_disk`.
fn kernel_disk(android_disk: &Path) -> PathBuf {
    user_disk_folder(android_disk).join(DATA_FILE)
}

impl UserDataReset for GuardedReset {
    fn replace_disk(&self, user: &str) -> Result<(), String> {
        let guest = self.config.user_guest(user).map_err(|e| e.to_string())?;
        let disk = kernel_disk(&guest.android_disk);
        let folder = user_disk_folder(&guest.android_disk);
        let _guard = match guest
            .android_disk
            .parent()
            .filter(|_| guest.disk_in_profile)
        {
            // A user who never started Android on the kernel has no folder for its disk yet: the
            // user's DSA folder is held while the reset makes it.
            Some(root) if !folder.is_dir() => crate::safe_fs::guard_below(root, root)?,
            Some(root) => {
                let aside = |path: &Path| {
                    let mut name = path.as_os_str().to_os_string();
                    name.push(".before-reset");
                    PathBuf::from(name)
                };
                let version = disk.with_extension(VERSION_EXTENSION);
                let files = [
                    disk.clone(),
                    version.clone(),
                    aside(&disk),
                    aside(&version),
                    folder.join(format!("{DATA_FILE}.new")),
                ];
                let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
                crate::safe_fs::guard_files(root, &files)?
            }
            None => Vec::new(),
        };
        if folder.is_dir() {
            dsa_host_core::hosted_boot::erase_user_disk(&folder)?;
        }
        self.reset.replace_disk(user)
    }
}

fn template_reset(config: HostConfig) -> TemplateDataDisk {
    let finder = config.clone();
    let size_gb = config.data_disk_size_gb;
    TemplateDataDisk::new(
        Box::new(move |sid: &str| {
            finder
                .user_guest(sid)
                .map(|guest| kernel_disk(&guest.android_disk))
                .map_err(|e| e.to_string())
        }),
        Box::new(move |disk: &Path| {
            let folder = disk
                .parent()
                .ok_or_else(|| format!("{} has no folder", disk.display()))?;
            // A user who never started Android on the kernel has no folder yet, and the
            // volume's size is read through it.
            std::fs::create_dir_all(folder)
                .map_err(|why| format!("creating {}: {why}", folder.display()))?;
            let volume = crate::sparse_file::volume_bytes(disk)?;
            prepare_data_disk(folder, size_gb, volume).map(|_| ())
        }),
    )
    .with_beside(VERSION_EXTENSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::hosted_boot::data_disk_bytes;
    use std::fs;

    const SID: &str = "S-1-5-21-1-2-3-1001";

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dsa-data-reset-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn config(data_dir: &Path) -> HostConfig {
        let json = serde_json::json!({
            "kernel": "C:\\Program Files\\DSA\\kernel\\vmlinux",
            "system_image": "C:\\Program Files\\DSA\\images\\16.0.2\\system.vhdx",
            "data_dir": data_dir,
            // Smaller than the volume, which a new disk is as large as.
            "data_disk_size_gb": 1,
        });
        HostConfig::parse(&json.to_string()).unwrap()
    }

    #[test]
    fn fr31_a_reset_empties_the_kernels_disk_and_keeps_the_vms_disk_out() {
        let dir = scratch("kernel");
        let config = config(&dir);
        let guest = config.user_guest(SID).unwrap();
        let folder = user_disk_folder(&guest.android_disk);
        fs::create_dir_all(&folder).unwrap();
        let disk = folder.join(DATA_FILE);
        fs::write(&disk, b"the user's apps and data").unwrap();
        fs::write(disk.with_extension(VERSION_EXTENSION), "16.0.2").unwrap();
        // The VM's disk, whose data a start would carry to a kernel that has no disk.
        fs::write(&guest.android_disk, b"a VM's disk").unwrap();

        windows_data_reset(config.clone())
            .replace_disk(SID)
            .unwrap();

        let volume = crate::sparse_file::volume_bytes(&disk).unwrap();
        assert_eq!(
            fs::metadata(&disk).unwrap().len(),
            data_disk_bytes(1, volume)
        );
        // The old bytes were at the start; the rest of the sparse disk is as large as the volume.
        let mut start = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(fs::File::open(&disk).unwrap(), 1 << 20),
            &mut start,
        )
        .unwrap();
        assert!(start.iter().all(|byte| *byte == 0));
        assert!(!disk.with_extension(VERSION_EXTENSION).exists());
        assert!(!folder.join(format!("{DATA_FILE}.before-reset")).exists());
        // The VM's disk is left as it is, and the next start finds the kernel's disk there, so
        // nothing of it is carried again.
        assert_eq!(fs::read(&guest.android_disk).unwrap(), b"a VM's disk");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fr31_a_reset_before_the_first_start_on_the_kernel_makes_its_empty_disk() {
        let dir = scratch("first");
        let config = config(&dir);
        let guest = config.user_guest(SID).unwrap();
        fs::create_dir_all(guest.android_disk.parent().unwrap()).unwrap();
        fs::write(&guest.android_disk, b"a VM's disk").unwrap();

        windows_data_reset(config.clone())
            .replace_disk(SID)
            .unwrap();

        let disk = kernel_disk(&guest.android_disk);
        let volume = crate::sparse_file::volume_bytes(&disk).unwrap();
        assert_eq!(
            fs::metadata(&disk).unwrap().len(),
            data_disk_bytes(1, volume)
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
