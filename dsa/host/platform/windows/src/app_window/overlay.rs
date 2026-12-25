//! The windows of an app's overlay windows: floating lyrics, a chat head, anything an app adds
//! over other apps in Android with the "display over other apps" permission.
//!
//! Each overlay is a window of its own on the windows' thread, beside the app's task windows,
//! and nothing like them: it has no border, no title bar and no close button (its app decides
//! when it goes), stays above every other window, is in neither the taskbar nor Alt+Tab (but
//! for a dialog of the system on its own, below), and shows the desktop through whatever its
//! app left clear, since its frames keep their own transparency
//! ([`WindowPresenter::new_see_through`]). The rules it follows name no window
//! system and live in [`dsa_host_core::compositor::overlay_windows`]; this file carries them
//! out.
//!
//! - **Where it is.** All of the app's overlays share one [`OverlayPlane`]. The window manager
//!   says where the app has each overlay on Android's display (`ToHost::Overlay`), and the
//!   plane says where that is on the desktop. A window is first shown once it knows.
//! - **Its size** is the overlay's at the scale of its monitor, as the window manager works it
//!   out from the DPI the window reports, and never more than the monitor's work area.
//! - **Input.** Every press, move and wheel turn inside the window is the app's, relative to
//!   the overlay. A click never takes the focus from the window the user works in, unless the
//!   overlay may take the focus in Android; then the click activates it, and keys and text go
//!   to the overlay. An overlay that takes no input lets the pointer through to what is under
//!   it.
//! - **Moving it.** DSA adds nothing to move an overlay by: it moves the way its app lets the
//!   user move it, by a drag inside the overlay. While a press lasts, each axis its app drags
//!   the overlay along with the pointer is followed by the window itself ([`OverlayDrag`]), so
//!   the drag carries the overlay onto any monitor, past where Android keeps it inside its
//!   display, and the app keeps hearing the pointer as the press found it. When the press
//!   ends the app's plane is put where the drag left the window and remembered for the app in
//!   the user's DSA folder (`apps\<package>.overlay.json`); the next time, the overlay's
//!   window opens on that monitor. The window tells the window manager when such a drag
//!   begins and ends (`FromHost::Dragging`), which asks Android for the overlay's density on
//!   the monitor the drag ended on, for an app set to System (forced) scaling.
//!
//! - **A dialog of the system** about one of the app's tasks (an app not responding, an app
//!   that keeps stopping) comes as an overlay that names that task. Its window is owned by the
//!   task's window (`GWLP_HWNDPARENT`): it is above that window rather than above every
//!   window, opens centred on it ([`owned_dialog_place`]), takes no place on the app's plane,
//!   and is modal to it. The task's window is disabled while such a dialog is open and enabled
//!   again when the dialog goes ([`owner_takes_input`]), so the dialog blocks the input of its
//!   own app's window and of no other.
//!
//! - **Any dialog of the system**, about a task or about none, is an ordinary window in the
//!   desktop's order ([`stays_on_top`]): it appears in front without taking the focus, a click
//!   brings it forward, and nothing else does, so other windows may cover it.
//!
//! - **A dialog of the system no window owns** is in the taskbar and in Alt+Tab while it is open
//!   ([`in_window_lists`]), so a covered one is found again. It is on its app's button with its
//!   app's icon, or, when it is about no app, on a button of its own with the product's.
//!   Choosing it there activates it, which brings it forward, also when it takes no focus from a
//!   click. It has no minimize box, so choosing it while it is in front leaves it there. When
//!   the window of the task it is about opens or closes meanwhile, that window owns it or no
//!   longer does from then on ([`follow_tasks`]), and it leaves the taskbar or comes to it.
//!
//! Such a window is an ordinary window of the user's desktop: Windows shows none of them on
//! the lock screen or the secure desktop, and it takes no input outside its own rectangle.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use dsa_host_core::compositor::overlay_windows::{
    click_activates, dialog_shows_product, first_place, in_window_lists, kept_on,
    owned_dialog_place, owner_takes_input, remember, remembered, shown_size, stays_on_top, Area,
    InputRemap, OverlayDrag, OverlayPlane, PUSH_SLOP_DIP,
};
use dsa_host_core::compositor::window_hosts::{FromHost, ToHost};
use dsa_host_core::compositor::window_sizing::{dip_to_px, to_window_size, Scale};
use dsa_host_core::tasks::OVERLAY_ID_BASE;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, MonitorFromPoint, MonitorFromRect,
    MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Input::Pointer::{GetPointerInfo, GetPointerType, POINTER_INFO};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetMessageExtraInfo, GetWindow,
    GetWindowLongPtrW, GetWindowRect, LoadCursorW, LoadIconW, RegisterClassExW,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    CREATESTRUCTW, GWLP_HWNDPARENT, GWLP_USERDATA, GWL_EXSTYLE, GW_HWNDPREV, HTCLIENT,
    HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IDC_ARROW, LWA_ALPHA, MA_ACTIVATE, MA_NOACTIVATE,
    POINTER_INPUT_TYPE, PT_PEN, PT_TOUCH, SC_MINIMIZE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, WM_ACTIVATE, WM_CAPTURECHANGED,
    WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT, WM_POINTERCAPTURECHANGED,
    WM_POINTERDOWN, WM_POINTERUP, WM_POINTERUPDATE, WM_SIZE, WM_SYSCOMMAND, WNDCLASSEXW,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::compositor::log::note;
use crate::compositor::present::WindowPresenter;

use super::ime::ImeWindow;
use super::keys::KeyWindow;
use super::live_icon::WindowIcons;
use super::pointer::{made_from_touch_or_pen, message_point, PointerWindow};
use super::window::{Report, UiSetup, ICON_ID};

