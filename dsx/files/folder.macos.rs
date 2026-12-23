//! The host's file calls behind [`super::Folders`], on macOS.
//!
//! macOS has the calls Linux has under other names, and some it has not: a file is opened to be
//! looked at only (`O_EVTONLY`), it says where it is itself (`F_GETPATH`), room is taken with
//! `F_PREALLOCATE` and given back with `F_PUNCHHOLE`, and its error numbers past 34 are not
//! Linux's.

use std::ffi::{CStr, CString, OsString};
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::{About, Errno, FILE, FOLDER};
use crate::file_share::ninep::errno;

/// What a file is opened for.
#[derive(Clone, Copy)]
pub(super) enum For {
    Looking,
    Reading,
    Writing,
    Both,
    /// Read and written past the host's cache.
    Direct,
    /// Its times and whether it may be written.
    Changing,
}

pub(super) fn open(path: &Path, purpose: For) -> Result<File> {
    let file = OpenOptions::new()
        // Rust refuses an open with no access mode, and `O_EVTONLY` goes with the read-only
        // mode, so a file opened to be looked at is opened for reading as Linux's is.
        .read(!matches!(purpose, For::Writing))
        .write(matches!(purpose, For::Writing | For::Both | For::Direct))
        .custom_flags(match purpose {
            // Open without the right to read it, as Linux's `O_PATH`.
            For::Looking | For::Changing => libc::O_EVTONLY,
            // A pipe would otherwise wait for its other end; `about` then refuses it.
            _ => libc::O_NONBLOCK,
        })
        .open(path)?;
    if matches!(purpose, For::Direct) {
        // SAFETY: an open file; the call only changes how it is cached.
        said(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) })?;
    }
    Ok(file)
}

/// Where the host says the file is, with every link on the way followed.
pub(super) fn real_path(file: &File) -> Result<PathBuf> {
    let mut path = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: an open file, and a buffer of the length the call writes at most.
    said(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) })?;
    let end = path
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(path.len());
    path.truncate(end);
    Ok(PathBuf::from(OsString::from_vec(path)))
}

pub(super) fn is_below(inner: &Path, root: &Path) -> bool {
    inner.starts_with(root)
}

pub(super) fn about(file: &File) -> Result<About> {
    let about = file.metadata()?;
    let kind = if about.is_dir() {
        FOLDER
    } else if about.is_file() {
        FILE
    } else {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "only files and folders are shown to the guest",
        ));
    };
    let born = about
        .created()
        .ok()
        .and_then(|born| born.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos() as i64);
    let nanoseconds = |seconds: i64, rest: i64| seconds.saturating_mul(1_000_000_000) + rest;
    Ok(About {
        id: about.ino(),
        born,
        read: nanoseconds(about.atime(), about.atime_nsec()),
        changed: nanoseconds(about.mtime(), about.mtime_nsec()),
        size: about.size(),
        kind,
        links: about.nlink() as u32,
        read_only: (about.mode() & 0o222 == 0).into(),
        unused: 0,
    })
}

/// The size of a sector, which a direct read or write begins and ends at a multiple of.
const SECTOR: usize = 512;

/// Whether a direct read or write of `length` bytes at `at` is one the host would refuse. Linux
/// refuses what is not whole sectors, macOS's `F_NOCACHE` takes any, so it is said here.
pub(super) fn refuses_direct(at: u64, length: usize) -> bool {
    (at != super::END && at % SECTOR as u64 != 0) || length % SECTOR != 0
}

pub(super) fn read_at(file: &File, at: u64, into: &mut [u8]) -> Result<usize> {
    file.read_at(into, at)
}

pub(super) fn write_at(file: &File, at: u64, bytes: &[u8]) -> Result<usize> {
    if at != super::END {
        return file.write_at(bytes, at);
    }
    // macOS has no write that appends on its own: the end is read from the open file and the
    // bytes go there. Not through the file's path, which may be another file's by now.
    file.write_at(bytes, file.metadata()?.len())
}

pub(super) fn sync(file: &File) -> Result<()> {
    // Linux's fsync reaches the disk; macOS's needs `F_FULLFSYNC` for that.
    // SAFETY: an open file.
    said(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) })
}

pub(super) fn reserve(file: &File, at: u64, length: u64) -> Result<()> {
    let [Ok(_), Ok(_)] = [at, length].map(libc::off_t::try_from) else {
        return Err(Error::from_raw_os_error(libc::EFBIG));
    };
    let size = file.metadata()?.len();
    let end = at
        .checked_add(length)
        .ok_or_else(|| Error::from_raw_os_error(libc::EFBIG))?;
    if end <= size {
        return Ok(());
    }
    // The room comes first and the file grows once all of it is there, as on Linux.
    let mut store = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: (end - size) as libc::off_t,
        fst_bytesalloc: 0,
    };
    // SAFETY: an open file and a structure the call reads and fills.
    if let Err(why) =
        said(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut store) })
    {
        file.set_len(size)?;
        return Err(why);
    }
    file.set_len(end)
}

