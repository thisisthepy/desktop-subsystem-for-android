//! Where a user's own folders are.
//!
//! A program's environment is not asked. It comes from whoever started the program, and a program
//! started as another user (`runas`, a task, a service) can have the environment of the one who
//! started it. `SHGetKnownFolderPath` is no better: for the user a process runs as it goes by the
//! process's `%USERPROFILE%`, with the user's token too. So the user is taken from the process's
//! token, the profile folder from the machine's list of profiles, and a folder that the user moved
//! from their own registry.

use std::io;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_LOCAL_MACHINE, HKEY_USERS, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::pipe::{current_user_sid, OwnedHandle};

/// A folder that each user has one of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserFolder {
    Profile,
    LocalAppData,
    RoamingAppData,
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    Screenshots,
}

impl UserFolder {
    /// The name of the user's setting for a folder they moved, and where it is otherwise: the
    /// folder it is in, and its place there. The profile folder has neither.
    fn place(self) -> Option<(&'static str, UserFolder, &'static str)> {
        use UserFolder::*;
        Some(match self {
            Profile => return None,
            LocalAppData => ("Local AppData", Profile, r"AppData\Local"),
            RoamingAppData => ("AppData", Profile, r"AppData\Roaming"),
            Desktop => ("Desktop", Profile, "Desktop"),
            Documents => ("Personal", Profile, "Documents"),
            Downloads => (
                "{374DE290-123F-4565-9164-39C4925E467B}",
                Profile,
                "Downloads",
            ),
            Music => ("My Music", Profile, "Music"),
            Pictures => ("My Pictures", Profile, "Pictures"),
            Videos => ("My Video", Profile, "Videos"),
            Screenshots => (
                "{B7BEDE81-DF94-4682-A7D8-57A52620B86F}",
                Pictures,
                "Screenshots",
            ),
        })
    }
}

/// `folder` of the user this process runs as.
pub fn own_folder(folder: UserFolder) -> Result<PathBuf, String> {
    let sid = current_user_sid().map_err(|why| format!("reading this user's SID: {why}"))?;
    find(&sid, folder, &expanded_for_this_user)
}

/// `folder` of the user with SID `sid`. Their own registry says where they moved it, which is
/// loaded while they are signed in. A setting with variables of theirs other than
/// `%USERPROFILE%` cannot be read for another user, so the usual place stands for it.
pub fn folder_of(sid: &str, folder: UserFolder) -> Result<PathBuf, String> {
    find(sid, folder, &|_| None)
}

fn find(
    sid: &str,
    folder: UserFolder,
    expand: &dyn Fn(&str) -> Option<String>,
) -> Result<PathBuf, String> {
    let profile = read_string(
        HKEY_LOCAL_MACHINE,
        &format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}"),
        "ProfileImagePath",
        true,
    )?
    .ok_or_else(|| format!("Windows has no profile folder for {sid}; sign in once first"))?;
    const MOVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders";
    let setting = |name: &str| user_setting(sid, MOVED, name);
    Ok(resolve(&profile, folder, &setting, expand))
}

/// Where `folder` is for the user of `profile`, by their settings. `expand` gives a text with
/// variables other than `%USERPROFILE%` their values, or `None` when it cannot.
fn resolve(
    profile: &str,
    folder: UserFolder,
    setting: &dyn Fn(&str) -> Option<String>,
    expand: &dyn Fn(&str) -> Option<String>,
) -> PathBuf {
    let Some((name, parent, usual)) = folder.place() else {
        return PathBuf::from(profile);
    };
    let moved = setting(name).and_then(|text| {
        const PROFILE: &str = "%USERPROFILE%";
        let text = match text.get(..PROFILE.len()) {
            Some(head) if head.eq_ignore_ascii_case(PROFILE) => {
                format!("{profile}{}", &text[PROFILE.len()..])
            }
            _ => text,
        };
        let text = if text.contains('%') {
            expand(&text)?
        } else {
            text
        };
        (!text.contains('%') && Path::new(&text).is_absolute()).then(|| PathBuf::from(text))
    });
    moved.unwrap_or_else(|| resolve(profile, parent, setting, expand).join(usual))
}