const OVERLAY_CLASS: &str = "DsaOverlayWindow";

/// Whether `task_id` names an app overlay window rather than a task.
pub(super) fn is_overlay(task_id: i32) -> bool {
    task_id >= OVERLAY_ID_BASE
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .filter(|unit| *unit != 0)
        .chain(std::iter::once(0))
        .collect()
}

/// Kept in each overlay window's GWLP_USERDATA.
struct OverlayData {
    task_id: i32,
    report: Report,
    presenter: RefCell<Option<Arc<WindowPresenter>>>,
    pointer: PointerWindow,
    keys: KeyWindow,
    ime: ImeWindow,
    /// The overlay's top left corner on Android's display; `None` until the window manager
    /// said, and the window is shown only then.
    guest: Cell<Option<(i32, i32)>>,
    /// The size of Android's display.
    display: Cell<(u32, u32)>,
    /// The overlay's size in Android's pixels, how large the window manager says the window
    /// shows each of them, and how large the window does show them (smaller when the overlay
    /// is larger than the monitor's work area).
    guest_size: Cell<(u32, u32)>,
    scale: Cell<Scale>,
    shown_scale: Cell<Scale>,
    focusable: Cell<bool>,
    touchable: Cell<bool>,
    /// The press on the overlay that lasts now, if one does.
    press: Cell<Option<Press>>,
    /// For a dialog of the system about one of the app's tasks: that task, and the window of
    /// it that owns this one. `None` for any other overlay.
    owner: Cell<Option<(i32, isize)>>,
    /// The task a dialog of the system is about, whether or not it has a window now; 0 for none.
    about: Cell<i32>,
    /// Whether the overlay is a dialog of the system, about a task or about none.
    system_dialog: Cell<bool>,
    /// Whether the window is held above every other one ([`stays_on_top`]). It is made so, and
    /// one that does not stay so leaves the topmost band once it is shown.
    on_top: Cell<bool>,
    /// Whether the window is in the taskbar and Alt+Tab ([`in_window_lists`]).
    listed: Cell<bool>,
    /// The icons the window was given for there, kept while it shows them.
    icons: RefCell<Option<WindowIcons>>,
}

/// A press on an overlay's window: the mouse's left button (`pointer_id` `None`) or one touch
/// or pen contact, and the drag it may become.
#[derive(Clone, Copy)]
struct Press {
    pointer_id: Option<u32>,
    drag: OverlayDrag,
}

/// The overlays of this window host's app.
#[derive(Default)]
struct App {
    plane: OverlayPlane,
    /// Whether what was remembered for the app has been read.
    read: bool,
    windows: HashMap<i32, isize>,
    package: String,
    places: Option<PathBuf>,
    /// The task windows disabled because a dialog of the system about their task is open.
    disabled: HashSet<isize>,
}

thread_local! {
    static APP: RefCell<App> = RefCell::new(App::default());
}

unsafe fn data_of<'a>(hwnd: HWND) -> Option<&'a OverlayData> {
    (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const OverlayData).as_ref()
}

