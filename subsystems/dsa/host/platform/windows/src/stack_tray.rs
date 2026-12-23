//! DSA's own icon in the notification area, held by `dsa-tray.exe`.
//!
//! The icon is not the window manager's: [Stop all] ends the window manager, and the icon has
//! to stay so that [Start] can bring it back. `dsa-tray.exe` starts at sign-in, holds only the
//! icon and its menu, and is the one DSA program besides the service that a full stop leaves.
//!
//! What the menu offers, what the tooltip says and what each item does are
//! [`dsa_host_core::stack_tray`]'s; this module puts them on the taskbar. The state comes from a
//! watch of the status on a thread of its own, which posts to the icon's window when the
//! service says the state changed. [Stop all] runs on a worker thread, which asks the icon's
//! thread to show the question when app windows are open, so the icon keeps answering while
//! Android shuts down.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_host_core::host_api::{HostApiClient, StatusNews};
use dsa_host_core::stack_tray::{self, MenuFacts, Stack, StatusBoard, StopWait, TrayBadge};
use dsa_host_core::ui_text::stack_tray::{stack_tray_words, StackTrayWords};
use dsa_transport::Stop;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DispatchMessageW, GetCursorPos, GetMessageW,
    PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, TranslateMessage,
    HICON, MSG, WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_SETTINGCHANGE, WNDCLASSEXW, WS_POPUP,
};

use crate::compositor::background::dsa_icon;
use crate::compositor::background::{opened_by_keyboard, tray_anchor};
use crate::compositor::fluent_dialog::{self, Answer, DialogText};
use crate::compositor::fluent_menu::{self, MenuEntry, MenuItem};
use crate::compositor::shutdown::QUIT_EVENT;
use crate::pipe::NamedPipeConnector;

/// The icon's identity, so Windows remembers whether the user shows it on the taskbar.
const ICON_GUID: u128 = 0x5d1f_3a6e_8c42_4b17_9e0d_7a2c_61b4_f803;
/// The icon's ID when it goes by its window instead (Windows refuses a GUID it first saw with
/// another program's path, as after DSA moved).
const ICON_ID: u32 = 1;

/// The state changed: the tooltip is written again.
const WM_STATE: u32 = WM_APP + 1;
/// The notification area's messages about the icon.
const WM_TRAY: u32 = WM_APP + 2;
/// The worker of a [Stop all] asks the question; `wparam` is how many app windows are open.
const WM_ASK: u32 = WM_APP + 3;
/// A left click or Enter on the icon, with version 4 of the notification area's messages.
const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;

