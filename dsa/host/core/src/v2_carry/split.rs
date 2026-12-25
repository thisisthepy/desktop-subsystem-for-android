//! The VM's `/data` split as the kernel keeps it: what each file holds in a host file of its own,
//! numbered after the file's inode, and everything else in the ext4.
//!
//! 2.0's kernel keeps `/data` (its `hosted_data` file system) as an ext4 for
//! the names, owners, modes, labels and lengths of the files, and a folder of the host for what
//! regular files hold: the file with inode number `n` is `<contents>/<n / 4096>/<n>`, both in
//! lowercase hexadecimal. The host file holds the bytes as ext4 puts them on its disk, encrypted
//! with the file's own key when the file is, so the VM's blocks go there as they are, in the
//! order of the file: nothing is decrypted, and no key is needed. fs-verity's tree and
//! descriptor follow the end of the file there, as in ext4, and an extended attribute of the
//! file says where the descriptor is ([`VERITY_ATTRIBUTE`]), since ext4 no longer has it. ext4 keeps the room of each file's
//! blocks (quotas count them), so its extents stay; the blocks themselves are left out of the
//! kernel's disk, where they read as zeros and take no room.
//!
//! A VM that ended uncleanly leaves the last changes to the ext4 in its journal: it is replayed
//! first ([`dsa_ext4::journal`]), from where it is, and the kernel's disk gets the ext4 as the
//! replay leaves it, its journal empty.
//!
//! The journal keeps at most the length a new `/data` is made with
//! ([`super::DATA_JOURNAL_BYTES`]): the ext4 holds only names and attributes now,
//! and jbd2 writes its log round the whole journal, so a journal the VM's format sized after a
//! large volume would come to take that much of the host's disk. A longer one is shortened
//! ([`journal::shorten`]) and the blocks it gives back are left out of the kernel's disk.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use dsa_ext4::files::{self, Inode, INODE_EA, INODE_INLINE, INODE_VERITY, TYPE_FILE};
use dsa_ext4::journal::{self, Replay, Shortened};
use dsa_ext4::verity::{self, Attribute};
use dsa_ext4::{read_descriptors, read_superblock, u32_at, Checksum, Group, Layout};

use crate::disk::gpt::Partition;
use crate::vhdx::{ReadAt, VirtualDisk};

/// `bg_flags`: the group's inodes were never used.
const BG_INODE_UNINIT: u16 = 0x0001;
/// The superblock's fields that name inodes the file system keeps for itself: the journal, the
/// quota files and the orphan file. Their blocks stay in the ext4.
const OWN_INODES: [usize; 5] = [0xE0, 0x240, 0x244, 0x26C, 0x280];
/// The attribute in which the kernel's `/data` keeps where a file's fs-verity descriptor is, as
/// ext4 names it (its number for `trusted.`, and the rest): the descriptor's offset in the host
/// file (8 bytes), its length (4) and four zeros, little endian.
const VERITY_PREFIX: u8 = 4;
const VERITY_ATTRIBUTE: &[u8] = b"dsx.verity";
/// How much is read at a time.
const CHUNK: usize = 1 << 20;

/// The host file of inode number `number` in the folder `contents`, as the kernel names it.
pub fn content_file(contents: &Path, number: u64) -> PathBuf {
    contents
        .join(format!("{:x}", number >> 12))
        .join(format!("{number:x}"))
}

/// What splitting the VM's `/data` found and did.
pub(super) struct Split {
    pub block_bytes: u64,
    /// The journal's replay, when the VM left one to do.
    pub replay: Option<Replay>,
    /// The blocks the kernel's disk leaves out, `(first, count)`, in order, none touching
    /// another: those whose bytes went to host files, and those a shortened journal gave back.
    pub content: Vec<(u64, u64)>,
    /// The journal shortened.
    pub journal: Option<Shortened>,
    /// The blocks of the ext4 that the split changes, with what each holds then.
    pub blocks: BTreeMap<u64, Vec<u8>>,
    /// The files carried, and the bytes their host files hold.
    pub files: u64,
    pub bytes: u64,
}

