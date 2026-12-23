//! An app's window host on macOS: the process that owns the app's task windows.
//!
//! Each app's bundle runs a copy of the subsystem's window host program, so the Dock shows the
//! app as itself, with its own icon, apart from every other app. The window host connects to
//! the window manager over a Unix socket and is told which windows to show; each task's frames
//! arrive in an `IOSurface` the window manager writes, handed over as a Mach port
//! ([`super::surface_port`]), and are shown from it on the GPU. The windows' input goes to the
//! guest through what the subsystem hands over ([`MacHostRun`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::compositor::caption::CaptionBand;
use crate::compositor::display_model::DisplayModel;
use crate::compositor::dock_menu::DockShortcuts;
use crate::compositor::window_hosts::{
    connect_window_host, report_to_wire, to_host_from_wire, FromHost, ToHost,
};
use crate::compositor::window_mode::WindowMode;
use crate::compositor::window_tasks::WindowTasks;
use crate::drag::DragConnection;
use crate::drag::{DragOffer, DragOut};
use crate::ime::ImeCursor;
use crate::input::InputEvent;
use crate::key_map::KeyMapModel;
use crate::key_map::MapEnd;
use crate::key_map_follow::KeyMapFeed;
use crate::program_names::names;
use crate::records::AppPlaces;
use dsx_protocol::window_host::types::{envelope::Body, Attach, FramePresented, WindowCovered};
use dsx_protocol::window_host::{decode, encode_body};
use dsx_transport::{Connector, FrameSender};
use objc2::msg_send;
use objc2::runtime::AnyObject;

use super::surface::Surface;
use super::surface_port::receive_surfaces;
use super::title_bar::back_keys;
use super::window::{TaskWindow, WindowEvents};
use super::window_menu_bar::{self as window_menu, WindowMenuItem};
use super::{menu_bar, screenshot};
use crate::input::view::InputSink;
use crate::objc::{class, ns_string, on_main};

/// How long the connection's opening may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

type Reports = Arc<Mutex<Box<dyn FrameSender>>>;

fn report(reports: &Reports, message: FromHost) {
    if let Ok(mut sender) = reports.lock() {
        let _ = sender.send(&encode_body(report_to_wire(&message)));
    }
}

struct Events {
    task_id: i32,
    reports: Reports,
    /// The windows' input, for the back button's keys.
    input: Sender<InputEvent>,
    /// Whether the window manager was last told the window is covered; a window that opens
    /// is not.
    covered: bool,
}

/// The host's clock, in milliseconds of the system's uptime, which wraps: the clock of the
/// events AppKit gives.
fn uptime_ms() -> u32 {
    unsafe {
        let Ok(info) = class(c"NSProcessInfo") else {
            return 0;
        };
        let info: *mut AnyObject = msg_send![info, processInfo];
        let uptime: f64 = msg_send![info, systemUptime];
        ((uptime * 1000.0) as u64 & u64::from(u32::MAX)) as u32
    }
}

impl WindowEvents for Events {
    fn resized(&mut self, pixels: (u32, u32)) {
        report(
            &self.reports,
            FromHost::Resized {
                task_id: self.task_id,
                width: pixels.0,
                height: pixels.1,
            },
        );
    }

    fn close_requested(&mut self) {
        report(
            &self.reports,
            FromHost::Closed {
                task_id: self.task_id,
            },
        );
    }

    fn focused(&mut self, focused: bool) {
        // The title bar's cells dim with the window's title.
        super::key_map::title_look_changed(self.task_id);
        if !focused {
            // The keys' releases go to another window now: the key map's touches lift.
            super::key_map::ended(self.task_id, MapEnd::FocusLost);
        }
        report(
            &self.reports,
            FromHost::Focus {
                task_id: self.task_id,
                focused,
            },
        );
    }

    fn scale_changed(&mut self, scale: f64) {
        super::key_map::window_changed(self.task_id);
        report(
            &self.reports,
            FromHost::Dpi {
                task_id: self.task_id,
                dpi: (scale * 96.0).round() as u32,
            },
        );
        // Reported from inside a window call the state is busy with: the window then takes
        // the scale with its next frame instead.
        STATE.with(|state| {
            if let Ok(mut state) = state.try_borrow_mut() {
                if let Some(window) = state.windows.get_mut(&self.task_id) {
                    window.set_scale(scale);
                }
            }
        });
    }

    fn shown(&mut self, shown: bool) {
        // The key map's overlay goes with the window into the Dock, and comes back with it.
        super::key_map::window_changed(self.task_id);
        if !shown {
            // A window in the Dock shows no frames: its surfaces go, and the window manager
            // stops sending frames until it comes back.
            let task_id = self.task_id;
            on_main(move || {
                STATE.with(|state| {
                    if let Ok(mut state) = state.try_borrow_mut() {
                        state.textures.retain(|_, (task, _)| *task != task_id);
                    }
                })
            });
        }
        report(
            &self.reports,
            FromHost::Shown {
                task_id: self.task_id,
                shown,
            },
        );
    }

