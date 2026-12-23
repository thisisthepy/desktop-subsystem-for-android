//! A guest's tasks and apps as the local API carries them.

use std::fmt::Debug;

use dsx_protocol::host_api::types;
use dsx_window::ime::{ImeCursor, ImeEditor};
use dsx_window::keys::WindowKeys;
use dsx_window::tasks::{
    AppShortcut, Bounds, FullScreenRequest, OverlayWindow, PinShortcutRequest, StatusBarAppearance,
    TableApp, Task, TaskOrientation,
};

pub use dsx_window::tasks::TaskEvent as GuestTaskEvent;

use crate::settings::SettingsStore;

/// What the subsystem knows of one of its guest's apps, and how it travels in the local API's
/// messages, where every guest's apps take the same message.
pub trait GuestApp: TableApp + Debug + Send + Sync + 'static {
    /// The app as the local API's message carries it.
    fn to_wire(self) -> types::AppInfo;
    /// The app the local API's message `app` describes.
    fn from_wire(app: types::AppInfo) -> Self;
}

/// A launcher shortcut of an app as the local API's message carries it.
pub fn shortcut_to_wire(shortcut: AppShortcut) -> types::AppShortcut {
    types::AppShortcut {
        id: shortcut.id,
        short_label: shortcut.short_label,
        long_label: shortcut.long_label,
        icon_png: shortcut.icon_png,
        rank: shortcut.rank,
        manifest: shortcut.manifest,
        dynamic: shortcut.dynamic,
        pinned: shortcut.pinned,
    }
}

/// The launcher shortcut the local API's message `shortcut` describes.
pub fn shortcut_from_wire(shortcut: types::AppShortcut) -> AppShortcut {
    AppShortcut {
        id: shortcut.id,
        short_label: shortcut.short_label,
        long_label: shortcut.long_label,
        icon_png: shortcut.icon_png,
        rank: shortcut.rank,
        manifest: shortcut.manifest,
        dynamic: shortcut.dynamic,
        pinned: shortcut.pinned,
    }
}

/// A change to the tasks of a guest whose apps are `A`.
pub type TaskEventOf<A> = dsx_window::tasks::TaskEvent<A, PinShortcutRequest>;

pub fn task_to_wire(task: Task) -> types::Task {
    let fullscreen = task.asks_for_full_screen();
    let fullscreen_request = match task.fullscreen_request {
        FullScreenRequest::None => types::FullScreenRequest::None,
        FullScreenRequest::Explicit => types::FullScreenRequest::Explicit,
        FullScreenRequest::BarsHidden => types::FullScreenRequest::BarsHidden,
    } as i32;
    types::Task {
        task_id: task.task_id,
        bounds: Some(types::Rect {
            left: task.bounds.left,
            top: task.bounds.top,
            right: task.bounds.right,
            bottom: task.bounds.bottom,
        }),
        package_name: task.package_name,
        label: task.label,
        focused: task.focused,
        density_dpi: task.density_dpi,
        max_width: task.max_width,
        max_height: task.max_height,
        min_width: task.min_width,
        min_height: task.min_height,
        status_bar_appearance: match task.status_bar {
            StatusBarAppearance::Unspecified => types::StatusBarAppearance::Unspecified,
            StatusBarAppearance::Light => types::StatusBarAppearance::Light,
            StatusBarAppearance::Dark => types::StatusBarAppearance::Dark,
        } as i32,
        status_bar_color: task.status_bar_color,
        primary_color: task.primary_color,
        orientation: match task.orientation {
            TaskOrientation::Unspecified => types::TaskOrientation::Unspecified,
            TaskOrientation::Portrait => types::TaskOrientation::Portrait,
            TaskOrientation::Landscape => types::TaskOrientation::Landscape,
        } as i32,
        fullscreen,
        fullscreen_request,
        picture_in_picture: task.picture_in_picture,
        transparent_caption: task.transparent_caption,
        caption_interactive: task
            .caption_interactive
            .iter()
            .map(|rect| types::Rect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            })
            .collect(),
        can_go_back: task.can_go_back,
        handles_density_change: task.handles_density_change,
        forced_density_available: task.forced_density_available,
        overlay: task.overlay.map(|overlay| types::OverlayWindow {
            window_type: overlay.window_type,
            focusable: overlay.focusable,
            touchable: overlay.touchable,
            density_dpi: overlay.density_dpi,
            owner_task_id: overlay.owner_task_id,
        }),
        below_title_bar: task.below_title_bar,
        title_bar_contract_forced: task.title_bar_contract_forced,
        non_resizeable: task.non_resizeable,
    }
}

