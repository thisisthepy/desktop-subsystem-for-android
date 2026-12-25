//! Where fs-verity's descriptor of a file is, said in an extended attribute instead of by ext4.
//!
//! ext4 keeps a verified file's hash tree and descriptor in blocks past the file's end, and
//! finds the descriptor from the last of them. A file system laid over ext4 that keeps what
//! files hold elsewhere says where the descriptor is itself, and ext4 must then no longer take
//! the file for a verified one: it would look for the descriptor in its own blocks when the file
//! opens, find nothing there, and call the file system damaged. [`say_where`] makes a file's
//! inode and blocks so:
//!
//! - ext4's own mark of a verified file goes;
//! - the blocks past the end stay the file's, so that its quota and every count stay right, but
//!   as blocks never written, which is what e2fsck allows past the end of a file that has no
//!   such mark (it would make the file longer for written ones);
//! - the attribute goes in the inode when it has room, else in the file's block of attributes.
//!   A file that has none gets one of those past the end, which hold nothing any more.

use std::collections::BTreeMap;

use crate::files::{
    set_inode_checksum, Extent, Inode, EXTENT_DEPTH, EXTENT_MAGIC, EXTENT_UNWRITTEN, INODE_ENCRYPT,
    INODE_HUGE_FILE, INODE_VERITY,
};
use crate::{crc32c, u16_at, u32_at, Checksum, Layout, ReadDevice};

/// Where ext4 begins fs-verity's tree after the end of a file: at a multiple of this.
const TREE_ALIGN: u64 = 65536;
/// The least and the most a descriptor is long: with no signature, and what the kernel takes.
const DESCRIPTOR_BYTES: u64 = 256;
const MOST_DESCRIPTOR_BYTES: u64 = 16384;
/// The length of the descriptor, which ext4 puts at the end of the file's last block.
const LENGTH_BYTES: u64 = 4;
/// The bytes of a hash and of a block of the trees fs-verity can make, Android's first.
const TREES: [(u64, u64); 6] = [
    (32, 4096),
    (64, 4096),
    (32, 1024),
    (32, 2048),
    (64, 1024),
    (64, 2048),
];

/// The bytes of an inode the first ext2 had, after which `i_extra_isize` counts.
const OLD_INODE_BYTES: usize = 128;
/// The extents an inode holds in itself.
const ROOT_EXTENTS: usize = 4;
/// The most blocks one extent never written has.
const MOST_UNWRITTEN: u64 = EXTENT_UNWRITTEN - 1;

const ATTRIBUTES_MAGIC: u32 = 0xEA02_0000;
/// The header of a block of attributes, and the parts of it that change.
const ATTRIBUTES_HEADER: usize = 32;
const ATTRIBUTES_OWNERS: usize = 4;
const ATTRIBUTES_HASH: usize = 12;
const ATTRIBUTES_CHECKSUM: usize = 16;
/// An attribute's entry without its name.
const ENTRY_BYTES: usize = 16;

/// Where a file's descriptor is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Descriptor {
    /// Its offset in the file, past the file's end.
    pub at: u64,
    /// Its length, or for an encrypted file the most it can be: only its key tells which. The
    /// kernel reads the signature's length from the descriptor and takes room after it.
    pub bytes: u32,
}

/// The length of the hash tree of a file of `size` bytes.
fn tree_bytes(size: u64, hash: u64, block: u64) -> u64 {
    let mut count = size.div_ceil(block);
    let mut all = 0;
    while count > 1 {
        count = count.div_ceil(block / hash);
        all += count;
    }
    all * block
}

