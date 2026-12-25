//! The few file operations that moving a user's data is made of, each durable when it returns:
//! a power cut after it does not take it back, and one during it leaves what was there before
//! or what comes after, never half of one.
//!
//! The rules of what is moved when are in the core ([`crate::data_backup`], [`crate::v2_move`]);
//! the platform supplies these operations, since putting a folder's names on the disk and
//! refusing to follow a link differ between systems.

use std::path::Path;

/// File operations that are on the disk when they return.
pub trait DurableFiles {
    /// Whether there is anything at `path`. A link is there, whatever it leads to.
    fn exists(&self, path: &Path) -> bool;
    /// The small file at `path`, or `None` when there is none.
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, String>;
    /// Makes the small file at `path` hold `bytes`, replacing what was there in one step.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String>;
    /// Moves the file or folder at `from` to `to`, on the same volume. Refuses to replace
    /// anything that is at `to`.
    fn rename(&self, from: &Path, to: &Path) -> Result<(), String>;
    /// Makes the folder at `path` and those above it.
    fn create_folder(&self, path: &Path) -> Result<(), String>;
    /// Removes the file at `path`, if there is one.
    fn remove_file(&self, path: &Path) -> Result<(), String>;
    /// Removes the folder at `path` with all that is in it, if there is one, following no link.
    /// Ended midway, it leaves some of it.
    fn remove_folder(&self, path: &Path) -> Result<(), String>;
}

#[cfg(test)]
pub(crate) mod faulty {
    //! A power cut at any step, for tests: the operations work until a set number of them has
    //! been done, and every one after that fails without touching the disk.

    use std::cell::Cell;
    use std::fs;
    use std::io::ErrorKind;
    use std::path::Path;

    use super::DurableFiles;

    /// What a cut operation says.
    pub const CUT: &str = "the power went out";

    pub struct FaultyFiles {
        /// The operations left before the cut; `None` when there is none.
        left: Cell<Option<u32>>,
    }

    impl FaultyFiles {
        pub fn sound() -> FaultyFiles {
            FaultyFiles {
                left: Cell::new(None),
            }
        }

        /// Files whose power goes out after `steps` changes.
        pub fn cut_after(steps: u32) -> FaultyFiles {
            FaultyFiles {
                left: Cell::new(Some(steps)),
            }
        }

        /// Whether the power has gone out.
        pub fn is_cut(&self) -> bool {
            self.left.get() == Some(0)
        }

        /// Counts one change, or refuses it.
        pub fn step(&self) -> Result<(), String> {
            match self.left.get() {
                Some(0) => Err(CUT.into()),
                Some(n) => {
                    self.left.set(Some(n - 1));
                    Ok(())
                }
                None => Ok(()),
            }
        }
    }

    impl DurableFiles for FaultyFiles {
        fn exists(&self, path: &Path) -> bool {
            fs::symlink_metadata(path).is_ok()
        }
        fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
            match fs::read(path) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
        fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
            self.step()?;
            fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
        }
        fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
            self.step()?;
            if self.exists(to) {
                return Err(format!("{} is there already", to.display()));
            }
            fs::rename(from, to).map_err(|e| format!("{}: {e}", from.display()))
        }
        fn create_folder(&self, path: &Path) -> Result<(), String> {
            self.step()?;
            fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))
        }
        fn remove_file(&self, path: &Path) -> Result<(), String> {
            self.step()?;
            match fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            }
        }
        /// One file at a time, so a cut leaves half a folder.
        fn remove_folder(&self, path: &Path) -> Result<(), String> {
            let entries = match fs::read_dir(path) {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                other => other.map_err(|e| e.to_string())?,
            };
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    self.remove_folder(&entry.path())?;
                } else {
                    self.remove_file(&entry.path())?;
                }
            }
            self.step()?;
            fs::remove_dir(path).map_err(|e| e.to_string())
        }
    }
}
