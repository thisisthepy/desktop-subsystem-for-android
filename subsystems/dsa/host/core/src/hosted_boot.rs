//! What Android boots with when its kernel is a program of the host: the disks it is given and
//! the kernel command line that names them.
//!
//! The kernel reads its disks as files of the host, through the host's file cache, and maps
//! the files of a read-only disk from there (DAX): the host's cache is the only copy of
//! Android's system files, and no memory is set aside for them. Every host boots the same way:
//! - the system disk is the host's uncompressed copy of the image's
//!   ([`crate::direct_mapped_disk`]), checked against the hash `image.json` gives. Its
//!   read-only partitions mount with `dax=always` from the image's mount table for that copy
//!   (`"direct_mapped"` in `image.json`), the one the direct-mapped mode of a VM uses;
//! - the user's disk ([`DATA_FILE`]) holds `misc`, `metadata` and `userdata` one after the
//!   other ([`data_partitions`]). The kernel encrypts it with the data disk's key
//!   ([`crate::data_disk`]). It is a sparse file: only what Android writes takes room on the
//!   host's disk, and what it deletes is given back (`discard`);
//! - the kernel names the partitions from the command line (`blkdevparts=`), by the names its
//!   disks have, and Android's first stage finds them below the platform device
//!   [`PLATFORM_DEVICE`].
//!
//! The kernel reaches the files through two folders the host lets it into: [`IMAGE_FOLDER`]
//! (read only) holds the system disk, [`USER_FOLDER`] (the user's, writable) the user's disk.
//! What a host supplies is where those folders are and how it makes a sparse file.

use crate::direct_mapped::{
    with_super_size, ImageSupport, BOOT_DEVICES_KEY, FSTAB_SUFFIX_KEY, PARTITIONS_KEY,
};

/// The platform device the kernel puts its disks below, which Android's first stage makes
/// `/dev/block/by-name` links for.
pub const PLATFORM_DEVICE: &str = "hosted";
/// The kernel's name of the read-only system disk.
pub const SYSTEM_DISK: &str = "system";
/// The folder name the kernel reads the system disk from.
pub const IMAGE_FOLDER: &str = "image";
/// The folder name the kernel reads and writes the user's disk in.
pub const USER_FOLDER: &str = "user";
/// The user's disk, in [`USER_FOLDER`].
pub const DATA_FILE: &str = "data.img";
/// What the guest's shared folders are reached by instead of a port: the guest mounts each
/// with the kernel's own file system for the host's folders, by [`shared_folder`]. The port
/// of the shared folders' file server, where a VM has one, is never 0.
pub const KERNEL_FOLDERS: u32 = 0;

/// The name the kernel gives the user's host folder `folder` (one of
/// [`crate::file_share::FOLDERS`]), which the guest mounts as one of the host's folders.
pub fn shared_folder(folder: &str) -> String {
    format!("share-{folder}")
}
/// The size of the `misc` partition, which the bootloader messages are kept in.
pub const MISC_BYTES: u64 = 1 << 20;
/// The size of the `metadata` partition: the encryption keys' metadata and the checkpoints.
pub const METADATA_BYTES: u64 = 64 << 20;
/// The smallest `userdata` partition a user's disk is made with.
pub const MIN_USERDATA_BYTES: u64 = 1 << 30;

/// Words of an image's command line that are a VM's alone: its serial console. The kernel's
/// own console is its process's output, which the host reads.
const VM_ONLY_WORDS: [&str; 3] = ["console=", "8250.nr_uarts=", "earlycon"];

/// The partitions of the user's disk of `bytes` bytes, as the command line's partition list
/// gives them (`data:<size>@<offset>(<name>),...`).
pub fn data_partitions(bytes: u64) -> Result<String, String> {
    let first = MISC_BYTES + METADATA_BYTES;
    if bytes < first + MIN_USERDATA_BYTES {
        return Err(format!(
            "the disk Android's data is on has {bytes} bytes, fewer than the {} it needs",
            first + MIN_USERDATA_BYTES
        ));
    }
    let disk = crate::data_disk::DATA_DISK;
    Ok(format!(
        "{disk}:{MISC_BYTES}@0(misc),{METADATA_BYTES}@{MISC_BYTES}(metadata),{}@{first}(userdata)",
        bytes - first
    ))
}