    fn covered(&mut self, covered: bool) {
        // Told once for each change, so Android trims the app of a window the user cannot see
        // and keeps it again once the window can be seen.
        if covered == self.covered {
            return;
        }
        self.covered = covered;
        if let Ok(mut sender) = self.reports.lock() {
            let _ = sender.send(&encode_body(Body::WindowCovered(WindowCovered {
                task_id: self.task_id,
                covered,
            })));
        }
    }

    fn view_changed(&mut self) {
        // The key map's overlay follows the view's size.
        super::key_map::window_changed(self.task_id);
        // Called from inside a window call the state is busy with (the window resized
        // itself): that call takes the new size itself.
        let task_id = self.task_id;
        STATE.with(|state| {
            if let Ok(mut state) = state.try_borrow_mut() {
                window_view_changed(&mut state, task_id);
            }
        });
    }

    fn size_for(&mut self, proposed: (u32, u32)) -> Option<(u32, u32)> {
        STATE.with(|state| {
            let mut state = state.try_borrow_mut().ok()?;
            state.windows.get_mut(&self.task_id)?.size_for(proposed)
        })
    }

    fn dragging(&mut self, dragging: bool) {
        if dragging {
            // A move or a resize by the pointer takes the keys and buttons until it ends: what
            // the key map holds lifts.
            super::key_map::ended(self.task_id, MapEnd::SystemLoop);
        }
        report(
            &self.reports,
            FromHost::Dragging {
                task_id: self.task_id,
                dragging,
            },
        );
    }

    fn title_look(&mut self) {
        super::key_map::title_look_changed(self.task_id);
    }

    fn caption(&mut self, band: CaptionBand) {
        // The key map's HUD starts below the band, so it moves when the band changes.
        super::key_map::window_changed(self.task_id);
        report(
            &self.reports,
            FromHost::Caption {
                task_id: self.task_id,
                band,
            },
        );
    }

    fn back_pressed(&mut self) {
        // Through the same path as the keyboard's keys, so Back reaches the task as a key.
        for key in back_keys(self.task_id, uptime_ms()) {
            let _ = self.input.send(InputEvent::Key(key));
        }
    }
}

type Cursors = Arc<Mutex<HashMap<i32, ImeCursor>>>;

/// The editor focused in each task, as the agent last described it.
type Editors = Arc<Mutex<HashMap<i32, crate::ime::ImeEditor>>>;

struct Input {
    task_id: i32,
    events: Sender<InputEvent>,
    cursors: Cursors,
    editors: Editors,
    files: Sender<PathBuf>,
    drags: Sender<DragOut>,
}

impl InputSink for Input {
    fn input(&mut self, event: InputEvent) {
        let _ = self.events.send(event);
    }

    fn files_dropped(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            let _ = self.files.send(path);
        }
    }

    fn ime_cursor(&self) -> Option<ImeCursor> {
        self.cursors.lock().ok()?.get(&self.task_id).copied()
    }

    fn ime_editor(&self) -> Option<crate::ime::ImeEditor> {
        self.editors.lock().ok()?.get(&self.task_id).cloned()
    }

    fn drag_left(&mut self, x: f32, y: f32) {
        let _ = self.drags.send(DragOut {
            task_id: self.task_id,
            x,
            y,
            tool: dsx_protocol::control::PointerTool::Mouse as i32,
            pointer_id: 0,
        });
    }
}

#[derive(Default)]
struct State {
    windows: HashMap<i32, TaskWindow>,
    /// Each frame texture, by its ID: the task it is for and its surface.
    textures: HashMap<u64, (i32, Surface)>,
    /// Surfaces that came as Mach ports before their `FrameTexture`, by texture ID.
    arrived: HashMap<u64, Surface>,
    /// Textures announced before their surface's Mach port came: the task of each.
    awaited: HashMap<u64, i32>,
    reports: Option<Reports>,
    input: Option<Sender<InputEvent>>,
    files: Option<Sender<PathBuf>>,
    drags: Option<Sender<DragOut>>,
    cursors: Cursors,
    editors: Editors,
    /// Where the screen the app's last window closed on is remembered, and the app.
    records: Option<(Arc<dyn AppPlaces>, String)>,
    /// The shape each window keeps while its app cannot be resized, as the window manager said.
    aspects: HashMap<i32, Option<crate::compositor::aspect::Aspect>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Starts an app's drag out of task `task_id`'s window on the desktop, or ends it in the
/// guest when it cannot start. On the main thread.
fn start_drag(task_id: i32, offer: DragOffer, client: Box<dyn DragConnection + Send>) {
    let drag_id = offer.drag_id;
    let mut client = Some(client);
    let started = STATE.with(|state| -> Result<(), String> {
        let state = state
            .try_borrow()
            .map_err(|_| "the windows are busy".to_string())?;
        let window = state
            .windows
            .get(&task_id)
            .ok_or_else(|| "the window has closed".to_string())?;
        let client = client.take().ok_or_else(|| "no connection".to_string())?;
        let guest = guest().ok_or_else(|| "the window host has not started".to_string())?;
        crate::input::drag_source::begin(window.view(), offer, client, guest.name)
    });
    if let Err(why) = started {
        names().log(&format!(
            "the drag out of task {task_id} did not start: {why}"
        ));
        if let Some(mut client) = client {
            let _ = client.end_drag(drag_id, false);
        }
    }
}

fn show(task_id: i32, title: &str, size: (u32, u32), focused: bool) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        if let Some(window) = state.windows.get(&task_id) {
            window.set_title(title);
            if focused {
                window.activate();
            }
            return;
        }
        let (Some(reports), Some(input), Some(files), Some(drags)) = (
            state.reports.clone(),
            state.input.clone(),
            state.files.clone(),
            state.drags.clone(),
        ) else {
            return;
        };
        let events = Box::new(Events {
            task_id,
            reports,
            input: input.clone(),
            covered: false,
        });
        let sink = Box::new(Input {
            task_id,
            events: input,
            cursors: Arc::clone(&state.cursors),
            editors: Arc::clone(&state.editors),
            files,
            drags,
        });
        // The window opens on the screen the app's last window closed on, while it is
        // connected: the one the window manager sized the task for.
        let last = state
            .records
            .as_ref()
            .and_then(|(places, package)| places.monitor(package));
        let Some(guest) = guest() else {
            return;
        };
        let opened = TaskWindow::open(
            guest.model,
            task_id,
            title,
            size,
            last.as_deref(),
            events,
            sink,
        );
        match opened {
            Ok(window) => {
                // What follows a window's opening (the starting window fading out over it), in
                // the same turn of the main thread that put it on screen.
                (guest.window_opened)();
                if focused {
                    window.activate();
                }
                super::key_map::window_opened(task_id, window.view());
                state.windows.insert(task_id, window);
            }
            Err(why) => names().log(&format!("the window of task {task_id} did not open: {why}")),
        }
    });
}

