//! Portable mode filesystem checks, folder initialization, host registration, and shortcut
//! re-pointing on Windows.
//!
//! When a `portable.json` marker sits beside the DSA executables, machine data and user data live
//! inside a single self-contained folder (typically on a secondary NTFS drive). This module keeps
//! that folder compatible with Windows host integration (the `DsaHost` background service,
//! Explorer's `Android` navigation pane, Start Menu shortcuts, and `.exe` app wrappers) when
//! initially set up or after moving to a different path or drive letter.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use dsa_host_core::portable::{
    default_host_config_json, PortableConfig, PortableKeyMode, PortableLayout,
};
use serde::{Deserialize, Serialize};

use crate::start_menu::{Shortcut, Shortcuts};

/// Outcome reported by [`register_portable`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortableRegisterReport {
    pub root: PathBuf,
    pub filesystem: String,
    pub service_registered: bool,
    pub service_started: bool,
    pub explorer_pane_registered: bool,
    pub apps_refreshed: usize,
    pub shortcuts_updated: usize,
    pub warnings: Vec<String>,
}

/// Outcome reported by [`unregister_portable`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortableUnregisterReport {
    pub root: PathBuf,
    pub service_unregistered: bool,
    pub explorer_pane_removed: bool,
    pub start_menu_removed: usize,
    pub desktop_removed: usize,
    pub warnings: Vec<String>,
}

/// Live inspection summary reported by `dsa portable status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortableStatus {
    pub portable: bool,
    pub root: Option<PathBuf>,
    pub machine_root: Option<PathBuf>,
    pub user_root: Option<PathBuf>,
    pub key_protection: Option<PortableKeyMode>,
    pub ntfs: bool,
    pub filesystem: Option<String>,
    pub service_registered: bool,
    pub service_matches_root: bool,
}

