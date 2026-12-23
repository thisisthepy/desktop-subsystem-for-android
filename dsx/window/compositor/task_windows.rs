//! Which window each guest task has, and which window each display's frames go to.
//!
//! The compositor shows one host window per guest app task, and nothing else. This module
//! holds the rules; the platform's compositor carries out the [`WindowChange`]s it returns
//! and asks it where a frame belongs. A frame goes to a window only when the guest's
//! compositor has said which task posts to that display (`TaskFrames`) and that task has a
//! window. Every other frame is dropped, so no window ever shows the guest's whole screen.
//!
//! [`TaskWindows`] is generic over the subsystem's app type only to reach what its guest gives
//! the window layer ([`HostedApp::guest`]): its name, its display's numbers and its app lists.
//! It is generic over the subsystem's shortcut request only because the task events it reads
//! carry one ([`TaskEvent`]), which it never looks at. It keeps neither.

use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::time::Instant;

use super::aspect::Aspect;
use super::caption::{reported_tone, CaptionBand, CaptionTone};
use super::display_model::DisplayModel;
use super::frame_requests::FrameRequests;
use super::manager_looks::earliest;
use super::resize_queue::DrawnFrames;
use super::window_hosts::HostedApp;
use super::window_mode::WindowMode;
use super::window_monitor::ClosedSize;
use super::window_sizing::{
    density_for_dpi, rescale, scale_between, to_task_length, to_window_rect, to_window_size, Scale,
    ScalingMode, WindowSizing, SETTLE,
};
use crate::app_windows::{
    below_title_bar_packages, desktop_caption_packages, full_screen_place, keep_focus_packages,
    title_bar_contract_packages, top_edge_reveals, AppWindowSettings, DpiScaling,
    FullScreenDefaults, FullScreenPlace,
};
use crate::tasks::{
    Bounds, DensityCaption, FullScreenRequest, Task, TaskEvent, TaskOrientation, TaskRequest,
};

/// What the platform's windows must do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowChange {
    /// Open a window for the task, with a client area of `width` x `height` pixels.
    Open {
        task_id: i32,
        /// The package of the task's app, whose window host opens the window.
        package_name: String,
        title: String,
        width: u32,
        height: u32,
        /// Whether the task has input focus in the guest, so the window opens active.
        focused: bool,
    },
    /// The title of the task's window changed.
    Retitle { task_id: i32, title: String },
    /// The window's client area takes this size: the guest resized the task on its own, or
    /// did not take the size the window asked for.
    Resize {
        task_id: i32,
        width: u32,
        height: u32,
    },
    /// The window turns to a client area of `width` x `height` pixels, the orientation its
    /// task's top activity declares, or back from it once that activity has finished: it keeps
    /// its centre, and fits its monitor's work area.
    Turn {
        task_id: i32,
        width: u32,
        height: u32,
    },
    /// Close the task's window.
    Close { task_id: i32 },
    /// The task's size in the guest, which the window measures its pointer input in, and the
    /// largest and smallest client areas the guest gives it. It changes with every size the
    /// window asks for, without the window itself changing. `scale` is how large the window
    /// shows each of the task's pixels (window pixels per task pixels): 1:1, except for a task
    /// that keeps its density on a monitor of another scale, whose window shows its frames
    /// and measures its pointer input at that scale. Comes again after every `Resize`.
    TaskSize {
        task_id: i32,
        width: u32,
        height: u32,
        max: Option<(u32, u32)>,
        min: Option<(u32, u32)>,
        scale: Scale,
    },
    /// The cursor of the editor focused in the task is here, in the window's client pixels:
    /// the window puts its input method's windows beside it. Comes again when the window
    /// shows its task at a new scale.
    ImeCursor {
        task_id: i32,
        cursor: crate::ime::ImeCursor,
    },
    /// The editor focused in the task is this: the window's input method reads the editor's
    /// kind and its text around the selection from it.
    ImeEditor {
        task_id: i32,
        editor: crate::ime::ImeEditor,
    },
    /// Whether a view of the task's app holds pointer capture: while it does and the window is
    /// the active one, the window hides the pointer, keeps it inside and sends the mouse's own
    /// motion ([`crate::pointer_lock`]). Comes with every change, and after the window's
    /// [`WindowChange::Open`] for a task that holds it already.
    PointerCapture { task_id: i32, captured: bool },
    /// Keys the subsystem's command line presses in the window (`down`), or releases: the
    /// window runs them through its app's key map as the keyboard's keys, without activating
    /// itself. The window answers a press (`down`) with how it took them
    /// (`FromHost::KeysAnswered`).
    Keys {
        task_id: i32,
        key_codes: Vec<u32>,
        down: bool,
        press_id: u64,
    },
    /// The tone the app asked its status bar's icons to take, which the window's caption
    /// buttons take, or `None` when the app expressed nothing and the window reads the tone
    /// from the pixels under its band ([`super::caption::shown_tone`]). Comes with every
    /// window that opens, and whenever the app's status bar changes tone.
    CaptionTone {
        task_id: i32,
        tone: Option<CaptionTone>,
    },
    /// How the window is shown (as the app asks), and whether the user may resize it (as the
    /// user's settings for the app say), and whether the pointer at the top edge brings out its
    /// title bar while it fills its monitor (as the user's settings say,
    /// [`crate::app_windows::top_edge_reveals`]). Comes with a window that opens unless it is
    /// an ordinary resizable one without the top edge reveal, and with every change.
    Mode {
        task_id: i32,
        mode: WindowMode,
        resizable: bool,
        top_edge_reveal: bool,
    },
    /// The shape the window's client area keeps while its task's app cannot be resized, or
    /// `None` for any shape ([`super::aspect`]). Comes when it changes: the task's top activity
    /// can or cannot be resized from now on, or the window turned. A window that opens has any
    /// shape until told.
    Aspect {
        task_id: i32,
        aspect: Option<Aspect>,
    },
    /// Whether the app draws its own title bar, and where its controls are in the band, in
    /// the window's client pixels (the task's at the window's scale). Comes with a window that
    /// opens for an app that draws its own, with every change, and with a new scale.
    ///
    /// `below` says the task's app starts below the title bar, as the user chose for the app:
    /// the window paints its band itself, opaque, in the color the app's frame has there
    /// ([`super::caption::below_title_bar_sample`]). Such a window is never `app_drawn`.
    ///
    /// `forced` says, only with `app_drawn`, that the task's app has the title bar contract
    /// forced on it, as the guest said ([`Task::title_bar_contract_forced`]): the window draws
    /// no icon cell ([`super::caption::AppTitleBar::forced`]).
    CaptionMode {
        task_id: i32,
        app_drawn: bool,
        interactive: Vec<Bounds>,
        below: bool,
        forced: bool,
    },
    /// Whether the task has somewhere to go back to, so the title bar shows a back arrow in
    /// the place of the app's icon. Comes with a window that opens past its first screen, and
    /// with every change.
    CaptionBack { task_id: i32, back: bool },
    /// The colour the app gives the task as its own, as 0xAARRGGBB (0 for none), which the
    /// title bar's key map buttons take their accent from. Comes with a window whose app has
    /// one, and with every change.
    AppColor { task_id: i32, color: u32 },
    /// The window opened for task `task_id` shows task `shown_task_id` from now on: a task
    /// that took the window over after a GPU reset. The window keeps its ID; what it sends the
    /// guest itself goes to the task it shows. The task rules never make it; it comes from the
    /// subsystem's GPU reset rules, by window ID.
    ShownTask { task_id: i32, shown_task_id: i32 },
    /// Where the app has the overlay the window shows (the top left corner of its surface on
    /// the guest's display, and the display's size), and whether the overlay may take the
    /// keyboard focus and takes pointer input. Comes with a window that opens for an app
    /// overlay window, after its [`WindowChange::Mode`], and with every change, as when the
    /// app moves the overlay. The window host places the window from it
    /// ([`super::overlay_windows`]). `owner_task_id` is the task whose window owns the overlay's
    /// window, for a dialog of the system about that task; 0 for any other overlay.
    Overlay {
        task_id: i32,
        left: i32,
        top: i32,
        display: (u32, u32),
        focusable: bool,
        touchable: bool,
        owner_task_id: i32,
    },
}

/// The size a window opens at when the guest reports a task without a size.
pub const DEFAULT_WINDOW_SIZE: (u32, u32) = (480, 800);

/// The client area size of a task's window, in pixels: the task's size on the guest's
/// display, or [`DEFAULT_WINDOW_SIZE`] when the guest gave none.
pub fn window_size(bounds: &Bounds) -> (u32, u32) {
    match (bounds.width(), bounds.height()) {
        (0, _) | (_, 0) => DEFAULT_WINDOW_SIZE,
        size => size,
    }
}

/// The largest size of the same shape as `size` that fits in `area`, or `size` itself when it
/// fits already. A task taller than the screen opens smaller rather than off the screen, and
/// its frames keep their proportions.
pub fn fit_within(size: (u32, u32), area: (u32, u32)) -> (u32, u32) {
    let (width, height) = size;
    let (max_width, max_height) = (area.0.max(1), area.1.max(1));
    if width <= max_width && height <= max_height {
        return size;
    }
    let scale = f64::min(
        f64::from(max_width) / f64::from(width.max(1)),
        f64::from(max_height) / f64::from(height.max(1)),
    );
    let fit = |length: u32, max: u32| ((f64::from(length) * scale).round() as u32).clamp(1, max);
    (fit(width, max_width), fit(height, max_height))
}

/// The display the guest's whole freeform screen is posted to. Its frames are never shown,
/// whatever the guest says about it.
pub const WHOLE_SCREEN_DISPLAY: u32 = 0;

/// An app overlay window the guest reported, and its window. `A` is the subsystem's app type,
/// which gives the guest's display numbers ([`HostedApp::guest`]); no app is kept.
#[derive(Debug, Clone)]
struct Overlay<A> {
    /// The overlay as the guest last described it.
    task: Task,
    /// Whether it has a window: not one that covers the guest's whole display.
    window: bool,
    /// The DPI of the monitor its window reported; 0 until it has.
    dpi: u32,
    /// The density its app's process draws it at, when that is not the guest display's: the
    /// density the app's task was given without a relaunch, for an app set to System (forced)
    /// scaling ([`TaskWindows::overlay_density`]). 0 when it is drawn at the display's.
    drawn_at: u32,
    /// The density the guest was last asked to draw this window alone at
    /// ([`TaskRequest::SetOverlayDensity`], 0 for its app's own); `None` until it was asked
    /// anything, when the guest's report says what it has.
    asked: Option<u32>,
    /// Whether the user is dragging the window now: it is asked for no density until the drag
    /// ends, so a drag across monitors asks once, for the monitor it ends on.
    dragged: bool,
    app: PhantomData<fn() -> A>,
}

/// The density the window manager asks the guest to draw one app overlay window at, when the
/// app draws at `drawn_at` (the density of its task, for an app set to System (forced) scaling;
/// 0 for any other) and the window is on a monitor of `dpi` (0 while the window has not said).
/// That monitor's density when it differs from the app's, so the overlay is drawn sharp there
/// instead of stretched; 0, the app's own, when it is the same or the app is not forced. An app
/// that is not forced draws its overlays at the display's density, and its windows are never
/// asked anything. `model` is the guest's display.
pub fn overlay_density_wanted(model: &DisplayModel, drawn_at: u32, dpi: u32) -> u32 {
    if drawn_at == 0 || dpi == 0 {
        return 0;
    }
    let monitor = density_for_dpi(model, dpi);
    if monitor == drawn_at {
        0
    } else {
        monitor
    }
}

impl<A: HostedApp> Overlay<A> {
    /// The density the overlay is drawn at: the one the guest says the app took for this window
    /// alone, else the one its app's process draws at, else the guest display's, which the
    /// guest reports for it.
    fn density(&self) -> u32 {
        let own = self.task.overlay.map_or(0, |overlay| overlay.density_dpi);
        if own != 0 {
            own
        } else if self.drawn_at != 0 {
            self.drawn_at
        } else {
            self.task.density_dpi
        }
    }

    /// The density this window alone is to be drawn at ([`overlay_density_wanted`]), when the
    /// guest is to be asked for it now: it differs from what the guest was last asked, or, if
    /// it was never asked, from what the guest says the window has. `None` while the window is
    /// dragged, has no window, or has what it should.
    fn density_request(&self) -> Option<u32> {
        if !self.window || self.dragged {
            return None;
        }
        let wanted = overlay_density_wanted(&A::guest().display, self.drawn_at, self.dpi);
        let has = self
            .asked
            .unwrap_or_else(|| self.task.overlay.map_or(0, |overlay| overlay.density_dpi));
        (wanted != has).then_some(wanted)
    }

