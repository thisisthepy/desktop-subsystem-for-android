//! The keyboard to touch map on an app's windows: the window host's side of
//! [`dsa_host_core::key_map_windows::KeyMapWindows`].
//!
//! The window host watches the user's maps on the service's local API
//! ([`dsa_host_core::key_map_follow`]), so the Games page's switch, an import or a deletion
//! reaches open windows the moment it is made. What the map does with each key and mouse
//! button, the shortcuts, the editor and what shows over the game are core's; this file is the
//! AppKit part. Each task view hands its keys and its right, middle, back and forward buttons
//! here before the input method or the app sees them ([`key`], [`mouse`]); a key the map takes
//! never makes text or reaches the app, and its touches go to the guest as multi-touch pointer
//! events in the task's own pixels.
//!
//! On a Mac, Command takes Ctrl's place in the shortcuts, as in every Mac app: Command+Shift+K
//! turns the map on or off, Command+Shift+H shows or hides the key hints, and Command+Shift+E
//! (or the Window menu's Key Mapping) opens the editor over the game, and Command+Shift+M turns
//! the mouse view on or off: the task view then locks its pointer (the same lock an app's
//! pointer capture takes) and hands the mouse's motion back here. The events after which a
//! window can no longer count on hearing a release (it stops being the key window, the user
//! moves or resizes it, a menu of the window takes the pointer, it closes) lift the map's
//! touches once. AppKit gives a button's release to the view that saw its press, wherever the
//! pointer is then, so a mapped button never needs the mouse taken.
//!
//! The hints, the editor and the notes are painted by core into a layer over the task's frame,
//! with Core Text's text, which exists only while something shows on it. The touches that come
//! later (a swipe's steps, a repeat's taps) and a note's end are due at the times core says,
//! and the main queue is woken for the earliest of them, never on a timer of its own.
//!
//! While a text field of the app has the focus, the map takes no key, so the user can type.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use dsa_host_core::ime::{ImeEditor, ImeEvent};
use dsa_host_core::input::InputEvent;
use dsa_host_core::key_map::{EditorPart, KeyMap, MapEnd, Modifiers, PadInput, ShortcutStyle};
use dsa_host_core::key_map_follow::{self, Connect, KeyMapSaver, Log};
use dsa_host_core::key_map_overlay::{paint_prims, paint_prims_with_icons, TextImage};
use dsa_host_core::key_map_theme::{KeyMapLook, TitleIcon};
use dsa_host_core::key_map_windows::{
    EditorCommand, EditorMenu, EditorMenuEntry, Effects, FileAsk, KeyMapWindows, MouseState,
    TaskFrame,
};
use dsa_host_core::ui_text::key_map::{hud_text, key_map_text};
use dsa_host_unix::socket::UnixLocalConnector;
use dsa_transport::Connector;
use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::sel;

use crate::input::view;
use crate::objc::{class, ns_string, on_main, CGPoint, CGRect, CGSize};

/// The build the window host names itself by when it watches and saves the maps.
const BUILD: &str = "dsa-app-window key map";

/// `NSEventModifierFlagShift`, `Control`, `Option` and `Command`.
const FLAG_SHIFT: u64 = 1 << 17;
const FLAG_CONTROL: u64 = 1 << 18;
const FLAG_OPTION: u64 = 1 << 19;
const FLAG_COMMAND: u64 = 1 << 20;

/// Above the task's frame (0) and the fill under the title bar (10).
const OVERLAY_Z: f64 = 20.0;

/// One task window.
struct Window {
    view: Retained<AnyObject>,
    /// The layer over the frame, while something shows on it.
    overlay: Option<Retained<AnyObject>>,
    /// The title bar's key map cells while the app has a map: the accessory's controller, its
    /// view, the layer they are drawn on, and the cells as laid out in its pixels.
    cells: Option<TitleCells>,
}

/// The title bar's key map cells of one window.
struct TitleCells {
    controller: Retained<AnyObject>,
    view: Retained<AnyObject>,
    layer: Retained<AnyObject>,
    /// The cells, in the view's pixels from its top left, and the display's scale.
    laid_out: dsa_host_core::key_map_hud::KeyMapCells,
    offset: i32,
    scale: f64,
}

/// The height of the title bar's key map cells' band, in points.
const CELLS_BAND: u32 = 28;

/// The windows' maps on the main thread.
struct State {
    package: String,
    host: KeyMapWindows<i32>,
    saver: KeyMapSaver,
    events: Sender<InputEvent>,
    windows: HashMap<i32, Window>,
    /// When the main queue is woken next for the map, if it is.
    wake_at: Option<Instant>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// The command chosen in the editor's menu, while it is open.
    static CHOSEN: Cell<Option<isize>> = const { Cell::new(None) };
    /// The face of the HUD being laid out and drawn: its design's.
    static FACE: Cell<dsa_host_core::key_map_theme::Face> =
        const { Cell::new(dsa_host_core::key_map_theme::Face::Mono) };
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGBitmapContextGetData(context: *mut c_void) -> *mut c_void;
    fn CGBitmapContextCreateImage(context: *mut c_void) -> *mut c_void;
    fn CGContextRelease(context: *mut c_void);
    fn CGImageRelease(image: *mut c_void);
    fn CGPathCreateWithRect(rect: CGRect, transform: *const c_void) -> *mut c_void;
    fn CGPathRelease(path: *mut c_void);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CFRange {
    location: isize,
    length: isize,
}

#[repr(C)]
struct CTParagraphStyleSetting {
    spec: u32,
    value_size: usize,
    value: *const c_void,
}

#[link(name = "CoreText", kind = "framework")]
extern "C" {
    fn CTFramesetterCreateWithAttributedString(string: *const c_void) -> *const c_void;
    fn CTFramesetterSuggestFrameSizeWithConstraints(
        framesetter: *const c_void,
        range: CFRange,
        attributes: *const c_void,
        constraints: CGSize,
        fit: *mut CFRange,
    ) -> CGSize;
    fn CTFramesetterCreateFrame(
        framesetter: *const c_void,
        range: CFRange,
        path: *const c_void,
        attributes: *const c_void,
    ) -> *const c_void;
    fn CTFrameDraw(frame: *const c_void, context: *mut c_void);
    fn CTParagraphStyleCreate(
        settings: *const CTParagraphStyleSetting,
        count: usize,
    ) -> *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(object: *const c_void);
}

extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(
        when: u64,
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

/// `kCGImageAlphaOnly`, `kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little`.
const ALPHA_ONLY: u32 = 7;
const PREMULTIPLIED_BGRA: u32 = 2 | (2 << 12);
/// `kCTParagraphStyleSpecifierAlignment` and `kCTTextAlignmentCenter`.
const ALIGNMENT: u32 = 0;
const CENTRE: u8 = 2;
/// The longest side of a text image; the overlay's text never needs more.
const MAX_TEXT_SIDE: f64 = 4096.0;

/// Starts the key map for the windows of `package` on the main thread: a thread watches the
/// maps on the local API at `host_api` and hands each change to the main thread. The map's
/// touches go out through `events`, as the windows' own input does.
pub fn start(package: &str, host_api: PathBuf, events: Sender<InputEvent>) {
    // The watch is made again when the service's socket appears in its folder.
    let starts = Box::new(dsa_host_unix::socket_starts::SocketStarts::new(
        host_api.clone(),
    ));
    let connect: Connect = Arc::new(move || -> Box<dyn Connector> {
        Box::new(UnixLocalConnector {
            path: host_api.clone(),
        })
    });
    let log: Log = Arc::new(|line: &str| eprintln!("dsa-app-window: {line}"));
    let on_maps =
        Box::new(|maps: Vec<KeyMap>, look: KeyMapLook| on_main(move || maps_arrived(maps, look)));
    let saver = KeyMapSaver::new(Arc::clone(&connect), BUILD, Arc::clone(&log));
    if let Err(why) = key_map_follow::follow(
        connect,
        starts,
        BUILD,
        "dsa-app-window-key-map",
        on_maps,
        saver.clone(),
        log,
    ) {
        eprintln!("dsa-app-window: key map: could not start watching the maps: {why}");
        return;
    }
    let language = crate::ui_language::current();
    let text = key_map_text(language);
    // The controllers are heard in this window host too, on the main queue as
    // GameController says they change: the key window's map works the controls bound to them.
    // They reach Android through the window manager, as before.
    let (signals, _) = dsa_host_core::gamepads::pad_signals();
    let changes = std::sync::Mutex::new(dsa_host_core::gamepads::PadChanges::default());
    crate::devices::gamepads::start(signals.with_listener(Arc::new(move |pads: &[_]| {
        let changed = changes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .changed(pads);
        for (pad_input, connected) in changed {
            pad(pad_input, connected);
        }
    })));
    let mut host = KeyMapWindows::new(ShortcutStyle::Command, text)
        .with_words(hud_text(language))
        .with_language(language);
    // SAFETY: reads a property of the shared workspace on the main thread.
    host.set_reduced_motion(unsafe { reduce_motion() });
    // The HUD sizes its boxes by what Core Text lays out, as the overlay draws it.
    host.set_text_measure(std::rc::Rc::new(CoreTextMeasure));
    STATE.with(|state| {
        *state.borrow_mut() = Some(State {
            package: package.to_string(),
            host,
            saver,
            events,
            windows: HashMap::new(),
            wake_at: None,
        });
    });
}

/// Runs `f` on the state, unless there is none or it is in use (a call made from inside
/// another, which then has already acted). A panic never unwinds into AppKit.
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        STATE.with(|state| match state.try_borrow_mut() {
            Ok(mut state) => state.as_mut().map(f),
            Err(_) => None,
        })
    }))
    .ok()
    .flatten()
}

