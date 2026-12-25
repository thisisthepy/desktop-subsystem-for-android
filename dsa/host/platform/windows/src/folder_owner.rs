//! Who owns a folder at a location an administrator chose for every user. The service keeps users'
//! data only in one that is its own.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_INSUFFICIENT_BUFFER, ERROR_NONE_MAPPED, ERROR_SUCCESS, HANDLE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    LookupAccountSidW, SetKernelObjectSecurity, DACL_SECURITY_INFORMATION,
    OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SID_NAME_USE,
};
use windows_sys::Win32::Storage::FileSystem::{READ_CONTROL, WRITE_DAC, WRITE_OWNER};

use crate::held_folder::{kind, shown, HeldFolder, Kind};
use crate::user_rights::Stored;

const SYSTEM: &str = "S-1-5-18";
pub const ADMINISTRATORS: &str = "S-1-5-32-544";

/// A descriptor Windows made from text.
struct Made(PSECURITY_DESCRIPTOR);

impl Drop for Made {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows, freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// The owner and access list of an open file.
struct Security {
    stored: Stored,
    owner: PSID,
}

fn security(file: &File) -> Result<Security, String> {
    let failed = |why| format!("reading its owner: {why}");
    let parts = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let stored = Stored::of(file, parts).map_err(failed)?;
    let owner = stored.owner().map_err(failed)?;
    Ok(Security { stored, owner })
}

/// Text Windows allocated, NUL-terminated.
fn taken(text: *mut u16) -> String {
    // SAFETY: allocated by Windows and NUL-terminated; freed once.
    unsafe {
        let length = (0..).take_while(|at| *text.add(*at) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        copy
    }
}

impl Security {
    fn owner(&self) -> Result<String, String> {
        let mut text = std::ptr::null_mut();
        // SAFETY: a SID in the descriptor held; the text is freed by `taken`.
        match unsafe { ConvertSidToStringSidW(self.owner, &mut text) } {
            0 => Err(format!("reading its owner: {}", io::Error::last_os_error())),
            _ => Ok(taken(text)),
        }
    }

    /// Its access list as text.
    fn access(&self) -> Result<String, String> {
        access_text(self.stored.descriptor())
    }

    /// Whether this computer knows its owner. One it does not know has no account here: a drive
    /// from another computer, or an account that is gone.
    fn owner_is_known(&self) -> bool {
        let (mut name, mut domain) = (0u32, 0u32);
        let mut what: SID_NAME_USE = 0;
        // SAFETY: a SID in the descriptor held, and no room for the names, which are not wanted.
        unsafe {
            LookupAccountSidW(
                std::ptr::null(),
                self.owner,
                std::ptr::null_mut(),
                &mut name,
                std::ptr::null_mut(),
                &mut domain,
                &mut what,
            )
        };
        let why = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
        debug_assert!(why == ERROR_INSUFFICIENT_BUFFER || why != ERROR_SUCCESS);
        why != ERROR_NONE_MAPPED
    }
}

fn access_text(descriptor: PSECURITY_DESCRIPTOR) -> Result<String, String> {
    let mut text = std::ptr::null_mut();
    // SAFETY: a valid descriptor; the text is freed by `taken`.
    match unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            std::ptr::null_mut(),
        )
    } {
        0 => Err(format!(
            "reading its access list: {}",
            io::Error::last_os_error()
        )),
        _ => Ok(taken(text)),
    }
}

/// Whom the entries of the access list `sddl` name, in order.
fn named(sddl: &str) -> Vec<&str> {
    sddl.split(')')
        .filter_map(|entry| entry.split_once('(')?.1.rsplit(';').next())
        .collect()
}

/// Sets what `parts` names of the owner and access list in `sddl` on `folder`, through its handle,
/// and on nothing in it. What Windows then has as text.
fn set(folder: &File, sddl: &str, parts: OBJECT_SECURITY_INFORMATION) -> Result<String, String> {
    let text: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let mut wanted = Made(std::ptr::null_mut());
    // SAFETY: NUL-terminated text; the descriptor is freed with `wanted`.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut wanted.0,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(format!(
            "parsing the access list: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: an open handle and a valid descriptor.
    if unsafe { SetKernelObjectSecurity(folder.as_raw_handle() as HANDLE, parts, wanted.0) } == 0 {
        return Err(format!(
            "making it the service's: {}",
            io::Error::last_os_error()
        ));
    }
    access_text(wanted.0)
}

/// Whether `folder` belongs to SYSTEM, to Administrators or to whom this process runs as.
pub fn is_ours(folder: &HeldFolder) -> Result<bool, String> {
    let owner = security(&folder.itself(READ_CONTROL)?)?.owner()?;
    Ok(owner == SYSTEM
        || owner == ADMINISTRATORS
        || crate::pipe::current_user_sid().is_ok_and(|me| owner == me))
}

/// Makes `folder` belong to `owner` with the access list `sddl`, and checks that it does. What
/// is in the folder keeps its owners and access lists.
pub fn take(folder: &HeldFolder, owner: &str, sddl: &str) -> Result<(), String> {
    let stays = |why: String| format!("{} is not used: {why}", shown(folder.path()));
    let itself = folder.itself(WRITE_OWNER | WRITE_DAC | READ_CONTROL)?;
    let access = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
    let wanted = set(
        &itself,
        &format!("O:{owner}{sddl}"),
        OWNER_SECURITY_INFORMATION | access,
    )
    .map_err(stays)?;
    // The list once more, now that the folder has its owner.
    set(&itself, sddl, access).map_err(stays)?;
    let now = security(&itself).map_err(stays)?;
    let list = now.access().map_err(stays)?;
    if now.owner().map_err(stays)? != owner
        || !list.starts_with("D:P")
        || named(&list) != named(&wanted)
    {
        return Err(stays("its owner or its access list did not change".into()));
    }
    Ok(())
}