    /// How large the window shows each of the overlay's pixels: the overlay is drawn at its
    /// density ([`Self::density`]), and shown the size it would be at its monitor's.
    ///
    /// An app given a density of its own without a relaunch lays out its overlays at that
    /// density too, as its process has it, while the guest reports them at the display's.
    /// Taken at the display's, the floating lyrics of FLO, set to System (forced) scaling on a
    /// 125% monitor beside a 200% main one, were drawn at 164 dpi and shown as if at 262: 0.61
    /// of their size beside FLO's window.
    fn scale(&self) -> Scale {
        let density = self.density();
        if self.dpi == 0 || density == 0 {
            return (1, 1);
        }
        scale_between(density_for_dpi(&A::guest().display, self.dpi), density)
    }

    /// The window's client size: the overlay's size at its scale.
    fn window_size(&self) -> (u32, u32) {
        to_window_size(window_size(&self.task.bounds), self.scale())
    }

    /// The change that tells the window where the overlay is and what it takes.
    fn place(&self) -> WindowChange {
        let overlay = self.task.overlay.unwrap_or_default();
        WindowChange::Overlay {
            task_id: self.task.task_id,
            left: self.task.bounds.left,
            top: self.task.bounds.top,
            display: (self.task.max_width, self.task.max_height),
            focusable: overlay.focusable,
            touchable: overlay.touchable,
            owner_task_id: overlay.owner_task_id,
        }
    }

    /// The changes that give the window its size and its scale.
    fn size_changes(&self) -> Vec<WindowChange> {
        let (width, height) = self.window_size();
        let (task_width, task_height) = window_size(&self.task.bounds);
        vec![
            WindowChange::Resize {
                task_id: self.task.task_id,
                width,
                height,
            },
            WindowChange::TaskSize {
                task_id: self.task.task_id,
                width: task_width,
                height: task_height,
                max: None,
                min: None,
                scale: self.scale(),
            },
        ]
    }

    /// Everything a window that opens for the overlay must do.
    fn open_changes(&self) -> Vec<WindowChange> {
        let (width, height) = self.window_size();
        let mut changes = vec![
            WindowChange::Open {
                task_id: self.task.task_id,
                package_name: self.task.package_name.clone(),
                title: window_title(&self.task),
                width,
                height,
                // An overlay never opens active: it takes the focus only by the user's click.
                focused: false,
            },
            WindowChange::Mode {
                task_id: self.task.task_id,
                mode: WindowMode::Overlay,
                resizable: false,
                top_edge_reveal: false,
            },
            self.place(),
        ];
        if self.scale() != (1, 1) {
            changes.extend(self.size_changes());
        }
        changes
    }
}

/// The title of a task's window: its label, else its package, else its ID.
pub fn window_title(task: &Task) -> String {
    if !task.label.trim().is_empty() {
        task.label.clone()
    } else if !task.package_name.is_empty() {
        task.package_name.clone()
    } else {
        format!("Task {}", task.task_id)
    }
}

/// The tone `task`'s app asked for the caption glyphs of its window; `None` when it
/// expressed nothing.
fn tone_of(task: &Task) -> Option<CaptionTone> {
    reported_tone(task.status_bar, task.status_bar_color)
}

/// What `task`'s title bar band is to its window ([`caption_mode_of`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CaptionModeOf {
    app_drawn: bool,
    interactive: Vec<Bounds>,
    below: bool,
    forced: bool,
}

/// Whether `task`'s app draws its own title bar, where its controls are in the band, whether
/// the app starts below the title bar, and whether it draws in the band with the contract
/// forced on it. The controls count only while it draws its own, and an app that starts below
/// the title bar never does: the user's switch wins over the app's request, and the whole band
/// is the window's. The contract counts only while the app draws in the band.
fn caption_mode_of(task: &Task) -> CaptionModeOf {
    if task.below_title_bar {
        CaptionModeOf {
            below: true,
            ..CaptionModeOf::default()
        }
    } else if task.transparent_caption {
        CaptionModeOf {
            app_drawn: true,
            interactive: task.caption_interactive.clone(),
            below: false,
            forced: task.title_bar_contract_forced,
        }
    } else {
        CaptionModeOf::default()
    }
}

/// The change that tells `task`'s window whether its app draws its own title bar, with the
/// app's controls in the window's pixels at `scale`.
fn caption_mode_change(task: &Task, scale: Scale) -> WindowChange {
    let mode = caption_mode_of(task);
    WindowChange::CaptionMode {
        task_id: task.task_id,
        app_drawn: mode.app_drawn,
        interactive: mode
            .interactive
            .into_iter()
            .map(|rect| to_window_rect(rect, scale))
            .collect(),
        below: mode.below,
        forced: mode.forced,
    }
}

/// What `task`'s window, which shows it at `scale`, must change in its title bar since
/// `previous`, or, for a window that opens (`previous` is `None`), what differs from a
/// window's own title bar showing the icon.
fn caption_changes(previous: Option<&Task>, task: &Task, scale: Scale) -> Vec<WindowChange> {
    let mut changes = Vec::new();
    let mode = caption_mode_of(task);
    let was = previous.map_or_else(CaptionModeOf::default, caption_mode_of);
    if mode != was {
        changes.push(caption_mode_change(task, scale));
    }
    if previous.is_some_and(|previous| previous.can_go_back) != task.can_go_back {
        changes.push(WindowChange::CaptionBack {
            task_id: task.task_id,
            back: task.can_go_back,
        });
    }
    if previous.map_or(0, |previous| previous.primary_color) != task.primary_color {
        changes.push(WindowChange::AppColor {
            task_id: task.task_id,
            color: task.primary_color,
        });
    }
    changes
}

fn open(task: &Task) -> WindowChange {
    open_at(task, window_size(&task.bounds))
}

/// The change that opens `task`'s window with a client area of `(width, height)`.
fn open_at(task: &Task, (width, height): (u32, u32)) -> WindowChange {
    WindowChange::Open {
        task_id: task.task_id,
        package_name: task.package_name.clone(),
        title: window_title(task),
        width,
        height,
        focused: task.focused,
    }
}

/// A task's size in the guest, and the largest client area its window may have.
use super::window_sizing::TaskSize;

/// What a window that opened on a monitor does: the client size it takes, the requests for
/// its task, and what else it must hear.
pub type WindowOpened = ((u32, u32), Vec<TaskRequest>, Vec<WindowChange>);

/// The size, in the guest's pixels, that `task` is first given before its window opens, when
/// it is to open at another size than the guest gave it: the start size the user chose for
/// the app, else the task's size turned on its side when its app is locked to an orientation
/// the size does not have (a portrait app opens taller than it is wide). Kept within what the
/// guest can draw. `None` when the window opens at the task's size. `model` is the guest's
/// display.
pub fn start_size(
    model: &DisplayModel,
    task: &Task,
    app: Option<&AppWindowSettings>,
) -> Option<(u32, u32)> {
    let current = window_size(&task.bounds);
    let density = if task.density_dpi == 0 {
        model.density_at_base_dpi
    } else {
        task.density_dpi
    };
    let wanted = match app.and_then(|app| app.start_size_dp) {
        Some((width, height)) => {
            let px = |dp: u32| {
                (u64::from(dp) * u64::from(density) / u64::from(model.base_density)).max(1) as u32
            };
            (px(width), px(height))
        }
        None => {
            let (width, height) = current;
            match task.orientation {
                TaskOrientation::Portrait if width > height => (height, width),
                TaskOrientation::Landscape if height > width => (height, width),
                _ => return None,
            }
        }
    };
    let wanted = match task.max_size() {
        Some(max) => fit_within(wanted, max),
        None => wanted,
    };
    (wanted != current).then_some(wanted)
}

/// A task whose window waits for the guest to give it its start size, and the density of the
/// monitor the window opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingOpen {
    size: (u32, u32),
    /// The density the task is to draw at when its window opens: that of the monitor the
    /// window opens on, for a task that follows its monitor and draws at another. `None`
    /// when the task keeps the density it has.
    density: Option<u32>,
    /// When the guest was asked for it; `None` until it is.
    asked: Option<Instant>,
}

/// Why a window took another size for the activity on top of its task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizedFor {
    /// The activity's clear request to fill the screen, shown on the whole screen.
    FullScreen,
    /// The fixed orientation the activity declares, which the window turned to.
    Orientation(TaskOrientation),
}

/// The size a task returns to, in its pixels, when the activity its window took another size
/// for finishes: the size from before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReturnSize {
    sized_for: SizedFor,
    size: (u32, u32),
}

/// The orientation a client area of `size` has: wider than high is landscape.
fn orientation_of((width, height): (u32, u32)) -> TaskOrientation {
    if width > height {
        TaskOrientation::Landscape
    } else if height > width {
        TaskOrientation::Portrait
    } else {
        TaskOrientation::Unspecified
    }
}

/// The compositor's tasks and their windows. `A` is the subsystem's app type, which gives
/// what its guest gives the window layer ([`HostedApp::guest`]), and `P` the shortcut request
/// its task events carry; neither is kept.
#[derive(Debug)]
pub struct TaskWindows<A, P> {
    /// The tasks the agent has described.
    tasks: BTreeMap<i32, Task>,
    /// The display each task's frames arrive on. It may be known before the task is.
    displays: BTreeMap<i32, u32>,
    /// Tasks whose window the user closed, while the guest ends them.
    closing: BTreeSet<i32>,
    /// How each task's window and the task follow each other's size and scale.
    sizes: BTreeMap<i32, WindowSizing>,
    /// The task size, limits and scale each window was last told.
    told_sizes: BTreeMap<i32, (TaskSize, Scale)>,
    /// The user's window settings for each app, by package.
    app_windows: BTreeMap<String, AppWindowSettings>,
    /// Whether the user's window settings were read yet. Until then nothing is known of which
    /// apps start below the title bar, and the guest is told nothing.
    app_windows_known: bool,
    /// What the guest was last told of the apps that start below the title bar, keep their
    /// focus, draw in the title bar with the contract forced, and get the desktop caption
    /// insets (a [`TaskRequest::CaptionCompat`]); `None` when it must be told again.
    told_below_title_bar: Option<TaskRequest>,
    /// The title bar band the windows draw at each density a task can draw at on the host's
    /// monitors, as the platform last said ([`TaskWindows::set_caption_geometry`]).
    caption_geometry: Vec<DensityCaption>,
    /// Whether the guest was told [`Self::caption_geometry`] as it is now.
    caption_geometry_told: bool,
    /// Where every app without its own choice shows its full screen.
    fullscreen_defaults: FullScreenDefaults,
    /// Whether each task was last told to keep a clear full screen request inside its window.
    told_full_screen: BTreeMap<i32, bool>,
    /// For each task, the sizes it returns to as the activities its window took another size
    /// for finish, the activity highest in the task last. The guest is given the last one's
    /// ([`Self::return_size_requests`]), which it ties to the activity on top.
    returns: BTreeMap<i32, Vec<ReturnSize>>,
    /// The size each task was last told to return to; none (0 by 0) when missing.
    told_returns: BTreeMap<i32, (u32, u32)>,
    /// The largest client area each task's window can have within its monitor's work area,
    /// as its window host last said ([`Self::window_room`]).
    rooms: BTreeMap<i32, (u32, u32)>,
    /// The size each task was last told to take when an activity of the other orientation
    /// starts on it ([`Self::turn_size_requests`]); none (0 by 0) when missing.
    told_turns: BTreeMap<i32, (u32, u32)>,
    /// Tasks whose window opens once the guest has given them their start size.
    pending: BTreeMap<i32, PendingOpen>,
    /// The DPI of the monitor each app's next window opens on, by package, as the platform
    /// found it before the window opened ([`TaskWindows::set_opening_dpi`]). An app missing
    /// here opens at its task's size, and takes its monitor's once its window says which.
    opening_dpi: BTreeMap<String, u32>,
    /// The size each app's last window closed at, by package, as the platform remembered it
    /// ([`TaskWindows::set_closed_size`]): the size its next window opens at.
    closed_sizes: BTreeMap<String, ClosedSize>,
    /// The windows that closed since the platform last took them
    /// ([`TaskWindows::take_closed_sizes`]), each with its app and the size it closed at.
    just_closed: Vec<(String, ClosedSize)>,
    /// Requests made while a window opened, which go with the next
    /// [`TaskWindows::reconfigures`].
    queued: Vec<TaskRequest>,
    /// The mode, resizability and top edge reveal each window was last told.
    told_modes: BTreeMap<i32, (WindowMode, bool, bool)>,
    /// The shape each window keeps while its task's app cannot be resized ([`super::aspect`]).
    aspects: BTreeMap<i32, Aspect>,
    /// The shape each window was last told; a window missing here was told none.
    told_aspects: BTreeMap<i32, Option<Aspect>>,
    /// Where the guest last said the cursor of each task's focused editor is, in the task's
    /// pixels: shown again at a window's new scale, since the window has it in its own.
    cursors: BTreeMap<i32, crate::ime::ImeCursor>,
    /// The tasks a view of whose app holds pointer capture, as the guest last said.
    captures: BTreeSet<i32>,
    /// The title bar band each window last reported, in its pixels, with the scale its
    /// caption inset was given to the task at: given again at a window's new scale, since the
    /// task has it in its own pixels. With them, whether the band was last given as none,
    /// because the task's app asks to fill the screen.
    bands: BTreeMap<i32, (CaptionBand, Scale, bool)>,
    /// What the window manager logs, until it takes it ([`TaskWindows::take_notes`]).
    notes: Vec<String>,
    /// The answers to presses of the subsystem's key command for a task that has no window,
    /// until the window manager takes them ([`TaskWindows::take_key_answers`]).
    key_answers: Vec<TaskRequest>,
    /// The app overlay windows the guest reported. They are kept apart from the tasks: none
    /// of what the host asks of a task (a size, a density, a title bar, an end) is ever asked
    /// of an overlay, whose app alone moves, sizes and removes it. The one thing asked of an
    /// overlay of an app set to System (forced) scaling is the density of the monitor its
    /// window is on ([`Self::overlay_density_requests`]).
    overlays: BTreeMap<i32, Overlay<A>>,
    /// The windows that have no frame yet, and when each asks the guest for one.
    frame_requests: FrameRequests,
    /// Where the frames that reached a window are reported; `None` until the platform says.
    drawn: Option<DrawnFrames>,
    app: PhantomData<fn() -> (A, P)>,
}

