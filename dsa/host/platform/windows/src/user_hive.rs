//! The registry keys of a user, as the uninstaller, which is SYSTEM, changes them.
//!
//! A user's registry is two files in their profile: `NTUSER.DAT`, which Windows loads as
//! `HKEY_USERS\<SID>` while they are signed in, and `UsrClass.dat`, loaded as
//! `HKEY_USERS\<SID>_Classes`. For a user who is not signed in the uninstaller loads the file
//! itself for as long as it needs it.
//!
//! - keys of a signed-in user are removed with that user's own rights first;
//! - a key is opened as itself and must be where it was asked for, so a registry link is removed
//!   as the link it is and never followed ([`Key`]);
//! - a file is loaded from a folder that is held, must be a plain file with one name, and must be
//!   the one Windows then has loaded.

use std::ffi::OsStr;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows_sys::Wdk::System::Registry::{KeyNameInformation, NtDeleteKey, NtQueryKey};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE,
    NTSTATUS,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFinalPathNameByHandleW, DELETE, FILE_NAME_NORMALIZED, VOLUME_NAME_NT,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegLoadKeyW, RegOpenKeyExW, RegUnLoadKeyW, HKEY,
    HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, REG_OPTION_OPEN_LINK,
};

use crate::held_folder::{shown, HeldFolder, Reach};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn os_error(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

fn nt_error(status: NTSTATUS) -> io::Error {
    // SAFETY: takes a number and gives one.
    os_error(unsafe { RtlNtStatusToDosError(status) })
}

/// An open registry key, closed when dropped, with the name the kernel knows it by
/// (`\REGISTRY\USER\...`).
pub(crate) struct Key {
    key: HKEY,
    name: String,
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: a key this process opened, closed once.
        unsafe { RegCloseKey(self.key) };
    }
}

impl Key {
    /// The key at `path` in `root`, wherever that leads. `None` when it is not there.
    pub(crate) fn open(root: HKEY, path: &str) -> Result<Option<Key>, String> {
        Key::open_with(root, path, 0, KEY_READ).map_err(|e| format!("opening {path}: {e}"))
    }

    fn open_with(root: HKEY, path: &str, options: u32, access: u32) -> io::Result<Option<Key>> {
        let path_w = wide(path);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: a NUL-terminated path; the key is closed by `Key`.
        match unsafe { RegOpenKeyExW(root, path_w.as_ptr(), options, access, &mut key) } {
            ERROR_SUCCESS => {}
            ERROR_FILE_NOT_FOUND => return Ok(None),
            code => return Err(os_error(code)),
        }
        let mut key = Key {
            key,
            name: String::new(),
        };
        key.name = key.real_name()?;
        Ok(Some(key))
    }

    fn real_name(&self) -> io::Result<String> {
        // The length of the name in bytes, and the name: at most 32,767 characters.
        let mut buffer = vec![0u32; 1 + 32_768 / 2];
        let mut length = 0u32;
        // SAFETY: an open key and a buffer of the size given.
        let status = unsafe {
            NtQueryKey(
                self.key as HANDLE,
                KeyNameInformation,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 4) as u32,
                &mut length,
            )
        };
        if status < 0 {
            return Err(nt_error(status));
        }
        let characters = buffer[0] as usize / 2;
        let name: Vec<u16> = buffer[1..]
            .iter()
            .flat_map(|two| [*two as u16, (*two >> 16) as u16])
            .take(characters)
            .collect();
        Ok(String::from_utf16_lossy(&name))
    }

    /// The key at `path` in this one, itself. `None` when it is not there, and an error when a
    /// link on the way leads somewhere else.
    pub(crate) fn below(&self, path: &str) -> Result<Option<Key>, String> {
        self.below_with(path, KEY_READ)
    }

    fn below_with(&self, path: &str, access: u32) -> Result<Option<Key>, String> {
        let found = Key::open_with(self.key, path, REG_OPTION_OPEN_LINK, access)
            .map_err(|e| format!("opening {path}: {e}"))?;
        if let Some(key) = &found {
            let expected = format!("{}\\{path}", self.name);
            if key.name.to_lowercase() != expected.to_lowercase() {
                return Err(format!(
                    "the registry key {expected} is really {}, so it is left alone",
                    key.name
                ));
            }
        }
        Ok(found)
    }

    /// The names of the keys in it.
    pub(crate) fn names(&self) -> Result<Vec<String>, String> {
        let mut names = Vec::new();
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut length = name.len() as u32;
            // SAFETY: a buffer of the length given, and an open key.
            let code = unsafe {
                RegEnumKeyExW(
                    self.key,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            match code {
                ERROR_SUCCESS => {}
                ERROR_NO_MORE_ITEMS => break,
                code => return Err(format!("reading {}: {}", self.name, os_error(code))),
            }
            names.push(String::from_utf16_lossy(&name[..length as usize]));
        }
        Ok(names)
    }

    /// Removes the key at `path` in this one with every key in it. A link goes as the link it is.
    /// One that is not there is no error.
    pub(crate) fn remove(&self, path: &str) -> Result<(), String> {
        let Some(key) = self.below_with(path, KEY_READ | DELETE)? else {
            return Ok(());
        };
        for name in key.names()? {
            key.remove(&name)?;
        }
        // SAFETY: a key opened with the right to delete it.
        let status = unsafe { NtDeleteKey(key.key as HANDLE) };
        if status < 0 {
            return Err(format!("removing {}: {}", key.name, nt_error(status)));
        }
        Ok(())
    }
}

