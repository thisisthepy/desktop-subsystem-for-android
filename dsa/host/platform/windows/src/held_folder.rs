//! A folder the service works in, held open from the root of its drive down for as long as the
//! work takes.
//!
//! - Every folder on the way is opened as itself and must be at the path asked for. A link (a
//!   junction, a symbolic link, a mount point) is refused, never followed. While a folder is
//!   held, no program can move, replace or remove it.
//! - Whatever is opened in a held folder has its own real path checked. A folder something is
//!   made in holds a file of ours meanwhile ([`HeldFolder::make`]), which Windows removes by
//!   itself when it is closed.
//! - What goes is removed through the handle that was checked. A link in the folder goes as the
//!   link it is, and what it leads to stays.
//!
//! A folder that only stands in for one in the cloud (OneDrive's) carries a mark too, but is no
//! link: what is in it is found at its own path.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::marker::PhantomData;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, GENERIC_WRITE, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileAttributeTagInfo, FileDispositionInfoEx, FileRenameInfo, GetDriveTypeW,
    GetFileInformationByHandleEx, SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO_EX, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
};

use crate::safe_fs::{final_path, information, open_itself, with_long_names};
use crate::safe_paths::same_path;

/// How the names start of the files that keep a held folder from being empty.
const KEEPER: &str = "dsa-service.hold";

/// Whose word a path is, and so where it may lead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// A user's: only a drive of this computer.
    ThisComputer,
    /// An administrator's: a network share too.
    Shares,
}

/// What an open handle is, itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    File,
    /// A junction, a symbolic link or a mount point: its name stands for another place.
    Link,
}

/// What `file` is. A mark (reparse point) whose kind does not stand for another name, such as
/// a file kept in the cloud, does not make it a link.
pub fn kind(file: &File) -> io::Result<Kind> {
    const NAMES_ANOTHER_PLACE: u32 = 0x2000_0000;
    let attributes = information(file)?.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: an open handle and a structure of the size given.
        let known = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle() as HANDLE,
                FileAttributeTagInfo,
                (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        } != 0;
        if !known || tag.ReparseTag & NAMES_ANOTHER_PLACE != 0 {
            return Ok(Kind::Link);
        }
    }
    Ok(if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        Kind::Folder
    } else {
        Kind::File
    })
}

/// `path` for a message: without the `\\?\` the held paths start with.
pub fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

fn said(doing: &str, path: &Path, why: impl std::fmt::Display) -> String {
    format!("{doing} {}: {why}", shown(path))
}

/// Opens what is at `path` itself, and refuses it when it is really somewhere else. `None` when
/// nothing is there.
fn open_at(path: &Path, access: u32, share: u32) -> Result<Option<File>, String> {
    let file = match open_itself(path, access, share) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(said("opening", path, e)),
    };
    at(&file, path)?;
    Ok(Some(file))
}

/// Refuses `file` unless it is at `path`. Its real path.
fn at(file: &File, path: &Path) -> Result<PathBuf, String> {
    let real = final_path(file).map_err(|e| said("reading", path, e))?;
    if !same_path(&real, path) && !same_path(&real, &with_long_names(path)) {
        return Err(format!(
            "{} is really {}, so the service leaves it alone",
            shown(path),
            shown(&real)
        ));
    }
    Ok(real)
}

/// Opens the folder at `path` so that it stays there, and its real path.
fn hold(path: &Path) -> Result<Option<(File, PathBuf)>, String> {
    // Reading the folder's list takes part in sharing, so leaving out the right to delete
    // keeps anyone from moving or removing it while it is open.
    let folder = match open_itself(
        path,
        FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
    ) {
        Ok(folder) => folder,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(said("opening", path, e)),
    };
    match kind(&folder).map_err(|e| said("reading", path, e))? {
        Kind::Folder => {}
        Kind::Link => {
            return Err(format!(
                "{} is a link to somewhere else, which the service does not follow",
                shown(path)
            ))
        }
        Kind::File => {
            return Err(format!(
                "{} is a file, where the service expected a folder",
                shown(path)
            ))
        }
    }
    let real = at(&folder, path)?;
    Ok(Some((folder, real)))
}

/// Puts a file in the held folder at `path` that keeps the folder from being empty. It goes when
/// it is closed, also when this process ends.
///
/// Each has a name of its own, as the folder of all users can be held for two of them at once.
pub(crate) fn keep(path: &Path) -> Result<Keeper, String> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let name = OsString::from(format!(
            "{KEEPER}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = path.join(&name);
        let keeper = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&file)
        {
            Ok(keeper) => keeper,
            // Left by a process of the same number when the power went.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(said("holding", path, e)),
        };
        at(&keeper, &file)?;
        return Ok(Keeper {
            name,
            _file: keeper,
        });
    }
}