/// `size` as `WxH`, or "none" when there is no limit.
fn describe_size(size: Option<(u32, u32)>) -> String {
    size.map_or_else(
        || "none".to_string(),
        |(width, height)| format!("{width}x{height}"),
    )
}

/// `cursor`, in a task's pixels, where its window shows it at `scale`.
fn shown_cursor(cursor: crate::ime::ImeCursor, scale: Scale) -> crate::ime::ImeCursor {
    let shown = to_window_rect(
        Bounds {
            left: cursor.left,
            top: cursor.top,
            right: cursor.right,
            bottom: cursor.bottom,
        },
        scale,
    );
    crate::ime::ImeCursor {
        left: shown.left,
        top: shown.top,
        right: shown.right,
        bottom: shown.bottom,
    }
}

/// The band a task is given: none while its app asks to fill the screen (`cleared`).
fn given_band(band: CaptionBand, cleared: bool) -> CaptionBand {
    if cleared {
        CaptionBand::default()
    } else {
        band
    }
}

/// The caption inset of a task whose window draws `band` (window pixels) and shows the task
/// at `scale`: the same band in the task's pixels, both of its heights.
fn caption_request(task_id: i32, band: CaptionBand, scale: Scale) -> TaskRequest {
    TaskRequest::SetCaption {
        task_id,
        height: to_task_length(band.height, scale),
        start_width: to_task_length(band.start_width, scale),
        end_width: to_task_length(band.end_width, scale),
        app_drawn_height: to_task_length(band.app_drawn_height, scale),
    }
}

/// Nothing known yet, as [`TaskWindows::new`] starts. Written out because a derived one would
/// ask the app type and the shortcut request for defaults of their own, which are never made.
impl<A: HostedApp, P> Default for TaskWindows<A, P> {
    fn default() -> TaskWindows<A, P> {
        TaskWindows {
            tasks: BTreeMap::new(),
            displays: BTreeMap::new(),
            closing: BTreeSet::new(),
            sizes: BTreeMap::new(),
            told_sizes: BTreeMap::new(),
            app_windows: BTreeMap::new(),
            app_windows_known: false,
            told_below_title_bar: None,
            caption_geometry: Vec::new(),
            caption_geometry_told: false,
            fullscreen_defaults: FullScreenDefaults::default(),
            told_full_screen: BTreeMap::new(),
            returns: BTreeMap::new(),
            told_returns: BTreeMap::new(),
            rooms: BTreeMap::new(),
            told_turns: BTreeMap::new(),
            pending: BTreeMap::new(),
            opening_dpi: BTreeMap::new(),
            closed_sizes: BTreeMap::new(),
            just_closed: Vec::new(),
            queued: Vec::new(),
            told_modes: BTreeMap::new(),
            aspects: BTreeMap::new(),
            told_aspects: BTreeMap::new(),
            cursors: BTreeMap::new(),
            captures: BTreeSet::new(),
            bands: BTreeMap::new(),
            notes: Vec::new(),
            key_answers: Vec::new(),
            overlays: BTreeMap::new(),
            frame_requests: FrameRequests::default(),
            drawn: None,
            app: PhantomData,
        }
    }
}

impl<A: HostedApp, P> TaskWindows<A, P> {
    pub fn new() -> TaskWindows<A, P> {
        TaskWindows::default()
    }

    /// The lines the window manager logs about what the tasks did, once each: a size the
    /// guest gave a task in place of the one its window asked for.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// The answers to presses of the subsystem's key command for tasks that have no window,
    /// since this was last asked: the window manager sends them to the service, which refuses
    /// the press.
    pub fn take_key_answers(&mut self) -> Vec<TaskRequest> {
        std::mem::take(&mut self.key_answers)
    }

    /// The windows that closed since this was last asked, each with its app and the size it
    /// closed at, for the platform to remember
    /// ([`super::window_monitor::remember_closed_size`]) and give back with
    /// [`TaskWindows::set_closed_size`] when the app opens again.
    pub fn take_closed_sizes(&mut self) -> Vec<(String, ClosedSize)> {
        std::mem::take(&mut self.just_closed)
    }

    /// Notes the size the window of `task_id` closes at, while it has one: its task's size,
    /// at the density the task draws at.
    fn note_closed(&mut self, task_id: i32) {
        if !self.has_window(task_id) || self.is_overlay(task_id) {
            return;
        }
        let Some(task) = self.tasks.get(&task_id) else {
            return;
        };
        let closed = ClosedSize {
            size: (task.bounds.width(), task.bounds.height()),
            density: task.density_dpi,
        };
        if !closed.usable() {
            return;
        }
        let package = task.package_name.clone();
        self.closed_sizes.insert(package.clone(), closed);
        self.just_closed.push((package, closed));
    }

    /// Whether the task has a window now.
    pub fn has_window(&self, task_id: i32) -> bool {
        self.has_overlay_window(task_id)
            || (self.tasks.contains_key(&task_id)
                && !self.closing.contains(&task_id)
                && !self.pending.contains_key(&task_id))
    }

    /// Whether `task_id` is an app overlay window that has a window.
    pub fn has_overlay_window(&self, task_id: i32) -> bool {
        self.overlays
            .get(&task_id)
            .is_some_and(|overlay| overlay.window)
    }

    /// Whether `task_id` is an app overlay window, with a window or not.
    pub fn is_overlay(&self, task_id: i32) -> bool {
        self.overlays.contains_key(&task_id)
    }

    /// The guest described an app overlay window: it opens a window of its own, follows where
    /// its app has it and what size its app gives it, and closes when it comes to cover the
    /// guest's whole display.
    fn overlay_updated(&mut self, task: &Task) -> Vec<WindowChange> {
        let task_id = task.task_id;
        let shows = !task.covers_display();
        let previous = self.overlays.get(&task_id).cloned();
        let had_window = previous.as_ref().is_some_and(|overlay| overlay.window);
        let now = Overlay {
            task: task.clone(),
            window: shows,
            dpi: previous
                .as_ref()
                .filter(|_| had_window && shows)
                .map_or(0, |overlay| overlay.dpi),
            drawn_at: self.overlay_density(&task.package_name),
            // What the guest was asked for this window holds while the window lives.
            asked: previous.as_ref().and_then(|overlay| overlay.asked),
            dragged: previous
                .as_ref()
                .filter(|_| had_window && shows)
                .is_some_and(|overlay| overlay.dragged),
            app: PhantomData,
        };
        self.overlays.insert(task_id, now.clone());
        match (previous.filter(|_| had_window), shows) {
            (None, false) => Vec::new(),
            (Some(_), false) => {
                // It covers the display now: the guest draws it over the apps' windows.
                self.displays.remove(&task_id);
                vec![WindowChange::Close { task_id }]
            }
            (None, true) => now.open_changes(),
            (Some(previous), true) => {
                let mut changes = Vec::new();
                let title = window_title(task);
                if window_title(&previous.task) != title {
                    changes.push(WindowChange::Retitle { task_id, title });
                }
                if previous.window_size() != now.window_size()
                    || previous.scale() != now.scale()
                    || window_size(&previous.task.bounds) != window_size(&task.bounds)
                {
                    changes.extend(now.size_changes());
                }
                if previous.place() != now.place() {
                    changes.push(now.place());
                }
                changes
            }
        }
    }

    /// The window of the overlay `task_id` is on a monitor of `dpi`: it shows the overlay the
    /// size its app meant it to be there. `None` when `task_id` is no overlay with a window.
    fn overlay_dpi(&mut self, task_id: i32, dpi: u32) -> Option<Vec<WindowChange>> {
        let overlay = self.overlays.get_mut(&task_id).filter(|o| o.window)?;
        let before = (overlay.window_size(), overlay.scale());
        overlay.dpi = dpi;
        if before == (overlay.window_size(), overlay.scale()) {
            return Some(Vec::new());
        }
        Some(overlay.size_changes())
    }

    /// The density `package`'s process draws its overlays at, when that is not the guest
    /// display's; 0 when it is.
    ///
    /// The guest gives a task of an app set to System (forced) scaling the density of its
    /// window's monitor without relaunching the app, and the app's process then draws at that
    /// density, its overlays included, wherever they are on the desktop. So that is the
    /// density of the app's first task, in task ID order, whose density goes out forced. An
    /// app of any other choice, or with no such task, draws its overlays at the display's.
    fn overlay_density(&self, package: &str) -> u32 {
        self.tasks
            .values()
            .filter(|task| task.package_name == package && task.density_dpi != 0)
            .find(|task| self.forced_of(task))
            .map_or(0, |task| task.density_dpi)
    }

    /// What the guest is to be asked of the overlays' own densities now, each once
    /// ([`Overlay::density_request`]).
    ///
    /// An app set to System (forced) scaling draws its overlays at its task's density, wherever
    /// they are, so on a monitor of another density the window shows the overlay stretched:
    /// FLO's floating lyrics, drawn at 164 dpi beside FLO's window on a 125% monitor, were 1.6
    /// times larger on the 200% main monitor, the right size but blurred. The guest is asked to
    /// draw that window alone at its monitor's density, and at its app's again once it is back
    /// on a monitor of the task's density. Until the guest says the app took it
    /// ([`crate::tasks::OverlayWindow::density_dpi`]), the window goes on scaling the overlay
    /// from the density it is drawn at, so its size never jumps; then it shows it 1:1.
    fn overlay_density_requests(&mut self) -> Vec<TaskRequest> {
        let mut requests = Vec::new();
        for (task_id, overlay) in &mut self.overlays {
            if let Some(density_dpi) = overlay.density_request() {
                overlay.asked = Some(density_dpi);
                requests.push(TaskRequest::SetOverlayDensity {
                    overlay_id: *task_id,
                    density_dpi,
                });
            }
        }
        requests
    }

    /// The overlays whose app draws them at another density now: its task was given another
    /// (its window went to a monitor of another scale), it ended, or the user chose another
    /// way for the app to follow a monitor. Returns what their windows must hear: their size
    /// and scale at the new density.
    fn redraw_overlays(&mut self) -> Vec<WindowChange> {
        let drawn: Vec<(i32, u32)> = self
            .overlays
            .iter()
            .map(|(task_id, overlay)| (*task_id, self.overlay_density(&overlay.task.package_name)))
            .collect();
        let mut changes = Vec::new();
        for (task_id, drawn_at) in drawn {
            let Some(overlay) = self.overlays.get_mut(&task_id) else {
                continue;
            };
            if overlay.drawn_at == drawn_at {
                continue;
            }
            let before = (overlay.window_size(), overlay.scale());
            overlay.drawn_at = drawn_at;
            if overlay.window && before != (overlay.window_size(), overlay.scale()) {
                changes.extend(overlay.size_changes());
            }
        }
        changes
    }

    /// Why `task_id`'s window is told the mode it has now, in words for the log: the guest's
    /// full screen request for the task, picture in picture, and where the user's settings put
    /// that request. `None` for a task not known.
    pub fn mode_reason(&self, task_id: i32) -> Option<String> {
        let task = self.tasks.get(&task_id)?;
        let own = self.app_windows.get(&task.package_name);
        Some(format!(
            "the guest reports full screen request {:?} and picture in picture {}; the app's own \
             setting is {:?} (immersive {:?}), the defaults are {:?}, so the request goes to {:?}",
            task.fullscreen_request,
            task.picture_in_picture,
            own.map(|app| app.fullscreen),
            own.map(|app| app.immersive),
            self.fullscreen_defaults,
            self.full_screen_place_of(task),
        ))
    }

    /// The package of the task's root activity, while the task is known.
    pub fn package_of(&self, task_id: i32) -> Option<&str> {
        self.tasks
            .get(&task_id)
            .map(|task| task.package_name.as_str())
    }

    /// Whether the task has a window and its app keeps its focus while another window has it
    /// (the Games page's "keep game focus").
    pub fn keeps_focus(&self, task_id: i32) -> bool {
        self.windows().contains(&task_id)
            && self
                .package_of(task_id)
                .and_then(|package| self.app_windows.get(package))
                .is_some_and(|app| app.keep_focus)
    }