/// Verifies that the volume backing `path` (or its nearest existing ancestor) uses NTFS.
///
/// Hyper-V sparse and differencing `.vhdx` virtual disks (`system.vhdx` / `android.vhdx`) require
/// NTFS features and fail on FAT32/exFAT volumes.
#[cfg(windows)]
pub fn check_ntfs(path: &Path) -> Result<String, String> {
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};

    let absolute = resolve_absolute(path)?;
    let existing = absolute
        .ancestors()
        .find(|ancestor| ancestor.exists())
        .ok_or_else(|| format!("no existing ancestor found for {}", path.display()))?;

    let mut target_w: Vec<u16> = existing.as_os_str().to_string_lossy().encode_utf16().collect();
    target_w.push(0);

    let mut volume_buf = vec![0u16; 1024];
    // SAFETY: `target_w` is NUL-terminated and `volume_buf` has capacity `volume_buf.len()`.
    let ok_volume = unsafe {
        GetVolumePathNameW(
            target_w.as_ptr(),
            volume_buf.as_mut_ptr(),
            volume_buf.len() as u32,
        )
    };
    if ok_volume == 0 {
        return Err(format!(
            "determining volume for {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }

    let mut fs_buf = vec![0u16; 64];
    // SAFETY: `volume_buf` holds a NUL-terminated volume root path from `GetVolumePathNameW`,
    // and `fs_buf` receives the NUL-terminated filesystem name.
    let ok_fs = unsafe {
        GetVolumeInformationW(
            volume_buf.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };
    if ok_fs == 0 {
        return Err(format!(
            "reading filesystem of {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }

    let len = fs_buf.iter().position(|&c| c == 0).unwrap_or(fs_buf.len());
    let fs_name = String::from_utf16_lossy(&fs_buf[..len]);
    if !fs_name.eq_ignore_ascii_case("NTFS") {
        return Err(format!(
            "portable folder {} is on a {fs_name} volume; Hyper-V virtual disks (VHDX) require NTFS",
            path.display()
        ));
    }
    Ok(fs_name)
}

#[cfg(not(windows))]
pub fn check_ntfs(_path: &Path) -> Result<String, String> {
    Ok("NTFS".into())
}

fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.components().any(|c| matches!(c, Component::RootDir)) {
                    out.push(component.as_os_str());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn resolve_absolute(path: &Path) -> Result<PathBuf, String> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("reading current directory for {}: {e}", path.display()))?
            .join(path)
    };
    Ok(normalize_lexical(&joined))
}

/// Initializes `root` as a self-contained portable DSA folder using `config`.
///
/// Validates `config`, checks that `root` resides on NTFS, creates the folder tree (`<machine>`,
/// `images`, `settings`, `logs`, `tmp`, and `<user>`), writes `portable.json`, and creates
/// `<machine>/dsa-hostd.json` only if it does not already exist.
pub fn init_portable_dir(root: &Path, config: &PortableConfig) -> Result<PortableLayout, String> {
    let abs_root = resolve_absolute(root)?;
    let layout = PortableLayout::new(&abs_root, config.clone())?;
    let _fs = check_ntfs(layout.root())?;

    std::fs::create_dir_all(layout.root())
        .map_err(|e| format!("creating portable root {}: {e}", layout.root().display()))?;

    let machine = layout.machine_root();
    for subdir in ["", "images", "settings", "logs", "tmp"] {
        let dir = if subdir.is_empty() {
            machine.clone()
        } else {
            machine.join(subdir)
        };
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("creating portable directory {}: {e}", dir.display()))?;
    }

    let user = layout.user_root();
    std::fs::create_dir_all(&user)
        .map_err(|e| format!("creating portable user directory {}: {e}", user.display()))?;

    let marker_json = config.to_json()?;
    std::fs::write(layout.marker_file(), marker_json.as_bytes()).map_err(|e| {
        format!(
            "writing {}: {e}",
            layout.marker_file().display()
        )
    })?;

    let host_config = layout.config_file();
    if !host_config.exists() {
        std::fs::write(&host_config, default_host_config_json().as_bytes())
            .map_err(|e| format!("writing {}: {e}", host_config.display()))?;
    }

    Ok(layout)
}

/// Returns the `ImagePath` command line used to register `DsaHost` for `layout`.
pub fn service_command_line(layout: &PortableLayout) -> String {
    let exe = layout.root().join(crate::host_memory::SERVICE_EXE);
    let config = layout.config_file();
    format!("\"{}\" service \"{}\"", exe.display(), config.display())
}

#[derive(Debug, Default, Deserialize)]
struct StartMenuNote {
    #[serde(default)]
    shortcuts: BTreeMap<String, String>,
}

fn same_windows_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

fn is_plain_lnk_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\', ':'])
        && name != "."
        && name != ".."
        && name.to_ascii_lowercase().ends_with(".lnk")
}

fn find_moved_app_exe(pkg_dir: &Path, old_target: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(pkg_dir).ok()?;
    let mut exes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            exes.push(path);
        }
    }
    if exes.is_empty() {
        return None;
    }
    exes.sort();
    if let Some(old_stem) = old_target.file_stem().and_then(|s| s.to_str()) {
        if let Some(matched) = exes.iter().find(|exe| {
            exe.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(old_stem))
        }) {
            return Some(matched.clone());
        }
    }
    if exes.len() == 1 {
        Some(exes.into_iter().next().unwrap())
    } else {
        None
    }
}

fn is_absolute_lnk_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        && path.file_stem().is_some_and(|s| !s.is_empty())
}

