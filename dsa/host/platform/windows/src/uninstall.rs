//! What uninstalling needs from dsa-hostd: removing the Android images and the setup
//! files the service downloaded, the settings, logs and other files the service made in the
//! machine's DSA folder, and in each user's profile the Start menu shortcuts and the files the
//! window manager made, which the installer did not put there and so does not know about.
//! Each user's Android disk stays.

use std::path::{Path, PathBuf};

use dsa_host_core::update::program::Version;

use crate::paths::{MachineRoot, UserRoot};

/// Removes the update store at `dir` (the `images` folder of the service's data folder).
///
/// It refuses any folder that does not look like that store, so a wrong path can never
/// remove something else: the folder must be named `images` and hold nothing but the
/// store's `state.json` (and its temporary twin) and its `images` folder.
pub fn remove_downloaded_images(dir: &Path) -> Result<(), String> {
    if dir.file_name().map(|n| n != "images").unwrap_or(true) {
        return Err(format!("{} is not an images folder", dir.display()));
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("reading {}: {error}", dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !matches!(name.as_str(), "state.json" | "state.json.new" | "images") {
            return Err(format!(
                "{} holds {name:?}, which the image store never makes, so it is left alone",
                dir.display()
            ));
        }
    }
    std::fs::remove_dir_all(dir).map_err(|e| format!("removing {}: {e}", dir.display()))
}

/// Removes the folder of downloaded setup files at `dir` (the `updates` folder of the
/// service's data folder).
///
/// Like [`remove_downloaded_images`] it refuses any folder that does not look like that
/// one: it must be named `updates` and hold nothing but the update state (and its
/// temporary twin), downloads in progress (`.download-<version>`) and folders named after
/// versions.
pub fn remove_downloaded_updates(dir: &Path) -> Result<(), String> {
    if dir.file_name().map(|n| n != "updates").unwrap_or(true) {
        return Err(format!("{} is not an updates folder", dir.display()));
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("reading {}: {error}", dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = matches!(name.as_str(), "state.json" | "state.json.new")
            || name.starts_with(".download-")
            || Version::parse(&name).is_ok();
        if !ours {
            return Err(format!(
                "{} holds {name:?}, which program updates never make, so it is left alone",
                dir.display()
            ));
        }
    }
    std::fs::remove_dir_all(dir).map_err(|e| format!("removing {}: {e}", dir.display()))
}

/// The most of a note that is read. A note of a thousand apps is far smaller.
pub(crate) const MOST_OF_A_NOTE: u64 = 16 << 20;

/// The note at `path`; `None` when there is none.
fn read_note(path: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    let read = |e: std::io::Error| format!("reading {}: {e}", path.display());
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(read(error)),
    };
    let mut text = String::new();
    file.take(MOST_OF_A_NOTE)
        .read_to_string(&mut text)
        .map_err(read)?;
    Ok(Some(text))
}

/// The names of the shortcuts in the Start menu that the note `text` names. A name that is not
/// a plain `.lnk` file name is left out, so a damaged note cannot remove anything else.
pub(crate) fn start_menu_shortcuts_in(text: &str) -> Result<Vec<String>, String> {
    let parsed: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let shortcuts = parsed.get("shortcuts").and_then(|s| s.as_object());
    Ok(shortcuts
        .into_iter()
        .flat_map(|shortcuts| shortcuts.values())
        .filter_map(|file| file.as_str())
        .filter(|file| {
            !file.contains(['\\', '/', ':'])
                && file.to_ascii_lowercase().ends_with(".lnk")
                && *file != ".lnk"
        })
        .map(str::to_string)
        .collect())
}

/// The paths of the desktop shortcuts that the note `text` names. Only absolute paths to `.lnk`
/// files count, so a damaged note cannot remove anything else.
pub(crate) fn desktop_shortcuts_in(text: &str) -> Result<Vec<String>, String> {
    let parsed: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut paths = Vec::new();
    for made in parsed
        .get("apps")
        .and_then(|apps| apps.as_object())
        .into_iter()
        .flat_map(|apps| apps.values())
    {
        paths.extend(made.get("app").and_then(|path| path.as_str()));
        if let Some(shortcuts) = made.get("shortcuts").and_then(|s| s.as_object()) {
            paths.extend(shortcuts.values().filter_map(|path| path.as_str()));
        }
    }
    paths.retain(|path| {
        is_absolute_windows_path(path)
            && path.to_ascii_lowercase().ends_with(".lnk")
            && !path.ends_with("\\.lnk")
    });
    Ok(paths.into_iter().map(str::to_string).collect())
}

/// Removes the shortcuts at `paths`, which `note` names, and then the note. The note stays when
/// a shortcut could not be removed, so that it can still be found by it.
fn remove_noted(note: &Path, paths: Vec<PathBuf>) -> Result<usize, String> {
    let mut removed = 0;
    let mut problems = Vec::new();
    for path in paths {
        if let Err(why) = step() {
            problems.push(format!("removing {}: {why}", path.display()));
            break;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => problems.push(format!("removing {}: {error}", path.display())),
        }
    }
    if !problems.is_empty() {
        return Err(problems.join("; "));
    }
    std::fs::remove_file(note).map_err(|e| format!("removing {}: {e}", note.display()))?;
    Ok(removed)
}

/// Removes the Start menu shortcuts the window manager made for one user: the ones its note
/// (`start-menu.json` in the user's `%LOCALAPPDATA%\DSA`) names, in the user's Start menu
/// `programs` folder, and then the note. A shortcut the note does not name is left alone, and
/// so is a name that is not a plain `.lnk` file name. Returns how many shortcuts were removed; a
/// user with no note has none.
pub fn remove_start_menu_shortcuts(note: &Path, programs: &Path) -> Result<usize, String> {
    let Some(text) = read_note(note)? else {
        return Ok(0);
    };
    let files =
        start_menu_shortcuts_in(&text).map_err(|e| format!("reading {}: {e}", note.display()))?;
    remove_noted(note, files.iter().map(|file| programs.join(file)).collect())
}

/// Removes the desktop shortcuts to apps that the window manager and `dsa` made for one user:
/// the ones its note (`desktop-shortcuts.json` in the user's `%LOCALAPPDATA%\DSA`) names, and
/// then the note. Returns how many shortcuts were removed; a user with no note has none.
pub fn remove_desktop_shortcuts(note: &Path) -> Result<usize, String> {
    let Some(text) = read_note(note)? else {
        return Ok(0);
    };
    let paths =
        desktop_shortcuts_in(&text).map_err(|e| format!("reading {}: {e}", note.display()))?;
    remove_noted(note, paths.into_iter().map(PathBuf::from).collect())
}

/// Whether `path` is an absolute Windows path (`C:\...` or `\\server\...`), told by its text so
/// the check is the same on every system the tests run on.
fn is_absolute_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive =
        bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    drive || path.starts_with("\\\\")
}

