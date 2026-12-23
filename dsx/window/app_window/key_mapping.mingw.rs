//! The keyboard to touch map on an app's windows: the window host's side of
//! [`crate::key_map`].
//!
//! The window host watches the user's maps on the service's local API
//! ([`crate::key_map_follow`]), so the Games page's switch, an import or a deletion
//! reaches open windows the moment it is made. What the map does with each key and mouse button, the shortcuts, the
//! editor and what the overlay shows are [`KeyMapWindows`]'s; this file is the Windows part:
//! the UI thread's message loop hands every key and mouse button message of a task window to
//! [`intercept`] before it translates or dispatches it, a key the map takes never makes a
//! character or reaches the app, and the map's touches go to the guest as multi-touch pointer
//! events in the task's own pixels, so they land on the same part of the app whatever the
//! window's size or its monitor's scale.
//!
//! Ctrl+Shift+K turns the map on or off while the user plays, Ctrl+Shift+H shows or hides the
//! key hints over the game, and Ctrl+Shift+E (or the window menu's "Key mapping") opens the
//! editor over the game window. The hints, the editor and the short notes are drawn on a
//! layered window the task window owns, placed over its client area; it lets the pointer
//! through except while the editor is open, and it is destroyed when nothing shows, so it
//! holds no memory while the user just plays.
//!
//! Ctrl+Shift+M turns the map's mouse view on or off: the task window then locks its pointer
//! (`super::pointer`, the same lock an app's pointer capture takes) and hands the mouse's raw
//! motion back here ([`view_motion`]), where it drags the view's touch.
//!
//! While a text field of the app has the focus, the map takes no key, so the user can type.
//!
//! The command line's key command presses keys in a task window through the window manager ([`press_keys`]): they go
//! through the same map, without the shortcuts, whether or not the window has the focus, and
//! the window is never activated for them.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::ime::{ImeCursor, ImeEditor};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::PCWSTR;

use crate::compositor::caption::CaptionLayout;
use crate::input::{InputEvent, PointerEvent};
use crate::key_map::{
    EditorPart, KeyMap, KeyMapModel, KeyMapOwner, MapEnd, Modifiers, PadInput, ShortcutStyle,
};
use crate::key_map_follow::{self, KeyMapFeed};
use crate::key_map_hud::{self, Align, CaptionKeyMap, KeyMapCell, KeyMapCells, Prim, TitleStyle};
use crate::key_map_theme::{rgb, Face, KeyMapLook};
use crate::key_map_windows::{
    EditorCommand, EditorMenuEntry, Effects, FileAsk, KeyMapWindows, MouseCapture, MouseState,
    NOTE_TIME,
};
use crate::keys::{KeyEvent, KeysOutcome};
use crate::ui_text::key_map::{hud_text, key_map_text, HudText, KeyMapText};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    ScreenToClient, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, MapVirtualKeyW, ReleaseCapture, SetCapture, MAPVK_VSC_TO_VK_EX,
    VK_CONTROL, VK_F4, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_PROCESSKEY, VK_RBUTTON,
    VK_RWIN, VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW, IsIconic,
    IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW,
    RegisterWindowMessageW, SetCursor, SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, GWL_EXSTYLE, HTCLIENT, IDC_ARROW, IDC_CROSS, IDC_SIZEALL, IDC_SIZENWSE,
    MA_NOACTIVATE, MSG, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use super::keys::guest_key;
use crate::compositor::fluent_menu::{self, MenuEntry, MenuItem};
use crate::compositor::log::{input_trace, input_trace_on, note, CompositorLogger};
use crate::window_names::WindowNames;

pub use crate::key_map_windows::TaskFrame;

/// The `WM_SYSCOMMAND` of the window menu's "Key mapping" item, beside the guest's items'
/// (which end at 0xE060), with its low four bits zero as Windows wants.
pub const MENU_COMMAND: u32 = 0xE070;

/// The task window's timer that sends the touches that come later (a swipe's moves, a
/// repeat's taps).
const TOUCH_TIMER: usize = 0x4b4d;

/// The overlay's timer that ends a note.
const NOTE_TIMER: usize = 0x4b4e;

/// What the window says of its task's frame, by window.
pub type FrameOf = unsafe fn(HWND) -> Option<TaskFrame>;

/// Locks a window's pointer for its mouse view (`true`), or lets it go.
pub type ViewLock = unsafe fn(HWND, bool);

/// Whether a window's pointer is locked for the key map's mouse view now.
pub type ViewHasMouse = unsafe fn(HWND) -> bool;

/// The key maps of this program's subsystem, as [`start`] was given them: their names and the
/// limits an app's map must meet.
static MODEL: std::sync::OnceLock<&'static KeyMapModel> = std::sync::OnceLock::new();

/// The names of this program's windows, as [`start`] was given them.
static NAMES: std::sync::OnceLock<&'static WindowNames> = std::sync::OnceLock::new();

/// The key map windows' owner: the subsystem's key maps ([`MODEL`]).
struct ProgramKeyMaps;

impl KeyMapOwner for ProgramKeyMaps {
    fn model() -> &'static KeyMapModel {
        MODEL
            .get()
            .expect("the key map windows exist only once the key map has started")
    }
}

/// Where the maps the watch brings, and how they are drawn, wait for the UI thread.
type Arrived = Arc<Mutex<Option<(Vec<KeyMap>, KeyMapLook)>>>;

