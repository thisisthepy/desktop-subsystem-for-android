//! A backup of a user's Android data as one file: their whole VM disk with the records kept
//! beside it, written where the user picks and put back by [`Restore`].
//!
//! ```text
//! 8 bytes    "DSABKUP1"
//! 4 bytes    the length of the header, little endian
//! header     JSON: the format, when and by which DSA it was made, the image version the data is
//!            from, and the parts that follow, each a name and a size
//! parts      each part's bytes, one after another
//! 32 bytes   SHA-256 of everything before it
//! ```
//!
//! The parts are those of [`UserFiles`]: the disk, the records that describe it, and the KeyMint
//! root key as the credential store sealed it. Android's storage on the disk opens only with that
//! key, and the seal opens only for the same Windows, macOS or Linux account on the same
//! computer, so the file gives nobody else the data, and it is restored to the account it was
//! made from. It is for going back; the app data backup ([`crate::backup`]) is what moves to
//! another computer.
//!
//! Nothing is ever half done. A backup is written under another name beside the one picked, read
//! back whole and compared with its hash, and only then given its name. A restore unpacks into a
//! folder of its own beside the disk, checks the hash and flushes it, and writes a file that says
//! it is whole ([`READY`]); only then do the files change places, each with one rename. Ended
//! anywhere, the next start of the service finishes the change when that file is there and throws
//! the unpacked files away when it is not ([`finish_restore`]), so what Android starts with is
//! always the whole old data or the whole backup.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::durable_files::DurableFiles;
use crate::host_keys::{sealed_path, KeyPurpose};
use crate::verified_boot::unverified_boot_record;

const MAGIC: &[u8; 8] = b"DSABKUP1";
/// The format of the header this build reads and writes.
pub const FORMAT: u32 = 1;
/// The longest header read, so a damaged length asks for no more memory than this.
const MAX_HEADER: u32 = 64 * 1024;
/// How much is copied at a time.
const CHUNK: usize = 1 << 20;
/// The part that holds the VM's disk.
pub const DISK: &str = "disk";
/// The part that holds the image version the data is from.
pub const IMAGE_VERSION: &str = "image-version";
/// The part that holds the sealed KeyMint root key.
pub const KEYMINT_ROOT_KEY: &str = "keymint-root-key";
/// The ending the settings offer for the file.
pub const EXTENSION: &str = "dsabackup";

/// The folder beside the disk a restore unpacks into.
const STAGE_FOLDER: &str = "restore.new";
/// The folder beside the disk the files a restore replaces go to, until it is done.
const REPLACED_FOLDER: &str = "restore.old";
/// The file in [`STAGE_FOLDER`] that says every part is there, whole and on the disk.
pub const READY: &str = "ready.json";

/// The files that make up a user's Android data in the VM structure, by the name each has in a
/// backup. Every place that moves, keeps or removes a user's data takes them from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserFiles {
    /// The folder they are all in or below.
    pub root: PathBuf,
    /// The VM's disk.
    pub disk: PathBuf,
}

impl UserFiles {
    /// The files of the user whose VM disk is `disk`.
    pub fn of_disk(disk: &Path) -> UserFiles {
        UserFiles {
            root: disk.parent().map(Path::to_path_buf).unwrap_or_default(),
            disk: disk.to_path_buf(),
        }
    }

    /// The disk and the records that describe it, each its name in a backup and its path: what
    /// has to be together for the data to be what it was.
    pub fn disk_and_records(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            (DISK, self.disk.clone()),
            (IMAGE_VERSION, self.disk.with_extension("image-version")),
            ("fitted-size", self.disk.with_extension("fitted-size")),
            ("returned-size", self.disk.with_extension("returned-size")),
            ("unverified-boot", unverified_boot_record(&self.disk)),
        ]
    }

    /// The folder of the sealed keys.
    pub fn keys(&self) -> PathBuf {
        self.root.join("keys")
    }

    /// The sealed KeyMint root key.
    pub fn keymint_root_key(&self) -> PathBuf {
        sealed_path(&self.keys(), KeyPurpose::KeyMintRoot)
    }

    /// Everything a backup holds.
    pub fn all(&self) -> Vec<(&'static str, PathBuf)> {
        let mut all = self.disk_and_records();
        all.push((KEYMINT_ROOT_KEY, self.keymint_root_key()));
        all
    }
}