fn rewrite_one_shortcut(
    link_path: &Path,
    pkg_dir: &Path,
    apps_dir: &Path,
    shortcuts: &dyn Shortcuts,
) -> Result<bool, String> {
    let Ok(existing) = shortcuts.read(link_path) else {
        return Ok(false);
    };
    let Some(new_exe) = find_moved_app_exe(pkg_dir, &existing.target) else {
        return Ok(false);
    };
    let new_working_dir = new_exe.parent().unwrap_or(apps_dir).to_path_buf();
    let new_icon_path = if existing.icon.0.as_os_str().is_empty()
        || same_windows_path(&existing.icon.0, &existing.target)
        || existing
            .icon
            .0
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        new_exe.clone()
    } else if existing
        .icon
        .0
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ico"))
    {
        if let Some(file_name) = existing.icon.0.file_name() {
            let in_shortcuts = pkg_dir.join("shortcuts").join(file_name);
            let in_pkg = pkg_dir.join(file_name);
            if in_shortcuts.is_file() {
                in_shortcuts
            } else if in_pkg.is_file() {
                in_pkg
            } else {
                existing.icon.0.clone()
            }
        } else {
            existing.icon.0.clone()
        }
    } else {
        existing.icon.0.clone()
    };

    let needs_update = !same_windows_path(&existing.target, &new_exe)
        || !same_windows_path(&existing.icon.0, &new_icon_path)
        || !same_windows_path(&existing.working_dir, &new_working_dir);
    if !needs_update {
        return Ok(false);
    }

    let rewritten = Shortcut {
        target: new_exe,
        arguments: existing.arguments,
        icon: (new_icon_path, existing.icon.1),
        working_dir: new_working_dir,
        description: existing.description,
        app_user_model_id: existing.app_user_model_id,
    };
    shortcuts.write(link_path, &rewritten)?;
    Ok(true)
}

/// Updates tracked Start Menu shortcuts after a portable folder moves to a new path or drive.
///
/// Reads `note` (`start-menu.json`) mapping Android package names to `.lnk` filenames in `programs`,
/// locates the corresponding `.exe` wrapper under `apps_dir/<package>`, and rewrites each shortcut
/// whose target, icon executable/file, or working directory still points at the previous location.
pub fn rewrite_shortcuts_for_moved_apps(
    note: &Path,
    programs: &Path,
    apps_dir: &Path,
    shortcuts: &dyn Shortcuts,
) -> Result<usize, String> {
    let text = match std::fs::read_to_string(note) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("reading {}: {e}", note.display())),
    };
    let parsed: StartMenuNote = serde_json::from_str(&text)
        .map_err(|e| format!("parsing {}: {e}", note.display()))?;

    let mut updated = 0usize;
    for (package, file_name) in parsed.shortcuts {
        if !is_plain_lnk_filename(&file_name) {
            continue;
        }
        let link_path = programs.join(&file_name);
        if rewrite_one_shortcut(&link_path, &apps_dir.join(&package), apps_dir, shortcuts)? {
            updated += 1;
        }
    }
    Ok(updated)
}

/// Updates tracked Desktop shortcuts after a portable folder moves to a new path or drive.
///
/// Reads `note` (`desktop-shortcuts.json`) tracking per-package app and action `.lnk` paths on the
/// Desktop, and rewrites each moved shortcut's target, `.exe`/`.ico` icon path, and working
/// directory to point inside `apps_dir/<package>`.
pub fn rewrite_desktop_shortcuts_for_moved_apps(
    note: &Path,
    apps_dir: &Path,
    shortcuts: &dyn Shortcuts,
) -> Result<usize, String> {
    let text = match std::fs::read_to_string(note) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("reading {}: {e}", note.display())),
    };
    let parsed: crate::desktop_shortcuts::Note = serde_json::from_str(&text)
        .map_err(|e| format!("parsing {}: {e}", note.display()))?;

    let mut updated = 0usize;
    for (package, made) in parsed.apps {
        let pkg_dir = apps_dir.join(&package);
        for link_path in made.app.iter().chain(made.shortcuts.values()) {
            if !is_absolute_lnk_path(link_path) {
                continue;
            }
            if rewrite_one_shortcut(link_path, &pkg_dir, apps_dir, shortcuts)? {
                updated += 1;
            }
        }
    }
    Ok(updated)
}

