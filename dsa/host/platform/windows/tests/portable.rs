//! Portable mode host paths, config resolution, NTFS checks, initialization, and shortcut
//! updates on Windows.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use dsa_host_core::guest_display::Monitor;
use dsa_host_core::host_paths::HostPaths;
use dsa_host_core::portable::{PortableConfig, PortableKeyMode, PortableLayout, PORTABLE_MARKER};
use dsa_host_windows::host_config::HostConfig;
use dsa_host_windows::monitors::{
    recorded_density_in, recorded_display_in, recorded_monitors_in, recorded_refresh_in,
    write_density_record_in, write_record_in, write_refresh_record_in,
};
use dsa_host_windows::paths::{UserRoot, WindowsHostPaths};
use dsa_host_windows::portable::{
    check_ntfs, init_portable_dir, rewrite_desktop_shortcuts_for_moved_apps,
    rewrite_shortcuts_for_moved_apps, service_command_line,
};
use dsa_host_windows::render_gpu::previous_render_gpu_in;
use dsa_host_windows::start_menu::{Shortcut, Shortcuts};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "dsa-win-portable-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct MemoryShortcuts {
    entries: Mutex<BTreeMap<PathBuf, Shortcut>>,
    writes: Mutex<Vec<PathBuf>>,
}

impl MemoryShortcuts {
    fn insert(&self, path: PathBuf, shortcut: Shortcut) {
        self.entries.lock().unwrap().insert(path, shortcut);
    }

    fn get(&self, path: &Path) -> Option<Shortcut> {
        self.entries.lock().unwrap().get(path).cloned()
    }

    fn write_count(&self) -> usize {
        self.writes.lock().unwrap().len()
    }
}

impl Shortcuts for MemoryShortcuts {
    fn write(&self, path: &Path, shortcut: &Shortcut) -> Result<(), String> {
        self.entries
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), shortcut.clone());
        self.writes.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }

    fn read(&self, path: &Path) -> Result<Shortcut, String> {
        self.entries
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| format!("missing shortcut {}", path.display()))
    }
}

#[test]
fn portable_host_paths_stay_inside_portable_root() {
    let tmp = TempDir::new("paths");
    let layout = PortableLayout::new(tmp.path(), PortableConfig::default()).unwrap();
    let paths = WindowsHostPaths::portable(&layout);

    assert_eq!(paths.machine_data(), tmp.path().join("system"));
    assert_eq!(paths.images(), tmp.path().join("system").join("images"));
    assert_eq!(paths.updates(), tmp.path().join("system").join("updates"));
    assert_eq!(paths.settings(), tmp.path().join("system").join("settings"));
    assert_eq!(paths.machine_logs(), tmp.path().join("system").join("logs"));
    assert_eq!(paths.machine_tmp(), tmp.path().join("system").join("tmp"));

    for sid in ["S-1-5-21-1-2-3-1001", "S-1-5-21-1-2-3-1002"] {
        assert_eq!(paths.user_data(sid).unwrap(), tmp.path().join("user"));
        assert_eq!(paths.apps(sid).unwrap(), tmp.path().join("user").join("apps"));
        assert_eq!(
            paths.user_logs(sid).unwrap(),
            tmp.path().join("user").join("logs")
        );
        assert_eq!(
            paths.user_tmp(sid).unwrap(),
            tmp.path().join("user").join("tmp")
        );
    }
}

#[test]
fn host_config_routes_vm_and_user_root_to_portable_folder() {
    let tmp = TempDir::new("config");
    let user_root = tmp.path().join("user");
    let json = format!(
        r#"{{
            "kernel": "{}\\vm\\bzImage",
            "system_image": "{}\\vm\\system.vhdx"
        }}"#,
        tmp.path().display().to_string().replace('\\', "\\\\"),
        tmp.path().display().to_string().replace('\\', "\\\\")
    );
    let mut config = HostConfig::parse(&json).unwrap();
    config.portable_user_root = Some(user_root.clone());

    let sid = "S-1-5-21-1-2-3-1001";
    let unexpected_local_app_data =
        |_: &str| -> Result<PathBuf, String> { panic!("must not look up LocalAppData") };

    let resolved_user = config
        .user_root_for_with(sid, &unexpected_local_app_data)
        .unwrap();
    assert_eq!(resolved_user.dir(), user_root.as_path());

    let vm = config
        .vm_config_with(Some(sid), &unexpected_local_app_data)
        .unwrap();
    assert_eq!(vm.data_disk, user_root.join("android.vhdx"));

    let user_vm = config
        .user_vm_with(sid, &unexpected_local_app_data)
        .unwrap();
    assert_eq!(user_vm.config.data_disk, user_root.join("android.vhdx"));
    assert!(user_vm.disk_in_profile);
}