/// One part of a backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub name: String,
    pub size: u64,
}

/// What a backup says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub format: u32,
    /// When it was made, in seconds since 1970.
    pub made_at: u64,
    /// The version of DSA that made it.
    pub dsa_version: String,
    /// The image version the data is from, when it was recorded.
    #[serde(default)]
    pub image_version: Option<String>,
    pub parts: Vec<Part>,
}

impl Header {
    /// The size of the data in it.
    pub fn bytes(&self) -> u64 {
        self.parts.iter().map(|part| part.size).sum()
    }
}

/// A file to back up, opened by the platform so that nothing writes it meanwhile.
pub struct Source {
    pub name: &'static str,
    pub file: File,
    pub size: u64,
}

/// The size of the backup of `sources`, all but the header, which is far below [`MAX_HEADER`].
pub fn space_needed(sources: &[Source]) -> u64 {
    sources.iter().map(|source| source.size).sum::<u64>() + u64::from(MAX_HEADER)
}

/// Writes the backup of `sources` to `out` and flushes it to the disk. `progress` is told the
/// bytes of the parts written so far, out of [`space_needed`].
pub fn write_backup(
    sources: Vec<Source>,
    out: &mut File,
    header: &mut Header,
    progress: &dyn Fn(u64),
) -> Result<(), String> {
    if !sources.iter().any(|source| source.name == DISK) {
        return Err("there is no Android data to back up: Android has never been started".into());
    }
    header.format = FORMAT;
    header.parts = sources
        .iter()
        .map(|source| Part {
            name: source.name.into(),
            size: source.size,
        })
        .collect();
    let text = serde_json::to_vec(header).expect("the header serialises");
    if text.len() > MAX_HEADER as usize {
        return Err("the backup's header is too long".into());
    }
    let wrote = |e: io::Error| format!("writing the backup: {e}");
    let mut hash = Sha256::new();
    let mut put = |bytes: &[u8]| {
        hash.update(bytes);
        out.write_all(bytes).map_err(wrote)
    };
    put(MAGIC)?;
    put(&(text.len() as u32).to_le_bytes())?;
    put(&text)?;
    let mut buffer = vec![0u8; CHUNK];
    let mut done = 0;
    for mut source in sources {
        let mut left = source.size;
        while left > 0 {
            let n = left.min(CHUNK as u64) as usize;
            source
                .file
                .read_exact(&mut buffer[..n])
                .map_err(|e| format!("reading the {} to back it up: {e}", source.name))?;
            put(&buffer[..n])?;
            left -= n as u64;
            done += n as u64;
            progress(done);
        }
    }
    let digest = hash.finalize();
    out.write_all(&digest).map_err(wrote)?;
    out.sync_all().map_err(wrote)
}

/// Takes the next bytes of a part of a backup as it is read; none when the part ends.
type TakePart<'a> = dyn FnMut(&Part, &[u8]) -> Result<(), String> + 'a;