/// The image's partition list for its system disk (`<disk>:<partitions>`), with the disk given
/// the kernel's name for it and each partition its name alone: a VM names the disk by its GUID
/// and a partition by its name and GUID, which the kernel here does not read.
fn system_partitions(list: &str, super_bytes: u64) -> Result<String, String> {
    let disk = list
        .split(';')
        .next()
        .filter(|disk| !disk.is_empty())
        .ok_or("the image's command line lists no partitions of its system disk")?;
    let (_, parts) = disk
        .split_once(':')
        .ok_or_else(|| format!("the image's partition list {disk} names no partitions"))?;
    let parts: Vec<String> = parts
        .split(',')
        .map(|part| match part.split_once('(') {
            Some((place, label)) => {
                let name = label.trim_end_matches(')').split(':').next().unwrap_or("");
                format!("{place}({name})")
            }
            None => part.to_string(),
        })
        .collect();
    Ok(with_super_size(
        &format!("{SYSTEM_DISK}:{}", parts.join(",")),
        super_bytes,
    ))
}

/// The kernel command line for a boot of the image whose own command line is `image_cmdline`
/// and which describes its copy as `support`: `system_file` is the copy's name in
/// [`IMAGE_FOLDER`], and the user's disk is `data_bytes` long.
///
/// The disks come first, then the image's words, with its serial console left out, its boot
/// devices made [`PLATFORM_DEVICE`], its mount table the copy's and its partition list the
/// kernel's. Android keeps the first value the command line gives for each of those, so each
/// is replaced where it is rather than given again.
pub fn kernel_cmdline(
    image_cmdline: &str,
    support: &ImageSupport,
    system_file: &str,
    data_bytes: u64,
) -> Result<String, String> {
    let data = crate::data_disk::DATA_DISK;
    let mut words = vec![
        format!("hosted_disk={SYSTEM_DISK}={IMAGE_FOLDER}/{system_file}"),
        format!("hosted_disk_writable={data}={USER_FOLDER}/{DATA_FILE}"),
    ];
    let devices = format!("{BOOT_DEVICES_KEY}=");
    let suffix = format!("{FSTAB_SUFFIX_KEY}=");
    let partitions = format!("{PARTITIONS_KEY}=");
    let (mut has_devices, mut has_suffix, mut has_partitions) = (false, false, false);
    for word in image_cmdline.split_whitespace() {
        if VM_ONLY_WORDS.iter().any(|vm| word.starts_with(vm)) {
            continue;
        }
        if word.starts_with(&devices) {
            has_devices = true;
            words.push(format!("{devices}{PLATFORM_DEVICE}"));
        } else if word.starts_with(&suffix) {
            has_suffix = true;
            words.push(format!("{suffix}{}", support.hosted_fstab()));
        } else if let Some(list) = word.strip_prefix(&partitions) {
            if has_partitions {
                continue;
            }
            has_partitions = true;
            words.push(format!(
                "{partitions}{};{}",
                system_partitions(list, support.system_disk.super_bytes)?,
                data_partitions(data_bytes)?
            ));
        } else {
            words.push(word.to_string());
        }
    }
    if !has_partitions {
        return Err("the image's command line lists no partitions of its system disk".into());
    }
    if !has_devices {
        words.push(format!("{devices}{PLATFORM_DEVICE}"));
    }
    if !has_suffix {
        words.push(format!("{suffix}{}", support.hosted_fstab()));
    }
    Ok(words.join(" "))
}