/// The windows' maps on the UI thread.
struct State {
    /// Each window's name field as its input method was last told of it.
    named: HashMap<isize, (Option<ImeEditor>, Option<ImeCursor>)>,
    package: String,
    host: KeyMapWindows<isize, ProgramKeyMaps>,
    /// Where the maps the watch brings, and how they are drawn, wait for the UI thread.
    arrived: Arrived,
    /// Windows' accent now, which the title bar's key map buttons are drawn in; read again
    /// when Windows says its settings changed.
    accent: u32,
    /// Keeps the maps the user makes in the service.
    save: Box<dyn Fn(KeyMap)>,
    events: Sender<InputEvent>,
    frame_of: FrameOf,
    view_lock: ViewLock,
    view_has_mouse: ViewHasMouse,
    /// The layered window over each task window, while something shows on it.
    overlays: HashMap<isize, Overlay>,
    painter: Option<Painter>,
    logger: Option<Arc<CompositorLogger>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// The message the watching thread posts to the UI thread's message window when the maps
/// changed.
pub fn map_changed_message(names: &WindowNames) -> u32 {
    thread_local! {
        static MESSAGE: std::cell::OnceCell<u32> = const { std::cell::OnceCell::new() };
    }
    MESSAGE.with(|message| {
        *message.get_or_init(|| {
            // Window message names are compared without case, whatever case the prefix is in.
            let name: Vec<u16> = format!("{}.KeyMapChanged", names.thread_prefix)
                .encode_utf16()
                .chain([0])
                .collect();
            // SAFETY: a NUL-terminated name.
            unsafe { RegisterWindowMessageW(name.as_ptr()) }
        })
    })
}

fn text() -> KeyMapText {
    key_map_text(dsx_base::ui_language::host::user_language())
}

fn words() -> HudText {
    hud_text(dsx_base::ui_language::host::user_language())
}

/// Draws a task window's title bar again, for its key map cells.
pub type CaptionRepaint = unsafe fn(HWND);

thread_local! {
    /// The title bars to draw again once the state is no longer in use: drawing one reads
    /// the state.
    static CAPTIONS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    static CAPTION_REPAINT: std::cell::Cell<Option<CaptionRepaint>> =
        const { std::cell::Cell::new(None) };
}

/// Starts the key map for the windows of `package` on this (the UI) thread: a thread watches
/// the maps through `maps` and posts [`map_changed_message`] to `wake` when they change.
/// Without `maps` there is no map.
#[allow(clippy::too_many_arguments)]
pub fn start(
    package: &str,
    maps: Option<Box<dyn KeyMapFeed>>,
    events: Sender<InputEvent>,
    frame_of: FrameOf,
    view_lock: ViewLock,
    view_has_mouse: ViewHasMouse,
    caption_repaint: CaptionRepaint,
    wake: isize,
    logger: Option<Arc<CompositorLogger>>,
    names: &'static WindowNames,
    model: &'static KeyMapModel,
) {
    let _ = MODEL.set(model);
    let _ = NAMES.set(names);
    CAPTION_REPAINT.with(|repaint| repaint.set(Some(caption_repaint)));
    let Some(maps) = maps else {
        return;
    };
    let arrived: Arrived = Arc::default();
    let log: key_map_follow::Log = {
        let logger = logger.clone();
        Arc::new(move |line: &str| note(logger.as_deref(), line))
    };
    let delivered = Arc::clone(&arrived);
    let on_maps = Box::new(move |maps: Vec<KeyMap>, look: KeyMapLook| {
        *delivered.lock().unwrap_or_else(|e| e.into_inner()) = Some((maps, look));
        // SAFETY: posting to a window of another thread; a stale handle only fails.
        unsafe {
            PostMessageW(wake as HWND, map_changed_message(names), 0, 0);
        }
    });
    let save = match maps.follow(&names.thread("app-window-key-map"), on_maps, log) {
        Ok(save) => save,
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("key map: could not start watching the maps: {why}"),
            );
            return;
        }
    };
    let mut host = KeyMapWindows::new(ShortcutStyle::Control, text())
        .with_words(words())
        .with_language(dsx_base::ui_language::host::user_language());
    host.set_reduced_motion(reduce_motion());
    // The HUD sizes its boxes by what DirectWrite lays out, as the overlay draws it.
    match DirectWriteMeasure::new() {
        Ok(measure) => host.set_text_measure(std::rc::Rc::new(measure)),
        Err(why) => note(
            logger.as_deref(),
            &format!(
                "key map: DirectWrite cannot measure the HUD's text ({why}); it is sized by rule"
            ),
        ),
    }
    STATE.with(|state| {
        *state.borrow_mut() = Some(State {
            package: package.to_string(),
            host,
            arrived,
            accent: crate::compositor::fluent::accent_color(),
            save,
            events,
            frame_of,
            view_lock,
            view_has_mouse,
            overlays: HashMap::new(),
            painter: None,
            logger,
            named: HashMap::new(),
        });
    });
}

/// Runs `f` on the state, unless there is none or it is in use (a call made from inside
/// another, which then has already acted). The words follow the user's language.
fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let result = STATE.with(|state| match state.try_borrow_mut() {
        Ok(mut state) => state.as_mut().map(|state| {
            state.host.set_text(text());
            state.host.set_words(words());
            state
                .host
                .set_language(dsx_base::ui_language::host::user_language());
            f(state)
        }),
        Err(_) => None,
    });
    // The windows whose name field changed tell their input method now that the state is
    // free: the input method may answer at once, through `name_ime`.
    let named = NAME_SYNC.with(|named| std::mem::take(&mut *named.borrow_mut()));
    for (window, editor, caret) in named {
        // SAFETY: the windows named are live windows of this thread.
        unsafe { super::window::name_input(window as HWND, editor, caret) };
    }
    let waiting = NAME_EVENTS.with(|events| std::mem::take(&mut *events.borrow_mut()));
    for (window, event) in waiting {
        name_ime(window, &event);
    }
    // The title bars the call changed are drawn now that the state is free to read.
    let captions = CAPTIONS.with(|captions| std::mem::take(&mut *captions.borrow_mut()));
    if let Some(repaint) = CAPTION_REPAINT.with(|repaint| repaint.get()) {
        for window in captions {
            // SAFETY: the windows named are live windows of this thread.
            unsafe { repaint(window as HWND) };
        }
    }
    result
}

/// Runs `f` on the state without changing it, unless there is none or it is changed now.
fn read_state<T>(f: impl FnOnce(&State) -> T) -> Option<T> {
    STATE.with(|state| match state.try_borrow() {
        Ok(state) => state.as_ref().map(f),
        Err(_) => None,
    })
}

/// Whether the user turned Windows' animations off (Settings > Accessibility > Visual
/// effects > Animation effects): a press then only flashes, and the knob does not spring.
fn reduce_motion() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
    };
    let mut on: i32 = 1;
    // SAFETY: a BOOL to fill, as SPI_GETCLIENTAREAANIMATION asks.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut on as *mut i32).cast(),
            0,
        )
    };
    read != 0 && on == 0
}

/// Windows said its settings changed (`WM_SETTINGCHANGE`): the animations setting and the
/// accent are read again, and what they changed is drawn again.
pub fn settings_changed() {
    with_state(|state| {
        let accent = crate::compositor::fluent::accent_color();
        let mut out = state.host.set_reduced_motion(reduce_motion());
        if accent != state.accent {
            state.accent = accent;
            for window in state.host.windows() {
                out.captions.push(window);
            }
        }
        // SAFETY: the windows are live on this thread.
        unsafe { state.apply(out) };
    });
}

/// Windows' title bar style for the key map buttons, in the user's accent.
fn title_style(accent: u32) -> TitleStyle {
    let mut style = TitleStyle::WINDOWS;
    if accent >> 24 != 0 {
        style.accent = rgb(accent & 0x00ff_ffff, 1.0);
    }
    style
}

/// What the title bar of `window`, laid out as `layout` at `dpi`, shows of its app's key map:
/// its state, the band's columns the cells cover, and the cells drawn there (premultiplied
/// BGRA, the cover's width by the band's height). `None` when the app has no map, or the band
/// has no room for them. The cells take their colors from the bar `look`.
pub fn caption_cells(
    window: isize,
    layout: &CaptionLayout,
    dpi: u32,
    look: &key_map_hud::TitleBarLook,
) -> Option<(CaptionKeyMap, (i32, i32), Vec<u8>)> {
    let drawn = STATE.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let state = state.as_mut()?;
        let shown = state.host.caption(window)?;
        let cells = KeyMapCells::of(layout, dpi, &shown, &title_style(state.accent));
        let cover = cells.cover(dpi)?;
        let prims = key_map_hud::shifted(cells.prims_on(&shown, look), (-cover.0 as f32, 0.0));
        let size = ((cover.1 - cover.0).max(1) as u32, layout.height.max(1));
        if state.painter.is_none() {
            // SAFETY: makes Direct2D's objects on this thread.
            state.painter = unsafe { Painter::new() }.ok();
        }
        // SAFETY: draws into a bitmap of its own.
        let pixels = unsafe { state.painter.as_ref()?.pixels(&prims, size) }?;
        Some((shown, cover, pixels))
    });
    drawn
}

/// The key map cell at the client point (`x`, `y`) of `window`'s title bar, laid out as
/// `layout` at `dpi`.
pub fn caption_cell_at(
    window: isize,
    layout: &CaptionLayout,
    dpi: u32,
    x: i32,
    y: i32,
) -> Option<KeyMapCell> {
    read_state(|state| {
        let shown = state.host.caption(window)?;
        KeyMapCells::of(layout, dpi, &shown, &title_style(state.accent))
            .at(f64::from(x), f64::from(y))
    })
    .flatten()
}

/// Where the key map cells of `window`'s title bar, laid out as `layout` at `dpi`, are: none
/// when the app has no map, the band has no room for them, or the map is being changed now
/// (the window syncs again once the change has been drawn).
pub fn caption_cell_rects(window: isize, layout: &CaptionLayout, dpi: u32) -> KeyMapCells {
    read_state(|state| {
        let shown = state.host.caption(window)?;
        Some(KeyMapCells::of(
            layout,
            dpi,
            &shown,
            &title_style(state.accent),
        ))
    })
    .flatten()
    .unwrap_or_default()
}