/// Where each window's task frame is: the whole of its view, from the top left.
fn frame_of(windows: &HashMap<i32, Window>, task_id: i32) -> Option<TaskFrame> {
    windows
        .get(&task_id)
        .map(|window| view::task_frame(&window.view))
}

/// Runs one call of core's with the windows' frames, then does what it asked for.
fn call(
    f: impl FnOnce(&mut KeyMapWindows<i32>, &dyn Fn(i32) -> Option<TaskFrame>) -> Effects<i32>,
) {
    with_state(|state| {
        let out = {
            let State { host, windows, .. } = &mut *state;
            let frame = |task_id: i32| frame_of(windows, task_id);
            f(host, &frame)
        };
        state.apply(out);
    });
}

/// A task window opened, showing `view`.
pub fn window_opened(task_id: i32, view: &AnyObject) {
    // SAFETY: `view` is a live view of this thread; retaining it keeps it so.
    let Some(view) = (unsafe { Retained::retain(view as *const AnyObject as *mut AnyObject) })
    else {
        return;
    };
    with_state(|state| {
        state.windows.insert(
            task_id,
            Window {
                view,
                overlay: None,
                cells: None,
            },
        );
        let package = state.package.clone();
        let out = state.host.window_opened(task_id, &package, task_id);
        state.apply(out);
    });
}

/// A task window is closing: its touches lift and its overlay goes.
pub fn window_closed(task_id: i32) {
    with_state(|state| {
        let out = {
            let State { host, windows, .. } = &mut *state;
            let frame = |task_id: i32| frame_of(windows, task_id);
            host.window_closed(task_id, &frame)
        };
        state.send(&out);
        if let Some(window) = state.windows.remove(&task_id) {
            if let Some(overlay) = window.overlay {
                // SAFETY: a layer of this thread.
                unsafe { remove_layer(&overlay) };
            }
        }
        state.schedule();
    });
}

/// The service's maps arrived: every window takes the one of its app.
fn maps_arrived(maps: Vec<KeyMap>, look: KeyMapLook) {
    call(|host, frame| {
        let mut out = host.set_look(&look);
        out.extend(host.set_maps(&maps, frame));
        out
    });
}

/// The app gave its task a colour of its own (0xAARRGGBB, 0 for none): the title bar's key map
/// buttons take their accent from it, and macOS's accent colour while it has none.
pub fn app_color(color: u32) {
    with_state(|state| {
        let package = state.package.clone();
        let own = (color >> 24 != 0).then_some(color & 0x00ff_ffff);
        let out = state.host.set_app_color(&package, own);
        state.apply(out);
    });
}

/// The accessibility setting "Reduce motion" changed: a press then only flashes, and the
/// knob does not spring. The window host calls it from the workspace's notification.
pub fn reduced_motion_changed() {
    // SAFETY: reads a property of the shared workspace on the main thread.
    let reduced = unsafe { reduce_motion() };
    call(|host, _| host.set_reduced_motion(reduced));
}

/// Whether the user asked macOS to reduce motion.
///
/// # Safety
///
/// Runs on the main thread.
unsafe fn reduce_motion() -> bool {
    let Ok(workspace) = class(c"NSWorkspace") else {
        return false;
    };
    let shared: *mut AnyObject = msg_send![workspace, sharedWorkspace];
    if shared.is_null() {
        return false;
    }
    let reduced: Bool = msg_send![shared, accessibilityDisplayShouldReduceMotion];
    reduced.as_bool()
}

/// The SF Symbol of a title bar icon, as coverage `side` pixels square.
fn symbol_image(icon: TitleIcon, side: u32) -> Option<TextImage> {
    if side == 0 {
        return None;
    }
    // SAFETY: AppKit and Core Graphics calls on objects made and released here, on the main
    // thread.
    unsafe {
        let image: *mut AnyObject = msg_send![
            class(c"NSImage").ok()?,
            imageWithSystemSymbolName: &*ns_string(icon.sf_symbol()),
            accessibilityDescription: std::ptr::null::<AnyObject>()
        ];
        if image.is_null() {
            return None;
        }
        let side = side as usize;
        let mut alpha = vec![0u8; side * side];
        let context = CGBitmapContextCreate(
            alpha.as_mut_ptr() as *mut c_void,
            side,
            side,
            8,
            side,
            std::ptr::null_mut(),
            ALPHA_ONLY,
        );
        if context.is_null() {
            return None;
        }
        let graphics: *mut AnyObject = msg_send![
            class(c"NSGraphicsContext").ok()?,
            graphicsContextWithCGContext: context,
            flipped: Bool::NO
        ];
        if !graphics.is_null() {
            let _: () = msg_send![class(c"NSGraphicsContext").ok()?, saveGraphicsState];
            let _: () = msg_send![class(c"NSGraphicsContext").ok()?, setCurrentContext: graphics];
            // The symbol keeps its own proportions, centred in the square.
            let size: CGSize = msg_send![image, size];
            let fit = (side as f64 / size.width.max(size.height).max(1.0)).min(64.0);
            let (w, h) = (size.width * fit, size.height * fit);
            let rect = CGRect {
                origin: CGPoint {
                    x: (side as f64 - w) / 2.0,
                    y: (side as f64 - h) / 2.0,
                },
                size: CGSize {
                    width: w,
                    height: h,
                },
            };
            let _: () = msg_send![image, drawInRect: rect];
            let _: () = msg_send![class(c"NSGraphicsContext").ok()?, restoreGraphicsState];
        }
        CGContextRelease(context);
        Some(TextImage {
            width: side as u32,
            height: side as u32,
            alpha,
        })
    }
}

