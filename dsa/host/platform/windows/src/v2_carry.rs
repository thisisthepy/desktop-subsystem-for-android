//! The update to 2.0's carry of a user's Android data, on Windows: what the update's button
//! calls once the user chose the update (`dsa_host_core::v2_carry`).
//!
//! Nothing calls it at a start. The core does the carry; this file supplies what only Windows
//! has: opening the VM's user disk so that nothing may write it while it is read, the volume's
//! size and free space, a sparse file, and the data disk's key from the user's KeyMint root key.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use dsa_host_core::host_keys::{HostKeyStore, Secret};
use dsa_host_core::v2_carry::{
    bytes_short, carry_for_v2, data_disk_key, disk_bytes_for_volume, kernel_disk_folder,
    space_needed_for, Carry, VmData, DATA_JOURNAL_BYTES,
};

/// `ERROR_SHARING_VIOLATION`: another handle of the file has access this open does not share.
const SHARING_VIOLATION: i32 = 32;
/// `FILE_SHARE_READ` alone: others may read the file while it is open, and nobody may write it.
const SHARE_READ_ONLY: u32 = 1;

/// Opens the VM's user disk `path` to read, refusing it while anything else may write it (a VM
/// still attached to it, or a tool changing it): a copy made while it changes would not be the
/// user's data.
pub fn open_vm_disk(path: &Path) -> Result<fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_ONLY)
        .open(path)
        .map_err(|why| match why.raw_os_error() {
            Some(SHARING_VIOLATION) => format!(
                "{} is in use by another program (Android still running, or a tool writing it), \
                 so Android's data on it cannot be carried to 2.0; stop Android or close that \
                 program and try the update again",
                path.display()
            ),
            _ => format!("opening {}: {why}", path.display()),
        })
}

/// The key of the disk 2.0 keeps the Android data of the user `sid` on. It comes from the
/// KeyMint root key the user's credential store keeps, which the computer's hardware seals, as
/// 2.0 makes it at each start; nothing keeps it after the carry.
pub fn user_data_disk_key(sid: &str) -> Result<Secret, String> {
    let root = crate::paths::user_root_of(sid)
        .map_err(|why| format!("the user's DSA folder cannot be found ({why})"))?;
    let keys: Arc<dyn HostKeyStore> =
        Arc::new(crate::credential_store::for_user(sid, &root.keys()));
    let root = dsa_host_core::keymint_root::root_key(&keys)?;
    Ok(data_disk_key(&root))
}

/// How many bytes more the volume of the VM's user disk `vm_disk` needs before the carry can
/// start: zero when it fits, or when the disk holds nothing to carry. The VM's disk stays
/// while the carry runs, so the carry needs as much free room as the user's data takes.
pub fn bytes_short_for_carry(vm_disk: &Path) -> Result<u64, String> {
    let Some(needed) = space_needed_for(vm_disk, open_vm_disk)? else {
        return Ok(0);
    };
    let volume = crate::disk_return::volume(vm_disk)?;
    Ok(bytes_short(needed, volume.free_bytes))
}

/// Carries the Android data of the VM's user disk `vm_disk`, the user `sid`'s, into the shape
/// 2.0 boots from, in the folder beside it (`kernel_disk_folder`). `image_major` is the Android
/// of the 2.0 image the data goes to, when the update knows it. The disk is as large as its
/// volume; the VM's disk is read, never written, and stays. The files are made with the user's
/// own rights: they are in a folder the user can change, and 2.0 opens them as the user.
pub fn carry_vm_data_for_v2(
    vm_disk: &Path,
    sid: &str,
    image_major: Option<u32>,
) -> Result<Carry, String> {
    let folder = kernel_disk_folder(vm_disk);
    let volume_bytes = crate::disk_return::volume(vm_disk)?.total_bytes;
    // The service opens the key; what it makes the disk with is handed over.
    let key = user_data_disk_key(sid)?;
    crate::safe_fs::as_user(sid, || {
        carry_for_v2(
            &VmData {
                vm_disk,
                folder: &folder,
                disk_bytes: disk_bytes_for_volume(volume_bytes),
                image_major,
                journal_bytes: DATA_JOURNAL_BYTES,
            },
            open_vm_disk,
            || Ok(key),
            crate::disk_return::make_sparse,
        )
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-v2-carry-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fr56_a_vm_disk_something_writes_is_not_carried() {
        let dir = scratch("in-use");
        let vm = dir.join("data.vhdx");
        fs::write(&vm, b"a disk a VM holds").unwrap();
        // Something holds the disk open for writing, as an attached VM does.
        let _writer = fs::OpenOptions::new().write(true).open(&vm).unwrap();
        let why = open_vm_disk(&vm).unwrap_err();
        assert!(why.contains("in use"), "{why}");
        let why = bytes_short_for_carry(&vm).unwrap_err();
        assert!(why.contains("in use"), "{why}");
        drop(_writer);
        // Reading alongside is allowed, and the open shares only reading.
        assert!(open_vm_disk(&vm).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fr56_a_vm_disk_never_written_needs_no_room() {
        let dir = scratch("blank");
        let vm = dir.join("data.vhdx");
        fs::write(
            &vm,
            dsa_host_core::vhdx::test_image::vhdx_like_qemu_img(&vec![0u8; 4 << 20], 1 << 20),
        )
        .unwrap();
        assert_eq!(bytes_short_for_carry(&vm).unwrap(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }
}