/// Task `task_id`'s window may have a new size: it shows a frame kept for it.
fn window_view_changed(state: &mut State, task_id: i32) {
    let State {
        windows,
        textures,
        reports,
        ..
    } = state;
    if let Some(window) = windows.get_mut(&task_id) {
        window.view_changed(&|texture_id| textures.get(&texture_id).map(|(_, surface)| surface));
        report_held(reports.as_ref(), task_id, window);
        report_room(reports.as_ref(), task_id, window);
    }
}

/// Tells the window manager how large the window can turn on its screen, when that changed.
fn report_room(reports: Option<&Reports>, task_id: i32, window: &mut TaskWindow) {
    if let (Some((width, height)), Some(reports)) = (window.room_change(), reports) {
        report(
            reports,
            FromHost::Room {
                task_id,
                width,
                height,
            },
        );
    }
}

/// Watches the accessibility display options for as long as the window host runs: when the
/// user turns Reduce motion on or off, the key map's press effects and knob follow at once.
fn watch_reduce_motion() {
    use block2::RcBlock;
    use objc2::rc::Retained;
    unsafe {
        let Ok(workspaces) = class(c"NSWorkspace") else {
            return;
        };
        let workspace: *mut AnyObject = msg_send![workspaces, sharedWorkspace];
        let Ok(queues) = class(c"NSOperationQueue") else {
            return;
        };
        let main_queue: *mut AnyObject = msg_send![queues, mainQueue];
        if workspace.is_null() || main_queue.is_null() {
            return;
        }
        // The workspace posts it on its own notification centre, not the default one.
        let center: *mut AnyObject = msg_send![workspace, notificationCenter];
        if center.is_null() {
            return;
        }
        let changed = RcBlock::new(|_note: *mut AnyObject| {
            super::key_map::reduced_motion_changed();
        });
        let none: *mut AnyObject = std::ptr::null_mut();
        let observer: Option<Retained<AnyObject>> = msg_send![
            center,
            addObserverForName: &*ns_string("NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification"),
            object: none,
            queue: main_queue,
            usingBlock: &*changed
        ];
        // The window host watches until it quits, which ends the process.
        std::mem::forget(observer);
    }
}

/// Watches the screens for as long as the window host runs: when the Dock or the menu bar
/// changes a screen's visible frame, or the screens are arranged anew, each window may turn to
/// another size there, and says so.
fn watch_screen_parameters() {
    use block2::RcBlock;
    use objc2::rc::Retained;
    unsafe {
        let Ok(centers) = class(c"NSNotificationCenter") else {
            return;
        };
        let center: *mut AnyObject = msg_send![centers, defaultCenter];
        let Ok(queues) = class(c"NSOperationQueue") else {
            return;
        };
        let main_queue: *mut AnyObject = msg_send![queues, mainQueue];
        if center.is_null() || main_queue.is_null() {
            return;
        }
        let changed = RcBlock::new(|_note: *mut AnyObject| {
            STATE.with(|state| {
                let Ok(mut state) = state.try_borrow_mut() else {
                    return;
                };
                let State {
                    windows, reports, ..
                } = &mut *state;
                for (task_id, window) in windows.iter_mut() {
                    report_room(reports.as_ref(), *task_id, window);
                }
            });
        });
        let none: *mut AnyObject = std::ptr::null_mut();
        let observer: Option<Retained<AnyObject>> = msg_send![
            center,
            addObserverForName: &*ns_string("NSApplicationDidChangeScreenParametersNotification"),
            object: none,
            queue: main_queue,
            usingBlock: &*changed
        ];
        // The window host watches until it quits, which ends the process.
        std::mem::forget(observer);
    }
}