/// Shows the open or save panel the editor's header asked for and does what the user picked:
/// reads a profile into the editor over `task_id`'s window, or writes the exported one.
fn ask_file(host: &mut KeyMapWindows<i32>, task_id: i32, ask: FileAsk) -> Effects<i32> {
    // SAFETY: AppKit's panels, run modally on the main thread.
    unsafe {
        let save = matches!(ask, FileAsk::Export { .. });
        let Ok(panels) = class(if save { c"NSSavePanel" } else { c"NSOpenPanel" }) else {
            return Effects::default();
        };
        let panel: *mut AnyObject = if save {
            msg_send![panels, savePanel]
        } else {
            msg_send![panels, openPanel]
        };
        if panel.is_null() {
            return Effects::default();
        }
        if let FileAsk::Export { name, .. } = &ask {
            let _: () = msg_send![panel, setNameFieldStringValue: &*ns_string(name)];
        }
        let answer: isize = msg_send![panel, runModal];
        // NSModalResponseOK.
        if answer != 1 {
            return Effects::default();
        }
        let url: *mut AnyObject = msg_send![panel, URL];
        if url.is_null() {
            return Effects::default();
        }
        let path: *mut AnyObject = msg_send![url, path];
        let path = PathBuf::from(crate::objc::string_of(path));
        match ask {
            FileAsk::Import => match std::fs::read_to_string(&path) {
                Ok(text) => host.import_profile(task_id, &text),
                Err(why) => {
                    eprintln!(
                        "dsa-app-window: key map: cannot read {}: {why}",
                        path.display()
                    );
                    Effects::default()
                }
            },
            FileAsk::Export { text, .. } => {
                if let Err(why) = std::fs::write(&path, text) {
                    eprintln!(
                        "dsa-app-window: key map: cannot write {}: {why}",
                        path.display()
                    );
                }
                Effects::default()
            }
        }
    }
}

/// A text field of the app took the keyboard focus in the window's task, or lost it.
pub fn text_field(task_id: i32, focused: bool) {
    call(|host, frame| host.text_field(task_id, focused, frame));
}

/// The window can no longer count on hearing the releases of what the map holds: the touches
/// the map holds lift, as [`dsa_host_core::key_map::TouchMapper::end`] says for `why`.
pub fn ended(task_id: i32, why: MapEnd) {
    call(|host, frame| host.ended(task_id, why, frame));
}

/// The mouse moved by (`dx`, `dy`) of its own counts while the window's pointer is locked for
/// the mouse view: the view's touch drags by it.
pub fn view_motion(task_id: i32, dx: f32, dy: f32) {
    call(|host, frame| host.view_motion(task_id, dx, dy, frame));
}

/// The pointer moved to `point` (client pixels) of task `task_id`'s window, or left it
/// (`None`): a held skill, a floating joystick and an open skill wheel follow it.
pub fn pointer_at(task_id: i32, point: Option<(f32, f32)>) {
    call(|host, frame| host.pointer_at(task_id, point, frame));
}

/// The window's pointer lock took the mouse's motion from the mouse view (an app took pointer
/// capture): the view's touch lifts, and the view stays on.
pub fn view_lost(task_id: i32) {
    call(|host, frame| host.view_lost(task_id, frame));
}

/// Keys `dsa key` presses in task `task_id`'s window (`down`), or releases, as the keyboard's
/// would there: through the window's key map, which touches for a key it takes and sends the
/// others to the app as key events. How the window took them, for the press's answer; `None`
/// when no key map runs for the window, and the caller sends the keys to the app itself.
pub fn press_keys(
    task_id: i32,
    key_codes: &[u32],
    down: bool,
) -> Option<dsa_host_core::keys::KeysOutcome> {
    with_state(|state| {
        if !state.host.has(task_id) {
            return None;
        }
        let (outcome, out) = {
            let State { host, windows, .. } = &mut *state;
            let frame = |task_id: i32| frame_of(windows, task_id);
            host.press_keys(task_id, key_codes, down, &frame, Instant::now())
        };
        state.apply(out);
        Some(outcome)
    })
    .flatten()
}

/// The window's title bar changed its tone or fill, or the window became or stopped being the
/// key window: the title bar's cells are drawn again in its colors.
pub fn title_look_changed(task_id: i32) {
    with_state(|state| state.title_cells(task_id));
}

/// The window changed size or scale, or was minimized or shown again: its overlay follows.
pub fn window_changed(task_id: i32) {
    with_state(|state| {
        if state
            .windows
            .get(&task_id)
            .is_some_and(|window| window.overlay.is_some())
        {
            state.redraw(task_id);
        }
    });
}

/// The Window menu's Key Mapping: opens the editor over the window, or closes it and keeps
/// what it made.
pub fn toggle_editor(task_id: i32) {
    call(|host, frame| host.toggle_editor(task_id, true, frame, Instant::now()));
}

/// Whether the editor is open over the window, which then takes its pointer.
pub fn editing(task_id: i32) -> bool {
    with_state(|state| state.host.editing(task_id)).unwrap_or(false)
}

/// Whether the editor over task `task_id`'s window is typing a control's name.
pub fn naming(task_id: i32) -> bool {
    with_state(|state| state.host.naming(task_id)).unwrap_or(false)
}

/// The control's name typed in the editor over task `task_id`'s window, as the editor the
/// input method types into.
pub fn name_editor(task_id: i32) -> Option<ImeEditor> {
    with_state(|state| state.host.name_editor(task_id)).flatten()
}

/// Where the name's caret was drawn, in client pixels.
pub fn name_caret(task_id: i32) -> Option<[f32; 4]> {
    with_state(|state| state.host.name_caret(task_id)).flatten()
}

/// What the input method did, for the name typed over task `task_id`'s window.
pub fn name_ime(task_id: i32, event: &ImeEvent) {
    call(|host, _| host.name_ime(task_id, event).1);
}

/// The modifiers `flags` (an event's `modifierFlags`) hold.
fn modifiers(flags: u64) -> Modifiers {
    Modifiers {
        ctrl: flags & FLAG_CONTROL != 0,
        shift: flags & FLAG_SHIFT != 0,
        alt: flags & FLAG_OPTION != 0,
        meta: flags & FLAG_COMMAND != 0,
    }
}

/// A key of the window (the guest's key code) went down or up with `flags` held: whether the
/// map took it, and so it goes no further.
pub fn key(task_id: i32, code: u32, down: bool, flags: u64) -> bool {
    with_state(|state| {
        let (taken, out) = {
            let State { host, windows, .. } = &mut *state;
            let frame = |task_id: i32| frame_of(windows, task_id);
            host.key(
                task_id,
                code,
                down,
                modifiers(flags),
                &frame,
                Instant::now(),
            )
        };
        state.apply(out);
        taken
    })
    .unwrap_or(false)
}

/// The bit of [`dsa_host_core::input::buttons`] of AppKit's button `number`, for the buttons a
/// map can work: the right one, the middle one, back and forward, and the left one, which works
/// its control only while the mouse view is on and is the app's click otherwise.
pub fn map_button(number: isize) -> Option<u32> {
    match number {
        0 => Some(1),
        1 => Some(2),
        2 => Some(4),
        3 => Some(8),
        4 => Some(16),
        _ => None,
    }
}

