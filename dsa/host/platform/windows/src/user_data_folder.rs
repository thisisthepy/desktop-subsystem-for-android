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
//!
//! The folders on both sides are held while the service works in them ([`HeldFolder`]), and
//! nothing goes from or to a place that the user it belongs to may not change themselves.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_DELETE_CHILD, READ_CONTROL,
};

use crate::folder_owner::{is_ours, of_others, take, ADMINISTRATORS};
use crate::held_folder::{kind, remove_open, rename_open, shown, HeldFolder, Kind, Reach};
use crate::paths::{MachineRoot, UserDataLocation, UserRoot};
use crate::safe_fs::{is_below, same_path};
use crate::user_rights::Rights;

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
    // Held until both have their access lists.
    let held = HeldFolder::make(&users, Reach::Shares)?;
    let mut others = Vec::new();
    if !is_ours(&held)? {
        take(&held, ADMINISTRATORS, USERS_DIR_SDDL)?;
        others = of_others(&held, None)?;
    }
    if others.is_empty() {
        crate::user_disk::protect_folder_as(&users, USERS_DIR_SDDL)?;
    } else {
        eprintln!(
            "{} is the service's now; files of others in it stay theirs: {}",
            users.display(),
            listed(&others)
        );
    }
    let theirs = held.make_below(OsStr::new(sid))?;
    if !is_ours(&theirs)? {
        no_others_files(&theirs, sid)?;
        take(&theirs, ADMINISTRATORS, &user_dir_sddl(sid))?;
        if let Err(why) = no_others_files(&theirs, sid) {
            drop(theirs);
            return Err(match set_aside(&held, sid) {
                Ok(()) => why,
                Err(stays) => format!("{why}; {stays}"),
            });
        }
    }
    crate::user_disk::protect_folder_as(root.dir(), &user_dir_sddl(sid))?;
    Ok(Some(root.dir().to_path_buf()))
}

fn listed(paths: &[PathBuf]) -> String {
    let paths: Vec<String> = paths.iter().map(|path| shown(path)).collect();
    paths.join(", ")
}

/// Refuses `folder`, the one of the user with SID `sid`, when files of another user are in it.
/// Those files stay theirs.
fn no_others_files(folder: &HeldFolder, sid: &str) -> Result<(), String> {
    match of_others(folder, Some(sid))? {
        others if others.is_empty() => Ok(()),
        others => Err(format!(
            "{} has files of another user in it: {}. An administrator has to move them away",
            shown(folder.path()),
            listed(&others)
        )),
    }
}