/// Tells the window manager when the window starts or stops keeping the size it was given
/// (zoomed or in full screen).
/// Which of the app's windows take no input, by task: each one a dialog of the system about
/// its task is open over, as the core's rule says ([`owner_takes_input`]). `windows` are the
/// app's windows: each one's task and, for a dialog's window, the task it is about.
fn blocked_windows(windows: &[(i32, Option<i32>)]) -> Vec<(i32, bool)> {
    use crate::compositor::overlay_windows::owner_takes_input;
    let owners: Vec<i32> = windows.iter().filter_map(|(_, owner)| *owner).collect();
    windows
        .iter()
        .map(|(task_id, _)| {
            (
                *task_id,
                !owner_takes_input(*task_id, owners.iter().copied()),
            )
        })
        .collect()
}

/// Blocks the input of each window a dialog of the system is open over, and gives it back to
/// each one whose dialogs all went. Called when a dialog opens, changes owner or closes.
fn block_owners(windows: &HashMap<i32, TaskWindow>) {
    let shown: Vec<(i32, Option<i32>)> = windows
        .iter()
        .map(|(task_id, window)| (*task_id, window.dialog_owner()))
        .collect();
    for (task_id, blocked) in blocked_windows(&shown) {
        if let Some(window) = windows.get(&task_id) {
            window.set_input_blocked(blocked);
        }
    }
}

fn report_held(reports: Option<&Reports>, task_id: i32, window: &mut TaskWindow) {
    if let (Some(held), Some(reports)) = (window.held_change(), reports) {
        report(reports, FromHost::Held { task_id, held });
    }
}

