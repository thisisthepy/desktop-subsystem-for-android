//! A file's inode and where its blocks are: what ext4 keeps of a file, read from its disk.

use crate::{crc32c, u16_at, u32_at, Checksum, Group, Layout, ReadDevice};

/// `i_flags`: the file's blocks are in an extent tree.
pub const INODE_EXTENTS: u32 = 0x0008_0000;
/// `i_flags`: the inode holds a large extended attribute's value, not a file.
pub const INODE_EA: u32 = 0x0020_0000;
/// `i_flags`: the file's bytes are in the inode.
pub const INODE_INLINE: u32 = 0x1000_0000;
/// `i_flags`: the file has fs-verity, whose tree and descriptor follow its end.
pub const INODE_VERITY: u32 = 0x0010_0000;
/// `i_flags`: what the file holds is encrypted, fs-verity's part of it as well.
pub const INODE_ENCRYPT: u32 = 0x0000_0800;
/// `i_flags`: `i_blocks` counts the file system's blocks, not 512-byte sectors.
pub const INODE_HUGE_FILE: u32 = 0x0004_0000;
/// `i_mode`'s type of a regular file.
pub const TYPE_FILE: u16 = 0x8;
pub(crate) const EXTENT_MAGIC: u16 = 0xF30A;
/// The deepest an extent tree is.
pub(crate) const EXTENT_DEPTH: u16 = 5;
/// An extent longer than this is one of this many fewer blocks that were never written.
pub(crate) const EXTENT_UNWRITTEN: u64 = 32768;
/// The most extents one file is read with: far more than a disk of Android's has.
const MOST_EXTENTS: usize = 1 << 20;
/// The bytes of an inode the first ext2 had, after which `i_extra_isize` counts.
const OLD_INODE_BYTES: usize = 128;

/// A file's inode, as its table holds it.
#[derive(Debug, Clone, Copy)]
pub struct Inode<'a>(pub &'a [u8]);

impl Inode<'_> {
    /// The type, `i_mode`'s top four bits.
    pub fn kind(&self) -> u16 {
        u16_at(self.0, 0) >> 12
    }

    pub fn links(&self) -> u16 {
        u16_at(self.0, 0x1A)
    }

    pub fn flags(&self) -> u32 {
        u32_at(self.0, 0x20)
    }

    /// Its length in bytes.
    pub fn size(&self) -> u64 {
        u64::from(u32_at(self.0, 0x04)) | u64::from(u32_at(self.0, 0x6C)) << 32
    }

    /// `i_block`: the root of its extent tree.
    pub fn blocks(&self) -> &[u8] {
        &self.0[0x28..0x64]
    }
}

/// Blocks of a file that lie together on the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    /// The first block's number in the file.
    pub logical: u64,
    /// The first block's number on the disk.
    pub start: u64,
    pub len: u64,
    /// Whether the blocks were written: blocks kept for a file and never written read as zeros.
    pub written: bool,
}

/// Makes the checksum of inode number `number`, whose bytes are `raw`, again.
pub fn set_inode_checksum(layout: &Layout, number: u64, raw: &mut [u8]) {
    let Checksum::Crc32c(seed) = layout.checksum else {
        return;
    };
    let seed = crc32c(
        crc32c(seed, &(number as u32).to_le_bytes()),
        &raw[0x64..0x68],
    );
    let high =
        raw.len() > OLD_INODE_BYTES && OLD_INODE_BYTES + usize::from(u16_at(raw, 0x80)) >= 0x84;
    raw[0x7C..0x7E].fill(0);
    if high {
        raw[0x82..0x84].fill(0);
    }
    let sum = crc32c(seed, raw);
    raw[0x7C..0x7E].copy_from_slice(&(sum as u16).to_le_bytes());
    if high {
        raw[0x82..0x84].copy_from_slice(&((sum >> 16) as u16).to_le_bytes());
    }
}

