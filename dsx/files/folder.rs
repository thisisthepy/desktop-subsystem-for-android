//! Folders of the host that the guest's kernel shows as a file system of its own.
//!
//! The kernel asks for a file by the folder's name and the path below it, and the host answers
//! with its own file calls: there is no server, no message and no copy kept here. What the
//! signed-in user may not open, the guest may not either.
//!
//! A path never leaves its folder. Each name on it is checked ([`check_name`]), and what was
//! opened is asked where it really is, after every link was followed. It is asked of the open
//! file and not of the path, so nothing can be put in its place in between. A name is made,
//! removed or moved in a folder that was opened and checked so, and only as that one name.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::file_share::ninep::{check_name, errno, errno_of};

#[cfg(windows)]
#[path = "folder.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "folder.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "folder.macos.rs"]
mod host;

/// Why a call failed: one of Linux's error numbers, which is what the guest is told.
pub type Errno = u32;

/// What a file is.
pub const FILE: u32 = 1;
pub const FOLDER: u32 = 2;

/// What a file is opened to do ([`Folders::open`]): either, or both added up.
pub const READ: u32 = 1;
pub const WRITE: u32 = 2;
/// Added to both: the bytes go between the disk and the caller's memory, past the host's
/// cache, so that they are in memory once. The caller reads and writes whole sectors only,
/// from memory that begins at a multiple of a page.
pub const DIRECT: u32 = 4;

/// The place to write at that is the end of the file, wherever that is by then.
pub const END: u64 = u64::MAX;

/// What the host says of a file, laid out as the guest's kernel reads it.
///
/// `id` and `born` together name the file as long as it exists, whatever it is called: the
/// host gives an id again after a file is gone, but not with the same moment it was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct About {
    pub id: u64,
    /// When the file was made, in nanoseconds since 1970, or 0 on a host that never gives an
    /// id twice.
    pub born: i64,
    /// When the file was read and changed, in nanoseconds since 1970.
    pub read: i64,
    pub changed: i64,
    pub size: u64,
    /// [`FILE`] or [`FOLDER`].
    pub kind: u32,
    /// How many names the file has.
    pub links: u32,
    /// 1 when the host lets nobody write it.
    pub read_only: u32,
    pub unused: u32,
}

/// One name in a folder.
#[derive(Debug, Clone)]
struct Entry {
    id: u64,
    kind: u32,
    name: String,
}

/// How long an entry is before its name, in what [`Folders::list`] writes.
const ENTRY: usize = 16;

struct Shared {
    name: String,
    path: PathBuf,
    /// Where the host says the folder is, as it says it of an open file: found when the folder
    /// is first opened, which is later than the start for a folder the host lets the kernel into
    /// only once the user shares it.
    real: OnceLock<PathBuf>,
}

impl Shared {
    /// Where the host says the folder is, found now if it was not before.
    fn real(&self) -> Result<&PathBuf, Errno> {
        if let Some(real) = self.real.get() {
            return Ok(real);
        }
        let file = host::open(&self.path, host::For::Looking).map_err(number_of)?;
        let real = host::real_path(&file).map_err(number_of)?;
        Ok(self.real.get_or_init(|| real))
    }
}

struct Open {
    file: File,
    folder: usize,
    path: PathBuf,
    /// The file was opened to go past the host's cache.
    direct: bool,
    /// The file's id, when it was opened to be written.
    written: Option<u64>,
    /// The guest set the file's times, and nothing was written since.
    timed: AtomicBool,
    /// The host was told that the file may have holes.
    holes: AtomicBool,
    /// A folder's names as they were when the reading of them began.
    entries: Mutex<Vec<Entry>>,
}

/// The folders one kernel has, and the files it has open in them.
pub struct Folders {
    shared: Vec<Shared>,
    open: Mutex<HashMap<u64, Arc<Open>>>,
    next: AtomicU64,
}

impl Folders {
    /// `folders` are what the guest calls each folder, and where it is on the host.
    ///
    /// A folder that is not there yet, or that the host does not let this process into yet, is
    /// still the guest's by its name: each call about it fails as the host says until the host
    /// lets it in, and works from then on. A folder the user shares while the kernel runs is so.
    pub fn new(folders: &[(String, PathBuf)]) -> io::Result<Self> {
        let shared = folders
            .iter()
            .map(|(name, path)| {
                let path = std::path::absolute(path)?;
                let real = OnceLock::new();
                match host::open(&path, host::For::Looking) {
                    Ok(file) => {
                        let _ = real.set(host::real_path(&file)?);
                    }
                    Err(why)
                        if matches!(
                            why.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                        ) => {}
                    Err(why) => return Err(why),
                }
                Ok(Shared {
                    name: name.clone(),
                    real,
                    path,
                })
            })
            .collect::<io::Result<_>>()?;
        Ok(Self {
            shared,
            open: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
        })
    }