/// Finds the descriptor of the verified file `inode` of a file system of `layout`, whose blocks
/// are `extents`, on the device read with `read`.
pub fn descriptor(
    layout: &Layout,
    inode: Inode<'_>,
    extents: &[Extent],
    read: &mut ReadDevice,
) -> Result<Descriptor, String> {
    let bs = layout.block_bytes;
    let tree = inode.size().next_multiple_of(TREE_ALIGN) / bs;
    let last = extents
        .last()
        .filter(|e| e.written && e.logical + e.len > tree)
        .ok_or("it has fs-verity and no descriptor")?;
    let end = last.logical + last.len;
    if inode.flags() & INODE_ENCRYPT == 0 {
        let mut length = [0u8; LENGTH_BYTES as usize];
        read((last.start + last.len) * bs - LENGTH_BYTES, &mut length)
            .map_err(|e| format!("its fs-verity descriptor could not be read: {e}"))?;
        let bytes = u32::from_le_bytes(length);
        // It begins with a block, and its length ends the last one.
        let at = (end * bs - LENGTH_BYTES)
            .checked_sub(u64::from(bytes))
            .map(|at| at / bs * bs)
            .filter(|&at| at >= tree * bs);
        return match at {
            Some(at) if (DESCRIPTOR_BYTES..=MOST_DESCRIPTOR_BYTES).contains(&u64::from(bytes)) => {
                Ok(Descriptor { at, bytes })
            }
            _ => Err(format!(
                "its fs-verity descriptor of {bytes} bytes is not valid"
            )),
        };
    }
    // Encrypted, its length as well. The tree's length follows from the file's, and the
    // descriptor is what comes after it: one block, but for a signature of several KiB.
    let most = (MOST_DESCRIPTOR_BYTES + LENGTH_BYTES).div_ceil(bs);
    let after: Vec<u64> = TREES
        .iter()
        .filter(|&&(_, block)| block <= bs)
        .filter_map(|&(hash, block)| {
            (end - tree).checked_sub(tree_bytes(inode.size(), hash, block).div_ceil(bs))
        })
        .collect();
    let blocks = after
        .iter()
        .find(|&&n| n == 1)
        .or_else(|| after.iter().find(|&&n| (1..=most).contains(&n)))
        .ok_or_else(|| format!("the {} blocks past its end are not fs-verity's", end - tree))?;
    Ok(Descriptor {
        at: (end - blocks) * bs,
        bytes: (blocks * bs - LENGTH_BYTES).min(MOST_DESCRIPTOR_BYTES) as u32,
    })
}

/// An extended attribute, named as ext4 keeps it: the number of its prefix, and the rest.
#[derive(Debug, Clone, Copy)]
pub struct Attribute<'a> {
    pub prefix: u8,
    pub name: &'a [u8],
    pub value: &'a [u8],
}

/// What [`say_where`] changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub inode: Vec<u8>,
    /// Blocks of the file system, by number, with what each holds now.
    pub blocks: BTreeMap<u64, Vec<u8>>,
    /// The file's blocks now, in its order: without one that holds its attributes now.
    pub extents: Vec<Extent>,
}

/// Has ext4 no longer take the file with inode `number`, whose inode is `raw`, for a verified
/// one, and gives it `attribute`, which says where its descriptor is. The device is read with
/// `read` and never written: the result says what to write.
pub fn say_where(
    layout: &Layout,
    number: u64,
    raw: &[u8],
    attribute: Attribute<'_>,
    read: &mut ReadDevice,
) -> Result<Changed, String> {
    let bs = layout.block_bytes;
    let mut inode = raw.to_vec();
    let flags = Inode(raw).flags() & !INODE_VERITY;
    inode[0x20..0x24].copy_from_slice(&flags.to_le_bytes());
    let end = Inode(raw).size().div_ceil(bs);
    let mut root = Node::read(layout, Inode(raw).blocks(), None, read)?;
    root.unwrite_past(end);

    let mut blocks = BTreeMap::new();
    if !put_in_inode(&mut inode, attribute)? {
        put_in_block(
            layout,
            &mut inode,
            attribute,
            &mut root,
            end,
            &mut blocks,
            read,
        )?;
    }
    // Unwriting a part of an extent makes two of it, for which a full node has no room.
    let most = ((bs - 12) / 12) as usize;
    loop {
        if root.len() > ROOT_EXTENTS {
            if root.depth == EXTENT_DEPTH {
                return Err("its extent tree is too deep".into());
            }
            let block = root.take(end, true).ok_or(NO_ROOM)?;
            let below = Node {
                block: Some(block),
                was: vec![0; bs as usize],
                depth: root.depth,
                extents: std::mem::take(&mut root.extents),
                children: std::mem::take(&mut root.children),
            };
            root.depth += 1;
            root.children.push(below);
        } else if root.full(most) {
            let block = root.take(end, true).ok_or(NO_ROOM)?;
            root.split(most, block);
        } else {
            break;
        }
    }

    let seed = match layout.checksum {
        Checksum::Crc32c(seed) => Some(crc32c(
            crc32c(seed, &(number as u32).to_le_bytes()),
            &raw[0x64..0x68],
        )),
        _ => None,
    };
    let mut extents = Vec::new();
    root.write(
        &mut inode[0x28..0x64],
        most,
        seed,
        &mut blocks,
        &mut extents,
    );
    set_inode_checksum(layout, number, &mut inode);
    Ok(Changed {
        inode,
        blocks,
        extents,
    })
}