/// One of the two parts of a user's registry.
pub(crate) enum Hive<'a> {
    /// What they see as `HKEY_CURRENT_USER`; their profile's folder.
    Settings(&'a Path),
    /// What they see as `HKEY_CURRENT_USER\Software\Classes`; their local application data.
    Classes(&'a Path),
}

impl Hive<'_> {
    /// The name under `HKEY_USERS` that Windows loads it by.
    fn loaded_as(&self, sid: &str) -> String {
        match self {
            Hive::Settings(_) => sid.to_string(),
            Hive::Classes(_) => format!("{sid}_Classes"),
        }
    }

    fn file(&self) -> PathBuf {
        match self {
            Hive::Settings(profile) => crate::paths::user_hive_in_profile(profile),
            Hive::Classes(local) => local.join("Microsoft").join("Windows").join("UsrClass.dat"),
        }
    }

    /// The name under `HKEY_USERS` it is loaded by here, for a user who is not signed in.
    fn mount(&self) -> &'static str {
        match self {
            Hive::Settings(_) => "DSA-Uninstall-User",
            Hive::Classes(_) => "DSA-Uninstall-Classes",
        }
    }
}

/// Runs `work`, which removes keys and returns what could not be removed, on a part of the
/// registry of the user with SID `sid`. A user without one has nothing to remove.
pub(crate) fn remove_from(
    sid: &str,
    hive: &Hive,
    work: impl Fn(&Key) -> Vec<String>,
) -> Vec<String> {
    let on = |path: &str| match Key::open(HKEY_USERS, path) {
        Ok(Some(key)) => work(&key),
        Ok(None) => Vec::new(),
        Err(why) => vec![why],
    };
    let loaded = hive.loaded_as(sid);
    match Key::open(HKEY_USERS, &loaded) {
        Ok(Some(_)) => {
            return match crate::safe_fs::as_user(sid, || on(&loaded)) {
                Ok(problems) if problems.is_empty() => problems,
                _ => on(&loaded),
            }
        }
        Ok(None) => {}
        Err(why) => return vec![why],
    }
    match with_loaded(&hive.file(), hive.mount(), on) {
        Ok(problems) => problems.unwrap_or_default(),
        Err(why) => vec![why],
    }
}

/// A hive this process loaded, unloaded when dropped. Every key in it must be closed by then.
struct Loaded(Vec<u16>);

impl Drop for Loaded {
    fn drop(&mut self) {
        // SAFETY: the hive loaded in `with_loaded`.
        unsafe { RegUnLoadKeyW(HKEY_USERS, self.0.as_ptr()) };
    }
}