    /// The number of the folder `name`.
    pub fn find(&self, name: &str) -> Result<usize, Errno> {
        self.shared
            .iter()
            .position(|shared| shared.name == name)
            .ok_or(errno::ENOENT)
    }

    /// What the host says of the file at `path` in folder `folder`. A path is the names from
    /// the folder, each after a `/`; the folder itself is `/`.
    pub fn look(&self, folder: usize, path: &[u8]) -> Result<About, Errno> {
        let path = self.below(folder, path)?;
        self.at(folder, &path, host::For::Looking)
            .map(|(_, about)| about)
    }

    /// Whether the last name of `path` is spelled the way the host keeps it. A host that does
    /// not tell large letters from small ones finds a file by other spellings too.
    pub fn is_spelled(&self, folder: usize, path: &[u8]) -> Result<bool, Errno> {
        host::is_spelled(&self.below(folder, path)?).map_err(number_of)
    }

    /// Opens the file or folder at `path` in `folder`, for [`READ`], [`WRITE`] or both, and
    /// [`DIRECT`] with both. The number stands for it until [`Folders::close`].
    pub fn open(&self, folder: usize, path: &[u8], how: u32) -> Result<(u64, About), Errno> {
        let path = self.below(folder, path)?;
        let purpose = match (how & READ != 0, how & WRITE != 0, how & DIRECT != 0) {
            (true, true, true) => host::For::Direct,
            (_, _, true) => return Err(errno::EINVAL),
            (true, false, false) => host::For::Reading,
            (false, true, false) => host::For::Writing,
            (true, true, false) => host::For::Both,
            (false, false, false) => host::For::Looking,
        };
        let (file, about) = self.at(folder, &path, purpose)?;
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        let open = Open {
            file,
            folder,
            path,
            direct: matches!(purpose, host::For::Direct),
            written: (how & WRITE != 0).then_some(about.id),
            timed: AtomicBool::new(false),
            holes: AtomicBool::new(false),
            entries: Mutex::new(Vec::new()),
        };
        self.files().insert(number, Arc::new(open));
        Ok((number, about))
    }

    pub fn close(&self, open: u64) {
        let gone = self.files().remove(&open);
        // The host closes the file here, after the lock.
        drop(gone);
    }

    /// What the host says of an open file, also after its name is gone.
    pub fn about(&self, open: u64) -> Result<About, Errno> {
        host::about(&self.known(open)?.file).map_err(number_of)
    }

    /// Reads from byte `at` of an open file, until `into` is full or the file ends.
    pub fn read(&self, open: u64, at: u64, into: &mut [u8]) -> Result<usize, Errno> {
        let open = self.known(open)?;
        if open.direct && host::refuses_direct(at, into.len()) {
            return Err(errno::EINVAL);
        }
        let mut done = 0;
        while done < into.len() {
            match host::read_at(&open.file, at + done as u64, &mut into[done..]) {
                Ok(0) => break,
                Ok(read) => done += read,
                Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                // What was read already is the guest's; it meets the error when it goes on.
                Err(_) if done > 0 => break,
                Err(why) => return Err(number_of(why)),
            }
        }
        Ok(done)
    }

    /// Writes `bytes` to an open file from byte `at` on, or after its last byte ([`END`]), and
    /// returns how many were written: fewer when the disk was full after some.
    pub fn write(&self, open: u64, at: u64, bytes: &[u8]) -> Result<usize, Errno> {
        let open = self.known(open)?;
        if open.direct && host::refuses_direct(at, bytes.len()) {
            return Err(errno::EINVAL);
        }
        if open.timed.swap(false, Ordering::Relaxed) {
            host::time_again(&open.file).map_err(number_of)?;
        }
        let mut done = 0;
        while done < bytes.len() {
            let at = if at == END { END } else { at + done as u64 };
            match host::write_at(&open.file, at, &bytes[done..]) {
                Ok(0) => break,
                Ok(written) => done += written,
                Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                Err(_) if done > 0 => break,
                Err(why) => return Err(number_of(why)),
            }
        }
        Ok(done)
    }

    /// The host's own open file behind `open`, for what is done with it as memory.
    pub fn with_file<T>(
        &self,
        open: u64,
        call: impl FnOnce(&File) -> io::Result<T>,
    ) -> Result<T, Errno> {
        call(&self.known(open)?.file).map_err(number_of)
    }