/// A mouse button of the window (a bit of [`dsa_host_core::input::buttons`]) went down or up:
/// whether the map took it. `view_has_mouse` says whether the window's pointer is locked for
/// the mouse view now, which the left button's control needs.
pub fn mouse(task_id: i32, button: u32, down: bool, view_has_mouse: bool) -> bool {
    with_state(|state| {
        let (taken, out) = {
            let State { host, windows, .. } = &mut *state;
            let frame = |task_id: i32| frame_of(windows, task_id);
            host.mouse(
                task_id,
                button,
                down,
                MouseState {
                    view_has_mouse,
                    ..MouseState::default()
                },
                &frame,
                Instant::now(),
            )
        };
        state.apply(out);
        taken
    })
    .unwrap_or(false)
}

/// The wheel turned by `notches` over the editor of task `task_id` at `point`, over `view`: a
/// panel taller than the window, under the point, scrolls. False when no such panel is there.
pub fn editor_wheel(task_id: i32, point: (f32, f32), notches: f32, view: &AnyObject) -> bool {
    let (size, scale) = editor_space(view);
    with_state(|state| {
        let out = {
            let State { host, windows, .. } = &mut *state;
            let frame = |task_id: i32| frame_of(windows, task_id);
            host.editor_wheel(task_id, point, notches, size, scale, &frame, Instant::now())
        };
        match out {
            Some(out) => {
                state.apply(out);
                true
            }
            None => false,
        }
    })
    .unwrap_or(false)
}

/// The wheel turned by `notches` (positive away from the user) over task `task_id`'s window:
/// whether the map took it for a control bound to the wheel. In the editor, the wheel is
/// given to the selected control.
pub fn wheel(task_id: i32, notches: f32) -> bool {
    if notches == 0.0 {
        return false;
    }
    let button = if notches > 0.0 {
        dsa_host_core::key_map::WHEEL_UP
    } else {
        dsa_host_core::key_map::WHEEL_DOWN
    };
    if editing(task_id) {
        call(|host, _| host.editor_button(task_id, button));
        return true;
    }
    mouse(task_id, button, true, false)
}

/// A game controller changed (`connected`) or went away: the map of the key window works
/// the controls bound to it. Runs on the main thread.
fn pad(input: PadInput, connected: bool) {
    with_state(|state| {
        // The window the user plays in: the key window, if it is one of the app's.
        // SAFETY: AppKit's application and windows, on the main thread.
        let key_window: *mut AnyObject = unsafe {
            let Ok(app) = class(c"NSApplication") else {
                return;
            };
            let app: *mut AnyObject = msg_send![app, sharedApplication];
            if app.is_null() {
                return;
            }
            msg_send![app, keyWindow]
        };
        if key_window.is_null() {
            return;
        }
        let task_id = state.windows.iter().find_map(|(task_id, window)| {
            // SAFETY: the view is a live object of this thread.
            let shown_in: *mut AnyObject = unsafe { msg_send![&*window.view, window] };
            (shown_in == key_window).then_some(*task_id)
        });
        let Some(task_id) = task_id else {
            return;
        };
        let out = {
            let State { host, windows, .. } = &mut *state;
            let frame = |task_id: i32| frame_of(windows, task_id);
            host.pad(task_id, input, connected, &frame, Instant::now())
        };
        state.apply(out);
    });
}

/// What the pointer did on the editor over a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorPointer {
    /// It moved, with or without a button down.
    Moved,
    /// A button (AppKit's number) went down.
    Down(isize),
    /// A button (AppKit's number) went up.
    Up(isize),
}

/// The pointer at `point` (client pixels) on the editor over task `task_id`'s window, from
/// AppKit's `event` on `view`: the left button selects and drags, the right one opens the
/// editor's menu, and the others are given to the selected control.
pub fn editor_pointer(
    task_id: i32,
    what: EditorPointer,
    point: (f32, f32),
    view: &AnyObject,
    event: *mut AnyObject,
) {
    match what {
        EditorPointer::Moved => {
            let part = with_state(|state| {
                let out = {
                    let State { host, windows, .. } = &mut *state;
                    let frame = |task_id: i32| frame_of(windows, task_id);
                    host.editor_drag(task_id, point, &frame)
                };
                state.apply(out);
                let frame = |task_id: i32| frame_of(&state.windows, task_id);
                state.host.editor_part(task_id, point, &frame)
            })
            .flatten();
            // SAFETY: AppKit's cursors, on the main thread.
            unsafe { set_cursor(part) };
        }
        EditorPointer::Down(0) => {
            // The editor's panels take the press first; off them it is the controls'.
            let (size, scale) = editor_space(view);
            let clicked = with_state(|state| {
                let out = {
                    let State { host, windows, .. } = &mut *state;
                    let frame = |task_id: i32| frame_of(windows, task_id);
                    host.editor_click(task_id, point, size, scale, &frame, Instant::now())
                };
                let clicked = out.is_some();
                if let Some(out) = out {
                    state.apply(out);
                }
                clicked
            })
            .unwrap_or(false);
            if !clicked {
                call(|host, frame| host.editor_press(task_id, point, frame).1);
            }
        }
        EditorPointer::Up(0) => {
            call(|host, _| host.editor_release(task_id));
        }
        EditorPointer::Up(1) => open_editor_menu(task_id, point, view, event),
        EditorPointer::Down(number) => {
            if let Some(button) = map_button(number).filter(|button| *button != 2) {
                call(|host, _| host.editor_button(task_id, button));
            }
        }
        EditorPointer::Up(_) => {}
    }
}

/// The editor's client size in pixels and the display's scale, over `view`.
fn editor_space(view: &AnyObject) -> ((f32, f32), f32) {
    let frame = view::task_frame(view);
    // SAFETY: the view and its window are live objects of this thread.
    let scale: f64 = unsafe {
        let ns_window: *mut AnyObject = msg_send![view, window];
        if ns_window.is_null() {
            1.0
        } else {
            msg_send![ns_window, backingScaleFactor]
        }
    };
    (
        (frame.in_client.2.max(1.0), frame.in_client.3.max(1.0)),
        scale as f32,
    )
}

/// Shows the pointer's shape for the part of a control under it.
unsafe fn set_cursor(part: Option<EditorPart>) {
    let Ok(cursors) = class(c"NSCursor") else {
        return;
    };
    let cursor: *mut AnyObject = match part {
        Some(EditorPart::Body) => msg_send![cursors, openHandCursor],
        Some(EditorPart::Edge) => msg_send![cursors, resizeLeftRightCursor],
        Some(EditorPart::SwipeEnd) => msg_send![cursors, crosshairCursor],
        None => msg_send![cursors, arrowCursor],
    };
    if !cursor.is_null() {
        let _: () = msg_send![cursor, set];
    }
}

/// When the main queue is woken, the time it was asked for: the map's due touches and notes
/// are sent, and the next wake asked for.
extern "C" fn woke(_context: *mut c_void) {
    with_state(|state| {
        state.wake_at = None;
        let now = Instant::now();
        for task_id in state.host.windows() {
            if state.host.due(task_id).is_none_or(|due| due > now) {
                continue;
            }
            let out = {
                let State { host, windows, .. } = &mut *state;
                let frame = |task_id: i32| frame_of(windows, task_id);
                host.tick(task_id, &frame, now)
            };
            state.apply(out);
        }
        state.schedule();
    });
}

