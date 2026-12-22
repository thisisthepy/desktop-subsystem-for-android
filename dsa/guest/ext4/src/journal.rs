//! An ext4 journal replayed as the kernel's recovery (jbd2) replays it, without writing the disk.
//!
//! A file system that was not unmounted keeps the last changes to its metadata in its journal
//! only. [`replay`] reads the journal from where its superblock says the log starts, as the
//! kernel does: one transaction after another while each block carries the journal's magic
//! number and the next sequence number, a transaction counting only once its commit block is
//! there (and, with the journal's checksums, every checksum holds). Blocks a later transaction
//! revoked are left out. What it finds is where the newest copy of each block is in the journal:
//! a reader takes those blocks from there ([`Replay::block`]), and the disk is never written.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};

use crate::files::{extent_tree, extents, inode_offset, Extent, Inode};
use crate::{
    crc32c, u32_at, Checksum, Group, Layout, ReadDevice, BG_BLOCK_UNINIT, DESC_CHECKSUM,
    SB_CHECKSUM, SUPERBLOCK_OFFSET,
};

/// The magic number a journal block starts with.
pub const JOURNAL_MAGIC: u32 = 0xC03B_3998;
const DESCRIPTOR: u32 = 1;
const COMMIT: u32 = 2;
const SUPERBLOCK_V1: u32 = 3;
const SUPERBLOCK_V2: u32 = 4;
const REVOKE: u32 = 5;
const FEATURE_64BIT: u32 = 0x2;
const FEATURE_CSUM_V2: u32 = 0x8;
const FEATURE_CSUM_V3: u32 = 0x10;
const FEATURE_FAST_COMMIT: u32 = 0x20;
/// The fast commit blocks a journal has when its superblock names no number.
const DEFAULT_FAST_COMMIT_BLOCKS: u64 = 256;
const TAG_ESCAPE: u32 = 0x1;
const TAG_SAME_UUID: u32 = 0x2;
const TAG_LAST: u32 = 0x8;
/// The journal superblock's size, which its checksum covers.
const JOURNAL_SUPERBLOCK_BYTES: usize = 1024;
/// Where the journal superblock keeps its checksum.
const JOURNAL_SB_CHECKSUM: usize = 0xFC;
/// ext4's `INCOMPAT_RECOVER`: the journal has to be replayed.
pub const INCOMPAT_RECOVER: u32 = 0x0004;
/// ext4's `RO_COMPAT_METADATA_CSUM`.
const METADATA_CSUM: u32 = 0x0400;

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn be16(b: &[u8], at: usize) -> u32 {
    u32::from(u16::from_be_bytes([b[at], b[at + 1]]))
}

/// Whether the file system whose superblock is `sb` has a journal to replay.
pub fn needs_replay(sb: &[u8]) -> bool {
    u32_at(sb, 0x60) & INCOMPAT_RECOVER != 0
}

/// The superblock `sb` as it is once its journal was replayed: without `INCOMPAT_RECOVER`, its
/// checksum made again when it has one.
pub fn mark_replayed(sb: &mut [u8]) {
    let incompat = u32_at(sb, 0x60) & !INCOMPAT_RECOVER;
    sb[0x60..0x64].copy_from_slice(&incompat.to_le_bytes());
    if u32_at(sb, 0x64) & METADATA_CSUM != 0 {
        let sum = crc32c(!0, &sb[..SB_CHECKSUM]);
        sb[SB_CHECKSUM..SB_CHECKSUM + 4].copy_from_slice(&sum.to_le_bytes());
    }
}

/// What a journal's replay leaves: the blocks the journal holds the newest copy of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replay {
    /// For each block of the file system: the offset of its copy on the device, and whether
    /// its first four bytes were escaped (they are the journal's magic number then).
    blocks: HashMap<u64, (u64, bool)>,
    /// Where the journal's superblock is on the device.
    superblock: u64,
    /// The sequence number the journal goes on from.
    next_sequence: u32,
    /// The transactions replayed.
    pub transactions: u32,
}

impl Replay {
    /// Where the newest copy of the file system's block `block` is, if the journal holds one:
    /// its offset on the device and whether its first four bytes are to be put back
    /// ([`Replay::restore`]).
    pub fn block(&self, block: u64) -> Option<(u64, bool)> {
        self.blocks.get(&block).copied()
    }

    /// The blocks the journal holds copies of.
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Puts back the first four bytes of a block the journal escaped.
    pub fn restore(bytes: &mut [u8]) {
        bytes[..4].copy_from_slice(&JOURNAL_MAGIC.to_be_bytes());
    }

    /// Where the journal's superblock is on the device.
    pub fn superblock_offset(&self) -> u64 {
        self.superblock
    }