/// Registers host integration for `layout` at its current path on Windows.
///
/// Checks NTFS, ensures `dsa-hostd.json` exists, registers/updates and starts the `DsaHost`
/// service (when run with administrator permission), registers Explorer's `Android` navigation
/// pane entry for the current user, refreshes per-app `.exe` wrappers if `dsa-app-window.exe`
/// sits in `layout.root()`, and re-points Start Menu and Desktop shortcuts to the current
/// drive/path.
#[cfg(windows)]
pub fn register_portable(layout: &PortableLayout) -> Result<PortableRegisterReport, String> {
    use std::time::Duration;

    use crate::android_files::register_namespace_for_user;
    use crate::app_exe::{default_template, refresh_all, TEMPLATE_NAME};
    use crate::scm::{register_or_update_service, StartType, WindowsServiceStarter, SERVICE_NAME};
    use crate::start_menu::{default_programs_dir, ComApartment, ShellLinks};

    let filesystem = check_ntfs(layout.root())?;
    let mut warnings = Vec::new();

    let host_config = layout.config_file();
    if let Some(parent) = host_config.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            warnings.push(format!("creating {}: {e}", parent.display()));
        }
    }
    if !host_config.exists() {
        std::fs::write(&host_config, default_host_config_json().as_bytes())
            .map_err(|e| format!("writing {}: {e}", host_config.display()))?;
    }

    let cmd = service_command_line(layout);
    let mut service_registered = false;
    let mut service_started = false;
    match register_or_update_service(
        SERVICE_NAME,
        "Desktop Subsystem for Android Host",
        &cmd,
        StartType::Automatic,
    ) {
        Ok(()) => {
            service_registered = true;
            let starter = WindowsServiceStarter::new(SERVICE_NAME, Duration::from_secs(30));
            match starter.start() {
                Ok(()) => service_started = true,
                Err(e) => warnings.push(format!("starting {SERVICE_NAME} service: {e}")),
            }
        }
        Err(e) => warnings.push(format!("registering {SERVICE_NAME} service (run elevated to enable background service): {e}")),
    }

    let explorer_pane_registered = match register_namespace_for_user() {
        Ok(_) => true,
        Err(e) => {
            warnings.push(format!("registering Explorer navigation pane: {e}"));
            false
        }
    };

    let apps_dir = layout.user_root().join("apps");
    let template_candidate = layout.root().join(TEMPLATE_NAME);
    let template = template_candidate
        .is_file()
        .then_some(template_candidate)
        .or_else(default_template);
    let apps_refreshed = match template {
        Some(template) if apps_dir.is_dir() => match refresh_all(&template, &apps_dir) {
            Ok(report) => {
                for (pkg, why) in report.failed {
                    warnings.push(format!("refreshing app wrapper {pkg}: {why}"));
                }
                report.remade.len()
            }
            Err(e) => {
                warnings.push(format!("refreshing app wrappers: {e}"));
                0
            }
        },
        _ => 0,
    };

    let mut shortcuts_updated = 0;
    let _com = ComApartment::enter();
    if let Some(programs) = default_programs_dir() {
        let note = layout.user_root().join("start-menu.json");
        match rewrite_shortcuts_for_moved_apps(&note, &programs, &apps_dir, &ShellLinks) {
            Ok(count) => shortcuts_updated += count,
            Err(e) => warnings.push(format!("updating Start Menu shortcuts: {e}")),
        }
    }
    let desktop_note = layout.user_root().join("desktop-shortcuts.json");
    match rewrite_desktop_shortcuts_for_moved_apps(&desktop_note, &apps_dir, &ShellLinks) {
        Ok(count) => shortcuts_updated += count,
        Err(e) => warnings.push(format!("updating Desktop shortcuts: {e}")),
    }

    Ok(PortableRegisterReport {
        root: layout.root().to_path_buf(),
        filesystem,
        service_registered,
        service_started,
        explorer_pane_registered,
        apps_refreshed,
        shortcuts_updated,
        warnings,
    })
}