impl State {
    /// Sends the map's touches to the guest, and writes its lines to the log.
    fn send(&self, out: &Effects<i32>) {
        for line in &out.log {
            eprintln!("dsa-app-window: {line}");
        }
        for event in &out.input {
            // The sender ends only when the window host stops; input then has nowhere to go.
            let _ = self.events.send(InputEvent::Pointer(*event));
        }
        // The keys of `dsa key` the map did not take, after its touches.
        for event in &out.keys {
            let _ = self.events.send(InputEvent::Key(*event));
        }
    }

    /// Does what the map asked for after a call. AppKit gives a button's release to the view
    /// that saw its press, so the mouse is never taken.
    fn apply(&mut self, out: Effects<i32>) {
        self.send(&out);
        if let Some(map) = out.save.clone() {
            self.saver.save(map);
        }
        if let Some((task_id, ask)) = out.file.clone() {
            let more = ask_file(&mut self.host, task_id, ask);
            self.apply(more);
        }
        // The touches the mouse view lifted are out first; then its pointer lock follows.
        for (task_id, on) in &out.view_lock {
            if let Some(window) = self.windows.get(task_id) {
                view::mouse_view(&window.view, *on);
            }
        }
        if !out.timers.is_empty() || !out.redraw.is_empty() {
            self.schedule();
        }
        for task_id in out.redraw {
            self.redraw(task_id);
        }
        for task_id in out.captions {
            self.title_cells(task_id);
        }
    }

    /// Shows the title bar's key map cells of task `task_id`'s window as they are now, adds
    /// them to the title bar, or takes them away when its app has no map. They stand at the
    /// right end of the title bar, as an accessory of the window's own.
    fn title_cells(&mut self, task_id: i32) {
        use dsa_host_core::compositor::caption::CaptionLayout;
        use dsa_host_core::key_map_hud::{shifted, KeyMapCells};
        let shown = self.host.caption(task_id);
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        let Some(shown) = shown else {
            if let Some(cells) = window.cells.take() {
                // SAFETY: the controller is a live object of this thread.
                unsafe {
                    let _: () = msg_send![&*cells.controller, removeFromParentViewController];
                }
            }
            return;
        };
        // SAFETY: the view, its window and the objects made here are live objects of this
        // thread.
        unsafe {
            let ns_window: *mut AnyObject = msg_send![&*window.view, window];
            if ns_window.is_null() {
                return;
            }
            let scale: f64 = msg_send![ns_window, backingScaleFactor];
            let dpi = (96.0 * scale).round() as u32;
            // A band as wide as any, so the cells always have room: the accessory is as wide
            // as they are.
            let height = (f64::from(CELLS_BAND) * scale).round() as u32;
            let layout = CaptionLayout::new(16_384, height, dpi, 0);
            let laid_out = KeyMapCells::of(
                &layout,
                dpi,
                &shown,
                &dsa_host_core::key_map_hud::TitleStyle::MACOS,
            );
            let Some((left, right)) = laid_out.cover(dpi) else {
                return;
            };
            let size = ((right - left).max(1) as u32, height.max(1));
            let look = super::window::title_bar_look(ns_window);
            let prims = shifted(laid_out.prims_on(&shown, &look), (-left as f32, 0.0));
            // The title bar writes in the system's face, as its other buttons do.
            let before = FACE.with(|face| face.replace(dsa_host_core::key_map_theme::Face::Text));
            let pixels = paint_prims_with_icons(
                &prims,
                size,
                &mut |words, px, bold, width| text_image(words, px, bold, width),
                &mut symbol_image,
            );
            FACE.with(|face| face.set(before));
            if window.cells.is_none() {
                window.cells = new_title_cells(ns_window, size, scale);
            }
            let Some(cells) = window.cells.as_mut() else {
                eprintln!("dsa-app-window: key map: cannot show the title bar's cells");
                return;
            };
            cells.laid_out = laid_out;
            cells.offset = left;
            cells.scale = scale;
            let points = CGSize {
                width: f64::from(size.0) / scale,
                height: f64::from(size.1) / scale,
            };
            let _: () = msg_send![&*cells.view, setFrameSize: points];
            if let Err(why) = show_pixels(&cells.layer, &cells.view, &pixels, size, scale) {
                eprintln!("dsa-app-window: key map: drawing the title bar's cells failed: {why}");
            }
            if let Err(why) = cells_accessible(cells, size.1, crate::ui_language::current()) {
                eprintln!("dsa-app-window: key map: the title bar's cells have no names: {why}");
            }
        }
    }

    /// Asks the main queue to wake when the map next has something to do on any window, unless
    /// it is woken sooner already. A wake that comes when nothing is due only asks again.
    fn schedule(&mut self) {
        let next = self
            .host
            .windows()
            .into_iter()
            .filter_map(|task_id| self.host.due(task_id))
            .min();
        let Some(next) = next else {
            return;
        };
        if self.wake_at.is_some_and(|at| at <= next) {
            return;
        }
        self.wake_at = Some(next);
        let wait = next.saturating_duration_since(Instant::now());
        let nanos = i64::try_from(wait.as_nanos()).unwrap_or(i64::MAX);
        // SAFETY: the main queue lives as long as the process, and `woke` takes no context.
        unsafe {
            dispatch_after_f(
                dispatch_time(0, nanos),
                &_dispatch_main_q as *const c_void,
                std::ptr::null_mut(),
                woke,
            );
        }
    }

    /// Draws the overlay over task `task_id`'s window as it is now, makes it, or takes it away
    /// when nothing shows.
    fn redraw(&mut self, task_id: i32) {
        let Some(window) = self.windows.get(&task_id) else {
            return;
        };
        // SAFETY: the view and its window are live objects of this thread.
        let shown = unsafe {
            let ns_window: *mut AnyObject = msg_send![&*window.view, window];
            if ns_window.is_null() {
                false
            } else {
                let minimized: bool = msg_send![ns_window, isMiniaturized];
                let visible: bool = msg_send![ns_window, isVisible];
                visible && !minimized
            }
        };
        let (size, scale) = editor_space(&window.view);
        let hud = if shown {
            let windows = &self.windows;
            let frame = |task_id: i32| frame_of(windows, task_id);
            self.host.hud(task_id, &frame, size, scale, Instant::now())
        } else {
            None
        };
        let Some(window) = self.windows.get_mut(&task_id) else {
            return;
        };
        let Some(hud) = hud else {
            if let Some(overlay) = window.overlay.take() {
                // SAFETY: a layer of this thread.
                unsafe { remove_layer(&overlay) };
            }
            return;
        };
        let frame = view::task_frame(&window.view);
        let size = (
            (frame.in_client.2 as u32).max(1),
            (frame.in_client.3 as u32).max(1),
        );
        // SAFETY: the view and its layers are live objects of this thread.
        unsafe {
            let ns_window: *mut AnyObject = msg_send![&*window.view, window];
            let scale: f64 = if ns_window.is_null() {
                1.0
            } else {
                msg_send![ns_window, backingScaleFactor]
            };
            let pixels = paint_prims(&hud.prims, size, &mut |words, px, bold, width| {
                text_image(words, px, bold, width)
            });
            if window.overlay.is_none() {
                window.overlay = new_overlay(&window.view);
            }
            let Some(overlay) = &window.overlay else {
                eprintln!("dsa-app-window: key map: cannot draw over the game");
                return;
            };
            if let Err(why) = show_pixels(overlay, &window.view, &pixels, size, scale) {
                eprintln!("dsa-app-window: key map: drawing over the game failed: {why}");
            }
        }
    }
}