    /// The packages of the tasks that have a window, each once, in task ID order of their
    /// first window: the apps to open again once the guest has started again.
    pub fn window_packages(&self) -> Vec<String> {
        let mut packages: Vec<String> = Vec::new();
        for task_id in self.windows() {
            if let Some(package) = self.package_of(task_id) {
                if !packages.iter().any(|known| known == package) {
                    packages.push(package.to_string());
                }
            }
        }
        packages
    }

    /// The tasks that have a window, in task ID order, then the app overlay windows that have
    /// one: an overlay that is shown keeps the guest awake as a task's window does.
    pub fn windows(&self) -> Vec<i32> {
        self.tasks
            .keys()
            .copied()
            .filter(|task_id| {
                !self.closing.contains(task_id) && !self.pending.contains_key(task_id)
            })
            .chain(
                self.overlays
                    .iter()
                    .filter(|(_, overlay)| overlay.window)
                    .map(|(task_id, _)| *task_id),
            )
            .collect()
    }

    /// Takes the user's window settings for every app, which the windows that open from now
    /// on follow. A window open already keeps its size, and its resizability follows at once.
    pub fn set_app_windows(&mut self, apps: &[AppWindowSettings]) -> Vec<WindowChange> {
        self.app_windows = apps
            .iter()
            .map(|app| (app.package_name.clone(), app.clone()))
            .collect();
        self.app_windows_known = true;
        let mut changes = self.retell_modes();
        changes.extend(self.redraw_overlays());
        changes
    }

    /// Takes where every app without its own choice shows its full screen, which the windows
    /// open already follow at once.
    pub fn set_full_screen_defaults(&mut self, defaults: FullScreenDefaults) -> Vec<WindowChange> {
        self.fullscreen_defaults = defaults.resolved();
        self.retell_modes()
    }

    /// The mode changes of every open window after a change of the user's settings.
    fn retell_modes(&mut self) -> Vec<WindowChange> {
        let open = self.windows();
        open.into_iter()
            .flat_map(|task_id| self.mode_changes(task_id, false))
            .collect()
    }

    /// The mode and shape changes `task_id`'s window must hear ([`Self::mode_change`],
    /// [`Self::aspect_change`]).
    fn mode_changes(&mut self, task_id: i32, opened: bool) -> Vec<WindowChange> {
        let mut changes: Vec<WindowChange> =
            self.mode_change(task_id, opened).into_iter().collect();
        changes.extend(self.aspect_change(task_id, opened));
        changes
    }

    /// The shape `task_id`'s window keeps: the ratio of its client area when its task's top
    /// activity first could not be resized, turned with the window since; `None` while the app
    /// can be resized, for an overlay, and for an app the user fixed in size, which keeps its
    /// size altogether.
    fn aspect_of(&mut self, task_id: i32) -> Option<Aspect> {
        let task = self.tasks.get(&task_id)?;
        let fixed = self
            .app_windows
            .get(&task.package_name)
            .is_some_and(|app| app.fixed_size);
        if !task.non_resizeable || task.overlay.is_some() || fixed {
            self.aspects.remove(&task_id);
            return None;
        }
        if let Some(aspect) = self.aspects.get(&task_id) {
            return Some(*aspect);
        }
        let size = self
            .sizes
            .get(&task_id)
            .map(WindowSizing::view)
            .unwrap_or_else(|| window_size(&task.bounds));
        let aspect = Aspect::of(size)?;
        self.aspects.insert(task_id, aspect);
        Some(aspect)
    }

    /// The change that tells `task_id`'s window its shape, when it differs from what it was
    /// last told; a window that has just opened is taken to have any shape.
    fn aspect_change(&mut self, task_id: i32, opened: bool) -> Option<WindowChange> {
        if !self.tasks.contains_key(&task_id) {
            return None;
        }
        let now = self.aspect_of(task_id);
        if opened {
            self.told_aspects.remove(&task_id);
        }
        let told = self.told_aspects.get(&task_id).copied().flatten();
        self.told_aspects.insert(task_id, now);
        (told != now).then_some(WindowChange::Aspect {
            task_id,
            aspect: now,
        })
    }

    /// The window of `task_id` turned to a client area of `size`: the shape it keeps turns with
    /// it.
    fn aspect_turned(&mut self, task_id: i32, size: (u32, u32)) {
        if let Some(aspect) = self.aspects.get_mut(&task_id) {
            *aspect = aspect.oriented_as(size);
        }
    }

    /// The user chose to turn `task_id`'s window between portrait and landscape: offered while
    /// its app cannot be resized. The window turns to its client area on its side, within what
    /// the guest can draw and within its monitor's work area, and the shape it keeps turns with
    /// it. Nothing while the window keeps the size the desktop gave it (maximised, snapped, full
    /// screen) or the user drags it, nor for a window of any shape.
    pub fn turn_window(&mut self, task_id: i32) -> Vec<WindowChange> {
        if !self.has_window(task_id) || self.aspect_of(task_id).is_none() {
            return Vec::new();
        }
        let Some(sizing) = self.sizes.get(&task_id) else {
            return Vec::new();
        };
        if sizing.held() || sizing.is_dragging() {
            return Vec::new();
        }
        let Some(aspect) = self.aspects.get(&task_id).copied() else {
            return Vec::new();
        };
        let Some(turned) = self.turned_view(task_id) else {
            return Vec::new();
        };
        // The turned area keeps the turned ratio exactly, whatever the limits took off it.
        let turned = aspect.turned().fit_inside(turned);
        let mut changes = vec![WindowChange::Turn {
            task_id,
            width: turned.0,
            height: turned.1,
        }];
        self.aspects.insert(task_id, aspect.turned());
        self.retell_size(task_id);
        changes.extend(self.aspect_change(task_id, false));
        changes
    }

    /// Where `task`'s window shows its app's full screen: `None` while it asks for none.
    fn full_screen_place_of(&self, task: &Task) -> Option<FullScreenPlace> {
        full_screen_place(
            task.fullscreen_request,
            self.app_windows.get(&task.package_name),
            self.fullscreen_defaults,
        )
    }

    /// The user's choice of how `task`'s app follows a monitor of another scale.
    fn dpi_scaling_of(&self, task: &Task) -> DpiScaling {
        self.app_windows
            .get(&task.package_name)
            .map(|app| app.dpi_scaling)
            .unwrap_or_default()
    }

    /// How `task`'s window follows a monitor of another scale: as the user chose for its app,
    /// else as the guest's built-in list says for it, as its top activity says it handles a change
    /// of density, and as the guest can give it one without a relaunch.
    fn scaling_of(&self, task: &Task) -> ScalingMode {
        self.dpi_scaling_of(task).mode_on(
            A::guest(),
            &task.package_name,
            task.handles_density_change,
            task.forced_density_available,
        )
    }

    /// Whether `task`'s density requests go out forced: its app is set to System (forced)
    /// scaling and the guest can give it a density without a relaunch.
    fn forced_of(&self, task: &Task) -> bool {
        self.dpi_scaling_of(task).forced_on(
            A::guest(),
            &task.package_name,
            task.forced_density_available,
        )
    }

    /// Whether the density `task` takes before its window opens goes out forced: its app is
    /// set to System (forced) scaling and the guest's framework carries the change for it.
    ///
    /// The window decides once, on the task's first report, whether it waits for its
    /// monitor's density, and that report may not say yet that the guest can give one without
    /// a relaunch. A window that opened on that report opened on a 125% monitor at the main
    /// monitor's density, shown scaled, and its task took the monitor's density only later,
    /// while the window followed the frames the app drew (forced YouTube did exactly this). So
    /// the opening density of such a task is asked for as an App mode task's is, always
    /// forced: the agent marks the task first and gives the density only once it is marked, so
    /// the app is never relaunched for it. A guest that cannot mark it gives no density, and
    /// the window opens after the wait, scaled, as a System task's.
    fn opening_forced_of(&self, task: &Task) -> bool {
        A::guest().apps.forced_density
            && self
                .dpi_scaling_of(task)
                .resolved_for(A::guest(), &task.package_name)
                == DpiScaling::SystemForced
    }

    /// A new record of how `task`'s window follows its task.
    fn sizing_for(&self, task: &Task) -> WindowSizing {
        let mut sizing = WindowSizing::with_mode(task, self.scaling_of(task), &A::guest().display);
        sizing.set_forced(self.forced_of(task));
        sizing
    }

    /// The scale `task_id`'s window shows its task at.
    fn scale_of(&self, task_id: i32) -> Scale {
        if let Some(overlay) = self.overlays.get(&task_id) {
            return overlay.scale();
        }
        self.sizes.get(&task_id).map_or((1, 1), WindowSizing::scale)
    }

    /// How large `task_id`'s window shows each of its task's pixels: window pixels per task
    /// pixels.
    pub fn scale(&self, task_id: i32) -> Scale {
        self.scale_of(task_id)
    }

    /// The mode and resizability `task`'s window has.
    fn mode_of(&self, task: &Task) -> (WindowMode, bool, bool) {
        let app = self.app_windows.get(&task.package_name);
        let fixed = app.is_some_and(|app| app.fixed_size);
        (
            WindowMode::of(
                self.full_screen_place_of(task) == Some(FullScreenPlace::Screen),
                task.picture_in_picture,
            ),
            !fixed,
            top_edge_reveals(app, self.fullscreen_defaults),
        )
    }

    /// The change that tells the task's window its mode, when it differs from what it was
    /// last told; a window that has just opened is taken to be an ordinary resizable one
    /// without the top edge reveal.
    fn mode_change(&mut self, task_id: i32, opened: bool) -> Option<WindowChange> {
        let task = self.tasks.get(&task_id)?;
        let now = self.mode_of(task);
        if opened {
            self.told_modes.remove(&task_id);
        }
        let told =
            self.told_modes
                .get(&task_id)
                .copied()
                .unwrap_or((WindowMode::Normal, true, false));
        self.told_modes.insert(task_id, now);
        (told != now).then_some(WindowChange::Mode {
            task_id,
            mode: now.0,
            resizable: now.1,
            top_edge_reveal: now.2,
        })
    }

    /// The DPI of the monitor `package`'s next window opens on, as the platform found it from
    /// where the app's last window closed ([`super::window_monitor::opening_monitor`]); `None`
    /// when it is not known, and the window then takes its monitor's size and density once it
    /// has opened and said which monitor it is on.
    ///
    /// Known before the window opens, the task is given that monitor's density and its size
    /// there first, and the window opens at that size: its first frame is the app's at the
    /// size it keeps. Taken only after the window opened, the window showed the app at the
    /// main monitor's density and size first, then shrank on a monitor of a lower scale while
    /// the app redrew (FLO's splash screen on a 125% monitor beside a 200% main one).
    pub fn set_opening_dpi(&mut self, package: &str, dpi: Option<u32>) {
        match dpi.filter(|dpi| *dpi > 0) {
            Some(dpi) => {
                self.opening_dpi.insert(package.to_string(), dpi);
            }
            None => {
                self.opening_dpi.remove(package);
            }
        }
    }

    /// The density `task` is to draw at when its window opens, when that differs from the one
    /// it has: the density of the monitor the window opens on, for a task that follows its
    /// monitor. A task that keeps its density is shown scaled instead, and asked for nothing.
    ///
    /// A task of an app set to System (forced) scaling takes it as an App mode task does
    /// ([`Self::opening_forced_of`]), whatever its first report says of the guest.
    fn opening_density(&self, task: &Task) -> Option<u32> {
        let dpi = *self.opening_dpi.get(&task.package_name)?;
        let follows = self.scaling_of(task) == ScalingMode::App || self.opening_forced_of(task);
        if task.density_dpi == 0 || !follows {
            return None;
        }
        let wanted = density_for_dpi(&A::guest().display, dpi);
        (wanted != task.density_dpi).then_some(wanted)
    }

    /// The size `package`'s last window closed at, as the platform remembered it
    /// ([`super::window_monitor::remembered_closed_size`]); `None` when nothing is remembered.
    ///
    /// The guest gives an app's next task the bounds its last window closed at, in the pixels of
    /// the density its task drew at then, but the new task starts at the main monitor's
    /// density. A window that closed on a monitor of a lower scale, its task at that monitor's
    /// density, is opened again from the size it closed at instead of from those pixels read
    /// at the new density, which made it smaller each time it opened again there.
    pub fn set_closed_size(&mut self, package: &str, closed: Option<ClosedSize>) {
        match closed.filter(ClosedSize::usable) {
            Some(closed) => {
                self.closed_sizes.insert(package.to_string(), closed);
            }
            None => {
                self.closed_sizes.remove(package);
            }
        }
    }