    /// Makes an open file `size` bytes long.
    pub fn resize(&self, open: u64, size: u64) -> Result<(), Errno> {
        self.known(open)?.file.set_len(size).map_err(number_of)
    }

    /// Returns when what was written to an open file, or the names in an open folder, are on
    /// the disk.
    pub fn sync(&self, open: u64) -> Result<(), Errno> {
        host::sync(&self.known(open)?.file).map_err(number_of)
    }

    /// Makes an empty file or a folder (`kind`) at `path`, where nothing may be yet.
    pub fn make(&self, folder: usize, path: &[u8], kind: u32) -> Result<About, Errno> {
        let (parent, name) = self.parent(folder, path)?;
        let file = host::make(&parent, name, kind == FOLDER).map_err(number_of)?;
        host::about(&file).map_err(number_of)
    }

    /// Takes the name at `path` away, which is a file's or an empty folder's (`kind`). Whoever
    /// has the file open keeps it.
    pub fn remove(&self, folder: usize, path: &[u8], kind: u32) -> Result<(), Errno> {
        let (parent, name) = self.parent(folder, path)?;
        host::remove(&parent, name, kind == FOLDER).map_err(number_of)
    }

    /// Gives what is at `from` the name `to`. What had that name before is gone then, unless
    /// `replace` is false: then the call fails.
    pub fn rename(
        &self,
        folder: usize,
        from: &[u8],
        to: &[u8],
        replace: bool,
    ) -> Result<(), Errno> {
        let (old, old_name) = self.parent(folder, from)?;
        let (new, new_name) = self.parent(folder, to)?;
        host::rename(&old, old_name, &new, new_name, replace).map_err(number_of)
    }

    /// Keeps room on the disk for the `length` bytes from `at` on, and makes the file that long
    /// if it is shorter. The file is as long as before when there is not that much room.
    pub fn reserve(&self, open: u64, at: u64, length: u64) -> Result<(), Errno> {
        host::reserve(&self.known(open)?.file, at, length).map_err(number_of)
    }

    /// Makes the `length` bytes from `at` on zeros and gives the host the room on its disk back.
    /// The file is as long as before. How much comes back at a time is the host's to say: what
    /// is left of it at either end is written over.
    pub fn clear(&self, open: u64, at: u64, length: u64) -> Result<(), Errno> {
        let open = self.known(open)?;
        host::clear(&open.file, &open.holes, at, length).map_err(number_of)
    }