/// The size a new user's disk is made with: `size_gb` GiB, or the least it can be.
pub fn new_data_bytes(size_gb: u32) -> u64 {
    (u64::from(size_gb) << 30).max(MISC_BYTES + METADATA_BYTES + MIN_USERDATA_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct_mapped_disk::SystemDisk;

    fn support() -> ImageSupport {
        ImageSupport {
            fstab_suffix: "dsa_dax".into(),
            system_disk: SystemDisk {
                format: 1,
                bytes: 2304 << 20,
                sha256: "ab".repeat(32),
                super_bytes: 2048 << 20,
            },
            verified_partitions: vec!["odm".into()],
            hosted_fstab_suffix: Some("dsa_hosted".into()),
        }
    }

    const IMAGE: &str = "console=ttyS0 printk.devkmsg=on panic=-1 8250.nr_uarts=1 init=/init \
        blkdevparts=d5a0d15c-5157-4e6d-8d5a-0000000005d5:1048576@1048576(vbmeta_a:1b2c),\
        8589934592@205520896(super:6b1ad5ad-0d5a-4dd3-9a6b-5a0a1d5a5a17) \
        androidboot.boot_devices=vmbus androidboot.fstab_suffix=dsa androidboot.slot_suffix=_a";

    #[test]
    fn fr51_a_hosted_boot_reads_the_hosts_copy_of_the_system_disk_and_the_users_disk() {
        let line = kernel_cmdline(IMAGE, &support(), "17.0.1.img", 64 << 30).unwrap();
        let words: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(words[0], "hosted_disk=system=image/17.0.1.img");
        assert_eq!(words[1], "hosted_disk_writable=data=user/data.img");
        assert!(crate::data_disk::names_data_disk(&line));
        assert!(words.contains(&"androidboot.boot_devices=hosted"), "{line}");
        assert!(
            words.contains(&"androidboot.fstab_suffix=dsa_hosted"),
            "{line}"
        );
        assert!(words.contains(&"androidboot.slot_suffix=_a"), "{line}");
        assert!(words.contains(&"init=/init"), "{line}");
        let first = MISC_BYTES + METADATA_BYTES;
        let partitions = format!(
            "blkdevparts=system:1048576@1048576(vbmeta_a),{}@205520896(super);\
             data:1048576@0(misc),67108864@1048576(metadata),{}@{first}(userdata)",
            2048u64 << 20,
            (64u64 << 30) - first
        );
        assert!(words.contains(&partitions.as_str()), "{line}");
    }

    #[test]
    fn nfr1_a_hosted_boot_mounts_with_the_table_that_has_no_swap() {
        // The guest's memory is the host's: the image's table for this boot has no zram, and an
        // image from before that table boots with the direct-mapped mode's.
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert_eq!(line.matches("androidboot.fstab_suffix=").count(), 1);
        assert!(
            line.contains(" androidboot.fstab_suffix=dsa_hosted "),
            "{line}"
        );
        let older = ImageSupport {
            hosted_fstab_suffix: None,
            ..support()
        };
        let line = kernel_cmdline(IMAGE, &older, "s.img", 8 << 30).unwrap();
        assert!(
            line.contains(" androidboot.fstab_suffix=dsa_dax "),
            "{line}"
        );
    }

    #[test]
    fn fr51_a_hosted_boot_leaves_out_the_vms_serial_console() {
        let line = kernel_cmdline(IMAGE, &support(), "s.img", 8 << 30).unwrap();
        assert!(!line.contains("console="), "{line}");
        assert!(!line.contains("8250."), "{line}");
        assert!(line.contains("printk.devkmsg=on panic=-1"), "{line}");
    }

    #[test]
    fn fr51_a_hosted_boot_names_its_boot_device_and_table_when_the_image_does_not() {
        let line =
            kernel_cmdline("blkdevparts=x:4096@0(misc)", &support(), "s.img", 8 << 30).unwrap();
        assert!(
            line.ends_with("androidboot.boot_devices=hosted androidboot.fstab_suffix=dsa_hosted")
        );
        assert!(
            line.contains("blkdevparts=system:4096@0(misc);data:"),
            "{line}"
        );
    }

    #[test]
    fn fr51_an_image_without_partitions_or_a_disk_too_small_is_refused() {
        assert!(kernel_cmdline("init=/init", &support(), "s.img", 8 << 30).is_err());
        assert!(kernel_cmdline(IMAGE, &support(), "s.img", 64 << 20).is_err());
        assert!(data_partitions(new_data_bytes(0)).is_ok());
        assert_eq!(new_data_bytes(64), 64 << 30);
    }
}