pub fn task_from_wire(task: types::Task) -> Task {
    let status_bar = match task.status_bar_appearance() {
        types::StatusBarAppearance::Unspecified => StatusBarAppearance::Unspecified,
        types::StatusBarAppearance::Light => StatusBarAppearance::Light,
        types::StatusBarAppearance::Dark => StatusBarAppearance::Dark,
    };
    let orientation = match task.orientation() {
        types::TaskOrientation::Unspecified => TaskOrientation::Unspecified,
        types::TaskOrientation::Portrait => TaskOrientation::Portrait,
        types::TaskOrientation::Landscape => TaskOrientation::Landscape,
    };
    let bounds = task.bounds.unwrap_or_default();
    let fullscreen_request = match task.fullscreen_request() {
        types::FullScreenRequest::Explicit => FullScreenRequest::Explicit,
        types::FullScreenRequest::BarsHidden => FullScreenRequest::BarsHidden,
        types::FullScreenRequest::None => FullScreenRequest::None,
    };
    Task {
        task_id: task.task_id,
        bounds: Bounds {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
        },
        package_name: task.package_name,
        label: task.label,
        focused: task.focused,
        density_dpi: task.density_dpi,
        max_width: task.max_width,
        max_height: task.max_height,
        min_width: task.min_width,
        min_height: task.min_height,
        status_bar,
        status_bar_color: task.status_bar_color,
        primary_color: task.primary_color,
        orientation,
        fullscreen_request,
        picture_in_picture: task.picture_in_picture,
        transparent_caption: task.transparent_caption,
        caption_interactive: task
            .caption_interactive
            .iter()
            .map(|rect| Bounds {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            })
            .collect(),
        can_go_back: task.can_go_back,
        handles_density_change: task.handles_density_change,
        forced_density_available: task.forced_density_available,
        overlay: task.overlay.map(|overlay| OverlayWindow {
            window_type: overlay.window_type,
            focusable: overlay.focusable,
            touchable: overlay.touchable,
            density_dpi: overlay.density_dpi,
            owner_task_id: overlay.owner_task_id,
        }),
        below_title_bar: task.below_title_bar,
        title_bar_contract_forced: task.title_bar_contract_forced,
        non_resizeable: task.non_resizeable,
    }
}

pub fn pin_request_to_wire(request: PinShortcutRequest) -> types::PinShortcutRequest {
    types::PinShortcutRequest {
        request_id: request.request_id,
        package_name: request.package_name,
        app_label: request.app_label,
        shortcut: Some(shortcut_to_wire(request.shortcut)),
    }
}

pub fn pin_request_from_wire(request: types::PinShortcutRequest) -> Option<PinShortcutRequest> {
    Some(PinShortcutRequest {
        request_id: request.request_id,
        package_name: request.package_name,
        app_label: request.app_label,
        shortcut: shortcut_from_wire(request.shortcut?),
    })
}

pub fn event_to_wire<A: GuestApp>(event: TaskEventOf<A>) -> types::TaskEvent {
    use types::task_event::Body as Event;
    let body = match event {
        GuestTaskEvent::Updated(task) => Event::Updated(task_to_wire(task)),
        GuestTaskEvent::Removed { task_id } => Event::Removed(types::TaskRemoved { task_id }),
        GuestTaskEvent::Frames {
            task_id,
            display_id,
        } => Event::Frames(types::TaskFrames {
            task_id,
            display_id,
        }),
        GuestTaskEvent::App(app) => Event::App(app.to_wire()),
        GuestTaskEvent::Installed(apps) => Event::Installed(installed_to_wire(Some(apps))),
        GuestTaskEvent::ImeCursor { task_id, cursor } => Event::ImeCursor(types::ImeCursor {
            task_id,
            cursor: Some(types::Rect {
                left: cursor.left,
                top: cursor.top,
                right: cursor.right,
                bottom: cursor.bottom,
            }),
        }),
        GuestTaskEvent::ImeEditor { task_id, editor } => Event::ImeEditor(editor.to_wire(task_id)),
        GuestTaskEvent::PinShortcut(request) => Event::PinShortcut(pin_request_to_wire(request)),
        GuestTaskEvent::PointerCapture { task_id, captured } => {
            Event::PointerCapture(types::PointerCapture { task_id, captured })
        }
        GuestTaskEvent::WindowKeys(keys) => Event::WindowKeys(types::WindowKeys {
            task_id: keys.task_id,
            key_codes: keys.key_codes,
            down: keys.down,
            press_id: keys.press_id,
        }),
        GuestTaskEvent::Launched { package_name } => {
            Event::AppLaunched(types::AppLaunched { package_name })
        }
    };
    types::TaskEvent { body: Some(body) }
}