fn handle(message: ToHost) {
    match message {
        ToHost::Show {
            task_id,
            title,
            width,
            height,
            focused,
        } => show(task_id, &title, (width, height), focused),
        ToHost::Retitle { task_id, title } => STATE.with(|state| {
            if let Some(window) = state.borrow().windows.get(&task_id) {
                window.set_title(&title);
            }
        }),
        ToHost::Resize {
            task_id,
            width,
            height,
        } => STATE.with(|state| {
            let mut state = state.borrow_mut();
            if let Some(window) = state.windows.get_mut(&task_id) {
                window.resize_to((width, height));
            }
            window_view_changed(&mut state, task_id);
        }),
        ToHost::Turn {
            task_id,
            width,
            height,
        } => STATE.with(|state| {
            let mut state = state.borrow_mut();
            if let Some(window) = state.windows.get_mut(&task_id) {
                window.turn_to((width, height));
            }
            window_view_changed(&mut state, task_id);
        }),
        ToHost::Close { task_id } => STATE.with(|state| {
            super::key_map::window_closed(task_id);
            let mut state = state.borrow_mut();
            state.aspects.remove(&task_id);
            // The app's next window opens on the screen this one closes on.
            if let (Some(window), Some((places, package))) =
                (state.windows.get(&task_id), state.records.as_ref())
            {
                if let Some(id) = window.screen_id() {
                    if let Err(why) = places.remember_monitor(package, &id) {
                        names().log(&format!("the screen of task {task_id}'s window: {why}"));
                    }
                }
            }
            state.windows.remove(&task_id);
            // A dialog of the system that went gives its owner's input back.
            block_owners(&state.windows);
            state.textures.retain(|_, (task, _)| *task != task_id);
            state.awaited.retain(|_, task| *task != task_id);
            if state.windows.is_empty() {
                // The app has no window left: its Dock icon goes with this process.
                quit();
            }
        }),
        ToHost::TaskSize {
            task_id,
            min,
            max,
            scale,
            ..
        } => STATE.with(|state| {
            if let Some(window) = state.borrow().windows.get(&task_id) {
                window.set_limits(min, max);
            }
            // The layer and the pointer take the scale; AppKit calls nothing back for it.
            if let Ok(mut state) = state.try_borrow_mut() {
                if let Some(window) = state.windows.get_mut(&task_id) {
                    window.set_frame_scale(scale);
                    window.set_frame_limit(max);
                }
            }
        }),
        ToHost::ImeCursor { task_id, cursor } => STATE.with(|state| {
            if let Ok(mut cursors) = state.borrow().cursors.lock() {
                cursors.insert(task_id, cursor);
            }
        }),
        // The window's input method reads it at its next call.
        ToHost::ImeEditor { task_id, editor } => STATE.with(|state| {
            // Typing into a text field of the game turns its key map off until the field loses
            // the focus.
            super::key_map::text_field(task_id, editor.kind.takes_text());
            if let Ok(mut editors) = state.borrow().editors.lock() {
                editors.insert(task_id, editor);
            }
        }),
        // macOS draws the title bar and its buttons in the system's own colors.
        ToHost::CaptionTone { task_id, tone } => STATE.with(|state| {
            if let Some(window) = state.borrow().windows.get(&task_id) {
                window.set_caption_tone(tone);
            }
        }),
        ToHost::Mode {
            task_id,
            mode,
            resizable,
            // The window uses the system's own full screen, whose title bar macOS itself
            // shows at the top edge, so the top edge reveal setting has nothing to turn off.
            ..
        } => STATE.with(|state| {
            let mut state = state.borrow_mut();
            let State {
                windows, reports, ..
            } = &mut *state;
            if let Some(window) = windows.get_mut(&task_id) {
                if mode == WindowMode::Overlay {
                    // An app overlay window: borderless, above the others, and never resized
                    // by the user or sent to full screen.
                    window.set_overlay();
                    return;
                }
                window.set_resizable(resizable);
                window.set_picture_in_picture(mode == WindowMode::PictureInPicture);
                window.set_full_screen(mode == WindowMode::Fullscreen);
                window.view_changed(&|_| None);
                report_held(reports.as_ref(), task_id, window);
            }
        }),
        // A window that keeps its shape: AppKit keeps every resize to its ratio.
        ToHost::Aspect { task_id, aspect } => STATE.with(|state| {
            if let Some(window) = state.borrow().windows.get(&task_id) {
                window.set_aspect(aspect);
            }
            state.borrow_mut().aspects.insert(task_id, aspect);
        }),
        // The key map hears the controllers through this window host's own GameController
        // observers, as they change, while its window is the key window.
        ToHost::Pad { .. } => {}
        ToHost::Overlay {
            task_id,
            left,
            top,
            display,
            focusable,
            touchable,
            owner_task_id,
        } => STATE.with(|state| {
            let mut state = state.borrow_mut();
            // A dialog of the system about one of the app's tasks goes over that task's window;
            // any other overlay where its app has it.
            let owner = (owner_task_id != 0)
                .then(|| state.windows.get(&owner_task_id))
                .flatten()
                .map(|owner| owner.ns_window() as *const AnyObject);
            if let Some(window) = state.windows.get_mut(&task_id) {
                match owner {
                    // SAFETY: the owner's window stays in the state on this thread meanwhile.
                    Some(owner) => unsafe {
                        window.own_dialog(owner_task_id, &*owner, focusable, touchable)
                    },
                    None => window.place_overlay((left, top), display, touchable),
                }
            }
            block_owners(&state.windows);
        }),
        // An app that starts below the title bar gets the standard one; every other window
        // has the unified title bar, whose name is hidden while the app draws its own. A forced
        // window changes nothing here: this title bar has no icon cell to leave out.
        ToHost::CaptionMode {
            task_id,
            app_drawn,
            interactive,
            below,
            forced: _,
        } => STATE.with(|state| {
            if let Some(window) = state.borrow_mut().windows.get_mut(&task_id) {
                window.set_title_bar(app_drawn, below, interactive);
            }
        }),
        ToHost::CaptionBack { task_id, back } => STATE.with(|state| {
            if let Some(window) = state.borrow().windows.get(&task_id) {
                window.set_back(back);
            }
        }),
        ToHost::AppColor { color, .. } => super::key_map::app_color(color),
        // The window's view holds the pointer for the app's capture while it is the key window.
        ToHost::PointerCapture { task_id, captured } => {
            let view = STATE.with(|state| {
                state
                    .borrow()
                    .windows
                    .get(&task_id)
                    .map(|window| window.view() as *const objc2::runtime::AnyObject)
            });
            // SAFETY: the window, and its view, stay in the state on this thread meanwhile;
            // the state is not borrowed while the view sends the app's input on.
            if let Some(view) = view.and_then(|view| unsafe { view.as_ref() }) {
                crate::input::view::pointer_capture(view, captured);
            }
        }
        // `dsa key`: the window's key map takes the keys as the keyboard's; the window is not
        // made the key window or brought forward for them.
        ToHost::Keys {
            task_id,
            key_codes,
            down,
            press_id,
        } => {
            let (view, reports) = STATE.with(|state| {
                let state = state.borrow();
                (
                    state
                        .windows
                        .get(&task_id)
                        .map(|window| window.view() as *const objc2::runtime::AnyObject),
                    state.reports.clone(),
                )
            });
            // SAFETY: the window, and its view, stay in the state on this thread meanwhile;
            // the state is not borrowed while the view sends the keys on.
            let outcome = match view.and_then(|view| unsafe { view.as_ref() }) {
                Some(view) => crate::input::view::press_keys(view, &key_codes, down),
                None => crate::keys::KeysOutcome::NoWindow,
            };
            // The press is answered at once with how the window took it.
            if let (true, Some(reports)) = (down, reports) {
                report(
                    &reports,
                    FromHost::KeysAnswered {
                        task_id,
                        press_id,
                        outcome,
                    },
                );
            }
        }
        // The window host's `WindowTasks` took it before it reached this thread, so the
        // window's input goes to the task it shows; the window itself shows the same.
        ToHost::ShownTask { .. } => {}
        ToHost::AppMenu { new_window } => menu_bar::set_new_window(new_window),
        ToHost::AppIcon { icon_png, .. } => set_dock_icon(&icon_png),
        // The media buttons are a Windows taskbar preview's; macOS has no such preview.
        ToHost::AppMedia { .. } => {}
    }
}

