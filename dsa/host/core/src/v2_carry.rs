//! Carrying a VM user's Android data into the shape 2.0 boots from, when the user chooses the
//! update to 2.0.
//!
//! 2.0 runs the guest's kernel as a program of the host, with no VM. Its user's disk is not the
//! VM's: it is a sparse file, `data.img`, in a folder of its own ([`KERNEL_DISK_FOLDER`]), that
//! holds `misc`, `metadata` and `userdata` one after another, each 4096-byte page encrypted by
//! the kernel, and beside it a folder ([`CONTENTS_FOLDER`]) with a host file for what each
//! regular file of `/data` holds. 2.0 takes that shape as it is and does not know a VM's disk,
//! so the carry is this version's work: it runs only when the user chooses the update, and
//! nothing calls it at a start. [`carry_for_v2`] writes the files from the VM's user disk, a
//! dynamic VHDX holding a GUID partition table whose `misc`, `metadata` and `userdata`
//! partitions are the user's (an older image's single disk also carries Android's own
//! partitions, such as `super`, which are not the user's and stay behind):
//!
//! - `misc` and `metadata` go into their slots ([`MISC_BYTES`], [`METADATA_BYTES`]). A smaller
//!   partition is copied and the rest of its slot stays a hole; a larger one is refused, as the
//!   kernel's disk has no room for it.
//! - `userdata` goes into the rest. The disk is as large as the volume that holds it
//!   ([`disk_bytes_for_volume`]), or larger when the VM's `userdata` needs it. It costs nothing
//!   for its size: it is sparse and holds only the ext4's metadata.
//! - `/data` is split as the kernel keeps it ([`split`]): what each regular file holds goes to a
//!   host file of its own in the contents folder, as ext4 had it on its disk (encrypted with the
//!   file's own key where Android encrypts it), and the ext4 keeps the rest: names, owners,
//!   labels, lengths and the room of each file. The blocks that went to host files are left out
//!   of the disk, so nothing is kept twice. A journal the VM left to replay is replayed first.
//!   A journal longer than a new `/data`'s ([`DATA_JOURNAL_BYTES`]) is shortened to it, so a
//!   carried disk and a new one keep the same journal.
//! - Each page is encrypted as the kernel writes it: AES-256-XTS, the page's number on the disk
//!   (16 bytes, little endian) the tweak, under the 64 bytes HMAC-SHA512(the data disk's key,
//!   the disk's name) gives, the first 32 for the data and the last 32 for the tweaks. A page
//!   that is all zeros is not written: the kernel reads a page of zeros as never written, so
//!   it stays a hole, and blocks the VHDX does not have are not read at all. Only what Android
//!   wrote takes room on the host's disk.
//! - The VHDX is read as its log's replay leaves it ([`crate::vhdx::Replayed`]): a VM that
//!   ended uncleanly leaves changes in its log only. The VHDX is never written.
//! - The disk is read and written a megabyte at a time: the disk is never in memory.
//! - The files are made under other names and renamed once they are whole and flushed, so a
//!   carry that ends midway leaves no disk, and the next carry begins again. A carry replaces
//!   what an earlier one made, so the result is always the VM's data as it is now.
//! - The VM's disk stays where it is. Removing it, once 2.0 has booted from the carried data,
//!   is the update's next step, not this one's.
//! - The image version the VM's data is from is carried beside the new disk, so the rule that
//!   an older Android does not boot a newer Android's data applies as it did. Data from a newer
//!   Android than the image to boot is not carried.
//! - Android's storage keys are wrapped by KeyMint, under the root key the host keeps for the
//!   user ([`crate::keymint_root`]) and bound to the boot's verified boot state. 2.0 serves the
//!   same root key from the same store and checks the image as the VM's start does, so the keys
//!   open as they did in the VM. The one fact kept per disk, the record that the data was once
//!   booted unverified ([`unverified_boot_record`]), is carried with it.
//!
//! Before the carry starts, [`space_needed`] says how much room it takes and [`bytes_short`] how
//! much more the volume needs, so a carry that cannot finish never begins.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use aes::Aes256;
use dsa_protocol::auth::hmac_sha256;
use sha2::{Digest, Sha512};