unsafe fn register() -> Result<(), String> {
    let name = wide(OVERLAY_CLASS);
    let module = GetModuleHandleW(std::ptr::null());
    // The program's own icon, its app's, which Windows shows only for a window in the taskbar.
    let icon = LoadIconW(module, ICON_ID as *const u16);
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(overlay_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: module,
        hIcon: icon,
        hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: name.as_ptr(),
        hIconSm: icon,
    };
    if RegisterClassExW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(format!(
            "could not register the overlay window class: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn area(rect: &RECT) -> Area {
    (rect.left, rect.top, rect.right, rect.bottom)
}

unsafe fn work_of(monitor: *mut core::ffi::c_void) -> Option<RECT> {
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    (!monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
}

/// The work area of the monitor an app's first overlay goes to: the one of the app's window
/// `beside`, or the pointer's when the app has no window.
unsafe fn first_work_area(beside: Option<HWND>) -> Option<RECT> {
    if let Some(window) = beside {
        return work_of(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST));
    }
    let mut pointer = POINT { x: 0, y: 0 };
    if GetCursorPos(&mut pointer) == 0 {
        return None;
    }
    work_of(MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST))
}

/// Where the window's client area begins on the desktop.
unsafe fn client_origin(hwnd: HWND) -> (i32, i32) {
    let mut point = POINT { x: 0, y: 0 };
    ClientToScreen(hwnd, &mut point);
    (point.x, point.y)
}

/// The styles of an overlay's window: in the taskbar and Alt+Tab only when it is `listed`
/// there ([`in_window_lists`]), always on top when it stays so (`on_top`, [`stays_on_top`]),
/// drawn only by its visual; not activated by a click unless the overlay may take the focus; and
/// let through by the pointer when the overlay takes no input.
fn ex_style(focusable: bool, touchable: bool, on_top: bool, listed: bool) -> u32 {
    let mut style = WS_EX_NOREDIRECTIONBITMAP;
    // Without the first, the taskbar and Alt+Tab leave out a window that is not activated.
    style |= if listed {
        WS_EX_APPWINDOW
    } else {
        WS_EX_TOOLWINDOW
    };
    if on_top {
        style |= WS_EX_TOPMOST;
    }
    if !click_activates(focusable) {
        style |= WS_EX_NOACTIVATE;
    }
    if !touchable {
        style |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
    }
    style
}

/// What [`place`] puts an overlay's window after, and the flags it does so with: above every
/// other window when it stays there (`on_top`, [`stays_on_top`]), else where it is in the
/// desktop's order already.
fn place_order(on_top: bool) -> (HWND, u32) {
    if on_top {
        (HWND_TOPMOST, SWP_NOACTIVATE)
    } else {
        (std::ptr::null_mut(), SWP_NOACTIVATE | SWP_NOZORDER)
    }
}

/// Carries out what the window manager says about an overlay's window. `tasks` are the app's
/// task windows, by task ID.
///
/// # Safety
///
/// Called on the windows' thread.
pub(super) unsafe fn command(setup: &UiSetup, tasks: &HashMap<i32, HWND>, command: ToHost) {
    let beside = tasks.values().next().copied();
    let window = |task_id: i32| -> Option<HWND> {
        APP.with(|app| app.borrow().windows.get(&task_id).map(|hwnd| *hwnd as HWND))
    };
    match command {
        ToHost::Show {
            task_id,
            title,
            width,
            height,
            ..
        } => open(setup, beside, task_id, &title, (width, height)),
        ToHost::Retitle { task_id, title } => {
            if let Some(hwnd) = window(task_id) {
                SetWindowTextW(hwnd, wide(&title).as_ptr());
            }
        }
        // The window's size is its overlay's at its scale; both come with TaskSize too.
        ToHost::Resize { task_id, .. } => {
            if let Some(hwnd) = window(task_id) {
                place(hwnd);
            }
        }
        ToHost::TaskSize {
            task_id,
            width,
            height,
            scale,
            ..
        } => {
            if let Some((hwnd, data)) = window(task_id).and_then(|h| Some((h, data_of(h)?))) {
                data.guest_size.set((width.max(1), height.max(1)));
                data.scale.set(scale);
                data.pointer.task_resized((width, height));
                place(hwnd);
            }
        }
        ToHost::Overlay {
            task_id,
            left,
            top,
            display,
            focusable,
            touchable,
            owner_task_id,
            system_dialog,
        } => {
            if let Some((hwnd, data)) = window(task_id).and_then(|h| Some((h, data_of(h)?))) {
                let first = data.guest.replace(Some((left, top))).is_none();
                data.display.set(display);
                let flags = (
                    data.focusable.replace(focusable),
                    data.touchable.replace(touchable),
                );
                data.about.set(owner_task_id);
                data.system_dialog.set(system_dialog);
                let was_on_top = data.on_top.get();
                let restyled = first || flags != (focusable, touchable);
                if follow_owner(hwnd, data, tasks, restyled, !first) {
                    refresh_owners(tasks);
                }
                place(hwnd);
                if first {
                    // Never active when it appears: only the user's click may activate it.
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                if was_on_top && !data.on_top.get() {
                    leave_topmost(hwnd);
                }
            }
        }
        ToHost::Close { task_id } => {
            close(setup, task_id);
            refresh_owners(tasks);
        }
        // An overlay's window has one mode, no title bar and no editor of its own to describe.
        _ => {}
    }
}

/// Has each dialog of the system that is open follow the app's task windows, `tasks`, of which
/// one opened, or closes now and is no longer among them: the window of the task a dialog is
/// about owns the dialog's window while there is one. A window destroys the windows it owns with
/// itself, so this is called before one that closes goes.
///
/// # Safety
///
/// Called on the windows' thread, with the app's task windows.
pub unsafe fn follow_tasks(tasks: &HashMap<i32, HWND>) {
    let open: Vec<isize> = APP.with(|app| app.borrow().windows.values().copied().collect());
    for hwnd in open {
        let hwnd = hwnd as HWND;
        let Some(data) = data_of(hwnd) else {
            continue;
        };
        // One that is not shown yet takes its owner when it is.
        if data.guest.get().is_some() && follow_owner(hwnd, data, tasks, false, true) {
            place(hwnd);
        }
    }
    refresh_owners(tasks);
}

/// Has the overlay's window follow what it is and who owns it now: its owner, whether it stays on
/// top and whether it is in the taskbar. Its styles are set when one of them changed, or with
/// `restyled`. `shown` says the window is on the screen already. Returns whether its owner
/// changed.
unsafe fn follow_owner(
    hwnd: HWND,
    data: &OverlayData,
    tasks: &HashMap<i32, HWND>,
    restyled: bool,
    shown: bool,
) -> bool {
    // The window of the task a dialog of the system is about owns the dialog's.
    let about = data.about.get();
    let owner = tasks
        .get(&about)
        .filter(|_| about != 0)
        .map(|owner| (about, *owner as isize));
    let before = data.owner.replace(owner);
    let owner_changed = before != owner;
    if owner_changed {
        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner.map_or(0, |(_, owner)| owner));
        if owner.is_none() && shown {
            stay_in_place(hwnd, data);
        }
    }
    let system_dialog = data.system_dialog.get();
    let on_top = stays_on_top(system_dialog, owner.is_some());
    data.on_top.set(on_top);
    let listed = in_window_lists(system_dialog, owner.is_some());
    let listing_changed = data.listed.replace(listed) != listed;
    if listing_changed {
        // Before the taskbar makes its button.
        dress(hwnd, data);
    }
    if restyled || owner_changed || listing_changed {
        let (focusable, touchable) = (data.focusable.get(), data.touchable.get());
        restyle(hwnd, focusable, touchable, on_top, listed);
    }
    if shown && listing_changed {
        if let Err(why) = super::taskbar::list(hwnd, listed) {
            note(None, &why);
        }
    }
    if let (true, true, Some((_, owner))) = (shown, owner_changed, owner) {
        above_owner(hwnd, owner as HWND);
    }
    owner_changed
}

/// The window that owned the dialog's is going: the dialog stays where it was over it, when no
/// other overlay of the app shares its plane.
unsafe fn stay_in_place(hwnd: HWND, data: &OverlayData) {
    let Some(guest) = data.guest.get() else {
        return;
    };
    let host = client_origin(hwnd);
    APP.with(|app| {
        let mut app = app.borrow_mut();
        if app.windows.len() == 1 {
            app.plane.moved_to(guest, host);
        }
    });
}

/// Puts the window just above the one that owns it now. Windows keeps the two in order only once
/// one of them is moved in it, and until then the owner, which takes no input, could cover it.
unsafe fn above_owner(hwnd: HWND, owner: HWND) {
    let before = GetWindow(owner, GW_HWNDPREV);
    if before == hwnd {
        return;
    }
    let topmost =
        !before.is_null() && GetWindowLongPtrW(before, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
    // After a topmost window comes the top of the ordinary ones.
    let after = if before.is_null() || topmost {
        HWND_TOP
    } else {
        before
    };
    reorder(hwnd, after);
}

/// Gives the window its icon and its button for the taskbar when it is listed there, and takes
/// the button back when it no longer is. A dialog about an app is on that app's button with its
/// icon, as the program's own windows are; one about no app on a button of its own, with the
/// product's icon.
unsafe fn dress(hwnd: HWND, data: &OverlayData) {
    if data.listed.get() {
        take_icon(hwnd, data);
    }
    if shows_product() {
        let id = data.listed.get().then_some(super::SYSTEM_DIALOG_ITEM);
        if let Err(why) = super::taskbar::own_item(hwnd, id) {
            note(None, &why);
        }
    }
}

/// Whether this program shows the dialogs about no app, under the guest's own system.
fn shows_product() -> bool {
    APP.with(|app| dialog_shows_product(&app.borrow().package))
}

/// Gives the window the icon it has in the taskbar, at the sizes of its DPI: the product's for a
/// dialog about no app, else its app's as the window manager last sent it. The window class has
/// the icon its program was made with.
unsafe fn take_icon(hwnd: HWND, data: &OverlayData) {
    let png = if shows_product() {
        super::product_icon()
    } else {
        super::live_icon::current().map(|icon| icon.icon_png.clone())
    };
    if let Some(icons) = png.and_then(|png| super::live_icon::apply(hwnd, &png)) {
        // The icons the window showed until now are destroyed only after it let go of them.
        data.icons.replace(Some(icons));
    }
}

/// The app's icon changed: a dialog about it that is in the taskbar shows the new one.
///
/// # Safety
///
/// Called on the windows' thread.
pub unsafe fn icon_changed() {
    let open: Vec<isize> = APP.with(|app| app.borrow().windows.values().copied().collect());
    for hwnd in open {
        let hwnd = hwnd as HWND;
        if let Some(data) = data_of(hwnd).filter(|data| data.listed.get()) {
            take_icon(hwnd, data);
        }
    }
}

/// Closes every overlay window, as when the windows' thread ends.
pub(super) fn close_all(setup: &UiSetup) {
    let open: Vec<i32> = APP.with(|app| app.borrow().windows.keys().copied().collect());
    for task_id in open {
        close(setup, task_id);
    }
}

/// Disables each task window a dialog of the system about its task is open over, and enables
/// again each one this disabled whose dialogs are all gone. A task window disabled for any
/// other reason is left as it is.
///
/// # Safety
///
/// Called on the windows' thread, with the app's task windows.
pub(super) unsafe fn refresh_owners(tasks: &HashMap<i32, HWND>) {
    let owners: Vec<i32> = APP.with(|app| {
        app.borrow()
            .windows
            .values()
            .filter_map(|hwnd| data_of(*hwnd as HWND)?.owner.get().map(|(task, _)| task))
            .collect()
    });
    for (task_id, hwnd) in tasks {
        let key = *hwnd as isize;
        let blocked = !owner_takes_input(*task_id, owners.iter().copied());
        let was = APP.with(|app| app.borrow().disabled.contains(&key));
        if blocked && !was {
            EnableWindow(*hwnd, 0);
            APP.with(|app| app.borrow_mut().disabled.insert(key));
        } else if !blocked && was {
            EnableWindow(*hwnd, 1);
            APP.with(|app| app.borrow_mut().disabled.remove(&key));
        }
    }
    // A task window that closed is no longer held.
    let open: HashSet<isize> = tasks.values().map(|hwnd| *hwnd as isize).collect();
    APP.with(|app| app.borrow_mut().disabled.retain(|hwnd| open.contains(hwnd)));
}

fn close(setup: &UiSetup, task_id: i32) {
    let presenter = setup
        .presenters
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&task_id);
    let hwnd = APP.with(|app| app.borrow_mut().windows.remove(&task_id));
    if let Some(presenter) = &presenter {
        presenter.close();
    }
    if let Some(hwnd) = hwnd {
        let hwnd = hwnd as HWND;
        // SAFETY: a window of this thread.
        unsafe {
            if let Some(data) = data_of(hwnd).filter(|data| data.listed.replace(false)) {
                dress(hwnd, data);
            }
            DestroyWindow(hwnd);
        }
    }
    if let Some(presenter) = presenter {
        presenter.release();
    }
}

unsafe fn open(setup: &UiSetup, beside: Option<HWND>, task_id: i32, title: &str, size: (u32, u32)) {
    if APP.with(|app| app.borrow().windows.contains_key(&task_id)) {
        return;
    }
    if let Err(why) = register() {
        note(setup.logger.as_deref(), &why);
        return;
    }
    let kept = APP.with(|app| {
        let mut app = app.borrow_mut();
        if !app.read {
            // Where the user's drag left this app's overlays the last time.
            app.read = true;
            app.package = setup.package.clone();
            app.places = setup.overlay_places.clone();
            let kept = app
                .places
                .as_deref()
                .and_then(|dir| remembered(dir, &app.package));
            app.plane = OverlayPlane::new(kept);
        }
        app.plane.anchor()
    });
    let size = (size.0.max(1), size.1.max(1));
    let data = Box::into_raw(Box::new(OverlayData {
        task_id,
        report: Arc::clone(&setup.report),
        presenter: RefCell::new(None),
        pointer: PointerWindow::new(task_id, size, setup.input.clone(), None),
        keys: KeyWindow::new(task_id, setup.input.clone()),
        ime: ImeWindow::new(task_id, setup.input.clone(), setup.logger.clone()),
        guest: Cell::new(None),
        display: Cell::new((0, 0)),
        guest_size: Cell::new(size),
        scale: Cell::new((1, 1)),
        shown_scale: Cell::new((1, 1)),
        focusable: Cell::new(false),
        touchable: Cell::new(true),
        press: Cell::new(None),
        owner: Cell::new(None),
        about: Cell::new(0),
        system_dialog: Cell::new(false),
        on_top: Cell::new(true),
        listed: Cell::new(false),
        icons: RefCell::new(None),
    }));
    // On the monitor it will first be placed on, so the DPI it reports is that monitor's: where
    // the app's plane was left on the desktop, or else the monitor of the app's window.
    let (x, y) = match kept {
        Some(anchor) => anchor.host,
        None => first_work_area(beside).map_or((0, 0), |work| (work.left, work.top)),
    };
    let hwnd = CreateWindowExW(
        ex_style(false, true, true, false),
        wide(OVERLAY_CLASS).as_ptr(),
        wide(title).as_ptr(),
        WS_POPUP,
        x,
        y,
        size.0 as i32,
        size.1 as i32,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        GetModuleHandleW(std::ptr::null()),
        data as *const std::ffi::c_void,
    );
    if hwnd.is_null() {
        drop(Box::from_raw(data));
        note(
            setup.logger.as_deref(),
            &format!(
                "could not open the window of overlay {task_id}: {}",
                std::io::Error::last_os_error()
            ),
        );
        return;
    }
    super::pointer::deliver_contacts_at_once(hwnd);
    let Some(data) = data_of(hwnd) else {
        return;
    };
    // Its document is made once the guest reports an editor that takes text in it.
    data.ime.attach(hwnd);
    data.keys.attach(hwnd);
    // Its frames are shown in it as they come, at its scale, see-through where the app drew
    // nothing; the window itself takes the size the window manager says.
    data.pointer.set_held(true);
    {
        match WindowPresenter::new_see_through(
            task_id,
            Arc::clone(&setup.surfaces),
            hwnd as isize,
            size,
            setup.logger.clone(),
        ) {
            Ok(presenter) => {
                presenter.set_held(true);
                *data.presenter.borrow_mut() = Some(Arc::clone(&presenter));
                setup
                    .presenters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(task_id, presenter);
            }
            Err(why) => note(
                setup.logger.as_deref(),
                &format!("overlay {task_id}'s window cannot show frames: {why}"),
            ),
        }
    }
    APP.with(|app| app.borrow_mut().windows.insert(task_id, hwnd as isize));
    // The scale of its monitor, which the window manager answers with the overlay's size there.
    (setup.report)(FromHost::Dpi {
        task_id,
        dpi: GetDpiForWindow(hwnd).max(96),
    });
    note(
        setup.logger.as_deref(),
        &format!(
            "opened the window of app overlay window {task_id} ({}x{})",
            size.0, size.1
        ),
    );
}

/// Gives the window the styles of an overlay that may or may not take the focus and input,
/// that stays above every other window or not (`on_top`), and that is in the taskbar or not
/// (`listed`). One that does not stay on top keeps its place in the desktop's order:
/// [`leave_topmost`] takes it out of the topmost band, once.
unsafe fn restyle(hwnd: HWND, focusable: bool, touchable: bool, on_top: bool, listed: bool) {
    let mut style = ex_style(focusable, touchable, on_top, listed);
    if !on_top {
        // Only SetWindowPos moves a window out of the topmost band. The style says the band the
        // window is in until then, so that call finds it there.
        style |= GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST;
    }
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style as isize);
    if style & WS_EX_LAYERED != 0 {
        // A layered window shows nothing until it is given its opacity.
        SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
    }
    SetWindowPos(
        hwnd,
        std::ptr::null_mut(),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );
    if on_top {
        reorder(hwnd, HWND_TOPMOST);
    }
}