/// Loads the hive in `file` as `HKEY_USERS\<mount>`, runs `work` with that name, and unloads it.
/// `None` when there is no such file. Loading needs two privileges, which SYSTEM and an
/// administrator hold.
fn with_loaded<T>(
    file: &Path,
    mount: &str,
    work: impl FnOnce(&str) -> T,
) -> Result<Option<T>, String> {
    let (Some(folder), Some(name)) = (file.parent(), file.file_name()) else {
        return Err(format!("{} is not a file", file.display()));
    };
    let Some(folder) = HeldFolder::open(folder, Reach::ThisComputer)? else {
        return Ok(None);
    };
    let Some(before) = plain(&folder, name)? else {
        return Ok(None);
    };
    for privilege in ["SeBackupPrivilege", "SeRestorePrivilege"] {
        crate::user_registry::enable_privilege(privilege)?;
    }
    let path = folder.path().join(name);
    let (mount_w, path_w) = (wide(mount), wide(&path.to_string_lossy()));
    // SAFETY: NUL-terminated names; the hive is unloaded by `Loaded`.
    let code = unsafe { RegLoadKeyW(HKEY_USERS, mount_w.as_ptr(), path_w.as_ptr()) };
    if code != ERROR_SUCCESS {
        return Err(format!("loading {}: {}", shown(&path), os_error(code)));
    }
    let _loaded = Loaded(mount_w);
    // Windows keeps the file it loaded from being replaced, so what is there now is that file.
    let after = plain(&folder, name)?;
    let source = crate::user_folders::read_string(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\hivelist",
        &format!(r"\REGISTRY\USER\{mount}"),
        false,
    )?;
    let same = after.as_ref() == Some(&before)
        && source.is_some_and(|source| source.to_lowercase() == before.path.to_lowercase());
    if !same {
        return Err(format!(
            "{} was replaced while it was loaded, so it is left alone",
            shown(&path)
        ));
    }
    Ok(Some(work(mount)))
}

/// Which file is at a name: its place on its volume, and the path the kernel knows it by.
#[derive(PartialEq, Eq)]
struct Which {
    volume: u32,
    index: (u32, u32),
    path: String,
}

