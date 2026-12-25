//! Removing one user's DSA files when DSA is uninstalled, which SYSTEM does for every user.
//!
//! A signed-in user's files are removed with that user's own rights. For a user who is not signed
//! in, and for what a signed-in user could not remove, SYSTEM removes them from folders it holds
//! ([`HeldFolder`]), following no link, and only what that user may remove ([`Rights`]).

use std::ffi::OsStr;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_DELETE_CHILD, READ_CONTROL};

use crate::held_folder::{kind, remove_open, shown, HeldFolder, Kind, Reach};
use crate::paths::{UserDataLocation, UserRoot};
use crate::uninstall::{desktop_shortcuts_in, start_menu_shortcuts_in, MOST_OF_A_NOTE};
use crate::user_rights::Rights;

/// Removes the DSA files of the user with SID `sid`: the Start menu shortcuts in `programs` and
/// the desktop shortcuts that DSA made, and everything in the folder `root` but the Android disk
/// and what belongs to it. Returns what could not be removed, to report; the rest is removed
/// either way.
pub fn remove_users_files(sid: &str, root: &UserRoot, programs: &Path) -> Vec<String> {
    let as_them =
        crate::safe_fs::as_user(sid, || crate::uninstall::remove_user_files(root, programs));
    let theirs = match as_them {
        Ok(problems) if problems.is_empty() => return problems,
        Ok(problems) => problems,
        // Not signed in.
        Err(_) => Vec::new(),
    };
    // The folder an administrator chose for every user may be on a share.
    let chosen = UserDataLocation::recorded().is_ok_and(|location| {
        location.users_dir().is_some()
            && location
                .root_with(sid, &|_| Err(String::new()))
                .is_ok_and(|chosen| &chosen == root)
    });
    let reach = if chosen {
        Reach::Shares
    } else {
        Reach::ThisComputer
    };
    let mut problems = remove_held(sid, root, reach, programs);
    if !problems.is_empty() {
        problems.extend(theirs);
    }
    problems
}

/// [`remove_users_files`] with this process's own rights, in held folders.
fn remove_held(sid: &str, root: &UserRoot, reach: Reach, programs: &Path) -> Vec<String> {
    let folder = match HeldFolder::open(root.dir(), reach) {
        Ok(Some(folder)) => folder,
        Ok(None) => return Vec::new(),
        Err(why) => return vec![why],
    };
    let rights = match Rights::of(sid) {
        Ok(rights) => rights,
        Err(why) => return vec![why],
    };
    let theirs = folder
        .itself(READ_CONTROL)
        .and_then(|itself| rights.allow(&itself, FILE_DELETE_CHILD));
    match theirs {
        Ok(true) => {}
        Ok(false) => {
            return vec![format!(
                "{} stays: {sid} may not remove what is in it",
                shown(folder.path())
            )]
        }
        Err(why) => return vec![why],
    }

    let mut problems = Vec::new();
    let noted = |note: &Path, read: fn(&str) -> Result<Vec<String>, String>| {
        let name = note.file_name().unwrap_or_default();
        match folder.read_text(name, MOST_OF_A_NOTE)? {
            Some(text) => read(&text).map_err(|e| format!("reading {}: {e}", note.display())),
            None => Ok(Vec::new()),
        }
    };
    match noted(&root.start_menu_note(), start_menu_shortcuts_in) {
        Ok(files) => problems.extend(
            files
                .iter()
                .filter_map(|file| remove_shortcut(&rights, programs, OsStr::new(file)).err()),
        ),
        Err(why) => problems.push(why),
    }
    match noted(&root.desktop_shortcuts_note(), desktop_shortcuts_in) {
        Ok(paths) => problems.extend(paths.iter().filter_map(|path| {
            let path = Path::new(path);
            let (parent, file) = (path.parent()?, path.file_name()?);
            remove_shortcut(&rights, parent, file).err()
        })),
        Err(why) => problems.push(why),
    }
    match folder.names() {
        Ok(names) => {
            for name in names {
                if UserRoot::kept_on_uninstall(&name.to_string_lossy()) {
                    continue;
                }
                if let Err(why) = folder.remove(&name) {
                    problems.push(why);
                }
            }
        }
        Err(why) => problems.push(why),
    }
    if let Err(why) = folder.remove_if_empty() {
        problems.push(why);
    }
    problems
}