pub(super) fn clear(file: &File, _holes: &AtomicBool, at: u64, length: u64) -> Result<()> {
    let [Ok(_), Ok(_)] = [at, length].map(libc::off_t::try_from) else {
        return Err(Error::from_raw_os_error(libc::EFBIG));
    };
    // The host frees whole blocks; the bytes around them are written as zeros.
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut volume: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: an open file and a structure the call fills.
    said(unsafe { libc::fstatfs(file.as_raw_fd(), &mut volume) })?;
    let block = u64::from(volume.f_bsize).max(1);
    let end = at + length;
    let (first, last) = (at.next_multiple_of(block), end / block * block);
    let zeros = |from: u64, to: u64| -> Result<()> {
        let zeros = vec![0u8; (to - from) as usize];
        file.write_all_at(&zeros, from)
    };
    if first >= last {
        return zeros(at, end);
    }
    zeros(at, first)?;
    zeros(last, end)?;
    let hole = libc::fpunchhole_t {
        fp_flags: 0,
        reserved: 0,
        fp_offset: first as libc::off_t,
        fp_length: (last - first) as libc::off_t,
    };
    // SAFETY: an open file and a structure the call reads.
    said(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &hole) })
}

fn said(answer: libc::c_int) -> Result<()> {
    if answer < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

fn child(parent: &File, name: &str, flags: libc::c_int) -> Result<File> {
    let name = CString::new(name)?;
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: an open folder and a name that ends in zero.
    let file = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags, 0o666) };
    said(file)?;
    // SAFETY: the host just opened it, and nothing else owns it.
    Ok(unsafe { File::from_raw_fd(file) })
}

pub(super) fn make(parent: &File, name: &str, folder: bool) -> Result<File> {
    if !folder {
        return child(parent, name, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY);
    }
    let path = CString::new(name)?;
    // SAFETY: an open folder and a name that ends in zero.
    said(unsafe { libc::mkdirat(parent.as_raw_fd(), path.as_ptr(), 0o777) })?;
    child(parent, name, libc::O_EVTONLY | libc::O_DIRECTORY)
}

pub(super) fn remove(parent: &File, name: &str, folder: bool) -> Result<()> {
    let name = CString::new(name)?;
    let flags = if folder { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: an open folder and a name that ends in zero.
    said(unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) })
}

pub(super) fn rename(
    old: &File,
    old_name: &str,
    new: &File,
    new_name: &str,
    replace: bool,
) -> Result<()> {
    let (old_name, new_name) = (CString::new(old_name)?, CString::new(new_name)?);
    // SAFETY: two open folders and names that end in zero.
    said(unsafe {
        libc::renameatx_np(
            old.as_raw_fd(),
            old_name.as_ptr(),
            new.as_raw_fd(),
            new_name.as_ptr(),
            if replace { 0 } else { libc::RENAME_EXCL },
        )
    })
}

/// The structure `getattrlist` reads: which attributes to give.
#[repr(C)]
struct AttrList {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

extern "C" {
    fn getattrlist(
        path: *const libc::c_char,
        list: *mut AttrList,
        buffer: *mut libc::c_void,
        size: usize,
        options: u32,
    ) -> libc::c_int;
}

/// Whether the last name of `path` is spelled as the file's name is kept. A volume of macOS
/// usually finds a name in any case, so it is asked for the name it keeps, without following a
/// link.
pub(super) fn is_spelled(path: &Path) -> Result<bool> {
    const ATTR_BIT_MAP_COUNT: u16 = 5;
    const ATTR_CMN_NAME: u32 = 0x1;
    const FSOPT_NOFOLLOW: u32 = 0x1;
    let Some(name) = path.file_name() else {
        return Ok(true);
    };
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let mut list = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_NAME,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    // A length, then the name's place and length, then the name: at most a name's 1024 bytes.
    let mut buffer = [0u64; 160];
    // SAFETY: a path that ends in zero, a list the call reads and a buffer of the size given.
    said(unsafe {
        getattrlist(
            c_path.as_ptr(),
            &mut list,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer),
            FSOPT_NOFOLLOW,
        )
    })?;
    let bytes: &[u8] =
        // SAFETY: the buffer's own bytes.
        unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), size_of_val(&buffer)) };
    let field = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap_or_default());
    // The name's place counts from where its reference is, 4 bytes into the buffer.
    let (offset, length) = (field(4) as i32, field(8) as usize);
    let start = (4 + offset) as usize;
    let Some(kept) = bytes.get(start..start + length) else {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "the host gave a name past its answer",
        ));
    };
    let kept = CStr::from_bytes_until_nul(kept).map_or(kept, CStr::to_bytes);
    Ok(name.as_bytes() == kept)
}

