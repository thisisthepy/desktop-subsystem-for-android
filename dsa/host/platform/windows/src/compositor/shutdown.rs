//! Sign-out and session termination listener.
//!
//! Windows broadcasts `WM_QUERYENDSESSION` and `WM_ENDSESSION` to top-level windows when
//! a user signs out or the system shuts down. A hidden top-level window listens for these
//! messages and triggers a clean shutdown.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread::{self, JoinHandle};

use dsa_transport::Stop;

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MsgWaitForMultipleObjects,
    PeekMessageW, PostQuitMessage, RegisterClassExW, TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT,
    WM_CLOSE, WM_ENDSESSION, WM_QUERYENDSESSION, WM_QUIT, WNDCLASSEXW, WS_POPUP,
};

/// The event, in the user's session, that ends the window manager when it is set. The
/// notification area icon's [Stop all] sets it once Android is stopped. It exists exactly while
/// a window manager runs in the session.
pub const QUIT_EVENT: &str = r"Local\DSA_WindowManager_Quit";

static GLOBAL_STOP: AtomicBool = AtomicBool::new(false);

/// The window manager's stop, which signing out or a console close sets at once.
static SIGNED_OUT: OnceLock<Stop> = OnceLock::new();

/// Ends the listener's loop and stops the window manager.
fn end() {
    GLOBAL_STOP.store(true, Ordering::SeqCst);
    if let Some(stop) = SIGNED_OUT.get() {
        stop.stop();
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                end();
                PostQuitMessage(0);
            }
            0
        }
        WM_CLOSE => {
            end();
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> i32 {
    // 2: CTRL_CLOSE_EVENT, 5: CTRL_LOGOFF_EVENT, 6: CTRL_SHUTDOWN_EVENT
    if ctrl_type == 2 || ctrl_type == 5 || ctrl_type == 6 {
        end();
        1
    } else {
        0
    }
}

/// A listener that triggers `stop` when the user signs out.
pub struct SignOutListener {
    thread: Option<JoinHandle<()>>,
}

impl SignOutListener {
    /// Starts the sign-out listener thread, which sets `stop` when sign-out is detected.
    pub fn start(stop: Stop) -> SignOutListener {
        // SAFETY: registering console control handler for sign-out/shutdown events.
        unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), 1) };

        let _ = SIGNED_OUT.set(stop.clone());
        let flag = stop.clone();
        let thread = thread::Builder::new()
            .name("dsa-signout-listener".into())
            .spawn(move || {
                let class_name = wide(&format!("DsaWmSignOut_{}", std::process::id()));
                // SAFETY: GetModuleHandleW with null retrieves the current module instance.
                let instance = unsafe { GetModuleHandleW(null()) };

                let wnd_class = WNDCLASSEXW {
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
                    lpszClassName: class_name.as_ptr(),
                    hIconSm: null_mut(),
                };

                // SAFETY: RegisterClassExW registers window class for hidden top-level window.
                unsafe { RegisterClassExW(&wnd_class) };

                // SAFETY: creating a hidden popup window to receive broadcast session messages.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        class_name.as_ptr(),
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

                // The notification area's [Stop all] sets this event once Android is stopped;
                // the loop waits on it beside the messages, so it needs no thread of its own.
                let quit_name = wide(QUIT_EVENT);
                // SAFETY: an auto-reset event in this session's namespace, closed below.
                let quit = unsafe { CreateEventW(null(), 0, 0, quit_name.as_ptr()) };
                let waits: &[HANDLE] = if quit.is_null() {
                    &[]
                } else {
                    std::slice::from_ref(&quit)
                };
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                'messages: while !flag.is_stopped() && !GLOBAL_STOP.load(Ordering::Relaxed) {
                    // SAFETY: waits on a live event (or none) and this thread's messages.
                    let woke = unsafe {
                        MsgWaitForMultipleObjects(
                            waits.len() as u32,
                            waits.as_ptr(),
                            0,
                            INFINITE,
                            QS_ALLINPUT,
                        )
                    };
                    if !waits.is_empty() && woke == WAIT_OBJECT_0 {
                        end();
                        break;
                    }
                    // SAFETY: the usual handling of this thread's messages; sent ones, such
                    // as WM_ENDSESSION, are delivered inside PeekMessageW.
                    while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                        if msg.message == WM_QUIT {
                            break 'messages;
                        }
                        unsafe {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                }
                if !quit.is_null() {
                    // SAFETY: the event made above, closed once.
                    unsafe { CloseHandle(quit) };
                }
                flag.stop();

                if !hwnd.is_null() {
                    // SAFETY: destroy window before exit.
                    unsafe { DestroyWindow(hwnd) };
                }
            })
            .ok();

        SignOutListener { thread }
    }
}

impl Drop for SignOutListener {
    fn drop(&mut self) {
        GLOBAL_STOP.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