/// Where inode number `number` is on the device: its group's table, then its place in it.
pub fn inode_offset(layout: &Layout, groups: &[Group], number: u64) -> Result<u64, String> {
    let index = number
        .checked_sub(1)
        .ok_or_else(|| "there is no inode 0".to_string())?;
    let group = groups
        .get((index / layout.inodes_per_group) as usize)
        .ok_or_else(|| format!("inode {number} is past the last group"))?;
    Ok(group.inode_table * layout.block_bytes
        + (index % layout.inodes_per_group) * layout.inode_bytes)
}

/// The extents of the file whose inode is `inode`, in the order of the file, read with `read`
/// from a file system of `layout`. A tree that is not valid, or a block outside the file system,
/// is an error: what is read may be anything.
pub fn extents(
    layout: &Layout,
    inode: Inode<'_>,
    read: &mut ReadDevice,
) -> Result<Vec<Extent>, String> {
    extent_tree(layout, inode, read).map(|(found, _)| found)
}

/// The extents of the file whose inode is `inode`, as [`extents`] reads them, and the blocks of
/// its extent tree below the inode, which the file owns as it owns its own blocks.
pub fn extent_tree(
    layout: &Layout,
    inode: Inode<'_>,
    read: &mut ReadDevice,
) -> Result<(Vec<Extent>, Vec<u64>), String> {
    if inode.flags() & INODE_EXTENTS == 0 {
        return Err("its blocks are not in extents".into());
    }
    let mut found = Vec::new();
    let mut nodes = Vec::new();
    tree(layout, inode.blocks(), None, read, &mut found, &mut nodes)?;
    found.sort_by_key(|e| e.logical);
    if found
        .windows(2)
        .any(|w| w[0].logical + w[0].len > w[1].logical)
    {
        return Err("two of its extents hold the same part of it".into());
    }
    Ok((found, nodes))
}

fn tree(
    layout: &Layout,
    node: &[u8],
    depth: Option<u16>,
    read: &mut ReadDevice,
    found: &mut Vec<Extent>,
    nodes: &mut Vec<u64>,
) -> Result<(), String> {
    let (magic, count, most, is) = (
        u16_at(node, 0),
        usize::from(u16_at(node, 2)),
        usize::from(u16_at(node, 4)),
        u16_at(node, 6),
    );
    if magic != EXTENT_MAGIC
        || count > most
        || most > node.len() / 12 - 1
        || is > EXTENT_DEPTH
        || depth.is_some_and(|depth| depth != is)
    {
        return Err("its extent tree is not valid".into());
    }
    for entry in node[12..].chunks_exact(12).take(count) {
        if is == 0 {
            let raw = u64::from(u16_at(entry, 4));
            let (len, written) = if raw > EXTENT_UNWRITTEN {
                (raw - EXTENT_UNWRITTEN, false)
            } else {
                (raw, true)
            };
            let start = u64::from(u32_at(entry, 8)) | u64::from(u16_at(entry, 6)) << 32;
            if len == 0 || start + len > layout.blocks_count {
                return Err(format!(
                    "{len} of its blocks at {start} are outside the disk"
                ));
            }
            if found.len() >= MOST_EXTENTS {
                return Err(format!("it is in more than {MOST_EXTENTS} pieces"));
            }
            found.push(Extent {
                logical: u64::from(u32_at(entry, 0)),
                start,
                len,
                written,
            });
            continue;
        }
        let block = u64::from(u32_at(entry, 4)) | u64::from(u16_at(entry, 8)) << 32;
        if block >= layout.blocks_count {
            return Err(format!(
                "its extent tree's block {block} is outside the disk"
            ));
        }
        // A tree of empty nodes adds no extent: the nodes read are counted as well.
        nodes.push(block);
        if nodes.len() > MOST_EXTENTS {
            return Err(format!(
                "its extent tree has more than {MOST_EXTENTS} nodes"
            ));
        }
        let mut below = vec![0u8; layout.block_bytes as usize];
        read(block * layout.block_bytes, &mut below)
            .map_err(|e| format!("its extent tree could not be read: {e}"))?;
        tree(layout, &below, Some(is - 1), read, found, nodes)?;
    }
    Ok(())
}