#[test]
fn monitors_and_render_gpu_round_trip_directly_in_portable_user_root() {
    let tmp = TempDir::new("user-records");
    let user_dir = tmp.path().join("user");
    std::fs::create_dir_all(&user_dir).unwrap();
    let root = UserRoot::from_dir(&user_dir);

    let monitors = vec![
        Monitor::at_dpi(2880, 1800, 192).as_main(),
        Monitor::at_dpi(2560, 1440, 120),
    ];
    write_record_in(&root, &monitors).unwrap();
    assert_eq!(recorded_monitors_in(&root), Some(monitors));
    assert_eq!(recorded_display_in(&root), Some((4096, 4096)));

    write_refresh_record_in(&root, 120).unwrap();
    assert_eq!(recorded_refresh_in(&root), Some(120));

    write_density_record_in(&root, 144).unwrap();
    assert_eq!(recorded_density_in(&root), 196);

    std::fs::write(root.compositor_settings(), r#"{"render_gpu":"discrete"}"#).unwrap();
    assert_eq!(previous_render_gpu_in(&root).as_deref(), Some("discrete"));
}

#[test]
fn check_ntfs_accepts_ntfs_volume() {
    let tmp = TempDir::new("ntfs");
    let fs = check_ntfs(&tmp.path().join("not-yet-created")).unwrap();
    assert!(fs.eq_ignore_ascii_case("NTFS"), "got {fs}");
}

#[test]
fn init_portable_dir_creates_layout_normalizes_dot_and_keeps_existing_host_config() {
    let tmp = TempDir::new("init");
    let config = PortableConfig {
        key_protection: PortableKeyMode::Passphrase,
        ..PortableConfig::default()
    };

    let layout = init_portable_dir(&tmp.path().join("."), &config).unwrap();
    assert_eq!(layout.root(), tmp.path());
    assert!(layout.root().join(PORTABLE_MARKER).is_file());
    for sub in ["", "images", "settings", "logs", "tmp"] {
        let dir = if sub.is_empty() {
            layout.machine_root()
        } else {
            layout.machine_root().join(sub)
        };
        assert!(dir.is_dir(), "missing {}", dir.display());
    }
    assert!(layout.user_root().is_dir());

    let host_cfg_path = layout.config_file();
    assert!(host_cfg_path.is_file());
    let custom_cfg = "{\n  \"vm_name\": \"custom-portable\"\n}\n";
    std::fs::write(&host_cfg_path, custom_cfg).unwrap();

    // Re-running init must preserve an already-customized dsa-hostd.json.
    init_portable_dir(tmp.path(), &config).unwrap();
    assert_eq!(std::fs::read_to_string(&host_cfg_path).unwrap(), custom_cfg);

    let expected_cmd = format!(
        "\"{}\" service \"{}\"",
        tmp.path().join("dsa-hostd.exe").display(),
        tmp.path()
            .join("system")
            .join("dsa-hostd.json")
            .display()
    );
    assert_eq!(service_command_line(&layout), expected_cmd);
}

#[test]
fn rewrite_shortcuts_for_moved_apps_updates_moved_entries_and_skips_unchanged() {
    let tmp = TempDir::new("shortcuts");
    let programs = tmp.path().join("programs");
    let apps_dir = tmp.path().join("user").join("apps");
    let moved_dir = apps_dir.join("com.example.game");
    let unchanged_dir = apps_dir.join("com.example.same");
    std::fs::create_dir_all(&programs).unwrap();
    std::fs::create_dir_all(&moved_dir).unwrap();
    std::fs::create_dir_all(&unchanged_dir).unwrap();

    let new_game_exe = moved_dir.join("Game.exe");
    let same_exe = unchanged_dir.join("Same.exe");
    std::fs::write(&new_game_exe, b"exe").unwrap();
    std::fs::write(&same_exe, b"exe").unwrap();

    let note = tmp.path().join("start-menu.json");
    std::fs::write(
        &note,
        serde_json::json!({
            "shortcuts": {
                "com.example.game": "Game.lnk",
                "com.example.same": "Same.lnk",
                "com.example.bad": "../escape.lnk",
                "com.example.notlnk": "bad.txt"
            }
        })
        .to_string(),
    )
    .unwrap();

    let shortcuts = MemoryShortcuts::default();
    let old_game_exe = PathBuf::from(r"D:\OldPortable\user\apps\com.example.game\Game.exe");
    shortcuts.insert(
        programs.join("Game.lnk"),
        Shortcut {
            target: old_game_exe.clone(),
            arguments: "--package com.example.game".into(),
            icon: (old_game_exe, 0),
            working_dir: PathBuf::from(r"D:\OldPortable\user\apps\com.example.game"),
            description: "Game (Desktop Subsystem for Android)".into(),
            app_user_model_id: "DSA.com.example.game".into(),
        },
    );
    shortcuts.insert(
        programs.join("Same.lnk"),
        Shortcut {
            target: same_exe.clone(),
            arguments: "--package com.example.same".into(),
            icon: (same_exe.clone(), 0),
            working_dir: unchanged_dir.clone(),
            description: "Same (Desktop Subsystem for Android)".into(),
            app_user_model_id: "DSA.com.example.same".into(),
        },
    );

    let updated = rewrite_shortcuts_for_moved_apps(&note, &programs, &apps_dir, &shortcuts).unwrap();
    assert_eq!(updated, 1);
    assert_eq!(shortcuts.write_count(), 1);

    let rewritten = shortcuts.get(&programs.join("Game.lnk")).unwrap();
    assert_eq!(rewritten.target, new_game_exe);
    assert_eq!(rewritten.icon, (new_game_exe.clone(), 0));
    assert_eq!(rewritten.working_dir, moved_dir);
    assert_eq!(rewritten.arguments, "--package com.example.game");
    assert_eq!(rewritten.description, "Game (Desktop Subsystem for Android)");
    assert_eq!(rewritten.app_user_model_id, "DSA.com.example.game");
}

#[test]
fn rewrite_desktop_shortcuts_for_moved_apps_updates_app_and_action_shortcuts() {
    let tmp = TempDir::new("desktop-shortcuts");
    let desktop = tmp.path().join("Desktop");
    let apps_dir = tmp.path().join("user").join("apps");
    let chat_dir = apps_dir.join("com.example.chat");
    let shortcuts_icons = chat_dir.join("shortcuts");
    std::fs::create_dir_all(&desktop).unwrap();
    std::fs::create_dir_all(&shortcuts_icons).unwrap();

    let new_chat_exe = chat_dir.join("Chat.exe");
    let new_action_ico = shortcuts_icons.join("abc123.ico");
    std::fs::write(&new_chat_exe, b"exe").unwrap();
    std::fs::write(&new_action_ico, b"ico").unwrap();

    let app_lnk = desktop.join("Chat.lnk");
    let action_lnk = desktop.join("Compose.lnk");
    let bad_txt = desktop.join("bad.txt");

    let note = tmp.path().join("desktop-shortcuts.json");
    std::fs::write(
        &note,
        serde_json::json!({
            "apps": {
                "com.example.chat": {
                    "app": app_lnk,
                    "shortcuts": {
                        "compose": action_lnk,
                        "relative": "relative.lnk",
                        "notlnk": bad_txt
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let shortcuts = MemoryShortcuts::default();
    let old_chat_exe = PathBuf::from(r"D:\OldPortable\user\apps\com.example.chat\Chat.exe");
    let old_action_ico =
        PathBuf::from(r"D:\OldPortable\user\apps\com.example.chat\shortcuts\abc123.ico");
    let old_working_dir = PathBuf::from(r"D:\OldPortable\user\apps\com.example.chat");

    shortcuts.insert(
        app_lnk.clone(),
        Shortcut {
            target: old_chat_exe.clone(),
            arguments: "--package com.example.chat".into(),
            icon: (old_chat_exe.clone(), 0),
            working_dir: old_working_dir.clone(),
            description: "Chat (Desktop Subsystem for Android)".into(),
            app_user_model_id: "DSA.com.example.chat".into(),
        },
    );
    shortcuts.insert(
        action_lnk.clone(),
        Shortcut {
            target: old_chat_exe,
            arguments: "--package com.example.chat --shortcut compose".into(),
            icon: (old_action_ico, 0),
            working_dir: old_working_dir,
            description: "Compose (Chat)".into(),
            app_user_model_id: "DSA.com.example.chat".into(),
        },
    );

    let updated =
        rewrite_desktop_shortcuts_for_moved_apps(&note, &apps_dir, &shortcuts).unwrap();
    assert_eq!(updated, 2);
    assert_eq!(shortcuts.write_count(), 2);

    let rewritten_app = shortcuts.get(&app_lnk).unwrap();
    assert_eq!(rewritten_app.target, new_chat_exe);
    assert_eq!(rewritten_app.icon, (new_chat_exe.clone(), 0));
    assert_eq!(rewritten_app.working_dir, chat_dir);
    assert_eq!(rewritten_app.arguments, "--package com.example.chat");
    assert_eq!(
        rewritten_app.description,
        "Chat (Desktop Subsystem for Android)"
    );
    assert_eq!(rewritten_app.app_user_model_id, "DSA.com.example.chat");

    let rewritten_action = shortcuts.get(&action_lnk).unwrap();
    assert_eq!(rewritten_action.target, new_chat_exe);
    assert_eq!(rewritten_action.icon, (new_action_ico, 0));
    assert_eq!(rewritten_action.working_dir, chat_dir);
    assert_eq!(
        rewritten_action.arguments,
        "--package com.example.chat --shortcut compose"
    );
    assert_eq!(rewritten_action.description, "Compose (Chat)");
    assert_eq!(rewritten_action.app_user_model_id, "DSA.com.example.chat");
}