/// The title bar's key map cell `cell` of `window` was clicked.
pub fn caption_click(window: isize, cell: KeyMapCell) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state
            .host
            .caption_click(window, cell, &frame, Instant::now());
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// A game controller changed while `window` has the keyboard focus (`connected` false: it
/// went away): the map works the controls bound to it.
pub fn pad(window: isize, input: PadInput, connected: bool) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state
            .host
            .pad(window, input, connected, &frame, Instant::now());
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// A task window opened.
pub fn window_opened(window: isize, task_id: i32) {
    with_state(|state| {
        let package = state.package.clone();
        let out = state.host.window_opened(window, &package, task_id);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// The app gave its task a colour of its own (0xAARRGGBB, 0 for none): the title bar's key map
/// buttons take their accent from it, and Windows' accent while it has none.
pub fn app_color(color: u32) {
    with_state(|state| {
        let package = state.package.clone();
        let own = (color >> 24 != 0).then_some(color & 0x00ff_ffff);
        let out = state.host.set_app_color(&package, own);
        // SAFETY: the app's windows are live on this thread.
        unsafe { state.apply(out) };
    });
}

/// A task window is closing: its touches lift and its overlay goes.
pub fn window_closed(window: isize) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: the window is still live on this thread while it closes.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.window_closed(window, &frame);
        // SAFETY: the window is still live on this thread while it closes.
        unsafe { KillTimer(window as HWND, TOUCH_TIMER) };
        state.send(&out.input);
        if let Some(overlay) = state.overlays.remove(&window) {
            overlay.destroy();
        }
    });
}

/// The map changed in the service: every window takes it.
pub fn map_arrived() {
    with_state(|state| {
        let Some((maps, look)) = state
            .arrived
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return;
        };
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let mut out = state.host.set_look(&look);
        out.extend(state.host.set_maps(&maps, &frame));
        // SAFETY: the windows are live on this thread.
        unsafe { state.apply(out) };
    });
}

/// A text field of the app took the keyboard focus in the window's task, or lost it.
pub fn text_field(window: isize, focused: bool) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.text_field(window, focused, &frame);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// The window can no longer count on hearing the releases of what the map holds (it lost the
/// keyboard focus, a loop of the system's own took over its keys, another window took the
/// mouse): the touches the map holds lift, as
/// [`crate::key_map::TouchMapper::end`] says for `why`.
pub fn ended(window: isize, why: MapEnd) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.ended(window, why, &frame);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// The mouse moved by (`dx`, `dy`) of its own counts while the window's pointer is locked for
/// the mouse view: the view's touch drags by it.
pub fn view_motion(window: isize, dx: f32, dy: f32) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.view_motion(window, dx, dy, &frame);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// The window's pointer lock took the mouse's motion from the mouse view (an app took pointer
/// capture): the view's touch lifts, and the view stays on.
pub fn view_lost(window: isize) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state.host.view_lost(window, &frame);
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// Keys the command line's key command presses in a task window (`down`), or releases, as the keyboard's would
/// there: through the window's key map, which touches for a key it takes and sends the others
/// to the app as key events. Nothing activates or focuses the window. How the window took
/// them, for the press's answer; `None` when no key map runs for the window, and the caller
/// sends the keys to the app itself.
pub fn press_keys(window: isize, key_codes: &[u32], down: bool) -> Option<KeysOutcome> {
    with_state(|state| {
        if !state.host.has(window) {
            return None;
        }
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let (outcome, out) = state
            .host
            .press_keys(window, key_codes, down, &frame, Instant::now());
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
        Some(outcome)
    })
    .flatten()
}

/// The window moved, changed size or was minimized or restored: its overlay follows.
pub fn window_moved(window: isize) {
    with_state(|state| {
        if state.overlays.contains_key(&window) {
            // SAFETY: the window is live on this thread.
            unsafe { state.redraw(window as HWND) };
        }
    });
}

/// The window menu's "Key mapping": opens the editor, or closes it and keeps what it made.
pub fn toggle_editor(window: isize) {
    with_state(|state| {
        let frame_of = state.frame_of;
        // SAFETY: called on the windows' thread for its windows.
        let frame = |hwnd: isize| unsafe { frame_of(hwnd as HWND) };
        let out = state
            .host
            .toggle_editor(window, true, &frame, Instant::now());
        // SAFETY: the window is live on this thread.
        unsafe { state.apply(out) };
    });
}

/// What the input method of task window `window` did while the key map editor over it types a
/// control's name: the name takes it. False when no name is being typed there, so the event is
/// the app's.
pub fn name_ime(window: isize, event: &crate::ime::ImeEvent) -> bool {
    let naming = read_state(|state| state.host.naming(window));
    match naming {
        Some(true) => {}
        Some(false) => return false,
        // The state is in use by a call this event came from inside: it is taken once that
        // call is done.
        None => {
            NAME_EVENTS.with(|events| events.borrow_mut().push((window, event.clone())));
            return true;
        }
    }
    with_state(|state| {
        let (_, out) = state.host.name_ime(window, event);
        // SAFETY: on the windows' thread.
        unsafe { state.apply(out) };
    });
    true
}

/// A window, the name being typed there as an editor, and its caret.
type NameField = (isize, Option<ImeEditor>, Option<ImeCursor>);

thread_local! {
    /// The windows whose name field changed, with the name as an editor and its caret, for
    /// their input methods once the state is free.
    static NAME_SYNC: RefCell<Vec<NameField>> =
        const { RefCell::new(Vec::new()) };
    /// Input method events that came while the state was in use.
    static NAME_EVENTS: RefCell<Vec<(isize, crate::ime::ImeEvent)>> =
        const { RefCell::new(Vec::new()) };
    /// The first half of a character a name's WM_CHAR pair carries.
    static HIGH_SURROGATE: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
}