pub(super) fn set_times(file: &File, read: Option<i64>, changed: Option<i64>) -> Result<()> {
    let time = |time: Option<i64>| libc::timespec {
        tv_sec: time.map_or(0, |time| time.div_euclid(1_000_000_000)),
        tv_nsec: time.map_or(libc::UTIME_OMIT, |time| time.rem_euclid(1_000_000_000)),
    };
    let times = [time(read), time(changed)];
    // Through the open file itself, not the path it had: that may be another file's by now.
    // SAFETY: an open file, and the two times the call reads.
    said(unsafe { libc::futimens(file.as_raw_fd(), times.as_ptr()) })
}

/// The host notes every write.
pub(super) fn time_again(_file: &File) -> Result<()> {
    Ok(())
}

pub(super) fn set_read_only(file: &File, on: bool) -> Result<()> {
    let mode = file.metadata()?.mode() & 0o7777;
    let mode = if on { mode & !0o222 } else { mode | 0o200 };
    // Through the open file itself, not the path it had: that may be another file's by now.
    // SAFETY: an open file.
    said(unsafe { libc::fchmod(file.as_raw_fd(), mode as libc::mode_t) })
}

/// A name in a folder, with its id and kind when the host said them with the name.
pub(super) struct Found {
    pub(super) name: OsString,
    pub(super) is: Option<(u64, u32)>,
}

pub(super) fn names(folder: &File, _path: &Path) -> Result<Vec<Found>> {
    // Read through the open folder, not the path it had: that may be another folder's by now.
    // SAFETY: an open file; the copy is the directory stream's own, closed with it.
    let copy = unsafe { libc::dup(folder.as_raw_fd()) };
    said(copy)?;
    // SAFETY: a descriptor the call takes over on success.
    let stream = unsafe { libc::fdopendir(copy) };
    if stream.is_null() {
        let why = Error::last_os_error();
        // SAFETY: the descriptor was not taken over.
        unsafe { libc::close(copy) };
        return Err(why);
    }
    // SAFETY: a stream that is open; it is read from its start.
    unsafe { libc::rewinddir(stream) };
    let mut found = Vec::new();
    loop {
        // SAFETY: errno is set to 0 so the end is told from an error.
        unsafe { *libc::__error() = 0 };
        // SAFETY: an open stream; the entry is read before the next call.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let why = Error::last_os_error();
            // SAFETY: the stream is open and not used again.
            unsafe { libc::closedir(stream) };
            return match why.raw_os_error() {
                Some(0) | None => Ok(found),
                Some(_) => Err(why),
            };
        }
        // SAFETY: the entry is valid, and its name ends in zero.
        let (name, kind, id) = unsafe {
            let entry = &*entry;
            (
                CStr::from_ptr(entry.d_name.as_ptr()).to_bytes().to_vec(),
                entry.d_type,
                entry.d_ino,
            )
        };
        if name == b"." || name == b".." {
            continue;
        }
        found.push(Found {
            name: OsString::from_vec(name),
            is: match kind {
                libc::DT_DIR => Some((id, FOLDER)),
                libc::DT_REG => Some((id, FILE)),
                _ => None,
            },
        });
    }
}

pub(super) fn space(path: &Path) -> Result<(u64, u64)> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut space: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a path that ends in zero, and a structure the call fills.
    if unsafe { libc::statvfs(path.as_ptr(), &mut space) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok((
        u64::from(space.f_blocks) * space.f_frsize,
        u64::from(space.f_bavail) * space.f_frsize,
    ))
}

/// The host's error numbers up to 34 are Linux's; past them, those a file call gives are told
/// as Linux numbers them.
pub(super) fn number_of(why: &Error) -> Option<Errno> {
    let number = why.raw_os_error()?;
    match number {
        1..=34 => Some(number as Errno),
        libc::ENAMETOOLONG => Some(errno::ENAMETOOLONG),
        libc::ENOTEMPTY => Some(errno::ENOTEMPTY),
        libc::ENOTSUP | libc::EOPNOTSUPP => Some(errno::EOPNOTSUPP),
        libc::EAGAIN => Some(11),
        libc::ELOOP => Some(40),
        libc::EDQUOT => Some(122),
        libc::ENOSYS => Some(38),
        libc::ENOLCK => Some(37),
        libc::ETIMEDOUT => Some(110),
        _ => None,
    }
}