/// What is in `folder` that belongs to a user of this computer other than `user`, however deep:
/// at most the first ten. Without a `user`, it is the folder with one for each user, named after
/// them, and only what is in it itself is looked at.
pub fn of_others(folder: &HeldFolder, user: Option<&str>) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    look(folder, user, 0, &mut found)?;
    Ok(found)
}

const MOST_NAMED: usize = 10;
const DEEPEST: usize = 256;

fn look(
    folder: &HeldFolder,
    user: Option<&str>,
    depth: usize,
    found: &mut Vec<PathBuf>,
) -> Result<(), String> {
    for name in folder.names()? {
        if found.len() == MOST_NAMED {
            break;
        }
        let name: &OsStr = &name;
        let Some(entry) = folder.open_entry(name, READ_CONTROL)? else {
            continue;
        };
        let path = folder.path().join(name);
        let its = security(&entry).map_err(|why| format!("{}: {why}", shown(&path)))?;
        let owner = its.owner()?;
        let its_user = user.map_or(name, OsStr::new);
        let ours = owner == SYSTEM || owner == ADMINISTRATORS || its_user == OsStr::new(&owner);
        if !ours && its.owner_is_known() {
            found.push(path);
            continue;
        }
        let what = kind(&entry).map_err(|why| format!("{}: {why}", shown(&path)))?;
        drop(entry);
        if what == Kind::Folder && user.is_some() && depth < DEEPEST {
            if let Some(inner) = folder.below(name)? {
                look(&inner, user, depth + 1, found)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::held_folder::Reach;
    use std::fs;
    use std::path::Path;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-owner-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn me() -> String {
        crate::pipe::current_user_sid().unwrap()
    }

    fn held(path: &Path) -> HeldFolder<'static> {
        HeldFolder::open(path, Reach::ThisComputer)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn nfr5_a_folder_is_taken_with_its_owner_and_list_and_what_is_in_it_stays_as_it_is() {
        let dir = scratch("take");
        fs::write(dir.join("theirs"), b"theirs").unwrap();
        let folder = held(&dir);
        let list = |file: &File| security(file).unwrap().access().unwrap();
        let entry = || folder.open_entry(OsStr::new("theirs"), READ_CONTROL);
        let before = list(&entry().unwrap().unwrap());
        // The test's own user, whom a folder can always be given to.
        let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{})", me());
        take(&folder, &me(), &sddl).unwrap();
        let itself = folder.itself(READ_CONTROL).unwrap();
        assert_eq!(security(&itself).unwrap().owner().unwrap(), me());
        assert!(list(&itself).starts_with("D:P"));
        assert_eq!(named(&list(&itself)).len(), 2);
        assert_eq!(list(&entry().unwrap().unwrap()), before);
        assert!(is_ours(&folder).unwrap());
        drop((itself, folder));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nfr5_a_folder_is_taken_only_when_its_owner_is_the_one_asked_for() {
        let dir = scratch("refused");
        let folder = held(&dir);
        let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{})", me());
        let owner = || {
            let itself = folder.itself(READ_CONTROL).unwrap();
            security(&itself).unwrap().owner().unwrap()
        };
        take(&folder, &me(), &sddl).unwrap();
        let refused = |why: String| {
            assert!(why.contains("is not used"), "{why}");
            assert_eq!(owner(), me());
        };
        // What names nobody is refused to every program.
        refused(take(&folder, "nobody", &sddl).unwrap_err());
        // An owner without an account Windows refuses to a program that may not restore files,
        // and gives to one that may, such as an administrator's. What is said is what is there.
        let gone = "S-1-5-21-1111111111-2222222222-3333333333-1001";
        match take(&folder, gone, &sddl) {
            Err(why) => refused(why),
            Ok(()) => {
                assert_eq!(owner(), gone);
                assert!(!is_ours(&folder).unwrap());
            }
        }
        drop(folder);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nfr5_what_belongs_to_another_user_is_found_however_deep_it_is() {
        let dir = scratch("others");
        let deep = dir.join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("disk"), b"disk").unwrap();
        // The test may run as an administrator, whose files are then not told apart: the files
        // are given to its own user.
        let folder = held(&dir);
        for (above, name) in [(&dir, "a"), (&dir.join("a"), "b"), (&deep, "disk")] {
            let above = held(above);
            let entry = above
                .open_entry(OsStr::new(name), WRITE_OWNER)
                .unwrap()
                .unwrap();
            set(&entry, &format!("O:{}", me()), OWNER_SECURITY_INFORMATION).unwrap();
        }
        assert!(of_others(&folder, Some(&me())).unwrap().is_empty());
        let nobody = "S-1-5-21-1111111111-2222222222-3333333333-1001";
        let above = folder.path().join("a");
        for user in [Some(nobody), None] {
            assert_eq!(of_others(&folder, user).unwrap(), [above.as_path()]);
        }
        drop(folder);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nfr5_an_access_list_names_whom_it_lets_in() {
        let list = "D:PAI(A;OICI;FA;;;SY)(A;;0x100020;;;S-1-5-32-545)";
        assert_eq!(named(list), ["SY", "S-1-5-32-545"]);
    }
}
