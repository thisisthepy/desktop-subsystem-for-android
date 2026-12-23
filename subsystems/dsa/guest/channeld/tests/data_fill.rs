//! `/data`'s file system grown to its partition when nothing else grows it. On a
//! volume held in memory, through the mode's own entry.

use std::cell::RefCell;
use std::io;

use dsa_guest_channeld::data_fill::{
    groups_start_unused, plan, run, DataVolume, Fill, RO_COMPAT_GDT_CSUM, RO_COMPAT_METADATA_CSUM,
};

const BLOCK: u64 = 4096;
const PARTITION: u64 = (259 << 20) | 3;
const GIB: u64 = 1 << 30;
/// The host's numbers, as the bootconfig carries them.
const NUMBERS: &str = "1099511627776 322122547200 4294967296 8589934592";

struct Volume {
    mounted_from: u64,
    partition_bytes: u64,
    blocks: u64,
    grown_to: Vec<u64>,
    refuse: bool,
    ro_compat: u32,
}

impl Volume {
    fn new(fs_bytes: u64, partition_bytes: u64) -> Volume {
        Volume {
            mounted_from: PARTITION,
            partition_bytes,
            blocks: fs_bytes / BLOCK,
            grown_to: Vec::new(),
            refuse: false,
            // What Android's format gives /data: huge_file, dir_nlink, extra_isize and
            // metadata_csum, with sparse_super and large_file.
            ro_compat: 0x1 | 0x2 | 0x8 | 0x20 | 0x40 | RO_COMPAT_METADATA_CSUM,
        }
    }
}

impl DataVolume for Volume {
    fn mounted_from(&mut self) -> io::Result<u64> {
        Ok(self.mounted_from)
    }

    fn partition(&mut self) -> io::Result<(u64, u64)> {
        Ok((PARTITION, self.partition_bytes))
    }

    fn blocks(&mut self) -> io::Result<(u64, u64)> {
        Ok((BLOCK, self.blocks))
    }

    fn ro_compat(&mut self) -> io::Result<u32> {
        Ok(self.ro_compat)
    }

    fn grow(&mut self, blocks: u64) -> io::Result<()> {
        if self.refuse {
            return Err(io::Error::from_raw_os_error(28));
        }
        self.grown_to.push(blocks);
        self.blocks = blocks;
        Ok(())
    }
}

/// Runs the mode on `volume` and gives its exit code and what it logged.
fn run_logged(numbers: &str, volume: &mut Volume) -> (i32, Vec<String>) {
    let lines = RefCell::new(Vec::new());
    let code = run(numbers, volume, &|line| {
        lines.borrow_mut().push(line.to_owned())
    });
    (code, lines.into_inner())
}

#[test]
fn nfr9_a_carried_data_file_system_grows_to_its_partition() {
    // A VM's 8 GiB ext4 carried into a 64 GiB partition.
    let mut volume = Volume::new(8 * GIB, 64 * GIB);
    let (code, lines) = run_logged("", &mut volume);
    assert_eq!(code, 0);
    assert_eq!(volume.grown_to, vec![64 * GIB / BLOCK]);
    assert_eq!(
        lines.as_slice(),
        ["disk: grew /data's file system from 8192 to 65536 MiB, its partition's size"]
    );
}

#[test]
fn nfr9_a_file_system_that_fills_its_partition_is_not_touched() {
    let mut volume = Volume::new(64 * GIB, 64 * GIB);
    let (code, lines) = run_logged("", &mut volume);
    assert_eq!(code, 0);
    assert!(volume.grown_to.is_empty());
    assert!(lines.is_empty(), "{lines:?}");
    // Once grown, the next start finds it full.
    let mut volume = Volume::new(8 * GIB, 64 * GIB);
    run("", &mut volume, &|_| {});
    run("", &mut volume, &|_| {});
    assert_eq!(volume.grown_to.len(), 1);
}

#[test]
fn nfr9_a_partition_that_ends_inside_a_block_grows_to_its_last_whole_block() {
    let partition = 64 * GIB + 3000;
    assert_eq!(
        plan(
            "",
            PARTITION,
            (PARTITION, partition),
            (BLOCK, 2 * GIB / BLOCK)
        ),
        Ok(Fill::Grow {
            from: 2 * GIB / BLOCK,
            blocks: 64 * GIB / BLOCK
        })
    );
    // Less than a block past the file system's end is nothing to grow into.
    assert_eq!(
        plan(
            "",
            PARTITION,
            (PARTITION, 2 * GIB + 3000),
            (BLOCK, 2 * GIB / BLOCK)
        ),
        Ok(Fill::Full)
    );
}