/// Shows `png` as the app's icon in the Dock and the app switcher at once, when the guest
/// gives a new one while the app's windows are open. The bundle's own icon takes it the next
/// time the bundle is made.
fn set_dock_icon(png: &[u8]) {
    use objc2::rc::{Allocated, Retained};
    let Ok(data) = crate::objc::ns_data(png) else {
        return;
    };
    // SAFETY: AppKit calls on the main thread, where the window host handles its messages,
    // on objects that live through them.
    unsafe {
        let Ok(image_class) = class(c"NSImage") else {
            return;
        };
        let image: Allocated<AnyObject> = msg_send![image_class, alloc];
        let image: Option<Retained<AnyObject>> = msg_send![image, initWithData: &*data];
        let Some(image) = image else {
            return;
        };
        let Ok(app_class) = class(c"NSApplication") else {
            return;
        };
        let app: *mut AnyObject = msg_send![app_class, sharedApplication];
        if !app.is_null() {
            let _: () = msg_send![app, setApplicationIconImage: &*image];
        }
    }
}

/// The task of the app's front window, which the Window menu's entries act on.
fn front_task(state: &State) -> Option<i32> {
    unsafe {
        let app: *mut AnyObject = msg_send![class(c"NSApplication").ok()?, sharedApplication];
        let front: *mut AnyObject = msg_send![app, mainWindow];
        if front.is_null() {
            return None;
        }
        state
            .windows
            .iter()
            .find(|(_, window)| std::ptr::eq(window.ns_window(), front as *const AnyObject))
            .map(|(task_id, _)| *task_id)
    }
}

/// Whether a task window is in front, for the Window menu's Android entries.
/// How the front window turns between portrait and landscape, while its app cannot be resized
/// ([`crate::compositor::window_menu::turn_item`]); `None` otherwise, and in full screen.
fn front_turn() -> Option<crate::compositor::window_menu::TurnItem> {
    STATE.with(|state| {
        let state = state.try_borrow().ok()?;
        let task_id = front_task(&state)?;
        let window = state.windows.get(&task_id)?;
        if window.is_full_screen() {
            return None;
        }
        crate::compositor::window_menu::turn_item(state.aspects.get(&task_id).copied().flatten())
    })
}

fn has_front_task() -> bool {
    STATE.with(|state| {
        state
            .try_borrow()
            .is_ok_and(|state| front_task(&state).is_some())
    })
}

/// The user chose an Android entry of the Window menu (or of the band's context menu): the
/// window host takes a screenshot itself, and the window manager carries out the rest.
fn menu_chosen(item: WindowMenuItem) {
    STATE.with(|state| {
        let Ok(state) = state.try_borrow() else {
            return;
        };
        let Some(task_id) = front_task(&state) else {
            return;
        };
        if item == WindowMenuItem::KeyMapping {
            super::key_map::toggle_editor(task_id);
            return;
        }
        if item == WindowMenuItem::Screenshot {
            if let Err(why) = screenshot(&state, task_id) {
                names().log(&format!("the screenshot was not taken: {why}"));
            }
            return;
        }
        if let (Some(action), Some(reports)) = (window_menu::action(item), &state.reports) {
            report(reports, FromHost::MenuChosen { task_id, action });
        }
    });
}

/// Takes a screenshot of task `task_id`'s window: the frame it shows, without the band of an
/// app's own title bar. The frame is read here, while its surface holds it; it is encoded and
/// saved on a thread of its own.
fn screenshot(state: &State, task_id: i32) -> Result<(), String> {
    let window = state.windows.get(&task_id).ok_or("the window has closed")?;
    let (texture_id, content) = window
        .shown_frame()
        .ok_or("the app has not drawn its window yet")?;
    let (_, surface) = state
        .textures
        .get(&texture_id)
        .ok_or("the window's frame is gone")?;
    let band = window.band_rows_in_frame();
    let shot = surface
        .read(|pixels, stride| screenshot::app_content(pixels, stride, content, band))?
        .ok_or("the window shows nothing under its title bar")?;
    screenshot::take(shot);
    Ok(())
}

/// How many surfaces a task's frames use at once; older ones are let go.
const SURFACES_PER_TASK: usize = 2;

/// Takes `surface` as texture `texture_id` of task `task_id`, letting go of the task's
/// surfaces the window manager no longer uses.
fn keep_texture(state: &mut State, task_id: i32, texture_id: u64, surface: Surface) {
    state.textures.insert(texture_id, (task_id, surface));
    let mut ids: Vec<u64> = state
        .textures
        .iter()
        .filter(|(_, (task, _))| *task == task_id)
        .map(|(id, _)| *id)
        .collect();
    ids.sort_unstable();
    let extra = ids.len().saturating_sub(SURFACES_PER_TASK);
    for id in &ids[..extra] {
        state.textures.remove(id);
    }
}

/// From now on task `task_id`'s frames may arrive in texture `texture_id`: the surface with
/// global ID `handle`, or, when `handle` is 0, the surface sent as a Mach port.
fn texture(task_id: i32, texture_id: u64, handle: u64) {
    if handle == 0 {
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            match state.arrived.remove(&texture_id) {
                Some(surface) => keep_texture(&mut state, task_id, texture_id, surface),
                None => {
                    state.awaited.insert(texture_id, task_id);
                }
            }
        });
        return;
    }
    match u32::try_from(handle)
        .map_err(|_| format!("{handle} is not a frame surface ID"))
        .and_then(Surface::lookup)
    {
        Ok(surface) => STATE.with(|state| {
            keep_texture(&mut state.borrow_mut(), task_id, texture_id, surface);
        }),
        Err(why) => names().log(&format!("task {task_id}'s frames cannot be shown: {why}")),
    }
}

