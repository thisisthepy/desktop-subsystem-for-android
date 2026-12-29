use std::io::Cursor;

use aes::cipher::BlockDecrypt;

use super::*;
use crate::disk::gpt::SECTOR;
use crate::vhdx::test_image::vhdx_like_qemu_img;
use crate::vhdx::test_log::{name_log, write_entry, Change};

const MIB: u64 = 1 << 20;
const KIB: u64 = 1 << 10;

/// A known key for the tests.
fn secret() -> Secret {
    Secret::from_bytes(*b"a data disk key of 32 bytes long")
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn fr56_the_disks_keys_are_hmac_sha512_as_rfc_4231_gives_it() {
    // RFC 4231, test case 1.
    let mac = hmac_sha512(&[0x0b; 20], b"Hi There");
    assert_eq!(
        mac.to_vec(),
        hex(
            "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cde\
             daa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854"
        )
    );
}

#[test]
fn fr56_pages_are_aes_256_xts_as_ieee_1619_gives_it() {
    // IEEE 1619-2007, annex B, vector 10 (XTS-AES-256): key 1 is the digits of e, key 2 those
    // of pi, the data unit 0xff, the plaintext 512 bytes counting 0 to 255 twice. Its first two
    // ciphertext blocks check the tweak's encryption and one step of its doubling.
    let key1 = hex("2718281828459045235360287471352662497757247093699959574966967627");
    let key2 = hex("3141592653589793238462643383279502884197169399375105820974944592");
    let data = Aes256::new(GenericArray::from_slice(&key1));
    let tweak = Aes256::new(GenericArray::from_slice(&key2));
    let mut unit: Vec<u8> = (0..512).map(|i| i as u8).collect();
    xts_encrypt(&data, &tweak, 0xff, &mut unit);
    assert_eq!(
        unit[..32].to_vec(),
        hex("1c3b3a102f770386e4836c99e370cf9bea00803f5e482357a4ae12d414a3e63b")
    );
}

#[test]
fn fr56_a_page_is_encrypted_as_the_kernels_disk_reads_it() {
    // The kernel's scheme (encrypt-disk.py): the 64 bytes of HMAC-SHA512(key, "data"), the
    // first 32 the data key and the last 32 the tweak key, the page's number the tweak.
    let key = hmac_sha512(secret().bytes(), b"data");
    let data = Aes256::new(GenericArray::from_slice(&key[..32]));
    let tweak = Aes256::new(GenericArray::from_slice(&key[32..]));
    let page: Vec<u8> = (0..PAGE).map(|i| (i * 7) as u8).collect();
    let mut expected = page.clone();
    xts_encrypt(&data, &tweak, 16_657, &mut expected);
    let mut by_cipher = page.clone();
    DiskCipher::new(&secret(), "data").encrypt_page(16_657, &mut by_cipher);
    assert_eq!(by_cipher, expected);
    assert_eq!(decrypt_page(16_657, &by_cipher), page);
    assert_ne!(by_cipher, page);
}

/// Decrypts page `number` of the kernel's disk as IEEE 1619 defines XTS: written apart from
/// the code under test, the tweak doubled a byte at a time.
fn decrypt_page(number: u64, page: &[u8]) -> Vec<u8> {
    let key = hmac_sha512(secret().bytes(), b"data");
    let data = Aes256::new(GenericArray::from_slice(&key[..32]));
    let tweak = Aes256::new(GenericArray::from_slice(&key[32..]));
    let mut t = [0u8; 16];
    t[..8].copy_from_slice(&number.to_le_bytes());
    tweak.encrypt_block(GenericArray::from_mut_slice(&mut t));
    let mut out = page.to_vec();
    for block in out.chunks_exact_mut(16) {
        for (b, k) in block.iter_mut().zip(&t) {
            *b ^= k;
        }
        data.decrypt_block(GenericArray::from_mut_slice(block));
        for (b, k) in block.iter_mut().zip(&t) {
            *b ^= k;
        }
        let mut carry = 0;
        for byte in t.iter_mut() {
            let next = *byte >> 7;
            *byte = (*byte << 1) | carry;
            carry = next;
        }
        if carry != 0 {
            t[0] ^= 0x87;
        }
    }
    out
}

/// The partitions of the VM's test disk, in its order: name and bytes.
const PARTS: [(&str, u64); 4] = [
    ("misc", 64 * KIB),
    ("metadata", 256 * KIB),
    ("super", 512 * KIB),
    // Not whole pages, and not starting at a VHDX block.
    ("userdata", 3 * MIB + 6 * KIB),
];

/// A VM's user disk: a GUID partition table holding `parts` from sector 2048 one after
/// another, and what each holds (all zeros but what `fill` writes).
fn vm_disk(parts: &[(&str, u64)]) -> (Vec<u8>, Vec<Partition>) {
    let total: u64 = 1 + parts.iter().map(|p| p.1).sum::<u64>().div_ceil(MIB) + 1;
    let mut disk = vec![0u8; (total * MIB) as usize];
    disk[512..520].copy_from_slice(b"EFI PART");
    disk[512 + 72..512 + 80].copy_from_slice(&2u64.to_le_bytes());
    disk[512 + 80..512 + 84].copy_from_slice(&128u32.to_le_bytes());
    disk[512 + 84..512 + 88].copy_from_slice(&128u32.to_le_bytes());
    let mut at = MIB;
    let mut found = Vec::new();
    for (i, (name, len)) in parts.iter().enumerate() {
        let entry = 2 * SECTOR as usize + i * 128;
        disk[entry] = 1;
        disk[entry + 16] = i as u8 + 1;
        disk[entry + 32..entry + 40].copy_from_slice(&(at / SECTOR).to_le_bytes());
        disk[entry + 40..entry + 48].copy_from_slice(&((at + len) / SECTOR - 1).to_le_bytes());
        for (j, unit) in name.encode_utf16().enumerate() {
            disk[entry + 56 + j * 2..entry + 58 + j * 2].copy_from_slice(&unit.to_le_bytes());
        }
        found.push(Partition {
            name: name.to_string(),
            start: at,
            len: *len,
        });
        at += len;
    }
    (disk, found)
}

/// The block size of the test's ext4.
const BS: usize = 4096;
/// The ext4's blocks that hold what files hold, which go to host files.
const CONTENT: [usize; 8] = [20, 21, 22, 30, 700, 45, 46, 70];
/// Where the test's journal is, and its blocks.
const JOURNAL: usize = 100;
const JOURNAL_BLOCKS: usize = 16;

/// What block `block` of the test's ext4 holds when it holds a file's bytes.
fn pattern(block: usize) -> Vec<u8> {
    (0..BS)
        .map(|i| (block as u8).wrapping_mul(7) ^ (i as u8))
        .collect()
}

/// Writes inode `number`'s 256 bytes into `table`, the inode table's block that holds it from
/// inode `first` on: its mode, links, size, flags and extents (logical, count, block, written).
fn put_inode(
    table: &mut [u8],
    first: usize,
    number: usize,
    (mode, links, size, flags): (u16, u16, u64, u32),
    extents: &[(u32, u16, u32, bool)],
) {
    let at = (number - first) * 256;
    let i = &mut table[at..at + 256];
    i[0..2].copy_from_slice(&mode.to_le_bytes());
    i[4..8].copy_from_slice(&(size as u32).to_le_bytes());
    i[0x6C..0x70].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
    i[0x1A..0x1C].copy_from_slice(&links.to_le_bytes());
    i[0x20..0x24].copy_from_slice(&(flags | 0x8_0000).to_le_bytes());
    let b = &mut i[0x28..0x64];
    b[0..2].copy_from_slice(&0xF30Au16.to_le_bytes());
    b[2..4].copy_from_slice(&(extents.len() as u16).to_le_bytes());
    b[4..6].copy_from_slice(&4u16.to_le_bytes());
    for (k, &(logical, count, start, written)) in extents.iter().enumerate() {
        let e = &mut b[12 + 12 * k..24 + 12 * k];
        e[0..4].copy_from_slice(&logical.to_le_bytes());
        let len = if written { count } else { count + 32768 };
        e[4..6].copy_from_slice(&len.to_le_bytes());
        e[8..12].copy_from_slice(&start.to_le_bytes());
    }
}

/// An ext4 of `len` bytes as Android's `/data` lays it out, in one group: the superblock, the
/// group's descriptor (block 1), bitmaps (2 and 3), inode table (4 to 7), a journal (inode 8) and
/// these files:
///
/// - 12: 10000 bytes in blocks 20 to 22;
/// - 13: six blocks, the first at 30 and the sixth at 700 (in a VHDX block of its own), the four
///   between never written (a hole);
/// - 14: two blocks kept for it and never written;
/// - 15: a folder, in block 40, which stays in the ext4;
/// - 16: removed while a program still had it open: it is not carried;
/// - 18: 100 bytes with fs-verity: its block at 45 and the tree's last block, with the
///   descriptor, at 46, the file's 17th. Its length ends that block, as ext4 has it.
fn ext4(len: usize) -> Vec<u8> {
    ext4_with(
        len,
        &[(0, JOURNAL_BLOCKS as u16, JOURNAL as u32)],
        None,
        false,
    )
}

/// The ext4 of [`ext4`], with a journal of the extents `journal` (logical, count, block), in a
/// tree whose one leaf is block `leaf` when there is one, every block of it marked used; with
/// `csum`, with `metadata_csum` and every checksum it has.
fn ext4_with(len: usize, journal: &[(u32, u16, u32)], leaf: Option<usize>, csum: bool) -> Vec<u8> {
    let mut img = vec![0u8; len];
    let sb = &mut img[1024..2048];
    let le32 = |sb: &mut [u8], at: usize, v: u32| sb[at..at + 4].copy_from_slice(&v.to_le_bytes());
    le32(sb, 0x00, 64);
    le32(sb, 0x04, (len / BS) as u32);
    le32(sb, 0x18, 2);
    le32(sb, 0x20, 32768);
    le32(sb, 0x28, 64);
    sb[0x38..0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
    sb[0x3A..0x3C].copy_from_slice(&1u16.to_le_bytes());
    le32(sb, 0x4C, 1);
    le32(sb, 0x54, 11);
    sb[0x58..0x5A].copy_from_slice(&256u16.to_le_bytes());
    le32(sb, 0x5C, 0x4);
    le32(sb, 0x60, 0x2 | 0x40);
    le32(sb, 0xE0, 8);
    let gd = &mut img[BS..BS + 32];
    le32(gd, 0x00, 2);
    le32(gd, 0x04, 3);
    le32(gd, 0x08, 4);
    // Inodes 1 to 16 and 18 are in use.
    for n in (1..=16).chain([18]) {
        img[3 * BS + (n - 1) / 8] |= 1 << ((n - 1) % 8);
    }
    let file = 0x81A4;
    let table = &mut img[4 * BS..5 * BS];
    let journal_blocks: u64 = journal.iter().map(|j| u64::from(j.1)).sum();
    let extents: Vec<(u32, u16, u32, bool)> =
        journal.iter().map(|&(l, c, b)| (l, c, b, true)).collect();
    put_inode(
        table,
        1,
        8,
        (0x8180, 1, journal_blocks * BS as u64, 0),
        if leaf.is_some() { &[] } else { &extents },
    );
    put_inode(table, 1, 12, (file, 1, 10000, 0), &[(0, 3, 20, true)]);
    put_inode(
        table,
        1,
        13,
        (file, 1, 6 * BS as u64, 0),
        &[(0, 1, 30, true), (5, 1, 700, true)],
    );
    put_inode(
        table,
        1,
        14,
        (file, 1, 2 * BS as u64, 0),
        &[(0, 2, 35, false)],
    );
    put_inode(table, 1, 15, (0x41ED, 2, BS as u64, 0), &[(0, 1, 40, true)]);
    put_inode(table, 1, 16, (file, 0, BS as u64, 0), &[(0, 1, 60, true)]);
    let table = &mut img[5 * BS..6 * BS];
    put_inode(
        table,
        17,
        18,
        (file, 1, 100, 0x10_0000),
        &[(0, 1, 45, true), (16, 1, 46, true)],
    );
    for block in [20, 21, 22, 30, 700, 40, 45, 46, 60] {
        img[block * BS..(block + 1) * BS].copy_from_slice(&pattern(block));
    }
    img[46 * BS..47 * BS].copy_from_slice(&descriptor_block());
    // The journal's inode: its tree, the blocks it counts and room for the high checksum.
    let inode = 4 * BS + 7 * 256;
    if let Some(leaf) = leaf {
        let node = &mut img[leaf * BS..(leaf + 1) * BS];
        node[0..2].copy_from_slice(&0xF30Au16.to_le_bytes());
        node[2..4].copy_from_slice(&(journal.len() as u16).to_le_bytes());
        node[4..6].copy_from_slice(&340u16.to_le_bytes());
        for (k, &(logical, count, block)) in journal.iter().enumerate() {
            let e = &mut node[12 + 12 * k..24 + 12 * k];
            e[0..4].copy_from_slice(&logical.to_le_bytes());
            e[4..6].copy_from_slice(&count.to_le_bytes());
            e[8..12].copy_from_slice(&block.to_le_bytes());
        }
        let root = &mut img[inode + 0x28..inode + 0x64];
        root[2..4].copy_from_slice(&1u16.to_le_bytes());
        root[6..8].copy_from_slice(&1u16.to_le_bytes());
        root[16..20].copy_from_slice(&(leaf as u32).to_le_bytes());
    }
    let owned = journal_blocks + u64::from(leaf.is_some());
    img[inode + 0x1C..inode + 0x20]
        .copy_from_slice(&((owned * BS as u64 / 512) as u32).to_le_bytes());
    img[inode + 0x80..inode + 0x82].copy_from_slice(&32u16.to_le_bytes());
    let used = journal
        .iter()
        .flat_map(|&(_, c, b)| b as usize..b as usize + c as usize)
        .chain(leaf);
    for block in used {
        img[2 * BS + block / 8] |= 1 << (block % 8);
    }
    // The superblock's copy of the journal inode's blocks.
    let copy = img[inode + 0x28..inode + 0x64].to_vec();
    let sb = &mut img[1024..2048];
    sb[0xFD] = 1;
    sb[0x10C..0x148].copy_from_slice(&copy);
    sb[0x14C..0x150].copy_from_slice(&((journal_blocks * BS as u64) as u32).to_le_bytes());
    // The journal's superblock, version 2, with nothing in its log.
    let first = journal[0].2 as usize;
    let jsb = &mut img[first * BS..(first + 1) * BS];
    for (at, v) in [
        (0, 0xC03B_3998u32),
        (4, 4),
        (0xC, BS as u32),
        (0x10, journal_blocks as u32),
        (0x14, 1),
        (0x18, 5),
    ] {
        jsb[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }
    if csum {
        img[1024 + 0x64..1024 + 0x68].copy_from_slice(&0x400u32.to_le_bytes());
        let seed = fs_seed(&img);
        if let Some(leaf) = leaf {
            let sum = dsa_ext4::crc32c(
                inode_seed(seed, &img[inode..inode + 256]),
                &img[leaf * BS..leaf * BS + 4092],
            );
            img[leaf * BS + 4092..leaf * BS + 4096].copy_from_slice(&sum.to_le_bytes());
        }
        let sum = inode_sum(seed, &img[inode..inode + 256]);
        img[inode + 0x7C..inode + 0x7E].copy_from_slice(&(sum as u16).to_le_bytes());
        img[inode + 0x82..inode + 0x84].copy_from_slice(&((sum >> 16) as u16).to_le_bytes());
        set_group_sums(&mut img);
    }
    img
}

/// The checksums' seed of the test's ext4 with `metadata_csum`: of its UUID.
fn fs_seed(img: &[u8]) -> u32 {
    dsa_ext4::crc32c(!0, &img[1024 + 0x68..1024 + 0x78])
}

/// The seed of the checksums of the journal's inode, `raw`, and its extent tree.
fn inode_seed(seed: u32, raw: &[u8]) -> u32 {
    let c = dsa_ext4::crc32c(seed, &8u32.to_le_bytes());
    dsa_ext4::crc32c(c, &raw[0x64..0x68])
}

/// The checksum the journal's inode `raw` carries, as the kernel's `ext4_inode_csum` makes it.
fn inode_sum(seed: u32, raw: &[u8]) -> u32 {
    let mut raw = raw.to_vec();
    raw[0x7C..0x7E].fill(0);
    raw[0x82..0x84].fill(0);
    dsa_ext4::crc32c(inode_seed(seed, &raw), &raw)
}

/// Makes the test's ext4's block bitmap checksum, its group descriptor's and its superblock's
/// again.
fn set_group_sums(img: &mut [u8]) {
    let seed = fs_seed(img);
    let sum = dsa_ext4::crc32c(seed, &img[2 * BS..2 * BS + 32768 / 8]);
    img[BS + 0x18..BS + 0x1A].copy_from_slice(&(sum as u16).to_le_bytes());
    let layout = dsa_ext4::Layout::parse(&img[1024..2048]).unwrap();
    let sum = layout.desc_checksum(&img[BS..BS + 32], 0);
    img[BS + 0x1E..BS + 0x20].copy_from_slice(&sum.to_le_bytes());
    let sum = dsa_ext4::crc32c(!0, &img[1024..1024 + 0x3FC]);
    img[1024 + 0x3FC..2048].copy_from_slice(&sum.to_le_bytes());
}

/// What the block with file 18's fs-verity descriptor holds.
fn descriptor_block() -> Vec<u8> {
    let mut block = pattern(46);
    block[BS - 4..].copy_from_slice(&256u32.to_le_bytes());
    block
}

/// The host file the kernel finds for inode `number`, as the test's ext4 has it.
fn expected_file(number: u64) -> Option<Vec<u8>> {
    let bytes = |len: usize, at: &[(usize, usize)]| {
        let mut out = vec![0u8; len];
        for &(logical, block) in at {
            out[logical * BS..(logical + 1) * BS].copy_from_slice(&pattern(block));
        }
        Some(out)
    };
    match number {
        12 => bytes(3 * BS, &[(0, 20), (1, 21), (2, 22)]),
        13 => bytes(6 * BS, &[(0, 30), (5, 700)]),
        17 => bytes(BS, &[(0, 70)]),
        18 => bytes(17 * BS, &[(0, 45)]).map(|mut held| {
            held[16 * BS..].copy_from_slice(&descriptor_block());
            held
        }),
        _ => None,
    }
}

/// Checks the contents folder beside the kernel's disk in `kernel` holds the host file of each
/// of `numbers` as the kernel names it, and no other.
fn check_files(kernel: &Path, numbers: &[u64]) {
    let contents = kernel.join(CONTENTS_FOLDER);
    for number in numbers {
        let path = content_file(&contents, *number);
        assert_eq!(
            fs::read(&path).ok(),
            expected_file(*number),
            "{}",
            path.display()
        );
    }
    let mut found = 0;
    for folder in fs::read_dir(&contents).unwrap() {
        found += fs::read_dir(folder.unwrap().path()).unwrap().count();
    }
    assert_eq!(found, numbers.len());
    assert!(!kernel.join(format!("{CONTENTS_FOLDER}.new")).exists());
}

/// Writes into the VM's disk what each partition holds: `misc` its first page; `metadata`
/// pages 0 and 2 (page 1 zeros); `super` all of it; `userdata` the test's ext4 ([`ext4`]), whose
/// second megabyte is all zeros (VHDX blocks the file does not hold).
fn fill(disk: &mut [u8], parts: &[Partition]) {
    let len = parts.iter().find(|p| p.name == "userdata").unwrap().len as usize;
    fill_with(disk, parts, &ext4(len));
}

/// [`fill`], with `ext4` in `userdata`; a disk without `super` leaves it out.
fn fill_with(disk: &mut [u8], parts: &[Partition], ext4: &[u8]) {
    let part = |name: &str| parts.iter().find(|p| p.name == name).unwrap().clone();
    let put = |disk: &mut [u8], at: u64, len: u64, byte: u8| {
        for (i, b) in disk[at as usize..(at + len) as usize]
            .iter_mut()
            .enumerate()
        {
            *b = byte ^ (i as u8);
        }
    };
    let misc = part("misc");
    put(disk, misc.start, PAGE, 0x11);
    let metadata = part("metadata");
    put(disk, metadata.start, PAGE, 0x22);
    put(disk, metadata.start + 2 * PAGE, PAGE, 0x23);
    // The journal tests' disks have no `super`: the carry never reads it.
    if let Some(sup) = parts.iter().find(|p| p.name == "super") {
        disk[sup.start as usize..(sup.start + sup.len) as usize].fill(0x55);
    }
    let userdata = part("userdata");
    let at = userdata.start as usize;
    disk[at..at + userdata.len as usize].copy_from_slice(ext4);
}

/// The bytes of the kernel's disk that hold data, written and encrypted.
fn written(data: &[u8]) -> u64 {
    data.chunks(PAGE as usize)
        .filter(|page| page.iter().any(|&b| b != 0))
        .count() as u64
        * PAGE
}

/// A folder of its own for one test, empty.
fn folder(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("dsa-data-migration-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The VM's disk `file` written as `data.vhdx` in `dir`, with its image version.
fn place(dir: &Path, file: &[u8], version: Option<&str>) -> PathBuf {
    let vm = dir.join("data.vhdx");
    fs::write(&vm, file).unwrap();
    if let Some(version) = version {
        fs::write(version_file(&vm), version).unwrap();
    }
    vm
}

fn carry(vm: &Path, kernel: &Path, disk_bytes: u64, major: Option<u32>) -> Result<Carry, String> {
    carry_for_v2(
        &VmData {
            vm_disk: vm,
            folder: kernel,
            disk_bytes,
            image_major: major,
            journal_bytes: DATA_JOURNAL_BYTES,
        },
        |path| File::open(path).map_err(|e| e.to_string()),
        || Ok(secret()),
        |_| Ok(()),
    )
}

/// The plain bytes of the kernel's disk `data`: each page decrypted, pages of zeros as they are.
fn plain(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (number, page) in data.chunks(PAGE as usize).enumerate() {
        if page.iter().all(|&b| b == 0) {
            out.extend_from_slice(page);
        } else {
            out.extend(decrypt_page(number as u64, page));
        }
    }
    out
}

/// Checks the kernel's disk `data` holds the partitions of the VM's disk `disk` in their
/// slots, encrypted, every page of zeros a page of zeros, and nothing else: `userdata`'s ext4
/// without the blocks of what files hold, which are in host files, and with file 18's
/// attribute that says where its fs-verity descriptor is.
fn check_slots(data: &[u8], disk: &[u8], parts: &[Partition]) {
    let part = |name: &str| parts.iter().find(|p| p.name == name).unwrap().clone();
    let mut disk = disk.to_vec();
    let userdata = part("userdata").start as usize;
    for block in CONTENT {
        disk[userdata + block * BS..userdata + (block + 1) * BS].fill(0);
    }
    let decrypted = plain(data);
    let first = (MISC_BYTES + METADATA_BYTES) as usize;
    // File 18's inode has no room for attributes: they are in the block its descriptor was in,
    // which its extents no longer have, and ext4 does not take it for a verified file.
    let inode = 5 * BS + 256;
    let now = &decrypted[first + inode..first + inode + 256];
    assert_eq!(now[0x20..0x24], 0x8_0000u32.to_le_bytes());
    assert_eq!(now[0x2A], 1);
    assert_eq!(now[0x68..0x6C], 46u32.to_le_bytes());
    let block = &decrypted[first + 46 * BS..first + 47 * BS];
    assert_eq!(block[32..34], [10, 4]);
    assert_eq!(&block[48..58], b"dsx.verity");
    let place = usize::from(u16::from_le_bytes([block[34], block[35]]));
    let mut expected = [0u8; 16];
    expected[..8].copy_from_slice(&65536u64.to_le_bytes());
    expected[8..12].copy_from_slice(&256u32.to_le_bytes());
    assert_eq!(block[place..place + 16], expected);
    disk[userdata + inode..userdata + inode + 256].copy_from_slice(now);
    disk[userdata + 46 * BS..userdata + 47 * BS].copy_from_slice(block);
    let disk = &disk[..];
    for (name, slot, room) in [
        ("misc", 0, MISC_BYTES as usize),
        ("metadata", MISC_BYTES as usize, METADATA_BYTES as usize),
        ("userdata", first, data.len() - first),
    ] {
        let p = part(name);
        let source = &disk[p.start as usize..(p.start + p.len) as usize];
        assert!(
            decrypted[slot..slot + source.len()] == *source,
            "the {name} slot differs from the VM's partition"
        );
        assert!(
            decrypted[slot + source.len()..slot + room]
                .iter()
                .all(|&b| b == 0),
            "the {name} slot holds something past its partition"
        );
    }
    // Pages of zeros are holes, and only pages of data are encrypted.
    for (number, page) in data.chunks(PAGE as usize).enumerate() {
        let source = &decrypted[number * PAGE as usize..][..PAGE as usize];
        let zeros = source.iter().all(|&b| b == 0);
        assert_eq!(page.iter().all(|&b| b == 0), zeros, "page {number}");
    }
    // `super` is not carried.
    assert!(!decrypted.windows(64).any(|w| w.iter().all(|&b| b == 0x55)));
}

#[test]
fn fr56_a_vm_users_data_is_carried_to_the_kernels_disk_once() {
    let dir = folder("carried");
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let file = vhdx_like_qemu_img(&disk, MIB as usize);
    let vm = place(&dir, &file, Some("16.0.3"));
    let kernel = dir.join("kernel-disk");
    let configured = MISC_BYTES + METADATA_BYTES + 2 * MIB;
    let Carry::Carried(carried) = carry(&vm, &kernel, configured, Some(17)).unwrap() else {
        panic!("nothing was carried");
    };
    let data = fs::read(kernel.join(DATA_FILE)).unwrap();
    // The VM's userdata is larger than the configured size: it decides.
    let expected = MISC_BYTES + METADATA_BYTES + 3 * MIB + 8 * KIB;
    assert_eq!(data.len() as u64, expected);
    assert_eq!(carried.disk_bytes, expected);
    assert_eq!(carried.misc, Some(64 * KIB));
    assert_eq!(carried.metadata, 256 * KIB);
    assert_eq!(carried.userdata, 3 * MIB + 6 * KIB);
    assert!(!carried.replayed_log);
    check_slots(&data, &disk, &parts);
    assert_eq!(carried.written, written(&data));
    // The files' bytes are in host files, once.
    check_files(&kernel, &[12, 13, 18]);
    assert_eq!((carried.files, carried.journal), (3, None));
    assert_eq!(carried.file_bytes, (3 + 2 + 2) * BS as u64);
    // The version is carried; the VM's disk stays as it was.
    assert_eq!(
        fs::read_to_string(version_file(&kernel.join(DATA_FILE))).unwrap(),
        "16.0.3"
    );
    assert_eq!(fs::read(&vm).unwrap(), file);
    assert!(!kernel.join(format!("{DATA_FILE}.new")).exists());
    assert!(!kernel.join(format!("{CONTENTS_FOLDER}.new")).exists());
    // A second carry replaces the first with the same result: the VM's data as it is now.
    let Carry::Carried(again) = carry(&vm, &kernel, configured, Some(17)).unwrap() else {
        panic!("the second carry carried nothing");
    };
    assert_eq!(again.written, carried.written);
    assert_eq!(fs::read(kernel.join(DATA_FILE)).unwrap(), data);
    check_files(&kernel, &[12, 13, 18]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_a_carry_replaces_what_an_earlier_one_left_and_never_writes_the_vm_disk() {
    let dir = folder("replaced");
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let file = vhdx_like_qemu_img(&disk, MIB as usize);
    let vm = place(&dir, &file, None);
    let kernel = dir.join("kernel-disk");
    // An earlier carry's disk, its version, its record and a host file no inode names now.
    let stale_file = content_file(&kernel.join(CONTENTS_FOLDER), 0x99);
    fs::create_dir_all(stale_file.parent().unwrap()).unwrap();
    fs::write(&stale_file, b"stale").unwrap();
    fs::write(kernel.join(DATA_FILE), b"an earlier disk").unwrap();
    fs::write(version_file(&kernel.join(DATA_FILE)), "16.0.1").unwrap();
    fs::write(unverified_boot_record(&kernel.join(DATA_FILE)), "old\n").unwrap();
    assert!(matches!(
        carry(&vm, &kernel, 0, None).unwrap(),
        Carry::Carried(_)
    ));
    assert!(!stale_file.exists());
    assert!(!version_file(&kernel.join(DATA_FILE)).exists());
    assert!(!unverified_boot_record(&kernel.join(DATA_FILE)).exists());
    check_slots(&fs::read(kernel.join(DATA_FILE)).unwrap(), &disk, &parts);
    check_files(&kernel, &[12, 13, 18]);
    assert_eq!(fs::read(&vm).unwrap(), file);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_the_record_of_an_unverified_boot_goes_with_the_carried_data() {
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let file = vhdx_like_qemu_img(&disk, MIB as usize);
    let configured = MISC_BYTES + METADATA_BYTES + 2 * MIB;

    // The VM's data was booted unverified: KeyMint is not let to upgrade its keys on the kernel
    // either.
    let dir = folder("unverified-boot");
    let vm = place(&dir, &file, Some("16.0.3"));
    let kernel = dir.join("kernel-disk");
    let why = "the image's signature does not match\n";
    fs::write(unverified_boot_record(&vm), why).unwrap();
    assert!(matches!(
        carry(&vm, &kernel, configured, Some(17)).unwrap(),
        Carry::Carried(_)
    ));
    let carried = unverified_boot_record(&kernel.join(DATA_FILE));
    assert_eq!(fs::read_to_string(&carried).unwrap(), why);
    // The VM's own record stays with the VM's disk.
    assert_eq!(
        fs::read_to_string(unverified_boot_record(&vm)).unwrap(),
        why
    );
    fs::remove_dir_all(&dir).unwrap();

    // The VM's data never was: a record left by an earlier kernel disk does not hold for it.
    let dir = folder("verified-boot");
    let vm = place(&dir, &file, Some("16.0.3"));
    let kernel = dir.join("kernel-disk");
    fs::create_dir_all(&kernel).unwrap();
    let stale = unverified_boot_record(&kernel.join(DATA_FILE));
    fs::write(&stale, "an earlier disk\n").unwrap();
    assert!(matches!(
        carry(&vm, &kernel, configured, Some(17)).unwrap(),
        Carry::Carried(_)
    ));
    assert!(!stale.exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_the_carried_disk_is_the_configured_size_when_that_is_larger() {
    let dir = folder("larger");
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let vm = place(&dir, &vhdx_like_qemu_img(&disk, MIB as usize), None);
    let kernel = dir.join("kernel-disk");
    let configured = 128 * MIB;
    let Carry::Carried(carried) = carry(&vm, &kernel, configured, None).unwrap() else {
        panic!("nothing was carried");
    };
    assert_eq!(carried.disk_bytes, configured);
    let data = fs::read(kernel.join(DATA_FILE)).unwrap();
    assert_eq!(data.len() as u64, configured);
    check_slots(&data, &disk, &parts);
    // Only what Android wrote was written.
    assert_eq!(carried.written, written(&data));
    assert!(!version_file(&kernel.join(DATA_FILE)).exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_a_misc_or_metadata_larger_than_its_slot_is_refused() {
    for (name, len) in [
        ("misc", MISC_BYTES + MIB),
        ("metadata", METADATA_BYTES + MIB),
    ] {
        let dir = folder(&format!("oversized-{name}"));
        let mut parts = PARTS.to_vec();
        parts.iter_mut().find(|p| p.0 == name).unwrap().1 = len;
        let (disk, _) = vm_disk(&parts);
        let vm = place(&dir, &vhdx_like_qemu_img(&disk, MIB as usize), None);
        let kernel = dir.join("kernel-disk");
        let why = carry(&vm, &kernel, 0, None).unwrap_err();
        assert!(why.contains(&format!("the {name} partition")), "{why}");
        assert!(!kernel.join(DATA_FILE).exists());
        assert!(!kernel.join(format!("{DATA_FILE}.new")).exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn fr56_a_carry_that_ended_midway_begins_again() {
    let dir = folder("midway");
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let vm = place(&dir, &vhdx_like_qemu_img(&disk, MIB as usize), None);
    let kernel = dir.join("kernel-disk");
    fs::create_dir_all(&kernel).unwrap();
    // What a start that ended midway left: a part of the new disk, under its other name.
    fs::write(
        kernel.join(format!("{DATA_FILE}.new")),
        vec![0x78; 3 * MIB as usize],
    )
    .unwrap();
    assert!(matches!(
        carry(&vm, &kernel, 0, None).unwrap(),
        Carry::Carried(_)
    ));
    assert!(!kernel.join(format!("{DATA_FILE}.new")).exists());
    check_slots(&fs::read(kernel.join(DATA_FILE)).unwrap(), &disk, &parts);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_nothing_is_carried_when_there_is_no_vm_disk() {
    let dir = folder("not-needed");
    let kernel = dir.join("kernel-disk");
    let vm = dir.join("data.vhdx");
    let never = VmData {
        vm_disk: &vm,
        folder: &kernel,
        disk_bytes: 0,
        image_major: None,
        journal_bytes: DATA_JOURNAL_BYTES,
    };
    let carry_never = || {
        carry_for_v2(
            &never,
            |_| -> Result<Cursor<Vec<u8>>, String> { panic!("the VM's disk was opened") },
            || panic!("the key was asked for"),
            |_| panic!("a disk was made"),
        )
    };
    // No VM disk.
    assert_eq!(carry_never().unwrap(), Carry::NotNeeded);
    assert!(!kernel.exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_a_newer_androids_data_is_not_carried_to_an_older_one() {
    let dir = folder("newer");
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let vm = place(
        &dir,
        &vhdx_like_qemu_img(&disk, MIB as usize),
        Some("17.0.1"),
    );
    let kernel = dir.join("kernel-disk");
    let Carry::NotCarried(why) = carry(&vm, &kernel, 0, Some(16)).unwrap() else {
        panic!("Android 17's data was carried to Android 16");
    };
    assert!(why.contains("Android 17"), "{why}");
    assert!(!kernel.join(DATA_FILE).exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_a_vm_disk_never_written_holds_nothing_to_carry() {
    let dir = folder("blank");
    let vm = place(
        &dir,
        &vhdx_like_qemu_img(&vec![0u8; 4 * MIB as usize], MIB as usize),
        None,
    );
    let kernel = dir.join("kernel-disk");
    assert!(matches!(
        carry(&vm, &kernel, 0, None).unwrap(),
        Carry::NotCarried(_)
    ));
    assert!(!kernel.join(DATA_FILE).exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_a_vm_disk_with_a_log_is_carried_as_the_log_leaves_it() {
    let dir = folder("log");
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let mut file = vhdx_like_qemu_img(&disk, MIB as usize);
    // The log changes the first block of file 12's bytes, in the VHDX block that holds it.
    let userdata = parts.iter().find(|p| p.name == "userdata").unwrap();
    let page = userdata.start + 20 * PAGE;
    let found = crate::vhdx::layout(&mut Cursor::new(file.clone())).unwrap();
    let block = found.blocks[(page / MIB) as usize].unwrap();
    let mut changed = vec![0x6d; PAGE as usize];
    changed[..8].copy_from_slice(b"replayed");
    let len = file.len() as u64;
    write_entry(
        &mut file,
        0,
        2,
        0,
        len,
        len,
        &[Change::Data(block + page % MIB, changed.clone())],
    );
    name_log(&mut file);
    let vm = place(&dir, &file, None);
    let kernel = dir.join("kernel-disk");
    let Carry::Carried(carried) = carry(&vm, &kernel, 0, None).unwrap() else {
        panic!("nothing was carried");
    };
    assert!(carried.replayed_log);
    disk[page as usize..(page + PAGE) as usize].copy_from_slice(&changed);
    check_slots(&fs::read(kernel.join(DATA_FILE)).unwrap(), &disk, &parts);
    let host = fs::read(content_file(&kernel.join(CONTENTS_FOLDER), 12)).unwrap();
    assert_eq!(&host[..PAGE as usize], &changed[..]);
    // The VM's disk was not written: its log is still there.
    assert_eq!(fs::read(&vm).unwrap(), file);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_the_journal_a_vm_left_is_replayed_into_the_carried_data() {
    let dir = folder("journal");
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let userdata = parts.iter().find(|p| p.name == "userdata").unwrap().clone();
    let at = userdata.start as usize;
    let block = |n: usize| at + n * BS..at + (n + 1) * BS;
    // The VM stopped with its last transaction in the journal only: file 17, in block 70, in
    // the inode table's second block and the inode bitmap.
    let mut inodes = disk[block(5)].to_vec();
    put_inode(
        &mut inodes,
        17,
        17,
        (0x81A4, 1, BS as u64, 0),
        &[(0, 1, 70, true)],
    );
    let mut bitmap = disk[block(3)].to_vec();
    bitmap[2] |= 1;
    disk[block(70)].copy_from_slice(&pattern(70));
    let be = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_be_bytes());
    let mut descriptor = vec![0u8; BS];
    be(&mut descriptor, 0, 0xC03B_3998);
    be(&mut descriptor, 4, 1);
    be(&mut descriptor, 8, 5);
    // Tags of 8 bytes: the block, a checksum and the flags (the same UUID; the last).
    be(&mut descriptor, 12, 5);
    descriptor[18..20].copy_from_slice(&2u16.to_be_bytes());
    be(&mut descriptor, 20, 3);
    descriptor[26..28].copy_from_slice(&0xAu16.to_be_bytes());
    let mut commit = vec![0u8; BS];
    be(&mut commit, 0, 0xC03B_3998);
    be(&mut commit, 4, 2);
    be(&mut commit, 8, 5);
    disk[block(JOURNAL + 1)].copy_from_slice(&descriptor);
    disk[block(JOURNAL + 2)].copy_from_slice(&inodes);
    disk[block(JOURNAL + 3)].copy_from_slice(&bitmap);
    disk[block(JOURNAL + 4)].copy_from_slice(&commit);
    // The journal's log starts at its block 1, and the file system says it is to be replayed.
    be(&mut disk[block(JOURNAL)], 0x1C, 1);
    disk[at + 1024 + 0x60] |= 0x4;
    let file = vhdx_like_qemu_img(&disk, MIB as usize);
    let vm = place(&dir, &file, None);
    let kernel = dir.join("kernel-disk");
    let Carry::Carried(carried) = carry(&vm, &kernel, 0, None).unwrap() else {
        panic!("nothing was carried");
    };
    assert_eq!(carried.journal, Some(1));
    // File 17 is carried, as the replay leaves the ext4.
    check_files(&kernel, &[12, 13, 17, 18]);
    // The kernel's disk has the ext4 as the replay leaves it: the blocks in place, the
    // superblock not asking for a replay, the journal empty and going on from transaction 7.
    let mut replayed = disk.clone();
    replayed[block(5)].copy_from_slice(&inodes);
    replayed[block(3)].copy_from_slice(&bitmap);
    replayed[at + 1024 + 0x60] &= !0x4;
    be(&mut replayed[block(JOURNAL)], 0x18, 7);
    be(&mut replayed[block(JOURNAL)], 0x1C, 0);
    let data = fs::read(kernel.join(DATA_FILE)).unwrap();
    check_slots(&data, &replayed, &parts);
    // The VM's disk is as it was: its journal still to replay.
    assert_eq!(fs::read(&vm).unwrap(), file);
    fs::remove_dir_all(&dir).unwrap();
}

/// The plain bytes of the kernel's disk `path` from `at` on, `len` of them: each page
/// decrypted, pages of zeros as they are.
fn plain_at(path: &Path, at: u64, len: usize) -> Vec<u8> {
    let mut file = File::open(path).unwrap();
    file.seek(SeekFrom::Start(at)).unwrap();
    let mut raw = vec![0u8; len];
    file.read_exact(&mut raw).unwrap();
    let mut out = Vec::with_capacity(len);
    for (n, page) in raw.chunks(PAGE as usize).enumerate() {
        if page.iter().all(|&b| b == 0) {
            out.extend_from_slice(page);
        } else {
            out.extend(decrypt_page(at / PAGE + n as u64, page));
        }
    }
    out
}

/// Carries the VM's disk `vm` to `kernel`, as large as a volume of 1 GiB, with a journal of at
/// most `keep` blocks, and returns what was carried and the ext4 as the kernel's disk holds it.
fn carry_journal(vm: &Path, kernel: &Path, userdata: u64, keep: u64) -> (Carried, Vec<u8>) {
    let volume = 1 << 30;
    let carried = carry_for_v2(
        &VmData {
            vm_disk: vm,
            folder: kernel,
            disk_bytes: volume,
            image_major: None,
            journal_bytes: keep * BS as u64,
        },
        |path| File::open(path).map_err(|e| e.to_string()),
        || Ok(secret()),
        |_| Ok(()),
    )
    .unwrap();
    let Carry::Carried(carried) = carried else {
        panic!("nothing was carried");
    };
    assert_eq!(carried.disk_bytes, volume);
    let ext4 = plain_at(
        &kernel.join(DATA_FILE),
        MISC_BYTES + METADATA_BYTES,
        userdata as usize,
    );
    (carried, ext4)
}

/// Checks the ext4 `img` gave back `freed` blocks of the journal: free in the bitmap, counted
/// free in the group and the superblock, and nothing in them.
fn check_freed(img: &[u8], freed: &[usize], kept: &[usize]) {
    let used = |b: usize| img[2 * BS + b / 8] & (1 << (b % 8)) != 0;
    for &b in freed {
        assert!(!used(b), "block {b} is still marked used");
        assert!(
            img[b * BS..(b + 1) * BS].iter().all(|&x| x == 0),
            "block {b} holds something"
        );
    }
    for &b in kept {
        assert!(used(b), "block {b} was freed");
    }
    let n = freed.len() as u32;
    assert_eq!(
        u16::from_le_bytes([img[BS + 0x0C], img[BS + 0x0D]]) as u32,
        n
    );
    assert_eq!(
        u32::from_le_bytes(img[1024 + 0x0C..1024 + 0x10].try_into().unwrap()),
        n
    );
}

#[test]
fn fr56_a_carried_datas_journal_is_a_new_datas_on_a_volume_sized_disk() {
    let dir = folder("journal-shortened");
    let userdata = 12 * MIB;
    let parts = [
        ("misc", 64 * KIB),
        ("metadata", 256 * KIB),
        ("userdata", userdata),
    ];
    let (mut disk, found) = vm_disk(&parts);
    // A journal of 2048 blocks, as a format sized after a larger volume makes it.
    fill_with(
        &mut disk,
        &found,
        &ext4_with(userdata as usize, &[(0, 2048, 1000)], None, false),
    );
    let vm = place(&dir, &vhdx_like_qemu_img(&disk, MIB as usize), None);
    let kernel = dir.join("kernel-disk");
    let (carried, img) = carry_journal(&vm, &kernel, userdata, 1024);
    assert_eq!(
        carried.journal_bytes,
        Some((2048 * BS as u64, 1024 * BS as u64))
    );
    // The journal's inode: 1024 blocks, in one extent, counted in its blocks.
    let inode = &img[4 * BS + 7 * 256..4 * BS + 8 * 256];
    assert_eq!(
        u32::from_le_bytes(inode[4..8].try_into().unwrap()),
        1024 * BS as u32
    );
    assert_eq!(
        u32::from_le_bytes(inode[0x1C..0x20].try_into().unwrap()),
        1024 * 8
    );
    let root = &inode[0x28..0x64];
    assert_eq!(&root[2..8], &[1, 0, 4, 0, 0, 0]);
    assert_eq!(&root[12..24], &[0, 0, 0, 0, 0, 4, 0, 0, 0xE8, 3, 0, 0]);
    // The superblock's copy of them, and the journal's own superblock.
    assert_eq!(&img[1024 + 0x10C..1024 + 0x148], root);
    assert_eq!(
        u32::from_le_bytes(img[1024 + 0x14C..1024 + 0x150].try_into().unwrap()),
        1024 * BS as u32
    );
    assert_eq!(
        u32::from_be_bytes(img[1000 * BS + 0x10..1000 * BS + 0x14].try_into().unwrap()),
        1024
    );
    check_freed(
        &img,
        &(2024..3048).collect::<Vec<_>>(),
        &(1000..2024).collect::<Vec<_>>(),
    );
    // The files are carried as ever.
    check_files(&kernel, &[12, 13, 18]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_a_journal_in_pieces_keeps_its_first_blocks_and_every_checksum() {
    let dir = folder("journal-pieces");
    let userdata = 16 * MIB;
    let parts = [
        ("misc", 64 * KIB),
        ("metadata", 256 * KIB),
        ("userdata", userdata),
    ];
    let (mut disk, found) = vm_disk(&parts);
    // Eleven extents of 200 blocks with a block between each, in a leaf at block 900, and the
    // checksums of metadata_csum.
    let journal: Vec<(u32, u16, u32)> = (0..11).map(|i| (i * 200, 200, 1000 + i * 201)).collect();
    fill_with(
        &mut disk,
        &found,
        &ext4_with(userdata as usize, &journal, Some(900), true),
    );
    let vm = place(&dir, &vhdx_like_qemu_img(&disk, MIB as usize), None);
    let kernel = dir.join("kernel-disk");
    let (carried, img) = carry_journal(&vm, &kernel, userdata, 1024);
    assert_eq!(
        carried.journal_bytes,
        Some((2200 * BS as u64, 1024 * BS as u64))
    );
    // Its first 1024 blocks are six extents, in the same leaf, which the inode points at.
    let inode = &img[4 * BS + 7 * 256..4 * BS + 8 * 256];
    let root = &inode[0x28..0x64];
    assert_eq!(&root[2..8], &[1, 0, 4, 0, 1, 0]);
    assert_eq!(u32::from_le_bytes(root[16..20].try_into().unwrap()), 900);
    let leaf = &img[900 * BS..901 * BS];
    assert_eq!(u16::from_le_bytes([leaf[2], leaf[3]]), 6);
    let last = &leaf[12 + 12 * 5..24 + 12 * 5];
    assert_eq!(u32::from_le_bytes(last[0..4].try_into().unwrap()), 1000);
    assert_eq!(u16::from_le_bytes([last[4], last[5]]), 24);
    assert_eq!(
        u32::from_le_bytes(last[8..12].try_into().unwrap()),
        1000 + 5 * 201
    );
    assert_eq!(
        u32::from_le_bytes(inode[0x1C..0x20].try_into().unwrap()),
        (1024 + 1) * 8
    );
    let freed: Vec<usize> = (0..11)
        .flat_map(|i| 1000 + i * 201..1000 + i * 201 + 200)
        .filter(|&b| b >= 1000 + 5 * 201 + 24)
        .collect();
    let kept: Vec<usize> = (0..5)
        .flat_map(|i| 1000 + i * 201..1000 + i * 201 + 200)
        .chain(1000 + 5 * 201..1000 + 5 * 201 + 24)
        .chain([900])
        .collect();
    check_freed(&img, &freed, &kept);
    // Every checksum holds: the inode's, its leaf's, the bitmap's, the group's and the
    // superblock's.
    let seed = fs_seed(&img);
    let sum = inode_sum(seed, inode);
    assert_eq!(u16::from_le_bytes([inode[0x7C], inode[0x7D]]), sum as u16);
    assert_eq!(
        u16::from_le_bytes([inode[0x82], inode[0x83]]),
        (sum >> 16) as u16
    );
    assert_eq!(
        u32::from_le_bytes(leaf[4092..4096].try_into().unwrap()),
        dsa_ext4::crc32c(inode_seed(seed, inode), &leaf[..4092])
    );
    let mut again = img.clone();
    set_group_sums(&mut again);
    assert_eq!(&img[BS..BS + 32], &again[BS..BS + 32]);
    assert_eq!(&img[1024..2048], &again[1024..2048]);
    fs::remove_dir_all(&dir).unwrap();
}

/// The example (`tests/data/v2-carry`), made by a program of its own, `make.py` there: the ext4
/// of a VM user's `/data`, and the host files and the disk its carry must leave under the key of
/// [`secret`]. 2.0 has the same host files and disk in its own tests, where its kernel mounts them.
const EXAMPLE_VM: &[u8] = include_bytes!("../../tests/data/v2-carry/vm.pages");
const EXAMPLE_DISK: &[u8] = include_bytes!("../../tests/data/v2-carry/data.pages");
const EXAMPLE_CONTENTS: [(u64, &[u8]); 4] = [
    (
        0xc,
        include_bytes!("../../tests/data/v2-carry/contents/0/c"),
    ),
    (
        0xd,
        include_bytes!("../../tests/data/v2-carry/contents/0/d"),
    ),
    (
        0x12,
        include_bytes!("../../tests/data/v2-carry/contents/0/12"),
    ),
    (
        0x13,
        include_bytes!("../../tests/data/v2-carry/contents/0/13"),
    ),
];
/// The file system `make.py` says the example is.
const EXAMPLE_FILE_SYSTEM: u64 = 0x4ccf_e824_4332_5efa;

/// The pages of an example file: the number of each (4 bytes, little endian) and its bytes.
fn example_pages(file: &[u8]) -> Vec<(u32, &[u8])> {
    file.chunks(4 + PAGE as usize)
        .map(|record| {
            let (number, page) = record.split_at(4);
            (u32::from_le_bytes(number.try_into().unwrap()), page)
        })
        .collect()
}

#[test]
fn fr56_the_example_data_carries_to_the_example_disk_and_files() {
    let dir = folder("example");
    let (mut disk, parts) = vm_disk(&[
        ("misc", 64 * KIB),
        ("metadata", 256 * KIB),
        ("userdata", 8 * MIB),
    ]);
    let mut ext4 = vec![0u8; 8 * MIB as usize];
    for (number, page) in example_pages(EXAMPLE_VM) {
        let at = number as usize * PAGE as usize;
        ext4[at..at + PAGE as usize].copy_from_slice(page);
    }
    fill_with(&mut disk, &parts, &ext4);
    let vm = place(&dir, &vhdx_like_qemu_img(&disk, MIB as usize), None);
    let kernel = dir.join(KERNEL_DISK_FOLDER);
    let Carry::Carried(done) = carry(&vm, &kernel, 0, None).unwrap() else {
        panic!("the example was not carried");
    };
    assert_eq!(done.file_system, EXAMPLE_FILE_SYSTEM);
    let contents = kernel.join(CONTENTS_FOLDER);
    for (number, expected) in EXAMPLE_CONTENTS {
        let path = content_file(&contents, number);
        assert!(
            fs::read(&path).unwrap() == expected,
            "{} differs from the example file",
            path.display()
        );
    }
    let made = fs::read_dir(contents.join("0")).unwrap().count();
    assert_eq!(made, EXAMPLE_CONTENTS.len());
    let data = fs::read(kernel.join(DATA_FILE)).unwrap();
    assert_eq!(data.len() as u64, MISC_BYTES + METADATA_BYTES + 8 * MIB);
    let held: Vec<(u32, &[u8])> = data
        .chunks(PAGE as usize)
        .enumerate()
        .filter(|(_, page)| page.iter().any(|&b| b != 0))
        .map(|(number, page)| (number as u32, page))
        .collect();
    let expected = example_pages(EXAMPLE_DISK);
    assert_eq!(
        held.iter().map(|page| page.0).collect::<Vec<_>>(),
        expected.iter().map(|page| page.0).collect::<Vec<_>>()
    );
    for (held, expected) in held.iter().zip(&expected) {
        assert!(held.1 == expected.1, "page {} differs", held.0);
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_the_room_a_carry_needs_is_what_the_vm_disk_holds_of_the_users_partitions() {
    let (mut disk, parts) = vm_disk(&PARTS);
    fill(&mut disk, &parts);
    let file = vhdx_like_qemu_img(&disk, MIB as usize);
    let layout = crate::vhdx::layout(&mut Cursor::new(file.clone())).unwrap();
    let held = |from: u64, len: u64| {
        (from / MIB..=(from + len - 1) / MIB)
            .filter(|&b| layout.blocks[b as usize].is_some())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let mut blocks = std::collections::BTreeSet::new();
    for p in parts.iter().filter(|p| p.name != "super") {
        blocks.extend(held(p.start, p.len));
    }
    let dir = folder("space");
    let vm = place(&dir, &file, None);
    let needed = space_needed_for(&vm, |path| File::open(path).map_err(|e| e.to_string()))
        .unwrap()
        .unwrap();
    assert_eq!(needed, blocks.len() as u64 * MIB);
    // `super` is not the user's: its blocks are not counted.
    let with_super = blocks.len() as u64 + held(parts[2].start, parts[2].len).len() as u64;
    assert!(needed < with_super * MIB);
    // A VM disk never written to needs nothing.
    let blank = place(
        &dir,
        &vhdx_like_qemu_img(&vec![0u8; 4 * MIB as usize], MIB as usize),
        None,
    );
    assert_eq!(
        space_needed_for(&blank, |path| File::open(path).map_err(|e| e.to_string())).unwrap(),
        None
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fr56_a_carry_without_room_says_how_much_more_it_needs() {
    assert_eq!(bytes_short(10 * MIB, 4 * MIB), 6 * MIB);
    assert_eq!(bytes_short(10 * MIB, 10 * MIB), 0);
    assert_eq!(bytes_short(10 * MIB, 64 * MIB), 0);
}

#[test]
fn fr56_the_disk_is_as_large_as_its_volume_and_never_below_the_least() {
    let least = MISC_BYTES + METADATA_BYTES + MIN_USERDATA_BYTES;
    assert_eq!(disk_bytes_for_volume(0), least);
    assert_eq!(disk_bytes_for_volume(512 << 20), least);
    assert_eq!(disk_bytes_for_volume((500 << 30) + 12345), 500 << 30);
}

#[test]
fn fr56_the_data_disks_key_is_the_root_keys_own_and_not_the_root_key() {
    let root = Secret::from_bytes([7; 32]);
    let key = data_disk_key(&root);
    assert_eq!(key, data_disk_key(&Secret::from_bytes([7; 32])));
    assert_ne!(key, root);
    assert_ne!(key, data_disk_key(&Secret::from_bytes([8; 32])));
}

#[test]
fn fr56_the_kernels_disk_folder_is_beside_the_vm_disk() {
    assert_eq!(
        kernel_disk_folder(Path::new("users/a/data.vhdx")),
        Path::new("users/a").join(KERNEL_DISK_FOLDER)
    );
}
