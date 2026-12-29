use std::io;

use super::*;
use crate::files;

const BS: usize = 4096;
const VERITY: u32 = INODE_VERITY | 0x0008_0000;
const NAME: &[u8] = b"dsx.verity";
const PLACE: Attribute<'static> = Attribute {
    prefix: 4,
    name: NAME,
    value: b"where it is, 16b",
};

/// A layout of 1000 blocks of 4 KiB with `metadata_csum`.
fn layout() -> Layout {
    let mut sb = vec![0u8; 1024];
    let mut put = |at: usize, v: u32| sb[at..at + 4].copy_from_slice(&v.to_le_bytes());
    for (at, v) in [
        (0x04, 1000),
        (0x18, 2),
        (0x20, 32768),
        (0x28, 64),
        (0x38, 0xEF53),
        (0x4C, 1),
        (0x58, 256),
        (0x60, 0x40),
        (0x64, 0x400),
    ] {
        put(at, v);
    }
    Layout::parse(&sb).unwrap()
}

fn extent(logical: u64, start: u64, len: u64, written: bool) -> Extent {
    Extent {
        logical,
        start,
        len,
        written,
    }
}

fn node(bytes: &mut [u8], room: u16, extents: &[Extent]) {
    bytes[0..2].copy_from_slice(&EXTENT_MAGIC.to_le_bytes());
    bytes[2..4].copy_from_slice(&(extents.len() as u16).to_le_bytes());
    bytes[4..6].copy_from_slice(&room.to_le_bytes());
    for (k, e) in extents.iter().enumerate() {
        let x = &mut bytes[12 + 12 * k..24 + 12 * k];
        x[0..4].copy_from_slice(&(e.logical as u32).to_le_bytes());
        x[4..6].copy_from_slice(&(e.len as u16).to_le_bytes());
        x[8..12].copy_from_slice(&(e.start as u32).to_le_bytes());
    }
}

/// An inode of `size` bytes with `extents` in it, room for attributes and 100 blocks counted.
fn inode(size: u32, flags: u32, extents: &[Extent]) -> Vec<u8> {
    let mut raw = vec![0u8; 256];
    raw[0..2].copy_from_slice(&0x81A4u16.to_le_bytes());
    raw[0x1A] = 1;
    raw[4..8].copy_from_slice(&size.to_le_bytes());
    raw[0x1C..0x20].copy_from_slice(&800u32.to_le_bytes());
    raw[0x20..0x24].copy_from_slice(&flags.to_le_bytes());
    node(&mut raw[0x28..0x64], 4, extents);
    raw[0x80] = 32;
    raw
}

/// Fills the inode's room for attributes with one named `x`, which leaves too little for ours.
fn fill(raw: &mut [u8]) {
    let value = [7u8; 60];
    raw[0xA0..0xA4].copy_from_slice(&ATTRIBUTES_MAGIC.to_le_bytes());
    let attribute = Attribute {
        prefix: 6,
        name: b"x",
        value: &value,
    };
    assert!(put_in_inode(raw, attribute).unwrap());
}

fn device(img: &[u8]) -> impl FnMut(u64, &mut [u8]) -> io::Result<()> + '_ {
    |at, buf| {
        buf.copy_from_slice(&img[at as usize..at as usize + buf.len()]);
        Ok(())
    }
}

/// The names and values among the attributes in `region`, whose entries begin at `first`.
fn attributes(region: &[u8], first: usize) -> Vec<(u8, Vec<u8>, Vec<u8>)> {
    let (mut at, mut all) = (first, Vec::new());
    while u32_at(region, at) != 0 {
        let name = usize::from(region[at]);
        let value = usize::from(u16_at(region, at + 2));
        all.push((
            region[at + 1],
            region[at + 16..at + 16 + name].to_vec(),
            region[value..value + u32_at(region, at + 8) as usize].to_vec(),
        ));
        at += (16 + name).next_multiple_of(4);
    }
    all
}

fn ours() -> (u8, Vec<u8>, Vec<u8>) {
    (4, NAME.to_vec(), PLACE.value.to_vec())
}

/// The tree of `changed` as a reader finds it, on the device `img` with its blocks written.
fn found(changed: &Changed, img: &[u8]) -> Vec<Extent> {
    let mut img = img.to_vec();
    for (n, bytes) in &changed.blocks {
        img[*n as usize * BS..][..BS].copy_from_slice(bytes);
    }
    let extents = files::extents(&layout(), Inode(&changed.inode), &mut device(&img)).unwrap();
    extents
}