/// `text` with the variables of the user this process runs as, whatever its own are.
fn expanded_for_this_user(text: &str) -> Option<String> {
    type Expand = unsafe extern "system" fn(HANDLE, *const u16, *mut u16, u32) -> i32;
    // Loaded only for this: hardly anybody's settings name other variables.
    let library = wide("userenv.dll");
    // SAFETY: a library of the system's, by its name, and a function of it with the type it has.
    let expand: Expand = unsafe {
        let library = LoadLibraryExW(
            library.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if library.is_null() {
            return None;
        }
        std::mem::transmute::<unsafe extern "system" fn() -> isize, Expand>(GetProcAddress(
            library,
            c"ExpandEnvironmentStringsForUserW".as_ptr().cast(),
        )?)
    };
    let mut token: HANDLE = std::ptr::null_mut();
    let rights = TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_DUPLICATE;
    // SAFETY: this process's own token, closed when it is dropped.
    if unsafe { OpenProcessToken(GetCurrentProcess(), rights, &mut token) } == 0 {
        return None;
    }
    let token = OwnedHandle(token);
    let text = wide(text);
    // The most characters a path can have.
    let mut room = vec![0u16; 32768];
    // SAFETY: NUL-terminated text, and room of the length given.
    let done = unsafe { expand(token.0, text.as_ptr(), room.as_mut_ptr(), room.len() as u32) };
    let length = room.iter().position(|&c| c == 0)?;
    (done != 0).then(|| String::from_utf16_lossy(&room[..length]))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The text `name` in `key` of the registry of the user with SID `sid`, its variables as they are
/// written. `None` when there is none, or the user is not signed in.
pub fn user_setting(sid: &str, key: &str, name: &str) -> Option<String> {
    read_string(HKEY_USERS, &format!(r"{sid}\{key}"), name, false).unwrap_or(None)
}

/// Reads a string value; `None` when the key or value is absent.
pub(crate) fn read_string(
    root: HKEY,
    key: &str,
    value: &str,
    expand: bool,
) -> Result<Option<String>, String> {
    let (key_w, value_w) = (wide(key), wide(value));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | if expand { 0 } else { RRF_NOEXPAND };
    let mut size = 0u32;
    // SAFETY: NUL-terminated names; a null buffer asks for the size only.
    let code = unsafe {
        RegGetValueW(
            root,
            key_w.as_ptr(),
            value_w.as_ptr(),
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if code != ERROR_SUCCESS {
        return Err(format!(
            "reading {key}\\{value}: {}",
            io::Error::from_raw_os_error(code as i32)
        ));
    }
    let mut buffer = vec![0u16; size as usize / 2 + 1];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the buffer holds `size` bytes.
    let code = unsafe {
        RegGetValueW(
            root,
            key_w.as_ptr(),
            value_w.as_ptr(),
            flags,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(format!(
            "reading {key}\\{value}: {}",
            io::Error::from_raw_os_error(code as i32)
        ));
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Ok(Some(String::from_utf16_lossy(&buffer[..len])))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = r"C:\Users\alice";

    fn place(
        folder: UserFolder,
        settings: &[(&str, &str)],
        expand: &dyn Fn(&str) -> Option<String>,
    ) -> PathBuf {
        let setting = |name: &str| {
            let found = settings.iter().find(|(its, _)| *its == name);
            found.map(|(_, value)| (*value).to_owned())
        };
        resolve(PROFILE, folder, &setting, expand)
    }

    #[test]
    fn pr5_a_moved_local_app_data_is_followed_and_an_unexpandable_one_is_not() {
        let usual = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let moved = |to: &str| {
            place(UserFolder::LocalAppData, &[("Local AppData", to)], &|_| {
                None
            })
        };
        assert_eq!(place(UserFolder::LocalAppData, &[], &|_| None), usual);
        assert_eq!(moved(r"%USERPROFILE%\AppData\Local"), usual);
        assert_eq!(moved(r"%UserProfile%\AppData\Local"), usual);
        assert_eq!(
            moved(r"D:\Profiles\alice\Local"),
            PathBuf::from(r"D:\Profiles\alice\Local")
        );
        assert_eq!(moved(r"%HOMESHARE%\Local"), usual);
        assert_eq!(moved(""), usual);
    }

    #[test]
    fn nfr5_the_users_own_variables_are_read_and_a_folder_is_found_in_a_moved_one() {
        let own = |text: &str| Some(text.replace("%USERNAME%", "alice"));
        let documents = [("Personal", r"\\server\homes\%USERNAME%\Documents")];
        assert_eq!(
            place(UserFolder::Documents, &documents, &own),
            PathBuf::from(r"\\server\homes\alice\Documents")
        );
        let pictures = [("My Pictures", r"D:\Pictures")];
        assert_eq!(
            place(UserFolder::Screenshots, &pictures, &own),
            PathBuf::from(r"D:\Pictures\Screenshots")
        );
    }

    /// The part of [`nfr5_the_environment_of_whoever_started_a_program_moves_no_folder`] in the
    /// program that is started: it says where its folders are.
    #[test]
    #[ignore = "run by the test below, with another environment"]
    fn says_where_the_folders_are() {
        for folder in [
            UserFolder::LocalAppData,
            UserFolder::RoamingAppData,
            UserFolder::Documents,
        ] {
            println!("folder: {}", own_folder(folder).unwrap().display());
        }
        let expanded = expanded_for_this_user("%USERPROFILE%").unwrap();
        println!("folder: {expanded}");
    }

    #[test]
    fn nfr5_the_environment_of_whoever_started_a_program_moves_no_folder() {
        let said = |other: bool| {
            let mut run = std::process::Command::new(std::env::current_exe().unwrap());
            run.args(["--ignored", "--nocapture", "says_where_the_folders_are"]);
            if other {
                for name in ["USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
                    run.env(name, r"C:\Users\somebody-else");
                }
            }
            let out = run.output().unwrap();
            assert!(out.status.success(), "{out:?}");
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let folders: Vec<String> = (text.lines())
                .filter_map(|line| Some(line.split_once("folder: ")?.1.to_owned()))
                .collect();
            assert_eq!(folders.len(), 4, "{text}");
            folders
        };
        let mine = said(false);
        assert_eq!(said(true), mine);
        assert!(!mine.iter().any(|folder| folder.contains("somebody-else")));
    }
}
