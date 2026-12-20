//! Each user's DSA folder at the location the installer recorded ([`UserDataLocation`]).
//!
//! A per-user location (below `%LOCALAPPDATA%`, `%APPDATA%` or `%USERPROFILE%`) is inside the
//! user's own profile, which already admits only them, SYSTEM and Administrators. A shared
//! location (any other folder) holds `users\<SID>` for each user: `users` is written only by
//! SYSTEM and Administrators and users may only pass through it, and each `<SID>` folder admits
//! that user, SYSTEM and Administrators. The service makes a user's folder when it first sees
//! them ([`prepare`]).
//!
//! When the installer records another location, the service moves each user's folder there as
//! it starts, before any Android runs ([`apply_change`]). The location it last applied is kept
//! in the machine's settings, so the move happens once.

use std::path::{Path, PathBuf};

use crate::paths::{MachineRoot, UserDataLocation, UserRoot};

/// The shared location's `users` folder: SYSTEM and Administrators write it; every user may
/// pass through it to their own folder but not list it; nothing inherited from above, and
/// nothing of the users' entry inherited below.
pub const USERS_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x100020;;;BU)";

/// One user's folder at a shared location: that user, SYSTEM and Administrators, inherited by
/// everything in it, and nothing inherited from above.
pub fn user_dir_sddl(sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})")
}

/// Makes the folder of the user with SID `sid` at a shared location, with the access lists
/// above, and returns it. A per-user location needs nothing: the folder is in the user's own
/// profile, and the processes of their session make it as they write in it.
pub fn prepare(location: &UserDataLocation, sid: &str) -> Result<Option<PathBuf>, String> {
    let Some(users) = location.users_dir() else {
        return Ok(None);
    };
    if !crate::vm::is_sid(sid) {
        return Err(format!("{sid:?} is not a Windows SID, so it has no folder"));
    }
    let root = location.root_with(sid, &|_| Err(String::new()))?;
    std::fs::create_dir_all(&users).map_err(|e| format!("creating {}: {e}", users.display()))?;
    crate::user_disk::protect_folder_as(&users, USERS_DIR_SDDL)?;
    std::fs::create_dir_all(root.dir())
        .map_err(|e| format!("creating {}: {e}", root.dir().display()))?;
    crate::user_disk::protect_folder_as(root.dir(), &user_dir_sddl(sid))?;
    Ok(Some(root.dir().to_path_buf()))
}

/// Where the service keeps the location it last applied.
pub fn applied_file(machine: &MachineRoot) -> PathBuf {
    machine.settings().join("user-data-folder.txt")
}

/// The location the service last applied. A machine without a record used the default, as
/// every release before the location could be chosen did.
pub fn applied(machine: &MachineRoot) -> UserDataLocation {
    std::fs::read_to_string(applied_file(machine))
        .ok()
        .and_then(|text| UserDataLocation::parse(&text).ok())
        .unwrap_or_default()
}

/// Moves each user's folder from the location last applied to `current`, when they differ,
/// and records `current` once every folder is moved. `users` are the SIDs to move, and
/// `variable` finds the value of a user's own folder variable. Returns what to log. A user
/// whose folder cannot be found or moved keeps it where it is, and the record is not written,
/// so the next start tries again.
pub fn apply_change(
    machine: &MachineRoot,
    current: &UserDataLocation,
    users: &[String],
    variable: &dyn Fn(&str, &str) -> Result<PathBuf, String>,
) -> Vec<String> {
    let previous = applied(machine);
    let mut notes = Vec::new();
    if &previous == current {
        return notes;
    }
    let mut complete = true;
    for sid in users {
        let find = |location: &UserDataLocation| {
            location.root_with(sid, &|name: &str| variable(sid, name))
        };
        let (old, new) = match (find(&previous), find(current)) {
            (Ok(old), Ok(new)) => (old, new),
            (Err(why), _) | (_, Err(why)) => {
                notes.push(format!("{sid}: the DSA folder stays where it is: {why}"));
                complete = false;
                continue;
            }
        };
        if old == new || std::fs::symlink_metadata(old.dir()).is_err() {
            continue;
        }
        if let Err(why) = prepare(current, sid) {
            notes.push(format!("{sid}: the DSA folder stays where it is: {why}"));
            complete = false;
            continue;
        }
        let left = move_root(&old, &new);
        if left.is_empty() {
            notes.push(format!(
                "{sid}: moved the DSA folder from {} to {}",
                old.dir().display(),
                new.dir().display()
            ));
        } else {
            complete = false;
            notes.extend(left.into_iter().map(|why| format!("{sid}: {why}")));
        }
    }
    if complete {
        let file = applied_file(machine);
        let written = std::fs::create_dir_all(machine.settings())
            .and_then(|()| std::fs::write(&file, current.text()));
        if let Err(why) = written {
            notes.push(format!("recording where the users' folders are: {why}"));
        }
    }
    notes
}