/// Removes the shortcut `file` in the folder at `parent`, where the user can have moved it, when
/// it is there and that user could remove it.
fn remove_shortcut(rights: &Rights, parent: &Path, file: &OsStr) -> Result<(), String> {
    let stays = |why: &str| format!("the shortcut {} stays: {why}", shown(&parent.join(file)));
    let Some(folder) = HeldFolder::open(parent, Reach::ThisComputer).map_err(|why| stays(&why))?
    else {
        return Ok(());
    };
    let Some(shortcut) = folder
        .open_entry(file, DELETE | READ_CONTROL)
        .map_err(|why| stays(&why))?
    else {
        return Ok(());
    };
    if kind(&shortcut).map_err(|e| stays(&e.to_string()))? == Kind::Folder {
        return Err(stays("it is a folder"));
    }
    let theirs = rights.allow(&shortcut, DELETE)?
        || rights.allow(&folder.itself(READ_CONTROL)?, FILE_DELETE_CHILD)?;
    if !theirs {
        return Err(stays("its user may not remove it"));
    }
    remove_open(&shortcut).map_err(|e| stays(&e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// An account this computer does not have, so it has no right to anything in a user's folder.
    const NOBODY: &str = "S-1-5-21-1111111111-2222222222-3333333333-1001";

    fn me() -> String {
        crate::pipe::current_user_sid().unwrap()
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

    /// A user's folders as DSA leaves them, below a temporary folder.
    struct User {
        dir: PathBuf,
        root: UserRoot,
        programs: PathBuf,
        desktop: PathBuf,
    }

    impl User {
        fn new(name: &str) -> User {
            let dir =
                std::env::temp_dir().join(format!("dsa-uninstall-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let user = User {
                root: UserRoot::in_local_app_data(&dir.join("Local")),
                programs: dir.join("Programs"),
                desktop: dir.join("moved by the user"),
                dir,
            };
            for folder in [
                user.root.logs(),
                user.root.apps().join("org.example"),
                user.root.keys(),
                user.programs.clone(),
                user.desktop.clone(),
            ] {
                fs::create_dir_all(folder).unwrap();
            }
            for file in [
                user.root.android_disk(),
                user.root.android_disk_version(),
                user.root.keys().join("sealed"),
                user.root.logs().join("a.log"),
                user.root.apps().join("org.example").join("app.exe"),
                user.programs.join("Notes.lnk"),
                user.programs.join("Other.lnk"),
                user.shortcut(),
                user.desktop.join("Other.lnk"),
            ] {
                fs::write(file, b"x").unwrap();
            }
            fs::write(
                user.root.start_menu_note(),
                r#"{"shortcuts": {"org.example": "Notes.lnk", "org.bad": "..\\Other.lnk"}}"#,
            )
            .unwrap();
            user.note_desktop(&[&user.shortcut()]);
            user
        }

        fn shortcut(&self) -> PathBuf {
            self.desktop.join("Notes.lnk")
        }

        fn note_desktop(&self, paths: &[&Path]) {
            let shortcuts: serde_json::Map<_, _> = paths
                .iter()
                .enumerate()
                .map(|(n, path)| (n.to_string(), path.to_string_lossy().into()))
                .collect();
            let note = serde_json::json!({"apps": {"org.example": {"shortcuts": shortcuts}}});
            fs::write(self.root.desktop_shortcuts_note(), note.to_string()).unwrap();
        }

        fn left(&self) -> Vec<String> {
            let mut left: Vec<_> = fs::read_dir(self.root.dir())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            left.sort();
            left
        }

        fn only_the_disk_is_left(&self) {
            assert_eq!(
                self.left(),
                ["android.image-version", "android.vhdx", "keys"]
            );
            assert!(self.root.keys().join("sealed").exists());
            assert!(!self.programs.join("Notes.lnk").exists());
            assert!(!self.shortcut().exists(), "found where the user moved it");
            assert!(self.programs.join("Other.lnk").exists(), "not DSA's");
            assert!(self.desktop.join("Other.lnk").exists(), "not DSA's");
        }
    }

    impl Drop for User {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn fr19_a_signed_in_users_files_go_and_their_disk_and_keys_stay() {
        let user = User::new("signed-in");
        let problems = remove_users_files(&me(), &user.root, &user.programs);
        assert_eq!(problems, Vec::<String>::new());
        user.only_the_disk_is_left();
    }

    #[test]
    fn fr19_a_signed_out_users_files_go_and_their_disk_and_keys_stay() {
        let user = User::new("signed-out");
        assert_eq!(
            remove_held(&me(), &user.root, Reach::ThisComputer, &user.programs),
            Vec::<String>::new()
        );
        user.only_the_disk_is_left();
        // Nothing left of DSA's, so nothing to do; and nothing at all for a user without it.
        assert_eq!(
            remove_held(&me(), &user.root, Reach::ThisComputer, &user.programs),
            Vec::<String>::new()
        );
        let nobody = UserRoot::in_local_app_data(&user.dir.join("nobody"));
        assert_eq!(
            remove_held(&me(), &nobody, Reach::ThisComputer, &user.programs),
            Vec::<String>::new()
        );
    }

    #[test]
    fn fr19_a_folder_with_no_disk_goes_entirely() {
        let user = User::new("no-disk");
        fs::remove_file(user.root.android_disk()).unwrap();
        fs::remove_file(user.root.android_disk_version()).unwrap();
        fs::remove_dir_all(user.root.keys()).unwrap();
        assert_eq!(
            remove_held(&me(), &user.root, Reach::ThisComputer, &user.programs),
            Vec::<String>::new()
        );
        assert!(!user.root.dir().exists());
    }

    #[test]
    fn nfr5_a_link_in_place_of_the_users_folder_is_reported_and_not_followed() {
        let user = User::new("root-link");
        let elsewhere = user.dir.join("elsewhere");
        fs::rename(user.root.dir(), &elsewhere).unwrap();
        junction(user.root.dir(), &elsewhere);
        let problems = remove_held(&me(), &user.root, Reach::ThisComputer, &user.programs);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("link to somewhere else"),
            "{problems:?}"
        );
        assert!(elsewhere.join("logs").join("a.log").exists());
        assert!(user.shortcut().exists(), "its note was not read");
    }

    #[test]
    fn nfr5_a_link_in_the_users_folder_goes_without_what_it_leads_to() {
        let user = User::new("inner-link");
        let other = user.dir.join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("kept.txt"), b"kept").unwrap();
        fs::remove_dir_all(user.root.logs()).unwrap();
        junction(&user.root.logs(), &other);
        assert_eq!(
            remove_held(&me(), &user.root, Reach::ThisComputer, &user.programs),
            Vec::<String>::new()
        );
        assert_eq!(fs::read(other.join("kept.txt")).unwrap(), b"kept");
        user.only_the_disk_is_left();
    }

    #[test]
    fn nfr5_a_link_on_the_way_to_a_shortcut_is_reported_and_not_followed() {
        let user = User::new("shortcut-link");
        let other = user.dir.join("other");
        fs::create_dir_all(&other).unwrap();
        for name in ["Desk.lnk", "Notes.lnk"] {
            fs::write(other.join(name), b"not the user's").unwrap();
        }
        junction(&user.dir.join("Desktop"), &other);
        user.note_desktop(&[&user.dir.join("Desktop").join("Desk.lnk"), &user.shortcut()]);
        fs::remove_dir_all(&user.programs).unwrap();
        junction(&user.programs, &other);
        let problems = remove_held(&me(), &user.root, Reach::ThisComputer, &user.programs);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems.iter().all(|why| why.contains("stays")),
            "{problems:?}"
        );
        assert!(other.join("Desk.lnk").exists() && other.join("Notes.lnk").exists());
        assert!(!user.shortcut().exists(), "the others go all the same");
    }

    #[test]
    fn nfr5_a_shortcut_on_another_computer_or_a_folder_named_so_stays() {
        let user = User::new("not-files");
        let folder = user.desktop.join("Folder.lnk");
        fs::create_dir_all(folder.join("inside")).unwrap();
        user.note_desktop(&[
            &folder,
            Path::new(r"\\server.invalid\share\App.lnk"),
            &user.shortcut(),
        ]);
        let problems = remove_held(&me(), &user.root, Reach::ThisComputer, &user.programs);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(folder.join("inside").exists());
        assert!(!user.shortcut().exists());
    }

    #[test]
    fn nfr5_what_the_user_may_not_remove_stays() {
        let user = User::new("rights");
        let rights = Rights::of(NOBODY).unwrap();
        let why = remove_shortcut(&rights, &user.desktop, OsStr::new("Notes.lnk")).unwrap_err();
        assert!(why.contains("may not remove"), "{why}");
        assert!(user.shortcut().exists());
        let problems = remove_held(NOBODY, &user.root, Reach::ThisComputer, &user.programs);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(user.root.logs().join("a.log").exists());

        let rights = Rights::of(&me()).unwrap();
        remove_shortcut(&rights, &user.desktop, OsStr::new("Notes.lnk")).unwrap();
        assert!(!user.shortcut().exists());
        remove_shortcut(&rights, &user.desktop, OsStr::new("Notes.lnk")).unwrap();
    }

    #[test]
    fn fr19_a_note_that_does_not_read_is_reported_and_the_rest_goes() {
        let user = User::new("damaged");
        fs::write(user.root.start_menu_note(), b"not json").unwrap();
        let problems = remove_held(&me(), &user.root, Reach::ThisComputer, &user.programs);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(
            user.left(),
            ["android.image-version", "android.vhdx", "keys"]
        );
        assert!(!user.shortcut().exists());
    }
}