/// A surface came as a Mach port for texture `texture_id`.
fn surface_arrived(texture_id: u64, surface: Surface) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        match state.awaited.remove(&texture_id) {
            Some(task_id) => keep_texture(&mut state, task_id, texture_id, surface),
            None => {
                // Its FrameTexture is still on the way. Only the newest few are kept, so a
                // surface whose announcement never comes is not held for long.
                if state.arrived.len() >= 2 * SURFACES_PER_TASK {
                    state.arrived.clear();
                }
                state.arrived.insert(texture_id, surface);
            }
        }
    });
}

fn frame(task_id: i32, texture_id: u64, sequence: u64, content: (u32, u32)) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let State {
            windows,
            textures,
            reports,
            ..
        } = &mut *state;
        if let (Some(window), Some((_, surface))) =
            (windows.get_mut(&task_id), textures.get(&texture_id))
        {
            if let Err(why) = window.present_surface(texture_id, surface, content) {
                names().log(&format!("a frame of task {task_id} was not shown: {why}"));
            }
        }
        // Answered whether or not it was shown, so the window manager is never held up.
        if let Some(reports) = reports {
            if let Ok(mut sender) = reports.lock() {
                let _ = sender.send(&encode_body(Body::FramePresented(FramePresented {
                    task_id,
                    sequence,
                })));
            }
        }
    });
}

fn quit() {
    unsafe {
        if let Ok(app_class) = class(c"NSApplication") {
            let app: *mut AnyObject = msg_send![app_class, sharedApplication];
            let _: () = msg_send![app, terminate: std::ptr::null::<AnyObject>()];
        }
    }
}

/// Sends the windows' input to the guest until every sender is gone. Each event names the
/// window it was made in, and goes to the task that window shows now, as the tasks say.
pub type ServeInput = Box<dyn FnOnce(Receiver<InputEvent>, WindowTasks) + Send>;

/// What starts an app's drag out of a window on the desktop, on the main thread: the window's
/// ID, the app's offer and the connection that reads it.
pub type StartDrag = Arc<dyn Fn(i32, DragOffer, Box<dyn DragConnection + Send>) + Send + Sync>;

/// What asks whether the app drags out of a window, for each press that left one (by the
/// window's ID), about the task the window shows now, and starts each offered drag.
pub type AskDrags = Box<dyn FnOnce(Receiver<DragOut>, WindowTasks, StartDrag) + Send>;

/// The guest the task windows show: its display numbers, its name, and what follows a task
/// window's opening (the subsystem's starting window fading out).
#[derive(Clone, Copy)]
pub struct HostGuest {
    pub model: &'static DisplayModel,
    pub name: &'static str,
    pub window_opened: fn(),
}

static GUEST: OnceLock<HostGuest> = OnceLock::new();

/// The guest, as [`run_window_host`] was given it, which is before any window opens.
fn guest() -> Option<HostGuest> {
    GUEST.get().copied()
}

/// What a subsystem hands its window host.
pub struct MacHostRun {
    /// Reaches the window manager's socket.
    pub connector: Box<dyn Connector>,
    /// What the window host says of itself once connected.
    pub attach: Attach,
    /// The build it names itself by.
    pub build: &'static str,
    /// The window manager's Mach service, which hands over the frame surfaces.
    pub surface_service: &'static str,
    pub guest: HostGuest,
    /// What is remembered of the app's last window, when it can be.
    pub records: Option<Arc<dyn AppPlaces>>,
    /// Sends the windows' input to the guest; on a thread of its own.
    pub serve_input: ServeInput,
    /// Opens each file dropped on a window in the app; on a thread of its own.
    pub open_files: Box<dyn FnOnce(Receiver<PathBuf>) + Send>,
    /// Asks about the drags out of the windows; on a thread of its own.
    pub ask_drags: AskDrags,
    /// The app's keyboard to touch maps, when they can be followed.
    pub key_maps: Option<Box<dyn KeyMapFeed>>,
    pub key_map_model: &'static KeyMapModel,
    /// Listens to the game controllers, once the key maps run.
    pub listen_to_pads: Box<dyn FnOnce()>,
    /// The app's shortcuts in its Dock menu.
    pub dock_shortcuts: Box<dyn DockShortcuts>,
}

