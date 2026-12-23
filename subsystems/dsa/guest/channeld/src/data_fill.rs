//! `/data`'s file system as large as its partition, when nothing grows it as it fills.
//!
//! A host that follows its volume gives its numbers for `/data` in the bootconfig
//! (`androidboot.dsa.data_space`, [`crate::data_disk`]): its kernel grows `/data`'s ext4 online
//! as it fills, so the file system stays as small as what Android wrote. Without those numbers
//! nothing grows it, so the file system has to be as large as its partition. A file system can
//! be smaller: on a boot on the kernel process a new `/data` is the image's 8 GiB template
//! ([`crate::data_template`]), so its journal and inode tables are not sized after the volume. Android's fs_mgr has no step that grows a file
//! system to its partition, so this does it.
//!
//! After `/data` is mounted, init starts [`MODE`] ([`run`]): when the host gave no numbers and
//! the file system has fewer blocks than its partition holds, it asks ext4 to grow online
//! (`EXT4_IOC_RESIZE_FS`) to the partition's end. The kernel's own resize does the work in its
//! journal, a group at a time, and writes the new block count last, so a stop at any moment
//! leaves a file system that mounts with every file in it: either the old size, or a larger
//! one. Nothing is copied.
//!
//! What the growth writes, as the kernel's resize (`fs/ext4/resize.c`) does it for an ext4 with
//! group checksums (`uninit_bg` or `metadata_csum`), which every format of Android's has:
//!
//! - Every new group starts with `BLOCK_UNINIT` and `INODE_UNINIT` (`ext4_setup_next_flex_gd`):
//!   its bitmaps are not written, and the kernel reckons them when a block or an inode of the
//!   group is first taken. With `flex_bg` the bitmaps and inode tables of each flex group (16
//!   groups, 2 GiB of 4 KiB blocks) lie together in its first group, whose block bitmap is
//!   written once to mark them (`ext4_alloc_group_tables`, `set_flexbg_block_bitmap`): one
//!   block per 2 GiB, and the last group's, which ends early. No inode bitmap is written.
//! - The inode tables are zeroed (`/data` is mounted with `noinit_itable`, so the resize does it
//!   at once instead of the lazy init thread) with the disk's "write zeroes"
//!   (`sb_issue_zeroout`): the kernel's disk clears those pages of its host file, and a disk
//!   that is a sparse file keeps them as holes. Nothing is written into them.
//! - The descriptors of the new groups (64 bytes each, a block for 64 groups), the superblock,
//!   and in each new group that holds a backup (groups 1 and the powers of 3, 5 and 7 with
//!   `sparse_super`) a copy of the superblock and of the descriptor table
//!   (`setup_new_flex_group_blocks`, `update_backups`); the reserved descriptor blocks there are
//!   zeroed the same way as the inode tables.
//!
//! So growing an 8 GiB ext4 to 1 TiB (8128 new groups) writes 509 block bitmap blocks (2 MiB),
//! 127 descriptor blocks (508 KiB), and copies into the 10 groups from 81 to 6561 that hold
//! backups, the largest the whole 128-block table: at most 5 MiB, each block also once through
//! the journal. An ext4 without group checksums would have both bitmaps of every group written
//! and its inode tables marked as zeroed: [`run`] does not grow one, and says so.
//!
//! Where the kernel is a program of the host, `/data` is the kernel's `hosted_data` over the
//! ext4, which is mounted under `/mnt/vendor` ([`system::HOSTED_DATA_FOLDER`]): `/data` there
//! reports the host's volume, not the ext4's blocks, and is not the ext4's device. So the
//! helper reads and grows the ext4 through its own vendor folder there when it is mounted, and
//! through `/data/vendor` otherwise.
//!
//! While an update is on trial, fs_mgr mounts `/data` through a checkpoint device (dm-bow)
//! that keeps a copy of every block written over, to roll back to. A growth then would write
//! its zeros as data and make the checkpoint keep the old blocks too, so `/data` is not grown
//! while it is mounted from any device but its partition: the next start, with the checkpoint
//! committed, mounts it from the partition again and grows it then.

use std::io;

/// The command line mode init runs after `/data` is mounted, with the host's numbers for
/// `/data` from the boot's bootconfig (empty when the host gave none) as its argument.
pub const MODE: &str = "--data-fill";