    /// What a new task's window waits for before it opens: its start size
    /// ([`start_size`]), and the density of the monitor it opens on with the size there, the
    /// same size to the eye. `None` when it opens at once, at the size the task has.
    ///
    /// When the task is to take another density as it opens, the size it starts from is the
    /// one its app's last window closed at ([`Self::set_closed_size`]), at the density it was
    /// taken at: a window that closed on that monitor opens again at the size it closed at.
    fn opening_for(&self, task: &Task) -> Option<PendingOpen> {
        let density = self.opening_density(task);
        let closed = density
            .and(self.closed_sizes.get(&task.package_name))
            .copied();
        // The task as it would be had the guest given it the size its window closed at, in the
        // task's own density: the start size is worked out from it.
        let reopened = closed.map(|closed| {
            let mut reopened = task.clone();
            let (width, height) = rescale(closed.size, closed.density, task.density_dpi);
            reopened.bounds.right = reopened.bounds.left + width as i32;
            reopened.bounds.bottom = reopened.bounds.top + height as i32;
            reopened
        });
        let from = reopened.as_ref().unwrap_or(task);
        let start = start_size(
            &A::guest().display,
            from,
            self.app_windows.get(&task.package_name),
        );
        let Some(density) = density else {
            return start.map(|size| PendingOpen {
                size,
                density: None,
                asked: None,
            });
        };
        let mut size = match (start, closed) {
            // At the density it closed at, it opens at exactly the size it closed at.
            (None, Some(closed)) if closed.density == density => closed.size,
            _ => rescale(
                start.unwrap_or_else(|| window_size(&from.bounds)),
                task.density_dpi,
                density,
            ),
        };
        if let Some(max) = task.max_size() {
            size = fit_within(size, max);
        }
        Some(PendingOpen {
            size,
            density: Some(density),
            asked: None,
        })
    }

    /// What a window that opens for `task` must do: open, take its caption tone, its mode and
    /// its task's size and limits.
    ///
    /// A window whose monitor is known before it opens ([`Self::set_opening_dpi`]) is placed
    /// there at once: it opens at the size the task has on that monitor, and a task that keeps
    /// its density is shown at that monitor's scale from its first frame. A density the task
    /// still has to take there is asked for with the next [`Self::reconfigures`].
    fn open_window(&mut self, task_id: i32) -> Vec<WindowChange> {
        let Some(task) = self.tasks.get(&task_id).cloned() else {
            return Vec::new();
        };
        let mut sizing = self.sizing_for(&task);
        let mut size = window_size(&task.bounds);
        if let Some(dpi) = self.opening_dpi.get(&task.package_name).copied() {
            let (opened, request) = sizing.dpi_reported(dpi);
            if let Some(opened) = opened {
                size = opened;
            }
            self.queued.extend(request);
        }
        self.sizes.insert(task_id, sizing);
        self.told_sizes.remove(&task_id);
        let mut changes = vec![
            open_at(&task, size),
            WindowChange::CaptionTone {
                task_id,
                tone: tone_of(&task),
            },
        ];
        changes.extend(caption_changes(None, &task, self.scale_of(task_id)));
        changes.extend(self.mode_changes(task_id, true));
        changes.extend(self.task_size_change(task_id));
        changes
    }

    /// Records a change to the guest's tasks, and returns what the windows must do.
    pub fn apply(&mut self, event: &TaskEvent<A, P>) -> Vec<WindowChange> {
        // A task stays the app's whose window it opened in: an older guest may name another
        // package for it (a permission dialog that became the task's root), and taking that
        // would move the window to another app's program or close the app's.
        if let TaskEvent::Updated(task) = event {
            if let Some(owner) = self
                .tasks
                .get(&task.task_id)
                .map(|known| known.package_name.clone())
                .filter(|owner| !owner.is_empty() && *owner != task.package_name)
            {
                self.notes.push(format!(
                    "task {} was reported as {}'s, but its window is {}'s; it stays {}'s",
                    task.task_id, task.package_name, owner, owner
                ));
                let mut kept = task.clone();
                kept.package_name = owner;
                return self.apply(&TaskEvent::Updated(kept));
            }
        }
        let mut changes = self.apply_event(event);
        // A task of an app that draws its overlays at its own density may have taken another.
        changes.extend(self.redraw_overlays());
        self.track_frames(&changes)
    }

    /// Where the platform reports each frame that reaches a window
    /// ([`DrawnFrames::frame_drawn`], [`DrawnFrames::frame_arrived`]): a window that has no
    /// frame yet asks the guest for one until a frame arrives ([`TaskWindows::reconfigures`]).
    pub fn watch_frames(&mut self, drawn: DrawnFrames) {
        self.drawn = Some(drawn);
    }

    /// Notes which windows open, and so have no frame yet, and which close. A window that
    /// opens for a task that holds pointer capture is told so right after it opens.
    fn track_frames(&mut self, changes: &[WindowChange]) -> Vec<WindowChange> {
        let mut tracked = Vec::with_capacity(changes.len());
        for change in changes {
            tracked.push(change.clone());
            match change {
                WindowChange::Open { task_id, .. } => {
                    self.frame_requests.opened(*task_id);
                    if self.captures.contains(task_id) {
                        tracked.push(WindowChange::PointerCapture {
                            task_id: *task_id,
                            captured: true,
                        });
                    }
                }
                WindowChange::Close { task_id } => self.frame_requests.closed(*task_id),
                _ => {}
            }
        }
        tracked
    }

    /// The requests that ask the guest for the frame of each window that has none yet: once
    /// when the window is open and its task's display is known, and again while none arrives,
    /// a bounded number of times.
    fn frame_asks(&mut self, now: Instant) -> Vec<TaskRequest> {
        // A window manager that never says which frames arrived could not tell when to stop.
        let Some(drawn) = &self.drawn else {
            return Vec::new();
        };
        for task_id in drawn.take_arrived() {
            self.frame_requests.arrived(task_id);
        }
        let known: BTreeSet<i32> = self
            .tasks
            .keys()
            .chain(self.overlays.keys())
            .copied()
            .collect();
        // A task that ended while its window was closing waits for nothing.
        self.frame_requests
            .retain(|task_id| known.contains(&task_id));
        let windows: BTreeSet<i32> = self
            .displays
            .keys()
            .copied()
            .filter(|task_id| self.has_window(*task_id))
            .collect();
        let (ask, given_up) = self
            .frame_requests
            .due(now, |task_id| windows.contains(&task_id));
        for task_id in given_up {
            self.notes.push(format!(
                "task {task_id}'s window got no frame after it was asked for {} times; it \
                 shows the task's next frame when its app draws",
                super::frame_requests::FRAME_ASKS
            ));
        }
        ask.into_iter()
            .map(|task_id| TaskRequest::RequestFrame { task_id })
            .collect()
    }

    fn apply_event(&mut self, event: &TaskEvent<A, P>) -> Vec<WindowChange> {
        match event {
            TaskEvent::Updated(task) if task.is_overlay() => self.overlay_updated(task),
            TaskEvent::Removed { task_id } if self.overlays.contains_key(task_id) => {
                self.displays.remove(task_id);
                self.cursors.remove(task_id);
                self.captures.remove(task_id);
                match self.overlays.remove(task_id) {
                    Some(overlay) if overlay.window => {
                        vec![WindowChange::Close { task_id: *task_id }]
                    }
                    _ => Vec::new(),
                }
            }
            // An app's name and icon belong to its program, not to a window, and the installed
            // apps to the start menu.
            TaskEvent::App(_) | TaskEvent::Installed(_) => Vec::new(),
            TaskEvent::Updated(task) if self.pending.contains_key(&task.task_id) => {
                self.tasks.insert(task.task_id, task.clone());
                if self.closing.contains(&task.task_id) {
                    return Vec::new();
                }
                let wanted = self.pending[&task.task_id];
                if window_size(&task.bounds) != wanted.size
                    || wanted
                        .density
                        .is_some_and(|density| task.density_dpi != density)
                {
                    return Vec::new();
                }
                // The guest gave the task its start size: the window opens at it, with the
                // frames the app draws at it.
                self.pending.remove(&task.task_id);
                self.open_window(task.task_id)
            }
            TaskEvent::Updated(task) if !self.tasks.contains_key(&task.task_id) => {
                self.tasks.insert(task.task_id, task.clone());
                if !A::apps().is_valid_package(&task.package_name) {
                    // No window program can be made for it, so its window would never open:
                    // said once, when the task first comes.
                    self.notes.push(format!(
                        "task {} ({:?}, {:?}) gets no window: {:?} is not a package name a \
                         window program can be made for",
                        task.task_id,
                        task.package_name,
                        window_title(task),
                        task.package_name,
                    ));
                }
                if self.closing.contains(&task.task_id) {
                    let sizing = self.sizing_for(task);
                    self.sizes.insert(task.task_id, sizing);
                    return Vec::new();
                }
                match self.opening_for(task) {
                    Some(pending) => {
                        self.pending.insert(task.task_id, pending);
                        Vec::new()
                    }
                    None => self.open_window(task.task_id),
                }
            }
            TaskEvent::Updated(task) => {
                let previous = self.tasks.insert(task.task_id, task.clone());
                let scaling = self.scaling_of(task);
                let forced = self.forced_of(task);
                let follow = match self.sizes.get_mut(&task.task_id) {
                    Some(sizing) if previous.is_some() => {
                        // Another activity on top may say otherwise about a change of density.
                        sizing.set_mode(scaling);
                        sizing.set_forced(forced);
                        let follow = sizing.guest_updated(task);
                        if let Some((asked, given)) = sizing.take_clamped() {
                            self.notes.push(format!(
                                "task {} took {}x{}, not the {}x{} its window asked for: \
                                 {} keeps it within its smallest size ({}) and its largest \
                                 ({}); the window takes the task's size",
                                task.task_id,
                                given.0,
                                given.1,
                                asked.0,
                                asked.1,
                                A::guest().name,
                                describe_size(task.min_size()),
                                describe_size(task.max_size()),
                            ));
                        }
                        if let Some((late, kept)) = sizing.take_stale() {
                            self.notes.push(format!(
                                "task {} reported {}x{}, a size its window was dragged past, \
                                 after it had reported {}x{}: the window keeps the size the \
                                 user let go at and asks {} for it again",
                                task.task_id,
                                late.0,
                                late.1,
                                kept.0,
                                kept.1,
                                A::guest().name,
                            ));
                        }
                        follow
                    }
                    _ => {
                        let sizing = self.sizing_for(task);
                        self.sizes.insert(task.task_id, sizing);
                        None
                    }
                };
                if self.closing.contains(&task.task_id) {
                    return Vec::new();
                }
                let scale = self.scale_of(task.task_id);
                let mut changes = match previous {
                    None => {
                        let mut changes = vec![
                            open(task),
                            WindowChange::CaptionTone {
                                task_id: task.task_id,
                                tone: tone_of(task),
                            },
                        ];
                        changes.extend(caption_changes(None, task, scale));
                        changes
                    }
                    Some(previous) => {
                        let mut changes = Vec::new();
                        if tone_of(&previous) != tone_of(task) {
                            changes.push(WindowChange::CaptionTone {
                                task_id: task.task_id,
                                tone: tone_of(task),
                            });
                        }
                        changes.extend(caption_changes(Some(&previous), task, scale));
                        let title = window_title(task);
                        if window_title(&previous) != title {
                            changes.push(WindowChange::Retitle {
                                task_id: task.task_id,
                                title,
                            });
                        }
                        // Another activity on top may have the window turn, or the one it
                        // turned for may have finished, which takes it back.
                        if let Some((width, height)) =
                            self.activity_switched(&previous, task, follow)
                        {
                            changes.push(WindowChange::Turn {
                                task_id: task.task_id,
                                width,
                                height,
                            });
                            self.retell_size(task.task_id);
                            // A window that keeps its shape turns it too.
                            self.aspect_turned(task.task_id, (width, height));
                        } else if let Some((width, height)) = follow {
                            changes.push(WindowChange::Resize {
                                task_id: task.task_id,
                                width,
                                height,
                            });
                            self.retell_size(task.task_id);
                        }
                        changes.extend(self.mode_changes(task.task_id, false));
                        changes
                    }
                };
                changes.extend(self.task_size_change(task.task_id));
                changes
            }
            TaskEvent::Removed { task_id } => {
                // A window its app closed opens again at the size it closed at, as one the
                // user closed does.
                self.note_closed(*task_id);
                self.displays.remove(task_id);
                self.sizes.remove(task_id);
                self.told_sizes.remove(task_id);
                self.told_modes.remove(task_id);
                self.aspects.remove(task_id);
                self.told_aspects.remove(task_id);
                self.cursors.remove(task_id);
                self.captures.remove(task_id);
                self.bands.remove(task_id);
                self.told_full_screen.remove(task_id);
                self.returns.remove(task_id);
                self.told_returns.remove(task_id);
                self.rooms.remove(task_id);
                self.told_turns.remove(task_id);
                if self.pending.remove(task_id).is_some() {
                    self.closing.remove(task_id);
                    self.tasks.remove(task_id);
                    return Vec::new();
                }
                let was_closing = self.closing.remove(task_id);
                if self.tasks.remove(task_id).is_some() && !was_closing {
                    vec![WindowChange::Close { task_id: *task_id }]
                } else {
                    Vec::new()
                }
            }
            TaskEvent::Frames {
                task_id,
                display_id,
            } => {
                if *display_id == WHOLE_SCREEN_DISPLAY {
                    // Showing it would put the guest's whole screen in a task's window.
                    if self.displays.remove(task_id).is_some() || !self.tasks.contains_key(task_id)
                    {
                        self.notes.push(format!(
                            "task {task_id}'s frames on display {display_id} are not shown: that \
                             display is the guest's whole screen"
                        ));
                    }
                    return Vec::new();
                }
                // A display carries one task's frames: the task that claimed it last.
                self.displays
                    .retain(|other, display| *display != *display_id || other == task_id);
                self.displays.insert(*task_id, *display_id);
                Vec::new()
            }
            // The task's pixels are its window's, so the cursor passes through as it is, unless
            // the window shows its task scaled.
            TaskEvent::ImeCursor { task_id, cursor } => {
                if !self.has_window(*task_id) {
                    return Vec::new();
                }
                self.cursors.insert(*task_id, *cursor);
                vec![WindowChange::ImeCursor {
                    task_id: *task_id,
                    cursor: shown_cursor(*cursor, self.scale_of(*task_id)),
                }]
            }
            TaskEvent::ImeEditor { task_id, editor } => {
                if !self.has_window(*task_id) {
                    return Vec::new();
                }
                vec![WindowChange::ImeEditor {
                    task_id: *task_id,
                    editor: editor.clone(),
                }]
            }
            // Kept for a window that opens later; passed on to one that is open.
            TaskEvent::PointerCapture { task_id, captured } => {
                let changed = if *captured {
                    self.captures.insert(*task_id)
                } else {
                    self.captures.remove(task_id)
                };
                if !changed || !self.has_window(*task_id) {
                    return Vec::new();
                }
                vec![WindowChange::PointerCapture {
                    task_id: *task_id,
                    captured: *captured,
                }]
            }
            // The window manager asks the user about it apart from the windows.
            TaskEvent::PinShortcut(_) => Vec::new(),
            // The window hosts open the app's windows that never showed
            // ([`super::window_hosts::WindowHosts::launched`]); a window that is open stays.
            TaskEvent::Launched { .. } => Vec::new(),
            // Only a window that is open takes them; nothing of them is kept.
            TaskEvent::WindowKeys(keys) if self.has_window(keys.task_id) => {
                vec![WindowChange::Keys {
                    task_id: keys.task_id,
                    key_codes: keys.key_codes.clone(),
                    down: keys.down,
                    press_id: keys.press_id,
                }]
            }
            // No window takes them: a press is answered so at once.
            TaskEvent::WindowKeys(keys) => {
                if keys.down {
                    self.key_answers.push(TaskRequest::AnswerKeys {
                        press_id: keys.press_id,
                        outcome: crate::keys::KeysOutcome::NoWindow,
                    });
                }
                Vec::new()
            }
        }
    }