/// Reads `buf` at `offset` of the partition at `base` of `len` bytes, as the journal's replay
/// leaves it.
fn read_view<F: Read + Seek>(
    disk: &mut VirtualDisk<F>,
    base: u64,
    len: u64,
    replay: Option<&Replay>,
    block_bytes: u64,
    offset: u64,
    buf: &mut [u8],
) -> io::Result<()> {
    if offset
        .checked_add(buf.len() as u64)
        .is_none_or(|end| end > len)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a read past the end of the userdata partition",
        ));
    }
    let Some(replay) = replay.filter(|r| !r.is_empty()) else {
        return disk.read_exact_at(base + offset, buf);
    };
    let mut done = 0;
    let mut copy = Vec::new();
    while done < buf.len() {
        let at = offset + done as u64;
        let within = (at % block_bytes) as usize;
        let n = (block_bytes as usize - within).min(buf.len() - done);
        match replay.block(at / block_bytes) {
            Some((from, escaped)) => {
                copy.resize(block_bytes as usize, 0);
                disk.read_exact_at(base + from, &mut copy)?;
                if escaped {
                    Replay::restore(&mut copy);
                }
                buf[done..done + n].copy_from_slice(&copy[within..within + n]);
            }
            None => disk.read_exact_at(base + at, &mut buf[done..done + n])?,
        }
        done += n;
    }
    Ok(())
}

/// Puts what `blocks` (of `bs` bytes) hold into `buf`, which was read at `offset`.
fn put_blocks(blocks: &BTreeMap<u64, Vec<u8>>, bs: u64, offset: u64, buf: &mut [u8]) {
    let end = offset + buf.len() as u64;
    for (&block, new) in blocks.range(offset / bs..end.div_ceil(bs)) {
        let (from, to) = ((block * bs).max(offset), ((block + 1) * bs).min(end));
        buf[(from - offset) as usize..(to - offset) as usize]
            .copy_from_slice(&new[(from - block * bs) as usize..(to - block * bs) as usize]);
    }
}