/// Takes a key or mouse button message of a task window before it is translated or
/// dispatched, when the map is the window's: true when the message is taken, and must go no
/// further.
///
/// # Safety
///
/// `message` was just taken from this thread's queue.
pub unsafe fn intercept(message: &MSG) -> bool {
    let hwnd = message.hwnd;
    if !STATE.with(|state| {
        state
            .try_borrow()
            .ok()
            .and_then(|state| state.as_ref().map(|state| state.host.has(hwnd as isize)))
            .unwrap_or(false)
    }) {
        return false;
    }
    match message.message {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let down = matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN);
            // While the editor types a control's name, the key also makes its character,
            // which comes back as WM_CHAR. A key the map does not take is translated by the
            // window's loop, as any other.
            let naming =
                down && with_state(|state| state.host.naming(hwnd as isize)).unwrap_or(false);
            let taken = key_message(hwnd, message.wParam, message.lParam, down);
            if naming && taken {
                // SAFETY: `message` is this thread's, as the caller says.
                unsafe { TranslateMessage(message) };
            }
            taken
        }
        // The left button works a control only while the mouse view has the mouse; the map
        // says no otherwise, and the click goes on to the window as before.
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => {
            mouse_message(hwnd, 1, message.message != WM_LBUTTONUP)
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP => {
            mouse_message(hwnd, 2, message.message != WM_RBUTTONUP)
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK | WM_MBUTTONUP => {
            mouse_message(hwnd, 4, message.message != WM_MBUTTONUP)
        }
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
            let button = if (message.wParam >> 16) & 0xffff == 2 {
                16
            } else {
                8
            };
            mouse_message(hwnd, button, message.message != WM_XBUTTONUP)
        }
        // The characters of a control's name being typed in the editor.
        WM_CHAR if with_state(|state| state.host.naming(hwnd as isize)).unwrap_or(false) => {
            let unit = message.wParam as u16;
            let text = HIGH_SURROGATE.with(|high| {
                if (0xd800..0xdc00).contains(&unit) {
                    high.set(unit);
                    return String::new();
                }
                let units = match high.replace(0) {
                    0 => vec![unit],
                    first => vec![first, unit],
                };
                String::from_utf16_lossy(&units)
            });
            with_state(|state| {
                let out = state.host.editor_text(hwnd as isize, &text);
                state.apply(out);
            });
            true
        }
        // While the editor is open every key is its own, also one the guest has no code for:
        // what such a key types never reaches the app.
        WM_CHAR if with_state(|state| state.host.editing(hwnd as isize)).unwrap_or(false) => true,
        // A held skill, a floating joystick and an open skill wheel follow the pointer; the
        // move still goes on to the app.
        WM_MOUSEMOVE => {
            let point = point_of(message.lParam);
            with_state(|state| {
                let frame_of = state.frame_of;
                let frame = |hwnd: isize| frame_of(hwnd as HWND);
                let out = state.host.pointer_at(hwnd as isize, Some(point), &frame);
                state.apply(out);
            });
            false
        }
        // The wheel works a control bound to it; in the editor it is the selected control's.
        WM_MOUSEWHEEL => {
            let delta = ((message.wParam >> 16) & 0xffff) as u16 as i16;
            wheel_message(hwnd, delta)
        }
        WM_TIMER if message.wParam == TOUCH_TIMER => {
            with_state(|state| {
                let frame_of = state.frame_of;
                let frame = |hwnd: isize| frame_of(hwnd as HWND);
                let out = state.host.tick(hwnd as isize, &frame, Instant::now());
                state.apply(out);
            });
            true
        }
        _ => false,
    }
}

/// The guest's key code of a key message, with the key under an input method's
/// `VK_PROCESSKEY` found from its scan code.
unsafe fn key_code(wparam: WPARAM, lparam: LPARAM) -> Option<u32> {
    let scan = ((lparam >> 16) & 0xff) as u32;
    let extended = lparam & (1 << 24) != 0;
    let mut vk = wparam as u16;
    if vk == VK_PROCESSKEY {
        let with_prefix = if extended { scan | 0xe000 } else { scan };
        vk = MapVirtualKeyW(with_prefix, MAPVK_VSC_TO_VK_EX) as u16;
    }
    guest_key(vk, scan, extended)
}

fn held(key: u16) -> bool {
    // SAFETY: reads the thread's keyboard state.
    unsafe { GetKeyState(i32::from(key)) < 0 }
}

unsafe fn key_message(hwnd: HWND, wparam: WPARAM, lparam: LPARAM, down: bool) -> bool {
    let Some(code) = key_code(wparam, lparam) else {
        return false;
    };
    // Alt+F4 always closes the window.
    if wparam as u16 == VK_F4 && held(VK_MENU) {
        return false;
    }
    let modifiers = Modifiers {
        ctrl: held(VK_CONTROL),
        shift: held(VK_SHIFT),
        alt: held(VK_MENU),
        meta: held(VK_LWIN) || held(VK_RWIN),
    };
    with_state(|state| {
        let frame_of = state.frame_of;
        let frame = |hwnd: isize| frame_of(hwnd as HWND);
        let (taken, out) =
            state
                .host
                .key(hwnd as isize, code, down, modifiers, &frame, Instant::now());
        state.apply(out);
        taken
    })
    .unwrap_or(false)
}

/// The wheel turned by `delta` (positive away from the user) over task window `hwnd`.
unsafe fn wheel_message(hwnd: HWND, delta: i16) -> bool {
    if delta == 0 {
        return false;
    }
    let button = if delta > 0 {
        crate::key_map::WHEEL_UP
    } else {
        crate::key_map::WHEEL_DOWN
    };
    let editing = with_state(|state| {
        if !state.host.editing(hwnd as isize) {
            return false;
        }
        let out = state.host.editor_button(hwnd as isize, button);
        state.apply(out);
        true
    })
    .unwrap_or(false);
    editing || mouse_message(hwnd, button, true)
}

unsafe fn mouse_message(hwnd: HWND, button: u32, down: bool) -> bool {
    let mouse = MouseState {
        has_capture: GetCapture() == hwnd,
        buttons_held: held(VK_LBUTTON)
            || held(VK_RBUTTON)
            || held(VK_MBUTTON)
            || held(VK_XBUTTON1)
            || held(VK_XBUTTON2),
        view_has_mouse: read_state(|state| state.view_has_mouse).is_some_and(|has| has(hwnd)),
    };
    let Some((taken, capture)) = with_state(|state| {
        let frame_of = state.frame_of;
        let frame = |hwnd: isize| frame_of(hwnd as HWND);
        let (taken, mut out) =
            state
                .host
                .mouse(hwnd as isize, button, down, mouse, &frame, Instant::now());
        // Taking or releasing the capture sends the window a message at once, so it is done
        // once the map's state is put down.
        let capture = out.capture.take();
        state.apply(out);
        (taken, capture)
    }) else {
        return false;
    };
    match capture {
        Some((_, MouseCapture::Take)) => {
            SetCapture(hwnd);
        }
        Some((_, MouseCapture::Release)) => {
            ReleaseCapture();
        }
        None => {}
    }
    taken
}

impl State {
    /// Sends the map's touches to the guest.
    fn send(&self, events: &[PointerEvent]) {
        for event in events {
            if input_trace_on() {
                input_trace(
                    "app.keymap",
                    event.task_id,
                    &format!(
                        "phase={:?} pointer={:#x} x={:.1} y={:.1}",
                        event.action, event.pointer_id, event.x, event.y
                    ),
                );
            }
            // The sender ends only when the window host stops; input then has nowhere to go.
            let _ = self.events.send(InputEvent::Pointer(*event));
        }
    }

    /// Sends the keys of the key command the map did not take to the guest, after its touches.
    fn send_keys(&self, events: &[KeyEvent]) {
        for event in events {
            let _ = self.events.send(InputEvent::Key(*event));
        }
    }

    /// Does what the map asked for after a call. The mouse capture is the caller's.
    ///
    /// # Safety
    ///
    /// The windows named are live windows of this thread.
    unsafe fn apply(&mut self, out: Effects<isize>) {
        for line in &out.log {
            note(self.logger.as_deref(), line);
        }
        self.send(&out.input);
        self.send_keys(&out.keys);
        if let Some(map) = out.save {
            (self.save)(map);
        }
        if let Some((window, ask)) = out.file {
            let more = self.ask_file(window, ask);
            self.apply(more);
        }
        // The touches the mouse view lifted are out first; then its pointer lock follows.
        for (window, on) in out.view_lock {
            (self.view_lock)(window as HWND, on);
        }
        for window in out.timers {
            self.schedule(window as HWND);
        }
        for window in out.redraw {
            self.redraw(window as HWND);
            // The name field as drawn now: the input method composes into it, its
            // candidates beside its caret, or goes back to the app's editor.
            let editor = self.host.name_editor(window);
            let caret = self.host.name_caret(window).map(|r| ImeCursor {
                left: r[0].floor() as i32,
                top: r[1].floor() as i32,
                right: r[2].ceil() as i32,
                bottom: r[3].ceil() as i32,
            });
            let sync = (window, editor, caret);
            if self.named.get(&window) != Some(&(sync.1.clone(), sync.2)) {
                self.named.insert(window, (sync.1.clone(), sync.2));
                NAME_SYNC.with(|named| named.borrow_mut().push(sync));
            }
        }
        CAPTIONS.with(|captions| {
            let mut captions = captions.borrow_mut();
            for window in out.captions {
                if !captions.contains(&window) {
                    captions.push(window);
                }
            }
        });
    }

