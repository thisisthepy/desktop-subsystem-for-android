//! Which app window host shows which task window (the shared core's), for Android's apps: the
//! package rule that says which names may name an app's window host, Android's own package,
//! and the window hosts kept for [`AppInfo`].

use crate::tasks::AppInfo;
use crate::APP_MODEL;

pub use dsx_window::compositor::window_hosts::*;

/// The package of Android's own screens, run by the system (uid 1000). Its name has one part,
/// unlike an app's.
pub const SYSTEM_PACKAGE: &str = "android";

/// The window hosts of Android's apps.
pub type WindowHosts = dsx_window::compositor::window_hosts::WindowHosts<AppInfo>;

/// What the platform must do for the window hosts of Android's apps.
pub type HostAction = dsx_window::compositor::window_hosts::HostAction<AppInfo>;

/// The package `--package` names in `args`: `None` when the argument is not there, and
/// `Some(None)` when it is and its value is no package name ([`is_valid_package`]), so a
/// bad name is refused rather than replaced by another way of finding the package.
pub fn package_argument(args: &[String]) -> Option<Option<String>> {
    dsx_window::compositor::window_hosts::package_argument(&APP_MODEL, args)
}

/// Whether `name` is an Android package name: two or more dot-separated parts, each an ASCII
/// letter followed by letters, digits and underscores, 255 bytes at most.
///
/// Android's own package, [`SYSTEM_PACKAGE`], is the one name of a single part: its screens
/// (the version easter egg, the chooser, a crash dialog in a task of its own) are tasks like
/// any app's, so they get a window host and a window too.
pub fn is_android_package(name: &str) -> bool {
    if name == SYSTEM_PACKAGE {
        return true;
    }
    let parts: Vec<&str> = name.split('.').collect();
    name.len() <= 255
        && parts.len() >= 2
        && parts.iter().all(|part| {
            part.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// Whether `name` is an Android package name ([`is_android_package`]) that may name an app's
/// files. Only such a name becomes a file name for an app's window host, so a name whose first
/// part Windows reserves for a device (`con`, `nul`, `com1` and the like) is refused too, on
/// every host.
pub fn is_valid_package(name: &str) -> bool {
    crate::APP_MODEL.is_valid_package(name)
}

/// What the window hosts keep of an Android app.
impl HostedApp for AppInfo {
    fn guest() -> &'static dsx_window::guest_model::GuestModel {
        &crate::GUEST_MODEL
    }

    fn set_caption_icon_png(&mut self, png: Vec<u8>) {
        self.caption_icon_png = png;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    use dsa_protocol::window_host::types::{envelope::Body, Attach};

    use crate::background::{MediaCommand, MediaSession, Playback};
    use crate::compositor::caption::{CaptionBand, CaptionTone};
    use crate::compositor::task_windows::WindowChange;
    use crate::compositor::window_mode::WindowMode;
    use crate::keys::{KeysOutcome, PressedKeys};
    use crate::tasks::{AppSettingsPage, Bounds, TaskRequest};

    #[test]
    fn fr7_the_package_argument_is_checked_and_a_bad_name_is_not_replaced() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(package_argument(&args(&[])), None);
        assert_eq!(
            package_argument(&args(&["--package", "org.example.notes"])),
            Some(Some("org.example.notes".into()))
        );
        assert_eq!(
            package_argument(&args(&["--package", "..\\evil"])),
            Some(None)
        );
        assert_eq!(package_argument(&args(&["--package"])), None);
    }

    fn open(task_id: i32, package: &str) -> WindowChange {
        WindowChange::Open {
            task_id,
            package_name: package.into(),
            title: format!("Task {task_id}"),
            width: 400,
            height: 300,
            focused: false,
        }
    }

    fn show(task_id: i32) -> ToHost {
        ToHost::Show {
            task_id,
            title: format!("Task {task_id}"),
            width: 400,
            height: 300,
            focused: false,
        }
    }

    const CLOCK: &str = "com.example.clock";
    const MAPS: &str = "com.example.maps";

    fn info(package: &str) -> AppInfo {
        AppInfo {
            package_name: package.into(),
            label: "App".into(),
            icon_png: Vec::new(),
            ..Default::default()
        }
    }

    /// The system menu a window host hears of when it attaches.
    fn menu(host: HostId, new_window: bool) -> HostAction {
        HostAction::Send {
            host,
            message: ToHost::AppMenu { new_window },
        }
    }

    /// Window hosts that know the name of every app the tests open.
    fn named_hosts(now: Instant) -> WindowHosts {
        let mut hosts = WindowHosts::new();
        hosts.app(&info(CLOCK), now);
        hosts.app(&info(MAPS), now);
        hosts
    }

    #[test]
    fn fr44_dsa_key_is_answered_by_the_window_host_or_as_no_window() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        let keys = |task_id, press_id| WindowChange::Keys {
            task_id,
            key_codes: vec![crate::keys::keycode::SPACE],
            down: true,
            press_id,
        };
        let no_window = |press_id| TaskRequest::AnswerKeys {
            press_id,
            outcome: KeysOutcome::NoWindow,
        };
        // No window host shows task 9.
        assert!(hosts.change(&keys(9, 1), now).is_empty());
        assert_eq!(hosts.take_key_answers(), vec![no_window(1)]);
        // The window host of task 1 is given the press, and its answer is taken off.
        hosts.change(&open(1, CLOCK), now);
        let host = HostId(1);
        hosts.attached(host, CLOCK, false, now);
        let sent = hosts.change(&keys(1, 2), now);
        assert!(sent.iter().any(|action| matches!(
            action,
            HostAction::Send {
                message: ToHost::Keys { press_id: 2, .. },
                ..
            }
        )));
        let answer = FromHost::KeysAnswered {
            task_id: 1,
            press_id: 2,
            outcome: KeysOutcome::EditorOpen,
        };
        assert_eq!(hosts.from_host(host, answer.clone()), Some(answer));
        assert!(hosts.take_key_answers().is_empty());
        // A press its window host never answers, because it went away, is answered no window.
        hosts.change(&keys(1, 3), now);
        assert!(hosts.take_key_answers().is_empty(), "it may still answer");
        hosts.detached(host);
        assert_eq!(hosts.take_key_answers(), vec![no_window(3)]);
    }

    #[test]
    fn fr3_each_app_gets_its_own_window_host() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        let clock = AppInfo {
            package_name: CLOCK.into(),
            label: "Clock".into(),
            icon_png: vec![1],
            ..Default::default()
        };
        assert!(hosts.app(&clock, now).is_empty());
        assert_eq!(
            hosts.change(&open(1, CLOCK), now),
            vec![HostAction::Start {
                package: CLOCK.into(),
                app: Some(Box::new(clock))
            }]
        );
        // An app whose name is not known yet waits for it.
        assert!(hosts.change(&open(2, MAPS), now).is_empty());
        assert_eq!(
            hosts.app(&info(MAPS), now),
            vec![HostAction::Start {
                package: MAPS.into(),
                app: Some(Box::new(info(MAPS)))
            }]
        );
        // A second task of the same app goes to the same window host.
        assert!(hosts.change(&open(3, CLOCK), now).is_empty());
    }

    #[test]
    fn fr3_a_window_host_waits_for_its_apps_name_before_it_starts() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        // The task arrived before the app's name: nothing starts yet.
        assert!(hosts.change(&open(1, CLOCK), now).is_empty());
        assert_eq!(
            hosts.tick(now + APP_INFO_WAIT / 2),
            (Vec::new(), Vec::new())
        );
        // The name arrives in time: the window host starts with it, once.
        assert_eq!(
            hosts.app(&info(CLOCK), now + APP_INFO_WAIT / 2),
            vec![HostAction::Start {
                package: CLOCK.into(),
                app: Some(Box::new(info(CLOCK)))
            }]
        );
        assert!(hosts.app(&info(CLOCK), now + APP_INFO_WAIT).is_empty());
        let (_, actions) = hosts.tick(now + APP_INFO_WAIT * 2);
        assert!(actions.is_empty());
        // The window waits for the window host, as any window does.
        assert_eq!(
            hosts.attached(HostId(1), CLOCK, false, now),
            vec![
                menu(HostId(1), false),
                HostAction::Send {
                    host: HostId(1),
                    message: show(1)
                }
            ]
        );
    }

    #[test]
    fn fr3_a_window_host_whose_apps_name_never_comes_starts_without_it() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        assert!(hosts.change(&open(1, MAPS), now).is_empty());
        let (failed, actions) = hosts.tick(now + APP_INFO_WAIT);
        assert!(failed.is_empty());
        assert_eq!(
            actions,
            vec![HostAction::Start {
                package: MAPS.into(),
                app: None
            }]
        );
        // The time to connect counts from the start, not from the wait.
        let (failed, _) = hosts.tick(now + START_TIMEOUT);
        assert!(failed.is_empty());
        let (failed, _) = hosts.tick(now + APP_INFO_WAIT + START_TIMEOUT);
        assert_eq!(failed, vec![(MAPS.to_string(), vec![1])]);
    }

    #[test]
    fn nfr3_a_window_host_on_its_way_is_due_once_per_wait_and_never_after() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        assert_eq!(hosts.next_due(), None, "no window host, nothing waits");
        hosts.change(&open(1, MAPS), now);
        assert_eq!(hosts.next_due(), Some(now + APP_INFO_WAIT));
        hosts.tick(now + APP_INFO_WAIT);
        assert_eq!(hosts.next_due(), Some(now + APP_INFO_WAIT + START_TIMEOUT));
        hosts.tick(now + APP_INFO_WAIT + START_TIMEOUT);
        assert_eq!(hosts.next_due(), None, "given up, nothing waits");
    }

    #[test]
    fn fr3_a_window_closed_while_its_host_waits_for_a_name_starts_nothing() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        hosts.change(&open(1, CLOCK), now);
        assert!(hosts
            .change(&WindowChange::Close { task_id: 1 }, now)
            .is_empty());
        assert!(hosts.app(&info(CLOCK), now).is_empty());
        assert_eq!(hosts.tick(now + APP_INFO_WAIT), (Vec::new(), Vec::new()));
    }

    #[test]
    fn fr3_windows_wait_for_their_window_host_to_connect() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        hosts.change(&open(1, CLOCK), now);
        hosts.change(
            &WindowChange::Retitle {
                task_id: 1,
                title: "Alarm".into(),
            },
            now,
        );
        assert_eq!(hosts.host_of(1), None);
        let host = HostId(7);
        assert_eq!(
            hosts.attached(host, CLOCK, false, now),
            vec![
                menu(host, false),
                HostAction::Send {
                    host,
                    message: show(1)
                },
                HostAction::Send {
                    host,
                    message: ToHost::Retitle {
                        task_id: 1,
                        title: "Alarm".into()
                    }
                },
            ]
        );
        assert_eq!(hosts.host_of(1), Some(host));
        assert_eq!(
            hosts.change(&open(2, CLOCK), now),
            vec![HostAction::Send {
                host,
                message: show(2)
            }]
        );
        assert_eq!(hosts.tasks_of(host), vec![1, 2]);
    }

    #[test]
    fn fr3_a_window_host_ends_with_its_apps_last_window() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        hosts.change(&open(1, CLOCK), now);
        hosts.change(&open(2, CLOCK), now);
        let host = HostId(1);
        hosts.attached(host, CLOCK, false, now);
        assert_eq!(
            hosts.change(&WindowChange::Close { task_id: 1 }, now),
            vec![HostAction::Send {
                host,
                message: ToHost::Close { task_id: 1 }
            }]
        );
        let last = hosts.change(&WindowChange::Close { task_id: 2 }, now);
        assert_eq!(
            last[0],
            HostAction::Send {
                host,
                message: ToHost::Close { task_id: 2 }
            }
        );
        assert!(matches!(last[1], HostAction::Disconnect { host: h, .. } if h == host));
        // The app's next window starts a new window host.
        assert!(matches!(
            hosts.change(&open(3, CLOCK), now)[..],
            [HostAction::Start { .. }]
        ));
    }

    #[test]
    fn fr3_a_window_closed_before_its_host_connects_is_never_shown() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        hosts.change(&open(1, CLOCK), now);
        hosts.change(&WindowChange::Close { task_id: 1 }, now);
        let actions = hosts.attached(HostId(1), CLOCK, false, now);
        assert!(matches!(actions[..], [HostAction::Disconnect { .. }]));
    }

    #[test]
    fn fr3_ending_a_window_host_closes_its_windows() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        hosts.change(&open(1, CLOCK), now);
        hosts.change(&open(2, CLOCK), now);
        hosts.change(&open(3, MAPS), now);
        hosts.attached(HostId(1), CLOCK, false, now);
        hosts.attached(HostId(2), MAPS, false, now);
        assert_eq!(hosts.detached(HostId(1)), vec![1, 2]);
        assert_eq!(hosts.host_of(1), None);
        assert_eq!(hosts.host_of(3), Some(HostId(2)));
        assert!(hosts.detached(HostId(1)).is_empty());
    }

    #[test]
    fn fr3_a_window_host_reports_only_on_its_own_windows() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        hosts.change(&open(1, CLOCK), now);
        hosts.change(&open(2, MAPS), now);
        hosts.attached(HostId(1), CLOCK, false, now);
        hosts.attached(HostId(2), MAPS, false, now);
        let closed = FromHost::Closed { task_id: 1 };
        assert_eq!(hosts.from_host(HostId(1), closed.clone()), Some(closed));
        assert_eq!(
            hosts.from_host(HostId(1), FromHost::Closed { task_id: 2 }),
            None
        );
    }

    #[test]
    fn fr7_a_window_host_the_user_starts_launches_its_app() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        let host = HostId(4);
        assert_eq!(
            hosts.attached(host, CLOCK, true, now),
            vec![
                menu(host, false),
                HostAction::Launch {
                    package: CLOCK.into(),
                    shortcut: None,
                }
            ]
        );
        // The app's task arrives and its window goes to the waiting window host.
        assert_eq!(
            hosts.change(&open(1, CLOCK), now),
            vec![HostAction::Send {
                host,
                message: show(1)
            }]
        );
        // A second start while it runs asks for the app again and ends the newcomer.
        let second = hosts.attached(HostId(5), CLOCK, true, now);
        assert_eq!(
            second[0],
            HostAction::Launch {
                package: CLOCK.into(),
                shortcut: None,
            }
        );
        assert!(matches!(
            second[1],
            HostAction::Disconnect {
                host: HostId(5),
                ..
            }
        ));
    }

    #[test]
    fn fr22_the_system_menu_carries_the_android_window_menu() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        let several = AppInfo {
            multiple_windows: true,
            ..info(CLOCK)
        };
        hosts.app(&several, now);
        hosts.app(&info(MAPS), now);
        hosts.change(&open(1, CLOCK), now);
        hosts.change(&open(2, MAPS), now);
        // Each window host hears first whether its app's windows offer New window.
        assert_eq!(
            hosts.attached(HostId(1), CLOCK, false, now)[0],
            menu(HostId(1), true)
        );
        assert_eq!(
            hosts.attached(HostId(2), MAPS, false, now)[0],
            menu(HostId(2), false)
        );
        // An app that changes says so again; the same answer says nothing.
        assert!(hosts.app(&several, now).is_empty());
        assert_eq!(hosts.app(&info(CLOCK), now), vec![menu(HostId(1), false)]);
        assert_eq!(hosts.app(&several, now), vec![menu(HostId(1), true)]);
        assert!(hosts.app(&info(MAPS), now).is_empty());

        // Each choice becomes what the window manager does for the window's app.
        assert_eq!(
            hosts.menu_chosen(1, MenuAction::NewWindow),
            Some(MenuWork::Request(TaskRequest::NewWindow {
                package_name: CLOCK.into()
            }))
        );
        // New window of an app that takes one window is never offered, so it does nothing.
        assert_eq!(hosts.menu_chosen(2, MenuAction::NewWindow), None);
        assert_eq!(
            hosts.menu_chosen(2, MenuAction::AspectRatio),
            Some(MenuWork::Request(TaskRequest::OpenAppSettings {
                package_name: MAPS.into(),
                page: AppSettingsPage::AspectRatio
            }))
        );
        assert_eq!(
            hosts.menu_chosen(2, MenuAction::OpenByDefault),
            Some(MenuWork::Request(TaskRequest::OpenAppSettings {
                package_name: MAPS.into(),
                page: AppSettingsPage::OpenByDefault
            }))
        );
        assert_eq!(
            hosts.menu_chosen(1, MenuAction::AppInfo),
            Some(MenuWork::AppPage {
                package: CLOCK.into()
            })
        );
        // A window it does not know chooses nothing.
        assert_eq!(hosts.menu_chosen(9, MenuAction::AppInfo), None);
        // A choice is a report like any other: only the window's own window host makes it.
        let chosen = FromHost::MenuChosen {
            task_id: 1,
            action: MenuAction::AppInfo,
        };
        assert_eq!(
            hosts.from_host(HostId(1), chosen.clone()),
            Some(chosen.clone())
        );
        assert_eq!(hosts.from_host(HostId(2), chosen), None);
    }

    #[test]
    fn fr22_a_menu_item_this_build_does_not_know_is_no_choice() {
        use dsa_protocol::window_host::types::MenuChosen;
        assert_eq!(
            report_from_wire(&Body::MenuChosen(MenuChosen {
                task_id: 1,
                action: 0
            })),
            None
        );
        assert_eq!(
            report_from_wire(&Body::MenuChosen(MenuChosen {
                task_id: 1,
                action: 99
            })),
            None
        );
    }

    #[test]
    fn fr7_a_window_host_whose_app_shows_no_window_ends() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        hosts.attached(HostId(4), CLOCK, true, now);
        let (_, actions) = hosts.tick(now + LAUNCH_TIMEOUT / 2);
        assert!(actions.is_empty());
        let (_, actions) = hosts.tick(now + LAUNCH_TIMEOUT);
        assert!(matches!(
            actions[..],
            [HostAction::Disconnect {
                host: HostId(4),
                ..
            }]
        ));
    }

    #[test]
    fn fr7_opening_an_app_again_opens_the_window_its_program_could_not_start() {
        // The app was opened right after its install; its window program could not be made,
        // so its task goes on in Android with no window.
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        assert!(matches!(
            hosts.change(&open(1, CLOCK), now)[..],
            [HostAction::Start { .. }]
        ));
        assert_eq!(hosts.start_failed(CLOCK), vec![1]);
        // Another app's launch opens nothing of it.
        assert!(hosts.launched(MAPS).is_empty());
        // `dsa launch` or the APK Installer's Open: the window opens again, not only the task
        // brought forward in Android.
        assert_eq!(
            hosts.launched(CLOCK),
            vec![HostAction::Reopen { window: 1 }]
        );
        // Its shortcut or Start menu entry: the window host the user started gets it.
        let host = HostId(4);
        let attached = hosts.attached(host, CLOCK, true, now);
        assert_eq!(
            attached.last(),
            Some(&HostAction::Reopen { window: 1 }),
            "{attached:?}"
        );
        assert!(attached.contains(&HostAction::Launch {
            package: CLOCK.into(),
            shortcut: None,
        }));
        // The window manager opens it again, and it goes to that window host.
        assert_eq!(
            hosts.change(&open(1, CLOCK), now),
            vec![HostAction::Send {
                host,
                message: show(1)
            }]
        );
        // It has a window now: the next launch opens nothing more.
        assert!(hosts.launched(CLOCK).is_empty());
    }

    #[test]
    fn fr7_a_window_that_never_showed_is_not_opened_again_once_its_task_ends() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        hosts.change(&open(1, CLOCK), now);
        let (failed, _) = hosts.tick(now + START_TIMEOUT);
        assert_eq!(failed, vec![(CLOCK.to_string(), vec![1])]);
        // A window host that never connected leaves its window to open with the next launch.
        assert_eq!(
            hosts.launched(CLOCK),
            vec![HostAction::Reopen { window: 1 }]
        );
        assert!(hosts
            .change(&WindowChange::Close { task_id: 1 }, now)
            .is_empty());
        assert!(hosts.launched(CLOCK).is_empty());
        // A window host the user starts then only asks for the app.
        assert!(!hosts
            .attached(HostId(4), CLOCK, true, now)
            .iter()
            .any(|action| matches!(action, HostAction::Reopen { .. })));
    }

    #[test]
    fn nfr5_a_window_host_that_never_connects_is_given_up_and_tried_again() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        hosts.change(&open(1, CLOCK), now);
        let (failed, _) = hosts.tick(now + START_TIMEOUT);
        assert_eq!(failed, vec![(CLOCK.to_string(), vec![1])]);
        assert!(matches!(
            hosts.change(&open(2, CLOCK), now + START_TIMEOUT)[..],
            [HostAction::Start { .. }]
        ));
        assert_eq!(hosts.start_failed(CLOCK), vec![2]);
    }

    #[test]
    fn fr3_androids_own_package_starts_a_window_host_under_its_name() {
        // Task 144 on build 1.0.1-dev.12, the version easter egg: the guest names the app
        // "Android 시스템" before the task, and the window host starts with that name.
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        assert!(is_valid_package(SYSTEM_PACKAGE));
        let mut system = info(SYSTEM_PACKAGE);
        system.label = "Android 시스템".into();
        hosts.app(&system, now);
        let actions = hosts.change(&open(144, SYSTEM_PACKAGE), now);
        match &actions[..] {
            [HostAction::Start {
                package,
                app: Some(app),
            }] => {
                assert_eq!(package, SYSTEM_PACKAGE);
                assert_eq!(app.label, "Android 시스템");
            }
            other => panic!("expected the window host to start, got {other:?}"),
        }
    }

    #[test]
    fn nfr5_a_window_host_cannot_name_a_package_that_is_not_one() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        for bad in [
            "",
            "..\\evil",
            "a..b",
            "com.example/x",
            "C:\\x",
            "settings",
            "con.example",
            "COM1.x",
            "1password.app",
        ] {
            assert!(!is_valid_package(bad), "{bad}");
            assert!(matches!(
                hosts.attached(HostId(1), bad, true, now)[..],
                [HostAction::Disconnect { .. }]
            ));
            assert!(hosts.change(&open(1, bad), now).is_empty());
        }
        assert!(is_valid_package("com.android.settings"));
        assert!(is_valid_package("org.example_2.app"));
        assert!(is_valid_package("com.example.app1"));
    }

    #[test]
    fn fr3_window_messages_survive_the_wire() {
        for message in [
            show(1),
            ToHost::Retitle {
                task_id: 2,
                title: "Alarm".into(),
            },
            ToHost::Resize {
                task_id: 3,
                width: 10,
                height: 20,
            },
            ToHost::Turn {
                task_id: 3,
                width: 20,
                height: 10,
            },
            ToHost::Close { task_id: 4 },
            ToHost::Mode {
                task_id: 0x4000_0001,
                mode: WindowMode::Overlay,
                resizable: false,
                top_edge_reveal: false,
            },
            ToHost::Mode {
                task_id: 5,
                mode: WindowMode::Fullscreen,
                resizable: true,
                top_edge_reveal: true,
            },
            ToHost::Overlay {
                task_id: 0x4000_0001,
                left: 158,
                top: -82,
                display: (3840, 3840),
                focusable: true,
                touchable: false,
                owner_task_id: 7,
            },
            ToHost::TaskSize {
                task_id: 5,
                width: 600,
                height: 400,
                max: Some((1920, 1080)),
                min: Some((700, 500)),
                scale: (1, 1),
            },
            ToHost::TaskSize {
                task_id: 6,
                width: 600,
                height: 400,
                max: None,
                min: None,
                scale: (3, 2),
            },
            ToHost::ImeCursor {
                task_id: 7,
                cursor: crate::ime::ImeCursor {
                    left: 12,
                    top: 30,
                    right: 14,
                    bottom: 60,
                },
            },
            ToHost::ImeEditor {
                task_id: 7,
                editor: crate::ime::ImeEditor {
                    kind: crate::ime::InputKind::Email,
                    text: "\u{d55c}a\u{1f600}".into(),
                    text_start: 40,
                    selection: (44, 41),
                    composition: Some((40, 41)),
                },
            },
            ToHost::ImeEditor {
                task_id: 7,
                editor: crate::ime::ImeEditor::none(),
            },
            ToHost::CaptionTone {
                task_id: 8,
                tone: Some(CaptionTone::LightGlyphs),
            },
            ToHost::CaptionTone {
                task_id: 9,
                tone: None,
            },
            ToHost::CaptionTone {
                task_id: 9,
                tone: Some(CaptionTone::DarkGlyphs),
            },
            ToHost::CaptionMode {
                task_id: 10,
                app_drawn: true,
                interactive: vec![Bounds {
                    left: 48,
                    top: 0,
                    right: 600,
                    bottom: 31,
                }],
                below: false,
                forced: false,
            },
            ToHost::CaptionMode {
                task_id: 10,
                app_drawn: false,
                interactive: Vec::new(),
                below: false,
                forced: false,
            },
            ToHost::CaptionMode {
                task_id: 12,
                app_drawn: false,
                interactive: Vec::new(),
                below: true,
                forced: false,
            },
            ToHost::CaptionMode {
                task_id: 13,
                app_drawn: true,
                interactive: Vec::new(),
                below: false,
                forced: true,
            },
            ToHost::CaptionBack {
                task_id: 11,
                back: true,
            },
            ToHost::AppColor {
                task_id: 11,
                color: 0xFF6750A4,
            },
            ToHost::PointerCapture {
                task_id: 11,
                captured: true,
            },
            ToHost::PointerCapture {
                task_id: 11,
                captured: false,
            },
            ToHost::Keys {
                task_id: 11,
                key_codes: vec![crate::keys::keycode::CTRL_LEFT, crate::keys::keycode::A],
                down: true,
                press_id: 9,
            },
            ToHost::ShownTask {
                task_id: 12,
                shown_task_id: 31,
            },
            ToHost::AppMenu { new_window: true },
            ToHost::AppMenu { new_window: false },
            ToHost::AppIcon {
                icon_png: vec![0x89, b'P', b'N', b'G'],
                caption_icon_png: vec![1, 2],
            },
            ToHost::AppIcon {
                icon_png: vec![3],
                caption_icon_png: Vec::new(),
            },
        ] {
            assert_eq!(to_host_from_wire(&to_wire(&message)), Some(message));
        }
        for report in [
            FromHost::Closed { task_id: 1 },
            FromHost::Resized {
                task_id: 2,
                width: 3,
                height: 4,
            },
            FromHost::Dpi {
                task_id: 5,
                dpi: 192,
            },
            FromHost::Focus {
                task_id: 6,
                focused: true,
            },
            FromHost::Dragging {
                task_id: 7,
                dragging: true,
            },
            FromHost::Shown {
                task_id: 8,
                shown: false,
            },
            FromHost::Held {
                task_id: 8,
                held: true,
            },
            FromHost::Held {
                task_id: 8,
                held: false,
            },
            FromHost::Room {
                task_id: 8,
                width: 2544,
                height: 1352,
            },
            FromHost::Caption {
                task_id: 9,
                band: CaptionBand {
                    height: 62,
                    start_width: 80,
                    end_width: 276,
                    app_drawn_height: 69,
                },
            },
            FromHost::MenuChosen {
                task_id: 10,
                action: MenuAction::NewWindow,
            },
            FromHost::MenuChosen {
                task_id: 11,
                action: MenuAction::AspectRatio,
            },
            FromHost::MenuChosen {
                task_id: 12,
                action: MenuAction::OpenByDefault,
            },
            FromHost::MenuChosen {
                task_id: 13,
                action: MenuAction::AppInfo,
            },
            FromHost::KeysAnswered {
                task_id: 14,
                press_id: 3,
                outcome: KeysOutcome::Pressed(PressedKeys {
                    mapped: 1,
                    key_events: 2,
                }),
            },
            FromHost::KeysAnswered {
                task_id: 14,
                press_id: 4,
                outcome: KeysOutcome::EditorOpen,
            },
            FromHost::KeysAnswered {
                task_id: 14,
                press_id: 5,
                outcome: KeysOutcome::NoWindow,
            },
        ] {
            assert_eq!(report_from_wire(&report_to_wire(&report)), Some(report));
        }
    }

    #[test]
    fn fr3_a_window_host_attaches_after_the_handshake() {
        use dsa_transport::{memory, Connector, Listener};
        let (mut listener, mut connector) = memory::pair();
        let mut host_end = connector.connect(Duration::from_secs(5)).unwrap();
        let mut manager_end = listener.accept(Some(Duration::from_secs(5))).unwrap();
        let manager = std::thread::spawn(move || {
            let attach =
                accept_window_host(&mut *manager_end, "wm", Duration::from_secs(5)).unwrap();
            answer_attached(&mut *manager_end, Some([1, 2, 3, 4, 5, 6, 7, 8])).unwrap();
            attach
        });
        let luid = connect_window_host(
            &mut *host_end,
            "host",
            Attach {
                package_name: CLOCK.into(),
                process_id: 42,
                launch: true,
                shortcut_id: String::new(),
            },
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(luid, Some([1, 2, 3, 4, 5, 6, 7, 8]));
        let attach = manager.join().unwrap();
        assert_eq!(attach.package_name, CLOCK);
        assert_eq!(attach.process_id, 42);
        assert!(attach.launch);
    }

    fn drawn(package: &str, icon: u8, caption: u8) -> AppInfo {
        AppInfo {
            icon_png: vec![icon],
            caption_icon_png: vec![caption],
            ..info(package)
        }
    }

    fn icon_sent(host: HostId, icon: u8, caption: u8) -> HostAction {
        HostAction::Send {
            host,
            message: ToHost::AppIcon {
                icon_png: vec![icon],
                caption_icon_png: vec![caption],
            },
        }
    }

    #[test]
    fn fr7_an_open_window_hears_of_its_apps_new_icon_at_once() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        hosts.app(&drawn(CLOCK, 1, 1), now);
        hosts.change(&open(1, CLOCK), now);
        // The program was made with the icon it shows, so nothing is sent with the windows.
        assert_eq!(
            hosts.attached(HostId(1), CLOCK, false, now),
            vec![
                menu(HostId(1), false),
                HostAction::Send {
                    host: HostId(1),
                    message: show(1)
                }
            ]
        );
        // The same icon again changes nothing; a new one reaches the running window host.
        assert!(hosts.app(&drawn(CLOCK, 1, 1), now).is_empty());
        assert_eq!(
            hosts.app(&drawn(CLOCK, 2, 3), now),
            vec![icon_sent(HostId(1), 2, 3)]
        );
        assert!(hosts.app(&drawn(CLOCK, 2, 3), now).is_empty());
        // An icon the guest could not draw leaves the one the windows show.
        assert!(hosts.app(&info(CLOCK), now).is_empty());
        assert!(hosts.app(&drawn(CLOCK, 2, 3), now).is_empty());
    }

    #[test]
    fn fr7_a_window_host_started_without_its_icon_gets_it_when_it_attaches() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        // The guest could not draw the icon yet when the program was made.
        hosts.app(&info(CLOCK), now);
        assert!(matches!(
            hosts.change(&open(1, CLOCK), now).as_slice(),
            [HostAction::Start { .. }]
        ));
        // It could before the window host connected.
        assert!(hosts.app(&drawn(CLOCK, 4, 5), now).is_empty());
        assert_eq!(
            hosts.attached(HostId(1), CLOCK, false, now),
            vec![
                menu(HostId(1), false),
                icon_sent(HostId(1), 4, 5),
                HostAction::Send {
                    host: HostId(1),
                    message: show(1)
                }
            ]
        );
        // Told once.
        assert!(hosts.app(&drawn(CLOCK, 4, 5), now).is_empty());
    }

    #[test]
    fn fr7_a_window_host_started_from_a_shortcut_starts_the_shortcut() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        let shortcut = |id: &str| HostAction::Launch {
            package: CLOCK.into(),
            shortcut: Some(id.into()),
        };
        // Not running yet: the shortcut is started, and its task opens in this window host.
        let first = hosts.attached_for(HostId(1), CLOCK, true, Some("new-alarm"), now);
        assert_eq!(first.last(), Some(&shortcut("new-alarm")));
        // Running already: a second start from another shortcut asks for that shortcut.
        hosts.change(&open(1, CLOCK), now);
        let second = hosts.attached_for(HostId(2), CLOCK, true, Some("timer"), now);
        assert_eq!(second[0], shortcut("timer"));
        // An ID no command line could carry starts the app instead.
        let third = hosts.attached_for(HostId(3), CLOCK, true, Some("bad\nid"), now);
        assert_eq!(
            third[0],
            HostAction::Launch {
                package: CLOCK.into(),
                shortcut: None,
            }
        );
    }

    #[test]
    fn fr7_a_window_host_the_user_started_shows_the_apps_latest_icon() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        hosts.app(&drawn(CLOCK, 6, 7), now);
        assert_eq!(
            hosts.attached(HostId(1), CLOCK, true, now),
            vec![
                menu(HostId(1), false),
                icon_sent(HostId(1), 6, 7),
                HostAction::Launch {
                    package: CLOCK.into(),
                    shortcut: None,
                }
            ]
        );
    }

    #[test]
    fn fr22_a_running_copy_that_cannot_be_remade_still_shows_the_foreground_it_was_sent() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        hosts.app(&drawn(CLOCK, 1, 2), now);
        assert!(matches!(
            hosts.change(&open(1, CLOCK), now).as_slice(),
            [HostAction::Start { .. }]
        ));
        // Its program runs already, so it starts with the icon it was made with before.
        hosts.started_with_older_icon(CLOCK);
        assert_eq!(
            hosts.attached(HostId(1), CLOCK, false, now),
            vec![
                menu(HostId(1), false),
                icon_sent(HostId(1), 1, 2),
                HostAction::Send {
                    host: HostId(1),
                    message: show(1)
                }
            ]
        );
        // Told once.
        assert!(hosts.app(&drawn(CLOCK, 1, 2), now).is_empty());
    }

    #[test]
    fn fr22_the_same_icon_without_its_foreground_never_takes_the_foreground_away() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        hosts.app(&drawn(CLOCK, 1, 2), now);
        hosts.change(&open(1, CLOCK), now);
        hosts.attached(HostId(1), CLOCK, false, now);
        let bare = AppInfo {
            caption_icon_png: Vec::new(),
            ..drawn(CLOCK, 1, 0)
        };
        // The running window keeps the foreground it shows, and the next program made for
        // the app is made with it.
        assert!(hosts.app(&bare, now).is_empty());
        assert_eq!(hosts.app_info(CLOCK).unwrap().caption_icon_png, vec![2]);
    }

    #[test]
    fn fr22_a_changed_app_icon_replaces_both_icons() {
        let now = Instant::now();
        let mut hosts = WindowHosts::new();
        hosts.app(&drawn(CLOCK, 1, 2), now);
        hosts.change(&open(1, CLOCK), now);
        hosts.attached(HostId(1), CLOCK, false, now);
        let updated = AppInfo {
            caption_icon_png: Vec::new(),
            ..drawn(CLOCK, 3, 0)
        };
        assert_eq!(
            hosts.app(&updated, now),
            vec![HostAction::Send {
                host: HostId(1),
                message: ToHost::AppIcon {
                    icon_png: vec![3],
                    caption_icon_png: Vec::new(),
                },
            }]
        );
        assert!(hosts.app_info(CLOCK).unwrap().caption_icon_png.is_empty());
    }

    #[test]
    fn fr7_an_empty_icon_on_the_wire_is_not_shown() {
        let empty = Body::AppIcon(dsa_protocol::window_host::types::AppIcon {
            icon_png: Vec::new(),
            caption_icon_png: vec![1],
        });
        assert_eq!(to_host_from_wire(&empty), None);
    }

    fn session(playback: Playback, previous: bool, next: bool) -> MediaSession {
        MediaSession {
            package_name: CLOCK.into(),
            app_label: "Clock".into(),
            playback,
            can_play: true,
            can_pause: true,
            can_previous: previous,
            can_next: next,
            ..Default::default()
        }
    }

    fn media_sent(host: HostId, media: Option<MediaButtons>) -> HostAction {
        HostAction::Send {
            host,
            message: ToHost::AppMedia { media },
        }
    }

    #[test]
    fn fr24_the_taskbar_preview_has_media_buttons() {
        let now = Instant::now();
        let mut hosts = named_hosts(now);
        let playing = MediaButtons::of(&session(Playback::Playing, true, false));
        assert_eq!(
            playing,
            MediaButtons {
                playing: true,
                previous: true,
                play: true,
                pause: true,
                next: false,
            }
        );
        // A session that arrives before the app's window host attaches waits for it.
        assert!(hosts.media(CLOCK, Some(playing)).is_empty());
        hosts.change(&open(1, CLOCK), now);
        let attached = hosts.attached(HostId(1), CLOCK, false, now);
        assert_eq!(
            attached,
            vec![
                menu(HostId(1), false),
                media_sent(HostId(1), Some(playing)),
                HostAction::Send {
                    host: HostId(1),
                    message: show(1)
                },
            ]
        );
        // The same state again tells nobody; a change of playback state does.
        assert!(hosts.media(CLOCK, Some(playing)).is_empty());
        let paused = MediaButtons::of(&session(Playback::Paused, true, true));
        assert_eq!(
            hosts.media(CLOCK, Some(paused)),
            vec![media_sent(HostId(1), Some(paused))]
        );
        // A click on the middle button sends what it shows: play while paused.
        assert_eq!(
            hosts.media_pressed(1, MediaButton::Play),
            Some((CLOCK.to_string(), MediaCommand::Play))
        );
        assert_eq!(hosts.media_pressed(1, MediaButton::Pause), None);
        assert_eq!(
            hosts.media_pressed(1, MediaButton::Next),
            Some((CLOCK.to_string(), MediaCommand::Next))
        );
        assert_eq!(
            hosts.media_pressed(1, MediaButton::Previous),
            Some((CLOCK.to_string(), MediaCommand::Previous))
        );
        // A button the session does not allow, or a window that is not known, sends nothing.
        hosts.media(CLOCK, Some(playing));
        assert_eq!(hosts.media_pressed(1, MediaButton::Next), None);
        assert_eq!(
            hosts.media_pressed(1, MediaButton::Pause),
            Some((CLOCK.to_string(), MediaCommand::Pause))
        );
        assert_eq!(hosts.media_pressed(9, MediaButton::Pause), None);
        // The session's end hides the buttons, and a click after it sends nothing.
        assert_eq!(hosts.media(CLOCK, None), vec![media_sent(HostId(1), None)]);
        assert!(hosts.media(CLOCK, None).is_empty());
        assert_eq!(hosts.media_pressed(1, MediaButton::Pause), None);
        // Another app's session never reaches this app's window host.
        assert!(hosts.media(MAPS, Some(playing)).is_empty());
    }

    #[test]
    fn fr24_the_media_buttons_survive_the_wire() {
        let buttons = MediaButtons {
            playing: true,
            previous: false,
            play: true,
            pause: true,
            next: true,
        };
        for message in [
            ToHost::AppMedia {
                media: Some(buttons),
            },
            ToHost::AppMedia { media: None },
        ] {
            assert_eq!(to_host_from_wire(&to_wire(&message)), Some(message));
        }
        for button in [
            MediaButton::Previous,
            MediaButton::Play,
            MediaButton::Pause,
            MediaButton::Next,
        ] {
            let report = FromHost::MediaButton { task_id: 4, button };
            assert_eq!(report_from_wire(&report_to_wire(&report)), Some(report));
        }
        // A button this build does not know is no press.
        let unknown =
            Body::MediaButtonPressed(dsa_protocol::window_host::types::MediaButtonPressed {
                task_id: 4,
                button: 99,
            });
        assert_eq!(report_from_wire(&unknown), None);
    }

    #[test]
    fn fr44_a_pad_change_reaches_the_window_host_unchanged() {
        let pad = ToHost::Pad {
            task_id: 7,
            pad_id: 2,
            connected: true,
            buttons: 0x10,
            left: (32767, -5),
            right: (0, -32768),
        };
        assert_eq!(to_host_from_wire(&to_wire(&pad)), Some(pad));
    }
}