#[test]
fn fr56_a_descriptors_place_follows_from_the_files_blocks() {
    let layout = layout();
    // 300 blocks: a tree of 3 blocks and the one above them, from block 304 on, the descriptor
    // after it.
    let size = 300 * BS as u32 - 5;
    let extents = [extent(0, 100, 300, true), extent(304, 500, 5, true)];
    let mut img = vec![0u8; 1000 * BS];
    let raw = inode(size, VERITY, &extents);
    let place = |raw: &[u8], extents: &[Extent], img: &[u8]| {
        descriptor(&layout, Inode(raw), extents, &mut device(img))
    };
    let end = 505 * BS;
    img[end - 4..end].copy_from_slice(&256u32.to_le_bytes());
    let at = 308 * BS as u64;
    let expected = Descriptor { at, bytes: 256 };
    assert_eq!(place(&raw, &extents, &img), Ok(expected));
    // Encrypted, its length cannot be read: it is the one block after the tree.
    let locked = inode(size, VERITY | INODE_ENCRYPT, &extents);
    let expected = Descriptor { at, bytes: 4092 };
    assert_eq!(place(&locked, &extents, &img), Ok(expected));
    // With a signature of several blocks it begins with the first of them.
    let long = [extents[0], extent(304, 500, 6, true)];
    let end = 506 * BS;
    img[end - 4..end].copy_from_slice(&5000u32.to_le_bytes());
    let expected = Descriptor { at, bytes: 5000 };
    assert_eq!(place(&raw, &long, &img), Ok(expected));
    let expected = Descriptor { at, bytes: 8188 };
    assert_eq!(place(&locked, &long, &img), Ok(expected));
    // A file of one block has no tree.
    let small = [extent(0, 100, 1, true), extent(16, 500, 1, true)];
    let locked = inode(100, VERITY | INODE_ENCRYPT, &small);
    let expected = Descriptor {
        at: 65536,
        bytes: 4092,
    };
    assert_eq!(place(&locked, &small, &img), Ok(expected));
    // A length that is none, and no block past the end.
    img[end - 4..end].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(place(&raw, &long, &img).is_err());
    assert!(place(&raw, &extents[..1], &img).is_err());
}

#[test]
fn fr56_the_descriptors_place_goes_in_the_inode_when_it_has_room() {
    let extents = [extent(0, 100, 2, true), extent(16, 500, 2, true)];
    let raw = inode(5000, VERITY, &extents);
    let img = vec![0u8; 1000 * BS];
    let changed = say_where(&layout(), 18, &raw, PLACE, &mut device(&img)).unwrap();
    assert!(changed.blocks.is_empty());
    assert_eq!(attributes(&changed.inode[0xA4..], 0), [ours()]);
    assert_eq!(Inode(&changed.inode).flags() & INODE_VERITY, 0);
    // The blocks past the end stay the file's, never written.
    let now = [extents[0], extent(16, 500, 2, false)];
    assert_eq!(found(&changed, &img), now);
    assert_eq!(changed.extents, now);
    let mut again = changed.inode.clone();
    set_inode_checksum(&layout(), 18, &mut again);
    assert_eq!(changed.inode, again);
}

#[test]
fn fr56_a_full_inode_gets_a_block_of_attributes_from_past_the_files_end() {
    let extents = [extent(0, 100, 2, true), extent(16, 500, 2, true)];
    let mut raw = inode(5000, VERITY, &extents);
    fill(&mut raw);
    let img = vec![0u8; 1000 * BS];
    let changed = say_where(&layout(), 18, &raw, PLACE, &mut device(&img)).unwrap();
    assert_eq!(changed.inode[0xA0..], raw[0xA0..]);
    assert_eq!(u32_at(&changed.inode, 0x68), 501);
    // The block was counted as the file's already.
    assert_eq!(changed.inode[0x1C..0x20], raw[0x1C..0x20]);
    assert_eq!(
        found(&changed, &img),
        [extents[0], extent(16, 500, 1, false)]
    );
    let block = &changed.blocks[&501];
    assert_eq!(u32_at(block, 0), ATTRIBUTES_MAGIC);
    assert_eq!(u32_at(block, ATTRIBUTES_OWNERS), 1);
    assert_eq!(attributes(block, ATTRIBUTES_HEADER), [ours()]);
    let mut again = block.clone();
    set_attributes_checksum(&layout(), 501, &mut again);
    assert_eq!(*block, again);
}