/// The file [`keep`] made, there for as long as this is.
#[derive(Debug)]
pub(crate) struct Keeper {
    name: OsString,
    _file: File,
}

/// Makes the folder at `path`, whose folder is held and kept, unless it is there, and holds it.
fn make_and_hold(path: &Path) -> Result<(File, PathBuf), String> {
    if let Err(e) = std::fs::create_dir(path) {
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(said("creating", path, e));
        }
    }
    hold(path)?.ok_or_else(|| said("creating", path, "it is gone again"))
}

/// Whether `name` is one name in a folder: no way to another folder, and no stream of a file.
fn is_one_name(name: &OsStr) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(only)), None) if only == name
    ) && !name.to_string_lossy().contains(':')
}

/// Removes the name `file` was opened at, through that handle: it is gone once `file` is
/// closed, even when a program still has it open. A folder must be empty.
pub fn remove_open(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // SAFETY: a handle opened with the right to delete, and a structure of the size given.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as HANDLE,
            FileDispositionInfoEx,
            (&disposition as *const FILE_DISPOSITION_INFO_EX).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    let unknown_here = [
        ERROR_INVALID_FUNCTION,
        ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED,
    ];
    match error.raw_os_error() {
        // A drive that is not NTFS removes it the older way.
        Some(code) if unknown_here.contains(&(code as u32)) => {
            crate::safe_fs::delete_open(file).map_err(io::Error::other)
        }
        _ => Err(error),
    }
}

/// Moves the file `file` was opened on, with the right to delete, to `to` on the same drive,
/// through that handle. Nothing at `to` is replaced: it is an error when something is there.
pub fn rename_open(file: &File, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let at = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    // One more, so the name ends in a NUL as well as in its length.
    let size = (at + (name.len() + 1) * 2).max(std::mem::size_of::<FILE_RENAME_INFO>());
    let mut buffer = vec![0u64; size.div_ceil(8)];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the buffer is zeroed, aligned for the structure, and has room for it with the
    // whole name behind it; the handle is open.
    let ok = unsafe {
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            buffer.as_mut_ptr().cast::<u8>().add(at).cast::<u16>(),
            name.len(),
        );
        SetFileInformationByHandle(
            file.as_raw_handle() as HANDLE,
            FileRenameInfo,
            buffer.as_ptr().cast(),
            size as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A folder held with every folder on the way to it; see the module's description. One opened
/// below another (`'above`) relies on that one staying held.
#[derive(Debug)]
pub struct HeldFolder<'above> {
    /// The real path, starting with `\\?\`, so a long one works too.
    path: PathBuf,
    /// The folders opened for it, itself last.
    way: Vec<File>,
    keeper: Option<Keeper>,
    above: PhantomData<&'above ()>,
}

impl HeldFolder<'static> {
    /// Holds the folder at `path`, an absolute path within `reach`, and every folder on the way
    /// to it. `None` when it is not there.
    pub fn open(path: &Path, reach: Reach) -> Result<Option<HeldFolder<'static>>, String> {
        Self::hold_way(path, reach, false)
    }

    /// [`HeldFolder::open`], making each folder that is not there in the one held above it. The
    /// folder holds a file of ours meanwhile.
    pub fn make(path: &Path, reach: Reach) -> Result<HeldFolder<'static>, String> {
        let mut held = Self::hold_way(path, reach, true)?
            .ok_or_else(|| said("opening", path, "no such drive"))?;
        held.keeper = Some(keep(&held.path)?);
        Ok(held)
    }

    fn hold_way(
        path: &Path,
        reach: Reach,
        make: bool,
    ) -> Result<Option<HeldFolder<'static>>, String> {
        let elsewhere = || {
            format!(
                "{} is not a whole path on a drive of this computer",
                shown(path)
            )
        };
        let mut parts = path.components();
        let (root, remote) = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    let letter = letter as char;
                    (format!(r"\\?\{letter}:\").into(), is_remote(letter))
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    let mut root = OsString::from(r"\\?\UNC\");
                    for part in [server, share] {
                        root.push(part);
                        root.push(r"\");
                    }
                    (root, true)
                }
                _ => return Err(elsewhere()),
            },
            _ => return Err(elsewhere()),
        };
        if parts.next() != Some(Component::RootDir) || (remote && reach == Reach::ThisComputer) {
            return Err(elsewhere());
        }
        let Some((root, mut at)) = hold(Path::new(&root))? else {
            return Ok(None);
        };
        let mut way = vec![root];
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(elsewhere());
            };
            let next = at.join(name);
            let (folder, real) = match hold(&next)? {
                Some(there) => there,
                None if !make => return Ok(None),
                None => {
                    let _keeper = keep(&at)?;
                    make_and_hold(&next)?
                }
            };
            way.push(folder);
            at = real;
        }
        Ok(Some(HeldFolder {
            path: at,
            way,
            keeper: None,
            above: PhantomData,
        }))
    }
}