/// Puts the window after `after` in the desktop's order, without moving or activating it.
unsafe fn reorder(hwnd: HWND, after: HWND) {
    SetWindowPos(
        hwnd,
        after,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
    );
}

/// Takes the window out of the topmost band. That leaves it in front of every ordinary window,
/// which a window of a program in the background could not reach by asking for the top, and
/// from there on it is one of them.
unsafe fn leave_topmost(hwnd: HWND) {
    reorder(hwnd, HWND_NOTOPMOST);
}

/// The user pressed the window. Activating a window brings it forward; the window of a dialog
/// of the system that may not take the focus is brought forward without it.
unsafe fn pressed(hwnd: HWND, data: &OverlayData) {
    if data.system_dialog.get() && !click_activates(data.focusable.get()) {
        reorder(hwnd, HWND_TOP);
    }
}

/// Puts the window where its overlay is on the app's plane, at the overlay's size on its
/// monitor, or, on each axis a drag of the app has carried past the plane, under the pointer.
/// Nothing until the window manager has said where the overlay is.
unsafe fn place(hwnd: HWND) {
    let Some(data) = data_of(hwnd) else {
        return;
    };
    let Some(guest) = data.guest.get() else {
        return;
    };
    let Some(work) = work_of(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) else {
        return;
    };
    let scale = data.scale.get();
    let guest_size = data.guest_size.get();
    let scaled = to_window_size(guest_size, scale);
    let size = shown_size(scaled, area(&work));
    // A window shown smaller than its overlay's size there shows the frames, and measures the
    // pointer, at the scale it has.
    let shown_scale = if size == scaled {
        scale
    } else {
        (size.0.max(1), guest_size.0.max(1))
    };
    data.shown_scale.set(shown_scale);
    data.pointer.set_scale(shown_scale);
    if let Some(presenter) = data.presenter.borrow().as_deref() {
        presenter.set_scale(shown_scale);
    }
    if let Some((_, owner)) = data.owner.get() {
        // A dialog of the system: centred on the window of its task, on that window's monitor.
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(owner as HWND, &mut rect) != 0 {
            let work =
                work_of(MonitorFromWindow(owner as HWND, MONITOR_DEFAULTTONEAREST)).unwrap_or(work);
            let at = owned_dialog_place(area(&rect), size, area(&work));
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                at.0,
                at.1,
                size.0 as i32,
                size.1 as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            remap_input(hwnd, data);
            return;
        }
    }
    let display = data.display.get();
    let placed = APP.with(|app| {
        app.borrow_mut().plane.place(guest, scale, || {
            first_place(guest, guest_size, display, size, area(&work))
        })
    });
    let host = match data.press.get() {
        // While a press lasts the window is where the drag has it, on any monitor; it is
        // brought into reach when the press ends.
        Some(mut press) => {
            press.drag.app_moved(guest, placed, shown_scale);
            data.press.set(Some(press));
            press.drag.window_at(placed, shown_scale)
        }
        None => {
            // Kept in reach on the monitor that place is on.
            let host = within_reach(placed, size, work);
            if host != placed {
                APP.with(|app| app.borrow_mut().plane.moved_to(guest, host));
            }
            host
        }
    };
    let (after, flags) = place_order(data.on_top.get());
    SetWindowPos(
        hwnd,
        after,
        host.0,
        host.1,
        size.0 as i32,
        size.1 as i32,
        flags,
    );
    remap_input(hwnd, data);
}