    /// Sets when the file `id` was last read and changed, each if given. `path` is where it is,
    /// or was: another file may have that name by now, and a file without a name is found when
    /// it is open to be written.
    pub fn set_times(
        &self,
        folder: usize,
        path: &[u8],
        id: u64,
        read: Option<i64>,
        changed: Option<i64>,
    ) -> Result<(), Errno> {
        let named = self.named(folder, path, id);
        let writers = self.writers(folder, id);
        match named {
            Ok(file) => host::set_times(&file, read, changed).map_err(number_of)?,
            Err(why) if writers.is_empty() => return Err(why),
            Err(_) => {}
        }
        // A host may note the last write only when the file it was made through is closed, and
        // would put that over the time set here unless it was set through the same one.
        for open in writers {
            host::set_times(&open.file, read, changed).map_err(number_of)?;
            open.timed.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Has the host let nobody write the file `id`, or let its owner again. `path` is as for
    /// [`Folders::set_times`].
    pub fn set_read_only(
        &self,
        folder: usize,
        path: &[u8],
        id: u64,
        on: bool,
    ) -> Result<(), Errno> {
        match self.named(folder, path, id) {
            Ok(file) => host::set_read_only(&file, on).map_err(number_of),
            Err(why) => {
                let writers = self.writers(folder, id);
                let open = writers.first().ok_or(why)?;
                host::set_read_only(&open.file, on).map_err(number_of)
            }
        }
    }

    /// The file at `path`, open to be changed, when it is the one with `id`.
    fn named(&self, folder: usize, path: &[u8], id: u64) -> Result<File, Errno> {
        let path = self.below(folder, path)?;
        let (file, about) = self.at(folder, &path, host::For::Changing)?;
        if about.id != id {
            return Err(errno::ENOENT);
        }
        Ok(file)
    }

    /// Where the file `id` is open to be written.
    fn writers(&self, folder: usize, id: u64) -> Vec<Arc<Open>> {
        self.files()
            .values()
            .filter(|open| open.folder == folder && open.written == Some(id))
            .cloned()
            .collect()
    }

    /// Writes the names of an open folder from number `from` on into `into`, as many as fit,
    /// and returns how many bytes they took: 0 after the last. Each is its id (8 bytes), its
    /// kind and the length of its name (4 bytes each), and the name, and begins at a multiple
    /// of 8. Names are read from the host when `from` is 0.
    ///
    /// Left out is what the guest could not open: a name that is not one, what leads out of
    /// the folder, and what is neither a file nor a folder.
    pub fn list(&self, open: u64, from: u64, into: &mut [u8]) -> Result<usize, Errno> {
        let open = self.known(open)?;
        let mut entries = open.entries.lock().unwrap_or_else(|held| held.into_inner());
        if from == 0 {
            *entries = host::names(&open.file, &open.path)
                .map_err(number_of)?
                .into_iter()
                .filter_map(|found| self.entry(&open, found))
                .collect();
        }
        let mut done = 0;
        for entry in entries.iter().skip(from as usize) {
            let end = done + ENTRY + entry.name.len();
            let next = end.next_multiple_of(8);
            if next > into.len() {
                if done == 0 {
                    return Err(errno::EINVAL);
                }
                break;
            }
            into[done..done + 8].copy_from_slice(&entry.id.to_ne_bytes());
            into[done + 8..done + 12].copy_from_slice(&entry.kind.to_ne_bytes());
            into[done + 12..done + 16].copy_from_slice(&(entry.name.len() as u32).to_ne_bytes());
            into[done + ENTRY..end].copy_from_slice(entry.name.as_bytes());
            into[end..next].fill(0);
            done = next;
        }
        Ok(done)
    }

    /// The size of the disk that folder `folder` is on, and what is free of it for the user.
    pub fn space(&self, folder: usize) -> Result<(u64, u64), Errno> {
        let shared = self.shared.get(folder).ok_or(errno::ENOENT)?;
        host::space(&shared.path).map_err(number_of)
    }

    fn entry(&self, open: &Open, found: host::Found) -> Option<Entry> {
        let name = found.name.to_str()?;
        check_name(name).ok()?;
        let (id, kind) = match found.is {
            Some(is) => is,
            // A link: what matters is where it leads.
            None => {
                let path = open.path.join(name);
                let (_, about) = self.at(open.folder, &path, host::For::Looking).ok()?;
                (about.id, about.kind)
            }
        };
        Some(Entry {
            id,
            kind,
            name: name.to_owned(),
        })
    }

    /// Where `path` of `folder` is on the host.
    fn below(&self, folder: usize, path: &[u8]) -> Result<PathBuf, Errno> {
        let shared = self.shared.get(folder).ok_or(errno::ENOENT)?;
        let path = std::str::from_utf8(path).map_err(|_| errno::ENOENT)?;
        let mut whole = shared.path.clone();
        for name in path.split('/').filter(|name| !name.is_empty()) {
            // The host has no file of a name it does not take.
            check_name(name).map_err(|why| match why {
                errno::ENAMETOOLONG => why,
                _ => errno::ENOENT,
            })?;
            whole.push(name);
        }
        Ok(whole)
    }

    /// The folder that the last name of `path` is in, open and checked, and that name.
    fn parent<'a>(&self, folder: usize, path: &'a [u8]) -> Result<(File, &'a str), Errno> {
        let path = std::str::from_utf8(path).map_err(|_| errno::EINVAL)?;
        let (parent, name) = path.rsplit_once('/').ok_or(errno::EINVAL)?;
        check_name(name)?;
        let parent = self.below(folder, parent.as_bytes())?;
        let (file, about) = self.at(folder, &parent, host::For::Looking)?;
        if about.kind != FOLDER {
            return Err(errno::ENOTDIR);
        }
        Ok((file, name))
    }

    fn at(
        &self,
        folder: usize,
        path: &std::path::Path,
        purpose: host::For,
    ) -> Result<(File, About), Errno> {
        let shared = self.shared.get(folder).ok_or(errno::ENOENT)?;
        let top = shared.real()?;
        let file = host::open(path, purpose).map_err(number_of)?;
        let real = host::real_path(&file).map_err(number_of)?;
        if !host::is_below(&real, top) {
            return Err(errno::EACCES);
        }
        let about = host::about(&file).map_err(number_of)?;
        Ok((file, about))
    }

    fn known(&self, open: u64) -> Result<Arc<Open>, Errno> {
        self.files().get(&open).cloned().ok_or(errno::EBADF)
    }

    fn files(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<Open>>> {
        self.open.lock().unwrap_or_else(|held| held.into_inner())
    }
}

fn number_of(why: io::Error) -> Errno {
    host::number_of(&why).unwrap_or_else(|| errno_of(why))
}