/// The title bar accessory that holds the key map cells of `ns_window`, `size` pixels at
/// `scale`, added to its title bar.
unsafe fn new_title_cells(
    ns_window: *mut AnyObject,
    size: (u32, u32),
    scale: f64,
) -> Option<TitleCells> {
    let view_class = cells_view_class().ok()?;
    let view: Option<Retained<AnyObject>> = msg_send![view_class, new];
    let view = view?;
    let _: () = msg_send![&*view, setWantsLayer: true];
    let points = CGSize {
        width: f64::from(size.0) / scale,
        height: f64::from(size.1) / scale,
    };
    let _: () = msg_send![&*view, setFrameSize: points];
    let layer = new_overlay(&view)?;
    let controller: Option<Retained<AnyObject>> =
        msg_send![class(c"NSTitlebarAccessoryViewController").ok()?, new];
    let controller = controller?;
    let _: () = msg_send![&*controller, setView: &*view];
    // `NSLayoutAttributeRight`: at the right end of the title bar.
    let _: () = msg_send![&*controller, setLayoutAttribute: 2isize];
    let _: () = msg_send![ns_window, addTitlebarAccessoryViewController: &*controller];
    Some(TitleCells {
        controller,
        view,
        layer,
        laid_out: Default::default(),
        offset: 0,
        scale,
    })
}

/// A press on the title bar's key map cells: the cell under the release acts.
unsafe extern "C-unwind" fn cells_mouse_up(this: &AnyObject, _: Sel, event: *mut AnyObject) {
    let in_window: CGPoint = msg_send![event, locationInWindow];
    let point: CGPoint =
        msg_send![this, convertPoint: in_window, fromView: std::ptr::null_mut::<AnyObject>()];
    let bounds: CGRect = msg_send![this, bounds];
    let this = this as *const AnyObject;
    let clicked = with_state(|state| {
        state.windows.iter().find_map(|(task_id, window)| {
            let cells = window.cells.as_ref()?;
            if !std::ptr::eq(Retained::as_ptr(&cells.view), this) {
                return None;
            }
            // The view's y grows upwards; the cells' downwards from its top.
            let x = point.x * cells.scale + f64::from(cells.offset);
            let y = (bounds.size.height - point.y) * cells.scale;
            Some((*task_id, cells.laid_out.at(x, y)?))
        })
    })
    .flatten();
    if let Some((task_id, cell)) = clicked {
        call(|host, frame| host.caption_click(task_id, cell, frame, Instant::now()));
    }
}

/// Gives VoiceOver the title bar's key map cells `cells` (drawn `height` pixels high) as
/// buttons, named in `language` as the title bar's other buttons are, that a press works as a
/// click does. They are made again with every drawing, so they move and are renamed with it.
unsafe fn cells_accessible(
    cells: &TitleCells,
    height: u32,
    language: dsa_host_core::ui_language::UiLanguage,
) -> Result<(), String> {
    use dsa_host_core::compositor::caption::CaptionKind;
    use dsa_host_core::ui_text::caption::caption_name;
    let element_class = cell_element_class()?;
    let array: Allocated<AnyObject> = msg_send![class(c"NSMutableArray")?, alloc];
    let array: Option<Retained<AnyObject>> = msg_send![array, init];
    let array = array.ok_or("no array for the cells")?;
    for (cell, (x, y, width, cell_height)) in &cells.laid_out.cells {
        let element: Option<Retained<AnyObject>> = msg_send![element_class, new];
        let element = element.ok_or("no accessibility element for a cell")?;
        let kind = CaptionKind::of_key_map(*cell);
        let label = ns_string(caption_name(kind, false, language));
        // The view's y grows upwards; the cells' downwards from its top.
        let frame = CGRect {
            origin: CGPoint {
                x: f64::from(x - cells.offset) / cells.scale,
                y: f64::from(height as i32 - y - *cell_height as i32) / cells.scale,
            },
            size: CGSize {
                width: f64::from(*width) / cells.scale,
                height: f64::from(*cell_height) / cells.scale,
            },
        };
        let _: () = msg_send![&*element, setAccessibilityRole: &*ns_string("AXButton")];
        let _: () = msg_send![&*element, setAccessibilityLabel: &*label];
        let _: () = msg_send![
            &*element,
            setAccessibilityIdentifier: &*ns_string(&format!("KeyMap{}", cell.index()))
        ];
        let _: () = msg_send![&*element, setAccessibilityParent: &*cells.view];
        let _: () = msg_send![&*element, setAccessibilityFrameInParentSpace: frame];
        let _: () = msg_send![&*array, addObject: &*element];
    }
    let _: () = msg_send![&*cells.view, setAccessibilityChildren: &*array];
    Ok(())
}

/// VoiceOver pressed a key map cell of the title bar: it acts as a click on it does.
unsafe extern "C-unwind" fn cell_press(this: &AnyObject, _: Sel) -> Bool {
    use dsa_host_core::key_map_hud::KeyMapCell;
    let identifier: *mut AnyObject = msg_send![this, accessibilityIdentifier];
    let parent: *mut AnyObject = msg_send![this, accessibilityParent];
    let Some(cell) = crate::objc::string_of(identifier)
        .strip_prefix("KeyMap")
        .and_then(|index| index.parse().ok())
        .and_then(KeyMapCell::from_index)
    else {
        return Bool::NO;
    };
    let task = with_state(|state| {
        state.windows.iter().find_map(|(task_id, window)| {
            let cells = window.cells.as_ref()?;
            std::ptr::eq(Retained::as_ptr(&cells.view), parent).then_some(*task_id)
        })
    })
    .flatten();
    let Some(task_id) = task else {
        return Bool::NO;
    };
    call(|host, frame| host.caption_click(task_id, cell, frame, Instant::now()));
    Bool::YES
}

/// The accessibility element of one key map cell, which VoiceOver can press.
fn cell_element_class() -> Result<&'static AnyClass, String> {
    static CLASS: OnceLock<Result<&'static AnyClass, String>> = OnceLock::new();
    CLASS
        .get_or_init(|| unsafe {
            let superclass = class(c"NSAccessibilityElement")?;
            let mut builder = ClassBuilder::new(c"DSAKeyMapTitleCell", superclass)
                .ok_or("the key map title cell's class is already defined")?;
            builder.add_method(
                sel!(accessibilityPerformPress),
                cell_press as unsafe extern "C-unwind" fn(_, _) -> _,
            );
            Ok(builder.register())
        })
        .clone()
}

/// The view the title bar's key map cells are drawn in, which hears their clicks.
fn cells_view_class() -> Result<&'static AnyClass, String> {
    static CLASS: OnceLock<Result<&'static AnyClass, String>> = OnceLock::new();
    CLASS
        .get_or_init(|| unsafe {
            let superclass = class(c"NSView")?;
            let mut builder = ClassBuilder::new(c"DSAKeyMapTitleCells", superclass)
                .ok_or("the key map title cells' class is already defined")?;
            builder.add_method(
                sel!(mouseUp:),
                cells_mouse_up as unsafe extern "C-unwind" fn(_, _, _),
            );
            Ok(builder.register())
        })
        .clone()
}

/// A layer over the task's frame in `view`.
unsafe fn new_overlay(view: &AnyObject) -> Option<Retained<AnyObject>> {
    let root: *mut AnyObject = msg_send![view, layer];
    if root.is_null() {
        return None;
    }
    let layer: Option<Retained<AnyObject>> = msg_send![class(c"CALayer").ok()?, new];
    let layer = layer?;
    let _: () = msg_send![&*layer, setZPosition: OVERLAY_Z];
    let _: () = msg_send![root, addSublayer: &*layer];
    Some(layer)
}