pub fn event_from_wire<A: GuestApp>(event: types::TaskEvent) -> Option<TaskEventOf<A>> {
    use types::task_event::Body as Event;
    Some(match event.body? {
        Event::Updated(task) => GuestTaskEvent::Updated(task_from_wire(task)),
        Event::Removed(removed) => GuestTaskEvent::Removed {
            task_id: removed.task_id,
        },
        Event::Frames(frames) => GuestTaskEvent::Frames {
            task_id: frames.task_id,
            display_id: frames.display_id,
        },
        Event::App(app) => GuestTaskEvent::App(A::from_wire(app)),
        Event::Installed(installed) => GuestTaskEvent::Installed(installed_from_wire(installed)?),
        Event::ImeCursor(cursor) => {
            let rect = cursor.cursor.unwrap_or_default();
            GuestTaskEvent::ImeCursor {
                task_id: cursor.task_id,
                cursor: ImeCursor {
                    left: rect.left,
                    top: rect.top,
                    right: rect.right,
                    bottom: rect.bottom,
                },
            }
        }
        // A description that makes no sense is dropped; the next one replaces it.
        Event::ImeEditor(editor) => {
            let (task_id, editor) = ImeEditor::from_wire(&editor).ok()?;
            GuestTaskEvent::ImeEditor { task_id, editor }
        }
        Event::PinShortcut(request) => GuestTaskEvent::PinShortcut(pin_request_from_wire(request)?),
        Event::PointerCapture(capture) => GuestTaskEvent::PointerCapture {
            task_id: capture.task_id,
            captured: capture.captured,
        },
        Event::WindowKeys(keys) => GuestTaskEvent::WindowKeys(WindowKeys {
            task_id: keys.task_id,
            key_codes: keys.key_codes,
            down: keys.down,
            press_id: keys.press_id,
        }),
        Event::AppLaunched(launched) => GuestTaskEvent::Launched {
            package_name: launched.package_name,
        },
    })
}

/// The tasks of `events`, as a list of tasks, a list of their displays and a list of their
/// apps.
pub fn tasks_to_wire<A: GuestApp>(events: Vec<TaskEventOf<A>>) -> types::Tasks {
    let mut tasks = types::Tasks::default();
    for event in events {
        match event {
            GuestTaskEvent::Updated(task) => tasks.tasks.push(task_to_wire(task)),
            GuestTaskEvent::Frames {
                task_id,
                display_id,
            } => tasks.frames.push(types::TaskFrames {
                task_id,
                display_id,
            }),
            GuestTaskEvent::App(app) => tasks.apps.push(app.to_wire()),
            GuestTaskEvent::Installed(apps) => {
                tasks.installed = Some(installed_to_wire(Some(apps)))
            }
            GuestTaskEvent::Removed { .. }
            | GuestTaskEvent::ImeCursor { .. }
            | GuestTaskEvent::ImeEditor { .. }
            | GuestTaskEvent::PinShortcut(_)
            | GuestTaskEvent::PointerCapture { .. }
            | GuestTaskEvent::WindowKeys(_)
            | GuestTaskEvent::Launched { .. } => {}
        }
    }
    tasks
}

/// The installed apps on the wire; `None` when the guest has not said which it has.
pub fn installed_to_wire<A: GuestApp>(apps: Option<Vec<A>>) -> types::InstalledApps {
    types::InstalledApps {
        known: apps.is_some(),
        apps: apps
            .unwrap_or_default()
            .into_iter()
            .map(A::to_wire)
            .collect(),
    }
}

pub fn installed_from_wire<A: GuestApp>(installed: types::InstalledApps) -> Option<Vec<A>> {
    installed
        .known
        .then(|| installed.apps.into_iter().map(A::from_wire).collect())
}

/// The installed apps among `events`, if the guest has said which it has.
pub fn installed_of<A>(events: Vec<TaskEventOf<A>>) -> Option<Vec<A>> {
    events.into_iter().find_map(|event| match event {
        GuestTaskEvent::Installed(apps) => Some(apps),
        _ => None,
    })
}

/// The installed apps of a user's guest as the settings store keeps them, as they last
/// listed: written as the local API's own message, which the store keeps as bytes, so a list
/// kept by an earlier release still reads. `A` is the guest's app as its subsystem knows it.
pub trait LastApps: SettingsStore {
    /// The installed apps of `user`'s guest as it last listed them, kept so they can be
    /// shown and set up while it is stopped, even after the host restarted. `None` when none
    /// were kept.
    fn last_apps<A: GuestApp>(&self, user: &str) -> Result<Option<Vec<A>>, String> {
        use prost::Message;
        let Some(kept) = self.last_apps_bytes(user)? else {
            return Ok(None);
        };
        types::InstalledApps::decode(kept.bytes.as_slice())
            .map(installed_from_wire)
            .map_err(|e| format!("the list of apps in {} is not usable: {e}", kept.place))
    }

    /// Keeps `apps` as the installed apps of `user`'s guest.
    fn set_last_apps<A: GuestApp>(&self, user: &str, apps: &[A]) -> Result<(), String> {
        use prost::Message;
        self.set_last_apps_bytes(
            user,
            &installed_to_wire(Some(apps.to_vec())).encode_to_vec(),
        )
    }
}

impl<S: SettingsStore + ?Sized> LastApps for S {}
