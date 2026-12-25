//! Where a user's local application data lives, found from their SID.
//!
//! The service runs as SYSTEM, so it cannot ask for "my" `%LOCALAPPDATA%`; it looks up the
//! caller's. Windows records each profile's folder under `ProfileList` in the machine's
//! registry. A user who moved their local application data has the new place in their own
//! registry hive, which is loaded while they are signed in, as they are when they ask for
//! Android. Without that entry the folder is the profile's `AppData\Local`, which is where
//! WSL keeps each user's distribution disks too.

use std::path::PathBuf;

use crate::user_folders::{folder_of, user_setting, UserFolder};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The local application data folder of the user with SID `sid`.
pub fn local_app_data(sid: &str) -> Result<PathBuf, String> {
    folder_of(sid, UserFolder::LocalAppData)
}

/// The profile folder (home folder, `C:\Users\<name>`) of the user with SID `sid`.
pub fn profile_folder(sid: &str) -> Result<PathBuf, String> {
    folder_of(sid, UserFolder::Profile)
}

/// Where the adb of the user with SID `sid` keeps its public key: the folder their own
/// `ANDROID_USER_HOME` names (read from their registry hive, which is loaded while they are
/// signed in), then `.android` in their profile folder. Their `%USERPROFILE%` in it is theirs, not
/// the service's.
pub fn adb_key_files(sid: &str) -> Vec<PathBuf> {
    let Ok(home) = profile_folder(sid) else {
        return Vec::new();
    };
    let named = user_setting(sid, "Environment", "ANDROID_USER_HOME")
        .map(|text| text.replace("%USERPROFILE%", &home.to_string_lossy()))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    dsa_host_core::adb_keys::key_files(&home, named.as_deref())
}

/// The profile folder of every user Windows has one for.
pub fn profile_folders() -> Vec<PathBuf> {
    profiles().into_iter().map(|(_, folder)| folder).collect()
}

/// The SID and profile folder of every user Windows has one for.
pub fn profiles() -> Vec<(String, PathBuf)> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, KEY_READ,
    };
    const LIST: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
    let list = wide(LIST);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: a NUL-terminated name; the key is closed below.
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, list.as_ptr(), 0, KEY_READ, &mut key) }
        != ERROR_SUCCESS
    {
        return Vec::new();
    }
    let mut sids = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        // SAFETY: a buffer of the length given; the key opened above.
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
        sids.push(String::from_utf16_lossy(&name[..length as usize]));
    }
    // SAFETY: the key opened above, closed once.
    unsafe { RegCloseKey(key) };
    sids.into_iter()
        .filter_map(|sid| {
            let folder = profile_folder(&sid).ok()?;
            Some((sid, folder))
        })
        .collect()
}