/// Reads a backup from its start to its end, giving each part's bytes to `part` as they come
/// (its name, and the next bytes; none when the part ends), and checks its hash at the end.
/// What `part` was given means nothing until this returns its header.
fn read_through(
    input: &mut dyn Read,
    part: &mut TakePart<'_>,
    progress: &dyn Fn(u64),
) -> Result<Header, String> {
    let read = |e: io::Error| match e.kind() {
        io::ErrorKind::UnexpectedEof => "the backup file is cut short".to_string(),
        _ => format!("reading the backup file: {e}"),
    };
    let mut hash = Sha256::new();
    let mut magic = [0u8; 12];
    input.read_exact(&mut magic).map_err(read)?;
    if &magic[..8] != MAGIC {
        return Err("this file is not a DSA backup".into());
    }
    hash.update(magic);
    let length = u32::from_le_bytes(magic[8..].try_into().expect("4 bytes"));
    if length > MAX_HEADER {
        return Err("the backup file is damaged: its header is too long".into());
    }
    let mut text = vec![0u8; length as usize];
    input.read_exact(&mut text).map_err(read)?;
    hash.update(&text);
    let version: serde_json::Value = serde_json::from_slice(&text)
        .map_err(|e| format!("the backup file is damaged: its header: {e}"))?;
    if version["format"] != FORMAT {
        return Err(format!(
            "the backup file has format {}, and this DSA reads format {FORMAT}",
            version["format"]
        ));
    }
    let header: Header = serde_json::from_value(version)
        .map_err(|e| format!("the backup file is damaged: its header: {e}"))?;
    let mut buffer = vec![0u8; CHUNK];
    let mut done = 0;
    for each in &header.parts {
        let mut left = each.size;
        while left > 0 {
            let n = left.min(CHUNK as u64) as usize;
            input.read_exact(&mut buffer[..n]).map_err(read)?;
            hash.update(&buffer[..n]);
            part(each, &buffer[..n])?;
            left -= n as u64;
            done += n as u64;
            progress(done);
        }
        part(each, &[])?;
    }
    let mut stored = [0u8; 32];
    input.read_exact(&mut stored).map_err(read)?;
    if hash.finalize().as_slice() != stored {
        return Err("the backup file is damaged: its bytes do not match its checksum".into());
    }
    if input.read(&mut [0u8]).map_err(read)? != 0 {
        return Err("the backup file is damaged: something follows its end".into());
    }
    Ok(header)
}

/// Reads the whole backup and checks it against its hash.
pub fn verify_backup(input: &mut dyn Read, progress: &dyn Fn(u64)) -> Result<Header, String> {
    read_through(input, &mut |_, _| Ok(()), progress)
}

/// Whether `input` begins as a backup does, whole or not.
pub fn is_backup(input: &mut dyn Read) -> bool {
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic).is_ok() && &magic == MAGIC
}

/// Refuses a backup whose data an Android `major` cannot read: that Android would have to erase
/// it. A major that is not known refuses nothing.
pub fn fits_android(header: &Header, major: Option<u32>) -> Result<(), String> {
    let held = header
        .image_version
        .as_deref()
        .and_then(crate::update::versions::major_of_version);
    match (held, major) {
        (Some(held), Some(major)) if held > major => Err(format!(
            "the backup holds the data of Android {held}, which the Android {major} of this DSA \
             cannot read; change to Android {held} in the settings first"
        )),
        _ => Ok(()),
    }
}

/// What [`READY`] says: the parts that were in the backup. A file of [`UserFiles`] that is not
/// among them was not there when the backup was made, and goes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    parts: Vec<String>,
}

/// A backup being put back in place of the data in `files`.
pub struct Restore<'a> {
    files: UserFiles,
    disk: &'a dyn DurableFiles,
}