    /// The task whose window shows the frames posted to `display_id`, if any. Frames for
    /// any other display are dropped.
    pub fn task_for_display(&self, display_id: u32) -> Option<i32> {
        if display_id == WHOLE_SCREEN_DISPLAY {
            return None;
        }
        self.displays
            .iter()
            .find(|(_, display)| **display == display_id)
            .map(|(task_id, _)| *task_id)
            .filter(|task_id| self.has_window(*task_id))
    }

    /// Each display whose frames a window shows, with the task that window belongs to, in
    /// display order.
    pub fn routes(&self) -> Vec<(u32, i32)> {
        let mut routes: Vec<(u32, i32)> = self
            .displays
            .iter()
            .filter(|(task_id, display)| {
                **display != WHOLE_SCREEN_DISPLAY && self.has_window(**task_id)
            })
            .map(|(task_id, display)| (*display, *task_id))
            .collect();
        routes.sort_unstable();
        routes
    }

    /// The user closed the task's window. Returns the request that asks the guest to end
    /// the task, and from now on the task has no window, even if the guest describes it
    /// again before it ends. `None` when the task has no window.
    pub fn user_closed(&mut self, task_id: i32) -> Option<TaskRequest> {
        // An overlay has no close button, and the host never ends one: its app does.
        if !self.has_window(task_id) || self.is_overlay(task_id) {
            return None;
        }
        self.note_closed(task_id);
        self.closing.insert(task_id);
        Some(TaskRequest::Close { task_id })
    }

    /// The task's window went away without the user closing it (its window program crashed),
    /// and the task goes on: its window opens again, as it first opened, with everything the
    /// new window has to be told. Nothing for a task that has no window.
    pub fn reopen(&mut self, task_id: i32) -> Vec<WindowChange> {
        if let Some(overlay) = self.overlays.get_mut(&task_id).filter(|o| o.window) {
            // The new window says which monitor it is on, and no drag of the old one goes on.
            overlay.dpi = 0;
            overlay.dragged = false;
            let changes = overlay.open_changes();
            return self.track_frames(&changes);
        }
        if !self.has_window(task_id) {
            return Vec::new();
        }
        let changes = self.open_window(task_id);
        self.track_frames(&changes)
    }

    /// The request to end a task the user closed did not reach the guest, so the task is
    /// still there: its window opens again.
    pub fn close_failed(&mut self, task_id: i32) -> Vec<WindowChange> {
        if !self.closing.remove(&task_id) {
            return Vec::new();
        }
        if !self.tasks.contains_key(&task_id) {
            return Vec::new();
        }
        let changes = self.open_window(task_id);
        self.track_frames(&changes)
    }

    /// The changes that tell the task's window its task size, limits and scale, when they
    /// differ from what it was last told. A new window was shown at the task's size, 1:1, so
    /// only a limit is news to it. A new scale also places the controls of an app that draws
    /// its own title bar again.
    fn task_size_change(&mut self, task_id: i32) -> Vec<WindowChange> {
        let Some(sizing) = self.sizes.get(&task_id) else {
            return Vec::new();
        };
        let now = (sizing.task_size(), sizing.scale());
        let told = match self.told_sizes.get(&task_id) {
            Some(told) => *told,
            None => {
                let Some(shown) = self
                    .tasks
                    .get(&task_id)
                    .map(|task| window_size(&task.bounds))
                else {
                    return Vec::new();
                };
                ((shown, None, None), (1, 1))
            }
        };
        if told == now {
            return Vec::new();
        }
        self.told_sizes.insert(task_id, now);
        let (((width, height), max, min), scale) = now;
        let mut changes = vec![WindowChange::TaskSize {
            task_id,
            width,
            height,
            max,
            min,
            scale,
        }];
        if told.1 != scale {
            if let Some(task) = self.tasks.get(&task_id).filter(|t| t.transparent_caption) {
                changes.push(caption_mode_change(task, scale));
            }
            // The editor's cursor is where the window now shows it, so the input method's
            // windows stay beside it.
            if let Some(cursor) = self.cursors.get(&task_id) {
                changes.push(WindowChange::ImeCursor {
                    task_id,
                    cursor: shown_cursor(*cursor, scale),
                });
            }
        }
        changes
    }

    /// The task's window is to hear its task's size again with the next change, as after a
    /// `Resize`, which a window takes as its task's size too. That holds only at 1:1.
    fn retell_size(&mut self, task_id: i32) {
        if let Some(told) = self.told_sizes.get_mut(&task_id) {
            if told.1 != (1, 1) {
                // No window was ever told a size of nothing, so the next one differs.
                told.0 .0 = (0, 0);
            }
        }
    }

    /// The task's window reports the scale of its monitor: the first report is the monitor
    /// it opened on, every later one a move. Returns what the window must do (take a size
    /// that keeps the app the same size to the eye, when it opened on a monitor of another
    /// scale) and the density request.
    ///
    /// A move asks for no density at once: the window shows its task scaled and hears the
    /// scale. A task that follows its monitor is asked for the new density when the move ends
    /// ([`Self::window_dragging`], or [`Self::reconfigures`] for a move outside a drag). A task
    /// whose app does not say it handles a change of density is never asked for another
    /// unless the user chose the app mode for it (the guest then recreates its activity).
    pub fn window_dpi(&mut self, task_id: i32, dpi: u32) -> (Vec<WindowChange>, Vec<TaskRequest>) {
        // An overlay is asked for no density of the task's kind: its window shows it at its
        // monitor's scale, and only an overlay of a forced app is drawn at that monitor's
        // density ([`Self::overlay_density_requests`]).
        if let Some(changes) = self.overlay_dpi(task_id, dpi) {
            return (changes, self.overlay_density_requests());
        }
        if !self.has_window(task_id) {
            return (Vec::new(), Vec::new());
        }
        let Some(sizing) = self.sizes.get_mut(&task_id) else {
            return (Vec::new(), Vec::new());
        };
        let (size, request) = sizing.dpi_reported(dpi);
        let mut changes: Vec<WindowChange> = size
            .map(|(width, height)| WindowChange::Resize {
                task_id,
                width,
                height,
            })
            .into_iter()
            .collect();
        if !changes.is_empty() {
            self.retell_size(task_id);
        }
        changes.extend(self.task_size_change(task_id));
        let mut requests: Vec<TaskRequest> = request.into_iter().collect();
        requests.extend(self.recaption(task_id));
        (changes, requests)
    }

    /// The task's window draws its title bar over its top `band.height` pixels, with its icon
    /// and its caption buttons reaching `band.start_width` and `band.end_width` in from the
    /// ends. Returns the request that gives the task a top inset of that height, and tells an
    /// app that draws its own title bar where to keep clear. The band is in the window's
    /// pixels and the inset in the task's, so a window that shows its task at another scale
    /// later gives it the inset again ([`Self::reconfigures`]).
    pub fn window_caption(&mut self, task_id: i32, band: CaptionBand) -> Vec<TaskRequest> {
        // An overlay's window has no title bar, and an overlay takes no inset.
        if !self.has_window(task_id) || self.is_overlay(task_id) {
            return Vec::new();
        }
        let scale = self.scale_of(task_id);
        let cleared = self.band_cleared(task_id);
        self.bands.insert(task_id, (band, scale, cleared));
        vec![caption_request(task_id, given_band(band, cleared), scale)]
    }

    /// The task's window opened on a monitor of `dpi`. Returns the client size it takes, the
    /// requests that have the task draw at that monitor's density, and what else the window
    /// must hear: the scale it shows a task at that keeps its density. `None` when the task
    /// has no window. For a window that opens at once in the window manager's process; every
    /// report of its monitor after this ([`Self::window_dpi`]) is a move.
    pub fn window_opened(&mut self, task_id: i32, dpi: u32) -> Option<WindowOpened> {
        if let Some(changes) = self.overlay_dpi(task_id, dpi) {
            let size = self.overlays.get(&task_id)?.window_size();
            // The size is returned; the window still has to hear its scale.
            let changes = changes
                .into_iter()
                .filter(|change| !matches!(change, WindowChange::Resize { .. }))
                .collect();
            // An overlay of a forced app that opens on a monitor of another density than its
            // task's (where the user's drag left it) is drawn at that monitor's.
            return Some((size, self.overlay_density_requests(), changes));
        }
        if !self.has_window(task_id) {
            return None;
        }
        let (size, request) = self.sizes.get_mut(&task_id)?.opened_at_once(dpi);
        // The window takes the size as it would a Resize.
        self.retell_size(task_id);
        let changes = self.task_size_change(task_id);
        let mut requests: Vec<TaskRequest> = request.into_iter().collect();
        requests.extend(self.recaption(task_id));
        Some((size, requests, changes))
    }

    /// The task's window has a client area of `view` pixels now. Returns the request that
    /// gives the task that size.
    pub fn window_resized(
        &mut self,
        task_id: i32,
        view: (u32, u32),
        now: Instant,
    ) -> Vec<TaskRequest> {
        if !self.has_window(task_id) {
            return Vec::new();
        }
        let Some(sizing) = self.sizes.get_mut(&task_id) else {
            return Vec::new();
        };
        let request = sizing.view_resized(view, now);
        if let Some(late) = sizing.take_late_echo() {
            self.notes.push(format!(
                "task {task_id}: its window reported {}x{}, a size the drag passed, after the \
                 drag ended at another; {} is not asked for it, and keeps the size the \
                 user let go at",
                late.0,
                late.1,
                A::guest().name,
            ));
        }
        request.into_iter().collect()
    }

    /// The task's window keeps the size the desktop gave it from now on (`held`: it is
    /// maximised, snapped or full screen), or takes its frames' size again. A window that
    /// keeps its size and whose task did not take it within
    /// [`SETTLE`] asks for it once more ([`Self::tick`]).
    pub fn window_held(&mut self, task_id: i32, held: bool) {
        if !self.has_window(task_id) {
            return;
        }
        if let Some(sizing) = self.sizes.get_mut(&task_id) {
            sizing.set_held(held);
        }
        // Maximised or snapped, the window keeps the place the user chose for it: it does not
        // turn back either when the activity it turned for finishes. A window that fills the
        // screen for its app's request is held too, and keeps what it turned for.
        let asks = self
            .tasks
            .get(&task_id)
            .is_some_and(Task::asks_for_full_screen);
        if held && !asks {
            if let Some(returns) = self.returns.get_mut(&task_id) {
                returns.retain(|r| r.sized_for == SizedFor::FullScreen);
            }
        }
    }