use crate::disk::gpt::{self, Partition};
use crate::host_keys::Secret;
use crate::verified_boot::unverified_boot_record;
use crate::vhdx::{ReadAt, Replayed, VirtualDisk};

mod split;

pub use split::content_file;

/// The folder 2.0 keeps the user's disk in, beside the VM's user disk.
pub const KERNEL_DISK_FOLDER: &str = "kernel-disk";
/// The user's disk, in [`KERNEL_DISK_FOLDER`].
pub const DATA_FILE: &str = "data.img";
/// The folder beside [`DATA_FILE`] that holds what `/data`'s regular files hold.
pub const CONTENTS_FOLDER: &str = "contents";
/// The size of the `misc` partition, which the bootloader messages are kept in.
pub const MISC_BYTES: u64 = 1 << 20;
/// The size of the `metadata` partition: the encryption keys' metadata and the checkpoints.
pub const METADATA_BYTES: u64 = 64 << 20;
/// The smallest `userdata` partition a user's disk is made with.
pub const MIN_USERDATA_BYTES: u64 = 1 << 30;
/// The journal of `/data`'s ext4: 128 MiB, what the image's new `/data` is made with. The ext4
/// holds only names and attributes, so what its journal logs does not grow with the volume.
pub const DATA_JOURNAL_BYTES: u64 = 128 << 20;
/// The kernel's name of the writable disk Android's data is on.
pub const DATA_DISK: &str = "data";

/// The kernel's unit of encryption, and of what is left a hole.
pub const PAGE: u64 = 4096;
/// How much of a partition is read at a time.
const CHUNK: usize = 1 << 20;
/// The record of the image version beside a disk.
pub const VERSION_EXTENSION: &str = "image-version";

/// The record of the image version a disk holds Android's data from.
pub fn version_file(disk: &Path) -> PathBuf {
    disk.with_extension(VERSION_EXTENSION)
}

/// The folder 2.0 reads the user's disk from, for the VM's user disk `vm_disk`: beside it.
pub fn kernel_disk_folder(vm_disk: &Path) -> PathBuf {
    vm_disk.parent().map_or_else(
        || PathBuf::from(KERNEL_DISK_FOLDER),
        |dir| dir.join(KERNEL_DISK_FOLDER),
    )
}

/// The data disk's key, made from the KeyMint root key `root` for this purpose alone: knowing
/// it tells nothing of the root key. 2.0 makes it the same way each start.
pub fn data_disk_key(root: &Secret) -> Secret {
    Secret::from_bytes(hmac_sha256(root.bytes(), b"DSA data disk key"))
}

/// The size the user's disk is given on a volume of `volume_bytes`: as large as the volume (in
/// whole MiB), and never smaller than the least a disk is made with.
///
/// `/data` says the volume's size and free space are its own, while ext4 keeps the room of
/// every file on this disk: a disk smaller than the volume would refuse writes that the free
/// space says fit.
pub fn disk_bytes_for_volume(volume_bytes: u64) -> u64 {
    (MISC_BYTES + METADATA_BYTES + MIN_USERDATA_BYTES).max(volume_bytes & !((1 << 20) - 1))
}

/// The room the carry of `disk` (the VM's user disk, read through its log) takes on the host's
/// disk, at most: every block the VHDX holds of `misc`, `metadata` and `userdata`. The VM's
/// disk stays while the carry runs, so this much must be free beside it.
pub fn space_needed<F: Read + Seek>(disk: &VirtualDisk<F>, partitions: &[Partition]) -> u64 {
    let layout = disk.layout();
    let mut blocks: Vec<u64> = partitions
        .iter()
        .filter(|p| matches!(p.name.as_str(), "misc" | "metadata" | "userdata") && p.len > 0)
        .flat_map(|p| p.start / layout.block_size..=(p.start + p.len - 1) / layout.block_size)
        .filter(|&block| {
            layout
                .blocks
                .get(block as usize)
                .is_none_or(|place| place.is_some())
        })
        .collect();
    blocks.sort_unstable();
    blocks.dedup();
    blocks.len() as u64 * layout.block_size
}