/// Its blocks past the end are the descriptor's one at least, so this is a damaged tree.
const NO_ROOM: &str = "none of its blocks past its end can hold its attributes";

/// A node of a file's extent tree: the root in its inode, or a block.
struct Node {
    block: Option<u64>,
    /// What its block holds on the device.
    was: Vec<u8>,
    depth: u16,
    /// What a leaf (depth 0) holds, and what any other does.
    extents: Vec<Extent>,
    children: Vec<Node>,
}

impl Node {
    /// Reads a tree that [`crate::files::extents`] found valid.
    fn read(
        layout: &Layout,
        bytes: &[u8],
        block: Option<u64>,
        read: &mut ReadDevice,
    ) -> Result<Node, String> {
        let mut node = Node {
            block,
            was: bytes.to_vec(),
            depth: u16_at(bytes, 6),
            extents: Vec::new(),
            children: Vec::new(),
        };
        for entry in bytes[12..]
            .chunks_exact(12)
            .take(usize::from(u16_at(bytes, 2)))
        {
            if node.depth == 0 {
                let raw = u64::from(u16_at(entry, 4));
                let written = raw <= EXTENT_UNWRITTEN;
                node.extents.push(Extent {
                    logical: u64::from(u32_at(entry, 0)),
                    start: u64::from(u32_at(entry, 8)) | u64::from(u16_at(entry, 6)) << 32,
                    len: if written { raw } else { raw - EXTENT_UNWRITTEN },
                    written,
                });
                continue;
            }
            let block = u64::from(u32_at(entry, 4)) | u64::from(u16_at(entry, 8)) << 32;
            let mut below = vec![0u8; layout.block_bytes as usize];
            read(block * layout.block_bytes, &mut below)
                .map_err(|e| format!("its extent tree could not be read: {e}"))?;
            node.children
                .push(Node::read(layout, &below, Some(block), read)?);
        }
        Ok(node)
    }

    fn len(&self) -> usize {
        self.extents.len() + self.children.len()
    }

    /// The first block of the file it is for.
    fn first(&self) -> u64 {
        match (self.extents.first(), self.children.first()) {
            (Some(e), _) => e.logical,
            (None, Some(child)) => child.first(),
            (None, None) => 0,
        }
    }

    /// Makes the file's blocks from its block `end` on blocks never written.
    fn unwrite_past(&mut self, end: u64) {
        for child in &mut self.children {
            child.unwrite_past(end);
        }
        for e in std::mem::take(&mut self.extents) {
            let within = end.saturating_sub(e.logical).min(e.len);
            if !e.written || within == e.len {
                self.extents.push(e);
                continue;
            }
            if within > 0 {
                self.extents.push(Extent { len: within, ..e });
            }
            let mut done = within;
            while done < e.len {
                let len = (e.len - done).min(MOST_UNWRITTEN);
                self.extents.push(Extent {
                    logical: e.logical + done,
                    start: e.start + done,
                    len,
                    written: false,
                });
                done += len;
            }
        }
    }