fn remove_entry(path: &Path) -> Result<(), String> {
    let result = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("removing {}: {error}", path.display())),
    }
}

/// [`remove_entry`] for what a user's programs can use meanwhile: everything in a folder is a step
/// of its own, and what cannot go is left without keeping the rest.
fn remove_users_entry(path: &Path) -> Result<(), String> {
    use std::io::ErrorKind;
    step().map_err(|why| format!("removing {}: {why}", path.display()))?;
    let failed = |error: std::io::Error| match error.kind() {
        ErrorKind::NotFound => Ok(()),
        _ => Err(format!("removing {}: {error}", path.display())),
    };
    let what = match std::fs::symlink_metadata(path) {
        Ok(what) => what,
        Err(error) => return failed(error),
    };
    if !what.is_dir() {
        // A link to a folder goes as a folder does.
        let mut access = what.permissions();
        if access.readonly() && !what.file_type().is_symlink() {
            #[allow(clippy::permissions_set_readonly_false)]
            access.set_readonly(false);
            let _ = std::fs::set_permissions(path, access);
        }
        return std::fs::remove_file(path)
            .or_else(|error| std::fs::remove_dir(path).map_err(|_| error))
            .or_else(failed);
    }
    // One by one, so that each file is a step of its own.
    let mut problems = Vec::new();
    match std::fs::read_dir(path) {
        Ok(entries) => {
            for entry in entries.filter_map(Result::ok) {
                problems.extend(remove_users_entry(&entry.path()).err());
            }
        }
        Err(error) => return failed(error),
    }
    if !problems.is_empty() {
        return Err(problems.join("; "));
    }
    std::fs::remove_dir(path).or_else(failed)
}