/// The plain file `name` in `folder`, with no other name. `None` when it is not there.
fn plain(folder: &HeldFolder, name: &OsStr) -> Result<Option<Which>, String> {
    let path = folder.path().join(name);
    if !crate::safe_fs::check_plain_file(&path)? {
        return Ok(None);
    }
    let Some(file) = folder.open_entry(name, 0)? else {
        return Ok(None);
    };
    let read = |e: io::Error| format!("reading {}: {e}", shown(&path));
    let information = crate::safe_fs::information(&file).map_err(read)?;
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: an open handle and a buffer of the length given.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle() as HANDLE,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_NT,
        )
    } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(read(io::Error::last_os_error()));
    }
    Ok(Some(Which {
        volume: information.dwVolumeSerialNumber,
        index: (information.nFileIndexHigh, information.nFileIndexLow),
        path: String::from_utf16_lossy(&buffer[..length]),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Registry::{
        RegCreateKeyExW, RegLoadAppKeyW, RegSetValueExW, KEY_ALL_ACCESS, KEY_CREATE_LINK, REG_LINK,
        REG_OPTION_CREATE_LINK, REG_OPTION_NON_VOLATILE,
    };

    /// A registry of its own in a file in a temporary folder, which only this process sees.
    struct Scratch {
        dir: PathBuf,
        root: Option<Key>,
    }

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!("dsa-hive-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let file = wide(&dir.join("hive.dat").to_string_lossy());
            let mut key: HKEY = std::ptr::null_mut();
            // SAFETY: a NUL-terminated path; the key is closed by `Key`.
            let code = unsafe { RegLoadAppKeyW(file.as_ptr(), &mut key, KEY_ALL_ACCESS, 0, 0) };
            assert_eq!(code, ERROR_SUCCESS);
            let mut root = Key {
                key,
                name: String::new(),
            };
            root.name = root.real_name().unwrap();
            Scratch {
                dir,
                root: Some(root),
            }
        }

        fn root(&self) -> &Key {
            self.root.as_ref().unwrap()
        }

        fn create(&self, path: &str, options: u32) -> Key {
            let path_w = wide(path);
            let mut key: HKEY = std::ptr::null_mut();
            // SAFETY: a NUL-terminated path; the key is closed by `Key`.
            let code = unsafe {
                RegCreateKeyExW(
                    self.root().key,
                    path_w.as_ptr(),
                    0,
                    std::ptr::null(),
                    options,
                    KEY_ALL_ACCESS | KEY_CREATE_LINK,
                    std::ptr::null(),
                    &mut key,
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(code, ERROR_SUCCESS, "creating {path}");
            Key {
                key,
                name: String::new(),
            }
        }

        fn key(&self, path: &str) {
            self.create(path, REG_OPTION_NON_VOLATILE);
        }

        fn link(&self, path: &str, to: &str) {
            let link = self.create(path, REG_OPTION_CREATE_LINK);
            let target: Vec<u16> = format!("{}\\{to}", self.root().name)
                .encode_utf16()
                .collect();
            let name = wide("SymbolicLinkValue");
            // SAFETY: an open key and the bytes of the target, which has no NUL at its end.
            let code = unsafe {
                RegSetValueExW(
                    link.key,
                    name.as_ptr(),
                    0,
                    REG_LINK,
                    target.as_ptr().cast(),
                    (target.len() * 2) as u32,
                )
            };
            assert_eq!(code, ERROR_SUCCESS, "linking {path}");
        }

        fn has(&self, path: &str) -> bool {
            self.root().below(path).unwrap().is_some()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            self.root = None;
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn fr19_a_key_goes_with_every_key_in_it_and_no_other() {
        let scratch = Scratch::new("tree");
        scratch.key(r"ours\shell\open\command");
        scratch.key(r"ours\DefaultIcon");
        scratch.key("theirs");
        scratch.root().remove("OURS").unwrap();
        scratch.root().remove("ours").unwrap();
        assert_eq!(scratch.root().names().unwrap(), ["theirs"]);
    }

    #[test]
    fn nfr5_a_link_goes_as_the_link_it_is() {
        let scratch = Scratch::new("link");
        scratch.key(r"kept\inside");
        scratch.key("ours");
        scratch.link("linked", "kept");
        scratch.link(r"ours\inner", "kept");
        scratch.root().remove("linked").unwrap();
        scratch.root().remove("ours").unwrap();
        assert!(!scratch.has("linked") && !scratch.has("ours"));
        assert!(scratch.has(r"kept\inside"), "what the links led to stays");
    }

    #[test]
    fn nfr5_a_file_that_is_a_link_or_has_another_name_is_not_loaded() {
        let scratch = Scratch::new("plain");
        let (one, two) = (scratch.dir.join("one.dat"), scratch.dir.join("two.dat"));
        std::fs::write(&one, b"x").unwrap();
        std::fs::hard_link(&one, &two).unwrap();
        let loaded = with_loaded(&two, "DSA-Test-Not-Loaded", |_| ());
        assert!(loaded.unwrap_err().contains("hard link"));
        let missing = scratch.dir.join("nothing").join("UsrClass.dat");
        assert!(with_loaded(&missing, "DSA-Test-Not-Loaded", |_| ())
            .unwrap()
            .is_none());
    }

    /// Loading a hive under `HKEY_USERS` needs an administrator.
    #[test]
    #[ignore = "needs an administrator: loads a registry file from a temporary folder"]
    fn fr19_a_signed_out_users_keys_go_from_their_file() {
        let mut scratch = Scratch::new("load");
        scratch.key(r"ours\inside");
        scratch.key(r"kept\inside");
        scratch.link("linked", "kept");
        // Closed, which writes the file.
        scratch.root = None;
        let file = scratch.dir.join("hive.dat");
        let mount = format!("DSA-Test-{}", std::process::id());
        let removed = with_loaded(&file, &mount, |path| {
            let key = Key::open(HKEY_USERS, path).unwrap().unwrap();
            key.remove("ours").unwrap();
            key.remove("linked").unwrap();
            key.names().unwrap()
        });
        assert_eq!(removed.unwrap().unwrap(), ["kept"]);
        assert!(Key::open(HKEY_USERS, &mount).unwrap().is_none(), "unloaded");
        let again = with_loaded(&file, &mount, |path| {
            Key::open(HKEY_USERS, path).unwrap().unwrap().names()
        });
        assert_eq!(again.unwrap().unwrap().unwrap(), ["kept"]);
    }
}