/// Splits the ext4 in the VM disk's `part`: writes the host file of every regular file in
/// `contents` and says which blocks those were, and shortens its journal to `journal_bytes`
/// when it is longer. The host files are flushed to the host's disk.
pub(super) fn split<F: Read + Seek>(
    disk: &mut VirtualDisk<F>,
    part: &Partition,
    contents: &Path,
    journal_bytes: u64,
) -> Result<Split, String> {
    let (base, len) = (part.start, part.len);
    let bad = |why: String| format!("the userdata partition's ext4: {why}");
    // The superblock and descriptors as the disk has them: enough to find the journal.
    let (layout, sb, groups) = {
        let mut raw =
            |offset: u64, buf: &mut [u8]| read_view(disk, base, len, None, 1, offset, buf);
        let sb = read_superblock(&mut raw).map_err(bad)?;
        let layout = Layout::parse(&sb).map_err(bad)?;
        layout.check_within(&sb, len).map_err(bad)?;
        let table = read_descriptors(&layout, &mut raw).map_err(bad)?;
        let groups: Vec<Group> = (0..layout.groups)
            .map(|g| layout.group(&table, g))
            .collect();
        (layout, sb, groups)
    };
    let replay = if journal::needs_replay(&sb) {
        let mut raw =
            |offset: u64, buf: &mut [u8]| read_view(disk, base, len, None, 1, offset, buf);
        Some(journal::replay(&layout, &sb, &groups, &mut raw).map_err(bad)?)
    } else {
        None
    };
    let bs = layout.block_bytes;
    let mut view =
        |offset: u64, buf: &mut [u8]| read_view(disk, base, len, replay.as_ref(), bs, offset, buf);
    // The same again, as the replay leaves them.
    let sb = read_superblock(&mut view).map_err(bad)?;
    let layout = Layout::parse(&sb).map_err(bad)?;
    layout.check_within(&sb, len).map_err(bad)?;
    let table = read_descriptors(&layout, &mut view).map_err(bad)?;
    let groups: Vec<Group> = (0..layout.groups)
        .map(|g| layout.group(&table, g))
        .collect();
    let shortened = journal::shorten(
        &layout,
        &sb,
        &table,
        &mut view,
        journal_bytes / bs,
        replay.as_ref(),
    )
    .map_err(bad)?;

    let first_inode = if u32_at(&sb, 0x4C) == 0 {
        11
    } else {
        u64::from(u32_at(&sb, 0x54))
    };
    let own: HashSet<u64> = OWN_INODES
        .iter()
        .map(|&at| u64::from(u32_at(&sb, at)))
        .filter(|&n| n != 0)
        .collect();
    let size = layout.inode_bytes as usize;
    let per_group = layout.inodes_per_group;
    let mut bitmap = vec![0u8; bs as usize];
    let mut part_buf = vec![0u8; CHUNK.max(size)];
    let mut buf = vec![0u8; CHUNK];
    let mut made: HashSet<u64> = HashSet::new();
    let mut found = Split {
        block_bytes: bs,
        replay: None,
        content: shortened
            .as_ref()
            .map_or_else(Vec::new, |s| s.freed.clone()),
        journal: None,
        blocks: shortened
            .as_ref()
            .map_or_else(BTreeMap::new, |s| s.blocks.clone()),
        files: 0,
        bytes: 0,
    };
    for (g, group) in groups.iter().enumerate() {
        if group.flags & BG_INODE_UNINIT != 0 {
            continue;
        }
        view(group.inode_bitmap * bs, &mut bitmap)
            .map_err(|e| bad(format!("group {g}'s inode bitmap could not be read: {e}")))?;
        let used = match layout.checksum {
            Checksum::None => per_group,
            _ => per_group.saturating_sub(group.itable_unused),
        };
        let per_part = (part_buf.len() / size) as u64;
        let mut first = 0;
        while first < used {
            let some = (used - first).min(per_part);
            let bytes = &mut part_buf[..some as usize * size];
            view(group.inode_table * bs + first * layout.inode_bytes, bytes)
                .map_err(|e| bad(format!("group {g}'s inodes could not be read: {e}")))?;
            for (i, raw) in bytes.chunks_exact(size).enumerate() {
                let at = first + i as u64;
                let number = g as u64 * per_group + at + 1;
                if bitmap[(at / 8) as usize] & (1 << (at % 8)) == 0
                    || number < first_inode
                    || own.contains(&number)
                {
                    continue;
                }
                let inode = Inode(raw);
                if inode.kind() != TYPE_FILE || inode.links() == 0 || inode.flags() & INODE_EA != 0
                {
                    continue;
                }
                if inode.flags() & INODE_INLINE != 0 {
                    return Err(bad(format!(
                        "file {number} keeps its bytes in its inode, which the kernel's /data \
                         cannot read"
                    )));
                }
                let extents = files::extents(&layout, inode, &mut view)
                    .map_err(|why| bad(format!("file {number}: {why}")))?;
                let written = || extents.iter().filter(|e| e.written);
                // What the host file holds: the file's blocks, and with fs-verity its tree and
                // descriptor after them, which end with the last block written.
                let end = if inode.flags() & INODE_VERITY != 0 {
                    written()
                        .map(|e| (e.logical + e.len) * bs)
                        .max()
                        .unwrap_or(0)
                } else {
                    inode.size().next_multiple_of(bs)
                };
                if inode.flags() & INODE_VERITY != 0 {
                    // As the changes before it leave the ext4: files share blocks of inodes, and
                    // can share one of attributes.
                    let mut now = |offset: u64, buf: &mut [u8]| {
                        view(offset, buf)?;
                        put_blocks(&found.blocks, bs, offset, buf);
                        Ok(())
                    };
                    let why = |why: String| bad(format!("file {number}: {why}"));
                    let place =
                        verity::descriptor(&layout, inode, &extents, &mut now).map_err(why)?;
                    let mut value = [0u8; 16];
                    value[..8].copy_from_slice(&place.at.to_le_bytes());
                    value[8..12].copy_from_slice(&place.bytes.to_le_bytes());
                    let attribute = Attribute {
                        prefix: VERITY_PREFIX,
                        name: VERITY_ATTRIBUTE,
                        value: &value,
                    };
                    let changed = verity::say_where(&layout, number, raw, attribute, &mut now)
                        .map_err(why)?;
                    let table = group.inode_table * bs + at * layout.inode_bytes;
                    let mut block = vec![0u8; bs as usize];
                    now(table / bs * bs, &mut block).map_err(|e| {
                        bad(format!("file {number}'s inode could not be read: {e}"))
                    })?;
                    let place = (table % bs) as usize;
                    block[place..place + size].copy_from_slice(&changed.inode);
                    found.blocks.insert(table / bs, block);
                    found.blocks.extend(changed.blocks);
                    for e in &changed.extents {
                        found.content.push((e.start, e.len));
                    }
                } else {
                    for e in written() {
                        found.content.push((e.start, e.len));
                    }
                }
                if end == 0 || written().next().is_none() {
                    continue;
                }
                let path = content_file(contents, number);
                if made.insert(number >> 12) {
                    let folder = path.parent().unwrap_or(contents);
                    fs::create_dir_all(folder)
                        .map_err(|why| format!("creating {}: {why}", folder.display()))?;
                }
                let write = |why: io::Error| format!("writing {}: {why}", path.display());
                let mut file = File::create(&path).map_err(write)?;
                for e in written() {
                    let mut pos = e.logical * bs;
                    let stop = ((e.logical + e.len) * bs).min(end);
                    let mut from = e.start * bs;
                    while pos < stop {
                        let n = ((stop - pos) as usize).min(buf.len());
                        view(from, &mut buf[..n])
                            .map_err(|e| bad(format!("file {number} could not be read: {e}")))?;
                        file.seek(SeekFrom::Start(pos)).map_err(write)?;
                        file.write_all(&buf[..n]).map_err(write)?;
                        found.bytes += n as u64;
                        pos += n as u64;
                        from += n as u64;
                    }
                }
                file.set_len(end).map_err(write)?;
                file.sync_all().map_err(write)?;
                found.files += 1;
            }
            first += some;
        }
    }
    found.content.sort_unstable();
    let mut joined: Vec<(u64, u64)> = Vec::with_capacity(found.content.len());
    for (start, count) in found.content.drain(..) {
        match joined.last_mut() {
            Some(last) if last.0 + last.1 >= start => {
                last.1 = last.1.max(start + count - last.0);
            }
            _ => joined.push((start, count)),
        }
    }
    found.content = joined;
    found.replay = replay;
    found.journal = shortened;
    Ok(found)
}