    /// Shows Windows' file dialog the editor's header asked for, over the window, and does
    /// what the user picked: reads a profile into the editor, or writes the exported one.
    ///
    /// # Safety
    ///
    /// `window` is a live window of this thread.
    unsafe fn ask_file(&mut self, window: isize, ask: FileAsk) -> Effects<isize> {
        match ask {
            FileAsk::Import => {
                let Some(path) = super::file_dialog::pick(window as HWND, None, false) else {
                    return Effects::default();
                };
                match std::fs::read_to_string(&path) {
                    Ok(text) => self.host.import_profile(window, &text),
                    Err(why) => {
                        note(
                            self.logger.as_deref(),
                            &format!("key map: cannot read {}: {why}", path.display()),
                        );
                        Effects::default()
                    }
                }
            }
            FileAsk::Export { name, text } => {
                if let Some(path) = super::file_dialog::pick(window as HWND, Some(&name), true) {
                    if let Err(why) = std::fs::write(&path, text) {
                        note(
                            self.logger.as_deref(),
                            &format!("key map: cannot write {}: {why}", path.display()),
                        );
                    }
                }
                Effects::default()
            }
        }
    }

    unsafe fn schedule(&self, hwnd: HWND) {
        let due = [
            self.host.touch_due(hwnd as isize),
            self.host.animation_due(hwnd as isize),
        ]
        .into_iter()
        .flatten()
        .min();
        match due {
            Some(due) => {
                let wait = due.saturating_duration_since(Instant::now()).as_millis();
                SetTimer(hwnd, TOUCH_TIMER, (wait as u32).max(1), None);
            }
            None => {
                KillTimer(hwnd, TOUCH_TIMER);
            }
        }
    }

    /// Draws the overlay over `hwnd` as it is now, makes it, or destroys it when nothing
    /// shows.
    unsafe fn redraw(&mut self, hwnd: HWND) {
        let frame_of = self.frame_of;
        let frame = |window: isize| frame_of(window as HWND);
        let mut client = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        GetClientRect(hwnd, &mut client);
        let size = (
            (client.right - client.left).max(1) as u32,
            (client.bottom - client.top).max(1) as u32,
        );
        let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        let hud = if IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 {
            None
        } else {
            self.host.hud(
                hwnd as isize,
                &frame,
                (size.0 as f32, size.1 as f32),
                dpi,
                Instant::now(),
            )
        };
        let Some(hud) = hud else {
            if let Some(overlay) = self.overlays.remove(&(hwnd as isize)) {
                overlay.destroy();
            }
            return;
        };
        let editing = self.host.editing(hwnd as isize);
        let mut origin = POINT { x: 0, y: 0 };
        ClientToScreen(hwnd, &mut origin);
        if let std::collections::hash_map::Entry::Vacant(entry) = self.overlays.entry(hwnd as isize)
        {
            if let Some(overlay) = Overlay::create(hwnd) {
                entry.insert(overlay);
            }
        }
        let Some(overlay) = self.overlays.get(&(hwnd as isize)) else {
            return;
        };
        overlay.set_editing(editing);
        if self.host.note_until(hwnd as isize).is_some() {
            SetTimer(overlay.hwnd, NOTE_TIMER, NOTE_TIME.as_millis() as u32, None);
        }
        if self.painter.is_none() {
            match Painter::new() {
                Ok(painter) => self.painter = Some(painter),
                Err(why) => {
                    note(
                        self.logger.as_deref(),
                        &format!("key map: cannot draw over the game: {why}"),
                    );
                    return;
                }
            }
        }
        if let Some(painter) = &self.painter {
            if let Err(why) = painter.draw(
                overlay.hwnd,
                (origin.x, origin.y),
                size,
                &hud.prims,
                hud.face(),
            ) {
                note(
                    self.logger.as_deref(),
                    &format!("key map: drawing over the game failed: {why}"),
                );
            }
        }
    }

    /// The task window the overlay window `overlay` belongs to.
    fn owner_of(&self, overlay: HWND) -> Option<HWND> {
        self.overlays
            .iter()
            .find(|(_, known)| known.hwnd == overlay)
            .map(|(hwnd, _)| *hwnd as HWND)
    }
}

/// The layered window over a task window's client area.
struct Overlay {
    hwnd: HWND,
}

impl Overlay {
    unsafe fn create(owner: HWND) -> Option<Overlay> {
        let class = NAMES.get()?.class("KeyMapOverlay");
        thread_local! {
            static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        if !REGISTERED.with(|done| done.get()) {
            let window_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(overlay_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: std::ptr::null_mut(),
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
                hIconSm: std::ptr::null_mut(),
            };
            RegisterClassExW(&window_class);
            REGISTERED.with(|done| done.set(true));
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        (!hwnd.is_null()).then_some(Overlay { hwnd })
    }

    /// Lets the pointer through, or takes it for the editor.
    unsafe fn set_editing(&self, editing: bool) {
        let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
        let wanted = if editing {
            style & !WS_EX_TRANSPARENT
        } else {
            style | WS_EX_TRANSPARENT
        };
        if wanted != style {
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, wanted as isize);
        }
    }

    fn destroy(self) {
        // SAFETY: the overlay is a window of this thread.
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
            DestroyWindow(self.hwnd);
        }
    }
}