impl<'a> Restore<'a> {
    pub fn new(files: UserFiles, disk: &'a dyn DurableFiles) -> Restore<'a> {
        Restore { files, disk }
    }

    /// The folder the backup is unpacked into. The sealed key is in it under the name it has in
    /// the keys folder, so the platform can check that it opens before anything is replaced.
    pub fn stage(&self) -> PathBuf {
        self.files.root.join(STAGE_FOLDER)
    }

    fn staged(&self, path: &Path) -> PathBuf {
        self.stage().join(path.file_name().unwrap_or_default())
    }

    /// Unpacks `input` beside the data, and says what it holds. Nothing of the data in use is
    /// touched. `create` makes the new, empty file at the path it is given.
    pub fn unpack(
        &self,
        input: &mut dyn Read,
        create: &dyn Fn(&Path) -> Result<File, String>,
        progress: &dyn Fn(u64),
    ) -> Result<Header, String> {
        // An earlier restore that ended: finished when it was whole, thrown away when not.
        self.finish()?;
        self.disk.create_folder(&self.stage())?;
        let places = self.files.all();
        let mut open: Option<File> = None;
        let header = read_through(
            input,
            &mut |part, bytes| {
                let path = places
                    .iter()
                    .find(|(name, _)| *name == part.name)
                    .map(|(_, path)| self.staged(path))
                    .ok_or_else(|| {
                        format!(
                            "the backup holds {:?}, which this DSA does not know",
                            part.name
                        )
                    })?;
                if open.is_none() {
                    open = Some(create(&path)?);
                }
                let wrote = |e: io::Error| format!("writing {}: {e}", path.display());
                if bytes.is_empty() {
                    let file = open.take().expect("the part's file was just opened");
                    return file.sync_all().map_err(wrote);
                }
                open.as_mut()
                    .expect("the part's file was just opened")
                    .write_all(bytes)
                    .map_err(wrote)
            },
            progress,
        )
        .and_then(|header| {
            if header.parts.iter().any(|part| part.name == DISK) {
                Ok(header)
            } else {
                Err("the backup holds no Android disk".into())
            }
        });
        if header.is_err() {
            drop(open);
            let _ = self.disk.remove_folder(&self.stage());
        }
        header
    }

    /// Throws away what [`Restore::unpack`] unpacked.
    pub fn discard(&self) -> Result<(), String> {
        self.disk.remove_folder(&self.stage())
    }

    /// Puts what was unpacked in place of the data in use. From the moment [`READY`] is written
    /// the restore happens: ended before it is done, [`finish_restore`] does the rest.
    pub fn apply(&self, header: &Header) -> Result<(), String> {
        let ready = Ready {
            parts: header.parts.iter().map(|part| part.name.clone()).collect(),
        };
        self.disk.write(
            &self.stage().join(READY),
            &serde_json::to_vec(&ready).expect("the names serialise"),
        )?;
        self.finish().map(|_| ())
    }

    /// Finishes or throws away a restore that ended. Says whether the data is the backup's now.
    fn finish(&self) -> Result<bool, String> {
        let stage = self.stage();
        let replaced = self.files.root.join(REPLACED_FOLDER);
        let Some(ready) = self.disk.read(&stage.join(READY))? else {
            if self.disk.exists(&stage) {
                self.disk.remove_folder(&stage)?;
            }
            // Left when the last thing a finished restore did was cut short.
            if self.disk.exists(&replaced) {
                self.disk.remove_folder(&replaced)?;
            }
            return Ok(false);
        };
        let ready: Ready = serde_json::from_slice(&ready)
            .map_err(|e| format!("reading {}: {e}", stage.join(READY).display()))?;
        self.disk.create_folder(&replaced)?;
        for (name, path) in self.files.all() {
            let staged = self.staged(&path);
            let waits = self.disk.exists(&staged);
            let gone = !ready.parts.iter().any(|part| part == name);
            // The file in place is the old one for as long as the new one waits, or when the
            // backup has none.
            if (waits || gone) && self.disk.exists(&path) {
                let aside = replaced.join(path.file_name().unwrap_or_default());
                self.disk.rename(&path, &aside)?;
            }
            if waits {
                if let Some(folder) = path.parent() {
                    self.disk.create_folder(folder)?;
                }
                self.disk.rename(&staged, &path)?;
            }
        }
        // The word that it is whole goes first: without it, what is left of both folders is
        // thrown away, and the data in place is the backup's.
        self.disk.remove_file(&stage.join(READY))?;
        self.disk.remove_folder(&stage)?;
        self.disk.remove_folder(&replaced)?;
        Ok(true)
    }
}

/// Finishes a restore of the data in `files` that ended before it was done, or throws away what
/// it had unpacked. Called when the service starts, before the user's Android does. Says whether
/// the data is the backup's now.
pub fn finish_restore(files: &UserFiles, disk: &dyn DurableFiles) -> Result<bool, String> {
    Restore::new(files.clone(), disk).finish()
}

#[cfg(test)]
mod tests;