    /// Takes a block of the file past its block `end` out of the tree, leaving no node but the
    /// root empty.
    fn take(&mut self, end: u64, root: bool) -> Option<u64> {
        for child in self.children.iter_mut().rev() {
            if let Some(block) = child.take(end, false) {
                return Some(block);
            }
        }
        let only = !root && self.extents.len() == 1;
        let at = self
            .extents
            .iter()
            .rposition(|e| e.logical >= end && (e.len > 1 || !only))?;
        let e = &mut self.extents[at];
        e.len -= 1;
        let block = e.start + e.len;
        if e.len == 0 {
            self.extents.remove(at);
        }
        Some(block)
    }

    /// Whether a node below it holds more than `most`.
    fn full(&self, most: usize) -> bool {
        self.children
            .iter()
            .any(|child| child.len() > most || child.full(most))
    }

    /// Moves half of the first node below it that holds more than `most` to `block`.
    fn split(&mut self, most: usize, block: u64) -> bool {
        for i in 0..self.children.len() {
            let child = &mut self.children[i];
            if child.len() > most {
                let half = child.len() / 2;
                let next = Node {
                    block: Some(block),
                    was: vec![0; child.was.len()],
                    depth: child.depth,
                    extents: child.extents.split_off(half.min(child.extents.len())),
                    children: child.children.split_off(half.min(child.children.len())),
                };
                self.children.insert(i + 1, next);
                return true;
            }
            if child.split(most, block) {
                return true;
            }
        }
        false
    }

    /// Writes the tree: the root into `root`, and each block of it that changes into `blocks`.
    fn write(
        &self,
        root: &mut [u8],
        most: usize,
        seed: Option<u32>,
        blocks: &mut BTreeMap<u64, Vec<u8>>,
        extents: &mut Vec<Extent>,
    ) {
        for child in &self.children {
            child.write(root, most, seed, blocks, extents);
        }
        extents.extend_from_slice(&self.extents);
        let mut node = self.was.clone();
        let room = if self.block.is_some() {
            most
        } else {
            ROOT_EXTENTS
        };
        for (at, v) in [
            (0, EXTENT_MAGIC),
            (2, self.len() as u16),
            (4, room as u16),
            (6, self.depth),
        ] {
            node[at..at + 2].copy_from_slice(&v.to_le_bytes());
        }
        for (k, e) in self.extents.iter().enumerate() {
            let x = &mut node[12 + 12 * k..24 + 12 * k];
            x[0..4].copy_from_slice(&(e.logical as u32).to_le_bytes());
            let len = if e.written {
                e.len
            } else {
                e.len + EXTENT_UNWRITTEN
            };
            x[4..6].copy_from_slice(&(len as u16).to_le_bytes());
            x[6..8].copy_from_slice(&((e.start >> 32) as u16).to_le_bytes());
            x[8..12].copy_from_slice(&(e.start as u32).to_le_bytes());
        }
        for (k, child) in self.children.iter().enumerate() {
            let block = child.block.unwrap_or(0);
            let x = &mut node[12 + 12 * k..24 + 12 * k];
            x[0..4].copy_from_slice(&(child.first() as u32).to_le_bytes());
            x[4..8].copy_from_slice(&(block as u32).to_le_bytes());
            x[8..10].copy_from_slice(&((block >> 32) as u16).to_le_bytes());
            x[10..12].fill(0);
        }
        let Some(block) = self.block else {
            root.copy_from_slice(&node);
            return;
        };
        if let Some(seed) = seed {
            let tail = 12 + 12 * most;
            let sum = crc32c(seed, &node[..tail]);
            node[tail..tail + 4].copy_from_slice(&sum.to_le_bytes());
        }
        if node != self.was {
            blocks.insert(block, node);
        }
    }
}