/// Gives the folder of `sid` in `users` another name.
fn set_aside(users: &HeldFolder, sid: &str) -> Result<(), String> {
    let Some(folder) = users.open_entry(OsStr::new(sid), DELETE)? else {
        return Ok(());
    };
    let aside = users.path().join(format!("{sid}.not-used"));
    rename_open(&folder, &aside).map_err(|why| format!("moving it to {}: {why}", shown(&aside)))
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
        let reach = |location: &UserDataLocation| match location.users_dir() {
            Some(_) => Reach::Shares,
            None => Reach::ThisComputer,
        };
        let left = move_root(sid, (&old, reach(&previous)), (&new, reach(current)));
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

/// Moves everything in the folder `old` of the user with SID `sid` into `new`, each with how far
/// its path may lead. Nothing in `new` is replaced: an entry there already wins, and the one in
/// `old` stays. A link or a file with a second name stays where it is. Returns what stays, and why;
/// `old` is removed once it is empty.
pub fn move_root(
    sid: &str,
    (old, old_reach): (&UserRoot, Reach),
    (new, new_reach): (&UserRoot, Reach),
) -> Vec<String> {
    let held = (|| -> Result<_, String> {
        let Some(from) = HeldFolder::open(old.dir(), old_reach)? else {
            return Ok(None);
        };
        let rights = Rights::of(sid)?;
        if !rights.allow(&from.itself(READ_CONTROL)?, FILE_DELETE_CHILD)? {
            return Err(format!("{sid} may not move what is in it"));
        }
        may_be_made(&rights, new.dir(), new_reach)?;
        Ok(Some((from, HeldFolder::make(new.dir(), new_reach)?)))
    })();
    let (from, to) = match held {
        Ok(Some(held)) => held,
        Ok(None) => return Vec::new(),
        Err(why) => return vec![format!("{} stays: {why}", old.dir().display())],
    };
    let mut left = Vec::new();
    move_dir(&from, &to, to.path(), 0, &mut left);
    if !is_below(to.path(), from.path()) {
        // Only an empty folder goes.
        let _ = from.remove_if_empty();
    }
    left
}

/// Refuses `new` when the user whose `rights` these are could not make it, or what is in it,
/// themselves.
fn may_be_made(rights: &Rights, new: &Path, reach: Reach) -> Result<(), String> {
    for (above, folder) in new.ancestors().enumerate() {
        let Some(there) = HeldFolder::open(folder, reach)? else {
            continue;
        };
        let wanted = if above == 0 {
            FILE_ADD_FILE
        } else {
            FILE_ADD_SUBDIRECTORY
        };
        return if rights.allow(&there.itself(READ_CONTROL)?, wanted)? {
            Ok(())
        } else {
            Err(format!("its user may not write in {}", shown(there.path())))
        };
    }
    Err(format!("{} is on no drive", new.display()))
}

/// How deep folders may lie in each other.
const DEEPEST: usize = 256;

/// Moves what is in `from` into `to`. `new_root` is the folder everything goes to, which can lie
/// in the old one.
fn move_dir(
    from: &HeldFolder,
    to: &HeldFolder,
    new_root: &Path,
    depth: usize,
    left: &mut Vec<String>,
) {
    let names = match from.names() {
        Ok(names) => names,
        Err(why) => {
            left.push(format!("{} stays: {why}", shown(from.path())));
            return;
        }
    };
    for name in names {
        let path = from.path().join(&name);
        if same_path(&path, new_root) {
            continue;
        }
        let moved = (|| -> Result<(), String> {
            let Some(entry) = from.open_entry(&name, 0)? else {
                return Ok(());
            };
            let what = kind(&entry).map_err(|e| e.to_string())?;
            drop(entry);
            match what {
                Kind::Link => Err("it is a link".into()),
                Kind::File => move_file(from, to, &name),
                Kind::Folder if depth == DEEPEST => Err("it lies too deep".into()),
                Kind::Folder => {
                    let Some(inner) = from.below(&name)? else {
                        return Ok(());
                    };
                    let target = to.make_below(&name)?;
                    move_dir(&inner, &target, new_root, depth + 1, left);
                    if !is_below(new_root, &path) {
                        let _ = inner.remove_if_empty();
                    }
                    Ok(())
                }
            }
        })();
        if let Err(why) = moved {
            left.push(format!("{} stays: {why}", shown(&path)));
        }
    }
}

/// Moves one plain file: renamed on the same volume, otherwise copied under a partial name,
/// renamed into place, and only then removed. The file and its copy are each moved and removed
/// through the one handle they were opened by.
fn move_file(from: &HeldFolder, to: &HeldFolder, name: &OsStr) -> Result<(), String> {
    crate::scm::report_start_progress();
    let target = to.path().join(name);
    if to.open_entry(name, 0)?.is_some() {
        return Err(format!("{} already exists", shown(&target)));
    }
    let Some(mut file) = crate::safe_fs::open_existing(&from.path().join(name))? else {
        return Ok(());
    };
    if rename_open(&file, &target).is_ok() {
        return Ok(());
    }
    copy_file(&mut file, to, name)
        .map_err(|why| format!("copying it to {}: {why}", shown(&target)))?;
    crate::safe_fs::delete_open(&file)
        .map_err(|why| format!("it is copied, and the old copy cannot go: {why}"))
}

/// Copies `file` to `name` in `to`, where nothing is. The name is there only once the whole file
/// is, and on the disk when this returns.
fn copy_file(file: &mut std::fs::File, to: &HeldFolder, name: &OsStr) -> Result<(), String> {
    let mut partial = OsString::from(name);
    partial.push(".dsa-moving");
    // What a move that was cut short left. The file it was copied from is still whole.
    if let Some(cut_short) = to.open_entry(&partial, DELETE)? {
        if kind(&cut_short).map_err(|e| e.to_string())? == Kind::Folder {
            return Err(format!("{partial:?} there is a folder"));
        }
        remove_open(&cut_short).map_err(|e| e.to_string())?;
    }
    let mut copy = to.create(&partial)?;
    let copied = (|| -> std::io::Result<()> {
        copy_reporting(file, &mut copy)?;
        copy.sync_all()?;
        rename_open(&copy, &to.path().join(name))
    })();
    if let Err(why) = copied {
        let _ = remove_open(&copy);
        return Err(why.to_string());
    }
    crate::safe_fs::flush_folder(to.path())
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
    fn nfr5_a_folder_with_another_users_files_is_not_a_users_folder() {
        let dir = scratch("others");
        fs::create_dir_all(dir.join("users").join(me())).unwrap();
        fs::write(dir.join("users").join(me()).join("android.vhdx"), b"disk").unwrap();
        let users = HeldFolder::open(&dir.join("users"), Reach::ThisComputer);
        let users = users.unwrap().unwrap();
        let theirs = users.below(OsStr::new(&me())).unwrap().unwrap();
        no_others_files(&theirs, &me()).unwrap();
        drop(theirs);
        set_aside(&users, &me()).unwrap();
        let aside = users.path().join(format!("{}.not-used", me()));
        assert_eq!(fs::read(aside.join("android.vhdx")).unwrap(), b"disk");
        assert!(!users.path().join(me()).exists());
        drop(users);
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

    fn move_here(sid: &str, old: &Path, new: &Path) -> Vec<String> {
        move_root(
            sid,
            (&UserRoot::from_dir(old), Reach::ThisComputer),
            (&UserRoot::from_dir(new), Reach::ThisComputer),
        )
    }

    #[test]
    fn nfr5_a_link_on_either_side_of_a_move_is_reported_and_nothing_goes_through_it() {
        let dir = scratch("links");
        let (old, new, other) = (dir.join("old"), dir.join("new"), dir.join("other"));
        fs::create_dir_all(old.join("logs")).unwrap();
        fs::create_dir_all(old.join("apps")).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(old.join("android.vhdx"), b"disk").unwrap();
        fs::write(old.join("logs").join("a.log"), b"log").unwrap();
        fs::write(other.join("kept"), b"kept").unwrap();
        junction(&old.join("apps").join("link"), &other);
        junction(&new.join("logs"), &other);

        let left = move_here(&me(), &old, &new);
        assert_eq!(left.len(), 2, "{left:?}");
        assert_eq!(fs::read(new.join("android.vhdx")).unwrap(), b"disk");
        assert_eq!(fs::read(old.join("logs").join("a.log")).unwrap(), b"log");
        assert!(old.join("apps").join("link").exists(), "the link stays");
        let there: Vec<_> = fs::read_dir(&other).unwrap().collect();
        assert_eq!(there.len(), 1, "nothing came through a link: {there:?}");

        // The folders themselves, and one above them.
        for (from, to) in [
            (dir.join("old-link"), dir.join("new2")),
            (old.clone(), dir.join("new-link")),
            (old.clone(), dir.join("new-link").join("DSA")),
        ] {
            let _ = fs::remove_dir(dir.join("old-link"));
            let _ = fs::remove_dir(dir.join("new-link"));
            junction(&dir.join("old-link"), &other);
            junction(&dir.join("new-link"), &other);
            let left = move_here(&me(), &from, &to);
            assert_eq!(left.len(), 1, "{left:?}");
            assert!(left[0].contains("link to somewhere else"), "{left:?}");
        }
        assert_eq!(fs::read_dir(&other).unwrap().count(), 1);
        assert_eq!(fs::read(other.join("kept")).unwrap(), b"kept");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_nothing_moves_from_or_to_a_place_its_user_may_not_change() {
        let dir = scratch("rights");
        let (old, new) = (dir.join("old"), dir.join("new"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("android.vhdx"), b"disk").unwrap();
        let nobody = "S-1-5-21-1111111111-2222222222-3333333333-1001";
        let left = move_here(nobody, &old, &new);
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].contains("may not"), "{left:?}");
        assert!(!new.exists());
        let rights = Rights::of(nobody).unwrap();
        assert!(may_be_made(&rights, &new, Reach::ThisComputer).is_err());
        assert!(may_be_made(&rights, &old, Reach::ThisComputer).is_err());
        let rights = Rights::of(&me()).unwrap();
        may_be_made(&rights, &new, Reach::ThisComputer).unwrap();
        may_be_made(&rights, &old, Reach::ThisComputer).unwrap();
        assert_eq!(fs::read(old.join("android.vhdx")).unwrap(), b"disk");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr19_a_folder_moves_whole_and_the_old_one_goes() {
        let dir = scratch("whole");
        let (old, new) = (dir.join("old"), dir.join("a").join("b").join("DSA"));
        fs::create_dir_all(old.join("keys")).unwrap();
        fs::create_dir_all(old.join("empty")).unwrap();
        fs::write(old.join("keys").join("sealed"), b"sealed").unwrap();
        fs::write(old.join("android.vhdx"), b"disk").unwrap();
        assert_eq!(move_here(&me(), &old, &new), Vec::<String>::new());
        assert!(!old.exists());
        assert_eq!(
            fs::read(new.join("keys").join("sealed")).unwrap(),
            b"sealed"
        );
        assert_eq!(fs::read(new.join("android.vhdx")).unwrap(), b"disk");
        assert!(new.join("empty").is_dir());
        assert_eq!(fs::read_dir(&new).unwrap().count(), 3);
        // Nothing there any more, so nothing to move.
        assert_eq!(move_here(&me(), &old, &new), Vec::<String>::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr19_a_folder_moves_into_a_place_inside_the_old_one() {
        let dir = scratch("inside");
        let new = dir.join("apps").join("DSA");
        fs::create_dir_all(dir.join("apps")).unwrap();
        fs::write(dir.join("android.vhdx"), b"disk").unwrap();
        fs::write(dir.join("apps").join("app.exe"), b"exe").unwrap();
        assert_eq!(move_here(&me(), &dir, &new), Vec::<String>::new());
        assert_eq!(fs::read(new.join("android.vhdx")).unwrap(), b"disk");
        assert_eq!(fs::read(new.join("apps").join("app.exe")).unwrap(), b"exe");
        assert_eq!(fs::read_dir(&new).unwrap().count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr19_a_copy_has_its_name_only_once_it_is_whole_and_replaces_nothing() {
        let dir = scratch("copy");
        let from = dir.join("android.vhdx");
        fs::write(&from, b"the whole disk").unwrap();
        fs::create_dir(dir.join("new")).unwrap();
        fs::write(dir.join("new").join("android.vhdx.dsa-moving"), b"the wh").unwrap();
        let to = HeldFolder::make(&dir.join("new"), Reach::ThisComputer).unwrap();
        let name = OsStr::new("android.vhdx");
        let open = || crate::safe_fs::open_existing(&from).unwrap().unwrap();
        copy_file(&mut open(), &to, name).unwrap();
        let copy = dir.join("new").join("android.vhdx");
        assert_eq!(fs::read(&copy).unwrap(), b"the whole disk");

        fs::write(&copy, b"another").unwrap();
        assert!(copy_file(&mut open(), &to, name).is_err());
        assert_eq!(fs::read(&copy).unwrap(), b"another");
        assert_eq!(to.names().unwrap(), ["android.vhdx"], "no partial copy");
        assert_eq!(fs::read(&from).unwrap(), b"the whole disk");
        drop(to);
        let _ = fs::remove_dir_all(&dir);
    }
}