/// A point of an overlay message, in its (and its task window's) client pixels.
fn point_of(lparam: LPARAM) -> (f32, f32) {
    (
        f32::from((lparam & 0xffff) as u16 as i16),
        f32::from(((lparam >> 16) & 0xffff) as u16 as i16),
    )
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => HTCLIENT as LRESULT,
        WM_TIMER if wparam == NOTE_TIMER => {
            KillTimer(hwnd, NOTE_TIMER);
            with_state(|state| {
                if let Some(owner) = state.owner_of(hwnd) {
                    state.redraw(owner);
                }
            });
            0
        }
        WM_SETCURSOR => {
            let mut point = POINT { x: 0, y: 0 };
            windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point);
            ScreenToClient(hwnd, &mut point);
            let cursor = with_state(|state| {
                let owner = state.owner_of(hwnd)?;
                let frame_of = state.frame_of;
                let frame = |window: isize| frame_of(window as HWND);
                state
                    .host
                    .editor_part(owner as isize, (point.x as f32, point.y as f32), &frame)
            })
            .flatten();
            let shape = match cursor {
                Some(EditorPart::Body) => IDC_SIZEALL,
                Some(EditorPart::Edge) => IDC_SIZENWSE,
                Some(EditorPart::SwipeEnd) => IDC_CROSS,
                None => IDC_ARROW,
            };
            SetCursor(LoadCursorW(std::ptr::null_mut(), shape));
            1
        }
        WM_LBUTTONDOWN => {
            let point = point_of(lparam);
            let dragging = with_state(|state| {
                let owner = state.owner_of(hwnd)?;
                let frame_of = state.frame_of;
                let frame = |window: isize| frame_of(window as HWND);
                // The editor's panels take the press first; off them it is the controls'.
                let mut client = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                GetClientRect(owner, &mut client);
                let size = (
                    (client.right - client.left).max(1) as f32,
                    (client.bottom - client.top).max(1) as f32,
                );
                let scale = GetDpiForWindow(owner).max(96) as f32 / 96.0;
                if let Some(out) = state.host.editor_click(
                    owner as isize,
                    point,
                    size,
                    scale,
                    &frame,
                    Instant::now(),
                ) {
                    state.apply(out);
                    return Some(false);
                }
                let (dragging, out) = state.host.editor_press(owner as isize, point, &frame);
                state.apply(out);
                Some(dragging)
            })
            .flatten();
            if dragging == Some(true) {
                SetCapture(hwnd);
            }
            0
        }
        WM_MOUSEMOVE => {
            let point = point_of(lparam);
            with_state(|state| {
                let Some(owner) = state.owner_of(hwnd) else {
                    return;
                };
                let frame_of = state.frame_of;
                let frame = |window: isize| frame_of(window as HWND);
                let out = state.host.editor_drag(owner as isize, point, &frame);
                state.apply(out);
            });
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            with_state(|state| {
                if let Some(owner) = state.owner_of(hwnd) {
                    let out = state.host.editor_release(owner as isize);
                    state.apply(out);
                }
            });
            0
        }
        WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            let button = match message {
                WM_MBUTTONDOWN => 4,
                _ if (wparam >> 16) & 0xffff == 2 => 16,
                _ => 8,
            };
            with_state(|state| {
                let Some(owner) = state.owner_of(hwnd) else {
                    return;
                };
                let out = state.host.editor_button(owner as isize, button);
                state.apply(out);
            });
            0
        }
        WM_RBUTTONUP => {
            editor_menu(hwnd, point_of(lparam));
            0
        }
        // With the editor open the wheel over it is given to the selected control.
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xffff) as u16 as i16;
            // The wheel's place comes in screen pixels.
            let mut point = POINT {
                x: (lparam & 0xffff) as u16 as i16 as i32,
                y: ((lparam >> 16) & 0xffff) as u16 as i16 as i32,
            };
            ScreenToClient(hwnd, &mut point);
            // A panel taller than the window scrolls under the wheel; elsewhere the wheel is the
            // selected control's.
            let scrolled = with_state(|state| {
                let owner = state.owner_of(hwnd)?;
                let frame_of = state.frame_of;
                let frame = |window: isize| frame_of(window as HWND);
                let mut client = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                GetClientRect(owner, &mut client);
                let size = (
                    (client.right - client.left).max(1) as f32,
                    (client.bottom - client.top).max(1) as f32,
                );
                let scale = GetDpiForWindow(owner).max(96) as f32 / 96.0;
                let out = state.host.editor_wheel(
                    owner as isize,
                    (point.x as f32, point.y as f32),
                    f32::from(delta) / 120.0,
                    size,
                    scale,
                    &frame,
                    Instant::now(),
                )?;
                state.apply(out);
                Some(())
            })
            .flatten()
            .is_some();
            if !scrolled {
                if let Some(owner) = with_state(|state| state.owner_of(hwnd)).flatten() {
                    wheel_message(owner, delta);
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// The editor's menu at `point` of the overlay `hwnd`: add a control there, or change or
/// remove the one there, then save or discard.
unsafe fn editor_menu(hwnd: HWND, point: (f32, f32)) {
    // What the menu is about, read before it opens: the menu runs its own message loop.
    let target = with_state(|state| {
        let owner = state.owner_of(hwnd)?;
        let frame_of = state.frame_of;
        let frame = |window: isize| frame_of(window as HWND);
        let menu = state.host.editor_menu(owner as isize, point, &frame)?;
        Some((owner, menu, state.host.text().menu_item))
    })
    .flatten();
    let Some((owner, menu, name)) = target else {
        return;
    };
    let entries: Vec<MenuEntry> = menu
        .entries
        .iter()
        .map(|entry| match entry {
            EditorMenuEntry::Separator => MenuEntry::Separator,
            EditorMenuEntry::Item {
                command,
                label,
                checked,
                shortcut,
            } => {
                let mut item = MenuItem::new(command.id(), label.clone()).with_check(*checked);
                if let Some(keys) = shortcut {
                    item = item.with_shortcut(*keys);
                }
                MenuEntry::Item(item)
            }
        })
        .collect();
    let mut screen = POINT {
        x: point.0 as i32,
        y: point.1 as i32,
    };
    ClientToScreen(hwnd, &mut screen);
    let chosen = fluent_menu::show(fluent_menu::Request {
        owner: hwnd as isize,
        anchor: fluent_menu::Anchor::Point {
            x: screen.x,
            y: screen.y,
        },
        entries: &entries,
        name,
        keyboard: false,
    });
    let Some(command) = chosen.and_then(EditorCommand::from_id) else {
        return;
    };
    with_state(|state| {
        let frame_of = state.frame_of;
        let frame = |window: isize| frame_of(window as HWND);
        let out = state
            .host
            .editor_command(owner as isize, &menu, command, &frame, Instant::now());
        state.apply(out);
    });
}

/// The title bar's key map cells are written in Windows' own face, as its other buttons are.
const TITLE_FACE: Face = Face::Text;

/// The HUD's face, as a null-ended name: its labels are monospace, Cascadia Mono where Windows
/// has it, else Consolas.
///
/// # Safety
///
/// Calls DirectWrite.
unsafe fn hud_face(write: &windows::Win32::Graphics::DirectWrite::IDWriteFactory) -> Vec<u16> {
    face_of(write, Face::Mono)
}

/// The fonts Windows writes a design's `face` in, the first it has winning.
fn face_families(face: Face) -> &'static [&'static str] {
    match face {
        Face::Mono => &["Cascadia Mono", "Consolas"],
        Face::Gothic => &["Malgun Gothic", "Segoe UI"],
        Face::Display => &["Segoe UI Variable Display", "Segoe UI"],
        Face::Round => &["NanumSquareRound", "Segoe UI Variable Display", "Segoe UI"],
        Face::Text => &["Segoe UI Variable Text", "Segoe UI"],
    }
}

/// The font of a design's `face` that Windows has, as a null-ended name.
///
/// # Safety
///
/// Calls DirectWrite.
unsafe fn face_of(
    write: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    face: Face,
) -> Vec<u16> {
    first_family(write, face_families(face))
}

/// The first of `faces` that Windows has, else the last, as a null-ended name.
///
/// # Safety
///
/// Calls DirectWrite.
unsafe fn first_family(
    write: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    faces: &[&str],
) -> Vec<u16> {
    use windows::core::BOOL;
    use windows::Win32::Graphics::DirectWrite::IDWriteFontCollection;
    let mut fonts: Option<IDWriteFontCollection> = None;
    let found = write
        .GetSystemFontCollection(&mut fonts, false)
        .ok()
        .and(fonts)
        .and_then(|fonts| {
            faces.iter().find(|face| {
                let wide: Vec<u16> = face.encode_utf16().chain([0]).collect();
                let (mut index, mut exists) = (0u32, BOOL(0));
                fonts
                    .FindFamilyName(PCWSTR(wide.as_ptr()), &mut index, &mut exists)
                    .is_ok()
                    && exists.as_bool()
            })
        });
    found
        .or(faces.last())
        .unwrap_or(&"Segoe UI")
        .encode_utf16()
        .chain([0])
        .collect()
}

/// The locale the HUD's text is laid out in, null-ended.
fn hud_locale() -> Vec<u16> {
    "en-us".encode_utf16().chain([0]).collect()
}

/// The HUD's text as the painter lays it out: the same DirectWrite face, size, weight and
/// wrapping, measured by a text layout, so every box the HUD sizes holds what is drawn in it.
#[derive(Debug)]
struct DirectWriteMeasure {
    write: windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    /// The face of the HUD being laid out ([`key_map_hud::TextMeasure::use_face`]).
    face: std::cell::RefCell<Vec<u16>>,
    locale: Vec<u16>,
}

impl DirectWriteMeasure {
    fn new() -> windows::core::Result<DirectWriteMeasure> {
        use windows::Win32::Graphics::DirectWrite::{
            DWriteCreateFactory, DWRITE_FACTORY_TYPE_SHARED,
        };
        // SAFETY: makes DirectWrite's shared factory and reads its fonts.
        unsafe {
            let write: windows::Win32::Graphics::DirectWrite::IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let face = hud_face(&write);
            Ok(DirectWriteMeasure {
                write,
                face: std::cell::RefCell::new(face),
                locale: hud_locale(),
            })
        }
    }

    /// The layout's metrics of `words` at `px`, wrapped in `width`: (width, height).
    fn metrics(&self, words: &str, px: f32, bold: bool, width: f32) -> Option<(f32, f32)> {
        use windows::Win32::Graphics::DirectWrite::{
            DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_WRAP,
        };
        if words.is_empty() || px <= 0.0 {
            return Some((0.0, 0.0));
        }
        // SAFETY: DirectWrite calls on objects this owns, with buffers that outlive them.
        unsafe {
            let format = self
                .write
                .CreateTextFormat(
                    PCWSTR(self.face.borrow().as_ptr()),
                    None,
                    if bold {
                        DWRITE_FONT_WEIGHT_BOLD
                    } else {
                        DWRITE_FONT_WEIGHT_NORMAL
                    },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    px,
                    PCWSTR(self.locale.as_ptr()),
                )
                .ok()?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP).ok()?;
            let wide: Vec<u16> = words.encode_utf16().collect();
            let layout = self
                .write
                .CreateTextLayout(&wide, &format, width.max(1.0), f32::MAX)
                .ok()?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics).ok()?;
            Some((metrics.widthIncludingTrailingWhitespace, metrics.height))
        }
    }
}

