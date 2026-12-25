//! The Windows adapter of the storage port gives the same places as the paths module.

use std::path::{Path, PathBuf};

use dsa_host_core::host_paths::HostPaths;
use dsa_host_windows::paths::{MachineRoot, UserRoot, WindowsHostPaths};

const SID: &str = "S-1-5-21-1-2-3-1001";

fn paths() -> WindowsHostPaths {
    WindowsHostPaths::new(
        MachineRoot::at(r"C:\ProgramData\DSA"),
        Box::new(|sid| match sid {
            SID => Ok(UserRoot::in_local_app_data(Path::new(
                r"C:\Users\alice\AppData\Local",
            ))),
            _ => Err(format!("no profile for {sid}")),
        }),
    )
}

#[test]
fn fr19_windows_host_paths_match_the_machine_root() {
    let paths = paths();
    let machine = MachineRoot::at(r"C:\ProgramData\DSA");
    assert_eq!(paths.machine_data(), PathBuf::from(r"C:\ProgramData\DSA"));
    assert_eq!(paths.images(), machine.images());
    assert_eq!(paths.updates(), machine.updates());
    assert_eq!(paths.settings(), machine.settings());
    assert_eq!(paths.machine_logs(), machine.logs());
    assert_eq!(paths.machine_tmp(), machine.tmp());
}

#[test]
fn fr19_windows_host_paths_match_the_user_root() {
    let paths = paths();
    let user = UserRoot::in_local_app_data(Path::new(r"C:\Users\alice\AppData\Local"));
    assert_eq!(paths.user_data(SID).unwrap(), user.dir());
    assert_eq!(paths.apps(SID).unwrap(), user.apps());
    assert_eq!(paths.user_logs(SID).unwrap(), user.logs());
    assert_eq!(paths.user_tmp(SID).unwrap(), user.tmp());
    assert!(paths.user_data("S-1-5-21-9").is_err());
}

mod user_data_folder {
    use super::*;
    use dsa_host_windows::paths::{UserDataLocation, DEFAULT_USER_DATA_FOLDER};

    fn alice(variable: &str) -> Result<PathBuf, String> {
        match variable {
            "LOCALAPPDATA" => Ok(PathBuf::from(r"C:\Users\alice\AppData\Local")),
            "APPDATA" => Ok(PathBuf::from(r"C:\Users\alice\AppData\Roaming")),
            "USERPROFILE" => Ok(PathBuf::from(r"C:\Users\alice")),
            other => Err(format!("{other} unknown")),
        }
    }

    #[test]
    fn fr19_user_data_folder_default_is_local_app_data() {
        let location = UserDataLocation::parse("").unwrap();
        assert_eq!(location, UserDataLocation::default());
        assert_eq!(location.text(), DEFAULT_USER_DATA_FOLDER);
        assert_eq!(
            location.root_with(SID, &alice).unwrap(),
            UserRoot::in_local_app_data(Path::new(r"C:\Users\alice\AppData\Local"))
        );
    }

    #[test]
    fn fr19_user_data_folder_per_user_location_expands_for_each_user() {
        let location = UserDataLocation::parse(r"%appdata%\Thing\DSA\").unwrap();
        assert_eq!(location.text(), r"%APPDATA%\Thing\DSA");
        assert_eq!(
            location.root_with(SID, &alice).unwrap().dir(),
            Path::new(r"C:\Users\alice\AppData\Roaming\Thing\DSA")
        );
        let bob = |variable: &str| {
            alice(variable).map(|p| PathBuf::from(p.to_string_lossy().replace("alice", "bob")))
        };
        assert_eq!(
            location.root_with(SID, &bob).unwrap().dir(),
            Path::new(r"C:\Users\bob\AppData\Roaming\Thing\DSA")
        );
        assert!(location.users_dir().is_none());
    }

    #[test]
    fn fr19_user_data_folder_rejects_what_is_not_a_users_folder_or_a_full_path() {
        for bad in [
            r"%TEMP%\DSA",
            r"%LOCALAPPDATA%\%X%",
            r"DSA",
            r"D:\",
            r"D:\a%b",
            "%LOCALAPPDATA",
        ] {
            assert!(UserDataLocation::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fr19_user_data_folder_other_folder_holds_one_folder_per_sid() {
        let location = UserDataLocation::parse(r"D:\DSA-data").unwrap();
        assert_eq!(
            location.users_dir().unwrap(),
            Path::new(r"D:\DSA-data\users")
        );
        assert_eq!(
            location.root_with(SID, &alice).unwrap().android_disk(),
            Path::new(r"D:\DSA-data\users\S-1-5-21-1-2-3-1001\android.vhdx")
        );
        assert!(location.root_with(r"..\x", &alice).is_err());
    }

    #[test]
    fn fr19_user_data_folder_picked_inside_the_installers_profile_becomes_a_variable() {
        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let roaming = PathBuf::from(r"C:\Users\alice\AppData\Roaming");
        let profile = PathBuf::from(r"C:\Users\alice");
        let own = [
            ("LOCALAPPDATA", local.as_path()),
            ("APPDATA", roaming.as_path()),
            ("USERPROFILE", profile.as_path()),
        ];
        let pick = |folder| UserDataLocation::for_picked_folder(folder, &own);
        assert_eq!(
            pick(r"C:\Users\Alice\AppData\Local\DSA"),
            r"%LOCALAPPDATA%\DSA"
        );
        assert_eq!(pick(r"C:\Users\alice\AppData\Roaming"), "%APPDATA%");
        assert_eq!(pick(r"C:\Users\alice\Android\"), r"%USERPROFILE%\Android");
        assert_eq!(pick(r"C:\Users\alicex\DSA"), r"C:\Users\alicex\DSA");
        assert_eq!(pick(r"D:\DSA-data"), r"D:\DSA-data");

        // Case folding that changes UTF-8 byte length must not panic or slice mid-codepoint.
        let kelvin = PathBuf::from("C:\\Users\\\u{212A}");
        let dotted_i = PathBuf::from("C:\\Users\\\u{0130}");
        let unicode_own = [
            ("USERPROFILE", kelvin.as_path()),
            ("LOCALAPPDATA", dotted_i.as_path()),
        ];
        assert_eq!(
            UserDataLocation::for_picked_folder(r"C:\Users\k", &unicode_own),
            "%USERPROFILE%"
        );
        assert_eq!(
            UserDataLocation::for_picked_folder("C:\\Users\\i\u{0307}\\DSA", &unicode_own),
            r"%LOCALAPPDATA%\DSA"
        );
    }
}