    /// The largest client area the task's window can have within its monitor's work area, with
    /// its frame around it, is `room` pixels now: it opened, moved to another monitor, or the
    /// work area or the scale changed. A window that turns takes no more than this, nor does
    /// the size its task is told in advance for a turn ([`Self::reconfigures`]).
    pub fn window_room(&mut self, task_id: i32, room: (u32, u32)) {
        if !self.has_window(task_id) || self.overlays.contains_key(&task_id) {
            return;
        }
        self.rooms.insert(task_id, (room.0.max(1), room.1.max(1)));
    }

    /// The task's window is on a monitor of `dpi` now. Returns what the window must hear (the
    /// scale it shows its task at until the task draws at that monitor's density, or for good
    /// for a task that keeps its density). The density itself is asked for when the move ends
    /// ([`Self::window_dragging`], [`Self::reconfigures`]).
    pub fn window_dpi_changed(
        &mut self,
        task_id: i32,
        dpi: u32,
    ) -> (Vec<WindowChange>, Vec<TaskRequest>) {
        if let Some(changes) = self.overlay_dpi(task_id, dpi) {
            return (changes, self.overlay_density_requests());
        }
        if !self.has_window(task_id) {
            return (Vec::new(), Vec::new());
        }
        let mut requests: Vec<TaskRequest> = self
            .sizes
            .get_mut(&task_id)
            .and_then(|sizing| sizing.dpi_changed(dpi))
            .into_iter()
            .collect();
        let changes = self.task_size_change(task_id);
        requests.extend(self.recaption(task_id));
        (changes, requests)
    }

    /// The user started or finished dragging the task's window. The sizes the window asks
    /// for while it is dragged are live; when a drag that resized the task ends, returns the
    /// request that reconfigures the task for its final size.
    ///
    /// A drag that took the window onto a monitor of another scale showed its task scaled, at
    /// the density it kept. Its end, the end of the move, asks for the monitor's density and
    /// the window's client size at it, 1:1, once however many monitors the drag crossed: the
    /// window keeps its size in pixels. A task that keeps its density is asked for neither.
    pub fn window_dragging(
        &mut self,
        task_id: i32,
        active: bool,
        now: Instant,
    ) -> Vec<TaskRequest> {
        // The user drags an overlay by its app's own drag, which may carry it onto another
        // monitor: its density is asked for once the drag ends, on the monitor it ends on.
        if let Some(overlay) = self.overlays.get_mut(&task_id).filter(|o| o.window) {
            overlay.dragged = active;
            return if active {
                Vec::new()
            } else {
                self.overlay_density_requests()
            };
        }
        if !self.has_window(task_id) {
            return Vec::new();
        }
        let Some(sizing) = self.sizes.get_mut(&task_id) else {
            return Vec::new();
        };
        let mut requests: Vec<TaskRequest> = sizing.dragging(active, now).into_iter().collect();
        // A drag that took the window onto a monitor of another scale ends the move.
        requests.extend(sizing.settle(now));
        requests
    }

    /// The task's size as the guest last reported it, which its frames and its pointer
    /// input are measured in.
    pub fn task_size(&self, task_id: i32) -> Option<(u32, u32)> {
        Some(self.sizes.get(&task_id)?.guest_size())
    }

    /// The largest client area the task's window may have, when the guest said, at the
    /// window's scale.
    pub fn max_client_size(&self, task_id: i32) -> Option<(u32, u32)> {
        self.sizes.get(&task_id)?.max_client_size()
    }

    /// Time has passed: the windows whose task did not take the size they asked for take the
    /// task's size instead. A window that keeps the size the desktop gave it ([`Self::window_held`])
    /// asks for it once more first ([`Self::reconfigures`] sends the request), and takes the
    /// task's size only if the second request goes unanswered too.
    pub fn tick(&mut self, now: Instant) -> Vec<WindowChange> {
        let mut changes = Vec::new();
        // A guest that did not give a task its start size in time: its window opens at the
        // size the task has, rather than not at all.
        let late: Vec<i32> = self
            .pending
            .iter()
            .filter(|(_, pending)| {
                pending
                    .asked
                    .is_some_and(|asked| now.saturating_duration_since(asked) >= SETTLE)
            })
            .map(|(task_id, _)| *task_id)
            .collect();
        for task_id in late {
            self.pending.remove(&task_id);
            if !self.closing.contains(&task_id) {
                changes.extend(self.open_window(task_id));
            }
        }
        let mut resized = Vec::new();
        let mut rescaled = Vec::new();
        for (task_id, sizing) in &mut self.sizes {
            if self.closing.contains(task_id) || !self.tasks.contains_key(task_id) {
                continue;
            }
            let scale = sizing.scale();
            let tick = sizing.tick(now);
            if let Some((width, height)) = sizing.take_given_up() {
                self.notes.push(format!(
                    "task {task_id}: {} did not take {width}x{height}, its window's size, \
                     though asked twice; the task is reconfigured at the size it has",
                    A::guest().name
                ));
            }
            if sizing.scale() != scale {
                // A window that waited for its task's new density in vain shows it 1:1.
                rescaled.push(*task_id);
            }
            if let Some((width, height)) = tick {
                changes.push(WindowChange::Resize {
                    task_id: *task_id,
                    width,
                    height,
                });
                resized.push(*task_id);
            }
        }
        for task_id in resized {
            self.retell_size(task_id);
            changes.extend(self.task_size_change(task_id));
        }
        for task_id in rescaled {
            changes.extend(self.task_size_change(task_id));
        }
        self.track_frames(&changes)
    }

    /// When [`tick`](Self::tick) or [`reconfigures`](Self::reconfigures) has something to do
    /// next if nothing else happens: the earliest of a start size the guest has had
    /// [`SETTLE`] to give, a window's own timers ([`WindowSizing::next_due`]) and a window's
    /// next ask for its frame. `None` while everything waits for an event: a look after each
    /// event does what that event made due.
    pub fn next_due(&self) -> Option<Instant> {
        let mut due = None;
        for pending in self.pending.values() {
            earliest(&mut due, pending.asked.map(|asked| asked + SETTLE));
        }
        for (task_id, sizing) in &self.sizes {
            if self.closing.contains(task_id) || !self.tasks.contains_key(task_id) {
                continue;
            }
            earliest(&mut due, sizing.next_due());
        }
        if self.drawn.is_some() {
            earliest(
                &mut due,
                self.frame_requests.next_due(|task_id| {
                    self.displays.contains_key(&task_id) && self.has_window(task_id)
                }),
            );
        }
        due
    }

    /// The requests that reconfigure each task for a size its window gave it live outside a
    /// drag (a maximise, a snap), now that the task has taken it, and that give the caption
    /// inset again, in the task's pixels, to a task whose window shows it at another scale
    /// than when its band was last given. Asked after every change to the tasks and at every
    /// tick.
    pub fn reconfigures(&mut self, now: Instant) -> Vec<TaskRequest> {
        let banded: Vec<i32> = self.bands.keys().copied().collect();
        let mut requests: Vec<TaskRequest> = self.caption_compat().into_iter().collect();
        requests.extend(self.caption_geometry_request());
        requests.extend(
            banded
                .into_iter()
                .filter_map(|task_id| self.recaption(task_id)),
        );
        requests.extend(self.full_screen_requests());
        requests.extend(self.return_size_requests());
        requests.extend(self.turn_size_requests());
        requests.append(&mut self.queued);
        // An overlay of a forced app whose task took another density, or whose app the user
        // set to another mode, may be drawn at its monitor's density now, or at its app's again.
        requests.extend(self.overlay_density_requests());
        requests.extend(self.size_reconfigures(now));
        requests.extend(self.frame_asks(now));
        requests
    }

    /// The request that tells the guest which apps start below the title bar, which draw in it
    /// (the guest's built-in list with the user's choices over it, split into the apps the contract
    /// is forced on and those given the desktop caption insets), and which keep their focus while
    /// another app's window has it ("keep game focus"), when the user's
    /// settings say other lists than the guest was last told. The guest settles a task's
    /// insets when the task starts, so it hears the lists before any window asks for them;
    /// empty lists are told too, since the guest may hold older ones.
    fn caption_compat(&mut self) -> Option<TaskRequest> {
        if !self.app_windows_known {
            return None;
        }
        let apps: Vec<AppWindowSettings> = self.app_windows.values().cloned().collect();
        let request = TaskRequest::CaptionCompat {
            below_title_bar: below_title_bar_packages(A::guest(), &apps),
            keep_focus: keep_focus_packages(&apps),
            title_bar_contract: title_bar_contract_packages(A::guest(), &apps),
            desktop_caption: desktop_caption_packages(A::guest(), &apps),
        };
        if self.told_below_title_bar.as_ref() == Some(&request) {
            return None;
        }
        self.told_below_title_bar = Some(request.clone());
        Some(request)
    }

    /// Notes the title bar band the platform's task windows draw on each of the host's
    /// monitors: each monitor's DPI with the band a window shows there, in its pixels. The
    /// platform says it when its window manager starts and whenever the monitors or their
    /// scales change, events its OS gives. A task drawing at a monitor's density is shown one
    /// pixel to one there, so the band is the same in the task's pixels, and the guest is told
    /// the bands by density ([`Self::reconfigures`]) when they differ from what it was last
    /// told, and again when it starts or the service comes back. It gives a task the band of its
    /// density before the task's window opens, the icon cell and the caption buttons included,
    /// so an app that decides from its first insets whether it has room in the title bar
    /// (Chrome) finds it in its first window. Two monitors of one density give one band, the
    /// first one's; a monitor that shows no band gives none.
    pub fn set_caption_geometry(&mut self, monitors: impl IntoIterator<Item = (u32, CaptionBand)>) {
        let mut bands: BTreeMap<u32, DensityCaption> = BTreeMap::new();
        for (dpi, band) in monitors {
            if band.height == 0 {
                continue;
            }
            let density = density_for_dpi(&A::guest().display, dpi);
            bands.entry(density).or_insert(DensityCaption {
                density_dpi: density,
                height: band.height,
                start_width: band.start_width,
                end_width: band.end_width,
                app_drawn_height: band.app_drawn_height,
            });
        }
        let bands: Vec<DensityCaption> = bands.into_values().collect();
        if bands != self.caption_geometry {
            self.caption_geometry = bands;
            self.caption_geometry_told = false;
        }
    }

    /// The request that tells the guest the title bar band at each density, when it was not
    /// told the bands as they are now.
    fn caption_geometry_request(&mut self) -> Option<TaskRequest> {
        if self.caption_geometry_told || self.caption_geometry.is_empty() {
            return None;
        }
        self.caption_geometry_told = true;
        Some(TaskRequest::CaptionGeometry {
            bands: self.caption_geometry.clone(),
        })
    }

    /// The caption inset again, when `task_id`'s window shows its task at another scale than
    /// the one its band was last given at.
    fn recaption(&mut self, task_id: i32) -> Option<TaskRequest> {
        if !self.has_window(task_id) {
            return None;
        }
        let scale = self.scale_of(task_id);
        let cleared = self.band_cleared(task_id);
        let (band, given, given_cleared) = self.bands.get_mut(&task_id)?;
        if *given == scale && *given_cleared == cleared {
            return None;
        }
        *given = scale;
        *given_cleared = cleared;
        Some(caption_request(task_id, given_band(*band, cleared), scale))
    }

    /// The requests that tell each task with a window where a clear full screen request of its
    /// app shows, when that differs from what it was last told: the guest keeps a task that
    /// leaves freeform for fullscreen inside its window, at the size it had, only when the
    /// user's setting says so.
    fn full_screen_requests(&mut self) -> Vec<TaskRequest> {
        let mut requests = Vec::new();
        for task_id in self.windows() {
            let Some(task) = self.tasks.get(&task_id) else {
                continue;
            };
            let in_window = full_screen_place(
                crate::tasks::FullScreenRequest::Explicit,
                self.app_windows.get(&task.package_name),
                self.fullscreen_defaults,
            ) == Some(FullScreenPlace::Window);
            // The guest lets every task fill the screen until it is told otherwise.
            let told = self
                .told_full_screen
                .get(&task_id)
                .copied()
                .unwrap_or(false);
            if told != in_window {
                self.told_full_screen.insert(task_id, in_window);
                requests.push(TaskRequest::SetFullScreen { task_id, in_window });
            }
        }
        requests
    }

    /// Whether `task_id` is given no title band: its app asks to fill the screen. Its window
    /// either fills the monitor with no title bar, or keeps its title bar over an app drawn to
    /// the window's edges, as the user's setting for that kind of request says.
    fn band_cleared(&self, task_id: i32) -> bool {
        self.tasks
            .get(&task_id)
            .is_some_and(Task::asks_for_full_screen)
    }