/// Runs the window host until the window manager lets it go, on the main thread, which runs
/// the application's run loop.
pub fn run_window_host(host: MacHostRun) -> Result<(), String> {
    if !crate::objc::is_main_thread() {
        return Err("the window host must run on the main thread".into());
    }
    if GUEST.set(host.guest).is_err() {
        return Err("the window host runs already".into());
    }
    let package = host.attach.package_name.clone();
    // The frame surfaces come as Mach ports where the window manager has its Mach service;
    // otherwise by their global IDs, and nothing more is needed here. The hello goes before
    // the `Attach`, so the window manager has this program's port before it knows the program
    // and hands it its first surface; it waits for the port only while the hello it has
    // already been sent is still being filed.
    let surfaces = receive_surfaces(
        host.surface_service,
        names().program,
        |texture_id, surface| on_main(move || surface_arrived(texture_id, surface)),
    );
    if let Err(why) = surfaces {
        names().log(&format!("{why}; frames come by their global surface IDs"));
    }
    let mut connector = host.connector;
    let mut connection = connector
        .connect(CONNECT_TIMEOUT)
        .map_err(|e| format!("the window manager is not running: {e}"))?;
    connect_window_host(&mut *connection, host.build, host.attach, CONNECT_TIMEOUT)?;
    let sender = connection
        .try_clone_sender()
        .ok_or("the window manager's connection cannot be shared")?;
    let reports: Reports = Arc::new(Mutex::new(sender));

    // The task each window shows, which what the windows send the guest itself goes to.
    let tasks = WindowTasks::new();
    let (input, input_events) = channel();
    let input_tasks = tasks.clone();
    let serve_input = host.serve_input;
    std::thread::Builder::new()
        .name(names().thread("input"))
        .spawn(move || serve_input(input_events, input_tasks))
        .map_err(|e| format!("the window input could not start: {e}"))?;

    let (files, dropped) = channel::<PathBuf>();
    let open_files = host.open_files;
    std::thread::Builder::new()
        .name(names().thread("files"))
        .spawn(move || open_files(dropped))
        .map_err(|e| format!("the file drop could not start: {e}"))?;

    // An offer becomes an AppKit drag on the main thread.
    let (drags, left) = channel::<DragOut>();
    let drag_tasks = tasks.clone();
    let ask_drags = host.ask_drags;
    let start: StartDrag =
        Arc::new(|window, offer, client| on_main(move || start_drag(window, offer, client)));
    std::thread::Builder::new()
        .name(names().thread("drags"))
        .spawn(move || ask_drags(left, drag_tasks, start))
        .map_err(|e| format!("the drags out of the windows could not start: {e}"))?;

    let maps_run =
        super::key_map::start(&package, host.key_maps, input.clone(), host.key_map_model);
    if maps_run {
        (host.listen_to_pads)();
    }

    // Where each window's display is in its refresh, for the guest's vsync.
    let presented_reports = reports.clone();
    super::presented::set_report(Box::new(move |task_id, since_vblank, period| {
        report(
            &presented_reports,
            FromHost::Presented {
                task_id,
                since_vblank,
                period,
            },
        );
    }));
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.reports = Some(reports);
        state.input = Some(input);
        state.files = Some(files);
        state.drags = Some(drags);
        state.records = host.records.map(|places| (places, package.clone()));
    });
    watch_screen_parameters();
    watch_reduce_motion();

    std::thread::Builder::new()
        .name(names().thread("messages"))
        .spawn(move || loop {
            let received = match connection.recv(None) {
                Ok(received) => received,
                Err(_) => {
                    // The window manager went away: so do the windows.
                    on_main(quit);
                    return;
                }
            };
            let Ok(envelope) = decode(&received) else {
                continue;
            };
            let Some(body) = envelope.body else { continue };
            match body {
                Body::FrameTexture(t) => {
                    on_main(move || texture(t.task_id, t.texture_id, t.handle))
                }
                Body::Frame(f) => {
                    on_main(move || frame(f.task_id, f.texture_id, f.sequence, (f.width, f.height)))
                }
                body => {
                    if let Some(message) = to_host_from_wire(&body) {
                        // Before the windows act on it, so what they send next goes where it
                        // now belongs.
                        tasks.follow(&message);
                        on_main(move || handle(message));
                    }
                }
            }
        })
        .map_err(|e| format!("the window manager's messages could not be read: {e}"))?;

    // The menu bar, with the guest's window menu's entries in its Window menu. New Window
    // shows once the window manager says the app supports several windows.
    if let Err(why) = menu_bar::install(false, menu_chosen, has_front_task, front_turn) {
        names().log(&format!("the menu bar is incomplete: {why}"));
    }
    // The Dock menu, with the app's shortcuts.
    if let Err(why) = super::dock_menu::install(host.dock_shortcuts) {
        names().log(&format!("the Dock menu has no shortcuts: {why}"));
    }

    unsafe {
        let app_class = class(c"NSApplication")?;
        let app: *mut AnyObject = msg_send![app_class, sharedApplication];
        // A regular app: in the Dock, with a menu bar, taking the keyboard.
        let _: bool = msg_send![app, setActivationPolicy: 0isize];
        let _: () = msg_send![app, activateIgnoringOtherApps: true];
        let _: () = msg_send![app, run];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr41_a_system_dialog_does_not_block_input_to_other_tasks() {
        // Firefox's task 42 with its ANR dialog (overlay 0x40000000), and its task 43.
        let windows = [(42, None), (43, None), (0x4000_0000, Some(42))];
        let blocked = blocked_windows(&windows);
        assert!(blocked.contains(&(42, true)));
        assert!(blocked.contains(&(43, false)));
        // The dialog's own window takes input.
        assert!(blocked.contains(&(0x4000_0000, false)));
        // Once the dialog is gone (Wait), its app's window takes input again.
        assert_eq!(
            blocked_windows(&[(42, None), (43, None)]),
            vec![(42, false), (43, false)]
        );
    }
}