unsafe fn remove_layer(layer: &AnyObject) {
    let _: () = msg_send![layer, removeFromSuperlayer];
}

/// Shows `pixels` (premultiplied BGRA of `size`, rows from the top) on `overlay`, over the
/// whole of `view` at the display's `scale`, without an animation.
unsafe fn show_pixels(
    overlay: &AnyObject,
    view: &AnyObject,
    pixels: &[u8],
    size: (u32, u32),
    scale: f64,
) -> Result<(), String> {
    let (width, height) = (size.0 as usize, size.1 as usize);
    let space = CGColorSpaceCreateDeviceRGB();
    if space.is_null() {
        return Err("no colour space".into());
    }
    // Core Graphics keeps the context's pixels, so the image made from them outlives this
    // call however it shares them.
    let context = CGBitmapContextCreate(
        std::ptr::null_mut(),
        width,
        height,
        8,
        width * 4,
        space,
        PREMULTIPLIED_BGRA,
    );
    CGColorSpaceRelease(space);
    if context.is_null() {
        return Err(format!("no {width}x{height} bitmap"));
    }
    let data = CGBitmapContextGetData(context) as *mut u8;
    if data.is_null() {
        CGContextRelease(context);
        return Err("the bitmap has no pixels".into());
    }
    let length = (width * height * 4).min(pixels.len());
    std::ptr::copy_nonoverlapping(pixels.as_ptr(), data, length);
    let image = CGBitmapContextCreateImage(context);
    CGContextRelease(context);
    if image.is_null() {
        return Err("no image of the bitmap".into());
    }
    let bounds: CGRect = msg_send![view, bounds];
    let transactions = class(c"CATransaction")?;
    let _: () = msg_send![transactions, begin];
    let _: () = msg_send![transactions, setDisableActions: true];
    let _: () = msg_send![overlay, setFrame: bounds];
    let _: () = msg_send![overlay, setContentsScale: scale];
    let _: () = msg_send![overlay, setContents: image as *mut AnyObject];
    let _: () = msg_send![transactions, commit];
    CGImageRelease(image);
    Ok(())
}

/// A Core Text framesetter of `words` as the HUD draws them: the system's monospaced face at
/// `px`, bold or not, centred. The caller releases it (`CFRelease`). `None` when it cannot.
///
/// # Safety
///
/// Called on the main thread.
/// The font macOS writes a key map design's `face` in: SF Mono, Apple SD Gothic Neo, SF Pro
/// Display, Hiragino Maru Gothic (rounded) or SF Pro Text, at `px` and `weight`.
///
/// # Safety
///
/// `fonts` is the NSFont class.
unsafe fn face_font(
    fonts: &AnyClass,
    face: dsa_host_core::key_map_theme::Face,
    px: f64,
    weight: f64,
) -> *mut AnyObject {
    use dsa_host_core::key_map_theme::Face;
    let named = |name: &str| -> *mut AnyObject {
        msg_send![fonts, fontWithName: &*ns_string(name), size: px]
    };
    let font = match face {
        Face::Mono => std::ptr::null_mut(),
        Face::Gothic => named(if weight > 0.0 {
            "AppleSDGothicNeo-Bold"
        } else {
            "AppleSDGothicNeo-Regular"
        }),
        Face::Round => named(if weight > 0.0 {
            "HiraMaruProN-W6"
        } else {
            "HiraMaruProN-W4"
        }),
        Face::Display | Face::Text => msg_send![fonts, systemFontOfSize: px, weight: weight],
    };
    if font.is_null() {
        msg_send![fonts, monospacedSystemFontOfSize: px, weight: weight]
    } else {
        font
    }
}

unsafe fn hud_framesetter(words: &str, px: f32, bold: bool) -> Option<*const c_void> {
    // SAFETY: Foundation, AppKit and Core Text calls on objects made and released here.
    unsafe {
        let fonts = class(c"NSFont").ok()?;
        // The HUD's labels are in the system's monospaced face (`NSFontWeightBold` and
        // `NSFontWeightRegular`).
        let weight: f64 = if bold { 0.4 } else { 0.0 };
        let font = face_font(fonts, FACE.with(Cell::get), f64::from(px), weight);
        if font.is_null() {
            return None;
        }
        let centre = CENTRE;
        let setting = CTParagraphStyleSetting {
            spec: ALIGNMENT,
            value_size: 1,
            value: &centre as *const u8 as *const c_void,
        };
        let style = CTParagraphStyleCreate(&setting, 1);
        if style.is_null() {
            return None;
        }
        let keys = [ns_string("NSFont"), ns_string("NSParagraphStyle")];
        let key_ids: [*const AnyObject; 2] = [&*keys[0], &*keys[1]];
        let values: [*const AnyObject; 2] = [font, style as *const AnyObject];
        let attributes: *mut AnyObject = msg_send![
            class(c"NSDictionary").ok()?,
            dictionaryWithObjects: values.as_ptr(),
            forKeys: key_ids.as_ptr(),
            count: 2usize
        ];
        CFRelease(style);
        if attributes.is_null() {
            return None;
        }
        let allocated: Allocated<AnyObject> = msg_send![class(c"NSAttributedString").ok()?, alloc];
        let string: Option<Retained<AnyObject>> =
            msg_send![allocated, initWithString: &*ns_string(words), attributes: attributes];
        let string = string?;
        let framesetter =
            CTFramesetterCreateWithAttributedString(Retained::as_ptr(&string) as *const c_void);
        if framesetter.is_null() {
            return None;
        }
        Some(framesetter)
    }
}

/// The size Core Text suggests for `framesetter`'s whole text in a line `max_width` wide.
///
/// # Safety
///
/// `framesetter` is a live framesetter.
unsafe fn suggested_size(framesetter: *const c_void, max_width: f64) -> CGSize {
    // SAFETY: the caller gives a live framesetter.
    unsafe {
        CTFramesetterSuggestFrameSizeWithConstraints(
            framesetter,
            CFRange {
                location: 0,
                length: 0,
            },
            std::ptr::null(),
            CGSize {
                width: max_width,
                height: MAX_TEXT_SIDE,
            },
            std::ptr::null_mut(),
        )
    }
}

/// The HUD's text as the overlay's painter lays it out: Core Text's suggested frame size for
/// the same face, size, weight and alignment, wrapped at the same width.
#[derive(Debug)]
struct CoreTextMeasure;

impl dsa_host_core::key_map_hud::TextMeasure for CoreTextMeasure {
    fn width(&self, words: &str, px: f32, bold: bool) -> f32 {
        self.size(words, px, bold, MAX_TEXT_SIDE).map_or_else(
            || dsa_host_core::key_map_hud::text_width(words, px),
            |(width, _)| width,
        )
    }

    fn height(&self, words: &str, px: f32, bold: bool, width: f32) -> f32 {
        self.size(words, px, bold, f64::from(width.max(1.0)))
            .map_or_else(
                || dsa_host_core::key_map_hud::text_height(words, px, width),
                |(_, height)| height,
            )
    }

    fn use_face(&self, face: dsa_host_core::key_map_theme::Face) {
        FACE.with(|current| current.set(face));
    }