impl key_map_hud::TextMeasure for DirectWriteMeasure {
    fn width(&self, words: &str, px: f32, bold: bool) -> f32 {
        self.metrics(words, px, bold, f32::MAX)
            .map_or_else(|| key_map_hud::text_width(words, px), |(width, _)| width)
    }

    fn height(&self, words: &str, px: f32, bold: bool, width: f32) -> f32 {
        self.metrics(words, px, bold, width).map_or_else(
            || key_map_hud::text_height(words, px, width),
            |(_, height)| height,
        )
    }

    fn use_face(&self, face: Face) {
        // SAFETY: reads DirectWrite's system fonts.
        *self.face.borrow_mut() = unsafe { face_of(&self.write, face) };
    }

    fn title_width(&self, words: &str, px: f32, bold: bool) -> Option<f32> {
        // SAFETY: reads DirectWrite's system fonts.
        let face = unsafe { face_of(&self.write, TITLE_FACE) };
        let before = self.face.replace(face);
        let size = self.metrics(words, px, bold, f32::MAX);
        self.face.replace(before);
        size.map(|(width, _)| width)
    }
}

/// Direct2D and DirectWrite, for drawing the overlay into a bitmap.
struct Painter {
    factory: windows::Win32::Graphics::Direct2D::ID2D1Factory,
    target: windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget,
    write: windows::Win32::Graphics::DirectWrite::IDWriteFactory,
}

impl Painter {
    unsafe fn new() -> windows::core::Result<Painter> {
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
        };
        use windows::Win32::Graphics::Direct2D::{
            D2D1CreateFactory, ID2D1Factory, D2D1_FACTORY_TYPE_SINGLE_THREADED,
            D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
            D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
        };
        use windows::Win32::Graphics::DirectWrite::{
            DWriteCreateFactory, DWRITE_FACTORY_TYPE_SHARED,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target = factory.CreateDCRenderTarget(&properties)?;
        let write = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        Ok(Painter {
            factory,
            target,
            write,
        })
    }

