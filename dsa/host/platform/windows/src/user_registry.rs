//! The registry keys the window manager writes in each user's own classes: the protocol a
//! click on a notification launches, the AppUserModelID of each app that posted one, and the
//! "Android" entry of Explorer's navigation pane.
//! Uninstalling removes them for every user, signed in or not.
//!
//! What a program writes to `HKCU\Software\Classes` lands in the user's `UsrClass.dat`, which
//! Windows loads as `HKEY_USERS\<SID>_Classes` while the user is signed in. For a user who is
//! not, the uninstaller (running as SYSTEM) loads the file itself for as long as it needs it
//! (`user_hive`).

use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Registry::{
    RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::compositor::notifications::{OLD_PROTOCOL, PROTOCOL};
use crate::start_menu::{APP_ID_PREFIX, OLD_APP_ID_PREFIX};
use crate::user_hive::{Hive, Key};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn open(root: HKEY, path: &str) -> Option<HKEY> {
    let path = wide(path);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path; the key is closed by the caller.
    let code = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_ALL_ACCESS, &mut key) };
    (code == ERROR_SUCCESS).then_some(key)
}

pub(crate) fn subkeys(key: HKEY) -> Vec<String> {
    let mut names = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        // SAFETY: a buffer of the length given, and an open key.
        let code = unsafe {
            RegEnumKeyExW(
                key,
                index,
                name.as_mut_ptr(),
                &mut length,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if code != ERROR_SUCCESS {
            break;
        }
        names.push(String::from_utf16_lossy(&name[..length as usize]));
    }
    names
}

/// Removes DSA's keys from one user's classes: those of this version and those of the names
/// earlier versions used.
fn remove_from(classes: &Key) -> Vec<String> {
    let mut problems = remove_named(
        classes,
        &[PROTOCOL, OLD_PROTOCOL],
        &[APP_ID_PREFIX, OLD_APP_ID_PREFIX],
    );
    // "Android" in Explorer's navigation pane, with the user's key for the files door.
    if let Err(why) = classes.remove(&crate::android_files::navigation_key()) {
        problems.push(why);
    }
    problems
}

/// Removes the protocol keys `protocols`, and the AppUserModelId keys whose names start with
/// one of `prefixes`, from `classes`.
fn remove_named(classes: &Key, protocols: &[&str], prefixes: &[&str]) -> Vec<String> {
    let mut problems = Vec::new();
    for protocol in protocols {
        problems.extend(classes.remove(protocol).err());
    }
    let ids = match classes.below("AppUserModelId") {
        Ok(Some(ids)) => ids,
        Ok(None) => return problems,
        Err(why) => {
            problems.push(why);
            return problems;
        }
    };
    match ids.names() {
        Ok(names) => problems.extend(
            names
                .iter()
                .filter(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)))
                .filter_map(|name| ids.remove(name).err()),
        ),
        Err(why) => problems.push(why),
    }
    problems
}

/// Turns on a privilege this process holds but has off, as SYSTEM holds the two that loading a
/// hive needs.
pub(crate) fn enable_privilege(name: &str) -> Result<(), String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: this process's own token, closed below.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    } == 0
    {
        return Err(format!(
            "opening this process's token: {}",
            std::io::Error::last_os_error()
        ));
    }
    let name_w = wide(name);
    let mut luid = LUID {
        LowPart: 0,
        HighPart: 0,
    };
    // SAFETY: a NUL-terminated name and a LUID to write.
    let found = unsafe { LookupPrivilegeValueW(std::ptr::null(), name_w.as_ptr(), &mut luid) };
    let result = if found == 0 {
        Err(format!("{name}: {}", std::io::Error::last_os_error()))
    } else {
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: an open token and one privilege.
        if unsafe {
            AdjustTokenPrivileges(
                token,
                0,
                &privileges,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            Err(format!("{name}: {}", std::io::Error::last_os_error()))
        } else {
            Ok(())
        }
    };
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(token) };
    result
}

/// Removes, from the current user's classes, the keys earlier versions wrote under names this
/// version no longer uses: the `dsa-notification` protocol and the `DSA.<package>`
/// AppUserModelIDs. The window manager does this each time it starts, so an upgrade leaves
/// nothing behind. Returns what could not be removed, to report.
pub fn remove_old_names_for_current_user() -> Vec<String> {
    match Key::open(HKEY_CURRENT_USER, "Software\\Classes") {
        Ok(Some(classes)) => remove_named(&classes, &[OLD_PROTOCOL], &[OLD_APP_ID_PREFIX]),
        Ok(None) => Vec::new(),
        Err(why) => vec![why],
    }
}

/// Removes DSA's keys from the classes of the user `sid`, whose local application data folder
/// is `local_app_data`. Returns what could not be removed, to report.
pub fn remove_user_keys(sid: &str, local_app_data: &Path) -> Vec<String> {
    crate::user_hive::remove_from(sid, &Hive::Classes(local_app_data), remove_from)
}