/// What [`plan`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    /// The host gave its numbers for `/data`: the kernel grows it as it fills.
    HostGrowsIt,
    /// `/data` is mounted from a device other than its partition (a checkpoint): not now.
    NotOnItsPartition,
    /// The file system holds the whole partition already.
    Full,
    /// Grow the file system to `blocks` blocks, from `from`.
    Grow { from: u64, blocks: u64 },
}

/// How `/data` stands, as [`run`] reads it.
pub trait DataVolume {
    /// The device `/data` is mounted from.
    fn mounted_from(&mut self) -> io::Result<u64>;
    /// `/data`'s partition: its device number and its size in bytes.
    fn partition(&mut self) -> io::Result<(u64, u64)>;
    /// The file system's block size and its blocks.
    fn blocks(&mut self) -> io::Result<(u64, u64)>;
    /// The file system's read-only compatible features (`s_feature_ro_compat`).
    fn ro_compat(&mut self) -> io::Result<u32>;
    /// Grows the mounted file system to `blocks` blocks.
    fn grow(&mut self, blocks: u64) -> io::Result<()>;
}

/// What to do with `/data`, from the host's numbers `numbers` (the bootconfig's value, empty
/// when there are none), the device it is mounted from, its partition's device and size, and
/// the file system's block size and blocks.
pub fn plan(
    numbers: &str,
    mounted_from: u64,
    partition: (u64, u64),
    blocks: (u64, u64),
) -> Result<Fill, String> {
    if crate::data_disk::parse_data_space(numbers).is_some() {
        return Ok(Fill::HostGrowsIt);
    }
    let (device, partition_bytes) = partition;
    if mounted_from != device {
        return Ok(Fill::NotOnItsPartition);
    }
    let (block_bytes, from) = blocks;
    if !block_bytes.is_power_of_two() || !(1024..=65536).contains(&block_bytes) {
        return Err(format!(
            "its file system says its blocks are {block_bytes} bytes, which ext4's are not"
        ));
    }
    let whole = partition_bytes / block_bytes;
    if whole <= from {
        return Ok(Fill::Full);
    }
    Ok(Fill::Grow {
        from,
        blocks: whole,
    })
}

/// `RO_COMPAT_GDT_CSUM`: the group descriptors have checksums (`uninit_bg`).
pub const RO_COMPAT_GDT_CSUM: u32 = 0x0010;
/// `RO_COMPAT_METADATA_CSUM`: all the metadata has checksums, the group descriptors too.
pub const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;

/// Whether groups an online resize adds to a file system with read-only features `ro_compat`
/// start uninitialized: the kernel does it when its group descriptors have checksums.
pub fn groups_start_unused(ro_compat: u32) -> bool {
    ro_compat & (RO_COMPAT_GDT_CSUM | RO_COMPAT_METADATA_CSUM) != 0
}

/// Grows `/data`'s file system to its partition when [`plan`] says so and its new groups start
/// uninitialized ([`groups_start_unused`]), and logs what it did with `say`. Always 0: a file
/// system left as it is still mounts, so the boot goes on.
pub fn run(numbers: &str, volume: &mut dyn DataVolume, say: &dyn Fn(&str)) -> i32 {
    let planned = (|| {
        let mounted_from = volume
            .mounted_from()
            .map_err(|e| format!("where /data is mounted from could not be read: {e}"))?;
        let partition = volume
            .partition()
            .map_err(|e| format!("its partition could not be read: {e}"))?;
        let blocks = volume
            .blocks()
            .map_err(|e| format!("its size could not be read: {e}"))?;
        plan(numbers, mounted_from, partition, blocks).map(|fill| (fill, blocks.0))
    })();
    let planned = match planned {
        Ok((Fill::Grow { from, blocks }, block_bytes)) => match volume.ro_compat() {
            Ok(features) if groups_start_unused(features) => planned,
            Ok(_) => Err(format!(
                "it has no group checksums (uninit_bg or metadata_csum), so growing it by {} \
                 MiB would write both bitmaps of every group it adds",
                ((blocks - from) * block_bytes) >> 20
            )),
            Err(e) => Err(format!("its features could not be read: {e}")),
        },
        other => other,
    };
    match planned {
        Ok((Fill::Grow { from, blocks }, block_bytes)) => match volume.grow(blocks) {
            Ok(()) => say(&format!(
                "disk: grew /data's file system from {} to {} MiB, its partition's size",
                (from * block_bytes) >> 20,
                (blocks * block_bytes) >> 20
            )),
            Err(e) => say(&format!(
                "disk: /data's file system stays at {} MiB, smaller than its partition: it \
                 could not grow: {e}",
                (from * block_bytes) >> 20
            )),
        },
        Ok((Fill::NotOnItsPartition, _)) => say(
            "disk: /data is mounted through a checkpoint, so its file system grows to its \
             partition at the next start",
        ),
        Ok(_) => {}
        Err(e) => say(&format!("disk: /data's file system is left as it is: {e}")),
    }
    0
}