/// How many bytes more the volume needs before a carry that takes `needed` can start, with
/// `free` bytes free on it: zero when it fits.
pub fn bytes_short(needed: u64, free: u64) -> u64 {
    needed.saturating_sub(free)
}

/// Opens the VM's user disk `vm_disk` with `open` and says how much room its carry takes
/// ([`space_needed`]); `None` when it was never written to.
pub fn space_needed_for<R: Read + Seek>(
    vm_disk: &Path,
    open: impl FnOnce(&Path) -> Result<R, String>,
) -> Result<Option<u64>, String> {
    let read = |why: io::Error| format!("reading {}: {why}", vm_disk.display());
    let mut disk = VirtualDisk::new(Replayed::new(open(vm_disk)?).map_err(read)?).map_err(read)?;
    if gpt::is_blank(&mut Stream::new(&mut disk)).map_err(read)? {
        return Ok(None);
    }
    let partitions = gpt::partitions(&mut Stream::new(&mut disk)).map_err(read)?;
    Ok(Some(space_needed(&disk, &partitions)))
}

/// The keys the kernel encrypts a disk with.
pub struct DiskCipher {
    data: Aes256,
    tweak: Aes256,
}

impl DiskCipher {
    /// The keys of the disk named `disk`, made from `secret`, the key the host gives the kernel
    /// for it.
    pub fn new(secret: &Secret, disk: &str) -> DiskCipher {
        let mut key = hmac_sha512(secret.bytes(), disk.as_bytes());
        let cipher = DiskCipher {
            data: Aes256::new(GenericArray::from_slice(&key[..32])),
            tweak: Aes256::new(GenericArray::from_slice(&key[32..])),
        };
        wipe(&mut key);
        cipher
    }

    /// Encrypts `page`, the disk's page number `number`, in place.
    pub fn encrypt_page(&self, number: u64, page: &mut [u8]) {
        xts_encrypt(&self.data, &self.tweak, number, page);
    }
}

/// AES-XTS encryption of the data unit `unit` (its number, little endian, the tweak) in place:
/// `bytes` is whole 16-byte blocks.
fn xts_encrypt(data: &Aes256, tweak: &Aes256, unit: u64, bytes: &mut [u8]) {
    let mut first = [0u8; 16];
    first[..8].copy_from_slice(&unit.to_le_bytes());
    tweak.encrypt_block(GenericArray::from_mut_slice(&mut first));
    let mut t = u128::from_le_bytes(first);
    for block in bytes.chunks_exact_mut(16) {
        let x = u128::from_le_bytes(block.try_into().expect("a 16-byte block")) ^ t;
        block.copy_from_slice(&x.to_le_bytes());
        data.encrypt_block(GenericArray::from_mut_slice(block));
        let y = u128::from_le_bytes(block.try_into().expect("a 16-byte block")) ^ t;
        block.copy_from_slice(&y.to_le_bytes());
        // The next block's tweak: times x in GF(2^128), little endian.
        t = (t << 1) ^ if t >> 127 != 0 { 0x87 } else { 0 };
    }
    first.fill(0);
}

