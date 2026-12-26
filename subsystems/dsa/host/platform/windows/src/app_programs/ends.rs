//! Has Windows start `dsa-notice.exe` before it lets another program end one of Android's processes, so that
//! the process finishes what it does for the kernel first (`dsx_process::told_ends`). Windows goes by file
//! names, and every app's processes have one of their own.
//!
//! The service sets this, as only it makes those files and it has an administrator's rights. It does so
//! before each start of Android, by what is there then, so nothing of it depends on what an earlier release
//! or an installation that failed left. Setup only takes it all back as DSA is removed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use dsx_process::told_ends::{keep, Kept};
use dsx_setup::endings;

use super::maker::Ends;

/// The program that Windows starts, beside DSA's others.
pub const NOTICE: &str = "dsa-notice.exe";

/// The users' names are in one list of the computer's: one of them changes it at a time.
static ONE: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct AppEnds {
    /// DSA's own folder, with the programs of every user's apps below it.
    programs: PathBuf,
    /// The program of the processes that are no app's.
    guest_program: PathBuf,
    /// Windows may be told ([`keep`]).
    trusted: bool,
    /// Windows was told of the names that were there, so it is of each that comes.
    kept: AtomicBool,
}

impl AppEnds {
    /// `by_service` says whether this is the installed service and not a program of the user's, which could
    /// not change the computer's settings.
    pub fn new(programs: &Path, guest_program: &Path, by_service: bool) -> Self {
        // Nothing of DSA's is signed yet, so only who tries out a development build has it.
        let trusted = by_service && crate::VERSION.contains("-dev.");
        Self {
            programs: programs.to_path_buf(),
            guest_program: guest_program.to_path_buf(),
            trusted,
            kept: AtomicBool::new(false),
        }
    }

    /// Has Windows tell of every name that is there and of no other, or of none.
    pub fn all(&self) -> Result<Kept, String> {
        let _one = alone();
        self.all_alone()
    }

    fn all_alone(&self) -> Result<Kept, String> {
        let names: Vec<String> = file_names(&self.programs).into_iter().collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let notice = self.programs.join(NOTICE);
        let kept = keep(&self.guest_program, &names, &notice, self.trusted);
        self.kept.store(kept == Ok(Kept::Told), Ordering::Release);
        kept
    }
}

impl Ends for AppEnds {
    fn comes(&self, program: &Path) -> Result<(), String> {
        let _one = alone();
        let file = program.file_name().and_then(|it| it.to_str());
        match file.filter(|_| self.kept.load(Ordering::Acquire)) {
            Some(file) => endings::set(&[file], &self.programs.join(NOTICE)),
            None => Ok(()),
        }
    }

    fn some_went(&self) -> Result<(), String> {
        let _one = alone();
        match self.kept.load(Ordering::Acquire) {
            // Another user's app may have the same name still.
            true => self.all_alone().map(drop),
            false => Ok(()),
        }
    }
}

/// The file names of the programs that the processes of every user's apps run from, where DSA's are in
/// `programs`.
pub fn file_names(programs: &Path) -> BTreeSet<String> {
    let below = |folder: &Path| std::fs::read_dir(folder).into_iter().flatten().flatten();
    (below(&super::apps_folder(programs)))
        .flat_map(|user| below(&user.path()))
        .filter_map(|app| super::note_in(&app.path()))
        .filter(|note| !note.window_only)
        .map(|note| format!("{}.exe", note.name))
        .collect()
}