    /// The journal superblock `jsb` as the kernel leaves it after a replay: no log to replay,
    /// the next transaction numbered after the last one replayed, its checksum made again.
    pub fn clean_superblock(&self, jsb: &mut [u8]) {
        jsb[0x18..0x1C].copy_from_slice(&self.next_sequence.to_be_bytes());
        jsb[0x1C..0x20].copy_from_slice(&0u32.to_be_bytes());
        if be32(jsb, 4) == SUPERBLOCK_V2
            && be32(jsb, 0x28) & (FEATURE_CSUM_V2 | FEATURE_CSUM_V3) != 0
        {
            jsb[JOURNAL_SB_CHECKSUM..JOURNAL_SB_CHECKSUM + 4].fill(0);
            let sum = crc32c(!0, &jsb[..JOURNAL_SUPERBLOCK_BYTES]);
            jsb[JOURNAL_SB_CHECKSUM..JOURNAL_SB_CHECKSUM + 4].copy_from_slice(&sum.to_be_bytes());
        }
    }
}

/// One committed transaction: the blocks it wrote (the file system's block, where its copy is
/// in the log, escaped, the checksum held) and those it revoked.
struct Transaction {
    sequence: u32,
    writes: Vec<(u64, u64, bool, bool)>,
}

/// Whether `a` comes after `b`, as transaction numbers wrap.
fn after(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// Replays the journal of the file system whose superblock is `sb`, with its group
/// descriptors `groups`, on the device read with `read`.
pub fn replay(
    layout: &Layout,
    sb: &[u8],
    groups: &[Group],
    read: &mut ReadDevice,
) -> Result<Replay, String> {
    let bs = layout.block_bytes;
    let number = u64::from(u32_at(sb, 0xE0));
    if number == 0 {
        return Err("its journal is on another device".into());
    }
    let mut raw = vec![0u8; layout.inode_bytes as usize];
    read(inode_offset(layout, groups, number)?, &mut raw)
        .map_err(|e| format!("the journal's inode could not be read: {e}"))?;
    let map = extents(layout, Inode(&raw), read).map_err(|why| format!("the journal: {why}"))?;
    // Where the journal's block `n` is on the device.
    let place = |n: u64| -> Result<u64, String> {
        let at = map.partition_point(|e: &Extent| e.logical + e.len <= n);
        match map.get(at) {
            Some(e) if e.logical <= n => Ok((e.start + n - e.logical) * bs),
            _ => Err(format!("the journal has no block {n}")),
        }
    };
    let mut jsb = vec![0u8; bs as usize];
    let superblock = place(0)?;
    read(superblock, &mut jsb).map_err(|e| format!("the journal could not be read: {e}"))?;
    let kind = be32(&jsb, 4);
    if be32(&jsb, 0) != JOURNAL_MAGIC || !matches!(kind, SUPERBLOCK_V1 | SUPERBLOCK_V2) {
        return Err("the journal has no superblock".into());
    }
    if u64::from(be32(&jsb, 0xC)) != bs {
        return Err("the journal's blocks are not the file system's".into());
    }
    let (maxlen, first) = (u64::from(be32(&jsb, 0x10)), u64::from(be32(&jsb, 0x14)));
    let (mut sequence, start) = (be32(&jsb, 0x18), u64::from(be32(&jsb, 0x1C)));
    let incompat = if kind == SUPERBLOCK_V2 {
        be32(&jsb, 0x28)
    } else {
        0
    };
    let mut last = maxlen;
    if incompat & FEATURE_FAST_COMMIT != 0 {
        let fast = match u64::from(be32(&jsb, 0x54)) {
            0 => DEFAULT_FAST_COMMIT_BLOCKS,
            n => n,
        };
        last = maxlen.saturating_sub(fast);
    }
    if first == 0 || first >= last || maxlen > map.last().map_or(0, |e| e.logical + e.len) {
        return Err("the journal's superblock does not fit the journal".into());
    }
    let mut replayed = Replay {
        blocks: HashMap::new(),
        superblock,
        next_sequence: sequence,
        transactions: 0,
    };
    if start == 0 {
        // Nothing was left in the log.
        return Ok(replayed);
    }
    if start < first || start >= last {
        return Err("the journal's log starts outside it".into());
    }
    if incompat & FEATURE_FAST_COMMIT != 0 {
        // A fast commit is replayed by ext4 itself, from what it knows of its inodes.
        return Err("its journal keeps fast commits, which only the guest's kernel replays".into());
    }
    let v3 = incompat & FEATURE_CSUM_V3 != 0;
    let checked = incompat & (FEATURE_CSUM_V2 | FEATURE_CSUM_V3) != 0;
    let wide = incompat & FEATURE_64BIT != 0;
    let seed = crc32c(!0, &jsb[0x30..0x40]);
    let tag_bytes = if v3 {
        16
    } else if wide {
        12
    } else {
        8
    };
    let next = |b: u64| if b + 1 >= last { first } else { b + 1 };
    // The checksum of a block whose own checksum is the four bytes at `at`, taken as zeros.
    let block_sum = |block: &[u8], at: usize| {
        let c = crc32c(seed, &block[..at]);
        let c = crc32c(c, &[0; 4]);
        crc32c(c, &block[at + 4..])
    };

    let mut block = vec![0u8; bs as usize];
    let mut done: Vec<Transaction> = Vec::new();
    let mut revoked: HashMap<u64, u32> = HashMap::new();
    let mut writes: Vec<(u64, u64, bool, bool)> = Vec::new();
    let mut revokes: Vec<u64> = Vec::new();
    let mut b = start;
    // The log holds at most every block of the journal once.
    let mut budget = last - first;
    'log: while budget > 0 {
        budget -= 1;
        read(place(b)?, &mut block).map_err(|e| format!("the journal could not be read: {e}"))?;
        if be32(&block, 0) != JOURNAL_MAGIC || be32(&block, 8) != sequence {
            break;
        }
        match be32(&block, 4) {
            DESCRIPTOR => {
                let end = bs as usize - if checked { 4 } else { 0 };
                if checked && block_sum(&block, end) != be32(&block, end) {
                    break;
                }
                let mut at = 12;
                let mut data = b;
                while at + tag_bytes <= end {
                    let low = u64::from(be32(&block, at));
                    let (flags, sum) = if v3 {
                        (be32(&block, at + 4), be32(&block, at + 12))
                    } else {
                        (be16(&block, at + 6), be16(&block, at + 4))
                    };
                    let high = if wide {
                        u64::from(be32(&block, at + 8))
                    } else {
                        0
                    };
                    data = next(data);
                    if budget == 0 {
                        break 'log;
                    }
                    budget -= 1;
                    let mut ok = true;
                    if checked {
                        let mut copy = vec![0u8; bs as usize];
                        read(place(data)?, &mut copy)
                            .map_err(|e| format!("the journal could not be read: {e}"))?;
                        let c = crc32c(crc32c(seed, &sequence.to_be_bytes()), &copy);
                        ok = if v3 { c == sum } else { c & 0xFFFF == sum };
                    }
                    writes.push((low | high << 32, place(data)?, flags & TAG_ESCAPE != 0, ok));
                    at += tag_bytes;
                    if flags & TAG_SAME_UUID == 0 {
                        at += 16;
                    }
                    if flags & TAG_LAST != 0 {
                        break;
                    }
                }
                b = next(data);
            }
            COMMIT => {
                if checked && block_sum(&block, 16) != be32(&block, 16) {
                    break;
                }
                for record in revokes.drain(..) {
                    let seen = revoked.entry(record).or_insert(sequence);
                    if after(sequence, *seen) {
                        *seen = sequence;
                    }
                }
                done.push(Transaction {
                    sequence,
                    writes: std::mem::take(&mut writes),
                });
                sequence = sequence.wrapping_add(1);
                b = next(b);
            }
            REVOKE => {
                let end = bs as usize - if checked { 4 } else { 0 };
                if checked && block_sum(&block, end) != be32(&block, end) {
                    break;
                }
                let count = (be32(&block, 12) as usize).min(end);
                let size = if wide { 8 } else { 4 };
                let mut at = 16;
                while at + size <= count {
                    let record = if wide {
                        u64::from(be32(&block, at)) << 32 | u64::from(be32(&block, at + 4))
                    } else {
                        u64::from(be32(&block, at))
                    };
                    revokes.push(record);
                    at += size;
                }
                b = next(b);
            }
            _ => break,
        }
    }
    for t in &done {
        for &(target, copy, escaped, ok) in &t.writes {
            if !ok || target >= layout.blocks_count {
                continue;
            }
            if revoked.get(&target).is_some_and(|r| !after(t.sequence, *r)) {
                continue;
            }
            replayed.blocks.insert(target, (copy, escaped));
        }
    }
    replayed.transactions = done.len() as u32;
    // The kernel numbers the first transaction after a recovery one past the end it found.
    replayed.next_sequence = sequence.wrapping_add(1);
    Ok(replayed)
}