/// HMAC-SHA512 of `message` under `key`.
fn hmac_sha512(key: &[u8], message: &[u8]) -> [u8; 64] {
    let mut block = [0u8; 128];
    if key.len() > block.len() {
        block[..64].copy_from_slice(&Sha512::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut pad = [0u8; 128];
    for (p, k) in pad.iter_mut().zip(&block) {
        *p = k ^ 0x36;
    }
    let mut inner = Sha512::new();
    inner.update(pad);
    inner.update(message);
    let inner = inner.finalize();
    for (p, k) in pad.iter_mut().zip(&block) {
        *p = k ^ 0x5c;
    }
    let mut outer = Sha512::new();
    outer.update(pad);
    outer.update(inner);
    let mut out = [0u8; 64];
    out.copy_from_slice(&outer.finalize());
    wipe(&mut block);
    wipe(&mut pad);
    out
}

/// Overwrites key bytes before their memory is let go.
fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // A volatile write, so the wipe is not optimised away.
        // SAFETY: a valid, aligned pointer to a byte the slice owns.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

/// Where a VM user's data is and where it goes.
pub struct VmData<'a> {
    /// The VM's user disk.
    pub vm_disk: &'a Path,
    /// The folder 2.0 reads the user's disk from ([`kernel_disk_folder`]).
    pub folder: &'a Path,
    /// The size the disk is made with ([`disk_bytes_for_volume`]).
    pub disk_bytes: u64,
    /// The major Android version of the 2.0 image the data goes to, if known.
    pub image_major: Option<u32>,
    /// The longest journal `/data`'s ext4 keeps ([`DATA_JOURNAL_BYTES`]).
    pub journal_bytes: u64,
}

/// What [`carry_for_v2`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Carry {
    /// Nothing to do: there is no VM disk.
    NotNeeded,
    /// The VM's disk holds nothing 2.0 can take, for the reason given.
    NotCarried(String),
    Carried(Carried),
}

/// Where ext4's superblock keeps the file system's UUID, from the partition's start.
const EXT4_UUID: u64 = 1024 + 0x68;

/// The ID Linux gives an ext4 of this UUID: its two halves, each little endian, combined.
fn file_system_id(uuid: &[u8; 16]) -> u64 {
    let half = |at: usize| u64::from_le_bytes(uuid[at..at + 8].try_into().unwrap());
    half(0) ^ half(8)
}

/// What was carried.
#[derive(Debug, PartialEq, Eq)]
pub struct Carried {
    /// The partitions' sizes in the VM's disk; `misc` is `None` when it had none.
    pub misc: Option<u64>,
    pub metadata: u64,
    pub userdata: u64,
    /// The kernel's disk's size.
    pub disk_bytes: u64,
    /// The ID Linux gives the file system the data is on (`f_fsid`), which a mount of it shows.
    pub file_system: u64,
    /// The bytes written: what Android wrote, the rest being holes.
    pub written: u64,
    /// Whether the VM's disk had a log, which was replayed as it was read.
    pub replayed_log: bool,
    /// The files whose bytes went to host files, and those bytes.
    pub files: u64,
    pub file_bytes: u64,
    /// The transactions of `/data`'s journal replayed, when the VM left it to replay.
    pub journal: Option<u32>,
    /// `/data`'s journal shortened, from and to these bytes.
    pub journal_bytes: Option<(u64, u64)>,
    /// The image version the data is from.
    pub version: Option<String>,
    pub took: Duration,
}

impl Carried {
    /// A line for the log.
    pub fn describe(&self) -> String {
        let mib = |bytes: u64| bytes as f64 / f64::from(1u32 << 20);
        format!(
            "carried Android's data of the VM to the kernel's disk in {:.1} s: misc {}, \
             metadata {:.1} MiB, userdata {:.1} MiB, a disk of {:.1} MiB of which {:.1} MiB \
             written, {} files with {:.1} MiB in host files{}{}{}{}",
            self.took.as_secs_f64(),
            self.misc
                .map_or_else(|| "none".to_owned(), |b| format!("{:.1} MiB", mib(b))),
            mib(self.metadata),
            mib(self.userdata),
            mib(self.disk_bytes),
            mib(self.written),
            self.files,
            mib(self.file_bytes),
            self.journal.map_or_else(String::new, |n| {
                format!(", {n} transactions of /data's journal replayed")
            }),
            self.journal_bytes.map_or_else(String::new, |(from, to)| {
                format!(
                    ", /data's journal shortened from {:.1} to {:.1} MiB",
                    mib(from),
                    mib(to)
                )
            }),
            if self.replayed_log {
                ", the VM disk's log replayed"
            } else {
                ""
            },
            self.version
                .as_deref()
                .map_or_else(String::new, |v| format!(", from image {v}")),
        )
    }
}