    fn title_width(&self, words: &str, px: f32, bold: bool) -> Option<f32> {
        // The title bar's cells are drawn in the system's face.
        let before = FACE.with(|face| face.replace(dsa_host_core::key_map_theme::Face::Text));
        let size = self.size(words, px, bold, MAX_TEXT_SIDE);
        FACE.with(|face| face.set(before));
        size.map(|(width, _)| width)
    }
}

impl CoreTextMeasure {
    fn size(&self, words: &str, px: f32, bold: bool, max_width: f64) -> Option<(f32, f32)> {
        if words.is_empty() {
            return Some((0.0, 0.0));
        }
        // SAFETY: the key map runs on the main thread; the framesetter is released here.
        unsafe {
            let framesetter = hud_framesetter(words, px, bold)?;
            let fits = suggested_size(framesetter, max_width);
            CFRelease(framesetter);
            Some((fits.width.ceil() as f32, fits.height.ceil() as f32))
        }
    }
}

/// `words` at `px` pixels, bold or not, wrapped onto lines at most `max_width` pixels wide and
/// each line centred, as coverage: Core Text's drawing for core's painter.
fn text_image(words: &str, px: f32, bold: bool, max_width: u32) -> Option<TextImage> {
    if words.is_empty() || max_width == 0 {
        return None;
    }
    // SAFETY: Foundation, AppKit and Core Text calls on objects made and released here.
    unsafe {
        let framesetter = hud_framesetter(words, px, bold)?;
        let all = CFRange {
            location: 0,
            length: 0,
        };
        let fits = suggested_size(framesetter, f64::from(max_width));
        let width = fits.width.ceil().clamp(1.0, f64::from(max_width)) as usize;
        let height = fits.height.ceil().clamp(1.0, MAX_TEXT_SIDE) as usize;
        let mut alpha = vec![0u8; width * height];
        let context = CGBitmapContextCreate(
            alpha.as_mut_ptr() as *mut c_void,
            width,
            height,
            8,
            width,
            std::ptr::null_mut(),
            ALPHA_ONLY,
        );
        if context.is_null() {
            CFRelease(framesetter);
            return None;
        }
        let path = CGPathCreateWithRect(
            CGRect {
                origin: CGPoint::default(),
                size: CGSize {
                    width: width as f64,
                    height: height as f64,
                },
            },
            std::ptr::null(),
        );
        if !path.is_null() {
            let frame = CTFramesetterCreateFrame(framesetter, all, path, std::ptr::null());
            if !frame.is_null() {
                CTFrameDraw(frame, context);
                CFRelease(frame);
            }
            CGPathRelease(path);
        }
        CGContextRelease(context);
        CFRelease(framesetter);
        Some(TextImage {
            width: width as u32,
            height: height as u32,
            alpha,
        })
    }
}

unsafe extern "C-unwind" fn choose(_this: &AnyObject, _: Sel, sender: *mut AnyObject) {
    if sender.is_null() {
        return;
    }
    let tag: isize = msg_send![sender, tag];
    CHOSEN.with(|chosen| chosen.set(Some(tag)));
}

unsafe extern "C-unwind" fn always(_this: &AnyObject, _: Sel, _item: *mut AnyObject) -> Bool {
    Bool::YES
}

/// The target of the editor's menu, which keeps the command chosen.
fn target_class() -> Result<&'static AnyClass, String> {
    static CLASS: OnceLock<Result<&'static AnyClass, String>> = OnceLock::new();
    CLASS
        .get_or_init(|| unsafe {
            let superclass = class(c"NSObject")?;
            let mut builder = ClassBuilder::new(c"DSAKeyMapMenuTarget", superclass)
                .ok_or("the key map menu's target class is already defined")?;
            builder.add_method(
                sel!(chooseKeyMapCommand:),
                choose as unsafe extern "C-unwind" fn(_, _, _),
            );
            builder.add_method(
                sel!(validateMenuItem:),
                always as unsafe extern "C-unwind" fn(_, _, _) -> _,
            );
            Ok(builder.register())
        })
        .clone()
}

/// The editor's menu at `point` (client pixels) of task `task_id`'s window, opened by the
/// right button's `event` on `view`: add a control there, or change or remove the one there,
/// then save or discard.
fn open_editor_menu(task_id: i32, point: (f32, f32), view: &AnyObject, event: *mut AnyObject) {
    // What the menu is about, read before it opens: the menu runs its own loop, in which the
    // state may change.
    let Some(menu) = with_state(|state| {
        let frame = |task_id: i32| frame_of(&state.windows, task_id);
        state.host.editor_menu(task_id, point, &frame)
    })
    .flatten() else {
        return;
    };
    // SAFETY: AppKit calls on the main thread, on objects made here and the live view.
    let chosen = match unsafe { show_editor_menu(&menu, view, event) } {
        Ok(chosen) => chosen,
        Err(why) => {
            eprintln!("dsa-app-window: key map: the editor's menu did not open: {why}");
            return;
        }
    };
    let Some(command) = chosen
        .and_then(|tag| u32::try_from(tag).ok())
        .and_then(EditorCommand::from_id)
    else {
        return;
    };
    call(|host, frame| host.editor_command(task_id, &menu, command, frame, Instant::now()));
}

/// Shows `menu` as a context menu for `event` on `view`, and returns the tag of the item
/// chosen, if any.
unsafe fn show_editor_menu(
    menu: &EditorMenu,
    view: &AnyObject,
    event: *mut AnyObject,
) -> Result<Option<isize>, String> {
    let target: Retained<AnyObject> = {
        let made: Option<Retained<AnyObject>> = msg_send![target_class()?, new];
        made.ok_or("no target for the menu")?
    };
    let allocated: Allocated<AnyObject> = msg_send![class(c"NSMenu")?, alloc];
    let context: Option<Retained<AnyObject>> = msg_send![allocated, initWithTitle: &*ns_string("")];
    let context = context.ok_or("AppKit could not make a menu")?;
    for entry in &menu.entries {
        let item: Retained<AnyObject> = match entry {
            EditorMenuEntry::Separator => {
                let item: Option<Retained<AnyObject>> =
                    msg_send![class(c"NSMenuItem")?, separatorItem];
                item.ok_or("AppKit could not make a separator")?
            }
            EditorMenuEntry::Item {
                command,
                label,
                checked,
                shortcut,
            } => {
                let allocated: Allocated<AnyObject> = msg_send![class(c"NSMenuItem")?, alloc];
                let item: Option<Retained<AnyObject>> = msg_send![
                    allocated,
                    initWithTitle: &*ns_string(label),
                    action: Some(sel!(chooseKeyMapCommand:)),
                    keyEquivalent: &*ns_string("")
                ];
                let item = item.ok_or("AppKit could not make a menu item")?;
                let _: () = msg_send![&*item, setTarget: &*target];
                let _: () = msg_send![&*item, setTag: command.id() as isize];
                // NSControlStateValueOn.
                let _: () = msg_send![&*item, setState: if *checked { 1isize } else { 0isize }];
                if shortcut.is_some() {
                    // The editor saves and closes on Esc, which the menu shows beside it.
                    let _: () = msg_send![&*item, setKeyEquivalent: &*ns_string("\u{1b}")];
                    let _: () = msg_send![&*item, setKeyEquivalentModifierMask: 0usize];
                }
                item
            }
        };
        let _: () = msg_send![&*context, addItem: &*item];
    }
    CHOSEN.with(|chosen| chosen.set(None));
    let _: () = msg_send![
        class(c"NSMenu")?,
        popUpContextMenu: &*context,
        withEvent: event,
        forView: view
    ];
    Ok(CHOSEN.with(|chosen| chosen.take()))
}