/// The service's local API, as every DSA program in the session reaches it.
fn connect(build: &str) -> Result<HostApiClient, String> {
    HostApiClient::connect(
        &mut NamedPipeConnector {
            name: crate::host_config::DEFAULT_PIPE_NAME.into(),
        },
        build,
        Duration::from_secs(5),
    )
    .map_err(|e| e.to_string())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Whether a window manager runs in this session: its quit event exists exactly while it does.
pub fn window_manager_runs() -> bool {
    let name = wide(QUIT_EVENT);
    // SAFETY: a NUL-terminated name; the handle is closed at once.
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if event.is_null() {
        return false;
    }
    // SAFETY: the handle opened above.
    unsafe { CloseHandle(event) };
    true
}

/// The stack as this session reaches it: the service through its pipe, the window manager
/// through its quit event and its program.
struct WindowsStack {
    board: Arc<StatusBoard>,
    build: String,
}

impl Stack for WindowsStack {
    fn open_app_windows(&mut self) -> Result<usize, String> {
        match self.board.get() {
            // A stopped Android has no task, and no window to close.
            None | Some(dsa_host_core::session::SessionState::Stopped) => Ok(0),
            Some(_) => Ok(connect(&self.build)?
                .tasks()
                .map_err(|e| e.to_string())?
                .tasks
                .len()),
        }
    }

    fn stop_guest(&mut self) -> Result<(), String> {
        if self.board.get() == Some(dsa_host_core::session::SessionState::Stopped) {
            return Ok(());
        }
        connect(&self.build)?
            .stop()
            .map(drop)
            .map_err(|e| format!("Android could not be stopped: {e}"))
    }

    fn wait_until_stopped(&mut self) -> Result<(), String> {
        self.board.wait_until_stopped()
    }

    fn window_manager_runs(&mut self) -> bool {
        window_manager_runs()
    }

    fn end_window_manager(&mut self) -> Result<(), String> {
        let name = wide(QUIT_EVENT);
        // SAFETY: a NUL-terminated name; the handle is closed below.
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if event.is_null() {
            // It ended already.
            return Ok(());
        }
        // SAFETY: the handle opened above, closed once.
        let set = unsafe { SetEvent(event) } != 0;
        unsafe { CloseHandle(event) };
        if set {
            Ok(())
        } else {
            Err(format!(
                "the window manager could not be told to end: {}",
                std::io::Error::last_os_error()
            ))
        }
    }

    fn start_window_manager(&mut self) -> Result<(), String> {
        let beside = std::env::current_exe().ok();
        let program = crate::app_window::launch::window_manager_path(beside.as_deref())
            .ok_or("the window manager is not installed")?;
        crate::app_window::launch::run_in_background(&program, "")
    }

    fn start_guest(&mut self) -> Result<(), String> {
        connect(&self.build)?
            .start()
            .map(drop)
            .map_err(|e| format!("Android could not be started: {e}"))
    }

    fn start_at_sign_in(&mut self) -> Result<bool, String> {
        stack_tray::read_start_at_sign_in(&mut connect(&self.build)?)
    }

    fn set_start_at_sign_in(&mut self, on: bool) -> Result<bool, String> {
        stack_tray::write_start_at_sign_in(
            &mut connect(&self.build)?,
            &dsa_host_core::android_api::SETTINGS_WIRE,
            on,
        )
    }
}

/// What the icon's thread keeps.
struct State {
    window: HWND,
    icon: HICON,
    /// Whether `icon` was made here and must be destroyed, rather than the system's.
    own_icon: bool,
    /// The state badge `icon` carries.
    badge: TrayBadge,
    by_guid: bool,
    added: bool,
    words: StackTrayWords,
    taskbar_created: u32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// The board the watch of the status fills.
static BOARD: Mutex<Option<Arc<StatusBoard>>> = Mutex::new(None);
/// The icon's window, for the threads that post to it.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// Whether a [Stop all] or a [Start] is under way.
static BUSY: AtomicBool = AtomicBool::new(false);
/// Where the answer to the question goes.
static ANSWER: Mutex<Option<SyncSender<bool>>> = Mutex::new(None);
/// What the program logs with.
/// What a line is logged with.
type LogLine = Arc<dyn Fn(&str) + Send + Sync>;
static LOG: Mutex<Option<LogLine>> = Mutex::new(None);

fn log(line: &str) {
    if let Some(log) = LOG.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        log(line);
    }
}

fn board() -> Arc<StatusBoard> {
    BOARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(|| Arc::new(StatusBoard::new()))
        .clone()
}

fn post(message: u32, wparam: WPARAM) {
    let window = WINDOW.load(Ordering::SeqCst);
    if window != 0 {
        // SAFETY: posting to the icon's window; a stale handle fails harmlessly.
        unsafe { PostMessageW(window as HWND, message, wparam, 0) };
    }
}

/// Shows the icon and serves its menu until the user signs out. `log` gets what went wrong.
pub fn run(log_line: LogLine) -> Result<(), String> {
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(log_line);
    // SAFETY: changes this thread's DPI awareness only.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let _com = crate::start_menu::ComApartment::enter();
    let class = wide("DsaTray");
    // SAFETY: the module handle of this process.
    let instance = unsafe { GetModuleHandleW(null()) };
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(window_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class.as_ptr(),
        hIconSm: null_mut(),
    };
    // SAFETY: the name outlives the class, which lives as long as the process.
    unsafe { RegisterClassExW(&wc) };
    let taskbar = wide("TaskbarCreated");
    // SAFETY: a NUL-terminated message name.
    let taskbar_created = unsafe { RegisterWindowMessageW(taskbar.as_ptr()) };
    // A hidden top-level window: the notification area sends it the icon's messages, sign-out
    // ends it, and a menu needs a window that can come to the front.
    // SAFETY: a window of the class registered above.
    let window = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if window.is_null() {
        return Err(format!(
            "could not open the icon's window: {}",
            std::io::Error::last_os_error()
        ));
    }
    let words = stack_tray_words(crate::ui_language::user_language());
    let badge = stack_tray::badge(board().get());
    let (icon, own_icon) = dsa_icon(window, badge);
    STATE.with(|state| {
        *state.borrow_mut() = Some(State {
            window,
            icon,
            own_icon,
            badge,
            by_guid: true,
            added: false,
            words,
            taskbar_created,
        })
    });
    WINDOW.store(window as isize, Ordering::SeqCst);
    add_icon();

    // The watch of the status, on a thread of its own: it waits on the service with no time
    // limit, and between watches until the service starts.
    let stop = Stop::new();
    let watching = {
        let stop = stop.clone();
        let board = board();
        std::thread::Builder::new()
            .name("dsa-tray-status".into())
            .spawn(move || {
                let build = format!("dsa-tray {}", crate::VERSION);
                dsa_host_core::follower::follow_status(
                    &stop,
                    &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
                    || connect(&build),
                    |news| {
                        if let StatusNews::Status(now) = news {
                            if board.set(Some(now.state)) {
                                post(WM_STATE, 0);
                            }
                        }
                    },
                    |why| {
                        log(why);
                        if board.set(None) {
                            post(WM_STATE, 0);
                        }
                    },
                );
            })
            .map_err(|e| format!("could not start the watch of the status: {e}"))?
    };

    // SAFETY: the usual message loop of this thread's windows. Sign-out ends it.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    remove_icon();
    WINDOW.store(0, Ordering::SeqCst);
    stop.stop();
    let _ = watching.join();
    Ok(())
}

fn icon_data(state: &State) -> NOTIFYICONDATAW {
    // SAFETY: a plain C structure, all zero is its empty value.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = state.window;
    data.uID = ICON_ID;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = state.icon;
    if state.by_guid {
        data.uFlags |= NIF_GUID;
        data.guidItem = GUID::from_u128(ICON_GUID);
    }
    let tip = stack_tray::tooltip(board().get(), &state.words);
    let units: Vec<u16> = tip.encode_utf16().take(data.szTip.len() - 1).collect();
    data.szTip[..units.len()].copy_from_slice(&units);
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    data
}

/// Adds the icon to the notification area.
fn add_icon() {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let Some(state) = state.as_mut() else {
            return;
        };
        state.by_guid = true;
        let data = icon_data(state);
        // SAFETY: filled structures for the icon of this thread's window.
        let mut added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
        if !added {
            // An icon of this GUID left over from an earlier run is removed first.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
        }
        if !added {
            state.by_guid = false;
            let data = icon_data(state);
            added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
        }
        if added {
            let data = icon_data(state);
            // SAFETY: asks for version 4 of the icon's messages.
            unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
        } else {
            log(&format!(
                "the notification area did not take DSA's icon: {}",
                std::io::Error::last_os_error()
            ));
        }
        state.added = added;
    });
}