/// Carries the Android data of `from.vm_disk` into the shape 2.0 boots from, in `from.folder`
/// ([`Carry`]), replacing what an earlier carry left there. `open` opens the VM's disk to read,
/// refusing it while something writes it; `key` gives the data disk's key
/// ([`data_disk_key`]), asked only when there is something to carry and let go once the keys
/// are made; `make_sparse` makes the new, empty file sparse, so its size takes no room.
pub fn carry_for_v2<R: Read + Seek>(
    from: &VmData<'_>,
    open: impl FnOnce(&Path) -> Result<R, String>,
    key: impl FnOnce() -> Result<Secret, String>,
    make_sparse: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Carry, String> {
    let data = from.folder.join(DATA_FILE);
    if !from.vm_disk.exists() {
        return Ok(Carry::NotNeeded);
    }
    let version = fs::read_to_string(version_file(from.vm_disk))
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let held = version
        .as_deref()
        .and_then(crate::update::versions::major_of_version);
    if let (Some(held), Some(image)) = (held, from.image_major) {
        if held > image {
            return Ok(Carry::NotCarried(format!(
                "{} holds Android {held} data, which Android {image} cannot read, so it is not \
                 carried",
                from.vm_disk.display()
            )));
        }
    }
    let started = Instant::now();
    let read = |why: io::Error| format!("reading {}: {why}", from.vm_disk.display());
    let replayed = Replayed::new(open(from.vm_disk)?).map_err(read)?;
    let replayed_log = replayed.replayed_a_log();
    let mut disk = VirtualDisk::new(replayed).map_err(read)?;
    if gpt::is_blank(&mut Stream::new(&mut disk)).map_err(read)? {
        return Ok(Carry::NotCarried(format!(
            "{} was never written to, so it holds no data",
            from.vm_disk.display()
        )));
    }
    let partitions = gpt::partitions(&mut Stream::new(&mut disk)).map_err(read)?;
    let find = |name: &str| partitions.iter().find(|p| p.name == name).cloned();
    let lacks = |name: &str| {
        format!(
            "{} has no {name} partition, so Android's data cannot be carried from it",
            from.vm_disk.display()
        )
    };
    let misc = find("misc");
    let metadata = find("metadata").ok_or_else(|| lacks("metadata"))?;
    let userdata = find("userdata").ok_or_else(|| lacks("userdata"))?;
    for (part, slot) in [
        (misc.as_ref(), MISC_BYTES),
        (Some(&metadata), METADATA_BYTES),
    ] {
        if let Some(part) = part.filter(|p| p.len > slot) {
            return Err(format!(
                "the {} partition of {} is {} bytes, more than the {slot} the kernel's disk has \
                 for it",
                part.name,
                from.vm_disk.display(),
                part.len
            ));
        }
    }
    let first = MISC_BYTES + METADATA_BYTES;
    let file_system = {
        let mut uuid = [0u8; 16];
        let mut stream = Stream::new(&mut disk);
        stream
            .seek(SeekFrom::Start(userdata.start + EXT4_UUID))
            .and_then(|_| stream.read_exact(&mut uuid))
            .map_err(read)?;
        file_system_id(&uuid)
    };
    let disk_bytes = from
        .disk_bytes
        .max(first + userdata.len.next_multiple_of(PAGE));
    fs::create_dir_all(from.folder)
        .map_err(|why| format!("creating {}: {why}", from.folder.display()))?;
    // What an earlier carry made, whole or midway, is thrown away first, and the copy begins
    // again: the VM's data may have changed since, and host files mean nothing without the
    // disk they were made with. Until the last rename there is no disk, so 2.0 never finds
    // half of one.
    let making = from.folder.join(format!("{DATA_FILE}.new"));
    for file in [
        making.clone(),
        data.clone(),
        version_file(&data),
        unverified_boot_record(&data),
    ] {
        match fs::remove_file(&file) {
            Err(why) if why.kind() != io::ErrorKind::NotFound => {
                return Err(format!("removing {}: {why}", file.display()))
            }
            _ => {}
        }
    }
    let contents = from.folder.join(CONTENTS_FOLDER);
    let making_contents = from.folder.join(format!("{CONTENTS_FOLDER}.new"));
    for folder in [&contents, &making_contents] {
        remove_folder(folder)?;
    }
    let copied = (|| {
        File::create(&making).map_err(|why| format!("creating {}: {why}", making.display()))?;
        // Sparse before it has a size, so the size and the holes take no room.
        make_sparse(&making)?;
        let mut target = OpenOptions::new()
            .write(true)
            .open(&making)
            .map_err(|why| format!("opening {}: {why}", making.display()))?;
        let write = |why: io::Error| format!("writing {}: {why}", making.display());
        target.set_len(disk_bytes).map_err(write)?;
        // The files' bytes first, flushed, so the disk that names them is never there without
        // them.
        fs::create_dir_all(&making_contents)
            .map_err(|why| format!("creating {}: {why}", making_contents.display()))?;
        let found = split::split(&mut disk, &userdata, &making_contents, from.journal_bytes)?;
        let cipher = {
            let secret = key()?;
            DiskCipher::new(&secret, DATA_DISK)
        };
        let mut buf = vec![0u8; CHUNK];
        let mut written = 0;
        let slots = [
            (misc.as_ref(), 0, false),
            (Some(&metadata), MISC_BYTES, false),
            (Some(&userdata), first, true),
        ];
        for (part, slot, split) in slots {
            if let Some(part) = part {
                let fix = split.then_some(&found);
                written +=
                    copy_partition(&mut disk, part, slot, &cipher, &mut target, &mut buf, fix)
                        .map_err(|why| {
                            format!(
                                "carrying the {} partition of {} to {}: {why}",
                                part.name,
                                from.vm_disk.display(),
                                making.display()
                            )
                        })?;
            }
        }
        target.sync_all().map_err(write)?;
        Ok::<_, String>((written, found))
    })();
    let (written, found) = match copied {
        Ok(done) => done,
        Err(why) => {
            let _ = fs::remove_file(&making);
            let _ = fs::remove_dir_all(&making_contents);
            return Err(why);
        }
    };
    // The version first, so a whole disk always has it beside it.
    let carried_version = version_file(&data);
    match &version {
        Some(version) => write_flushed(&carried_version, version.as_bytes())
            .map_err(|why| format!("writing {}: {why}", carried_version.display()))?,
        None => match fs::remove_file(&carried_version) {
            Err(why) if why.kind() != io::ErrorKind::NotFound => {
                return Err(format!("removing {}: {why}", carried_version.display()))
            }
            _ => {}
        },
    }
    // KeyMint opens the carried keys under the same root key and the same verified boot as in
    // the VM, and is let to upgrade the keys of an unverified boot exactly when it was there:
    // the record that the data was booted unverified goes with the data.
    let vm_record = unverified_boot_record(from.vm_disk);
    let carried_record = unverified_boot_record(&data);
    match fs::read(&vm_record) {
        Ok(record) => write_flushed(&carried_record, &record)
            .map_err(|why| format!("writing {}: {why}", carried_record.display()))?,
        Err(why) if why.kind() == io::ErrorKind::NotFound => {
            match fs::remove_file(&carried_record) {
                Err(why) if why.kind() != io::ErrorKind::NotFound => {
                    return Err(format!("removing {}: {why}", carried_record.display()))
                }
                _ => {}
            }
        }
        Err(why) => return Err(format!("reading {}: {why}", vm_record.display())),
    }
    // The host files first: a disk without them is never there, and host files without a disk
    // are thrown away by the next carry, which begins again.
    fs::rename(&making_contents, &contents).map_err(|why| {
        format!(
            "moving {} to {}: {why}",
            making_contents.display(),
            contents.display()
        )
    })?;
    fs::rename(&making, &data)
        .map_err(|why| format!("moving {} to {}: {why}", making.display(), data.display()))?;
    Ok(Carry::Carried(Carried {
        misc: misc.map(|p| p.len),
        metadata: metadata.len,
        userdata: userdata.len,
        disk_bytes,
        file_system,
        written,
        replayed_log,
        files: found.files,
        file_bytes: found.bytes,
        journal: found.replay.as_ref().map(|r| r.transactions),
        journal_bytes: found
            .journal
            .as_ref()
            .map(|s| (s.from * found.block_bytes, s.to * found.block_bytes)),
        version,
        took: started.elapsed(),
    }))
}

/// Writes the small file `path` and flushes it to the host's disk.
fn write_flushed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Removes `folder` and what it holds, if it is there.
fn remove_folder(folder: &Path) -> Result<(), String> {
    match fs::remove_dir_all(folder) {
        Err(why) if why.kind() != io::ErrorKind::NotFound => {
            Err(format!("removing {}: {why}", folder.display()))
        }
        _ => Ok(()),
    }
}

/// Copies `part` of `disk` to the kernel's disk `target` at `slot`, each page encrypted and
/// pages of zeros left out; returns the bytes written. With `split`, the partition is `/data`'s
/// ext4, which goes as the split leaves it ([`split::fix_chunk`]).
fn copy_partition<F: Read + Seek>(
    disk: &mut VirtualDisk<F>,
    part: &Partition,
    slot: u64,
    cipher: &DiskCipher,
    target: &mut File,
    buf: &mut [u8],
    split: Option<&split::Split>,
) -> io::Result<u64> {
    let mut written = 0;
    let mut done = 0;
    let mut cursor = 0;
    while done < part.len {
        let n = (part.len - done).min(buf.len() as u64) as usize;
        let at = part.start + done;
        // A chunk the VHDX holds no block of reads as zeros: it is not read.
        let present = {
            let layout = disk.layout();
            let (first, last) = (
                at / layout.block_size,
                (at + n as u64 - 1) / layout.block_size,
            );
            (first..=last).any(|block| {
                layout
                    .blocks
                    .get(block as usize)
                    .is_none_or(|place| place.is_some())
            })
        };
        let present = present || split.is_some_and(|s| split::replayed_in(s, done, n as u64));
        if present {
            let whole = n.next_multiple_of(PAGE as usize);
            disk.read_exact_at(at, &mut buf[..n])?;
            if let Some(found) = split {
                split::fix_chunk(found, &mut cursor, disk, part.start, done, &mut buf[..n])?;
            }
            buf[n..whole].fill(0);
            written += write_pages(&mut buf[..whole], (slot + done) / PAGE, cipher, target)?;
        }
        done += n as u64;
    }
    Ok(written)
}

/// Writes the pages of `bytes` that are not all zeros, encrypted, at page `first` of `target`
/// on; returns the bytes written.
fn write_pages(
    bytes: &mut [u8],
    first: u64,
    cipher: &DiskCipher,
    target: &mut File,
) -> io::Result<u64> {
    let size = PAGE as usize;
    let pages = bytes.len() / size;
    let mut written = 0;
    let mut run: Option<usize> = None;
    for page in 0..=pages {
        let data = page < pages
            && bytes[page * size..(page + 1) * size]
                .iter()
                .any(|&b| b != 0);
        if data {
            cipher.encrypt_page(
                first + page as u64,
                &mut bytes[page * size..(page + 1) * size],
            );
            run.get_or_insert(page);
        } else if let Some(start) = run.take() {
            target.seek(SeekFrom::Start((first + start as u64) * PAGE))?;
            target.write_all(&bytes[start * size..page * size])?;
            written += ((page - start) * size) as u64;
        }
    }
    Ok(written)
}

/// A [`ReadAt`] read as a stream, which the partition table reader takes.
struct Stream<'a, D> {
    disk: &'a mut D,
    at: u64,
}

impl<'a, D: ReadAt> Stream<'a, D> {
    fn new(disk: &'a mut D) -> Stream<'a, D> {
        Stream { disk, at: 0 }
    }
}

impl<D: ReadAt> Read for Stream<'_, D> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.disk.len().saturating_sub(self.at)) as usize;
        if n > 0 {
            self.disk.read_exact_at(self.at, &mut buf[..n])?;
            self.at += n as u64;
        }
        Ok(n)
    }
}

impl<D: ReadAt> Seek for Stream<'_, D> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.disk.len().checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a seek before the disk's start",
            )
        })?;
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests;