/// Says that the work goes on; see `bounded`.
fn step() -> Result<(), String> {
    #[cfg(windows)]
    crate::bounded::step()?;
    Ok(())
}

/// Removes one user's DSA files: the Start menu shortcuts the window manager made (in
/// `programs`) and the desktop shortcuts to apps, then everything in their DSA folder but the
/// Android disk and the image version recorded with it. The folder itself goes when nothing is
/// left in it. Returns what could not be removed, to report; the rest is removed either way. A
/// note stays when a shortcut it names does.
///
/// It goes by the paths, links included, so it is for a process or thread with that user's own
/// rights; `uninstall_user` calls it so.
pub fn remove_user_files(root: &UserRoot, programs: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let mut kept_notes = Vec::new();
    let (start_menu, desktop) = (root.start_menu_note(), root.desktop_shortcuts_note());
    if let Err(why) = remove_start_menu_shortcuts(&start_menu, programs) {
        problems.push(why);
        kept_notes.extend(start_menu.file_name().map(|name| name.to_os_string()));
    }
    if let Err(why) = remove_desktop_shortcuts(&desktop) {
        problems.push(why);
        kept_notes.extend(desktop.file_name().map(|name| name.to_os_string()));
    }
    match std::fs::read_dir(root.dir()) {
        Ok(entries) => {
            for entry in entries.filter_map(Result::ok) {
                let name = entry.file_name();
                if UserRoot::kept_on_uninstall(&name.to_string_lossy())
                    || kept_notes.contains(&name)
                {
                    continue;
                }
                if let Err(why) = remove_users_entry(&entry.path()) {
                    problems.push(why);
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => problems.push(format!("reading {}: {error}", root.dir().display())),
    }
    let _ = std::fs::remove_dir(root.dir());
    problems
}

/// Removes what the service made in the machine's DSA folder besides the images and the
/// downloaded setup files (which [`remove_downloaded_images`] and [`remove_downloaded_updates`]
/// remove): the settings, the logs, the `tmp` folder, the direct-mapped mode's system disks and
/// the trace switch files of earlier
/// releases. A `users` folder, where the first releases kept each user's Android disk, stays,
/// since a disk that could not be moved into its user's profile is still there. Returns what
/// could not be removed.
pub fn remove_machine_files(root: &MachineRoot) -> Vec<String> {
    let mut paths = vec![
        root.settings(),
        root.logs(),
        root.tmp(),
        root.direct_mapped(),
    ];
    paths.extend(root.old_trace_markers());
    paths
        .iter()
        .filter_map(|path| remove_entry(path).err())
        .collect()
}

/// The folder an installer passed on the command line. Windows Installer folder paths end
/// in a backslash, and `"C:\...\images\"` on a command line turns the final `\"` into an
/// escaped quote, so the argument arrives as `C:\...\images"`. The quote and any trailing
/// separators are not part of the folder.
pub fn installer_folder(argument: &str) -> PathBuf {
    PathBuf::from(argument.trim_end_matches('"').trim_end_matches(['\\', '/']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr19_what_a_user_has_open_stays_and_the_rest_of_the_folder_goes() {
        let dir = std::env::temp_dir().join(format!("dsa-uninstall-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let inner = dir.join("apps").join("pkg");
        std::fs::create_dir_all(&inner).unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(inner.join(name), name).unwrap();
        }
        let mut access = std::fs::metadata(inner.join("c")).unwrap().permissions();
        access.set_readonly(true);
        std::fs::set_permissions(inner.join("c"), access).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let open = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(inner.join("b"))
                .unwrap();
            let why = remove_users_entry(&dir.join("apps")).unwrap_err();
            assert!(why.contains("b"), "{why}");
            assert!(!inner.join("a").exists() && !inner.join("c").exists());
            assert!(inner.join("b").exists());
            drop(open);
        }
        remove_users_entry(&dir.join("apps")).unwrap();
        remove_users_entry(&dir.join("apps")).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