/// Moves everything in the user's folder `old` into `new`. Nothing in `new` is replaced: an
/// entry there already wins, and the one in `old` stays. A link or a file with a second name
/// stays where it is, so the service never moves what a link leads to. Returns what stays, and
/// why; `old` is removed once it is empty.
pub fn move_root(old: &UserRoot, new: &UserRoot) -> Vec<String> {
    let mut left = Vec::new();
    // The user's folder stays the folder it is checked to be while things move out of it.
    let _guard = match crate::safe_fs::guard_below(old.dir(), old.dir()) {
        Ok(guard) => guard,
        Err(why) => return vec![format!("{} stays: {why}", old.dir().display())],
    };
    move_dir(old.dir(), new.dir(), &mut left);
    left
}

fn move_dir(old: &Path, new: &Path, left: &mut Vec<String>) {
    if let Err(why) = std::fs::create_dir_all(new) {
        left.push(format!(
            "{} stays: creating {}: {why}",
            old.display(),
            new.display()
        ));
        return;
    }
    let entries = match std::fs::read_dir(old) {
        Ok(entries) => entries,
        Err(why) => {
            left.push(format!("{} stays: {why}", old.display()));
            return;
        }
    };
    for entry in entries.filter_map(Result::ok) {
        let from = entry.path();
        let to = new.join(entry.file_name());
        let Ok(meta) = std::fs::symlink_metadata(&from) else {
            continue;
        };
        if is_link(&meta) {
            left.push(format!("{} stays: it is a link", from.display()));
        } else if meta.is_dir() {
            move_dir(&from, &to, left);
        } else if let Err(why) = move_file(&from, &to) {
            left.push(why);
        }
    }
    // Only an empty folder goes.
    let _ = std::fs::remove_dir(old);
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Moves one plain file: renamed on the same volume, otherwise copied under a partial name,
/// renamed into place, and only then removed through the handle it was checked by.
fn move_file(old: &Path, new: &Path) -> Result<(), String> {
    crate::scm::report_start_progress();
    if std::fs::symlink_metadata(new).is_ok() {
        return Err(format!(
            "{} stays: {} already exists",
            old.display(),
            new.display()
        ));
    }
    let mut file = match crate::safe_fs::open_existing(old) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(()),
        Err(why) => return Err(format!("{} stays: {why}", old.display())),
    };
    // Closed first, so the rename is not refused for the handle.
    drop(file);
    if std::fs::rename(old, new).is_ok() {
        return Ok(());
    }
    file = match crate::safe_fs::open_existing(old) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(()),
        Err(why) => return Err(format!("{} stays: {why}", old.display())),
    };
    let mut partial = new.as_os_str().to_os_string();
    partial.push(".part");
    let partial = PathBuf::from(partial);
    let copied = (|| -> std::io::Result<()> {
        let mut out = std::fs::File::create(&partial)?;
        copy_reporting(&mut file, &mut out)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&partial, new)
    })();
    if let Err(why) = copied {
        let _ = std::fs::remove_file(&partial);
        return Err(format!(
            "{} stays: copying it to {}: {why}",
            old.display(),
            new.display()
        ));
    }
    crate::safe_fs::delete_open(&file)
        .map_err(|why| format!("{} is copied, and the old copy stays: {why}", old.display()))
}