/// `at` moved as little as it takes to keep a window of `size` there on the work area of the
/// monitor it is most on; `work` when there is no monitor to ask.
unsafe fn within_reach(at: (i32, i32), size: (u32, u32), work: RECT) -> (i32, i32) {
    let rect = RECT {
        left: at.0,
        top: at.1,
        right: at.0 + size.0 as i32,
        bottom: at.1 + size.1 as i32,
    };
    let on = work_of(MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST)).unwrap_or(work);
    kept_on(at, size, area(&on))
}

/// Puts every overlay window of the app where the plane has it now.
unsafe fn place_all() {
    let open: Vec<isize> = APP.with(|app| app.borrow().windows.values().copied().collect());
    for hwnd in open {
        place(hwnd as HWND);
    }
}

/// Tells the window's pointer input how to give the app the pointer while a press lasts, for
/// the window as it is placed now.
unsafe fn remap_input(hwnd: HWND, data: &OverlayData) {
    let remap = match (data.press.get(), data.guest.get()) {
        (Some(press), Some(guest)) => Some(press.drag.input(
            client_origin(hwnd),
            guest,
            data.shown_scale.get(),
        )),
        _ => None,
    };
    data.pointer.set_remap(remap);
}

/// The contact a pointer message is about, and where it is on the desktop: the mouse's left
/// button (`None`) or a touch or pen contact. `None` for any other message, a mouse message
/// Windows made from a touch, or a pointer that is a mouse.
unsafe fn contact_of(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<(Option<u32>, (i32, i32))> {
    match message {
        WM_LBUTTONDOWN | WM_MOUSEMOVE => {
            if made_from_touch_or_pen(GetMessageExtraInfo()) {
                return None;
            }
            let (x, y) = message_point(lparam);
            let origin = client_origin(hwnd);
            Some((None, (origin.0 + x as i32, origin.1 + y as i32)))
        }
        WM_POINTERDOWN | WM_POINTERUPDATE => {
            let pointer_id = (wparam & 0xffff) as u32;
            let mut kind: POINTER_INPUT_TYPE = 0;
            if GetPointerType(pointer_id, &mut kind) == 0 || !matches!(kind, PT_TOUCH | PT_PEN) {
                return None;
            }
            let mut info: POINTER_INFO = std::mem::zeroed();
            if GetPointerInfo(pointer_id, &mut info) == 0 {
                return None;
            }
            let at = info.ptPixelLocation;
            Some((Some(pointer_id), (at.x, at.y)))
        }
        _ => None,
    }
}

/// A press begins on the window, at `at` on the desktop.
unsafe fn begin_press(hwnd: HWND, data: &OverlayData, pointer_id: Option<u32>, at: (i32, i32)) {
    // A second finger is the app's like the first, and moves nothing. A dialog of the system
    // stays over its task's window: a press on it is the dialog's, never a drag.
    if data.press.get().is_some() || data.owner.get().is_some() {
        return;
    }
    let Some(guest) = data.guest.get() else {
        return;
    };
    let drag = OverlayDrag::press(
        at,
        client_origin(hwnd),
        data.shown_scale.get(),
        guest,
        data.guest_size.get(),
        data.display.get(),
    );
    data.press.set(Some(Press { pointer_id, drag }));
    data.pointer.set_remap(Some(InputRemap::SAME));
}

/// The pointer of the press moved to `at`. Whether the window now follows it on some axis.
unsafe fn press_moved(
    hwnd: HWND,
    data: &OverlayData,
    pointer_id: Option<u32>,
    at: (i32, i32),
) -> bool {
    let Some(mut press) = data.press.get().filter(|p| p.pointer_id == pointer_id) else {
        return false;
    };
    let slop = dip_to_px(PUSH_SLOP_DIP, GetDpiForWindow(hwnd).max(96)) as i32;
    let carried = press.drag.carried();
    press
        .drag
        .pointer_moved(at, client_origin(hwnd), data.shown_scale.get(), slop);
    data.press.set(Some(press));
    if !carried && press.drag.carried() {
        // The window manager asks for the overlay's density only once the drag ends.
        (data.report)(FromHost::Dragging {
            task_id: data.task_id,
            dragging: true,
        });
    }
    press.drag.carried()
}

/// The press of `pointer_id` ended. When the window followed a drag, the app's plane is put
/// where the drag left it (brought into reach on the monitor it is most on), the app's other
/// overlays follow, and the place is remembered for the app.
unsafe fn end_press(hwnd: HWND, data: &OverlayData, pointer_id: Option<u32>) {
    let Some(press) = data.press.get().filter(|p| p.pointer_id == pointer_id) else {
        return;
    };
    data.press.set(None);
    data.pointer.set_remap(None);
    if !press.drag.carried() {
        // Where its app has it, kept in reach as when no press lasts.
        place(hwnd);
        return;
    }
    settle_drag(hwnd, data);
    // The drag is over, on the monitor it ended on: the window manager may ask Android to draw
    // the overlay at that monitor's density now.
    (data.report)(FromHost::Dragging {
        task_id: data.task_id,
        dragging: false,
    });
}

/// Puts the app's plane where a drag that ended left the window, brought into reach on the
/// monitor it is most on, and remembers it for the app.
unsafe fn settle_drag(hwnd: HWND, data: &OverlayData) {
    let Some(guest) = data.guest.get() else {
        return;
    };
    let mut window: RECT = std::mem::zeroed();
    if GetWindowRect(hwnd, &mut window) == 0 {
        return;
    }
    let size = (
        (window.right - window.left).max(1) as u32,
        (window.bottom - window.top).max(1) as u32,
    );
    let at = client_origin(hwnd);
    let host = within_reach(at, size, window);
    let kept = APP.with(|app| {
        let mut app = app.borrow_mut();
        let anchor = app.plane.moved_to(guest, host);
        app.places
            .as_deref()
            .map(|dir| remember(dir, &app.package, anchor))
    });
    if let Some(Err(why)) = kept {
        note(None, &why);
    }
    // On a monitor of another scale the window has heard its new size from the window manager.
    place_all();
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    let Some(data) = data_of(hwnd) else {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    };
    match message {
        // Only an overlay that may take the focus is activated, and only by a click.
        WM_MOUSEACTIVATE => {
            pressed(hwnd, data);
            return if click_activates(data.focusable.get()) {
                MA_ACTIVATE as LRESULT
            } else {
                MA_NOACTIVATE as LRESULT
            };
        }
        // Chosen in the taskbar or Alt+Tab, or clicked: a dialog of the system comes forward,
        // also one that a click does not activate.
        WM_ACTIVATE if wparam & 0xffff != 0 && data.system_dialog.get() => {
            reorder(hwnd, HWND_TOP);
        }
        // It has no minimize box and is never minimized: an overlay's place is its app's.
        WM_SYSCOMMAND if wparam & 0xfff0 == SC_MINIMIZE as usize => return 0,
        // A touch or the pen, which the window hears without a mouse's activation.
        WM_POINTERDOWN => pressed(hwnd, data),
        // All of it is the app's: no border to resize by, no caption to drag by.
        WM_NCHITTEST => return HTCLIENT as LRESULT,
        // No close button, and Alt+F4 closes nothing: the app removes its overlay.
        WM_CLOSE => return 0,
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            BeginPaint(hwnd, &mut paint);
            EndPaint(hwnd, &paint);
            return 0;
        }
        WM_SIZE => {
            let view = ((lparam & 0xffff) as u32, ((lparam >> 16) & 0xffff) as u32);
            if view.0 > 0 && view.1 > 0 {
                if let Some(presenter) = data.presenter.borrow().clone() {
                    presenter.view_resized(view);
                }
            }
            return 0;
        }
        WM_DPICHANGED => {
            // The window manager answers with the overlay's size on this monitor; the size
            // Windows suggests is not taken.
            (data.report)(FromHost::Dpi {
                task_id: data.task_id,
                dpi: ((wparam & 0xffff) as u32).max(96),
            });
            if data.listed.get() {
                take_icon(hwnd, data);
            }
            return 0;
        }
        WM_NCDESTROY => {
            // Its ID no longer names a window, whoever destroyed it.
            APP.with(|app| {
                app.borrow_mut()
                    .windows
                    .retain(|_, open| *open != hwnd as isize)
            });
            data.ime.detach();
            data.keys.detach(hwnd);
            super::pointer::forget_contacts(hwnd);
            let data = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut OverlayData;
            if !data.is_null() {
                drop(Box::from_raw(data));
            }
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        _ => {}
    }
    // A press and its moves, before the app hears them, so it hears them as the press found
    // the window.
    let contact = contact_of(hwnd, message, wparam, lparam);
    let mut follows = false;
    if let Some((pointer_id, at)) = contact {
        match message {
            WM_LBUTTONDOWN | WM_POINTERDOWN => begin_press(hwnd, data, pointer_id, at),
            WM_MOUSEMOVE | WM_POINTERUPDATE => follows = press_moved(hwnd, data, pointer_id, at),
            _ => {}
        }
    }
    let mut result = data.pointer.handle(hwnd, message, wparam, lparam);
    if result.is_none() {
        result = data.keys.handle(hwnd, message, wparam, lparam);
    }
    if result.is_none() {
        result = data.ime.handle(hwnd, message, wparam, lparam);
    }
    // Then the window follows the drag, and a press that ended puts the plane where it left it.
    if follows {
        place(hwnd);
    }
    match message {
        WM_LBUTTONUP => end_press(hwnd, data, None),
        // The mouse was taken by another window, or the button came up elsewhere.
        WM_CAPTURECHANGED if lparam as HWND != hwnd => end_press(hwnd, data, None),
        WM_POINTERUP | WM_POINTERCAPTURECHANGED => {
            end_press(hwnd, data, Some((wparam & 0xffff) as u32))
        }
        _ => {}
    }
    match result {
        Some(result) => result,
        None => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr41_an_overlay_window_is_borderless_on_top_and_out_of_the_taskbar() {
        for (focusable, touchable) in [(false, true), (true, true), (false, false)] {
            let style = ex_style(
                focusable,
                touchable,
                stays_on_top(false, false),
                in_window_lists(false, false),
            );
            assert_ne!(style & WS_EX_TOPMOST, 0);
            assert_ne!(style & WS_EX_TOOLWINDOW, 0);
            assert_eq!(style & WS_EX_APPWINDOW, 0);
            assert_ne!(style & WS_EX_NOREDIRECTIONBITMAP, 0);
        }
    }

    #[test]
    fn fr41_a_system_anr_dialog_opens_a_host_window_over_its_apps_window() {
        // Owned by its task's window: above that window, not above every window, and still
        // out of the taskbar; a click does not activate a dialog that takes no focus.
        let style = ex_style(
            false,
            true,
            stays_on_top(true, true),
            in_window_lists(true, true),
        );
        assert_eq!(style & WS_EX_TOPMOST, 0);
        assert_ne!(style & WS_EX_TOOLWINDOW, 0);
        assert_eq!(style & WS_EX_APPWINDOW, 0);
        assert_ne!(style & WS_EX_NOACTIVATE, 0);
        assert_eq!(style & WS_EX_TRANSPARENT, 0);
    }

    #[test]
    fn fr41_other_windows_may_cover_a_system_dialog() {
        // With a task's window that owns it and without, whatever it takes: no topmost style,
        // and a move, a resize or a scale leaves it where it is in the desktop's order.
        for owned in [true, false] {
            let on_top = stays_on_top(true, owned);
            for (focusable, touchable) in [(false, true), (true, true), (false, false)] {
                let listed = in_window_lists(true, owned);
                let style = ex_style(focusable, touchable, on_top, listed);
                assert_eq!(style & WS_EX_TOPMOST, 0);
                // Out of the taskbar while a window owns it.
                assert_eq!(style & WS_EX_TOOLWINDOW != 0, owned);
            }
            let (after, flags) = place_order(on_top);
            assert_ne!(after, HWND_TOPMOST);
            assert_ne!(flags & SWP_NOZORDER, 0);
            assert_ne!(flags & SWP_NOACTIVATE, 0);
        }
    }

    #[test]
    fn fr41_a_system_dialog_without_an_owner_is_in_the_taskbar() {
        // Whatever it takes: a window that is not activated by a click is there only with the
        // style that asks for it, and a tool window never is.
        for (focusable, touchable) in [(false, true), (true, true), (false, false)] {
            let style = ex_style(
                focusable,
                touchable,
                stays_on_top(true, false),
                in_window_lists(true, false),
            );
            assert_ne!(style & WS_EX_APPWINDOW, 0);
            assert_eq!(style & WS_EX_TOOLWINDOW, 0);
            assert_eq!(style & WS_EX_NOACTIVATE != 0, !focusable);
        }
    }

    #[test]
    fn fr41_an_apps_overlay_is_placed_above_every_window() {
        let (after, flags) = place_order(stays_on_top(false, false));
        assert_eq!(after, HWND_TOPMOST);
        assert_eq!(flags & SWP_NOZORDER, 0);
        assert_ne!(flags & SWP_NOACTIVATE, 0);
    }

    #[test]
    fn fr41_a_click_activates_only_an_overlay_that_may_take_the_focus() {
        assert_ne!(ex_style(false, true, true, false) & WS_EX_NOACTIVATE, 0);
        assert_eq!(ex_style(true, true, true, false) & WS_EX_NOACTIVATE, 0);
    }

    #[test]
    fn fr41_the_pointer_passes_through_an_overlay_that_takes_no_input() {
        let through = WS_EX_LAYERED | WS_EX_TRANSPARENT;
        assert_eq!(ex_style(false, false, true, false) & through, through);
        assert_eq!(ex_style(false, true, true, false) & through, 0);
    }

    #[test]
    fn fr41_overlay_ids_are_told_from_task_ids() {
        assert!(is_overlay(OVERLAY_ID_BASE));
        assert!(is_overlay(OVERLAY_ID_BASE + 7));
        assert!(!is_overlay(42));
        assert!(!is_overlay(1_000_042));
    }
}
