//! Which window each Android task has, and which window each display's frames go to (the
//! shared core's), for Android's apps: the task windows kept for [`AppInfo`], whose
//! [`HostedApp`](crate::compositor::window_hosts::HostedApp) gives them Android's numbers and
//! app lists ([`crate::GUEST_MODEL`]).

use crate::app_windows::AppWindowSettings;
use crate::tasks::{AppInfo, PinShortcutRequest, Task};
use crate::DISPLAY_MODEL;

pub use dsx_window::compositor::task_windows::*;

/// The tasks of Android's apps and their windows.
pub type TaskWindows =
    dsx_window::compositor::task_windows::TaskWindows<AppInfo, PinShortcutRequest>;

/// The density the window manager asks Android to draw one app overlay window at, when the app
/// draws at `drawn_at` and the window is on a monitor of `dpi`, with Android's densities.
pub fn overlay_density_wanted(drawn_at: u32, dpi: u32) -> u32 {
    dsx_window::compositor::task_windows::overlay_density_wanted(&DISPLAY_MODEL, drawn_at, dpi)
}

/// The size, in Android's pixels, that `task` is first given before its window opens, with
/// Android's densities; `None` when the window opens at the task's size.
pub fn start_size(task: &Task, app: Option<&AppWindowSettings>) -> Option<(u32, u32)> {
    dsx_window::compositor::task_windows::start_size(&DISPLAY_MODEL, task, app)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::Instant;

    use crate::app_windows::{
        desktop_caption_packages, DpiScaling, FullScreenDefaults, FullScreenPlace,
    };
    use crate::compositor::caption::{CaptionBand, CaptionTone};
    use crate::compositor::resize_queue::DrawnFrames;
    use crate::compositor::window_mode::WindowMode;
    use crate::compositor::window_monitor::ClosedSize;
    use crate::compositor::window_sizing::{Scale, SETTLE};
    use crate::tasks::{Bounds, DensityCaption, TaskEvent, TaskOrientation, TaskRequest};

    fn task(task_id: i32, label: &str, width: i32, height: i32) -> Task {
        Task {
            task_id,
            bounds: Bounds {
                left: 100,
                top: 50,
                right: 100 + width,
                bottom: 50 + height,
            },
            package_name: format!("com.example.app{task_id}"),
            label: label.into(),
            ..Task::default()
        }
    }

    fn updated(task_id: i32, label: &str) -> TaskEvent {
        TaskEvent::Updated(task(task_id, label, 720, 1280))
    }

    fn frames(task_id: i32, display_id: u32) -> TaskEvent {
        TaskEvent::Frames {
            task_id,
            display_id,
        }
    }

    fn opened(task_id: i32, title: &str) -> WindowChange {
        WindowChange::Open {
            task_id,
            package_name: format!("com.example.app{task_id}"),
            title: title.into(),
            width: 720,
            height: 1280,
            focused: false,
        }
    }

    /// The tone a window opens with for an app that expressed nothing about its status bar:
    /// none, so the window reads it from its pixels.
    fn dark_glyphs(task_id: i32) -> WindowChange {
        WindowChange::CaptionTone {
            task_id,
            tone: None,
        }
    }

    /// Task 144 on build 1.0.1-dev.12: the version easter egg Settings opens
    /// (`android/com.android.internal.app.PlatLogoActivity`), a task of Android's own package.
    fn system_task() -> Task {
        Task {
            package_name: "android".into(),
            label: "Android 시스템".into(),
            ..task(144, "", 675, 1199)
        }
    }

    #[test]
    fn fr3_a_task_of_androids_own_package_opens_a_window_with_its_name() {
        let mut windows = TaskWindows::new();
        let changes = windows.apply(&TaskEvent::Updated(system_task()));
        assert_eq!(
            changes.first(),
            Some(&WindowChange::Open {
                task_id: 144,
                package_name: "android".into(),
                title: "Android 시스템".into(),
                width: 675,
                height: 1199,
                focused: false,
            })
        );
        assert!(windows.has_window(144));
        windows.apply(&frames(144, 4));
        assert_eq!(windows.task_for_display(4), Some(144));
        assert!(windows.take_notes().is_empty());
    }

    #[test]
    fn fr3_a_task_that_gets_no_window_says_why() {
        let mut windows = TaskWindows::new();
        let mut bad = task(7, "Odd", 400, 600);
        bad.package_name = "..\\odd".into();
        windows.apply(&TaskEvent::Updated(bad));
        let notes = windows.take_notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("task 7") && notes[0].contains("gets no window"));
    }

    #[test]
    fn fr3_a_task_whose_root_became_a_permission_dialog_keeps_its_apps_window() {
        // ONE store's task 133: the guest named the permission dialog the app opened as the
        // task's package once the app's own activities finished.
        let mut windows = TaskWindows::new();
        let mut store = task(133, "ONE store", 720, 1280);
        store.package_name = "com.skt.skaf.A000Z00040".into();
        let opened = windows.apply(&TaskEvent::Updated(store.clone()));
        assert!(opened
            .iter()
            .any(|change| matches!(change, WindowChange::Open { task_id: 133, .. })));
        let mut dialog = store.clone();
        dialog.package_name = "com.android.permissioncontroller".into();
        let changes = windows.apply(&TaskEvent::Updated(dialog));
        assert!(
            changes.iter().all(|change| !matches!(
                change,
                WindowChange::Open { .. } | WindowChange::Close { .. }
            )),
            "{changes:?}"
        );
        assert_eq!(windows.package_of(133), Some("com.skt.skaf.A000Z00040"));
        let changes = windows.apply(&TaskEvent::Updated(store));
        assert!(changes
            .iter()
            .all(|change| !matches!(change, WindowChange::Close { .. })));
    }

    #[test]
    fn fr22_a_window_hears_when_its_app_draws_its_own_title_bar_and_when_it_stops() {
        let mut windows = TaskWindows::new();
        let mut drawing = task(1, "Browser", 720, 1280);
        drawing.transparent_caption = true;
        let tabs = Bounds {
            left: 40,
            top: 0,
            right: 400,
            bottom: 31,
        };
        drawing.caption_interactive = vec![tabs];
        let opened_changes = windows.apply(&TaskEvent::Updated(drawing.clone()));
        assert!(opened_changes.contains(&WindowChange::CaptionMode {
            task_id: 1,
            below: false,
            app_drawn: true,
            interactive: vec![tabs],
            forced: false,
        }));
        // The same again changes nothing; new controls are passed on.
        assert!(windows
            .apply(&TaskEvent::Updated(drawing.clone()))
            .iter()
            .all(|change| !matches!(change, WindowChange::CaptionMode { .. })));
        let wider = Bounds { right: 500, ..tabs };
        drawing.caption_interactive = vec![wider];
        assert!(windows
            .apply(&TaskEvent::Updated(drawing.clone()))
            .contains(&WindowChange::CaptionMode {
                task_id: 1,
                below: false,
                app_drawn: true,
                interactive: vec![wider],
                forced: false,
            }));
        // Withdrawn, the window takes its own title bar back, and the controls no longer count.
        drawing.transparent_caption = false;
        assert!(windows
            .apply(&TaskEvent::Updated(drawing))
            .contains(&WindowChange::CaptionMode {
                task_id: 1,
                below: false,
                app_drawn: false,
                interactive: Vec::new(),
                forced: false,
            }));
        // A window of an app that never asked hears nothing about it.
        assert!(windows
            .apply(&updated(2, "Clock"))
            .iter()
            .all(|change| !matches!(change, WindowChange::CaptionMode { .. })));
    }

    #[test]
    fn fr22_a_window_hears_that_its_task_starts_below_the_title_bar() {
        let mut windows = TaskWindows::new();
        let mut below = task(1, "Player", 720, 1280);
        below.below_title_bar = true;
        // The app also asks to draw its own title bar: the user's switch wins, so the window
        // is not app drawn and the app has no controls in the band.
        below.transparent_caption = true;
        below.caption_interactive = vec![Bounds {
            left: 40,
            top: 0,
            right: 400,
            bottom: 31,
        }];
        let opened_changes = windows.apply(&TaskEvent::Updated(below.clone()));
        assert!(opened_changes.contains(&WindowChange::CaptionMode {
            task_id: 1,
            app_drawn: false,
            interactive: Vec::new(),
            below: true,
            forced: false,
        }));
        // Told once.
        assert!(windows
            .apply(&TaskEvent::Updated(below))
            .iter()
            .all(|change| !matches!(change, WindowChange::CaptionMode { .. })));
        // A task under the unified title bar opens with the window's own title bar, unsaid.
        assert!(windows
            .apply(&updated(2, "Notes"))
            .iter()
            .all(|change| !matches!(change, WindowChange::CaptionMode { .. })));
    }

    #[test]
    fn fr22_the_guest_is_told_the_title_bar_band_at_each_monitor_density() {
        let now = Instant::now();
        let band = |height, start_width, end_width| CaptionBand {
            height,
            start_width,
            end_width,
            app_drawn_height: 0,
        };
        let geometry = |bands: &[(u32, u32, u32, u32)]| TaskRequest::CaptionGeometry {
            bands: bands
                .iter()
                .map(
                    |&(density_dpi, height, start_width, end_width)| DensityCaption {
                        density_dpi,
                        height,
                        start_width,
                        end_width,
                        app_drawn_height: 0,
                    },
                )
                .collect(),
        };
        let mut windows = TaskWindows::new();
        // Nothing is said before the platform says what its windows draw.
        assert!(windows.reconfigures(now).is_empty());
        // A 150% monitor and a 100% one, and a second 100% monitor: one band for each density,
        // by density, and none for a monitor that shows no band.
        windows.set_caption_geometry([
            (144, band(48, 72, 207)),
            (96, band(32, 48, 138)),
            (96, band(32, 48, 138)),
            (120, band(0, 0, 0)),
        ]);
        let told = geometry(&[(130, 32, 48, 138), (196, 48, 72, 207)]);
        assert_eq!(windows.reconfigures(now), vec![told.clone()]);
        // Told once, and again only when the monitors change.
        assert!(windows.reconfigures(now).is_empty());
        windows.set_caption_geometry([(96, band(32, 48, 138)), (144, band(48, 72, 207))]);
        assert!(windows.reconfigures(now).is_empty());
        windows.set_caption_geometry([(192, band(64, 96, 276))]);
        assert_eq!(
            windows.reconfigures(now),
            vec![geometry(&[(262, 64, 96, 276)])]
        );
        // A new watch may be of an Android that started again, and a service that came back
        // of a guest that never heard: both are told again.
        windows.sync(&[]);
        assert_eq!(
            windows.reconfigures(now),
            vec![geometry(&[(262, 64, 96, 276)])]
        );
        windows.reset();
        assert_eq!(
            windows.reconfigures(now),
            vec![geometry(&[(262, 64, 96, 276)])]
        );
    }

    #[test]
    fn fr22_the_guest_is_told_the_app_drawn_band_of_each_window_and_each_density() {
        use crate::compositor::caption::window_band;
        let now = Instant::now();
        let mut windows = TaskWindows::new();
        // Each density's band carries the height an app drawing its own title bar gets there
        // (Chrome's tab strip), next to the standard caption's.
        windows.set_caption_geometry([
            (96, window_band(31, 96, false)),
            (144, window_band(45, 144, false)),
            (192, window_band(58, 192, false)),
        ]);
        let heights: Vec<(u32, u32, u32)> = match windows.reconfigures(now).as_slice() {
            [TaskRequest::CaptionGeometry { bands }] => bands
                .iter()
                .map(|band| (band.density_dpi, band.height, band.app_drawn_height))
                .collect(),
            other => panic!("{other:?}"),
        };
        assert_eq!(heights, vec![(130, 31, 35), (196, 45, 51), (262, 58, 69)]);
        // A window says both heights whatever its app does now, and its task is given both:
        // the guest picks the one the task needs, before the window hears of it.
        windows.apply(&updated(1, "Chrome"));
        let band = window_band(58, 192, false);
        assert_eq!(
            windows.window_caption(1, band),
            vec![TaskRequest::SetCaption {
                task_id: 1,
                height: 58,
                start_width: band.start_width,
                end_width: band.end_width,
                app_drawn_height: 69,
            }]
        );
    }

    #[test]
    fn fr22_a_window_hears_that_its_task_has_the_contract_forced() {
        let mut windows = TaskWindows::new();
        let mut firefox = task(1, "Firefox", 1280, 800);
        firefox.transparent_caption = true;
        firefox.title_bar_contract_forced = true;
        let forced = |changes: &[WindowChange]| {
            changes.iter().find_map(|change| match change {
                WindowChange::CaptionMode { forced, .. } => Some(*forced),
                _ => None,
            })
        };
        // A forced task's window hears it with the app-drawn title bar.
        assert_eq!(
            forced(&windows.apply(&TaskEvent::Updated(firefox.clone()))),
            Some(true)
        );
        // An app that asked for the transparent caption itself is not forced.
        let mut chrome = task(2, "Chrome", 1280, 800);
        chrome.transparent_caption = true;
        assert_eq!(
            forced(&windows.apply(&TaskEvent::Updated(chrome))),
            Some(false)
        );
        // The flag alone changing is told, and counts only while the app draws in the band:
        // a task that starts below the title bar is never forced.
        firefox.title_bar_contract_forced = false;
        assert_eq!(
            forced(&windows.apply(&TaskEvent::Updated(firefox.clone()))),
            Some(false)
        );
        let mut below = task(3, "Player", 720, 1280);
        below.transparent_caption = true;
        below.title_bar_contract_forced = true;
        below.below_title_bar = true;
        assert_eq!(
            forced(&windows.apply(&TaskEvent::Updated(below))),
            Some(false)
        );
    }

    #[test]
    fn fr22_the_guest_is_told_which_apps_start_below_the_title_bar() {
        let now = Instant::now();
        let compat = |packages: &[&str]| TaskRequest::CaptionCompat {
            below_title_bar: packages.iter().map(|package| package.to_string()).collect(),
            keep_focus: Vec::new(),
            title_bar_contract: vec!["org.mozilla.firefox".to_string()],
            desktop_caption: desktop_caption_packages(&[]),
        };
        let app = |package: &str, below: bool| AppWindowSettings {
            package_name: package.into(),
            fixed_size: true,
            below_title_bar: below.then_some(true),
            ..AppWindowSettings::default()
        };
        let mut windows = TaskWindows::new();
        // Nothing is said before the user's settings were read.
        assert!(windows.reconfigures(now).is_empty());
        windows.set_app_windows(&[
            app("com.example.player", true),
            app("com.example.notes", false),
        ]);
        assert_eq!(
            windows.reconfigures(now),
            vec![compat(&["com.example.player"])]
        );
        // Told once, and again only when the list changes.
        assert!(windows.reconfigures(now).is_empty());
        windows.set_app_windows(&[
            app("com.example.player", true),
            app("com.example.notes", true),
        ]);
        assert_eq!(
            windows.reconfigures(now),
            vec![compat(&["com.example.notes", "com.example.player"])]
        );
        // An empty list is told too: the guest holds the one before.
        windows.set_app_windows(&[]);
        assert_eq!(windows.reconfigures(now), vec![compat(&[])]);
        assert!(windows.reconfigures(now).is_empty());
        // A new watch may be of an Android that started again, and a service that came back
        // of a guest that never heard: both are told again.
        windows.sync(&[]);
        assert_eq!(windows.reconfigures(now), vec![compat(&[])]);
        windows.reset();
        assert_eq!(windows.reconfigures(now), vec![compat(&[])]);
    }

    #[test]
    fn fr44_the_guest_is_told_which_apps_keep_their_focus() {
        let now = Instant::now();
        let compat = |keep_focus: &[&str]| TaskRequest::CaptionCompat {
            below_title_bar: Vec::new(),
            keep_focus: keep_focus
                .iter()
                .map(|package| package.to_string())
                .collect(),
            title_bar_contract: vec!["org.mozilla.firefox".to_string()],
            desktop_caption: desktop_caption_packages(&[]),
        };
        let app = |package: &str, keep_focus: bool| AppWindowSettings {
            package_name: package.into(),
            fixed_size: true,
            keep_focus,
            ..AppWindowSettings::default()
        };
        let mut windows = TaskWindows::new();
        assert!(windows.reconfigures(now).is_empty());
        // Every app off, the default: the guest hears an empty list, so it holds no older one.
        windows.set_app_windows(&[app("com.ustwo.monumentvalley", false)]);
        assert_eq!(windows.reconfigures(now), vec![compat(&[])]);
        // Switched on: told once.
        windows.set_app_windows(&[
            app("com.ustwo.monumentvalley", true),
            app("com.example.notes", false),
        ]);
        assert_eq!(
            windows.reconfigures(now),
            vec![compat(&["com.ustwo.monumentvalley"])]
        );
        assert!(windows.reconfigures(now).is_empty());
        // Select all, then off again.
        windows.set_app_windows(&[
            app("com.ustwo.monumentvalley", true),
            app("com.example.notes", true),
        ]);
        assert_eq!(
            windows.reconfigures(now),
            vec![compat(&["com.example.notes", "com.ustwo.monumentvalley"])]
        );
        windows.set_app_windows(&[
            app("com.ustwo.monumentvalley", false),
            app("com.example.notes", false),
        ]);
        assert_eq!(windows.reconfigures(now), vec![compat(&[])]);
        // An Android that started again hears it again.
        windows.set_app_windows(&[app("com.ustwo.monumentvalley", true)]);
        windows.reconfigures(now);
        windows.sync(&[]);
        assert_eq!(
            windows.reconfigures(now),
            vec![compat(&["com.ustwo.monumentvalley"])]
        );
    }

    #[test]
    fn fr22_the_guest_is_told_which_apps_have_the_title_bar_contract_forced() {
        let now = Instant::now();
        let compat = |packages: &[&str]| TaskRequest::CaptionCompat {
            below_title_bar: Vec::new(),
            keep_focus: Vec::new(),
            title_bar_contract: packages.iter().map(|package| package.to_string()).collect(),
            desktop_caption: desktop_caption_packages(&[]),
        };
        let app = |package: &str, contract: Option<bool>| AppWindowSettings {
            package_name: package.into(),
            fixed_size: true,
            title_bar_contract: contract,
            ..AppWindowSettings::default()
        };
        let mut windows = TaskWindows::new();
        // Nothing is said before the user's settings were read, not even the built-in list.
        assert!(windows.reconfigures(now).is_empty());
        // With no choice made, the built-in list goes: Firefox draws in the title bar.
        windows.set_app_windows(&[]);
        assert_eq!(
            windows.reconfigures(now),
            vec![compat(&["org.mozilla.firefox"])]
        );
        assert!(windows.reconfigures(now).is_empty());
        // The user's choice wins: on for another browser, off for Firefox.
        windows.set_app_windows(&[
            app("org.example.browser", Some(true)),
            app("org.mozilla.firefox", Some(false)),
        ]);
        assert_eq!(
            windows.reconfigures(now),
            vec![compat(&["org.example.browser"])]
        );
        // An empty list is told too: the guest holds the one before.
        windows.set_app_windows(&[app("org.mozilla.firefox", Some(false))]);
        assert_eq!(windows.reconfigures(now), vec![compat(&[])]);
        assert!(windows.reconfigures(now).is_empty());
        // A new watch and a service that came back are told again.
        windows.sync(&[]);
        assert_eq!(windows.reconfigures(now), vec![compat(&[])]);
        windows.reset();
        assert_eq!(windows.reconfigures(now), vec![compat(&[])]);
    }

    #[test]
    fn fr22_the_guest_is_told_to_give_chrome_the_desktop_caption_insets() {
        let now = Instant::now();
        let compat = |forced: &[&str], desktop: Vec<String>| TaskRequest::CaptionCompat {
            below_title_bar: Vec::new(),
            keep_focus: Vec::new(),
            title_bar_contract: forced.iter().map(|package| package.to_string()).collect(),
            desktop_caption: desktop,
        };
        let without = |gone: &str| -> Vec<String> {
            desktop_caption_packages(&[])
                .into_iter()
                .filter(|package| package != gone)
                .collect()
        };
        let mut windows = TaskWindows::new();
        windows.set_app_windows(&[]);
        // By default Chrome draws in the title bar by its own contract: it is in the desktop
        // caption list, and the contract is forced on Firefox alone.
        let told = windows.reconfigures(now);
        assert_eq!(
            told,
            vec![compat(
                &["org.mozilla.firefox"],
                desktop_caption_packages(&[])
            )]
        );
        let TaskRequest::CaptionCompat {
            desktop_caption, ..
        } = &told[0]
        else {
            unreachable!()
        };
        assert!(desktop_caption.contains(&"com.android.chrome".to_string()));
        // Off for Chrome: it leaves the list, so its window is the unified title bar with its
        // tabs in a row below, as before.
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "com.android.chrome".into(),
            fixed_size: true,
            title_bar_contract: Some(false),
            ..AppWindowSettings::default()
        }]);
        assert_eq!(
            windows.reconfigures(now),
            vec![compat(
                &["org.mozilla.firefox"],
                without("com.android.chrome")
            )]
        );
        // Chrome starting below the title bar is told as such; the guest lets that win.
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "com.android.chrome".into(),
            below_title_bar: Some(true),
            ..AppWindowSettings::default()
        }]);
        assert_eq!(
            windows.reconfigures(now),
            vec![TaskRequest::CaptionCompat {
                below_title_bar: vec!["com.android.chrome".to_string()],
                keep_focus: Vec::new(),
                title_bar_contract: vec!["org.mozilla.firefox".to_string()],
                desktop_caption: desktop_caption_packages(&[]),
            }]
        );
    }

    #[test]
    fn fr22_a_window_of_a_task_with_the_contract_forced_is_app_drawn_with_the_controls_its_windows_found(
    ) {
        // The guest reports a forced task as one whose app asked for the transparent caption,
        // with what its windows found pressable in the band as its controls: the window treats
        // it exactly so, and is told the contract is forced, so it leaves out the icon's cell
        // where the app's first tab starts.
        let mut windows = TaskWindows::new();
        let mut firefox = task(1, "Firefox", 1280, 800);
        firefox.transparent_caption = true;
        firefox.title_bar_contract_forced = true;
        let tab = Bounds {
            left: 0,
            top: 0,
            right: 300,
            bottom: 31,
        };
        let new_tab = Bounds {
            left: 300,
            top: 0,
            right: 340,
            bottom: 31,
        };
        firefox.caption_interactive = vec![tab, new_tab];
        assert!(windows
            .apply(&TaskEvent::Updated(firefox.clone()))
            .contains(&WindowChange::CaptionMode {
                task_id: 1,
                below: false,
                app_drawn: true,
                interactive: vec![tab, new_tab],
                forced: true,
            }));
        // A tab closed: the space it left drags the window.
        firefox.caption_interactive = vec![Bounds {
            left: 48,
            right: 88,
            ..new_tab
        }];
        assert!(windows
            .apply(&TaskEvent::Updated(firefox))
            .iter()
            .any(|change| matches!(
                change,
                WindowChange::CaptionMode { interactive, .. } if interactive.len() == 1
            )));
    }

    #[test]
    fn fr44_the_title_bar_accent_follows_the_apps_own_colour() {
        let mut windows = TaskWindows::new();
        let plain = task(1, "Game", 720, 1280);
        assert!(windows
            .apply(&TaskEvent::Updated(plain.clone()))
            .iter()
            .all(|change| !matches!(change, WindowChange::AppColor { .. })));
        let purple = Task {
            primary_color: 0xFF67_50A4,
            ..plain.clone()
        };
        assert!(windows.apply(&TaskEvent::Updated(purple.clone())).contains(
            &WindowChange::AppColor {
                task_id: 1,
                color: 0xFF67_50A4
            }
        ));
        // Nothing changes, nothing is sent.
        assert!(windows
            .apply(&TaskEvent::Updated(purple.clone()))
            .iter()
            .all(|change| !matches!(change, WindowChange::AppColor { .. })));
        // A window that opens with a colour has it from the start.
        let opened = Task {
            task_id: 2,
            ..purple
        };
        assert!(windows
            .apply(&TaskEvent::Updated(opened))
            .contains(&WindowChange::AppColor {
                task_id: 2,
                color: 0xFF67_50A4
            }));
    }

    #[test]
    fn fr22_the_icon_becomes_a_back_button_when_the_task_can_go_back() {
        let mut windows = TaskWindows::new();
        let first = task(1, "Settings", 720, 1280);
        assert!(windows
            .apply(&TaskEvent::Updated(first.clone()))
            .iter()
            .all(|change| !matches!(change, WindowChange::CaptionBack { .. })));
        let deeper = Task {
            can_go_back: true,
            ..first.clone()
        };
        assert!(windows.apply(&TaskEvent::Updated(deeper.clone())).contains(
            &WindowChange::CaptionBack {
                task_id: 1,
                back: true
            }
        ));
        assert!(windows
            .apply(&TaskEvent::Updated(first))
            .contains(&WindowChange::CaptionBack {
                task_id: 1,
                back: false
            }));
        // A window that opens past its first screen shows the arrow from the start.
        let opened_deep = Task {
            task_id: 2,
            can_go_back: true,
            ..deeper
        };
        assert!(windows.apply(&TaskEvent::Updated(opened_deep)).contains(
            &WindowChange::CaptionBack {
                task_id: 2,
                back: true
            }
        ));
    }

    #[test]
    fn fr22_a_window_follows_its_apps_status_bar_tone() {
        use crate::tasks::StatusBarAppearance;
        let mut windows = TaskWindows::new();
        let mut dark = task(1, "Clock", 720, 1280);
        dark.status_bar = StatusBarAppearance::Dark;
        assert_eq!(
            windows.apply(&TaskEvent::Updated(dark.clone())),
            vec![
                opened(1, "Clock"),
                WindowChange::CaptionTone {
                    task_id: 1,
                    tone: Some(CaptionTone::LightGlyphs)
                }
            ]
        );
        assert!(windows.apply(&TaskEvent::Updated(dark.clone())).is_empty());
        // The app switches to a light theme.
        let mut light = dark.clone();
        light.status_bar = StatusBarAppearance::Light;
        assert_eq!(
            windows.apply(&TaskEvent::Updated(light.clone())),
            vec![WindowChange::CaptionTone {
                task_id: 1,
                tone: Some(CaptionTone::DarkGlyphs)
            }]
        );
        // A new color with the same tone changes nothing.
        light.status_bar_color = 0xFF00_0000;
        assert!(windows.apply(&TaskEvent::Updated(light)).is_empty());
    }

    #[test]
    fn fr22_a_change_of_appearance_alone_retones_the_window() {
        // A tab switch: the guest reports the app's live appearance in a task update that
        // changes nothing else (the task's description, its label and its bounds stay), and
        // the window is told at once. An appearance the app withdraws hands the window back
        // to its pixels.
        use crate::tasks::StatusBarAppearance;
        let mut windows = TaskWindows::new();
        let plain = task(1, "Store", 720, 1280);
        assert_eq!(
            windows.apply(&TaskEvent::Updated(plain.clone())),
            vec![opened(1, "Store"), dark_glyphs(1)]
        );
        for (appearance, tone) in [
            (StatusBarAppearance::Light, Some(CaptionTone::DarkGlyphs)),
            (StatusBarAppearance::Dark, Some(CaptionTone::LightGlyphs)),
            (StatusBarAppearance::Light, Some(CaptionTone::DarkGlyphs)),
            (StatusBarAppearance::Unspecified, None),
        ] {
            let mut now = plain.clone();
            now.status_bar = appearance;
            assert_eq!(
                windows.apply(&TaskEvent::Updated(now)),
                vec![WindowChange::CaptionTone { task_id: 1, tone }],
                "{appearance:?}"
            );
        }
    }

    #[test]
    fn fr22_a_windows_caption_height_becomes_its_tasks_top_inset() {
        let mut windows = TaskWindows::new();
        let band = |height| CaptionBand {
            height,
            start_width: 96,
            end_width: 276,
            app_drawn_height: 0,
        };
        assert!(
            windows.window_caption(1, band(62)).is_empty(),
            "no window yet"
        );
        windows.apply(&updated(1, "Clock"));
        assert_eq!(
            windows.window_caption(1, band(62)),
            vec![TaskRequest::SetCaption {
                task_id: 1,
                height: 62,
                start_width: 96,
                end_width: 276,
                app_drawn_height: 0,
            }]
        );
        windows.user_closed(1);
        assert!(
            windows.window_caption(1, band(31)).is_empty(),
            "the window closed"
        );
    }

    #[test]
    fn fr22_the_status_bar_inset_is_the_title_bar_in_the_tasks_own_pixels() {
        // The title bar is Android's status bar: the task's status bar inset is the title
        // bar's height in the task's pixels. A 200% monitor's title bar is 58 pixels.
        let band = CaptionBand {
            height: 58,
            start_width: 0,
            end_width: 0,
            app_drawn_height: 0,
        };
        let inset = |task_id, height| {
            vec![TaskRequest::SetCaption {
                task_id,
                height,
                start_width: 0,
                end_width: 0,
                app_drawn_height: 0,
            }]
        };
        // An app that takes the monitor's density (262 dpi) draws one pixel per window pixel:
        // 58 pixels, 35.4 dp.
        let mut windows = TaskWindows::new();
        let mut clock = task(1, "Clock", 400, 300);
        clock.density_dpi = 262;
        clock.handles_density_change = true;
        windows.apply(&TaskEvent::Updated(clock));
        windows.window_dpi(1, 192);
        assert_eq!(windows.scale(1), (1, 1));
        assert_eq!(windows.window_caption(1, band), inset(1, 58));
        // An app that keeps its density (130 dpi) is scaled by 262/130: the same band is 29 of
        // its pixels, 35.7 dp, within one of its pixels of the title bar.
        let (mut windows, _) = notes_at_100(false);
        windows.window_dpi(1, 192);
        assert_eq!(windows.scale(1), (131, 65));
        assert_eq!(windows.window_caption(1, band), inset(1, 29));
    }

    #[test]
    fn fr6_the_cursor_of_a_tasks_editor_goes_to_its_window_unchanged() {
        let mut windows = TaskWindows::new();
        let cursor = crate::ime::ImeCursor {
            left: 12,
            top: 30,
            right: 14,
            bottom: 60,
        };
        let moved = |task_id| TaskEvent::ImeCursor { task_id, cursor };
        assert!(windows.apply(&moved(1)).is_empty(), "no window yet");
        windows.apply(&updated(1, "Notes"));
        // The task's pixels are the window's, wherever the task is on the guest's display.
        assert_eq!(
            windows.apply(&moved(1)),
            vec![WindowChange::ImeCursor { task_id: 1, cursor }]
        );
        windows.user_closed(1);
        assert!(windows.apply(&moved(1)).is_empty(), "the window closed");
    }

    #[test]
    fn fr6_a_focused_editor_in_a_freeform_task_reaches_the_host_ime() {
        // The guest may name no task focused while an app's editor has its input method (the
        // window manager of Android 17 with every task freeform did): the editor still goes to
        // the task's window, which composes in it.
        let mut windows = TaskWindows::new();
        let editor = crate::ime::ImeEditor {
            kind: crate::ime::InputKind::Search,
            ..crate::ime::ImeEditor::default()
        };
        let described = TaskEvent::ImeEditor {
            task_id: 1,
            editor: editor.clone(),
        };
        assert!(windows.apply(&described).is_empty(), "no window yet");
        windows.apply(&updated(1, "Spotify"));
        assert_eq!(
            windows.apply(&described),
            vec![WindowChange::ImeEditor { task_id: 1, editor }]
        );
    }

    #[test]
    fn fr44_dsa_keys_reach_an_open_window_of_the_task_only() {
        let mut windows = TaskWindows::new();
        let keys = |down, press_id| {
            TaskEvent::WindowKeys(crate::keys::WindowKeys {
                task_id: 1,
                key_codes: vec![crate::keys::keycode::SPACE],
                down,
                press_id,
            })
        };
        let no_window = |press_id| TaskRequest::AnswerKeys {
            press_id,
            outcome: crate::keys::KeysOutcome::NoWindow,
        };
        // A press with no window to take it is answered so at once.
        assert!(windows.apply(&keys(true, 4)).is_empty(), "no window yet");
        assert_eq!(windows.take_key_answers(), vec![no_window(4)]);
        windows.apply(&updated(1, "Game"));
        assert_eq!(
            windows.apply(&keys(true, 5)),
            vec![WindowChange::Keys {
                task_id: 1,
                key_codes: vec![crate::keys::keycode::SPACE],
                down: true,
                press_id: 5,
            }]
        );
        assert!(windows.take_key_answers().is_empty(), "the window answers");
        windows.user_closed(1);
        assert!(
            windows.apply(&keys(true, 6)).is_empty(),
            "the window closed"
        );
        assert_eq!(windows.take_key_answers(), vec![no_window(6)]);
        // A release needs no answer.
        windows.apply(&keys(false, 6));
        assert!(windows.take_key_answers().is_empty());
    }

    #[test]
    fn fr3_two_apps_get_two_windows() {
        let mut windows = TaskWindows::new();
        assert_eq!(
            windows.apply(&updated(1, "Clock")),
            vec![opened(1, "Clock"), dark_glyphs(1)]
        );
        assert_eq!(
            windows.apply(&updated(2, "Maps")),
            vec![opened(2, "Maps"), dark_glyphs(2)]
        );
        assert_eq!(windows.windows(), vec![1, 2]);
    }

    #[test]
    fn fr3_each_window_shows_only_the_frames_of_its_own_task() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&updated(2, "Maps"));
        windows.apply(&frames(1, 3));
        windows.apply(&frames(2, 4));
        assert_eq!(windows.task_for_display(3), Some(1));
        assert_eq!(windows.task_for_display(4), Some(2));
        assert_eq!(windows.routes(), vec![(3, 1), (4, 2)]);
    }

    #[test]
    fn fr3_frames_on_a_display_no_task_owns_are_never_shown() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&frames(1, 3));
        assert_eq!(windows.task_for_display(5), None);
        // A display paired with a task that has no window yet shows nothing either.
        windows.apply(&frames(9, 6));
        assert_eq!(windows.task_for_display(6), None);
        assert_eq!(windows.routes(), vec![(3, 1)]);
    }

    #[test]
    fn fr3_the_guests_whole_screen_is_never_shown_in_a_window() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&frames(1, WHOLE_SCREEN_DISPLAY));
        assert_eq!(windows.task_for_display(WHOLE_SCREEN_DISPLAY), None);
        assert!(windows.routes().is_empty());
    }

    #[test]
    fn fr3_frames_that_arrive_before_their_task_reach_its_window_once_it_opens() {
        let mut windows = TaskWindows::new();
        windows.apply(&frames(1, 3));
        assert_eq!(windows.task_for_display(3), None);
        windows.apply(&updated(1, "Clock"));
        assert_eq!(windows.task_for_display(3), Some(1));
    }

    #[test]
    fn fr3_a_display_belongs_to_the_task_that_claimed_it_last() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&updated(2, "Maps"));
        windows.apply(&frames(1, 3));
        windows.apply(&frames(2, 3));
        assert_eq!(windows.task_for_display(3), Some(2));
        assert_eq!(windows.routes(), vec![(3, 2)]);
        // A task that moves to another display leaves the old one.
        windows.apply(&frames(2, 4));
        assert_eq!(windows.task_for_display(3), None);
        assert_eq!(windows.task_for_display(4), Some(2));
    }

    #[test]
    fn fr3_a_task_that_ends_in_the_guest_closes_its_window() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&frames(1, 3));
        assert_eq!(
            windows.apply(&TaskEvent::Removed { task_id: 1 }),
            vec![WindowChange::Close { task_id: 1 }]
        );
        assert_eq!(windows.task_for_display(3), None);
        assert!(windows.windows().is_empty());
        assert!(windows.apply(&TaskEvent::Removed { task_id: 1 }).is_empty());
    }

    #[test]
    fn fr3_closing_a_window_asks_the_guest_to_end_its_task() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&frames(1, 3));
        assert_eq!(
            windows.user_closed(1),
            Some(TaskRequest::Close { task_id: 1 })
        );
        assert!(!windows.has_window(1));
        assert_eq!(windows.task_for_display(3), None);
        // Asked once; the task describing itself again before it ends opens nothing.
        assert_eq!(windows.user_closed(1), None);
        assert!(windows.apply(&updated(1, "Clock (closing)")).is_empty());
        // Its end closes no other window.
        assert!(windows.apply(&TaskEvent::Removed { task_id: 1 }).is_empty());
        assert!(
            windows.apply(&updated(1, "Clock")).len() == 2,
            "a new task 1 opens"
        );
    }

    #[test]
    fn fr3_a_close_that_did_not_reach_the_guest_opens_the_window_again() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.user_closed(1);
        assert_eq!(
            windows.close_failed(1),
            vec![opened(1, "Clock"), dark_glyphs(1)]
        );
        assert!(windows.has_window(1));
        assert!(windows.close_failed(1).is_empty());
    }

    #[test]
    fn nfr5_a_window_whose_program_crashed_opens_again_for_the_same_task() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&frames(1, 3));
        // The new window program is told everything the first one was, and the task, its
        // display and its frames stay.
        assert_eq!(windows.reopen(1), vec![opened(1, "Clock"), dark_glyphs(1)]);
        assert!(windows.has_window(1));
        assert_eq!(windows.task_for_display(3), Some(1));
        // A task without a window, or one the user is closing, opens nothing.
        assert!(windows.reopen(2).is_empty());
        windows.user_closed(1);
        assert!(windows.reopen(1).is_empty());
    }

    #[test]
    fn fr3_a_window_follows_its_tasks_label_and_size() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        assert!(windows.apply(&updated(1, "Clock")).is_empty());
        assert_eq!(
            windows.apply(&updated(1, "Alarm")),
            vec![WindowChange::Retitle {
                task_id: 1,
                title: "Alarm".into()
            }]
        );
        assert_eq!(
            windows.apply(&TaskEvent::Updated(task(1, "Alarm", 800, 600))),
            vec![WindowChange::Resize {
                task_id: 1,
                width: 800,
                height: 600
            }]
        );
        // Moving the task on the guest's display does not move or resize the window.
        let mut moved = task(1, "Alarm", 800, 600);
        moved.bounds.left += 30;
        moved.bounds.right += 30;
        assert!(windows.apply(&TaskEvent::Updated(moved)).is_empty());
    }

    #[test]
    fn fr4_a_resized_window_asks_its_task_for_the_size_and_does_not_jump_back() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        let now = Instant::now();
        assert_eq!(windows.window_dragging(1, true, now), vec![]);
        assert_eq!(
            windows.window_resized(1, (800, 1000), now),
            vec![TaskRequest::Resize {
                task_id: 1,
                width: 800,
                height: 1000,
                live: true
            }]
        );
        assert_eq!(windows.window_resized(1, (800, 1000), now), vec![]);
        // The guest catching up with an older size moves nothing.
        assert!(windows
            .apply(&TaskEvent::Updated(task(1, "Clock", 760, 1100)))
            .is_empty());
        assert!(windows
            .apply(&TaskEvent::Updated(task(1, "Clock", 800, 1000)))
            .is_empty());
        // The end of the drag reconfigures the task for the size it took live.
        assert_eq!(
            windows.window_dragging(1, false, now),
            vec![TaskRequest::Resize {
                task_id: 1,
                width: 800,
                height: 1000,
                live: false
            }]
        );
        assert!(windows
            .tick(now + super::super::window_sizing::SETTLE)
            .is_empty());
        // Nothing is asked for a window the user closed.
        windows.window_dragging(1, true, now);
        windows.window_resized(1, (900, 1000), now);
        windows.user_closed(1);
        assert_eq!(windows.window_dragging(1, false, now), vec![]);
    }

    #[test]
    fn fr4_a_window_whose_task_cannot_take_its_size_takes_the_tasks() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        let now = Instant::now();
        windows.window_resized(1, (900, 1000), now);
        windows.apply(&TaskEvent::Updated(task(1, "Clock", 850, 1000)));
        assert_eq!(
            windows.tick(now + super::super::window_sizing::SETTLE),
            vec![WindowChange::Resize {
                task_id: 1,
                width: 850,
                height: 1000
            }]
        );
    }

    #[test]
    fn nfr3_a_window_whose_task_has_not_taken_its_size_is_due_once_when_its_time_is_up() {
        use super::super::window_sizing::SETTLE;
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        assert_eq!(windows.next_due(), None, "nothing waits");
        let now = Instant::now();
        windows.window_resized(1, (900, 1000), now);
        windows.apply(&TaskEvent::Updated(task(1, "Clock", 850, 1000)));
        assert_eq!(windows.next_due(), Some(now + SETTLE));
        // A look before then changes nothing, and the time stays.
        assert!(windows.tick(now + SETTLE / 2).is_empty());
        assert_eq!(windows.next_due(), Some(now + SETTLE));
        assert!(!windows.tick(now + SETTLE).is_empty());
        assert_eq!(windows.next_due(), None, "done, nothing waits");
    }

    #[test]
    fn fr4_a_maximised_window_reconfigures_its_task_once_the_task_has_its_size() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        let now = Instant::now();
        let resize = |live| TaskRequest::Resize {
            task_id: 1,
            width: 900,
            height: 1000,
            live,
        };
        assert_eq!(
            windows.window_resized(1, (900, 1000), now),
            vec![resize(true)]
        );
        // The window does not hold its size here, so its task also hears the size it turns to
        // for an activity of the other orientation, which this test does not look at.
        assert_eq!(but_turn_sizes(windows.reconfigures(now)), vec![]);
        windows.apply(&TaskEvent::Updated(task(1, "Clock", 900, 1000)));
        assert_eq!(
            but_turn_sizes(windows.reconfigures(now)),
            vec![resize(false)]
        );
        assert_eq!(but_turn_sizes(windows.reconfigures(now)), vec![]);
        // Nothing is asked for a window the user closed.
        windows.window_resized(1, (700, 1000), now);
        windows.apply(&TaskEvent::Updated(task(1, "Clock", 700, 1000)));
        windows.user_closed(1);
        assert_eq!(but_turn_sizes(windows.reconfigures(now)), vec![]);
    }

    #[test]
    fn fr4_a_maximised_window_whose_task_did_not_take_its_size_asks_for_it_once_more() {
        let resize = |(width, height), live| TaskRequest::Resize {
            task_id: 1,
            width,
            height,
            live,
        };
        // A task window of 1270x1009 that the user maximises to 2880x1704, whose task Android
        // does not give that size within SETTLE.
        let maximised = |now| {
            let mut windows = TaskWindows::new();
            windows.apply(&TaskEvent::Updated(task(1, "Clock", 1270, 1009)));
            windows.window_held(1, true);
            assert_eq!(
                windows.window_resized(1, (2880, 1704), now),
                vec![resize((2880, 1704), true)]
            );
            assert_eq!(windows.reconfigures(now), vec![]);
            windows
        };
        let now = Instant::now();
        let again = now + SETTLE;

        // The window keeps its size, and Android is asked for it once more.
        let mut windows = maximised(now);
        assert_eq!(windows.tick(again), vec![]);
        assert_eq!(
            windows.reconfigures(again),
            vec![resize((2880, 1704), true)]
        );
        assert_eq!(windows.reconfigures(again), vec![]);
        // Android takes it this time: the task is reconfigured at the window's size.
        windows.apply(&TaskEvent::Updated(task(1, "Clock", 2880, 1704)));
        assert_eq!(
            windows.reconfigures(again),
            vec![resize((2880, 1704), false)]
        );
        assert_eq!(windows.reconfigures(again + SETTLE), vec![]);

        // Unanswered a second time, it ends as it did before: the window is given the task's
        // size and the task is reconfigured at it, and nothing more is asked.
        let mut windows = maximised(now);
        windows.tick(again);
        assert_eq!(
            windows.reconfigures(again),
            vec![resize((2880, 1704), true)]
        );
        assert!(windows
            .tick(again + SETTLE)
            .contains(&WindowChange::Resize {
                task_id: 1,
                width: 1270,
                height: 1009
            }));
        assert_eq!(
            windows.reconfigures(again + SETTLE),
            vec![resize((1270, 1009), false)]
        );
        assert_eq!(windows.tick(again + SETTLE * 2), vec![]);
        assert_eq!(windows.reconfigures(again + SETTLE * 2), vec![]);

        // A window that does not keep its size takes its task's at once, as before. Such a
        // window may turn, so its task also hears the size it turns to, which a held one above
        // never does; that size is not what this test looks at.
        let mut windows = TaskWindows::new();
        windows.apply(&TaskEvent::Updated(task(1, "Clock", 1270, 1009)));
        windows.window_held(1, true);
        windows.window_held(1, false);
        windows.window_resized(1, (2880, 1704), now);
        assert!(windows.tick(again).contains(&WindowChange::Resize {
            task_id: 1,
            width: 1270,
            height: 1009
        }));
        assert_eq!(
            but_turn_sizes(windows.reconfigures(again)),
            vec![resize((1270, 1009), false)]
        );
    }

    #[test]
    fn fr4_a_window_on_another_scale_asks_for_its_monitors_density() {
        let mut windows = TaskWindows::new();
        let mut clock = task(1, "Clock", 400, 300);
        clock.density_dpi = 130;
        clock.handles_density_change = true;
        windows.apply(&TaskEvent::Updated(clock));
        assert_eq!(
            windows.window_opened(1, 192),
            Some((
                (806, 605),
                vec![TaskRequest::SetDensity {
                    task_id: 1,
                    density_dpi: 262,
                    forced: false,
                }],
                vec![]
            ))
        );
        // A move asks for nothing at once; the density follows when the move has ended.
        let (_, requests) = windows.window_dpi_changed(1, 96);
        assert!(!asks_for_density(&requests));
        assert!(windows
            .reconfigures(Instant::now())
            .contains(&TaskRequest::SetDensity {
                task_id: 1,
                density_dpi: 130,
                forced: false,
            }));
        // Nothing is asked for a window the user closed.
        windows.user_closed(1);
        assert_eq!(windows.window_dpi_changed(1, 192), (vec![], vec![]));
        assert_eq!(windows.window_resized(1, (10, 10), Instant::now()), vec![]);
        assert_eq!(windows.window_opened(1, 192), None);
    }

    #[test]
    fn fr4_a_window_hears_its_tasks_size_whenever_the_guest_changes_it() {
        let mut windows = TaskWindows::new();
        let mut clock = task(1, "Clock", 400, 300);
        // Shown at the task's size, with no limit known: nothing more to say than its tone.
        assert_eq!(windows.apply(&TaskEvent::Updated(clock.clone())).len(), 2);
        clock.max_width = 1920;
        clock.max_height = 1080;
        let size = |width, height| WindowChange::TaskSize {
            task_id: 1,
            width,
            height,
            max: Some((1920, 1080)),
            min: None,
            scale: (1, 1),
        };
        assert_eq!(
            windows.apply(&TaskEvent::Updated(clock.clone())),
            vec![size(400, 300)]
        );
        // A size the window asked for changes the task, not the window.
        windows.window_resized(1, (500, 300), Instant::now());
        clock.bounds.right += 100;
        assert_eq!(
            windows.apply(&TaskEvent::Updated(clock.clone())),
            vec![size(500, 300)]
        );
        assert!(windows.apply(&TaskEvent::Updated(clock)).is_empty());
    }

    #[test]
    fn fr4_a_window_hears_the_minimum_its_app_declares() {
        let mut windows = TaskWindows::new();
        let mut clock = task(1, "Clock", 800, 600);
        windows.apply(&TaskEvent::Updated(clock.clone()));
        clock.min_width = 700;
        clock.min_height = 500;
        assert_eq!(
            windows.apply(&TaskEvent::Updated(clock)),
            vec![WindowChange::TaskSize {
                task_id: 1,
                width: 800,
                height: 600,
                max: None,
                min: Some((700, 500)),
                scale: (1, 1),
            }]
        );
    }

    #[test]
    fn fr4_a_size_the_guest_keeps_within_the_tasks_minimum_answers_the_window_and_is_logged() {
        let mut windows = TaskWindows::new();
        let mut clock = task(1, "Clock", 800, 600);
        clock.min_width = 700;
        clock.min_height = 500;
        windows.apply(&TaskEvent::Updated(clock.clone()));
        assert_eq!(
            windows.window_resized(1, (690, 600), Instant::now()),
            vec![TaskRequest::Resize {
                task_id: 1,
                width: 690,
                height: 600,
                live: true,
            }]
        );
        assert!(windows.take_notes().is_empty());
        // The guest gives the task its smallest width: the window takes it at once.
        clock.bounds.right = clock.bounds.left + 700;
        let changes = windows.apply(&TaskEvent::Updated(clock));
        assert!(
            changes.contains(&WindowChange::Resize {
                task_id: 1,
                width: 700,
                height: 600,
            }),
            "{changes:?}"
        );
        let notes = windows.take_notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("task 1 took 700x600, not the 690x600"),
            "{notes:?}"
        );
        assert!(windows.take_notes().is_empty());
    }

    #[test]
    fn fr4_the_first_scale_a_window_reports_sizes_it_for_its_monitor() {
        let mut windows = TaskWindows::new();
        let mut clock = task(1, "Clock", 400, 300);
        clock.density_dpi = 130;
        clock.handles_density_change = true;
        windows.apply(&TaskEvent::Updated(clock));
        assert_eq!(
            windows.window_dpi(1, 144),
            (
                vec![WindowChange::Resize {
                    task_id: 1,
                    width: 603,
                    height: 452
                }],
                vec![TaskRequest::SetDensity {
                    task_id: 1,
                    density_dpi: 196,
                    forced: false,
                }]
            )
        );
        // A later report is a move: nothing is asked while it lasts, and once it has ended the
        // task is asked for the density of the monitor it is on.
        assert_eq!(windows.window_dpi(1, 96), (vec![], vec![]));
        assert!(windows
            .reconfigures(Instant::now())
            .contains(&TaskRequest::SetDensity {
                task_id: 1,
                density_dpi: 130,
                forced: false,
            }));
    }

    /// A task window on a 100% monitor whose task draws at 130 dpi, as Android starts on a
    /// 100% main monitor; its app says it handles a change of density (`app`) or not.
    fn notes_at_100(handles_density_change: bool) -> (TaskWindows, Task) {
        let mut windows = TaskWindows::new();
        let mut notes = task(1, "Notes", 400, 300);
        notes.density_dpi = 130;
        notes.max_width = 1920;
        notes.max_height = 1920;
        notes.handles_density_change = handles_density_change;
        windows.apply(&TaskEvent::Updated(notes.clone()));
        let (changes, requests) = windows.window_dpi(1, 96);
        assert!(requests.is_empty(), "it starts at its monitor's density");
        assert!(changes.is_empty());
        (windows, notes)
    }

    fn asks_for_density(requests: &[TaskRequest]) -> bool {
        requests
            .iter()
            .any(|request| matches!(request, TaskRequest::SetDensity { .. }))
    }

    #[test]
    fn fr4_moving_to_another_scale_never_relaunches_the_app() {
        // An app that does not say it handles a change of density (scaling auto, the default):
        // a new density would relaunch it, so it keeps its density and its window is scaled.
        let (mut windows, notes) = notes_at_100(false);
        let now = Instant::now();
        let (changes, requests) = windows.window_dpi(1, 192);
        assert!(!asks_for_density(&requests), "no density for a move");
        // 262 dpi there over the task's 130.
        assert_eq!(windows.scale(1), (131, 65));
        assert_eq!(
            changes,
            vec![WindowChange::TaskSize {
                task_id: 1,
                width: 400,
                height: 300,
                max: Some((3870, 3870)),
                min: None,
                scale: (131, 65),
            }]
        );
        // The desktop doubles the window to keep its size to the eye: the same physical size
        // as a task drawn at the monitor's density, and the task keeps its own size, so nothing
        // is asked of the guest at all.
        assert_eq!(windows.window_resized(1, (806, 605), now), vec![]);
        // A resize there asks for the task's pixels, not the window's.
        assert_eq!(
            windows.window_resized(1, (1008, 605), now),
            vec![TaskRequest::Resize {
                task_id: 1,
                width: 500,
                height: 300,
                live: true,
            }]
        );
        // The title bar's band over the window is the task's inset in its own pixels.
        assert_eq!(
            windows.window_caption(
                1,
                CaptionBand {
                    height: 64,
                    start_width: 96,
                    end_width: 276,
                    app_drawn_height: 70,
                }
            ),
            vec![TaskRequest::SetCaption {
                task_id: 1,
                height: 32,
                start_width: 48,
                end_width: 137,
                app_drawn_height: 35,
            }]
        );
        // The editor's cursor is shown where the scaled window shows it.
        let cursor = crate::ime::ImeCursor {
            left: 10,
            top: 20,
            right: 12,
            bottom: 40,
        };
        assert_eq!(
            windows.apply(&TaskEvent::ImeCursor { task_id: 1, cursor }),
            vec![WindowChange::ImeCursor {
                task_id: 1,
                cursor: crate::ime::ImeCursor {
                    left: 20,
                    top: 40,
                    right: 24,
                    bottom: 80,
                },
            }]
        );
        // The guest's report of the task, at its old density, keeps the scale.
        windows.apply(&TaskEvent::Updated(notes.clone()));
        assert_eq!(windows.scale(1), (131, 65));
        // Back on the 100% monitor, the window shows the task 1:1 again, still with no density.
        let (changes, requests) = windows.window_dpi(1, 96);
        assert!(!asks_for_density(&requests));
        assert_eq!(windows.scale(1), (1, 1));
        assert!(changes
            .iter()
            .any(|change| matches!(change, WindowChange::TaskSize { scale: (1, 1), .. })));

        // System chosen for an app that does handle it: scaled the same way.
        let (mut windows, _) = notes_at_100(true);
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "com.example.app1".into(),
            dpi_scaling: crate::app_windows::DpiScaling::System,
            ..AppWindowSettings::default()
        }]);
        windows.apply(&TaskEvent::Removed { task_id: 1 });
        let mut handles = task(1, "Notes", 400, 300);
        handles.density_dpi = 130;
        handles.handles_density_change = true;
        windows.apply(&TaskEvent::Updated(handles));
        windows.window_dpi(1, 96);
        let (_, requests) = windows.window_dpi(1, 144);
        assert!(!asks_for_density(&requests));
        assert_eq!(windows.scale(1), (98, 65));

        // Forced works as system on an image that cannot give a density without a relaunch.
        let (mut windows, _) = notes_at_100(false);
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "com.example.app1".into(),
            dpi_scaling: crate::app_windows::DpiScaling::SystemForced,
            ..AppWindowSettings::default()
        }]);
        windows.apply(&TaskEvent::Removed { task_id: 1 });
        let mut forced = task(1, "Notes", 400, 300);
        forced.density_dpi = 130;
        windows.apply(&TaskEvent::Updated(forced));
        windows.window_dpi(1, 96);
        let (_, requests) = windows.window_dpi(1, 192);
        assert!(!asks_for_density(&requests));
        assert_eq!(windows.scale(1), (131, 65));
    }

    /// A YouTube window on a 100% monitor whose task draws at 130 dpi, with `settings` as the
    /// user's window settings for every app.
    fn youtube_at_100(settings: &[AppWindowSettings]) -> TaskWindows {
        let mut windows = TaskWindows::new();
        windows.set_app_windows(settings);
        let mut youtube = task(1, "YouTube", 400, 300);
        youtube.package_name = "com.google.android.youtube".into();
        youtube.density_dpi = 130;
        youtube.max_width = 1920;
        youtube.max_height = 1920;
        youtube.handles_density_change = true;
        windows.apply(&TaskEvent::Updated(youtube));
        let (_, requests) = windows.window_dpi(1, 96);
        assert!(requests.is_empty(), "it starts at its monitor's density");
        windows
    }

    #[test]
    fn fr4_an_app_mode_window_dragged_to_another_scale_keeps_its_pixel_size_and_its_task_takes_it_1_to_1(
    ) {
        // An app that handles a change of density, dragged from 100% to 200%.
        let (mut windows, mut notes) = notes_at_100(true);
        let now = Instant::now();
        assert_eq!(windows.window_dragging(1, true, now), vec![]);
        let (changes, requests) = windows.window_dpi(1, 192);
        assert!(!asks_for_density(&requests), "never during the drag");
        assert!(!changes
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
        assert_eq!(windows.scale(1), (131, 65));
        // The desktop gives the window its size on the new monitor; the task keeps its own.
        assert_eq!(windows.window_resized(1, (806, 605), now), vec![]);
        // The drag ends: the density of the monitor and the window's size in pixels, 1:1.
        assert_eq!(
            windows.window_dragging(1, false, now),
            vec![
                TaskRequest::SetDensity {
                    task_id: 1,
                    density_dpi: 262,
                    forced: false,
                },
                TaskRequest::Resize {
                    task_id: 1,
                    width: 806,
                    height: 605,
                    live: true,
                },
            ]
        );
        assert!(!asks_for_density(&windows.reconfigures(now)), "once");
        // The window is never resized on the way: neither by the guest's reports nor by a tick.
        notes.density_dpi = 262;
        notes.bounds.right = notes.bounds.left + 806;
        notes.bounds.bottom = notes.bounds.top + 605;
        let changes = windows.apply(&TaskEvent::Updated(notes));
        assert!(!changes
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
        assert!(!windows
            .tick(now + SETTLE * 2)
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
        assert_eq!(windows.task_size(1), Some((806, 605)));
        assert_eq!(windows.scale(1), (1, 1));
    }

    /// A window of an app set to System (forced) scaling on a 100% monitor, whose task draws
    /// at 130 dpi and whose activity does not say it handles a change of density, on a guest
    /// that can (`available`) or cannot give it one without a relaunch.
    fn forced_at_100(available: bool) -> (TaskWindows, Task) {
        let mut windows = TaskWindows::new();
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "com.example.app1".into(),
            dpi_scaling: DpiScaling::SystemForced,
            ..AppWindowSettings::default()
        }]);
        let mut forced = task(1, "Notes", 400, 300);
        forced.density_dpi = 130;
        forced.max_width = 1920;
        forced.max_height = 1920;
        forced.forced_density_available = available;
        windows.apply(&TaskEvent::Updated(forced.clone()));
        let (changes, requests) = windows.window_dpi(1, 96);
        assert!(requests.is_empty(), "it starts at its monitor's density");
        assert!(changes.is_empty());
        (windows, forced)
    }

    #[test]
    fn fr4_a_forced_window_dragged_to_another_scale_behaves_as_an_app_mode_one_without_a_relaunch()
    {
        // Dragged from 100% to 200%: the window stays where it is dropped and keeps its size,
        // shows the last frame scaled, then the task takes the new density, forced, 1:1.
        let (mut windows, mut forced) = forced_at_100(true);
        let now = Instant::now();
        assert_eq!(windows.window_dragging(1, true, now), vec![]);
        let (changes, requests) = windows.window_dpi(1, 192);
        assert!(!asks_for_density(&requests), "never during the drag");
        assert!(!changes
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
        assert_eq!(windows.scale(1), (131, 65));
        assert_eq!(windows.window_resized(1, (806, 605), now), vec![]);
        assert_eq!(
            windows.window_dragging(1, false, now),
            vec![
                TaskRequest::SetDensity {
                    task_id: 1,
                    density_dpi: 262,
                    forced: true,
                },
                TaskRequest::Resize {
                    task_id: 1,
                    width: 806,
                    height: 605,
                    live: true,
                },
            ]
        );
        assert!(!asks_for_density(&windows.reconfigures(now)), "once");
        forced.density_dpi = 262;
        forced.bounds.right = forced.bounds.left + 806;
        forced.bounds.bottom = forced.bounds.top + 605;
        let changes = windows.apply(&TaskEvent::Updated(forced));
        assert!(!changes
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
        assert!(!windows
            .tick(now + SETTLE * 2)
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
        assert_eq!(windows.task_size(1), Some((806, 605)));
        assert_eq!(windows.scale(1), (1, 1));
    }

    #[test]
    fn fr4_a_forced_window_on_an_image_that_would_relaunch_the_app_is_scaled_as_system() {
        let (mut windows, _) = forced_at_100(false);
        let now = Instant::now();
        windows.window_dragging(1, true, now);
        windows.window_dpi(1, 192);
        assert_eq!(windows.window_resized(1, (806, 605), now), vec![]);
        assert_eq!(windows.window_dragging(1, false, now), vec![]);
        assert!(!asks_for_density(&windows.reconfigures(now)));
        assert_eq!(windows.scale(1), (131, 65));
        assert_eq!(windows.task_size(1), Some((400, 300)));
    }

    #[test]
    fn fr4_a_system_mode_window_is_unchanged_by_the_end_of_a_move() {
        let (mut windows, _) = notes_at_100(false);
        let now = Instant::now();
        windows.window_dragging(1, true, now);
        windows.window_dpi(1, 192);
        assert_eq!(windows.window_resized(1, (806, 605), now), vec![]);
        assert_eq!(windows.window_dragging(1, false, now), vec![]);
        assert!(!asks_for_density(&windows.reconfigures(now)));
        assert_eq!(windows.scale(1), (131, 65));
        assert_eq!(windows.task_size(1), Some((400, 300)));
    }

    #[test]
    fn fr4_youtube_scales_the_system_way_by_default() {
        // With no choice of the user's, or with auto chosen, a move to a monitor of another
        // scale gives YouTube no new density, though it says it handles one: it is scaled.
        let auto = AppWindowSettings {
            package_name: "com.google.android.youtube".into(),
            fixed_size: true,
            dpi_scaling: crate::app_windows::DpiScaling::Auto,
            ..AppWindowSettings::default()
        };
        for settings in [vec![], vec![auto]] {
            let mut windows = youtube_at_100(&settings);
            let now = Instant::now();
            let (_, requests) = windows.window_dpi(1, 192);
            assert!(!asks_for_density(&requests));
            // 262 dpi there over the task's 130.
            assert_eq!(windows.scale(1), (131, 65));
            // A drag that ends there asks for no density either.
            assert!(!asks_for_density(&windows.window_dragging(1, true, now)));
            assert!(!asks_for_density(&windows.window_dragging(1, false, now)));
            let (_, requests) = windows.window_dpi(1, 120);
            assert!(!asks_for_density(&requests));
        }
    }

    #[test]
    fn fr4_the_users_choice_wins_over_the_built_in_list() {
        // The user chose the app way for YouTube: a move gives it the new density at once.
        let mut windows = youtube_at_100(&[AppWindowSettings {
            package_name: "com.google.android.youtube".into(),
            dpi_scaling: crate::app_windows::DpiScaling::App,
            ..AppWindowSettings::default()
        }]);
        let (_, requests) = windows.window_dpi(1, 192);
        assert!(!asks_for_density(&requests), "not before the move ends");
        windows.window_resized(1, (806, 605), Instant::now());
        assert!(windows
            .reconfigures(Instant::now())
            .contains(&TaskRequest::SetDensity {
                task_id: 1,
                density_dpi: 262,
                forced: false,
            }));
        youtube_updated(&mut windows, 806, 605, 262);
        assert_eq!(windows.scale(1), (1, 1));
    }

    /// YouTube's task as the guest reports it at `width` x `height` and `density_dpi`.
    fn youtube_updated(windows: &mut TaskWindows, width: i32, height: i32, density_dpi: u32) {
        let mut youtube = task(1, "YouTube", width, height);
        youtube.package_name = "com.google.android.youtube".into();
        youtube.density_dpi = density_dpi;
        youtube.max_width = 1920;
        youtube.max_height = 1920;
        youtube.handles_density_change = true;
        windows.apply(&TaskEvent::Updated(youtube));
    }

    #[test]
    fn fr6_on_a_monitor_of_another_scale_the_editors_cursor_is_where_the_window_shows_it() {
        // Notes keeps 130 dpi, the density of a monitor at 100%.
        let (mut windows, notes) = notes_at_100(false);
        let cursor = crate::ime::ImeCursor {
            left: 100,
            top: 200,
            right: 102,
            bottom: 240,
        };
        // At 100% the window shows the task 1:1, and the cursor where the task has it.
        assert_eq!(
            windows.apply(&TaskEvent::ImeCursor { task_id: 1, cursor }),
            vec![WindowChange::ImeCursor { task_id: 1, cursor }]
        );
        // The window moves to a monitor at 125% (164 dpi). The guest does not move the cursor,
        // but the window now shows it 164 window pixels per 130: the candidate window must
        // follow without waiting for the next keystroke.
        let (changes, _) = windows.window_dpi(1, 120);
        assert_eq!(windows.scale(1), (82, 65));
        assert!(
            changes.contains(&WindowChange::ImeCursor {
                task_id: 1,
                cursor: crate::ime::ImeCursor {
                    left: 126,
                    top: 252,
                    right: 128,
                    bottom: 302,
                },
            }),
            "{changes:?}"
        );
        // Back at 100%, it is where the task has it again.
        let (changes, _) = windows.window_dpi(1, 96);
        assert!(
            changes.contains(&WindowChange::ImeCursor { task_id: 1, cursor }),
            "{changes:?}"
        );
        // A window that closes forgets it: the task's next window hears of no cursor until the
        // guest reports one.
        windows.apply(&TaskEvent::Removed { task_id: 1 });
        windows.apply(&TaskEvent::Updated(notes));
        windows.window_dpi(1, 96);
        let (changes, _) = windows.window_dpi(1, 120);
        assert!(
            !changes
                .iter()
                .any(|change| matches!(change, WindowChange::ImeCursor { .. })),
            "{changes:?}"
        );
    }

    #[test]
    fn fr22_a_window_at_a_new_scale_gives_its_task_the_caption_inset_in_the_tasks_pixels() {
        let (mut windows, notes) = notes_at_100(false);
        let now = Instant::now();
        // The window reports the title bar of a monitor at 125% before the move itself reaches
        // the window manager: the inset is converted at the old scale, 1:1.
        let band = CaptionBand {
            height: 50,
            start_width: 60,
            end_width: 172,
            app_drawn_height: 0,
        };
        assert_eq!(
            windows.window_caption(1, band),
            vec![TaskRequest::SetCaption {
                task_id: 1,
                height: 50,
                start_width: 60,
                end_width: 172,
                app_drawn_height: 0,
            }]
        );
        // The size the task turns to for an activity of the other orientation goes out with
        // the window's size; this test looks at the inset alone.
        assert_eq!(but_turn_sizes(windows.reconfigures(now)), vec![]);
        // Then the move: the window shows the task at 164 per 130, and the same band is fewer
        // of the task's pixels. The inset is given again without the band changing.
        let (_, requests) = windows.window_dpi(1, 120);
        assert_eq!(windows.scale(1), (82, 65));
        assert_eq!(
            requests,
            vec![TaskRequest::SetCaption {
                task_id: 1,
                height: 40,
                start_width: 48,
                end_width: 136,
                app_drawn_height: 0,
            }]
        );
        // Once.
        assert_eq!(but_turn_sizes(windows.reconfigures(now)), vec![]);
        // A band reported at the new scale is converted at it, and not given again.
        assert_eq!(
            windows.window_caption(1, band),
            vec![TaskRequest::SetCaption {
                task_id: 1,
                height: 40,
                start_width: 48,
                end_width: 136,
                app_drawn_height: 0,
            }]
        );
        assert_eq!(but_turn_sizes(windows.reconfigures(now)), vec![]);
        // A closed window's band is forgotten: the task's next window has its own.
        windows.apply(&TaskEvent::Removed { task_id: 1 });
        windows.apply(&TaskEvent::Updated(notes));
        windows.window_dpi(1, 96);
        let (_, requests) = windows.window_dpi(1, 120);
        assert!(
            !requests
                .iter()
                .any(|request| matches!(request, TaskRequest::SetCaption { .. })),
            "{requests:?}"
        );
        assert_eq!(but_turn_sizes(windows.reconfigures(now)), vec![]);
    }

    #[test]
    fn fr4_an_app_mode_task_gets_the_new_monitors_density() {
        // An app that says it handles a change of density redraws at the new density, which
        // Android does without relaunching it, and its window stays 1:1.
        let (mut windows, mut notes) = notes_at_100(true);
        let now = Instant::now();
        let (_, requests) = windows.window_dpi(1, 192);
        assert!(!asks_for_density(&requests), "not before the move ends");
        // The desktop doubles the window (400x300 at the scale 262 over 130 is 806x605); the task, still at 130 dpi, is shown scaled into it.
        assert_eq!(windows.window_resized(1, (806, 605), now), vec![]);
        // The move has ended: the monitor's density, and the window's size 1:1.
        let requests = windows.reconfigures(now);
        assert!(requests.contains(&TaskRequest::SetDensity {
            task_id: 1,
            density_dpi: 262,
            forced: false,
        }));
        assert!(requests.contains(&TaskRequest::Resize {
            task_id: 1,
            width: 806,
            height: 605,
            live: true,
        }));
        // Another activity on top that does not say so: the task keeps the density it has
        // from now on, and a later move scales the window instead.
        notes.density_dpi = 262;
        notes.bounds.right = notes.bounds.left + 806;
        notes.bounds.bottom = notes.bounds.top + 605;
        notes.handles_density_change = false;
        windows.apply(&TaskEvent::Updated(notes));
        assert_eq!(windows.scale(1), (1, 1));
        let (_, requests) = windows.window_dpi(1, 96);
        assert!(!asks_for_density(&requests));
        assert!(!asks_for_density(&windows.reconfigures(now)));
        assert_eq!(windows.scale(1), (65, 131));
    }

    #[test]
    fn fr4_an_app_mode_task_moved_from_a_200_to_a_125_percent_monitor_is_given_164_dpi() {
        // Chrome, which says it handles a change of density, opened on a 200% monitor at
        // 262 dpi and moved to a 125% one: its task is given 131 x 1.25 = 163.75, rounded to
        // 164 dpi. The guest gives the task's density to everything the app reads (its
        // configuration, its resources, its Display and its window contexts), so web content
        // is drawn at 164 dpi there too.
        let mut windows = TaskWindows::new();
        let mut chrome = task(1, "Chrome", 1600, 1200);
        chrome.density_dpi = 262;
        chrome.max_width = 4096;
        chrome.max_height = 4096;
        chrome.handles_density_change = true;
        windows.apply(&TaskEvent::Updated(chrome));
        let (_, requests) = windows.window_dpi(1, 192);
        assert!(
            !asks_for_density(&requests),
            "it starts at its monitor's density"
        );
        let now = Instant::now();
        let (_, requests) = windows.window_dpi(1, 120);
        assert!(!asks_for_density(&requests), "not before the move ends");
        windows.window_resized(1, (1000, 750), now);
        let requests = windows.reconfigures(now);
        assert!(
            requests.contains(&TaskRequest::SetDensity {
                task_id: 1,
                density_dpi: 164,
                forced: false,
            }),
            "{requests:?}"
        );
    }

    #[test]
    fn fr4_an_explicit_app_choice_gives_the_density_to_an_app_that_does_not_handle_it() {
        // The user chose the app mode for an app that does not say it handles a change of
        // density: it is given the new density anyway, and Android recreates its activity and
        // restores its state, so its text stays sharp. Its window stays 1:1.
        let (mut windows, _) = notes_at_100(false);
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "com.example.app1".into(),
            dpi_scaling: crate::app_windows::DpiScaling::App,
            ..AppWindowSettings::default()
        }]);
        windows.apply(&TaskEvent::Removed { task_id: 1 });
        let mut notes = task(1, "Notes", 400, 300);
        notes.density_dpi = 130;
        notes.max_width = 1920;
        notes.max_height = 1920;
        windows.apply(&TaskEvent::Updated(notes.clone()));
        let (_, requests) = windows.window_dpi(1, 96);
        assert!(
            !asks_for_density(&requests),
            "it starts at its monitor's density"
        );
        let now = Instant::now();
        let (_, requests) = windows.window_dpi(1, 192);
        assert!(!asks_for_density(&requests), "not before the move ends");
        assert!(windows
            .reconfigures(now)
            .contains(&TaskRequest::SetDensity {
                task_id: 1,
                density_dpi: 262,
                forced: false,
            }));
        // Its next activity does not say so either, and the choice still holds.
        notes.density_dpi = 262;
        windows.apply(&TaskEvent::Updated(notes));
        assert_eq!(windows.scale(1), (1, 1));
        let (_, requests) = windows.window_dpi(1, 96);
        assert!(!asks_for_density(&requests));
        assert!(windows
            .reconfigures(now)
            .contains(&TaskRequest::SetDensity {
                task_id: 1,
                density_dpi: 130,
                forced: false,
            }));

        // Auto and system never give such an app another density.
        for scaling in [
            crate::app_windows::DpiScaling::Auto,
            crate::app_windows::DpiScaling::System,
        ] {
            let (mut windows, _) = notes_at_100(false);
            windows.set_app_windows(&[AppWindowSettings {
                package_name: "com.example.app1".into(),
                dpi_scaling: scaling,
                ..AppWindowSettings::default()
            }]);
            for dpi in [192, 144, 96] {
                let (_, requests) = windows.window_dpi(1, dpi);
                assert!(!asks_for_density(&requests), "{scaling:?} at {dpi}");
                let requests = windows.reconfigures(Instant::now());
                assert!(!asks_for_density(&requests), "{scaling:?} at {dpi}");
            }
        }
    }

    #[test]
    fn fr4_a_window_may_not_grow_past_what_the_guest_can_draw() {
        let mut windows = TaskWindows::new();
        let mut clock = task(1, "Clock", 400, 300);
        assert_eq!(windows.max_client_size(1), None);
        windows.apply(&TaskEvent::Updated(clock.clone()));
        assert_eq!(windows.max_client_size(1), None);
        clock.max_width = 1920;
        clock.max_height = 1080;
        windows.apply(&TaskEvent::Updated(clock));
        assert_eq!(windows.max_client_size(1), Some((1920, 1080)));
    }

    #[test]
    fn nfr5_losing_the_service_closes_every_window() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&updated(2, "Maps"));
        windows.apply(&frames(2, 4));
        assert_eq!(
            windows.reset(),
            vec![
                WindowChange::Close { task_id: 1 },
                WindowChange::Close { task_id: 2 }
            ]
        );
        assert_eq!(windows.task_for_display(4), None);
        assert!(windows.windows().is_empty());
    }

    #[test]
    fn fr3_a_new_watch_keeps_the_windows_of_tasks_that_still_exist() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Clock"));
        windows.apply(&updated(2, "Maps"));
        windows.apply(&frames(2, 4));
        let changes = windows.sync(&[updated(2, "Maps 2"), updated(3, "Mail"), frames(3, 5)]);
        assert_eq!(
            changes,
            vec![
                WindowChange::Close { task_id: 1 },
                WindowChange::Retitle {
                    task_id: 2,
                    title: "Maps 2".into()
                },
                opened(3, "Mail"),
                dark_glyphs(3),
            ]
        );
        assert_eq!(windows.routes(), vec![(5, 3)]);
    }

    #[test]
    fn fr3_a_window_is_titled_and_sized_even_when_the_guest_leaves_it_out() {
        let mut nameless = task(4, " ", 0, 0);
        assert_eq!(window_title(&nameless), "com.example.app4");
        nameless.package_name.clear();
        assert_eq!(window_title(&nameless), "Task 4");
        assert_eq!(window_size(&nameless.bounds), DEFAULT_WINDOW_SIZE);
    }

    #[test]
    fn fr3_a_window_taller_than_the_screen_opens_smaller_with_the_same_shape() {
        assert_eq!(fit_within((720, 1280), (1920, 1040)), (585, 1040));
        assert_eq!(fit_within((800, 600), (1920, 1040)), (800, 600));
        assert_eq!(fit_within((4000, 100), (1000, 1000)), (1000, 25));
        assert_eq!(fit_within((10, 10), (0, 0)), (1, 1));
    }

    fn portrait_app(task_id: i32, width: i32, height: i32) -> Task {
        Task {
            orientation: TaskOrientation::Portrait,
            density_dpi: 130,
            max_width: 1920,
            max_height: 1080,
            ..task(task_id, "Reader", width, height)
        }
    }

    #[test]
    fn fr30_a_portrait_locked_task_opens_as_a_window_taller_than_it_is_wide() {
        let mut windows = TaskWindows::new();
        let now = Instant::now();
        // The guest gave the task a landscape size: the window waits while the task is given
        // the portrait one, so it opens with frames of its own size.
        assert!(windows
            .apply(&TaskEvent::Updated(portrait_app(1, 1000, 600)))
            .is_empty());
        assert!(!windows.has_window(1));
        assert_eq!(
            windows.reconfigures(now),
            vec![TaskRequest::Resize {
                task_id: 1,
                width: 600,
                height: 1000,
                live: false,
            }]
        );
        assert!(windows.reconfigures(now).is_empty());
        let changes = windows.apply(&TaskEvent::Updated(portrait_app(1, 600, 1000)));
        let Some(WindowChange::Open { width, height, .. }) = changes.first() else {
            panic!("expected the window to open, got {changes:?}");
        };
        assert!(height > width, "{width} x {height}");
        assert!(windows.has_window(1));
    }

    #[test]
    fn fr30_a_portrait_task_that_is_portrait_already_opens_at_once() {
        let mut windows = TaskWindows::new();
        let changes = windows.apply(&TaskEvent::Updated(portrait_app(1, 600, 1000)));
        assert!(matches!(changes[0], WindowChange::Open { .. }));
        // Nothing but the size it turns to for an activity of the other orientation, which
        // every window that may turn tells its task when it opens.
        assert!(but_turn_sizes(windows.reconfigures(Instant::now())).is_empty());
    }

    #[test]
    fn fr30_a_window_whose_task_does_not_take_its_start_size_opens_anyway() {
        let mut windows = TaskWindows::new();
        let now = Instant::now();
        windows.apply(&TaskEvent::Updated(portrait_app(1, 1000, 600)));
        windows.reconfigures(now);
        assert!(windows.tick(now).is_empty());
        let changes = windows.tick(now + SETTLE);
        assert!(
            matches!(
                changes[0],
                WindowChange::Open {
                    width: 1000,
                    height: 600,
                    ..
                }
            ),
            "{changes:?}"
        );
    }

    #[test]
    fn fr30_an_apps_start_size_and_fixed_size_come_from_the_users_settings() {
        let mut windows = TaskWindows::new();
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "com.example.app1".into(),
            fixed_size: true,
            start_size_dp: Some((400, 300)),
            ..AppWindowSettings::default()
        }]);
        let app = Task {
            density_dpi: 320,
            ..task(1, "Notes", 720, 1280)
        };
        windows.apply(&TaskEvent::Updated(app.clone()));
        // 400 x 300 dp at 320 dpi. The guest also hears that no app starts below the title bar,
        // and that the built-in list's apps draw in it.
        assert_eq!(
            windows.reconfigures(Instant::now()),
            vec![
                TaskRequest::CaptionCompat {
                    below_title_bar: Vec::new(),
                    keep_focus: Vec::new(),
                    title_bar_contract: vec!["org.mozilla.firefox".to_string()],
                    desktop_caption: desktop_caption_packages(&[]),
                },
                TaskRequest::Resize {
                    task_id: 1,
                    width: 800,
                    height: 600,
                    live: false,
                }
            ]
        );
        let changes = windows.apply(&TaskEvent::Updated(Task {
            density_dpi: 320,
            ..task(1, "Notes", 800, 600)
        }));
        assert!(changes.contains(&WindowChange::Mode {
            task_id: 1,
            mode: WindowMode::Normal,
            resizable: false,
            top_edge_reveal: false,
        }));
        // Resetting the app's settings lets its window be resized again at once.
        assert_eq!(
            windows.set_app_windows(&[]),
            vec![WindowChange::Mode {
                task_id: 1,
                mode: WindowMode::Normal,
                resizable: true,
                top_edge_reveal: false,
            }]
        );
    }

    #[test]
    fn fr30_the_top_edge_reveal_setting_reaches_open_windows_and_each_app_can_override_it() {
        let mode = |top_edge_reveal: bool| WindowChange::Mode {
            task_id: 1,
            mode: WindowMode::Normal,
            resizable: true,
            top_edge_reveal,
        };
        let mut windows = TaskWindows::new();
        windows.set_app_windows(&[]);
        // Off by default: a window that opens needs no word of it.
        let opened = windows.apply(&updated(1, "Game"));
        assert!(!opened
            .iter()
            .any(|change| matches!(change, WindowChange::Mode { .. })));
        // Turned on for every app, the window open already hears it at once, before any F11,
        // so it knows what to do once it fills its monitor.
        let everyone = FullScreenDefaults {
            top_edge_reveal: true,
            ..FullScreenDefaults::default()
        };
        assert_eq!(windows.set_full_screen_defaults(everyone), vec![mode(true)]);
        // The same choice again tells it nothing.
        assert!(windows.set_full_screen_defaults(everyone).is_empty());
        // The app's own choice wins over the choice for every app.
        let off = AppWindowSettings {
            package_name: "com.example.app1".into(),
            top_edge_reveal: Some(false),
            ..AppWindowSettings::default()
        };
        assert_eq!(windows.set_app_windows(&[off]), vec![mode(false)]);
        // Back to following the choice for every app.
        assert_eq!(windows.set_app_windows(&[]), vec![mode(true)]);
        // An app turned on while every other app stays off.
        windows.set_full_screen_defaults(FullScreenDefaults::default());
        let on = AppWindowSettings {
            package_name: "com.example.app1".into(),
            top_edge_reveal: Some(true),
            ..AppWindowSettings::default()
        };
        assert_eq!(windows.set_app_windows(&[on]), vec![mode(true)]);
    }

    #[test]
    fn fr30_inside_the_window_keeps_the_caption_and_gives_the_task_no_band() {
        use crate::app_windows::FullScreenDefaults;
        use crate::tasks::FullScreenRequest;
        let now = Instant::now();
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Shorts"));
        let band = CaptionBand {
            height: 32,
            start_width: 48,
            end_width: 138,
            app_drawn_height: 0,
        };
        let given = |band: CaptionBand| TaskRequest::SetCaption {
            task_id: 1,
            height: band.height,
            start_width: band.start_width,
            end_width: band.end_width,
            app_drawn_height: band.app_drawn_height,
        };
        assert_eq!(windows.window_caption(1, band), vec![given(band)]);
        // Hiding both bars alone stays in the window by default: an ordinary window, which
        // keeps its title bar, and a task with no band under it.
        let immersive = Task {
            fullscreen_request: FullScreenRequest::BarsHidden,
            ..task(1, "Shorts", 720, 1280)
        };
        assert!(!windows
            .apply(&TaskEvent::Updated(immersive.clone()))
            .iter()
            .any(|change| matches!(change, WindowChange::Mode { .. })));
        assert_eq!(
            windows.reconfigures(now),
            vec![given(CaptionBand::default())]
        );
        // A band the window reports again while the app fills it is not given either.
        assert_eq!(
            windows.window_caption(1, band),
            vec![given(CaptionBand::default())]
        );
        // The band comes back when the app shows its bars again. The window may turn again
        // then, and its task hears the size it turns to, which this test does not look at.
        windows.apply(&updated(1, "Shorts"));
        assert_eq!(but_turn_sizes(windows.reconfigures(now)), vec![given(band)]);
        // Set to the whole screen, the same request fills the monitor.
        windows.apply(&TaskEvent::Updated(immersive));
        windows.reconfigures(now);
        assert_eq!(
            windows.set_full_screen_defaults(FullScreenDefaults {
                immersive: FullScreenPlace::Screen,
                ..FullScreenDefaults::default()
            }),
            vec![WindowChange::Mode {
                task_id: 1,
                mode: WindowMode::Fullscreen,
                resizable: true,
                top_edge_reveal: false,
            }]
        );
    }

    #[test]
    fn fr30_a_clear_request_fills_the_screen_unless_the_app_is_set_to_its_window() {
        use crate::tasks::FullScreenRequest;
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Video"));
        let full = Task {
            fullscreen_request: FullScreenRequest::Explicit,
            ..task(1, "Video", 720, 1280)
        };
        assert!(windows
            .apply(&TaskEvent::Updated(full))
            .contains(&WindowChange::Mode {
                task_id: 1,
                mode: WindowMode::Fullscreen,
                resizable: true,
                top_edge_reveal: false,
            }));
        // The app's own choice wins over the default, at once for the window open already.
        let package = windows.package_of(1).unwrap().to_string();
        assert_eq!(
            windows.set_app_windows(&[AppWindowSettings {
                package_name: package,
                fullscreen: FullScreenPlace::Window,
                ..AppWindowSettings::default()
            }]),
            vec![WindowChange::Mode {
                task_id: 1,
                mode: WindowMode::Normal,
                resizable: true,
                top_edge_reveal: false,
            }]
        );
    }

    #[test]
    fn fr30_the_guest_hears_to_keep_a_task_that_leaves_freeform_inside_its_window() {
        let now = Instant::now();
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Player"));
        // The default fills the screen, which the guest does without being told. The size the
        // task turns to for an activity of the other orientation is told as the window opens.
        assert!(but_turn_sizes(windows.reconfigures(now)).is_empty());
        let package = windows.package_of(1).unwrap().to_string();
        windows.set_app_windows(&[AppWindowSettings {
            package_name: package.clone(),
            fullscreen: FullScreenPlace::Window,
            ..AppWindowSettings::default()
        }]);
        assert_eq!(
            windows.reconfigures(now),
            vec![
                TaskRequest::CaptionCompat {
                    below_title_bar: Vec::new(),
                    keep_focus: Vec::new(),
                    title_bar_contract: vec!["org.mozilla.firefox".to_string()],
                    desktop_caption: desktop_caption_packages(&[]),
                },
                TaskRequest::SetFullScreen {
                    task_id: 1,
                    in_window: true,
                }
            ]
        );
        // Told once.
        assert!(windows.reconfigures(now).is_empty());
        // Back to the whole screen, by the app's choice or by the default for every app.
        windows.set_app_windows(&[]);
        windows.set_full_screen_defaults(crate::app_windows::FullScreenDefaults {
            fullscreen: FullScreenPlace::Window,
            immersive: FullScreenPlace::Window,
            ..crate::app_windows::FullScreenDefaults::default()
        });
        assert!(windows.reconfigures(now).is_empty());
        windows.set_full_screen_defaults(crate::app_windows::FullScreenDefaults::default());
        assert_eq!(
            windows.reconfigures(now),
            vec![TaskRequest::SetFullScreen {
                task_id: 1,
                in_window: false,
            }]
        );
    }

    #[test]
    fn fr30_full_screen_and_picture_in_picture_requests_reach_the_window() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Video"));
        let full = Task {
            fullscreen_request: crate::tasks::FullScreenRequest::Explicit,
            ..task(1, "Video", 720, 1280)
        };
        assert_eq!(
            windows.apply(&TaskEvent::Updated(full)),
            vec![WindowChange::Mode {
                task_id: 1,
                mode: WindowMode::Fullscreen,
                resizable: true,
                top_edge_reveal: false,
            }]
        );
        let pip = Task {
            picture_in_picture: true,
            ..task(1, "Video", 720, 1280)
        };
        assert_eq!(
            windows.apply(&TaskEvent::Updated(pip)),
            vec![WindowChange::Mode {
                task_id: 1,
                mode: WindowMode::PictureInPicture,
                resizable: true,
                top_edge_reveal: false,
            }]
        );
        assert_eq!(
            windows.apply(&updated(1, "Video")),
            vec![WindowChange::Mode {
                task_id: 1,
                mode: WindowMode::Normal,
                resizable: true,
                top_edge_reveal: false,
            }]
        );
    }

    /// Task 30 of 3DMark as the guest reports it: a window of `width` x `height`, its top
    /// activity locked to `orientation`, asking for `request`. The first screen is portrait,
    /// the benchmark launcher declares landscape (which Android 17 ignores on a large screen
    /// because of the app's target SDK, but still reports), and the workload asks to fill the
    /// screen through its full screen theme.
    fn dmark(
        width: i32,
        height: i32,
        orientation: TaskOrientation,
        request: crate::tasks::FullScreenRequest,
    ) -> TaskEvent {
        TaskEvent::Updated(Task {
            orientation,
            fullscreen_request: request,
            density_dpi: 196,
            max_width: 4096,
            max_height: 2304,
            ..task(30, "3DMark", width, height)
        })
    }

    fn returns_to(task_id: i32, width: u32, height: u32) -> TaskRequest {
        TaskRequest::SetReturnSize {
            task_id,
            width,
            height,
        }
    }

    fn sizes_asked(requests: &[TaskRequest]) -> Vec<TaskRequest> {
        requests
            .iter()
            .filter(|request| matches!(request, TaskRequest::Resize { .. }))
            .cloned()
            .collect()
    }

    fn turns(changes: &[WindowChange]) -> Vec<WindowChange> {
        changes
            .iter()
            .filter(|change| matches!(change, WindowChange::Turn { .. }))
            .cloned()
            .collect()
    }

    fn shapes(changes: &[WindowChange]) -> Vec<WindowChange> {
        changes
            .iter()
            .filter(|change| matches!(change, WindowChange::Aspect { .. }))
            .cloned()
            .collect()
    }

    #[test]
    fn fr57_turning_the_window_turns_its_ratio() {
        use dsx_window::compositor::aspect::Aspect;
        use TaskOrientation::{Landscape, Unspecified};
        let now = Instant::now();
        let portrait = Aspect::of((720, 1280));
        let landscape = portrait.map(Aspect::turned);
        let game = |width, height, orientation| {
            TaskEvent::Updated(Task {
                non_resizeable: true,
                orientation,
                max_width: 4096,
                max_height: 2304,
                ..task(5, "Game", width, height)
            })
        };
        // The window of an app that cannot be resized keeps the shape it opens at.
        let mut windows = TaskWindows::new();
        let changes = windows.apply(&game(720, 1280, Unspecified));
        assert_eq!(
            shapes(&changes),
            vec![WindowChange::Aspect {
                task_id: 5,
                aspect: portrait,
            }]
        );
        windows.reconfigures(now);
        windows.window_room(5, (3000, 2000));
        // The user turns it from its menu: its client area lies on its side, and so does the
        // shape it keeps.
        let changes = windows.turn_window(5);
        assert_eq!(
            turns(&changes),
            vec![WindowChange::Turn {
                task_id: 5,
                width: 1280,
                height: 720,
            }]
        );
        assert_eq!(
            shapes(&changes),
            vec![WindowChange::Aspect {
                task_id: 5,
                aspect: landscape,
            }]
        );
        // The guest takes the turned size; the shape stays turned.
        windows.window_resized(5, (1280, 720), now);
        assert!(shapes(&windows.apply(&game(1280, 720, Unspecified))).is_empty());
        // Maximized or snapped, the window keeps the size the desktop gave it: no turn.
        windows.window_held(5, true);
        assert!(windows.turn_window(5).is_empty());

        // An activity locked to the other orientation turns the window, and its shape with it.
        let mut windows = TaskWindows::new();
        windows.apply(&game(720, 1280, Unspecified));
        windows.reconfigures(now);
        let changes = windows.apply(&game(720, 1280, Landscape));
        assert_eq!(turns(&changes).len(), 1, "{changes:?}");
        assert_eq!(
            shapes(&changes),
            vec![WindowChange::Aspect {
                task_id: 5,
                aspect: landscape,
            }]
        );

        // An app that can be resized has a window of any shape, which does not turn.
        let mut windows = TaskWindows::new();
        let changes = windows.apply(&updated(6, "Notes"));
        assert!(shapes(&changes).is_empty(), "{changes:?}");
        assert!(windows.turn_window(6).is_empty());
    }

    #[test]
    fn fr30_an_activity_with_another_fixed_orientation_turns_the_window() {
        use crate::tasks::FullScreenRequest::None as Asks;
        use TaskOrientation::{Landscape, Unspecified};
        let now = Instant::now();
        let mut windows = TaskWindows::new();
        // The portrait first screen opens a portrait window.
        windows.apply(&dmark(671, 1197, Unspecified, Asks));
        windows.reconfigures(now);
        // The launcher, locked to landscape, comes to the top: the window turns.
        let changes = windows.apply(&dmark(671, 1197, Landscape, Asks));
        assert_eq!(
            turns(&changes),
            vec![WindowChange::Turn {
                task_id: 30,
                width: 1197,
                height: 671,
            }]
        );
        // The guest hears the size the task returns to when the launcher finishes.
        assert!(windows
            .reconfigures(now)
            .contains(&returns_to(30, 671, 1197)));
        // The turned window asks the task for its size, which the guest gives it.
        assert_eq!(
            windows.window_resized(30, (1197, 671), now),
            vec![TaskRequest::Resize {
                task_id: 30,
                width: 1197,
                height: 671,
                live: true,
            }]
        );
        assert!(turns(&windows.apply(&dmark(1197, 671, Landscape, Asks))).is_empty());
        windows.reconfigures(now);
        // The user resizes the window while the launcher is on top: their size holds.
        assert_eq!(
            sizes_asked(&windows.window_resized(30, (1400, 700), now)),
            vec![TaskRequest::Resize {
                task_id: 30,
                width: 1400,
                height: 700,
                live: true,
            }]
        );
        assert!(turns(&windows.apply(&dmark(1400, 700, Landscape, Asks))).is_empty());
        windows.reconfigures(now);
        // The launcher finishes: the guest gave the task its size from before the turn before
        // the first screen showed, and the window turns back to it.
        let changes = windows.apply(&dmark(671, 1197, Unspecified, Asks));
        assert_eq!(
            turns(&changes),
            vec![WindowChange::Turn {
                task_id: 30,
                width: 671,
                height: 1197,
            }]
        );
        assert!(!changes
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
        let requests = windows.reconfigures(now);
        assert!(requests.contains(&returns_to(30, 0, 0)), "{requests:?}");
        assert!(sizes_asked(&windows.window_resized(30, (671, 1197), now)).is_empty());

        // A maximized or snapped window keeps the size the desktop gave it: it does not turn.
        let mut windows = TaskWindows::new();
        windows.apply(&dmark(671, 1197, Unspecified, Asks));
        windows.reconfigures(now);
        windows.window_held(30, true);
        let changes = windows.apply(&dmark(671, 1197, Landscape, Asks));
        assert!(turns(&changes).is_empty(), "{changes:?}");
        assert!(!windows
            .reconfigures(now)
            .iter()
            .any(|request| matches!(request, TaskRequest::SetReturnSize { .. })));

        // A window that is maximized after it turned keeps that place when the activity it
        // turned for finishes, and the guest is told no size to return to.
        let mut windows = TaskWindows::new();
        windows.apply(&dmark(671, 1197, Unspecified, Asks));
        windows.reconfigures(now);
        windows.apply(&dmark(671, 1197, Landscape, Asks));
        assert!(windows
            .reconfigures(now)
            .contains(&returns_to(30, 671, 1197)));
        windows.window_held(30, true);
        assert!(windows.reconfigures(now).contains(&returns_to(30, 0, 0)));
    }

    fn turns_to(task_id: i32, width: u32, height: u32) -> TaskRequest {
        TaskRequest::SetTurnSize {
            task_id,
            width,
            height,
        }
    }

    fn turn_sizes(requests: &[TaskRequest]) -> Vec<TaskRequest> {
        requests
            .iter()
            .filter(|request| matches!(request, TaskRequest::SetTurnSize { .. }))
            .cloned()
            .collect()
    }

    /// `requests` without the sizes each task is told to take when an activity of the other
    /// orientation starts on it. Every window that may turn hears one when it opens and when
    /// its size changes; the tests of other requests leave them to the tests of the turn.
    fn but_turn_sizes(requests: Vec<TaskRequest>) -> Vec<TaskRequest> {
        requests
            .into_iter()
            .filter(|request| !matches!(request, TaskRequest::SetTurnSize { .. }))
            .collect()
    }

    #[test]
    fn fr30_a_launcher_of_another_orientation_is_not_relaunched_when_the_window_turns() {
        use crate::tasks::FullScreenRequest::{Explicit, None as Asks};
        use TaskOrientation::{Landscape, Unspecified};
        let now = Instant::now();
        let mut windows = TaskWindows::new();
        // The portrait first screen opens a portrait window. The guest hears in advance the
        // size the task takes when an activity of the other orientation starts on it: the
        // window's client area on its side.
        windows.apply(&dmark(671, 1197, Unspecified, Asks));
        windows.window_room(30, (2544, 1352));
        assert_eq!(
            turn_sizes(&windows.reconfigures(now)),
            vec![turns_to(30, 1197, 671)]
        );
        // The landscape-fixed launcher starts: Android gave the task that size before the
        // launcher was first laid out, so the launcher starts in it. The window turns to the
        // size the guest reports, about its centre.
        let changes = windows.apply(&dmark(1197, 671, Landscape, Asks));
        assert_eq!(
            turns(&changes),
            vec![WindowChange::Turn {
                task_id: 30,
                width: 1197,
                height: 671,
            }]
        );
        assert!(!changes
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
        // Android is asked for no other size, which would relaunch the launcher: not when the
        // window has turned and reports its size, nor afterwards.
        let requests = windows.reconfigures(now);
        assert!(sizes_asked(&requests).is_empty(), "{requests:?}");
        assert!(
            requests.contains(&returns_to(30, 671, 1197)),
            "{requests:?}"
        );
        assert_eq!(turn_sizes(&requests), vec![turns_to(30, 671, 1197)]);
        assert!(windows.window_resized(30, (1197, 671), now).is_empty());
        assert!(sizes_asked(&windows.reconfigures(now + SETTLE)).is_empty());
        assert_eq!(windows.task_size(30), Some((1197, 671)));
        // The workload fills the screen and finishes: the task returns to the launcher's size
        // as before, and the window may turn again only once it no longer fills the screen.
        windows.apply(&dmark(1197, 671, Landscape, Explicit));
        windows.window_held(30, true);
        assert_eq!(
            turn_sizes(&windows.reconfigures(now)),
            vec![turns_to(30, 0, 0)]
        );
        windows.window_resized(30, (4090, 2300), now);
        windows.apply(&dmark(4090, 2300, Landscape, Explicit));
        windows.reconfigures(now);
        let changes = windows.apply(&dmark(1197, 671, Landscape, Asks));
        assert!(turns(&changes).is_empty(), "{changes:?}");
        windows.window_held(30, false);
        assert!(windows.window_resized(30, (1197, 671), now).is_empty());
        let requests = windows.reconfigures(now);
        assert!(sizes_asked(&requests).is_empty(), "{requests:?}");
        assert_eq!(turn_sizes(&requests), vec![turns_to(30, 671, 1197)]);
        // The launcher finishes: the task returns to the first screen's size, and the window
        // turns back.
        let changes = windows.apply(&dmark(671, 1197, Unspecified, Asks));
        assert_eq!(
            turns(&changes),
            vec![WindowChange::Turn {
                task_id: 30,
                width: 671,
                height: 1197,
            }]
        );

        // The guest may report the size a report before the launcher's orientation: the window
        // turns all the same, and the task returns to its size when the launcher finishes.
        let mut windows = TaskWindows::new();
        windows.apply(&dmark(671, 1197, Unspecified, Asks));
        windows.reconfigures(now);
        let changes = windows.apply(&dmark(1197, 671, Unspecified, Asks));
        assert_eq!(
            turns(&changes),
            vec![WindowChange::Turn {
                task_id: 30,
                width: 1197,
                height: 671,
            }]
        );
        assert!(turns(&windows.apply(&dmark(1197, 671, Landscape, Asks))).is_empty());
        assert!(windows
            .reconfigures(now)
            .contains(&returns_to(30, 671, 1197)));

        // A large landscape window turns within its monitor's work area: the size the guest is
        // told in advance is the one the window can take, so it asks for no other.
        let mut windows = TaskWindows::new();
        windows.apply(&dmark(2000, 1100, Unspecified, Asks));
        windows.window_room(30, (2544, 1352));
        assert_eq!(
            turn_sizes(&windows.reconfigures(now)),
            vec![turns_to(30, 744, 1352)]
        );

        // A maximized or snapped window does not turn: the guest is told no size to turn to.
        let mut windows = TaskWindows::new();
        windows.apply(&dmark(671, 1197, Unspecified, Asks));
        windows.reconfigures(now);
        windows.window_held(30, true);
        assert_eq!(
            turn_sizes(&windows.reconfigures(now)),
            vec![turns_to(30, 0, 0)]
        );
        // Nor while the user drags it.
        windows.window_held(30, false);
        assert_eq!(
            turn_sizes(&windows.reconfigures(now)),
            vec![turns_to(30, 1197, 671)]
        );
        windows.window_dragging(30, true, now);
        assert_eq!(
            turn_sizes(&windows.reconfigures(now)),
            vec![turns_to(30, 0, 0)]
        );
    }

    #[test]
    fn fr30_a_finished_full_screen_activity_returns_the_task_before_the_one_below_shows() {
        use crate::tasks::FullScreenRequest::{Explicit, None as Asks};
        use TaskOrientation::{Landscape, Unspecified};
        let now = Instant::now();
        let mut windows = TaskWindows::new();
        windows.apply(&dmark(671, 1197, Unspecified, Asks));
        windows.reconfigures(now);
        // The launcher shows in a landscape window.
        let changes = windows.apply(&dmark(671, 1197, Landscape, Asks));
        assert_eq!(
            turns(&changes),
            vec![WindowChange::Turn {
                task_id: 30,
                width: 1197,
                height: 671,
            }]
        );
        windows.window_resized(30, (1197, 671), now);
        windows.apply(&dmark(1197, 671, Landscape, Asks));
        windows.reconfigures(now);
        // The workload asks to fill the screen: the window fills its monitor as before, and the
        // guest hears the launcher's landscape size to return the task to when it finishes.
        let changes = windows.apply(&dmark(1197, 671, Landscape, Explicit));
        assert!(changes.contains(&WindowChange::Mode {
            task_id: 30,
            mode: WindowMode::Fullscreen,
            resizable: true,
            top_edge_reveal: false,
        }));
        assert!(turns(&changes).is_empty());
        assert!(windows
            .reconfigures(now)
            .contains(&returns_to(30, 1197, 671)));
        // Full screen as the settings say: the task takes the monitor's size.
        windows.window_held(30, true);
        windows.window_resized(30, (4090, 2300), now);
        windows.apply(&dmark(4090, 2300, Landscape, Explicit));
        windows.reconfigures(now);
        // The workload finishes. The guest gave the task the launcher's size before the
        // launcher resumed, so the launcher shows at the size it had: it is never relaunched.
        let changes = windows.apply(&dmark(1197, 671, Landscape, Asks));
        assert!(changes.contains(&WindowChange::Mode {
            task_id: 30,
            mode: WindowMode::Normal,
            resizable: true,
            top_edge_reveal: false,
        }));
        assert!(turns(&changes).is_empty(), "{changes:?}");
        // The window leaves the full screen at the launcher's landscape size, and Android is
        // asked for no other size, which would relaunch the launcher.
        windows.window_held(30, false);
        assert!(windows.window_resized(30, (1197, 671), now).is_empty());
        let requests = windows.reconfigures(now);
        assert!(sizes_asked(&requests).is_empty(), "{requests:?}");
        assert_eq!(windows.task_size(30), Some((1197, 671)));
        // The launcher is on top again: it still returns the task to the first screen's size.
        assert!(
            requests.contains(&returns_to(30, 671, 1197)),
            "{requests:?}"
        );
        assert!(windows.reconfigures(now + SETTLE).is_empty());
    }

    use crate::tasks::{OverlayWindow, OVERLAY_ID_BASE};

    const LYRICS: i32 = OVERLAY_ID_BASE + 1;

    /// Floating lyrics at (`left`, `top`) of a 3840 pixel display drawn at 262 dpi.
    fn lyrics(left: i32, top: i32, width: i32, height: i32) -> Task {
        Task {
            task_id: LYRICS,
            bounds: Bounds {
                left,
                top,
                right: left + width,
                bottom: top + height,
            },
            package_name: "skplanet.musicmate".into(),
            label: "FLO".into(),
            density_dpi: 262,
            max_width: 3840,
            max_height: 3840,
            overlay: Some(OverlayWindow {
                window_type: 2038,
                focusable: false,
                touchable: true,
                ..OverlayWindow::default()
            }),
            ..Task::default()
        }
    }

    fn placed(left: i32, top: i32, focusable: bool, touchable: bool) -> WindowChange {
        WindowChange::Overlay {
            task_id: LYRICS,
            left,
            top,
            display: (3840, 3840),
            focusable,
            touchable,
            owner_task_id: 0,
        }
    }

    #[test]
    fn fr41_an_overlay_opens_a_window_of_its_own() {
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "Player"));
        assert_eq!(
            windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138))),
            vec![
                WindowChange::Open {
                    task_id: LYRICS,
                    package_name: "skplanet.musicmate".into(),
                    title: "FLO".into(),
                    width: 508,
                    height: 138,
                    focused: false,
                },
                WindowChange::Mode {
                    task_id: LYRICS,
                    mode: WindowMode::Overlay,
                    resizable: false,
                    top_edge_reveal: false,
                },
                placed(158, 82, false, true),
            ]
        );
        assert!(windows.has_window(LYRICS));
        assert!(windows.has_overlay_window(LYRICS));
        // It is shown, so Android stays awake for it, but it is no app to open again.
        assert_eq!(windows.windows(), vec![1, LYRICS]);
        assert_eq!(windows.window_packages(), vec!["com.example.app1"]);
        // Its frames reach its window like a task's.
        windows.apply(&frames(LYRICS, 4));
        assert_eq!(windows.task_for_display(4), Some(LYRICS));
    }

    #[test]
    fn fr41_an_overlay_window_follows_where_its_app_moves_it() {
        let mut windows = TaskWindows::new();
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        // The same report again changes nothing.
        assert!(windows
            .apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)))
            .is_empty());
        // The app drags it: only its place is news.
        assert_eq!(
            windows.apply(&TaskEvent::Updated(lyrics(258, 122, 508, 138))),
            vec![placed(258, 122, false, true)]
        );
    }

    #[test]
    fn fr41_an_overlay_window_takes_the_size_its_app_gives_it() {
        let mut windows = TaskWindows::new();
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        assert_eq!(
            windows.apply(&TaskEvent::Updated(lyrics(158, 82, 700, 300))),
            vec![
                WindowChange::Resize {
                    task_id: LYRICS,
                    width: 700,
                    height: 300,
                },
                WindowChange::TaskSize {
                    task_id: LYRICS,
                    width: 700,
                    height: 300,
                    max: None,
                    min: None,
                    scale: (1, 1),
                },
            ]
        );
    }

    #[test]
    fn fr41_an_overlay_is_shown_at_the_density_of_its_monitor() {
        let mut windows = TaskWindows::new();
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        // On the monitor Android's display takes its density from (200%), pixel for pixel.
        assert_eq!(windows.window_dpi(LYRICS, 192), (Vec::new(), Vec::new()));
        // Moved to a 125% monitor (164 dpi): the same size to the eye, and the guest is asked
        // for nothing.
        let (changes, requests) = windows.window_dpi_changed(LYRICS, 120);
        assert!(requests.is_empty());
        assert_eq!(
            changes,
            vec![
                WindowChange::Resize {
                    task_id: LYRICS,
                    width: 318,
                    height: 86,
                },
                WindowChange::TaskSize {
                    task_id: LYRICS,
                    width: 508,
                    height: 138,
                    max: None,
                    min: None,
                    scale: (82, 131),
                },
            ]
        );
        assert_eq!(windows.scale(LYRICS), (82, 131));
    }

    /// FLO's task 21, 785 by 937, drawing at `density`, on a guest that can (`available`) or
    /// cannot give it a density without a relaunch.
    fn flo_task(density: u32, available: bool) -> Task {
        Task {
            task_id: 21,
            bounds: Bounds {
                left: 0,
                top: 0,
                right: 785,
                bottom: 937,
            },
            package_name: "skplanet.musicmate".into(),
            label: "FLO".into(),
            density_dpi: density,
            max_width: 3840,
            max_height: 3840,
            forced_density_available: available,
            ..Task::default()
        }
    }

    /// Task windows with FLO set to `scaling` and its task drawing at `density`, and FLO's
    /// floating lyrics, 318 by 86 as Android reports them at the display's 262 dpi, in a
    /// window that opened on a monitor of `dpi`. Returns the size that window opened at.
    fn flo_lyrics(
        scaling: DpiScaling,
        density: u32,
        available: bool,
        dpi: u32,
    ) -> (TaskWindows, (u32, u32)) {
        let mut windows = TaskWindows::new();
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "skplanet.musicmate".into(),
            dpi_scaling: scaling,
            ..AppWindowSettings::default()
        }]);
        windows.apply(&TaskEvent::Updated(flo_task(density, available)));
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 318, 86)));
        let (size, _, _) = windows
            .window_opened(LYRICS, dpi)
            .expect("an overlay window");
        (windows, size)
    }

    /// What the lyrics' window hears of its size and scale.
    fn lyrics_sizes(changes: Vec<WindowChange>) -> Vec<WindowChange> {
        changes
            .into_iter()
            .filter(|change| {
                matches!(
                    change,
                    WindowChange::Resize {
                        task_id: LYRICS,
                        ..
                    } | WindowChange::TaskSize {
                        task_id: LYRICS,
                        ..
                    }
                )
            })
            .collect()
    }

    fn lyrics_sized(width: u32, height: u32, scale: Scale) -> Vec<WindowChange> {
        vec![
            WindowChange::Resize {
                task_id: LYRICS,
                width,
                height,
            },
            WindowChange::TaskSize {
                task_id: LYRICS,
                width: 318,
                height: 86,
                max: None,
                min: None,
                scale,
            },
        ]
    }

    #[test]
    fn fr41_an_overlay_of_a_forced_app_is_shown_at_the_density_its_task_draws_at() {
        // FLO in System (forced) on the 125% monitor (120 dpi): its task draws at 164 dpi, 1:1
        // there, and so does its process draw the lyrics. They are shown 1:1 too, the size they
        // have beside FLO's window in Android (0.405 of its width), not 164/262 of it.
        let (windows, size) = flo_lyrics(DpiScaling::SystemForced, 164, true, 120);
        assert_eq!(size, (318, 86));
        assert_eq!(windows.scale(LYRICS), (1, 1));
    }

    #[test]
    fn fr41_an_overlay_of_a_forced_app_on_another_monitor_is_shown_from_its_tasks_density_until_redrawn(
    ) {
        // The lyrics moved onto the 200% main monitor (192 dpi) while FLO's window stays on
        // the 125% one: until FLO draws that window at the monitor's density, its process still
        // draws them at 164 dpi, so they are shown at 262 over 164, the size they would be drawn
        // at 262. A move that is no drag of the user's asks for that density at once.
        let (mut windows, _) = flo_lyrics(DpiScaling::SystemForced, 164, true, 120);
        let (changes, requests) = windows.window_dpi_changed(LYRICS, 192);
        assert_eq!(requests, vec![overlay_density(262)]);
        assert_eq!(changes, lyrics_sized(508, 137, (131, 82)));
        assert_eq!(windows.scale(LYRICS), (131, 82));
    }

    #[test]
    fn fr41_an_overlay_of_an_app_that_is_not_forced_is_shown_at_the_displays_density() {
        // An app given its monitor's density with a relaunch, and a forced one on a guest that
        // cannot give it without one: their overlays are drawn at the display's 262 dpi, and
        // shown at 164 over 262 on the 125% monitor as before.
        for (scaling, available) in [
            (DpiScaling::App, true),
            (DpiScaling::Auto, true),
            (DpiScaling::SystemForced, false),
        ] {
            let (windows, size) = flo_lyrics(scaling, 164, available, 120);
            assert_eq!(size, (199, 54), "{scaling:?} {available}");
            assert_eq!(windows.scale(LYRICS), (82, 131), "{scaling:?} {available}");
        }
        // An overlay of an app with no task is drawn at the display's density too.
        let mut windows = TaskWindows::new();
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 318, 86)));
        let (size, _, _) = windows.window_opened(LYRICS, 120).unwrap();
        assert_eq!(size, (199, 54));
    }

    #[test]
    fn fr41_an_overlay_of_a_forced_app_follows_its_tasks_new_density() {
        let (mut windows, _) = flo_lyrics(DpiScaling::SystemForced, 164, true, 120);
        // FLO's window goes to the 200% monitor and its task takes 262 dpi: the lyrics, still
        // on the 125% monitor, are drawn at 262 now and shown at 164 over 262.
        let changes = windows.apply(&TaskEvent::Updated(flo_task(262, true)));
        assert_eq!(lyrics_sizes(changes), lyrics_sized(199, 54, (82, 131)));
        // Back on the 125% monitor at 164: 1:1 again.
        let changes = windows.apply(&TaskEvent::Updated(flo_task(164, true)));
        assert_eq!(lyrics_sizes(changes), lyrics_sized(318, 86, (1, 1)));
        // The same density again changes nothing.
        let changes = windows.apply(&TaskEvent::Updated(flo_task(164, true)));
        assert_eq!(lyrics_sizes(changes), vec![]);
        // The user sets FLO to another mode: its process is given no density of its own from
        // now on, and the lyrics are taken at the display's again.
        let changes = windows.set_app_windows(&[AppWindowSettings {
            package_name: "skplanet.musicmate".into(),
            dpi_scaling: DpiScaling::App,
            ..AppWindowSettings::default()
        }]);
        assert_eq!(lyrics_sizes(changes), lyrics_sized(199, 54, (82, 131)));
        // FLO's task ends while the lyrics stay: at the display's density, nothing to change.
        let changes = windows.apply(&TaskEvent::Removed { task_id: 21 });
        assert_eq!(lyrics_sizes(changes), vec![]);
    }

    /// FLO's floating lyrics as the guest reports them once FLO drew that window at `own` dpi
    /// (0: at FLO's own density), `width` by `height` on the guest's display.
    fn lyrics_drawn_at(width: i32, height: i32, own: u32) -> Task {
        Task {
            overlay: Some(OverlayWindow {
                window_type: 2038,
                touchable: true,
                density_dpi: own,
                ..OverlayWindow::default()
            }),
            ..lyrics(158, 82, width, height)
        }
    }

    fn overlay_density(density_dpi: u32) -> TaskRequest {
        TaskRequest::SetOverlayDensity {
            overlay_id: LYRICS,
            density_dpi,
        }
    }

    /// The overlay densities among `requests`.
    fn overlay_densities(requests: Vec<TaskRequest>) -> Vec<TaskRequest> {
        requests
            .into_iter()
            .filter(|request| matches!(request, TaskRequest::SetOverlayDensity { .. }))
            .collect()
    }

    #[test]
    fn fr41_the_density_asked_for_a_forced_apps_overlay_is_its_monitors_when_it_differs() {
        // FLO in System (forced) with its task at 164 dpi (125%): on the 200% main monitor
        // (192 dpi) the lyrics are to be drawn at 262, on the 125% monitor at FLO's own.
        assert_eq!(overlay_density_wanted(164, 192), 262);
        assert_eq!(overlay_density_wanted(164, 120), 0);
        assert_eq!(overlay_density_wanted(262, 120), 164);
        // An app that is not forced, or a window that has not said its monitor: nothing.
        assert_eq!(overlay_density_wanted(0, 192), 0);
        assert_eq!(overlay_density_wanted(164, 0), 0);
    }

    #[test]
    fn fr41_a_forced_apps_overlay_dragged_onto_another_density_is_asked_for_it_when_the_drag_ends()
    {
        let now = Instant::now();
        let (mut windows, _) = flo_lyrics(DpiScaling::SystemForced, 164, true, 120);
        // On the task's monitor nothing is asked.
        assert_eq!(overlay_densities(windows.reconfigures(now)), vec![]);
        assert!(windows.window_dragging(LYRICS, true, now).is_empty());
        // Dragged onto the 200% main monitor: shown as #1039 shows it, and asked nothing yet.
        let (changes, requests) = windows.window_dpi(LYRICS, 192);
        assert_eq!(changes, lyrics_sized(508, 137, (131, 82)));
        assert!(requests.is_empty());
        assert_eq!(overlay_densities(windows.reconfigures(now)), vec![]);
        // The drag ends there: that window alone is asked for the monitor's density, once.
        assert_eq!(
            windows.window_dragging(LYRICS, false, now),
            vec![overlay_density(262)]
        );
        assert!(windows.window_dragging(LYRICS, false, now).is_empty());
        assert_eq!(overlay_densities(windows.reconfigures(now)), vec![]);
    }

    #[test]
    fn fr41_a_forced_apps_overlay_is_scaled_until_the_guest_draws_it_then_shown_one_to_one() {
        let now = Instant::now();
        let (mut windows, _) = flo_lyrics(DpiScaling::SystemForced, 164, true, 120);
        windows.window_dragging(LYRICS, true, now);
        windows.window_dpi(LYRICS, 192);
        windows.window_dragging(LYRICS, false, now);
        // Until the guest says FLO drew it at 262, the 318 by 86 picture drawn at 164 is
        // stretched to 508 by 137.
        assert_eq!(windows.scale(LYRICS), (131, 82));
        // FLO lays the window out at 262: 508 by 137 on the guest's display, shown 1:1, at the
        // same size on the desktop. Only the lyrics' window hears of it.
        let changes = windows.apply(&TaskEvent::Updated(lyrics_drawn_at(508, 137, 262)));
        assert_eq!(
            changes,
            vec![
                WindowChange::Resize {
                    task_id: LYRICS,
                    width: 508,
                    height: 137,
                },
                WindowChange::TaskSize {
                    task_id: LYRICS,
                    width: 508,
                    height: 137,
                    max: None,
                    min: None,
                    scale: (1, 1),
                },
            ]
        );
        assert_eq!(windows.scale(LYRICS), (1, 1));
        // Nothing more is asked of it, and FLO's own task is asked no size or density.
        assert_nothing_asked_of_sizes(windows.reconfigures(now));
    }

    /// `requests` ask no task or overlay for a size or a density.
    fn assert_nothing_asked_of_sizes(requests: Vec<TaskRequest>) {
        assert!(
            !requests.iter().any(|request| matches!(
                request,
                TaskRequest::SetOverlayDensity { .. }
                    | TaskRequest::SetDensity { .. }
                    | TaskRequest::Resize { .. }
            )),
            "{requests:?}"
        );
    }

    #[test]
    fn fr41_a_forced_apps_overlay_back_on_its_tasks_monitor_returns_to_its_tasks_density() {
        let now = Instant::now();
        let (mut windows, _) = flo_lyrics(DpiScaling::SystemForced, 164, true, 120);
        windows.window_dragging(LYRICS, true, now);
        windows.window_dpi(LYRICS, 192);
        windows.window_dragging(LYRICS, false, now);
        windows.apply(&TaskEvent::Updated(lyrics_drawn_at(508, 137, 262)));
        // Dragged back onto the 125% monitor: the picture drawn at 262 is shown at 164 over
        // 262, the size it has there, until the drag ends.
        windows.window_dragging(LYRICS, true, now);
        let (_, requests) = windows.window_dpi(LYRICS, 120);
        assert!(requests.is_empty());
        assert_eq!(windows.scale(LYRICS), (82, 131));
        // Then the window is drawn at FLO's own density again.
        assert_eq!(
            windows.window_dragging(LYRICS, false, now),
            vec![overlay_density(0)]
        );
        let changes = windows.apply(&TaskEvent::Updated(lyrics_drawn_at(318, 86, 0)));
        assert_eq!(lyrics_sizes(changes), lyrics_sized(318, 86, (1, 1)));
        assert_nothing_asked_of_sizes(windows.reconfigures(now));
    }

    #[test]
    fn fr41_a_forced_apps_overlay_follows_its_tasks_density_and_mode() {
        let now = Instant::now();
        let mut windows = TaskWindows::new();
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "skplanet.musicmate".into(),
            dpi_scaling: DpiScaling::SystemForced,
            ..AppWindowSettings::default()
        }]);
        windows.apply(&TaskEvent::Updated(flo_task(164, true)));
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 318, 86)));
        // The lyrics open on the main monitor, where the user's drag left them last time.
        let (_, requests, _) = windows.window_opened(LYRICS, 192).unwrap();
        assert_eq!(requests, vec![overlay_density(262)]);
        windows.apply(&TaskEvent::Updated(lyrics_drawn_at(508, 137, 262)));
        // FLO's window goes to the main monitor too and its task takes 262: the lyrics are
        // drawn at FLO's own density again, which is the monitor's.
        windows.apply(&TaskEvent::Updated(flo_task(262, true)));
        assert_eq!(
            overlay_densities(windows.reconfigures(now)),
            vec![overlay_density(0)]
        );
        // FLO's window goes back to the 125% monitor: the lyrics are asked for 262 again.
        windows.apply(&TaskEvent::Updated(flo_task(164, true)));
        assert_eq!(
            overlay_densities(windows.reconfigures(now)),
            vec![overlay_density(262)]
        );
        // The user sets FLO to another mode: the window is drawn as the rest of FLO again.
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "skplanet.musicmate".into(),
            dpi_scaling: DpiScaling::App,
            ..AppWindowSettings::default()
        }]);
        assert_eq!(
            overlay_densities(windows.reconfigures(now)),
            vec![overlay_density(0)]
        );
    }

    #[test]
    fn fr41_an_overlay_the_guest_draws_at_a_density_nobody_asked_for_is_asked_back() {
        // The window manager started again while FLO still draws the lyrics at 262 on the 125%
        // monitor: they are shown at the size they have, and asked for FLO's density.
        let mut windows = TaskWindows::new();
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "skplanet.musicmate".into(),
            dpi_scaling: DpiScaling::SystemForced,
            ..AppWindowSettings::default()
        }]);
        windows.apply(&TaskEvent::Updated(flo_task(164, true)));
        windows.apply(&TaskEvent::Updated(lyrics_drawn_at(508, 137, 262)));
        let (size, requests, _) = windows.window_opened(LYRICS, 120).unwrap();
        assert_eq!(size, (318, 86));
        assert_eq!(requests, vec![overlay_density(0)]);
    }

    #[test]
    fn fr41_an_overlay_of_an_app_that_is_not_forced_is_never_asked_a_density() {
        let now = Instant::now();
        for (scaling, available) in [
            (DpiScaling::App, true),
            (DpiScaling::Auto, true),
            (DpiScaling::System, true),
            (DpiScaling::SystemForced, false),
        ] {
            let (mut windows, _) = flo_lyrics(scaling, 164, available, 120);
            windows.window_dragging(LYRICS, true, now);
            let (changes, requests) = windows.window_dpi(LYRICS, 192);
            assert!(requests.is_empty(), "{scaling:?} {available}");
            // Shown as before: drawn at the display's 262, 1:1 on the 200% monitor.
            assert_eq!(windows.scale(LYRICS), (1, 1), "{scaling:?} {available}");
            assert_eq!(lyrics_sizes(changes), lyrics_sized(318, 86, (1, 1)));
            assert!(
                windows.window_dragging(LYRICS, false, now).is_empty(),
                "{scaling:?} {available}"
            );
            assert_eq!(overlay_densities(windows.reconfigures(now)), vec![]);
        }
    }

    #[test]
    fn fr41_the_host_never_closes_resizes_or_reconfigures_an_overlay() {
        let mut windows = TaskWindows::new();
        let now = Instant::now();
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        // No close button: a close its window reports anyway ends nothing.
        assert_eq!(windows.user_closed(LYRICS), None);
        assert!(windows.has_window(LYRICS));
        assert!(windows.window_resized(LYRICS, (300, 300), now).is_empty());
        assert!(windows
            .window_caption(
                LYRICS,
                CaptionBand {
                    height: 32,
                    start_width: 40,
                    end_width: 138,
                    app_drawn_height: 0,
                }
            )
            .is_empty());
        assert!(windows.window_dragging(LYRICS, true, now).is_empty());
        assert!(windows.window_dragging(LYRICS, false, now).is_empty());
        assert!(windows.reconfigures(now).is_empty());
        assert!(windows.tick(now + SETTLE * 2).is_empty());
    }

    #[test]
    fn fr41_an_overlay_window_goes_when_the_app_removes_it_or_android_stops() {
        let mut windows = TaskWindows::new();
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        windows.apply(&frames(LYRICS, 4));
        assert_eq!(
            windows.apply(&TaskEvent::Removed { task_id: LYRICS }),
            vec![WindowChange::Close { task_id: LYRICS }]
        );
        assert!(!windows.has_window(LYRICS));
        assert_eq!(windows.task_for_display(4), None);
        // The service went away with Android: every overlay's window closes too.
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        assert_eq!(
            windows.reset(),
            vec![WindowChange::Close { task_id: LYRICS }]
        );
        assert!(!windows.is_overlay(LYRICS));
        // And one a new watch no longer lists.
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        assert_eq!(
            windows.sync(&[]),
            vec![WindowChange::Close { task_id: LYRICS }]
        );
    }

    #[test]
    fn fr41_a_full_display_overlay_gets_no_window() {
        let mut windows = TaskWindows::new();
        // A screen filter: the whole 3840 by 3840 display, taking no input.
        let filter = Task {
            overlay: Some(OverlayWindow {
                window_type: 2038,
                focusable: false,
                touchable: false,
                ..OverlayWindow::default()
            }),
            ..lyrics(0, 0, 3840, 3840)
        };
        assert!(filter.covers_display());
        assert!(windows
            .apply(&TaskEvent::Updated(filter.clone()))
            .is_empty());
        assert!(!windows.has_window(LYRICS));
        assert!(windows.windows().is_empty());
        // Nor one that takes input, which would take every click on the desktop.
        let wall = lyrics(-10, -10, 3900, 3900);
        assert!(wall.covers_display());
        assert!(windows.apply(&TaskEvent::Updated(wall)).is_empty());
        // Whatever the hwcomposer says of its frames, they reach no window.
        windows.apply(&frames(LYRICS, 4));
        assert_eq!(windows.task_for_display(4), None);
        // Once its app makes it smaller it is a window like any other overlay, and when it
        // grows over the display again the window closes.
        assert_eq!(
            windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)))[0],
            WindowChange::Open {
                task_id: LYRICS,
                package_name: "skplanet.musicmate".into(),
                title: "FLO".into(),
                width: 508,
                height: 138,
                focused: false,
            }
        );
        assert_eq!(
            windows.apply(&TaskEvent::Updated(filter)),
            vec![WindowChange::Close { task_id: LYRICS }]
        );
        assert!(windows
            .apply(&TaskEvent::Removed { task_id: LYRICS })
            .is_empty());
        // A display-wide bar, or an overlay on a display of unknown size, is no such overlay.
        assert!(!lyrics(0, 0, 3840, 200).covers_display());
        let no_display = Task {
            max_width: 0,
            max_height: 0,
            ..lyrics(0, 0, 3840, 3840)
        };
        assert!(!no_display.covers_display());
        assert!(!task(1, "Player", 3840, 3840).covers_display());
    }

    #[test]
    fn fr41_an_overlay_never_opens_focused_and_says_whether_it_may_take_the_focus() {
        let mut windows = TaskWindows::new();
        // Even one the guest calls focused opens without taking the user's focus.
        let focused = Task {
            focused: true,
            ..lyrics(158, 82, 508, 138)
        };
        let changes = windows.apply(&TaskEvent::Updated(focused));
        assert!(matches!(
            changes[0],
            WindowChange::Open { focused: false, .. }
        ));
        assert_eq!(changes[2], placed(158, 82, false, true));
        // The app makes it focusable (a chat head opening its text field): the window hears.
        let chat = Task {
            overlay: Some(OverlayWindow {
                window_type: 2038,
                focusable: true,
                touchable: true,
                ..OverlayWindow::default()
            }),
            ..lyrics(158, 82, 508, 138)
        };
        assert_eq!(
            windows.apply(&TaskEvent::Updated(chat)),
            vec![placed(158, 82, true, true)]
        );
    }

    #[test]
    fn fr41_several_overlays_each_have_a_window() {
        let mut windows = TaskWindows::new();
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        let second = Task {
            task_id: LYRICS + 1,
            package_name: "com.example.chat".into(),
            ..lyrics(3000, 500, 160, 160)
        };
        let changes = windows.apply(&TaskEvent::Updated(second));
        assert!(matches!(
            &changes[0],
            WindowChange::Open { task_id, package_name, .. }
                if *task_id == LYRICS + 1 && package_name == "com.example.chat"
        ));
        assert_eq!(windows.windows(), vec![LYRICS, LYRICS + 1]);
        // One going leaves the other.
        windows.apply(&TaskEvent::Removed { task_id: LYRICS });
        assert_eq!(windows.windows(), vec![LYRICS + 1]);
    }

    #[test]
    fn fr41_an_overlay_window_that_crashed_opens_again() {
        let mut windows = TaskWindows::new();
        windows.apply(&TaskEvent::Updated(lyrics(158, 82, 508, 138)));
        windows.window_dpi(LYRICS, 120);
        let again = windows.reopen(LYRICS);
        assert!(matches!(again[0], WindowChange::Open { width: 508, .. }));
        assert_eq!(again[2], placed(158, 82, false, true));
    }

    fn frame_asks(requests: &[TaskRequest]) -> Vec<i32> {
        requests
            .iter()
            .filter_map(|request| match request {
                TaskRequest::RequestFrame { task_id } => Some(*task_id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fr3_a_window_reopened_after_the_agent_restarted_asks_for_its_frame_once() {
        let start = Instant::now();
        let drawn = DrawnFrames::new();
        let mut windows = TaskWindows::new();
        windows.watch_frames(drawn.clone());
        // The next agent reports the task again, and the host gives it its display back.
        let opened = windows.apply(&updated(5, "Settings"));
        assert!(matches!(opened[0], WindowChange::Open { task_id: 5, .. }));
        windows.apply(&frames(5, 3));
        assert_eq!(frame_asks(&windows.reconfigures(start)), vec![5]);
        // However often the windows are asked before the retry is due, nothing more goes.
        for ms in [1, 16, 100, 900] {
            let later = start + std::time::Duration::from_millis(ms);
            assert!(frame_asks(&windows.reconfigures(later)).is_empty());
        }
    }

    #[test]
    fn fr3_a_frame_reaching_the_reopened_window_stops_its_requests() {
        let start = Instant::now();
        let drawn = DrawnFrames::new();
        let mut windows = TaskWindows::new();
        windows.watch_frames(drawn.clone());
        windows.apply(&updated(5, "Settings"));
        windows.apply(&frames(5, 3));
        assert_eq!(frame_asks(&windows.reconfigures(start)), vec![5]);
        drawn.frame_drawn(5, (720, 1280));
        let later = start + super::super::frame_requests::FRAME_RETRY * 5;
        assert!(frame_asks(&windows.reconfigures(later)).is_empty());
    }

    #[test]
    fn fr3_a_frame_kept_for_a_window_not_ready_yet_counts_as_arrived() {
        let start = Instant::now();
        let drawn = DrawnFrames::new();
        let mut windows = TaskWindows::new();
        windows.watch_frames(drawn.clone());
        windows.apply(&updated(5, "Settings"));
        windows.apply(&frames(5, 3));
        windows.reconfigures(start);
        drawn.frame_arrived(5);
        let later = start + super::super::frame_requests::FRAME_RETRY * 2;
        assert!(frame_asks(&windows.reconfigures(later)).is_empty());
    }

    #[test]
    fn fr3_a_window_without_a_frame_asks_again_until_the_bound() {
        let start = Instant::now();
        let mut windows = TaskWindows::new();
        windows.watch_frames(DrawnFrames::new());
        windows.apply(&updated(5, "Settings"));
        windows.apply(&frames(5, 3));
        let retry = super::super::frame_requests::FRAME_RETRY;
        let asks: usize = (0..10u32)
            .map(|step| frame_asks(&windows.reconfigures(start + retry * step)).len())
            .sum();
        assert_eq!(asks, super::super::frame_requests::FRAME_ASKS as usize);
    }

    #[test]
    fn fr3_a_window_that_crashed_and_opened_again_asks_again() {
        let start = Instant::now();
        let drawn = DrawnFrames::new();
        let mut windows = TaskWindows::new();
        windows.watch_frames(drawn.clone());
        windows.apply(&updated(5, "Settings"));
        windows.apply(&frames(5, 3));
        windows.reconfigures(start);
        drawn.frame_drawn(5, (720, 1280));
        windows.reconfigures(start);
        windows.reopen(5);
        assert_eq!(frame_asks(&windows.reconfigures(start)), vec![5]);
    }

    #[test]
    fn fr3_a_closed_window_asks_for_nothing() {
        let start = Instant::now();
        let mut windows = TaskWindows::new();
        windows.watch_frames(DrawnFrames::new());
        windows.apply(&updated(5, "Settings"));
        windows.apply(&frames(5, 3));
        windows.user_closed(5);
        assert!(frame_asks(&windows.reconfigures(start)).is_empty());
    }

    #[test]
    fn fr4_the_flo_drag_ends_at_the_size_the_user_let_go_at() {
        // The trace of FLO (task 134) dragged to 677x987, 16:47:51.767 to 52.375.
        let live = |width, height| TaskRequest::Resize {
            task_id: 1,
            width,
            height,
            live: true,
        };
        let end = TaskRequest::Resize {
            task_id: 1,
            width: 677,
            height: 987,
            live: false,
        };
        let resizes = |changes: &[WindowChange]| {
            changes
                .iter()
                .any(|change| matches!(change, WindowChange::Resize { .. }))
        };
        let mut windows = TaskWindows::new();
        windows.apply(&updated(1, "FLO"));
        let now = Instant::now();
        assert_eq!(windows.window_dragging(1, true, now), vec![]);
        // 51.767: 670x977 asked, and drawn.
        assert_eq!(
            windows.window_resized(1, (670, 977), now),
            vec![live(670, 977)]
        );
        assert!(!resizes(
            &windows.apply(&TaskEvent::Updated(task(1, "FLO", 670, 977)))
        ));
        // 51.927 and 52.065: 676x986 and 677x987 asked; the app draws both.
        assert_eq!(
            windows.window_resized(1, (676, 986), now),
            vec![live(676, 986)]
        );
        assert_eq!(
            windows.window_resized(1, (677, 987), now),
            vec![live(677, 987)]
        );
        for (width, height) in [(676, 986), (677, 987)] {
            assert!(!resizes(
                &windows.apply(&TaskEvent::Updated(task(1, "FLO", width, height)))
            ));
        }
        // The user lets go: the task is reconfigured at the size it was let go at.
        let released = windows.window_dragging(1, false, now);
        assert_eq!(released, vec![end.clone()]);
        // 52.374: a late frame of 670x977 had the window report that size. Android is not
        // asked for it.
        assert_eq!(windows.window_resized(1, (670, 977), now), vec![]);
        // A late report of 670x977 does not resize the window either.
        assert!(!resizes(
            &windows.apply(&TaskEvent::Updated(task(1, "FLO", 670, 977)))
        ));
        assert_eq!(windows.task_size(1), Some((677, 987)));
        // Even had the echo been asked, the drag's end goes out last, with the released size.
        let mut queued = released;
        queued.push(live(670, 977));
        assert_eq!(crate::tasks::coalesce(queued), vec![end]);
        assert!(!resizes(
            &windows.tick(now + super::super::window_sizing::SETTLE * 2)
        ));
    }

    /// FLO on a 125% monitor (120 DPI, density 164) beside a 200% main one (density 262): the
    /// task it starts with, 1000 by 1600 pixels at the main monitor's density.
    fn flo(handles_density_change: bool) -> Task {
        let mut flo = task(1, "FLO", 1000, 1600);
        flo.density_dpi = 262;
        flo.handles_density_change = handles_density_change;
        flo
    }

    fn opened_size(changes: &[WindowChange]) -> Option<(u32, u32)> {
        changes.iter().find_map(|change| match change {
            WindowChange::Open { width, height, .. } => Some((*width, *height)),
            _ => None,
        })
    }

    #[test]
    fn fr4_a_window_opening_on_a_secondary_monitor_keeps_its_first_size() {
        let mut windows = TaskWindows::new();
        windows.set_opening_dpi("com.example.app1", Some(120));
        // The window waits: the task takes that monitor's density and its size there first.
        assert_eq!(windows.apply(&TaskEvent::Updated(flo(true))), vec![]);
        let requests = windows.reconfigures(Instant::now());
        let density_at = requests.iter().position(|request| {
            *request
                == TaskRequest::SetDensity {
                    task_id: 1,
                    density_dpi: 164,
                    forced: false,
                }
        });
        let size_at = requests.iter().position(|request| {
            *request
                == TaskRequest::Resize {
                    task_id: 1,
                    width: 626,
                    height: 1002,
                    live: false,
                }
        });
        assert!(
            matches!((density_at, size_at), (Some(d), Some(s)) if d < s),
            "{requests:?}"
        );
        // The size alone is not enough: the app would still draw at the main monitor's density.
        let mut resized = flo(true);
        resized.bounds.right = resized.bounds.left + 626;
        resized.bounds.bottom = resized.bounds.top + 1002;
        assert_eq!(windows.apply(&TaskEvent::Updated(resized.clone())), vec![]);
        // Both taken: the window opens at that size, the one it keeps.
        resized.density_dpi = 164;
        let changes = windows.apply(&TaskEvent::Updated(resized));
        assert_eq!(opened_size(&changes), Some((626, 1002)), "{changes:?}");
        // On that monitor the window is told no other size, and the task no other density.
        assert_eq!(windows.window_dpi(1, 120), (vec![], vec![]));
        let now = Instant::now();
        assert_eq!(windows.window_resized(1, (626, 1002), now), vec![]);
        assert!(!asks_for_density(&windows.reconfigures(now)));
        assert!(!windows
            .tick(now + SETTLE * 2)
            .iter()
            .any(|change| matches!(change, WindowChange::Resize { .. })));
    }

    #[test]
    fn fr4_a_system_scaled_window_opening_on_a_secondary_monitor_opens_at_its_scale() {
        let mut windows = TaskWindows::new();
        windows.set_opening_dpi("com.example.app1", Some(120));
        // A task that keeps its density opens at once, shown at that monitor's scale: the same
        // size to the eye as on the main monitor, and no density asked.
        let changes = windows.apply(&TaskEvent::Updated(flo(false)));
        assert_eq!(opened_size(&changes), Some((626, 1002)), "{changes:?}");
        assert!(changes.iter().any(|change| matches!(
            change,
            WindowChange::TaskSize { width: 1000, height: 1600, scale, .. } if *scale != (1, 1)
        )));
        assert!(!asks_for_density(&windows.reconfigures(Instant::now())));
        assert_eq!(windows.window_dpi(1, 120), (vec![], vec![]));
    }

    #[test]
    fn fr4_a_window_opening_on_the_main_monitor_opens_at_once_as_before() {
        let mut windows = TaskWindows::new();
        windows.set_opening_dpi("com.example.app1", Some(192));
        let changes = windows.apply(&TaskEvent::Updated(flo(true)));
        assert_eq!(opened_size(&changes), Some((1000, 1600)));
        assert!(!asks_for_density(&windows.reconfigures(Instant::now())));
        assert_eq!(windows.window_dpi(1, 192), (vec![], vec![]));
        // An app whose monitor is not known opens at its task's size, as in 1.0.
        let mut windows = TaskWindows::new();
        let changes = windows.apply(&TaskEvent::Updated(flo(true)));
        assert_eq!(opened_size(&changes), Some((1000, 1600)));
    }

    #[test]
    fn fr4_a_guest_that_does_not_take_the_opening_density_still_gets_a_window() {
        let mut windows = TaskWindows::new();
        windows.set_opening_dpi("com.example.app1", Some(120));
        windows.apply(&TaskEvent::Updated(flo(true)));
        let now = Instant::now();
        windows.reconfigures(now);
        // Nothing came within the wait: the window opens at the size the task has there.
        let changes = windows.tick(now + SETTLE);
        assert_eq!(opened_size(&changes), Some((626, 1002)), "{changes:?}");
        assert!(asks_for_density(&windows.reconfigures(now + SETTLE)));
    }

    /// Task windows whose app is set to `scaling`, opening on a 125% monitor (120 DPI).
    fn on_the_secondary(scaling: DpiScaling) -> TaskWindows {
        let mut windows = TaskWindows::new();
        windows.set_app_windows(&[AppWindowSettings {
            package_name: "com.example.app1".into(),
            dpi_scaling: scaling,
            ..AppWindowSettings::default()
        }]);
        windows.set_opening_dpi("com.example.app1", Some(120));
        windows
    }

    /// FLO's next task as Android starts it after its window closed at 577x815 on the 125%
    /// monitor: those bounds, at the main monitor's density.
    fn reopened_flo() -> Task {
        let mut flo = task(1, "FLO", 577, 815);
        flo.density_dpi = 262;
        flo.forced_density_available = true;
        flo
    }

    /// The window of `windows`' task 1, opened once the task took `density` and `size` as
    /// asked: the density first, then the size.
    fn reopen(
        windows: &mut TaskWindows,
        density: u32,
        size: (u32, u32),
        forced: bool,
    ) -> Vec<WindowChange> {
        let mut flo = reopened_flo();
        assert_eq!(windows.apply(&TaskEvent::Updated(flo.clone())), vec![]);
        let requests = windows.reconfigures(Instant::now());
        assert_eq!(
            requests
                .iter()
                .filter(|request| matches!(
                    request,
                    TaskRequest::SetDensity { .. } | TaskRequest::Resize { .. }
                ))
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                TaskRequest::SetDensity {
                    task_id: 1,
                    density_dpi: density,
                    forced,
                },
                TaskRequest::Resize {
                    task_id: 1,
                    width: size.0,
                    height: size.1,
                    live: false,
                },
            ]
        );
        flo.density_dpi = density;
        flo.bounds.right = flo.bounds.left + size.0 as i32;
        flo.bounds.bottom = flo.bounds.top + size.1 as i32;
        windows.apply(&TaskEvent::Updated(flo))
    }

    #[test]
    fn fr4_a_forced_window_reopens_on_a_lower_scale_monitor_at_the_size_it_closed_at() {
        // FLO, forced, closed at 577x815 on the 125% monitor, where its task drew at 164 dpi.
        // Read as pixels at 262 dpi, those bounds made each new window smaller by 164/262:
        // 577x815, then 361x510, then smaller again.
        let mut windows = on_the_secondary(DpiScaling::SystemForced);
        windows.set_closed_size(
            "com.example.app1",
            Some(ClosedSize {
                size: (577, 815),
                density: 164,
            }),
        );
        let changes = reopen(&mut windows, 164, (577, 815), true);
        assert_eq!(opened_size(&changes), Some((577, 815)), "{changes:?}");
        assert_eq!(windows.scale(1), (1, 1));
        // Closed again at that size: the same size is remembered, so it reopens the same way
        // however often it is closed.
        assert!(windows.user_closed(1).is_some());
        assert_eq!(
            windows.take_closed_sizes(),
            vec![(
                "com.example.app1".to_string(),
                ClosedSize {
                    size: (577, 815),
                    density: 164,
                }
            )]
        );
        assert_eq!(windows.take_closed_sizes(), vec![]);
        windows.apply(&TaskEvent::Removed { task_id: 1 });
        assert_eq!(windows.take_closed_sizes(), vec![], "noted once");
        let changes = reopen(&mut windows, 164, (577, 815), true);
        assert_eq!(opened_size(&changes), Some((577, 815)), "{changes:?}");
    }

    #[test]
    fn fr4_an_app_mode_window_reopens_on_a_lower_scale_monitor_at_the_size_it_closed_at() {
        let mut windows = on_the_secondary(DpiScaling::App);
        windows.set_closed_size(
            "com.example.app1",
            Some(ClosedSize {
                size: (577, 815),
                density: 164,
            }),
        );
        let changes = reopen(&mut windows, 164, (577, 815), false);
        assert_eq!(opened_size(&changes), Some((577, 815)), "{changes:?}");
        // A window whose app closed it is remembered too.
        windows.apply(&TaskEvent::Removed { task_id: 1 });
        assert_eq!(
            windows.take_closed_sizes(),
            vec![(
                "com.example.app1".to_string(),
                ClosedSize {
                    size: (577, 815),
                    density: 164,
                }
            )]
        );
        // Closed on the main monitor at 952x1318 (262 dpi) and opening on the 125% one: the
        // same size to the eye there.
        windows.set_closed_size(
            "com.example.app1",
            Some(ClosedSize {
                size: (952, 1318),
                density: 262,
            }),
        );
        let mut flo = reopened_flo();
        flo.bounds.right = flo.bounds.left + 952;
        flo.bounds.bottom = flo.bounds.top + 1318;
        windows.apply(&TaskEvent::Updated(flo));
        assert!(windows
            .reconfigures(Instant::now())
            .contains(&TaskRequest::Resize {
                task_id: 1,
                width: 596,
                height: 825,
                live: false,
            }));
    }

    #[test]
    fn fr4_a_window_reopening_on_the_main_monitor_opens_as_before() {
        // On the main monitor the task keeps the density it starts with: it opens at once, at
        // the size Android gives it, whatever was remembered.
        for closed in [
            ClosedSize {
                size: (952, 1318),
                density: 262,
            },
            ClosedSize {
                size: (577, 815),
                density: 164,
            },
        ] {
            let mut windows = TaskWindows::new();
            windows.set_app_windows(&[AppWindowSettings {
                package_name: "com.example.app1".into(),
                dpi_scaling: DpiScaling::SystemForced,
                ..AppWindowSettings::default()
            }]);
            windows.set_opening_dpi("com.example.app1", Some(192));
            windows.set_closed_size("com.example.app1", Some(closed));
            let mut flo = reopened_flo();
            flo.bounds.right = flo.bounds.left + 952;
            flo.bounds.bottom = flo.bounds.top + 1318;
            let changes = windows.apply(&TaskEvent::Updated(flo));
            assert_eq!(opened_size(&changes), Some((952, 1318)), "{changes:?}");
            assert!(!asks_for_density(&windows.reconfigures(Instant::now())));
        }
        // A task that keeps its density on the 125% monitor is shown scaled, as before.
        let mut windows = on_the_secondary(DpiScaling::System);
        windows.set_closed_size(
            "com.example.app1",
            Some(ClosedSize {
                size: (577, 815),
                density: 164,
            }),
        );
        let changes = windows.apply(&TaskEvent::Updated(flo(false)));
        assert_eq!(opened_size(&changes), Some((626, 1002)), "{changes:?}");
    }

    #[test]
    fn fr4_a_forced_window_takes_its_monitors_density_forced_before_it_opens() {
        // Its first report does not say yet that the guest can give a density without a
        // relaunch: the window still waits for the monitor's density, as an App mode one does,
        // and the density goes out forced, so the agent marks the task before it gives it.
        let mut windows = on_the_secondary(DpiScaling::SystemForced);
        let mut first = flo(false);
        first.forced_density_available = false;
        assert_eq!(windows.apply(&TaskEvent::Updated(first.clone())), vec![]);
        // The guest first hears the app lists the user's settings make (they come with the
        // first look after the settings are known), then the density, before the size.
        let requests = windows.reconfigures(Instant::now());
        let density_at = requests.iter().position(|request| {
            *request
                == TaskRequest::SetDensity {
                    task_id: 1,
                    density_dpi: 164,
                    forced: true,
                }
        });
        let size_at = requests.iter().position(|request| {
            matches!(
                request,
                TaskRequest::Resize {
                    task_id: 1,
                    live: false,
                    ..
                }
            )
        });
        assert!(
            matches!((density_at, size_at), (Some(d), Some(s)) if d < s),
            "{requests:?}"
        );
        assert!(
            !requests
                .iter()
                .any(|request| matches!(request, TaskRequest::SetDensity { forced: false, .. })),
            "{requests:?}"
        );
        let mut taken = first.clone();
        taken.forced_density_available = true;
        taken.density_dpi = 164;
        taken.bounds.right = taken.bounds.left + 626;
        taken.bounds.bottom = taken.bounds.top + 1002;
        let changes = windows.apply(&TaskEvent::Updated(taken));
        assert_eq!(opened_size(&changes), Some((626, 1002)), "{changes:?}");
        assert_eq!(windows.scale(1), (1, 1));

        // A guest that cannot mark the task gives it no density: the window opens after the
        // wait, scaled as a System one, and the app is never asked for a density unforced,
        // which would relaunch it.
        let mut windows = on_the_secondary(DpiScaling::SystemForced);
        windows.apply(&TaskEvent::Updated(first));
        let now = Instant::now();
        windows.reconfigures(now);
        let changes = windows.tick(now + SETTLE);
        assert!(opened_size(&changes).is_some(), "{changes:?}");
        assert!(!windows
            .reconfigures(now + SETTLE)
            .iter()
            .any(|request| matches!(request, TaskRequest::SetDensity { forced: false, .. })));
    }
}