/// Removes Windows OS integrations registered for `layout` without deleting portable data
/// (`android.vhdx`, `keys/`, `images/`, `settings/`, `portable.json`).
#[cfg(windows)]
pub fn unregister_portable(layout: &PortableLayout) -> Result<PortableUnregisterReport, String> {
    use std::time::Duration;

    use crate::android_files::unregister_from_navigation_pane;
    use crate::installed_apps::remove_all_for_current_user;
    use crate::installer_actions::stop_dsa_programs_with_apps;
    use crate::scm::{unregister_service, SERVICE_NAME};
    use crate::start_menu::default_programs_dir;
    use crate::uninstall::{remove_desktop_shortcuts, remove_start_menu_shortcuts};
    use crate::user_registry::remove_current_user_keys;

    let mut warnings = Vec::new();
    let apps_dir = layout.user_root().join("apps");
    let app_folders = if apps_dir.is_dir() {
        vec![apps_dir]
    } else {
        Vec::new()
    };
    warnings.extend(stop_dsa_programs_with_apps(layout.root(), &app_folders));

    let service_unregistered = match unregister_service(SERVICE_NAME, Duration::from_secs(30)) {
        Ok(removed) => removed,
        Err(e) => {
            warnings.push(format!("unregistering {SERVICE_NAME} service: {e}"));
            false
        }
    };

    let explorer_pane_removed = match unregister_from_navigation_pane() {
        Ok(()) => true,
        Err(e) => {
            warnings.push(format!("removing Explorer navigation pane entry: {e}"));
            false
        }
    };

    let start_menu_removed = match default_programs_dir() {
        Some(programs) => {
            match remove_start_menu_shortcuts(&layout.user_root().join("start-menu.json"), &programs)
            {
                Ok(n) => n,
                Err(e) => {
                    warnings.push(format!("removing Start Menu shortcuts: {e}"));
                    0
                }
            }
        }
        None => 0,
    };

    let desktop_removed =
        match remove_desktop_shortcuts(&layout.user_root().join("desktop-shortcuts.json")) {
            Ok(n) => n,
            Err(e) => {
                warnings.push(format!("removing Desktop shortcuts: {e}"));
                0
            }
        };

    warnings.extend(remove_current_user_keys());
    warnings.extend(remove_all_for_current_user());

    Ok(PortableUnregisterReport {
        root: layout.root().to_path_buf(),
        service_unregistered,
        explorer_pane_removed,
        start_menu_removed,
        desktop_removed,
        warnings,
    })
}

fn normalize_cmd_for_compare(cmd: &str) -> String {
    cmd.trim()
        .replace('/', "\\")
        .to_ascii_lowercase()
}

/// Inspects portable mode state and service registration on Windows.
#[cfg(windows)]
pub fn portable_status(layout: Option<&PortableLayout>) -> PortableStatus {
    use crate::scm::{query_binary_path, SERVICE_NAME};

    let service_cmd = query_binary_path(SERVICE_NAME).ok().flatten();
    let service_registered = service_cmd.is_some();

    let Some(layout) = layout else {
        return PortableStatus {
            portable: false,
            root: None,
            machine_root: None,
            user_root: None,
            key_protection: None,
            ntfs: false,
            filesystem: None,
            service_registered,
            service_matches_root: false,
        };
    };

    let (ntfs, filesystem) = match check_ntfs(layout.root()) {
        Ok(fs) => (true, Some(fs)),
        Err(_) => (false, None),
    };
    let expected_cmd = service_command_line(layout);
    let expected_exe = format!("\"{}\"", layout.root().join(crate::host_memory::SERVICE_EXE).display());
    let service_matches_root = service_cmd.as_deref().is_some_and(|actual| {
        let actual_n = normalize_cmd_for_compare(actual);
        let expected_cmd_n = normalize_cmd_for_compare(&expected_cmd);
        let expected_exe_n = normalize_cmd_for_compare(&expected_exe);
        actual_n == expected_cmd_n || actual_n.starts_with(&expected_exe_n)
    });

    PortableStatus {
        portable: true,
        root: Some(layout.root().to_path_buf()),
        machine_root: Some(layout.machine_root()),
        user_root: Some(layout.user_root()),
        key_protection: Some(layout.config().key_protection),
        ntfs,
        filesystem,
        service_registered,
        service_matches_root,
    }
}