/// The fewest blocks the kernel's jbd2 takes a journal of, fast commit blocks not counted.
pub const MIN_JOURNAL_BLOCKS: u64 = 1024;
/// `COMPAT_HAS_JOURNAL`: the file system has a journal.
const COMPAT_HAS_JOURNAL: u32 = 0x0004;
/// `RO_COMPAT_HUGE_FILE`: `i_blocks` has 48 bits.
const RO_COMPAT_HUGE_FILE: u32 = 0x0008;
/// `i_flags`: `i_blocks` counts the file system's blocks, not 512-byte sectors.
const INODE_HUGE_FILE: u32 = 0x0004_0000;
/// `s_jnl_backup_type`: the superblock keeps a copy of the journal inode's blocks.
const JOURNAL_BACKUP_BLOCKS: u8 = 1;
/// The extents an inode holds in itself.
const ROOT_EXTENTS: usize = 4;
/// The bytes of an inode the first ext2 had, after which `i_extra_isize` counts.
const OLD_INODE_BYTES: usize = 128;

/// What shortening a journal changes ([`shorten`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortened {
    /// The journal's length before and after, in blocks.
    pub from: u64,
    pub to: u64,
    /// The file system's blocks it changes, by number, with what each holds now.
    pub blocks: BTreeMap<u64, Vec<u8>>,
    /// The blocks the journal gives back, `(first, count)`, in order: they are free now, and
    /// hold nothing anyone reads.
    pub freed: Vec<(u64, u64)>,
}