/// Copies `from` to `to`, telling the service manager the start goes on after every 64 MiB,
/// so a disk of many gigabytes copied to another drive never runs past its wait hint.
fn copy_reporting(
    from: &mut impl std::io::Read,
    to: &mut impl std::io::Write,
) -> std::io::Result<()> {
    const PART: u64 = 64 << 20;
    loop {
        let copied = std::io::copy(
            &mut std::io::Read::take(&mut *from as &mut dyn std::io::Read, PART),
            to,
        )?;
        crate::scm::report_start_progress();
        if copied < PART {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-user-data-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fr19_shared_user_folder_acl_lets_users_only_pass_through_users() {
        assert_eq!(
            USERS_DIR_SDDL,
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x100020;;;BU)"
        );
        assert_eq!(
            user_dir_sddl("S-1-5-21-1-2-3-1001"),
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-1-2-3-1001)"
        );
        let dir = scratch("acl");
        let location = UserDataLocation::Shared(dir.join("data"));
        assert!(prepare(&location, "not-a-sid").is_err());
        let me = crate::pipe::current_user_sid().unwrap();
        let made = prepare(&location, &me).unwrap().unwrap();
        assert_eq!(made, dir.join("data").join("users").join(&me));
        assert!(made.is_dir());
        assert_eq!(prepare(&UserDataLocation::default(), &me).unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr19_user_data_folder_change_moves_each_users_folder_and_replaces_nothing() {
        let dir = scratch("move");
        let sid = crate::pipe::current_user_sid().unwrap();
        let machine = MachineRoot::at(dir.join("ProgramData").join("DSA"));
        let local = dir.join("Local");
        let variable = |_: &str, name: &str| -> Result<PathBuf, String> {
            match name {
                "LOCALAPPDATA" => Ok(local.clone()),
                other => Err(format!("{other} unknown")),
            }
        };
        let old = UserRoot::in_local_app_data(&local);
        fs::create_dir_all(old.apps().join("pkg")).unwrap();
        fs::write(old.android_disk(), b"disk").unwrap();
        fs::write(old.apps().join("pkg").join("app.exe"), b"exe").unwrap();
        fs::write(old.monitors(), b"old monitors").unwrap();
        let current = UserDataLocation::Shared(dir.join("shared"));
        let new = current.root_with(&sid, &|_| Err(String::new())).unwrap();
        fs::create_dir_all(new.dir()).unwrap();
        fs::write(new.monitors(), b"new monitors").unwrap();

        let notes = apply_change(&machine, &current, std::slice::from_ref(&sid), &variable);
        assert_eq!(fs::read(new.android_disk()).unwrap(), b"disk", "{notes:?}");
        assert_eq!(
            fs::read(new.apps().join("pkg").join("app.exe")).unwrap(),
            b"exe"
        );
        assert_eq!(fs::read(new.monitors()).unwrap(), b"new monitors");
        assert_eq!(fs::read(old.monitors()).unwrap(), b"old monitors");
        assert!(!old.android_disk().exists());
        assert!(
            notes.iter().any(|n| n.contains("already exists")),
            "{notes:?}"
        );
        assert!(
            !applied_file(&machine).exists(),
            "a folder left behind is moved again at the next start"
        );

        fs::remove_file(old.monitors()).unwrap();
        let notes = apply_change(&machine, &current, std::slice::from_ref(&sid), &variable);
        assert!(notes.iter().all(|n| !n.contains("stays")), "{notes:?}");
        assert_eq!(applied(&machine), current);
        assert!(apply_change(&machine, &current, &[sid], &variable).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr19_user_data_folder_change_retries_when_a_users_variable_cannot_be_resolved() {
        let dir = scratch("unresolved");
        let sid = crate::pipe::current_user_sid().unwrap();
        let machine = MachineRoot::at(dir.join("ProgramData").join("DSA"));
        let local = dir.join("Local");
        let old = UserRoot::in_local_app_data(&local);
        fs::create_dir_all(old.dir()).unwrap();
        fs::write(old.android_disk(), b"disk").unwrap();
        let current = UserDataLocation::Shared(dir.join("shared"));

        let missing = |_: &str, name: &str| -> Result<PathBuf, String> {
            Err(format!("{name} not loaded yet"))
        };
        let notes = apply_change(&machine, &current, std::slice::from_ref(&sid), &missing);
        assert!(
            notes.iter().any(|n| n.contains("stays where it is")),
            "{notes:?}"
        );
        assert!(
            !applied_file(&machine).exists(),
            "the migration record must not be written while a user's variable failed to resolve"
        );

        let resolved = |_: &str, name: &str| -> Result<PathBuf, String> {
            match name {
                "LOCALAPPDATA" => Ok(local.clone()),
                other => Err(format!("{other} unknown")),
            }
        };
        let notes = apply_change(&machine, &current, std::slice::from_ref(&sid), &resolved);
        assert!(notes.iter().all(|n| !n.contains("stays")), "{notes:?}");
        let new = current.root_with(&sid, &|_| Err(String::new())).unwrap();
        assert_eq!(fs::read(new.android_disk()).unwrap(), b"disk");
        assert_eq!(applied(&machine), current);
        let _ = fs::remove_dir_all(&dir);
    }
}