/// Puts `attribute` in the inode `raw`, after its own fields; false when it has no room there.
fn put_in_inode(raw: &mut [u8], attribute: Attribute<'_>) -> Result<bool, String> {
    if raw.len() <= OLD_INODE_BYTES {
        return Ok(false);
    }
    let extra = usize::from(u16_at(raw, OLD_INODE_BYTES));
    let first = OLD_INODE_BYTES + extra + 4;
    // An inode that says nothing of its own fields' length has no attributes ext4 would read.
    if extra == 0 || extra % 4 != 0 || first + 4 > raw.len() {
        return Ok(false);
    }
    let had = u32_at(raw, first - 4) == ATTRIBUTES_MAGIC;
    let mut region = if had {
        raw[first..].to_vec()
    } else {
        vec![0; raw.len() - first]
    };
    if !put(&mut region, 0, false, attribute)? {
        return Ok(false);
    }
    raw[first - 4..first].copy_from_slice(&ATTRIBUTES_MAGIC.to_le_bytes());
    raw[first..].copy_from_slice(&region);
    Ok(true)
}

/// Puts `attribute` in the block of attributes the inode `raw` has, or in one of its own made
/// of a block the file has past its block `end`.
fn put_in_block(
    layout: &Layout,
    raw: &mut [u8],
    attribute: Attribute<'_>,
    root: &mut Node,
    end: u64,
    blocks: &mut BTreeMap<u64, Vec<u8>>,
    read: &mut ReadDevice,
) -> Result<(), String> {
    let bs = layout.block_bytes;
    let has = u64::from(u32_at(raw, 0x68)) | u64::from(u16_at(raw, 0x76)) << 32;
    let mut bytes = vec![0u8; bs as usize];
    let mut at = has;
    if has == 0 {
        for (at, v) in [(0, ATTRIBUTES_MAGIC), (ATTRIBUTES_OWNERS, 1), (8, 1)] {
            bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
    } else {
        if has >= layout.blocks_count {
            return Err(format!("its attributes' block {has} is outside the disk"));
        }
        read(has * bs, &mut bytes).map_err(|e| format!("its attributes could not be read: {e}"))?;
        let owners = u32_at(&bytes, ATTRIBUTES_OWNERS);
        if u32_at(&bytes, 0) != ATTRIBUTES_MAGIC || u32_at(&bytes, 8) != 1 || owners == 0 {
            return Err("its attributes are not valid".into());
        }
        if owners > 1 {
            // Other files have the same attributes and share the block. This one leaves it, and
            // counts one block less: the one it takes was counted as its own already.
            let mut left = bytes.clone();
            left[ATTRIBUTES_OWNERS..ATTRIBUTES_OWNERS + 4]
                .copy_from_slice(&(owners - 1).to_le_bytes());
            set_attributes_checksum(layout, has, &mut left);
            blocks.insert(has, left);
            bytes[ATTRIBUTES_OWNERS..ATTRIBUTES_OWNERS + 4].copy_from_slice(&1u32.to_le_bytes());
            let unit = if Inode(raw).flags() & INODE_HUGE_FILE != 0 {
                1
            } else {
                bs / 512
            };
            let count = (u64::from(u32_at(raw, 0x1C)) | u64::from(u16_at(raw, 0x74)) << 32)
                .checked_sub(unit)
                .ok_or("it counts fewer blocks than it has")?;
            raw[0x1C..0x20].copy_from_slice(&(count as u32).to_le_bytes());
            raw[0x74..0x76].copy_from_slice(&((count >> 32) as u16).to_le_bytes());
            at = 0;
        }
    }
    if !put(&mut bytes, ATTRIBUTES_HEADER, true, attribute)? {
        return Err("its attributes leave no room for where its descriptor is".into());
    }
    if at == 0 {
        at = root.take(end, true).ok_or(NO_ROOM)?;
        raw[0x68..0x6C].copy_from_slice(&(at as u32).to_le_bytes());
        raw[0x76..0x78].copy_from_slice(&((at >> 32) as u16).to_le_bytes());
    }
    set_attributes_checksum(layout, at, &mut bytes);
    blocks.insert(at, bytes);
    Ok(())
}

/// Makes the checksum of the block of attributes `bytes`, block `number`, again.
fn set_attributes_checksum(layout: &Layout, number: u64, bytes: &mut [u8]) {
    let Checksum::Crc32c(seed) = layout.checksum else {
        return;
    };
    let field = ATTRIBUTES_CHECKSUM..ATTRIBUTES_CHECKSUM + 4;
    bytes[field.clone()].fill(0);
    let sum = crc32c(crc32c(seed, &number.to_le_bytes()), bytes);
    bytes[field].copy_from_slice(&sum.to_le_bytes());
}

/// Puts `attribute` among the attributes in `region`, whose entries begin at `first` and whose
/// values are at its end; false when it has no room. A block's are kept in ext4's order, by
/// which it finds one, and hashed.
fn put(
    region: &mut [u8],
    first: usize,
    in_block: bool,
    attribute: Attribute<'_>,
) -> Result<bool, String> {
    let bad = || "its attributes are not valid".to_string();
    let order = |prefix: u8, name: &[u8]| (prefix, name.len(), name.to_vec());
    let ours = order(attribute.prefix, attribute.name);
    let room = |name: usize| (ENTRY_BYTES + name).next_multiple_of(4);
    let (mut at, mut place, mut values) = (first, None, region.len());
    loop {
        if at + 4 > region.len() {
            return Err(bad());
        }
        if u32_at(region, at) == 0 {
            break;
        }
        let name = usize::from(region[at]);
        let next = at + room(name);
        if next > region.len() {
            return Err(bad());
        }
        let (offset, bytes) = (
            usize::from(u16_at(region, at + 2)),
            u32_at(region, at + 8) as usize,
        );
        // A large value is in an inode of its own.
        if u32_at(region, at + 4) == 0 && bytes > 0 {
            if offset.checked_add(bytes).is_none_or(|e| e > region.len()) {
                return Err(bad());
            }
            values = values.min(offset);
        }
        let held = &region[at + ENTRY_BYTES..at + ENTRY_BYTES + name];
        if in_block && place.is_none() && order(region[at + 1], held) > ours {
            place = Some(at);
        }
        at = next;
    }
    let place = place.unwrap_or(at);
    let entry = room(attribute.name.len());
    let value = attribute.value.len().next_multiple_of(4);
    if at + 4 + entry + value > values {
        return Ok(false);
    }
    let offset = (values - value) / 4 * 4;
    if offset < at + 4 + entry {
        return Ok(false);
    }
    region.copy_within(place..at + 4, place + entry);
    region[offset..offset + value].fill(0);
    region[offset..offset + attribute.value.len()].copy_from_slice(attribute.value);
    let turned = |hash: u32, by: u32| hash.rotate_left(by);
    let mut hash = 0u32;
    for &c in attribute.name {
        hash = turned(hash, 5) ^ u32::from(c);
    }
    for word in region[offset..offset + value].chunks_exact(4) {
        hash = turned(hash, 16) ^ u32_at(word, 0);
    }
    let e = &mut region[place..place + entry];
    e.fill(0);
    e[0] = attribute.name.len() as u8;
    e[1] = attribute.prefix;
    e[2..4].copy_from_slice(&(offset as u16).to_le_bytes());
    e[8..12].copy_from_slice(&(attribute.value.len() as u32).to_le_bytes());
    e[12..16].copy_from_slice(&hash.to_le_bytes());
    e[ENTRY_BYTES..ENTRY_BYTES + attribute.name.len()].copy_from_slice(attribute.name);
    if in_block {
        // The block's own hash, of its entries': 0, which is never shared, when one has none.
        let mut all = 0u32;
        let mut at = first;
        while u32_at(region, at) != 0 {
            let one = u32_at(region, at + 12);
            if one == 0 {
                all = 0;
                break;
            }
            all = turned(all, 16) ^ one;
            at += room(usize::from(region[at]));
        }
        region[ATTRIBUTES_HASH..ATTRIBUTES_HASH + 4].copy_from_slice(&all.to_le_bytes());
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