/// Shortens the journal of the file system whose superblock is `sb` and group descriptors
/// `table` (as [`crate::read_descriptors`] reads them), on the device read with `read`, to
/// `keep` blocks, as `tune2fs` would remove it and make one of that size: the journal inode
/// keeps its first `keep` blocks, and the rest, with the blocks of its extent tree it no longer
/// needs, are freed in their groups' bitmaps and counts. Every checksum it touches is made
/// again. With `replayed`, the file system is read as that replay of its journal leaves it, and
/// its superblock and the journal's are changed as the replay leaves them too. `None` when the
/// journal is no longer than `keep` blocks, or there is none. The device is never written: the
/// result says what to write.
pub fn shorten(
    layout: &Layout,
    sb: &[u8],
    table: &[u8],
    read: &mut ReadDevice,
    keep: u64,
    replayed: Option<&Replay>,
) -> Result<Option<Shortened>, String> {
    let bs = layout.block_bytes;
    let number = u64::from(u32_at(sb, 0xE0));
    if u32_at(sb, 0x5C) & COMPAT_HAS_JOURNAL == 0 || number == 0 {
        return Ok(None);
    }
    let groups: Vec<Group> = (0..layout.groups).map(|g| layout.group(table, g)).collect();
    let inode_at = inode_offset(layout, &groups, number)?;
    let mut raw = vec![0u8; layout.inode_bytes as usize];
    read(inode_at, &mut raw).map_err(|e| format!("the journal's inode could not be read: {e}"))?;
    let (map, nodes) =
        extent_tree(layout, Inode(&raw), read).map_err(|why| format!("the journal: {why}"))?;
    let from = Inode(&raw).size() / bs;
    if from <= keep {
        return Ok(None);
    }
    let first = map
        .first()
        .filter(|e| e.logical == 0)
        .ok_or("the journal has no first block")?;
    let jsb_block = first.start;
    let mut jsb = vec![0u8; bs as usize];
    read(jsb_block * bs, &mut jsb).map_err(|e| format!("the journal could not be read: {e}"))?;
    let kind = be32(&jsb, 4);
    if be32(&jsb, 0) != JOURNAL_MAGIC || !matches!(kind, SUPERBLOCK_V1 | SUPERBLOCK_V2) {
        return Err("the journal has no superblock".into());
    }
    if let Some(replayed) = replayed {
        replayed.clean_superblock(&mut jsb);
    }
    if be32(&jsb, 0x1C) != 0 {
        return Err("the journal holds a log the file system does not ask to replay".into());
    }
    let incompat = if kind == SUPERBLOCK_V2 {
        be32(&jsb, 0x28)
    } else {
        0
    };
    let fast = if incompat & FEATURE_FAST_COMMIT != 0 {
        match u64::from(be32(&jsb, 0x54)) {
            0 => DEFAULT_FAST_COMMIT_BLOCKS,
            n => n,
        }
    } else {
        0
    };
    if keep < MIN_JOURNAL_BLOCKS + fast || u64::from(be32(&jsb, 0x14)) >= keep - fast {
        return Err(format!(
            "a journal of {keep} blocks is shorter than its superblock and jbd2 allow"
        ));
    }

    // The blocks it keeps, which have to be the whole of its first `keep`.
    let mut kept: Vec<Extent> = Vec::new();
    let mut freed: Vec<(u64, u64)> = Vec::new();
    let mut reached = 0;
    for e in &map {
        if e.logical >= keep {
            freed.push((e.start, e.len));
            continue;
        }
        if e.logical != reached {
            return Err(format!("the journal has no block {reached}"));
        }
        let len = e.len.min(keep - e.logical);
        kept.push(Extent { len, ..*e });
        if len < e.len {
            freed.push((e.start + len, e.len - len));
        }
        reached = e.logical + len;
    }
    if reached != keep {
        return Err(format!("the journal has no block {reached}"));
    }
    // Its extents in the inode when they fit, or in one leaf block, the first of its tree's.
    let leaf_max = ((bs - 12) / 12) as usize;
    let leaf = if kept.len() <= ROOT_EXTENTS {
        None
    } else if kept.len() <= leaf_max {
        Some(nodes[0])
    } else {
        return Err("the journal's first blocks are in too many pieces".into());
    };
    for &node in &nodes {
        if Some(node) != leaf {
            freed.push((node, 1));
        }
    }
    freed.sort_unstable();
    let given: u64 = freed.iter().map(|f| f.1).sum();

    let mut blocks: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    let mut block = |blocks: &mut BTreeMap<u64, Vec<u8>>, n: u64| -> Result<(), String> {
        if let Entry::Vacant(place) = blocks.entry(n) {
            let mut bytes = vec![0u8; bs as usize];
            read(n * bs, &mut bytes).map_err(|e| format!("block {n} could not be read: {e}"))?;
            place.insert(bytes);
        }
        Ok(())
    };
    let seed = match layout.checksum {
        Checksum::Crc32c(seed) => Some(seed),
        _ => None,
    };
    let inode_seed = seed.map(|seed| {
        let c = crc32c(seed, &(number as u32).to_le_bytes());
        crc32c(c, &raw[0x64..0x68])
    });

    // The inode: its extents, its length and its blocks.
    let mut root = [0u8; 60];
    let entries = |node: &mut [u8], extents: &[Extent], most: usize, depth: u16| {
        node[0..2].copy_from_slice(&0xF30Au16.to_le_bytes());
        node[2..4].copy_from_slice(&(extents.len() as u16).to_le_bytes());
        node[4..6].copy_from_slice(&(most as u16).to_le_bytes());
        node[6..8].copy_from_slice(&depth.to_le_bytes());
        for (k, e) in extents.iter().enumerate() {
            let x = &mut node[12 + 12 * k..24 + 12 * k];
            x[0..4].copy_from_slice(&(e.logical as u32).to_le_bytes());
            let len = if e.written { e.len } else { e.len + 32768 };
            x[4..6].copy_from_slice(&(len as u16).to_le_bytes());
            x[6..8].copy_from_slice(&((e.start >> 32) as u16).to_le_bytes());
            x[8..12].copy_from_slice(&(e.start as u32).to_le_bytes());
        }
    };
    match leaf {
        None => entries(&mut root, &kept, ROOT_EXTENTS, 0),
        Some(leaf) => {
            block(&mut blocks, leaf)?;
            let node = blocks.get_mut(&leaf).expect("read above");
            node.fill(0);
            entries(node, &kept, leaf_max, 0);
            if let Some(seed) = inode_seed {
                let tail = 12 + 12 * leaf_max;
                let sum = crc32c(seed, &node[..tail]);
                node[tail..tail + 4].copy_from_slice(&sum.to_le_bytes());
            }
            entries(&mut root, &[], ROOT_EXTENTS, 1);
            root[2..4].copy_from_slice(&1u16.to_le_bytes());
            root[12..16].copy_from_slice(&0u32.to_le_bytes());
            root[16..20].copy_from_slice(&(leaf as u32).to_le_bytes());
            root[20..22].copy_from_slice(&((leaf >> 32) as u16).to_le_bytes());
        }
    }
    raw[0x28..0x64].copy_from_slice(&root);
    let bytes = keep * bs;
    raw[0x04..0x08].copy_from_slice(&(bytes as u32).to_le_bytes());
    raw[0x6C..0x70].copy_from_slice(&((bytes >> 32) as u32).to_le_bytes());
    let huge = u32_at(sb, 0x64) & RO_COMPAT_HUGE_FILE != 0;
    let units = u64::from(u32_at(&raw, 0x1C))
        | if huge {
            u64::from(u16::from_le_bytes([raw[0x74], raw[0x75]])) << 32
        } else {
            0
        };
    let per_block = if huge && u32_at(&raw, 0x20) & INODE_HUGE_FILE != 0 {
        1
    } else {
        bs / 512
    };
    let units = units
        .checked_sub(given * per_block)
        .ok_or("the journal's inode counts fewer blocks than it has")?;
    raw[0x1C..0x20].copy_from_slice(&(units as u32).to_le_bytes());
    if huge {
        raw[0x74..0x76].copy_from_slice(&((units >> 32) as u16).to_le_bytes());
    }
    if let Some(seed) = inode_seed {
        let size = raw.len();
        let high = size >= 0x84
            && OLD_INODE_BYTES + usize::from(u16::from_le_bytes([raw[0x80], raw[0x81]])) >= 0x84;
        raw[0x7C..0x7E].fill(0);
        if high {
            raw[0x82..0x84].fill(0);
        }
        let sum = crc32c(seed, &raw);
        raw[0x7C..0x7E].copy_from_slice(&(sum as u16).to_le_bytes());
        if high {
            raw[0x82..0x84].copy_from_slice(&((sum >> 16) as u16).to_le_bytes());
        }
    }
    block(&mut blocks, inode_at / bs)?;
    let place = (inode_at % bs) as usize;
    blocks.get_mut(&(inode_at / bs)).expect("read above")[place..place + raw.len()]
        .copy_from_slice(&raw);

    // The groups the freed blocks are in: their bitmaps, counts and checksums.
    let mut table = table.to_vec();
    let mut changed: Vec<u32> = Vec::new();
    for &(start, count) in &freed {
        for n in start..start + count {
            let index = n
                .checked_sub(layout.first_data_block)
                .ok_or_else(|| format!("block {n} of the journal is before the first group"))?;
            let g = (index / layout.blocks_per_group) as u32;
            let bit = (index % layout.blocks_per_group) as usize;
            let group = groups
                .get(g as usize)
                .ok_or_else(|| format!("block {n} of the journal is past the last group"))?;
            if group.flags & BG_BLOCK_UNINIT != 0 {
                return Err(format!(
                    "block {n} of the journal is in a group with no bitmap"
                ));
            }
            block(&mut blocks, group.block_bitmap)?;
            let bitmap = blocks.get_mut(&group.block_bitmap).expect("read above");
            if bitmap[bit / 8] & (1 << (bit % 8)) == 0 {
                return Err(format!("block {n} of the journal is marked free"));
            }
            bitmap[bit / 8] &= !(1 << (bit % 8));
            if !changed.contains(&g) {
                changed.push(g);
            }
            let d = &mut table[g as usize * layout.desc_bytes..][..layout.desc_bytes];
            let wide = layout.desc_bytes >= 64;
            let free = u32::from(u16::from_le_bytes([d[0x0C], d[0x0D]]))
                | if wide {
                    u32::from(u16::from_le_bytes([d[0x2C], d[0x2D]])) << 16
                } else {
                    0
                };
            if !wide && free >= u32::from(u16::MAX) {
                return Err(format!("group {g}'s free block count overflows 16 bits"));
            }
            let free = free
                .checked_add(1)
                .ok_or_else(|| format!("group {g}'s free block count overflows"))?;
            d[0x0C..0x0E].copy_from_slice(&(free as u16).to_le_bytes());
            if wide {
                d[0x2C..0x2E].copy_from_slice(&((free >> 16) as u16).to_le_bytes());
            }
        }
    }
    for &g in &changed {
        let group = groups[g as usize];
        let d = &mut table[g as usize * layout.desc_bytes..][..layout.desc_bytes];
        if let Some(seed) = seed {
            let bitmap = &blocks[&group.block_bitmap];
            let sum = crc32c(seed, &bitmap[..(layout.blocks_per_group / 8) as usize]);
            d[0x18..0x1A].copy_from_slice(&(sum as u16).to_le_bytes());
            if layout.desc_bytes >= 0x3C {
                d[0x38..0x3A].copy_from_slice(&((sum >> 16) as u16).to_le_bytes());
            }
        }
        let sum = layout.desc_checksum(d, g);
        d[DESC_CHECKSUM..DESC_CHECKSUM + 2].copy_from_slice(&sum.to_le_bytes());
        let n = u64::from(g) / layout.descs_per_block();
        let at = layout.desc_block_offset(n) / bs;
        // `table` holds only the descriptors there are, so the last block of the table is
        // shorter than a block: the rest of it stays as it is on the device.
        let start = (n * bs) as usize;
        let end = table.len().min(start + bs as usize);
        block(&mut blocks, at)?;
        blocks.get_mut(&at).expect("read above")[..end - start].copy_from_slice(&table[start..end]);
    }

    // The superblock: its free blocks, its copy of the journal inode's blocks, its checksum.
    let sb_block = SUPERBLOCK_OFFSET / bs;
    block(&mut blocks, sb_block)?;
    let place = (SUPERBLOCK_OFFSET % bs) as usize;
    let new_sb = &mut blocks.get_mut(&sb_block).expect("read above")[place..place + 1024];
    new_sb.copy_from_slice(&sb[..1024]);
    let wide = u32_at(sb, 0x60) & 0x80 != 0;
    let free = u64::from(u32_at(sb, 0x0C))
        | if wide {
            u64::from(u32_at(sb, 0x158)) << 32
        } else {
            0
        };
    let free = free + given;
    new_sb[0x0C..0x10].copy_from_slice(&(free as u32).to_le_bytes());
    if wide {
        new_sb[0x158..0x15C].copy_from_slice(&((free >> 32) as u32).to_le_bytes());
    }
    if new_sb[0xFD] == JOURNAL_BACKUP_BLOCKS {
        new_sb[0x10C..0x148].copy_from_slice(&root);
        new_sb[0x148..0x14C].copy_from_slice(&((bytes >> 32) as u32).to_le_bytes());
        new_sb[0x14C..0x150].copy_from_slice(&(bytes as u32).to_le_bytes());
    }
    // Without a journal to replay any more, and its checksum made again.
    mark_replayed(new_sb);

    // The journal's superblock: its length.
    jsb[0x10..0x14].copy_from_slice(&(keep as u32).to_be_bytes());
    if kind == SUPERBLOCK_V2 && incompat & (FEATURE_CSUM_V2 | FEATURE_CSUM_V3) != 0 {
        jsb[JOURNAL_SB_CHECKSUM..JOURNAL_SB_CHECKSUM + 4].fill(0);
        let sum = crc32c(!0, &jsb[..JOURNAL_SUPERBLOCK_BYTES]);
        jsb[JOURNAL_SB_CHECKSUM..JOURNAL_SB_CHECKSUM + 4].copy_from_slice(&sum.to_be_bytes());
    }
    blocks.insert(jsb_block, jsb);

    let mut joined: Vec<(u64, u64)> = Vec::with_capacity(freed.len());
    for (start, count) in freed {
        match joined.last_mut() {
            Some(last) if last.0 + last.1 == start => last.1 += count,
            _ => joined.push((start, count)),
        }
    }
    Ok(Some(Shortened {
        from,
        to: keep,
        blocks,
        freed: joined,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Group, Layout, SUPERBLOCK_BYTES};

    #[test]
    fn replay_csum_v2_parses_multiple_8_byte_tags_without_drift() {
        let bs = 4096usize;
        let mut sb = [0u8; SUPERBLOCK_BYTES];
        sb[0x38..0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
        sb[0x18..0x1C].copy_from_slice(&2u32.to_le_bytes()); // 4096-byte blocks
        sb[0x04..0x08].copy_from_slice(&16u32.to_le_bytes()); // blocks_count
        sb[0x20..0x24].copy_from_slice(&16u32.to_le_bytes()); // blocks_per_group
        sb[0x28..0x2C].copy_from_slice(&16u32.to_le_bytes()); // inodes_per_group
        sb[0x4C..0x50].copy_from_slice(&1u32.to_le_bytes()); // rev 1
        sb[0x58..0x5A].copy_from_slice(&256u16.to_le_bytes()); // inode_bytes
        sb[0xE0..0xE4].copy_from_slice(&8u32.to_le_bytes()); // journal inode 8
        let layout = Layout::parse(&sb).expect("valid superblock");
        let groups = [Group {
            flags: 0,
            itable_unused: 0,
            inode_table: 1,
            block_bitmap: 0,
            inode_bitmap: 0,
            free_blocks: 0,
            free_inodes: 0,
            block_bitmap_checksum: 0,
            inode_bitmap_checksum: 0,
        }];

        // Blocks: 0=unused, 1=inode table, 2=journal sb, 3=descriptor, 4=data0, 5=data1, 6=commit
        let mut disk = vec![0u8; bs * 16];

        // Journal inode (inode 8) at block 1, offset 7 * 256, extent covering blocks 2..7 (5 blocks).
        let inode_off = bs + 7 * 256;
        disk[inode_off + 0x04..inode_off + 0x08].copy_from_slice(&((5 * bs) as u32).to_le_bytes());
        disk[inode_off + 0x20..inode_off + 0x24].copy_from_slice(&0x0008_0000u32.to_le_bytes());
        let eh = inode_off + 0x28;
        disk[eh..eh + 2].copy_from_slice(&0xF30Au16.to_le_bytes());
        disk[eh + 2..eh + 4].copy_from_slice(&1u16.to_le_bytes());
        disk[eh + 4..eh + 6].copy_from_slice(&4u16.to_le_bytes());
        disk[eh + 6..eh + 8].copy_from_slice(&0u16.to_le_bytes());
        let ee = eh + 12;
        disk[ee..ee + 4].copy_from_slice(&0u32.to_le_bytes());
        disk[ee + 4..ee + 6].copy_from_slice(&5u16.to_le_bytes());
        disk[ee + 8..ee + 12].copy_from_slice(&2u32.to_le_bytes());

        // Journal superblock at block 2 with SUPERBLOCK_V2 + FEATURE_CSUM_V2 (32-bit tags = 8 bytes).
        let uuid = [0x42u8; 16];
        let seed = crc32c(!0, &uuid);
        let jsb_off = 2 * bs;
        let jsb = &mut disk[jsb_off..jsb_off + bs];
        jsb[0..4].copy_from_slice(&JOURNAL_MAGIC.to_be_bytes());
        jsb[4..8].copy_from_slice(&SUPERBLOCK_V2.to_be_bytes());
        jsb[0x0C..0x10].copy_from_slice(&(bs as u32).to_be_bytes());
        jsb[0x10..0x14].copy_from_slice(&5u32.to_be_bytes());
        jsb[0x14..0x18].copy_from_slice(&1u32.to_be_bytes());
        jsb[0x18..0x1C].copy_from_slice(&1u32.to_be_bytes());
        jsb[0x1C..0x20].copy_from_slice(&1u32.to_be_bytes());
        jsb[0x28..0x2C].copy_from_slice(&FEATURE_CSUM_V2.to_be_bytes());
        jsb[0x30..0x40].copy_from_slice(&uuid);

        // Data blocks 4 and 5 (journal logical blocks 2 and 3) targeting fs blocks 10 and 11.
        let mut data0 = vec![0xAAu8; bs];
        data0[0] = 0x11;
        let mut data1 = vec![0xBBu8; bs];
        data1[0] = 0x22;
        disk[4 * bs..5 * bs].copy_from_slice(&data0);
        disk[5 * bs..6 * bs].copy_from_slice(&data1);

        let seq: u32 = 1;
        let sum0 = (crc32c(crc32c(seed, &seq.to_be_bytes()), &data0) & 0xFFFF) as u16;
        let sum1 = (crc32c(crc32c(seed, &seq.to_be_bytes()), &data1) & 0xFFFF) as u16;

        // Descriptor block at block 3 (journal logical block 1) with two 8-byte tags.
        let desc_off = 3 * bs;
        let desc = &mut disk[desc_off..desc_off + bs];
        desc[0..4].copy_from_slice(&JOURNAL_MAGIC.to_be_bytes());
        desc[4..8].copy_from_slice(&DESCRIPTOR.to_be_bytes());
        desc[8..12].copy_from_slice(&seq.to_be_bytes());
        // Tag 0 at offset 12: target block 10, SAME_UUID
        desc[12..16].copy_from_slice(&10u32.to_be_bytes());
        desc[16..18].copy_from_slice(&sum0.to_be_bytes());
        desc[18..20].copy_from_slice(&(TAG_SAME_UUID as u16).to_be_bytes());
        // Tag 1 at offset 20 (12 + 8): target block 11, SAME_UUID | LAST
        desc[20..24].copy_from_slice(&11u32.to_be_bytes());
        desc[24..26].copy_from_slice(&sum1.to_be_bytes());
        desc[26..28].copy_from_slice(&((TAG_SAME_UUID | TAG_LAST) as u16).to_be_bytes());
        let tail = bs - 4;
        let desc_sum = crc32c(crc32c(crc32c(seed, &desc[..tail]), &[0; 4]), &[]);
        desc[tail..bs].copy_from_slice(&desc_sum.to_be_bytes());

        // Commit block at block 6 (journal logical block 4).
        let commit_off = 6 * bs;
        let commit = &mut disk[commit_off..commit_off + bs];
        commit[0..4].copy_from_slice(&JOURNAL_MAGIC.to_be_bytes());
        commit[4..8].copy_from_slice(&COMMIT.to_be_bytes());
        commit[8..12].copy_from_slice(&seq.to_be_bytes());
        let commit_sum = crc32c(crc32c(crc32c(seed, &commit[..16]), &[0; 4]), &commit[20..]);
        commit[16..20].copy_from_slice(&commit_sum.to_be_bytes());

        let mut reader = |offset: u64, buf: &mut [u8]| -> std::io::Result<()> {
            let at = offset as usize;
            buf.copy_from_slice(&disk[at..at + buf.len()]);
            Ok(())
        };
        let replayed = replay(&layout, &sb, &groups, &mut reader).expect("replay csum_v2");
        assert_eq!(replayed.transactions, 1);
        assert_eq!(replayed.blocks.get(&10), Some(&(4 * bs as u64, false)));
        assert_eq!(replayed.blocks.get(&11), Some(&(5 * bs as u64, false)));
    }
}