/// Whether the drive `letter` is another computer's folder.
fn is_remote(letter: char) -> bool {
    const DRIVE_REMOTE: u32 = 4;
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: a NUL-terminated path.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

impl HeldFolder<'_> {
    /// Its real path, starting with `\\?\`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Another handle of the folder itself, with the rights `access`.
    pub fn itself(&self, access: u32) -> Result<File, String> {
        open_at(
            &self.path,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )?
        .ok_or_else(|| said("opening", &self.path, "it is gone"))
    }

    fn one(&self, name: &OsStr) -> Result<PathBuf, String> {
        if !is_one_name(name) {
            return Err(format!(
                "{name:?} is not a name in {}, so it is left alone",
                shown(&self.path)
            ));
        }
        Ok(self.path.join(name))
    }

    /// The folder `name` in this one, held too. `None` when it is not there.
    pub fn below(&self, name: &OsStr) -> Result<Option<HeldFolder<'_>>, String> {
        Ok(hold(&self.one(name)?)?.map(|(folder, path)| HeldFolder {
            path,
            way: vec![folder],
            keeper: None,
            above: PhantomData,
        }))
    }

    /// The folder `name` in this one, made when it is not there, and held to work in.
    pub fn make_below(&self, name: &OsStr) -> Result<HeldFolder<'_>, String> {
        let path = self.one(name)?;
        let _keeper = match self.keeper {
            Some(_) => None,
            None => Some(keep(&self.path)?),
        };
        let (folder, path) = make_and_hold(&path)?;
        let keeper = Some(keep(&path)?);
        Ok(HeldFolder {
            path,
            way: vec![folder],
            keeper,
            above: PhantomData,
        })
    }

    /// The names of what is in it.
    pub fn names(&self) -> Result<Vec<OsString>, String> {
        let read = |e| said("reading", &self.path, e);
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&self.path).map_err(read)? {
            let name = entry.map_err(read)?.file_name();
            if self
                .keeper
                .as_ref()
                .is_none_or(|keeper| keeper.name != name)
            {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// The plain file `name` in it as text, at most `most` bytes of it. `None` when it is not
    /// there.
    pub fn read_text(&self, name: &OsStr, most: u64) -> Result<Option<String>, String> {
        let path = self.one(name)?;
        crate::safe_fs::read_plain_file(&path, most)?
            .map(|bytes| String::from_utf8(bytes).map_err(|e| said("reading", &path, e)))
            .transpose()
    }

    /// Opens `name` in it, itself, with the rights `access` besides reading what it is, while
    /// others may go on using it. `None` when it is not there.
    pub fn open_entry(&self, name: &OsStr, access: u32) -> Result<Option<File>, String> {
        open_at(
            &self.one(name)?,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )
    }

    /// Makes the file `name` in it, which must not be there, to write it and to move or remove
    /// it through the same handle.
    pub fn create(&self, name: &OsStr) -> Result<File, String> {
        let path = self.one(name)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .map_err(|e| said("creating", &path, e))?;
        if let Err(why) = at(&file, &path) {
            let _ = remove_open(&file);
            return Err(why);
        }
        Ok(file)
    }

    /// Removes `name` from it: a file, a folder with everything in it, or a link, which goes
    /// without what it leads to. What is in the folder is treated the same way. Says whether
    /// it was there.
    pub fn remove(&self, name: &OsStr) -> Result<bool, String> {
        remove_at(self.one(name)?)
    }

    /// Removes the folder when nothing is in it. Says whether it is gone.
    pub fn remove_if_empty(self) -> Result<bool, String> {
        let HeldFolder {
            path,
            mut way,
            keeper,
            above: _,
        } = self;
        drop(keeper);
        // Its own handle, which keeps it there; the folders above stay held.
        drop(way.pop());
        let Some(folder) = open_at(
            &path,
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )?
        else {
            return Ok(true);
        };
        match remove_open(&folder) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
            Err(e) => Err(said("removing", &path, e)),
        }
    }
}

