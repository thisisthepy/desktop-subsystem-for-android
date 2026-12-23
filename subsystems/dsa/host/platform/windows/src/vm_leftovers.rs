//! What only Android's VM used, which releases that ran Android in a VM left on the computer.
//!
//! As the service starts, [`remove_machine_leftovers`] removes what those releases kept in the
//! machine's DSA folder: the direct-mapped mode's copies of the system disk, the record of the
//! graphics memory device having ended the VM's worker, and each user's pstore and zram backing
//! disks. What is not there costs a look at the folder, once a start. A user's disk of the VM is
//! not among them: it holds their data, and this version neither reads nor removes it.

use std::io;
use std::path::{Path, PathBuf};

use crate::paths::{is_sid, pstore_disk_beside, zram_disk_beside, MachineRoot};

/// The files of the machine's folder only Android's VM used: the record of the graphics memory
/// device having ended the VM's worker, and each user's pstore and zram backing disks.
pub fn machine_leftover_files(machine: &MachineRoot) -> Vec<PathBuf> {
    let mut files = vec![machine.graphics_device_crash()];
    if let Ok(entries) = std::fs::read_dir(machine.users()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_sid(&name) {
                files.push(machine.user_pstore_disk(&name));
                files.push(machine.user_zram_disk(&name));
            }
        }
    }
    files
}

/// Removes what only Android's VM used from the machine's DSA folder, which only SYSTEM and
/// Administrators write ([`machine_leftover_files`] and the direct-mapped mode's folder).
/// Returns a line for each thing removed, and for each that stays and why.
pub fn remove_machine_leftovers(machine: &MachineRoot) -> Vec<String> {
    let mut notes = Vec::new();
    for file in machine_leftover_files(machine) {
        match std::fs::remove_file(&file) {
            Ok(()) => notes.push(format!(
                "removed {}, which only Android's VM used",
                file.display()
            )),
            Err(why) if why.kind() == io::ErrorKind::NotFound => {}
            Err(why) => notes.push(format!(
                "{}, which only Android's VM used, stays until the next start: {why}",
                file.display()
            )),
        }
    }
    let direct_mapped = machine.direct_mapped();
    match std::fs::remove_dir_all(&direct_mapped) {
        Ok(()) => notes.push(format!(
            "removed {}, which only Android's VM used",
            direct_mapped.display()
        )),
        Err(why) if why.kind() == io::ErrorKind::NotFound => {}
        Err(why) => notes.push(format!(
            "{}, which only Android's VM used, stays until the next start: {why}",
            direct_mapped.display()
        )),
    }
    notes
}

/// The files beside a VM's disk `vm_disk` kept in a folder only the service writes (a
/// configured `data_dir`) that only the VM used: its pstore and zram backing disks.
pub fn leftovers_beside(vm_disk: &Path) -> [PathBuf; 2] {
    [pstore_disk_beside(vm_disk), zram_disk_beside(vm_disk)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SID: &str = "S-1-5-21-1-2-3-1001";

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dsa-vm-leftovers-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fr15_an_upgrade_removes_what_only_the_vm_used_from_the_machines_folder() {
        let dir = scratch("machine");
        let machine = MachineRoot::at(dir.clone());
        fs::create_dir_all(machine.user_dir(SID)).unwrap();
        fs::create_dir_all(machine.direct_mapped().join("17.0.1")).unwrap();
        fs::write(
            machine.direct_mapped().join("17.0.1").join("system.vhd"),
            b"x",
        )
        .unwrap();
        for file in [
            machine.graphics_device_crash(),
            machine.user_pstore_disk(SID),
            machine.user_zram_disk(SID),
        ] {
            fs::write(file, b"x").unwrap();
        }
        // What the kernel's Android uses stays.
        fs::write(machine.user_addon_disk(SID), b"add-ons").unwrap();
        fs::write(machine.user_dir(SID).join("verified-boot.json"), b"{}").unwrap();
        fs::create_dir_all(machine.kernel_disks()).unwrap();

        let notes = remove_machine_leftovers(&machine);
        assert_eq!(notes.len(), 4, "{notes:?}");
        assert!(!machine.direct_mapped().exists());
        assert!(!machine.graphics_device_crash().exists());
        assert!(!machine.user_pstore_disk(SID).exists());
        assert!(!machine.user_zram_disk(SID).exists());
        assert!(machine.user_addon_disk(SID).exists());
        assert!(machine.user_dir(SID).join("verified-boot.json").exists());
        assert!(machine.kernel_disks().exists());
        // The next start finds nothing to do.
        assert!(remove_machine_leftovers(&machine).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }
}