    /// Whether `task`'s window fills its monitor for a clear request of its app to fill the
    /// screen: the window takes another size for the activity that asks.
    fn fills_screen_for(&self, task: &Task) -> bool {
        task.fullscreen_request == FullScreenRequest::Explicit
            && self.full_screen_place_of(task) == Some(FullScreenPlace::Screen)
    }

    /// What another activity on top of the task changes in its window's size, now that the
    /// guest reports `task` after `previous`. Returns the client size the window turns to, in
    /// its pixels, when it turns.
    ///
    /// - A clear request to fill the screen, shown on the whole screen: the task is to return to
    ///   the size it had before when the activity that asked finishes, so that the activity
    ///   below comes back unchanged and is not relaunched. The window itself follows the full
    ///   screen as before.
    /// - An activity that declares another fixed orientation than the window has: the window
    ///   turns, and the task returns to the size it had when that activity finishes. A window
    ///   that is maximised or snapped (it keeps the size the desktop gave it), dragged, in
    ///   picture-in-picture or asked to fill the screen does not turn.
    /// - The guest gave the task the size it was told in advance for a turn, as an activity of
    ///   the other orientation started on it: the window turns to that size.
    /// - The guest gave the task the size from before the turn, as the activity the window
    ///   turned for finished: the window turns back.
    ///
    /// `follow` is the client size the window takes for a size the guest gave its task on its
    /// own, not one the window asked for.
    fn activity_switched(
        &mut self,
        previous: &Task,
        task: &Task,
        follow: Option<(u32, u32)>,
    ) -> Option<(u32, u32)> {
        let task_id = task.task_id;
        let was_full = self.fills_screen_for(previous);
        let is_full = self.fills_screen_for(task);
        let size = window_size(&task.bounds);
        let returns = self.returns.entry(task_id).or_default();
        if is_full && !was_full {
            returns.push(ReturnSize {
                sized_for: SizedFor::FullScreen,
                size: window_size(&previous.bounds),
            });
            return None;
        }
        if was_full && !is_full {
            // The request ended: the activity that asked finished, and the guest returned the
            // task before the one below resumed, or the app ended it. Either way its window
            // leaves the full screen as before, and the size is no longer the one to return to.
            if let Some(at) = returns
                .iter()
                .rposition(|r| r.sized_for == SizedFor::FullScreen)
            {
                returns.truncate(at);
            }
            return None;
        }
        if is_full || task.asks_for_full_screen() || task.picture_in_picture {
            return None;
        }
        let scale = self.scale_of(task_id);
        let returns = self.returns.entry(task_id).or_default();
        let before = window_size(&previous.bounds);
        if let Some(top) = returns.last().copied() {
            if let SizedFor::Orientation(turned) = top.sized_for {
                // By the size's shape rather than the orientation the guest reports, which may
                // reach the host a report after the size.
                if orientation_of(size) != turned && size == top.size && size != before {
                    returns.pop();
                    return Some(to_window_size(size, scale));
                }
            }
        }
        // The guest gave the task, on its own, the size it was told in advance as an activity
        // of the other orientation started on it, before that activity was first laid out: the
        // window turns to the size the guest reports, which the activity already has. A window
        // that turned itself first asked the guest for its new size, which is no turn of the
        // guest's.
        let shape = orientation_of(size);
        if let Some(view) = follow {
            if shape != TaskOrientation::Unspecified
                && orientation_of(before) != shape
                && self.told_turns.get(&task_id) == Some(&size)
            {
                self.returns.entry(task_id).or_default().push(ReturnSize {
                    sized_for: SizedFor::Orientation(shape),
                    size: before,
                });
                return Some(view);
            }
        }
        if task.orientation == previous.orientation
            || task.orientation == TaskOrientation::Unspecified
        {
            return None;
        }
        let sizing = self.sizes.get(&task_id)?;
        if sizing.held() || sizing.is_dragging() {
            return None;
        }
        let shape = orientation_of(sizing.view());
        if shape == task.orientation || shape == TaskOrientation::Unspecified {
            return None;
        }
        let turned = self.turned_view(task_id)?;
        self.returns.entry(task_id).or_default().push(ReturnSize {
            sized_for: SizedFor::Orientation(task.orientation),
            size: before,
        });
        Some(turned)
    }

    /// The client size `task_id`'s window takes when it turns: its client area on its side,
    /// within what the guest can draw and within its monitor's work area, its shape kept.
    fn turned_view(&self, task_id: i32) -> Option<(u32, u32)> {
        let sizing = self.sizes.get(&task_id)?;
        let view = sizing.view();
        let mut turned = (view.1, view.0);
        if let Some(max) = sizing.max_client_size() {
            turned = fit_within(turned, max);
        }
        if let Some(room) = self.rooms.get(&task_id) {
            turned = fit_within(turned, *room);
        }
        Some(turned)
    }

    /// The size, in its pixels, `task_id` is to take when an activity that declares a fixed
    /// orientation its size does not have starts on it, so that the window turns without that
    /// activity being relaunched; `None` while the window may not turn. It does not turn while
    /// it keeps the size the desktop gave it (maximised, snapped, full screen), while the user
    /// drags it, in picture-in-picture, while its app asks to fill the screen, or when it is
    /// square.
    fn turn_size(&self, task_id: i32) -> Option<(u32, u32)> {
        let task = self.tasks.get(&task_id)?;
        let sizing = self.sizes.get(&task_id)?;
        if sizing.held()
            || sizing.is_dragging()
            || task.picture_in_picture
            || task.asks_for_full_screen()
            || orientation_of(sizing.view()) == TaskOrientation::Unspecified
        {
            return None;
        }
        let turned = self.turned_view(task_id)?;
        let scale = sizing.scale();
        // The task's size, shown at the window's scale, must not come back larger than the
        // window may be, or the window would shrink and ask the task for another size.
        let length = |window: u32| {
            let mut length = to_task_length(window, scale).max(1);
            while length > 1 && to_window_size((length, length), scale).0 > window {
                length -= 1;
            }
            length
        };
        Some((length(turned.0), length(turned.1)))
    }

    /// The requests that give each task with a window the size it takes when an activity of the
    /// other orientation starts on it ([`Self::turn_size`]), when that differs from what it was
    /// last told; 0 by 0 while its window may not turn.
    fn turn_size_requests(&mut self) -> Vec<TaskRequest> {
        let mut requests = Vec::new();
        for task_id in self.windows() {
            if self.overlays.contains_key(&task_id) {
                continue;
            }
            let wanted = self.turn_size(task_id).unwrap_or((0, 0));
            let told = self.told_turns.get(&task_id).copied().unwrap_or((0, 0));
            if told != wanted {
                self.told_turns.insert(task_id, wanted);
                requests.push(TaskRequest::SetTurnSize {
                    task_id,
                    width: wanted.0,
                    height: wanted.1,
                });
            }
        }
        requests
    }

    /// The requests that give each task with a window the size it returns to when the activity
    /// on top of it finishes, when that differs from what it was last told: the size from
    /// before its window took another size for that activity, or none.
    fn return_size_requests(&mut self) -> Vec<TaskRequest> {
        let mut requests = Vec::new();
        for task_id in self.windows() {
            if self.overlays.contains_key(&task_id) {
                continue;
            }
            let wanted = self
                .returns
                .get(&task_id)
                .and_then(|returns| returns.last())
                .map_or((0, 0), |r| r.size);
            let told = self.told_returns.get(&task_id).copied().unwrap_or((0, 0));
            if told != wanted {
                self.told_returns.insert(task_id, wanted);
                requests.push(TaskRequest::SetReturnSize {
                    task_id,
                    width: wanted.0,
                    height: wanted.1,
                });
            }
        }
        requests
    }

    fn size_reconfigures(&mut self, now: Instant) -> Vec<TaskRequest> {
        let mut requests = Vec::new();
        let forced: BTreeMap<i32, bool> = self
            .pending
            .keys()
            .filter_map(|task_id| {
                Some((*task_id, self.opening_forced_of(self.tasks.get(task_id)?)))
            })
            .collect();
        for (task_id, pending) in &mut self.pending {
            if pending.asked.is_none() && !self.closing.contains(task_id) {
                pending.asked = Some(now);
                // The density first: the size is the one the task has at it.
                if let Some(density) = pending.density {
                    requests.push(TaskRequest::SetDensity {
                        task_id: *task_id,
                        density_dpi: density,
                        forced: forced.get(task_id).copied().unwrap_or(false),
                    });
                }
                requests.push(TaskRequest::Resize {
                    task_id: *task_id,
                    width: pending.size.0,
                    height: pending.size.1,
                    live: false,
                });
            }
        }
        for (task_id, sizing) in &mut self.sizes {
            if self.closing.contains(task_id) || !self.tasks.contains_key(task_id) {
                continue;
            }
            // A move outside a drag has ended: the task takes its monitor's density at the
            // window's size, after the window has taken the size the desktop gave it.
            requests.extend(sizing.settle(now));
            // The guest's display grew under a window it was too small for.
            requests.extend(sizing.limit_grown(now));
            // A window that keeps its size asks once more for the size its task did not take.
            if let Some(retry) = sizing.retry() {
                if let TaskRequest::Resize { width, height, .. } = retry {
                    self.notes.push(format!(
                        "task {task_id}: {} did not take {width}x{height} within {} s; its \
                         window keeps that size (maximised, snapped or full screen), so it is \
                         asked once more",
                        A::guest().name,
                        SETTLE.as_secs()
                    ));
                }
                requests.push(retry);
            }
            requests.extend(sizing.reconfigure(now));
        }
        requests
    }

    /// Forgets every task, as when the service went away, and closes every window.
    pub fn reset(&mut self) -> Vec<WindowChange> {
        let changes: Vec<WindowChange> = self
            .windows()
            .into_iter()
            .map(|task_id| WindowChange::Close { task_id })
            .collect();
        // The guest keeps the bounds these windows have now for their apps' next tasks.
        for change in &changes {
            if let WindowChange::Close { task_id } = change {
                self.note_closed(*task_id);
            }
        }
        self.tasks.clear();
        self.displays.clear();
        self.closing.clear();
        self.sizes.clear();
        self.told_sizes.clear();
        self.pending.clear();
        self.queued.clear();
        self.told_modes.clear();
        self.aspects.clear();
        self.told_aspects.clear();
        self.cursors.clear();
        self.captures.clear();
        self.bands.clear();
        self.told_full_screen.clear();
        self.returns.clear();
        self.told_returns.clear();
        self.told_turns.clear();
        self.overlays.clear();
        self.frame_requests.clear();
        // The service that comes back may have a guest that was never told.
        self.told_below_title_bar = None;
        self.caption_geometry_told = false;
        changes
    }

    /// Makes the windows match `current`, the guest's tasks as a new watch reports them:
    /// windows of tasks that are gone close, and the others are kept and brought up to
    /// date.
    pub fn sync(&mut self, current: &[TaskEvent<A, P>]) -> Vec<WindowChange> {
        let present: BTreeSet<i32> = current
            .iter()
            .filter_map(|event| match event {
                TaskEvent::Updated(task) => Some(task.task_id),
                _ => None,
            })
            .collect();
        let mut changes: Vec<WindowChange> = self
            .windows()
            .into_iter()
            .filter(|task_id| !present.contains(task_id))
            .map(|task_id| WindowChange::Close { task_id })
            .collect();
        self.tasks.retain(|task_id, _| present.contains(task_id));
        self.closing.retain(|task_id| present.contains(task_id));
        self.sizes.retain(|task_id, _| present.contains(task_id));
        self.told_sizes
            .retain(|task_id, _| present.contains(task_id));
        self.pending.retain(|task_id, _| present.contains(task_id));
        self.told_modes
            .retain(|task_id, _| present.contains(task_id));
        self.aspects.retain(|task_id, _| present.contains(task_id));
        self.told_aspects
            .retain(|task_id, _| present.contains(task_id));
        self.cursors.retain(|task_id, _| present.contains(task_id));
        // A new watch says again which tasks hold pointer capture, right after its tasks: until
        // it does, no window holds the pointer for one.
        let released: Vec<i32> = std::mem::take(&mut self.captures)
            .into_iter()
            .filter(|task_id| present.contains(task_id) && self.has_window(*task_id))
            .collect();
        changes.extend(
            released
                .into_iter()
                .map(|task_id| WindowChange::PointerCapture {
                    task_id,
                    captured: false,
                }),
        );
        self.bands.retain(|task_id, _| present.contains(task_id));
        self.overlays.retain(|task_id, _| present.contains(task_id));
        self.frame_requests
            .retain(|task_id| present.contains(&task_id));
        self.told_full_screen.clear();
        self.returns.retain(|task_id, _| present.contains(task_id));
        // The guest that the new watch reads may have lost what it was told.
        self.told_returns.clear();
        self.told_turns.clear();
        // A new watch may be of a guest that started again and was never told.
        self.told_below_title_bar = None;
        self.caption_geometry_told = false;
        self.displays.clear();
        for event in current {
            changes.extend(self.apply(event));
        }
        changes
    }
}