/// A folder being removed: held, with the names in it still to go.
struct Going {
    folder: File,
    path: PathBuf,
    names: Vec<OsString>,
}

/// Removes what is at `path`, in a held folder; see [`HeldFolder::remove`].
fn remove_at(path: PathBuf) -> Result<bool, String> {
    let mut going: Vec<Going> = Vec::new();
    let was_there = remove_or_enter(path, &mut going)?;
    while let Some(folder) = going.last_mut() {
        if let Some(name) = folder.names.pop() {
            let next = folder.path.join(name);
            remove_or_enter(next, &mut going)?;
        } else if let Some(empty) = going.pop() {
            remove_open(&empty.folder).map_err(|e| said("removing", &empty.path, e))?;
        }
    }
    Ok(was_there)
}

/// Removes the file or the link at `path`, or holds the folder there and adds it to `going`.
fn remove_or_enter(path: PathBuf, going: &mut Vec<Going>) -> Result<bool, String> {
    crate::bounded::step().map_err(|e| said("removing", &path, e))?;
    let itself = DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let Some(entry) = open_at(&path, itself, share | FILE_SHARE_DELETE)? else {
        return Ok(false);
    };
    let is_folder = |file: &File| -> Result<bool, String> {
        kind(file)
            .map(|kind| kind == Kind::Folder)
            .map_err(|e| said("reading", &path, e))
    };
    if !is_folder(&entry)? {
        remove_open(&entry).map_err(|e| said("removing", &path, e))?;
        return Ok(true);
    }
    drop(entry);
    // Opened again so that it stays there while what is in it goes, and looked at again.
    let Some(folder) = open_at(&path, itself | FILE_LIST_DIRECTORY | FILE_TRAVERSE, share)? else {
        return Ok(true);
    };
    let mut names = Vec::new();
    if is_folder(&folder)? {
        let read = |e| said("reading", &path, e);
        for entry in std::fs::read_dir(&path).map_err(read)? {
            names.push(entry.map_err(read)?.file_name());
        }
    }
    going.push(Going {
        folder,
        path,
        names,
    });
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const HERE: Reach = Reach::ThisComputer;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-held-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn junction(link: &Path, to: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    fn name(text: &str) -> &OsStr {
        OsStr::new(text)
    }

    #[test]
    fn nfr5_a_held_folder_and_every_folder_above_it_stay_where_they_are() {
        let dir = scratch("stay");
        let inner = dir.join("a").join("b");
        fs::create_dir_all(&inner).unwrap();
        let held = HeldFolder::open(&inner, HERE).unwrap().unwrap();
        assert!(same_path(held.path(), &fs::canonicalize(&inner).unwrap()));
        assert!(fs::rename(&inner, dir.join("a").join("c")).is_err());
        assert!(fs::rename(dir.join("a"), dir.join("c")).is_err());
        assert!(fs::remove_dir(&inner).is_err());
        drop(held);
        fs::rename(dir.join("a"), dir.join("c")).unwrap();
        assert!(
            HeldFolder::open(&inner, HERE).unwrap().is_none(),
            "not there"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_a_link_on_the_way_is_refused() {
        let dir = scratch("way");
        let other = dir.join("other");
        fs::create_dir_all(other.join("b")).unwrap();
        junction(&dir.join("a"), &other);
        for path in [dir.join("a"), dir.join("a").join("b")] {
            let why = HeldFolder::open(&path, HERE).unwrap_err();
            assert!(why.contains("link to somewhere else"), "{why}");
            let why = HeldFolder::make(&path, HERE).unwrap_err();
            assert!(why.contains("link to somewhere else"), "{why}");
        }
        assert!(HeldFolder::make(&dir.join("a").join("new"), HERE).is_err());
        assert!(!other.join("new").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_only_whole_paths_on_a_drive_are_held() {
        for path in [
            r"\\server.invalid\share\DSA",
            r"\\?\UNC\server.invalid\share\DSA",
            r"\\.\C:\Users",
            r"C:Users",
            r"\Users",
            r"Users",
            r"C:\Users\..\Windows",
        ] {
            assert!(HeldFolder::open(Path::new(path), HERE).is_err(), "{path}");
        }
    }

    #[test]
    fn nfr5_a_folder_is_made_below_held_ones_and_holds_a_file_meanwhile() {
        let dir = scratch("make");
        let inner = dir.join("a").join("b");
        let held = HeldFolder::make(&inner, HERE).unwrap();
        let keepers = |folder: &Path| -> Vec<PathBuf> {
            fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(KEEPER))
                .map(|entry| entry.path())
                .collect()
        };
        assert_eq!(keepers(&inner).len(), 1);
        assert!(
            fs::remove_file(&keepers(&inner)[0]).is_err(),
            "nobody else removes it"
        );
        let another = HeldFolder::make(&inner, HERE).unwrap();
        assert_eq!(keepers(&inner).len(), 2, "held twice at once");
        drop(another);
        assert!(held.names().unwrap().is_empty(), "it is not the user's");
        let below = held.make_below(name("c")).unwrap();
        assert_eq!(keepers(&inner.join("c")).len(), 1);
        drop(below);
        assert!(keepers(&inner.join("c")).is_empty());
        assert!(keepers(&dir.join("a")).is_empty());
        assert!(held.remove(name("c")).unwrap());
        assert!(held.remove_if_empty().unwrap());
        assert!(!inner.exists());
        assert!(dir.join("a").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_removing_takes_files_folders_and_links_but_nothing_a_link_leads_to() {
        let dir = scratch("remove");
        let other = dir.join("other");
        fs::create_dir_all(other.join("deep")).unwrap();
        fs::write(other.join("deep").join("kept.txt"), b"kept").unwrap();
        let root = dir.join("DSA");
        fs::create_dir_all(root.join("logs").join("old")).unwrap();
        fs::write(root.join("logs").join("old").join("a.log"), b"x").unwrap();
        fs::write(root.join("file"), b"x").unwrap();
        let locked = root.join("read-only");
        fs::write(&locked, b"x").unwrap();
        let mut rights = fs::metadata(&locked).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(&locked, rights).unwrap();
        junction(&root.join("link"), &other);
        junction(&root.join("logs").join("link"), &other);
        let gone = dir.join("gone");
        fs::create_dir(&gone).unwrap();
        junction(&root.join("dangling"), &gone);
        fs::remove_dir(&gone).unwrap();

        let held = HeldFolder::open(&root, HERE).unwrap().unwrap();
        let names = held.names().unwrap();
        assert_eq!(names.len(), 5, "{names:?}");
        for entry in names {
            assert!(held.remove(&entry).unwrap(), "{entry:?}");
        }
        assert!(!held.remove(name("nothing")).unwrap());
        for bad in ["..", ".", "", r"..\other", r"logs\old", "file:stream"] {
            assert!(held.remove(name(bad)).is_err(), "{bad:?}");
        }
        assert!(held.remove_if_empty().unwrap());
        assert!(!root.exists());
        assert_eq!(
            fs::read(other.join("deep").join("kept.txt")).unwrap(),
            b"kept"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_a_folder_with_something_in_it_is_not_removed_as_empty() {
        let dir = scratch("not-empty");
        fs::write(dir.join("android.vhdx"), b"disk").unwrap();
        let held = HeldFolder::open(&dir, HERE).unwrap().unwrap();
        assert!(!held.remove_if_empty().unwrap());
        assert_eq!(fs::read(dir.join("android.vhdx")).unwrap(), b"disk");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_a_file_moves_through_its_handle_and_replaces_nothing() {
        let dir = scratch("rename");
        let held = HeldFolder::make(&dir, HERE).unwrap();
        fs::write(dir.join("a"), b"a").unwrap();
        fs::write(dir.join("taken"), b"taken").unwrap();
        let file = held.open_entry(name("a"), DELETE).unwrap().unwrap();
        assert!(rename_open(&file, &held.path().join("taken")).is_err());
        rename_open(&file, &held.path().join("a longer name than before.txt")).unwrap();
        drop(file);
        assert!(!dir.join("a").exists());
        assert_eq!(
            fs::read(dir.join("a longer name than before.txt")).unwrap(),
            b"a"
        );
        assert_eq!(fs::read(dir.join("taken")).unwrap(), b"taken");
        assert!(held.create(name("taken")).is_err());
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_a_path_longer_than_260_characters_is_removed_too() {
        let dir = scratch("long");
        let mut deep = fs::canonicalize(&dir).unwrap();
        for _ in 0..12 {
            deep.push("a name of about thirty letters");
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("file"), b"x").unwrap();
        let held = HeldFolder::open(&dir, HERE).unwrap().unwrap();
        assert!(held.remove(name("a name of about thirty letters")).unwrap());
        assert!(held.remove_if_empty().unwrap());
        assert!(!dir.exists());
    }
}