/// `/data` on Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;

    use super::DataVolume;
    use crate::ext4_groups::system::{BLKGETSIZE64, USERDATA};

    /// A folder of `/data` that is the vendor's, which the helper may open: the resize asks
    /// for a file of the file system, any one, and the size and device are the same for all.
    pub const DATA_FOLDER: &str = "/data/vendor";
    /// The vendor's folder of `/data`'s ext4 on a boot on the kernel process, which mounts the
    /// ext4 at `/mnt/vendor/dsa-data` (fstab.dsa_hosted) and the kernel's `hosted_data` over it
    /// at `/data`: the same folder as `/data/vendor`, on the ext4 itself.
    pub const HOSTED_DATA_FOLDER: &str = "/mnt/vendor/dsa-data/vendor";

    /// The vendor's folder on `/data`'s ext4: the one under the kernel's `hosted_data` when
    /// there is one, else `/data`'s own.
    fn folder() -> &'static str {
        if std::fs::symlink_metadata(HOSTED_DATA_FOLDER).is_ok_and(|m| m.is_dir()) {
            HOSTED_DATA_FOLDER
        } else {
            DATA_FOLDER
        }
    }

    /// `EXT4_IOC_RESIZE_FS`, `_IOW('f', 16, __u64)`: grows a mounted ext4 to a block count.
    pub const EXT4_IOC_RESIZE_FS: u32 = 0x4008_6610;

    /// `/data` as the system has it.
    pub struct SystemData;

    impl DataVolume for SystemData {
        fn mounted_from(&mut self) -> io::Result<u64> {
            Ok(std::fs::metadata(folder())?.dev())
        }

        fn partition(&mut self) -> io::Result<(u64, u64)> {
            let device = std::fs::metadata(USERDATA)?.rdev();
            let file = File::open(USERDATA)?;
            let mut bytes: u64 = 0;
            // SAFETY: an open block device and a pointer to the u64 the kernel fills.
            let done =
                unsafe { libc::ioctl(file.as_raw_fd(), BLKGETSIZE64 as _, &mut bytes as *mut u64) };
            if done != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok((device, bytes))
        }

        fn blocks(&mut self) -> io::Result<(u64, u64)> {
            let path = CString::new(folder()).expect("a path without a NUL");
            // SAFETY: zeroes are a valid statfs, which the call fills.
            let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: a NUL-terminated path and a pointer to a statfs.
            if unsafe { libc::statfs(path.as_ptr(), &mut stat) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // /data is mounted with minixdf, so the blocks statfs gives are all of the file
            // system's, its own metadata's too.
            Ok((stat.f_bsize as u64, stat.f_blocks as u64))
        }

        fn ro_compat(&mut self) -> io::Result<u32> {
            use std::os::unix::fs::FileExt;
            // The superblock is at 1 KiB; its read-only features 0x64 bytes into it. A read of
            // the partition sees what the mounted ext4 last wrote there: its superblock's
            // buffer is the partition's own cache.
            let mut word = [0u8; 4];
            File::open(USERDATA)?.read_exact_at(&mut word, 1024 + 0x64)?;
            Ok(u32::from_le_bytes(word))
        }

        fn grow(&mut self, blocks: u64) -> io::Result<()> {
            let folder = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
                .open(folder())?;
            // SAFETY: an open folder of the file system and a pointer to the block count.
            let done = unsafe {
                libc::ioctl(
                    folder.as_raw_fd(),
                    EXT4_IOC_RESIZE_FS as _,
                    &blocks as *const u64,
                )
            };
            if done != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }
}