/// Writes the icon and its tooltip again.
fn update_icon() {
    STATE.with(|state| {
        if let Some(state) = state.borrow().as_ref().filter(|state| state.added) {
            let data = icon_data(state);
            // SAFETY: the structure names the icon of this thread's window.
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }
    });
}

fn remove_icon() {
    STATE.with(|state| {
        if let Some(state) = state.borrow_mut().as_mut() {
            if state.added {
                let data = icon_data(state);
                // SAFETY: the structure names the icon of this thread's window.
                unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
                state.added = false;
            }
            if state.own_icon {
                // SAFETY: an icon this thread made, which the notification area copied.
                unsafe { DestroyIcon(state.icon) };
                state.own_icon = false;
            }
        }
    });
}

/// Draws the icon again for the taskbar's theme and the state's badge.
fn redraw_icon() {
    STATE.with(|state| {
        if let Some(state) = state.borrow_mut().as_mut() {
            let (icon, own) = dsa_icon(state.window, state.badge);
            let old = std::mem::replace(&mut state.icon, icon);
            if std::mem::replace(&mut state.own_icon, own) {
                // SAFETY: the icon this thread made before, replaced above.
                unsafe { DestroyIcon(old) };
            }
        }
    });
    update_icon();
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DESTROY => {
            // The installer asks the window to close before it replaces this program.
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_STATE => {
            // The watch posts this when the state changed; the icon is drawn again only when
            // the state's badge changed too.
            let badge = stack_tray::badge(board().get());
            let changed = STATE.with(|state| {
                state
                    .borrow_mut()
                    .as_mut()
                    .is_some_and(|state| std::mem::replace(&mut state.badge, badge) != badge)
            });
            if changed {
                redraw_icon();
            } else {
                update_icon();
            }
            0
        }
        WM_TRAY => {
            let event = (lparam & 0xffff) as u32;
            if matches!(event, NIN_SELECT | NIN_KEYSELECT | WM_CONTEXTMENU) {
                let x = (wparam & 0xffff) as u16 as i16 as i32;
                let y = ((wparam >> 16) & 0xffff) as u16 as i16 as i32;
                let mut pointer = POINT { x: 0, y: 0 };
                // SAFETY: a plain read of the pointer's position.
                unsafe { GetCursorPos(&mut pointer) };
                let keyboard = opened_by_keyboard((x, y), (pointer.x, pointer.y));
                show_menu(hwnd, x, y, keyboard);
            }
            0
        }
        WM_ASK => {
            let go_on = ask(wparam);
            if let Some(answer) = ANSWER.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = answer.send(go_on);
            }
            0
        }
        WM_SETTINGCHANGE => {
            if setting_name(lparam) == "ImmersiveColorSet" {
                redraw_icon();
            }
            // SAFETY: the default handling of a message of this window.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => {
            let taskbar_created = STATE
                .with(|s| s.borrow().as_ref().map(|s| s.taskbar_created))
                .unwrap_or(0);
            if taskbar_created != 0 && msg == taskbar_created {
                // Explorer restarted, and the notification area with it.
                add_icon();
                return 0;
            }
            // SAFETY: the default handling of every other message.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

/// The setting area a `WM_SETTINGCHANGE` names, or an empty string.
fn setting_name(lparam: LPARAM) -> String {
    let text = lparam as *const u16;
    if text.is_null() {
        return String::new();
    }
    let mut length = 0;
    // SAFETY: the parameter is null or a NUL-terminated string, read up to its NUL and never
    // past 256 units.
    unsafe {
        while length < 256 && *text.add(length) != 0 {
            length += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, length))
    }
}

/// Shows the menu at (`x`, `y`) and starts what the user picks.
fn show_menu(hwnd: HWND, x: i32, y: i32, keyboard: bool) {
    let Some(words) = STATE.with(|s| s.borrow().as_ref().map(|s| s.words)) else {
        return;
    };
    let facts = MenuFacts {
        state: board().get(),
        window_manager_runs: window_manager_runs(),
        busy: BUSY.load(Ordering::SeqCst),
        // Read when the menu opens, so it shows what the settings app or `dsa settings` last
        // chose.
        start_at_sign_in: connect(&format!("dsa-tray {}", crate::VERSION))
            .and_then(|mut client| stack_tray::read_start_at_sign_in(&mut client))
            .ok(),
    };
    let entries: Vec<MenuEntry> = stack_tray::menu(facts, &words)
        .into_iter()
        .map(|item| {
            let entry = MenuItem::new(item.id, item.label).with_enabled(item.enabled);
            MenuEntry::Item(match item.checked {
                Some(checked) => entry.with_check(checked),
                None => entry,
            })
        })
        .collect();
    let (x, y) = if x == 0 && y == 0 {
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: a plain read of the pointer's position.
        unsafe { GetCursorPos(&mut point) };
        (point.x, point.y)
    } else {
        (x, y)
    };
    // No state is borrowed while the menu is open: it runs this thread's messages.
    let picked = fluent_menu::show(fluent_menu::Request {
        owner: hwnd as isize,
        anchor: tray_anchor(x, y),
        entries: &entries,
        name: dsa_host_core::ui_text::stack_tray::PRODUCT,
        keyboard,
    });
    match picked {
        Some(stack_tray::STOP_ALL) => run_in_worker(true),
        Some(stack_tray::START) => run_in_worker(false),
        Some(stack_tray::OPEN_SETTINGS) => open_settings(),
        Some(stack_tray::START_AT_SIGN_IN) => toggle_start_at_sign_in(),
        _ => {}
    }
}

/// Turns the user's setting to start Android at sign-in the other way, on a worker thread so
/// the icon keeps answering while the service writes it.
fn toggle_start_at_sign_in() {
    let mut stack = WindowsStack {
        board: board(),
        build: format!("dsa-tray {}", crate::VERSION),
    };
    let spawned = std::thread::Builder::new()
        .name("dsa-tray-setting".into())
        .spawn(
            move || match stack_tray::toggle_start_at_sign_in(&mut stack) {
                Ok(on) => log(&format!(
                    "starting Android at sign-in is now {}",
                    if on { "on" } else { "off" }
                )),
                Err(why) => log(&format!(
                    "the setting to start Android at sign-in did not change: {why}"
                )),
            },
        );
    if let Err(why) = spawned {
        log(&format!(
            "the setting to start Android at sign-in did not change: {why}"
        ));
    }
}

/// Opens the settings app installed with this program.
fn open_settings() {
    let opened = crate::start_menu::default_uninstaller()
        .ok_or_else(|| "the settings app's place is not known".to_string())
        .and_then(|program| crate::app_window::launch::run_in_background(&program, ""));
    if let Err(why) = opened {
        log(&format!("the settings app could not be opened: {why}"));
    }
}

/// Asks before [Stop all] closes `open` app windows. True to go on.
fn ask(open: usize) -> bool {
    let Some(words) = STATE.with(|s| s.borrow().as_ref().map(|s| s.words)) else {
        return false;
    };
    let Some(question) = stack_tray::question(open, &words) else {
        return true;
    };
    let text = DialogText {
        title: question.title,
        body: question.body,
        check: None,
        primary: question.confirm,
        secondary: question.cancel,
        keys: [None, None, None],
    };
    matches!(
        fluent_dialog::show(fluent_dialog::Request {
            text: &text,
            timeout: None,
        }),
        Answer::Confirmed { .. }
    )
}

/// Runs [Stop all] (`stop`) or [Start] on a worker thread, so the icon keeps answering.
fn run_in_worker(stop: bool) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut stack = WindowsStack {
        board: board(),
        build: format!("dsa-tray {}", crate::VERSION),
    };
    let spawned = std::thread::Builder::new()
        .name("dsa-tray-action".into())
        .spawn(move || {
            let done = if stop {
                stack_tray::stop_all(&mut stack, |open| {
                    // The question is the icon thread's: it owns the windows.
                    let (answer, answered) = sync_channel(1);
                    *ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
                    post(WM_ASK, open);
                    answered.recv().unwrap_or(false)
                })
                .map(drop)
            } else {
                stack_tray::start(&mut stack)
            };
            if let Err(why) = done {
                log(&why);
            }
            BUSY.store(false, Ordering::SeqCst);
            post(WM_STATE, 0);
        });
    if spawned.is_err() {
        BUSY.store(false, Ordering::SeqCst);
    }
}
