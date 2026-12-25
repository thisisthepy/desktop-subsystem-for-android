//! [`DurableFiles`] on Windows, for the service that moves, backs up and restores a user's data
//! in a folder the user can change: every folder worked in is held as itself while it is worked
//! in, no link is followed ([`crate::safe_fs`]), and what a call did is on the disk when it
//! returns.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use dsa_host_core::durable_files::DurableFiles;
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

use crate::safe_fs::{
    check_plain_file, flush_folder, read_plain_file, remove_plain_file, write_plain_file,
    GuardedDir,
};

/// The largest file read whole: a setting, a sealed key or a journal is far smaller.
const MOST: u64 = 64 << 20;

/// The computer's files.
pub struct WindowsFiles;

fn folder_of(path: &Path) -> Result<&Path, String> {
    path.parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))
}

/// Gives the file or folder at `from` the name `to` on the same volume, on the disk when it
/// returns. Replaces a file at `to` only with `replace`.
pub fn move_file(from: &Path, to: &Path, replace: bool) -> Result<(), String> {
    let wide = |path: &Path| -> Vec<u16> {
        path.as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect()
    };
    let flags = if replace {
        MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING
    } else {
        MOVEFILE_WRITE_THROUGH
    };
    // SAFETY: two NUL-terminated paths.
    if unsafe { MoveFileExW(wide(from).as_ptr(), wide(to).as_ptr(), flags) } == 0 {
        return Err(format!(
            "moving {} to {}: {}",
            from.display(),
            to.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Puts the names in `folder` and in every folder below it on the disk.
pub fn flush_folders(folder: &Path) -> Result<(), String> {
    let read = |e: io::Error| format!("reading {}: {e}", folder.display());
    for entry in fs::read_dir(folder).map_err(read)? {
        let entry = entry.map_err(read)?;
        if entry.file_type().map_err(read)?.is_dir() {
            flush_folders(&entry.path())?;
        }
    }
    flush_folder(folder)
}

impl DurableFiles for WindowsFiles {
    fn exists(&self, path: &Path) -> bool {
        // Anything but a plain "not there" is something: a caller that asks is about to take
        // its place, or to give up what is there.
        !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
    }

    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        let bytes = read_plain_file(path, MOST + 1)?;
        if bytes
            .as_ref()
            .is_some_and(|bytes| bytes.len() as u64 > MOST)
        {
            return Err(format!(
                "{} is too large to be what it is for",
                path.display()
            ));
        }
        Ok(bytes)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let folder = folder_of(path)?;
        let _guard = GuardedDir::open(folder)?;
        let mut name = path.as_os_str().to_os_string();
        name.push(".new");
        let new = PathBuf::from(name);
        write_plain_file(&new, bytes)?;
        check_plain_file(path)?;
        move_file(&new, path, true)?;
        flush_folder(folder)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
        let (old, new) = (folder_of(from)?, folder_of(to)?);
        let _guards = [GuardedDir::open(old)?, GuardedDir::open(new)?];
        check_plain_file(from)?;
        move_file(from, to, false)?;
        flush_folder(new)?;
        flush_folder(old)
    }

    fn create_folder(&self, path: &Path) -> Result<(), String> {
        if fs::symlink_metadata(path).is_err() {
            let folder = folder_of(path)?;
            if !self.exists(folder) {
                self.create_folder(folder)?;
            }
            let _guard = GuardedDir::open(folder)?;
            match fs::create_dir(path) {
                Err(e) if e.kind() != ErrorKind::AlreadyExists => {
                    return Err(format!("creating {}: {e}", path.display()))
                }
                _ => flush_folder(folder)?,
            }
        }
        GuardedDir::open(path).map(|_| ())
    }

    fn remove_file(&self, path: &Path) -> Result<(), String> {
        let folder = folder_of(path)?;
        if self.exists(folder) && remove_plain_file(path)? {
            flush_folder(folder)?;
        }
        Ok(())
    }

    fn remove_folder(&self, path: &Path) -> Result<(), String> {
        if !self.exists(path) {
            return Ok(());
        }
        let folder = folder_of(path)?;
        let _guard = GuardedDir::open(folder)?;
        // A link in its place is refused; one inside it is removed itself, never what it leads
        // to.
        drop(GuardedDir::open(path)?);
        fs::remove_dir_all(path).map_err(|e| format!("removing {}: {e}", path.display()))?;
        flush_folder(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn fr56_the_moves_file_operations_replace_nothing_and_follow_no_link() {
        let dir = std::env::temp_dir().join(format!("dsa-durable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let files = WindowsFiles;
        let folder = dir.join("a").join("b");
        files.create_folder(&folder).unwrap();
        files.create_folder(&folder).unwrap();
        let file = folder.join("one");
        assert_eq!(files.read(&file).unwrap(), None);
        files.write(&file, b"first, longer").unwrap();
        files.write(&file, b"second").unwrap();
        assert_eq!(files.read(&file).unwrap().unwrap(), b"second");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1, "no .new stays");

        let other = dir.join("other");
        files.write(&other, b"kept").unwrap();
        assert!(files.rename(&file, &other).is_err());
        assert_eq!(files.read(&other).unwrap().unwrap(), b"kept");
        files.rename(&file, &dir.join("two")).unwrap();
        assert!(!files.exists(&file) && files.exists(&dir.join("two")));

        // A junction in a folder that is removed leads nowhere, and one in a folder's place is
        // refused.
        let real = dir.join("real");
        files.create_folder(&real).unwrap();
        files.write(&real.join("data"), b"data").unwrap();
        let link = |at: &Path| {
            let made = Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &at.to_string_lossy(),
                    &real.to_string_lossy(),
                ])
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        };
        link(&folder.join("junction"));
        files.remove_folder(&dir.join("a")).unwrap();
        files.remove_folder(&dir.join("a")).unwrap();
        let place = dir.join("place");
        link(&place);
        assert!(files.remove_folder(&place).is_err());
        assert!(files.create_folder(&place).is_err());
        assert!(files.write(&place.join("data"), b"x").is_err());
        assert_eq!(files.read(&real.join("data")).unwrap().unwrap(), b"data");

        files.remove_file(&dir.join("two")).unwrap();
        files.remove_file(&dir.join("two")).unwrap();
        fs::remove_dir(&place).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fr56_every_folder_of_the_carried_data_is_flushed() {
        let dir = std::env::temp_dir().join(format!("dsa-flush-{}", std::process::id()));
        fs::create_dir_all(dir.join("contents").join("0")).unwrap();
        flush_folders(&dir).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(flush_folders(&dir).is_err());
    }
}