    /// A bitmap of `size` for drawing, selected into a memory DC: the DC, the bitmap, the
    /// bitmap selected before it, and its bits. `None` when Windows cannot make one.
    unsafe fn bitmap(
        size: (u32, u32),
    ) -> Option<(
        windows_sys::Win32::Graphics::Gdi::HDC,
        windows_sys::Win32::Graphics::Gdi::HBITMAP,
        windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
        *mut std::ffi::c_void,
    )> {
        let memory = CreateCompatibleDC(std::ptr::null_mut());
        if memory.is_null() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.0 as i32,
                biHeight: -(size.1 as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed()],
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(
            memory,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if bitmap.is_null() || bits.is_null() {
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            DeleteDC(memory);
            return None;
        }
        let old = SelectObject(memory, bitmap);
        Some((memory, bitmap, old, bits))
    }

    /// `prims` drawn into premultiplied BGRA rows of `size`, for a title bar's key map cells.
    unsafe fn pixels(&self, prims: &[Prim], size: (u32, u32)) -> Option<Vec<u8>> {
        let (memory, bitmap, old, bits) = Painter::bitmap(size)?;
        let drawn = self.paint(memory, size, prims, TITLE_FACE);
        let pixels = drawn.is_ok().then(|| {
            windows_sys::Win32::Graphics::Gdi::GdiFlush();
            std::slice::from_raw_parts(bits as *const u8, (size.0 * size.1 * 4) as usize).to_vec()
        });
        SelectObject(memory, old);
        DeleteObject(bitmap);
        DeleteDC(memory);
        pixels
    }

    /// Draws `prims` into a bitmap of `size` and shows it on the overlay `hwnd` at `origin`
    /// on the screen.
    unsafe fn draw(
        &self,
        hwnd: HWND,
        origin: (i32, i32),
        size: (u32, u32),
        prims: &[Prim],
        face: Face,
    ) -> windows::core::Result<()> {
        let Some((memory, bitmap, old, _)) = Painter::bitmap(size) else {
            return Err(windows::core::Error::from_thread());
        };
        let screen = GetDC(std::ptr::null_mut());
        let drawn = self.paint(memory, size, prims, face);
        if drawn.is_ok() {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let at = POINT {
                x: origin.0,
                y: origin.1,
            };
            let extent = SIZE {
                cx: size.0 as i32,
                cy: size.1 as i32,
            };
            let from = POINT { x: 0, y: 0 };
            UpdateLayeredWindow(
                hwnd, screen, &at, &extent, memory, &from, 0, &blend, ULW_ALPHA,
            );
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        SelectObject(memory, old);
        DeleteObject(bitmap);
        DeleteDC(memory);
        ReleaseDC(std::ptr::null_mut(), screen);
        drawn
    }

    /// Draws `prims`, the HUD every host draws ([`key_map_hud`]), with Direct2D and
    /// DirectWrite's monospace face into the bitmap selected into `dc`.
    unsafe fn paint(
        &self,
        dc: windows_sys::Win32::Graphics::Gdi::HDC,
        size: (u32, u32),
        prims: &[Prim],
        face: Face,
    ) -> windows::core::Result<()> {
        use windows::Win32::Foundation::RECT as WinRect;
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D_RECT_F, D2D_SIZE_F,
        };
        use windows::Win32::Graphics::Direct2D::{
            ID2D1Brush, ID2D1StrokeStyle, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE,
            D2D1_ARC_SIZE_SMALL, D2D1_CAP_STYLE_FLAT, D2D1_DASH_STYLE_DASH,
            D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_LINE_JOIN_MITER,
            D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
        };
        use windows::Win32::Graphics::DirectWrite::{
            DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_WRAP,
        };
        use windows::Win32::Graphics::Gdi::HDC as WinHdc;
        use windows_numerics::Vector2;

        let target = &self.target;
        let bounds = WinRect {
            left: 0,
            top: 0,
            right: size.0 as i32,
            bottom: size.1 as i32,
        };
        target.BindDC(WinHdc(dc), &bounds)?;
        target.BeginDraw();
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let color = |(r, g, b, a): key_map_hud::Color| D2D1_COLOR_F { r, g, b, a };
        target.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));
        let brush = target.CreateSolidColorBrush(&color((1.0, 1.0, 1.0, 1.0)), None)?;
        let dash = self.factory.CreateStrokeStyle(
            &D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_FLAT,
                endCap: D2D1_CAP_STYLE_FLAT,
                dashCap: D2D1_CAP_STYLE_FLAT,
                lineJoin: D2D1_LINE_JOIN_MITER,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_DASH,
                dashOffset: 0.0,
            },
            None,
        )?;
        let stroke_of = |dashed: bool| dashed.then_some(&dash);
        let face = face_of(&self.write, face);
        let icons = first_family(&self.write, &["Segoe Fluent Icons", "Segoe MDL2 Assets"]);
        let locale = hud_locale();
        let point = |(x, y): (f32, f32)| Vector2 { X: x, Y: y };
        let rect_of = |r: [f32; 4]| D2D_RECT_F {
            left: r[0],
            top: r[1],
            right: r[2],
            bottom: r[3],
        };
        let arc_point = |centre: (f32, f32), radius: f32, angle: f32| {
            point((
                centre.0 + radius * angle.cos(),
                centre.1 + radius * angle.sin(),
            ))
        };
        for prim in prims {
            match prim {
                Prim::Rect {
                    rect,
                    fill,
                    stroke,
                    dashed,
                } => {
                    if let Some(fill) = fill {
                        brush.SetColor(&color(*fill));
                        target.FillRectangle(&rect_of(*rect), &brush);
                    }
                    if let Some((line, width)) = stroke {
                        brush.SetColor(&color(*line));
                        // Lines sit on the pixel grid, inside the rectangle.
                        let half = width / 2.0;
                        let inner = [
                            rect[0] + half,
                            rect[1] + half,
                            rect[2] - half,
                            rect[3] - half,
                        ];
                        target.DrawRectangle(&rect_of(inner), &brush, *width, stroke_of(*dashed));
                    }
                }
                Prim::Circle {
                    centre,
                    radius,
                    fill,
                    stroke,
                    dashed,
                } => {
                    let ellipse = D2D1_ELLIPSE {
                        point: point(*centre),
                        radiusX: *radius,
                        radiusY: *radius,
                    };
                    if let Some(fill) = fill {
                        brush.SetColor(&color(*fill));
                        target.FillEllipse(&ellipse, &brush);
                    }
                    if let Some((line, width)) = stroke {
                        brush.SetColor(&color(*line));
                        target.DrawEllipse(&ellipse, &brush, *width, stroke_of(*dashed));
                    }
                }
                Prim::Line {
                    from,
                    to,
                    color: line,
                    width,
                } => {
                    brush.SetColor(&color(*line));
                    target.DrawLine(
                        point(*from),
                        point(*to),
                        &brush,
                        *width,
                        None::<&ID2D1StrokeStyle>,
                    );
                }
                Prim::Wedge {
                    centre,
                    inner,
                    outer,
                    start,
                    sweep,
                    color: fill,
                } => {
                    let geometry = self.factory.CreatePathGeometry()?;
                    let sink = geometry.Open()?;
                    let end = start + sweep;
                    let large = if sweep.abs() > std::f32::consts::PI {
                        D2D1_ARC_SIZE_LARGE
                    } else {
                        D2D1_ARC_SIZE_SMALL
                    };
                    sink.BeginFigure(arc_point(*centre, *outer, *start), D2D1_FIGURE_BEGIN_FILLED);
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: arc_point(*centre, *outer, end),
                        size: D2D_SIZE_F {
                            width: *outer,
                            height: *outer,
                        },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                        arcSize: large,
                    });
                    sink.AddLine(arc_point(*centre, *inner, end));
                    if *inner > 0.0 {
                        sink.AddArc(&D2D1_ARC_SEGMENT {
                            point: arc_point(*centre, *inner, *start),
                            size: D2D_SIZE_F {
                                width: *inner,
                                height: *inner,
                            },
                            rotationAngle: 0.0,
                            sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                            arcSize: large,
                        });
                    }
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    sink.Close()?;
                    brush.SetColor(&color(*fill));
                    target.FillGeometry(&geometry, &brush, None::<&ID2D1Brush>);
                }
                Prim::Triangle {
                    points,
                    color: fill,
                } => {
                    let geometry = self.factory.CreatePathGeometry()?;
                    let sink = geometry.Open()?;
                    sink.BeginFigure(point(points[0]), D2D1_FIGURE_BEGIN_FILLED);
                    sink.AddLine(point(points[1]));
                    sink.AddLine(point(points[2]));
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    sink.Close()?;
                    brush.SetColor(&color(*fill));
                    target.FillGeometry(&geometry, &brush, None::<&ID2D1Brush>);
                }
                Prim::Text {
                    rect,
                    text,
                    px,
                    bold,
                    color: ink,
                    align,
                } => {
                    if text.is_empty() || *px <= 0.0 {
                        continue;
                    }
                    let format = self.write.CreateTextFormat(
                        PCWSTR(face.as_ptr()),
                        None,
                        if *bold {
                            DWRITE_FONT_WEIGHT_BOLD
                        } else {
                            DWRITE_FONT_WEIGHT_NORMAL
                        },
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        *px,
                        PCWSTR(locale.as_ptr()),
                    )?;
                    format.SetTextAlignment(match align {
                        Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                        Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                    })?;
                    format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                    let wide: Vec<u16> = text.encode_utf16().collect();
                    brush.SetColor(&color(*ink));
                    target.DrawText(
                        &wide,
                        &format,
                        &rect_of(*rect),
                        &brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        Default::default(),
                    );
                }
                Prim::Polygon {
                    points,
                    fill,
                    stroke,
                } => {
                    if points.len() < 3 {
                        continue;
                    }
                    let geometry = self.factory.CreatePathGeometry()?;
                    let sink = geometry.Open()?;
                    sink.BeginFigure(point(points[0]), D2D1_FIGURE_BEGIN_FILLED);
                    for at in &points[1..] {
                        sink.AddLine(point(*at));
                    }
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    sink.Close()?;
                    if let Some(fill) = fill {
                        brush.SetColor(&color(*fill));
                        target.FillGeometry(&geometry, &brush, None::<&ID2D1Brush>);
                    }
                    if let Some((line, width)) = stroke {
                        brush.SetColor(&color(*line));
                        target.DrawGeometry(&geometry, &brush, *width, None::<&ID2D1StrokeStyle>);
                    }
                }
                Prim::Icon {
                    rect,
                    icon,
                    color: ink,
                } => {
                    // Windows' own icon: the Segoe Fluent Icons glyph, as its title bars
                    // draw theirs.
                    let side = (rect[2] - rect[0]).min(rect[3] - rect[1]);
                    if side <= 0.0 {
                        continue;
                    }
                    let format = self.write.CreateTextFormat(
                        PCWSTR(icons.as_ptr()),
                        None,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        side,
                        PCWSTR(locale.as_ptr()),
                    )?;
                    format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    let glyph: Vec<u16> = icon.fluent_glyph().to_string().encode_utf16().collect();
                    brush.SetColor(&color(*ink));
                    target.DrawText(
                        &glyph,
                        &format,
                        &rect_of(*rect),
                        &brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        Default::default(),
                    );
                }
            }
        }
        target.EndDraw(None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr44_the_editor_is_opened_by_a_window_menu_command_windows_does_not_use() {
        // A guest item's ID: low four bits zero, below Windows' own 0xF000 commands, and
        // none of the guest's items'.
        const { assert!(MENU_COMMAND & 0xF == 0 && MENU_COMMAND < 0xF000) };
        for item in super::super::system_menu::ALL {
            assert_ne!(super::super::system_menu::command(item), MENU_COMMAND);
        }
    }
}