/// Makes a chunk of the userdata partition at `at` what the kernel's disk holds there: the
/// journal's newest copies in place, the superblock and the journal marked replayed, the blocks
/// the split changes, and the blocks of files' bytes and those the journal gave back
/// left out (zeros). `cursor` follows the content blocks as the chunks go on.
pub(super) fn fix_chunk<F: Read + Seek>(
    found: &Split,
    cursor: &mut usize,
    disk: &mut VirtualDisk<F>,
    base: u64,
    at: u64,
    bytes: &mut [u8],
) -> io::Result<()> {
    let bs = found.block_bytes;
    let end = at + bytes.len() as u64;
    if let Some(replay) = &found.replay {
        let mut copy = vec![0u8; bs as usize];
        for block in at / bs..end.div_ceil(bs) {
            if let Some((from, escaped)) = replay.block(block) {
                disk.read_exact_at(base + from, &mut copy)?;
                if escaped {
                    Replay::restore(&mut copy);
                }
                let place = (block * bs - at) as usize;
                let n = (bs as usize).min(bytes.len() - place);
                bytes[place..place + n].copy_from_slice(&copy[..n]);
            }
        }
        let sb = dsa_ext4::SUPERBLOCK_OFFSET;
        if (at..end).contains(&sb) && sb + dsa_ext4::SUPERBLOCK_BYTES as u64 <= end {
            let place = (sb - at) as usize;
            journal::mark_replayed(&mut bytes[place..place + dsa_ext4::SUPERBLOCK_BYTES]);
        }
        let jsb = replay.superblock_offset();
        if (at..end).contains(&jsb) && jsb + bs <= end {
            let place = (jsb - at) as usize;
            replay.clean_superblock(&mut bytes[place..place + bs as usize]);
        }
    }
    put_blocks(&found.blocks, bs, at, bytes);
    while *cursor < found.content.len() {
        let (start, count) = found.content[*cursor];
        let (from, to) = (start * bs, (start + count) * bs);
        if to <= at {
            *cursor += 1;
            continue;
        }
        if from >= end {
            break;
        }
        let (a, b) = (from.max(at) - at, to.min(end) - at);
        bytes[a as usize..b as usize].fill(0);
        if to > end {
            break;
        }
        *cursor += 1;
    }
    Ok(())
}

/// Whether the chunk at `at` of `len` bytes has a block the journal holds a copy of, or one the
/// split changes: it is read even where the VM's disk has nothing there.
pub(super) fn replayed_in(found: &Split, at: u64, len: u64) -> bool {
    let bs = found.block_bytes;
    let blocks = at / bs..(at + len).div_ceil(bs);
    found
        .replay
        .as_ref()
        .is_some_and(|replay| blocks.clone().any(|block| replay.block(block).is_some()))
        || found.blocks.range(blocks).next().is_some()
}