#[test]
fn fr56_a_files_block_of_attributes_takes_the_descriptors_place_in_ext4s_order() {
    let extents = [extent(0, 100, 2, true), extent(16, 500, 2, true)];
    let mut raw = inode(5000, VERITY, &extents);
    fill(&mut raw);
    raw[0x68..0x6C].copy_from_slice(&600u32.to_le_bytes());
    let mut img = vec![0u8; 1000 * BS];
    let block = &mut img[600 * BS..601 * BS];
    for (at, v) in [(0, ATTRIBUTES_MAGIC), (ATTRIBUTES_OWNERS, 1), (8, 1)] {
        block[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    for (prefix, name) in [(1, b"from" as &[u8]), (9, b"c")] {
        let value = b"kept";
        let attribute = Attribute {
            prefix,
            name,
            value,
        };
        assert!(put(block, ATTRIBUTES_HEADER, true, attribute).unwrap());
    }
    let all = [
        (1, b"from".to_vec(), b"kept".to_vec()),
        ours(),
        (9, b"c".to_vec(), b"kept".to_vec()),
    ];
    let changed = say_where(&layout(), 18, &raw, PLACE, &mut device(&img)).unwrap();
    assert_eq!(attributes(&changed.blocks[&600], ATTRIBUTES_HEADER), all);
    assert_eq!(found(&changed, &img)[1], extent(16, 500, 2, false));

    // Another file has the same: it keeps the block, and this one gets its own.
    img[600 * BS + ATTRIBUTES_OWNERS] = 2;
    let changed = say_where(&layout(), 18, &raw, PLACE, &mut device(&img)).unwrap();
    assert_eq!(attributes(&changed.blocks[&501], ATTRIBUTES_HEADER), all);
    assert_eq!(u32_at(&changed.blocks[&501], ATTRIBUTES_OWNERS), 1);
    assert_eq!(u32_at(&changed.blocks[&600], ATTRIBUTES_OWNERS), 1);
    assert_eq!(
        attributes(&changed.blocks[&600], ATTRIBUTES_HEADER).len(),
        2
    );
    assert_eq!(u32_at(&changed.inode, 0x68), 501);
    assert_eq!(u32_at(&changed.inode, 0x1C), 792);
}

#[test]
fn fr56_an_extent_that_goes_past_the_end_is_divided_in_a_full_tree() {
    // The file ends where the tree begins, and one extent holds the end of the one and the
    // whole of the other.
    let extents = [
        extent(0, 100, 1, true),
        extent(1, 200, 1, true),
        extent(2, 300, 1, true),
        extent(3, 500, 15, true),
    ];
    let raw = inode(65536, VERITY, &extents);
    let img = vec![0u8; 1000 * BS];
    let changed = say_where(&layout(), 18, &raw, PLACE, &mut device(&img)).unwrap();
    // The last block holds the five extents now, and the inode names it.
    let now = [
        extents[0],
        extents[1],
        extents[2],
        extent(3, 500, 13, true),
        extent(16, 513, 1, false),
    ];
    assert_eq!(found(&changed, &img), now);
    assert_eq!(changed.extents, now);
    assert_eq!(changed.blocks.keys().collect::<Vec<_>>(), [&514]);
    let leaf = &changed.blocks[&514];
    let raw = &changed.inode;
    let Checksum::Crc32c(seed) = layout().checksum else {
        panic!("the layout has checksums");
    };
    let seed = crc32c(crc32c(seed, &18u32.to_le_bytes()), &raw[0x64..0x68]);
    assert_eq!(u32_at(leaf, 4092), crc32c(seed, &leaf[..4092]));
}

#[test]
fn fr56_a_full_leaf_is_divided_in_two() {
    // 340 extents in a leaf at block 900, the last going past the end.
    let mut extents: Vec<Extent> = (0..339).map(|i| extent(i, 10 + 2 * i, 1, true)).collect();
    extents.push(extent(339, 750, 20, true));
    let mut img = vec![0u8; 1000 * BS];
    node(&mut img[900 * BS..901 * BS], 340, &extents);
    let mut raw = inode(352 * BS as u32, VERITY, &[]);
    let root = &mut raw[0x28..0x64];
    (root[2], root[6]) = (1, 1);
    root[16..20].copy_from_slice(&900u32.to_le_bytes());
    let changed = say_where(&layout(), 18, &raw, PLACE, &mut device(&img)).unwrap();
    extents.pop();
    extents.push(extent(339, 750, 13, true));
    extents.push(extent(352, 763, 6, false));
    assert_eq!(found(&changed, &img), extents);
    assert_eq!(changed.blocks.keys().collect::<Vec<_>>(), [&769, &900]);
    // Each leaf begins where the inode says it does.
    let root = &changed.inode[0x28..0x64];
    assert_eq!(u16_at(root, 2), 2);
    assert_eq!(u32_at(root, 24), u32_at(&changed.blocks[&769], 12));
}