#[test]
fn nfr9_with_the_hosts_numbers_the_kernel_grows_data_as_it_fills_instead() {
    // A host that follows its volume keeps /data as small as what Android wrote.
    let mut volume = Volume::new(8 * GIB, 900 * GIB);
    let (code, lines) = run_logged(NUMBERS, &mut volume);
    assert_eq!(code, 0);
    assert!(volume.grown_to.is_empty());
    assert!(lines.is_empty());
    assert_eq!(
        plan(NUMBERS, PARTITION, (PARTITION, 900 * GIB), (BLOCK, 1)),
        Ok(Fill::HostGrowsIt)
    );
    // Numbers that do not parse are no numbers, as the template's mode reads them.
    assert!(matches!(
        plan("not numbers", PARTITION, (PARTITION, 900 * GIB), (BLOCK, 1)),
        Ok(Fill::Grow { .. })
    ));
}

#[test]
fn nfr9_data_under_a_checkpoint_is_grown_at_the_next_start_instead() {
    // fs_mgr mounts /data through dm-bow while an update is on trial: the growth would be
    // copied block by block into the checkpoint.
    let mut volume = Volume::new(8 * GIB, 64 * GIB);
    volume.mounted_from = 253 << 20;
    let (code, lines) = run_logged("", &mut volume);
    assert_eq!(code, 0);
    assert!(volume.grown_to.is_empty());
    assert_eq!(
        lines.as_slice(),
        [
            "disk: /data is mounted through a checkpoint, so its file system grows to its \
          partition at the next start"
        ]
    );
    // The next start mounts it from its partition again.
    volume.mounted_from = PARTITION;
    run("", &mut volume, &|_| {});
    assert_eq!(volume.grown_to, vec![64 * GIB / BLOCK]);
}

#[test]
fn nfr9_a_growth_the_kernel_refuses_leaves_data_as_it_was_and_the_boot_goes_on() {
    let mut volume = Volume::new(8 * GIB, 64 * GIB);
    volume.refuse = true;
    let (code, lines) = run_logged("", &mut volume);
    assert_eq!(code, 0);
    assert_eq!(volume.blocks, 8 * GIB / BLOCK);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("disk: /data's file system stays at 8192 MiB"),
        "{}",
        lines[0]
    );
    // A block size ext4 never has is refused before anything is asked of the kernel.
    assert!(plan("", PARTITION, (PARTITION, 64 * GIB), (3000, 1)).is_err());
}

#[test]
fn nfr9_data_grows_only_when_its_new_groups_start_unwritten() {
    // With group checksums the kernel adds groups with BLOCK_UNINIT and INODE_UNINIT: no
    // bitmap of theirs is written. uninit_bg alone gives that, as metadata_csum does.
    assert!(groups_start_unused(RO_COMPAT_METADATA_CSUM));
    assert!(groups_start_unused(RO_COMPAT_GDT_CSUM));
    let mut volume = Volume::new(8 * GIB, 64 * GIB);
    volume.ro_compat = 0x1 | RO_COMPAT_GDT_CSUM;
    run("", &mut volume, &|_| {});
    assert_eq!(volume.grown_to, vec![64 * GIB / BLOCK]);
    // Without them every group's bitmaps would be written: it is not grown, and says so.
    let mut volume = Volume::new(8 * GIB, 64 * GIB);
    volume.ro_compat = 0x1 | 0x2;
    let (code, lines) = run_logged("", &mut volume);
    assert_eq!(code, 0);
    assert!(volume.grown_to.is_empty());
    assert_eq!(
        lines.as_slice(),
        [
            "disk: /data's file system is left as it is: it has no group checksums (uninit_bg \
          or metadata_csum), so growing it by 57344 MiB would write both bitmaps of every \
          group it adds"
        ]
    );
    // A file system that needs no growth is not even read for its features.
    let mut volume = Volume::new(64 * GIB, 64 * GIB);
    volume.ro_compat = 0;
    let (_, lines) = run_logged("", &mut volume);
    assert!(lines.is_empty());
}
