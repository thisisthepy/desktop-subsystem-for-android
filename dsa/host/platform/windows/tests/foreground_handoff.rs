//! Verifies that a window one app window host opens comes to the Windows foreground when a
//! click in another app window host's window asked for it: the window manager (this test)
//! asks the window in front to pass its right to take the foreground to the window manager
//! alone, and passes it to the one window host that opens the window.
//!
//! Marked `#[ignore]` because it moves the desktop's real foreground window and pointer. It
//! plays the window manager, so no DSA window manager may run in the session meanwhile.
#![cfg(windows)]

use std::process::{Child, Command};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use dsa_host_core::compositor::window_hosts::{
    accept_window_host, answer_attached, to_wire, ToHost,
};
use dsa_host_windows::app_window::{PACKAGE_ARGUMENT, PIPE_ARGUMENT, STARTED_BY_WINDOW_MANAGER};
use dsa_host_windows::compositor::window_marks;
use dsa_host_windows::foreground;
use dsa_host_windows::pipe::NamedPipeListener;
use dsa_protocol::window_host::types::{envelope::Body, SurfaceAnswer};
use dsa_protocol::window_host::{decode, encode_body};
use dsa_transport::local::LocalListener;
use dsa_transport::Connection;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    SetCursorPos, SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW,
};

const TEMPLATE: &str = env!("CARGO_BIN_EXE_dsa-app-window");
const TEST_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;OW)(A;;GRGW;;;AU)";
const WAIT: Duration = Duration::from_secs(10);

fn fresh_pipe() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "dsa-fg-handoff-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve_surface_calls(mut conn: Box<dyn Connection>) {
    std::thread::spawn(move || {
        while let Ok(frame) = conn.recv(None) {
            if let Ok(env) = decode(&frame) {
                if let Some(Body::SurfaceCall(call)) = env.body {
                    let answer = SurfaceAnswer {
                        task_id: call.task_id,
                        call_id: call.call_id,
                        error: "no gpu in test".into(),
                        ..Default::default()
                    };
                    if conn
                        .send(&encode_body(Body::SurfaceAnswer(answer)))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
}

fn spawn_host(pipe: &str, package: &str) -> ChildGuard {
    let child = Command::new(TEMPLATE)
        .args([
            STARTED_BY_WINDOW_MANAGER,
            PACKAGE_ARGUMENT,
            package,
            PIPE_ARGUMENT,
            pipe,
        ])
        .spawn()
        .expect("spawn dsa-app-window");
    ChildGuard(child)
}

fn wait_for_visible_task_hwnd(task_id: i32, timeout: Duration) -> HWND {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some((hwnd, _)) = window_marks::task_windows()
            .into_iter()
            .find(|&(_, id)| id == task_id)
        {
            let hwnd = hwnd as HWND;
            if unsafe { IsWindowVisible(hwnd) } != 0 {
                return hwnd;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for visible HWND of task {task_id}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A hidden top-level window of the window manager's class in this process, by which the app
/// window hosts find this test as their window manager.
fn window_manager_window() -> HWND {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassExW, WNDCLASSEXW, WS_EX_TOOLWINDOW,
        WS_OVERLAPPED,
    };
    let class: Vec<u16> = foreground::WINDOW_MANAGER_CLASS
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: a class whose procedure is the default one and a name that lives through the
    // calls.
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let mut description: WNDCLASSEXW = std::mem::zeroed();
        description.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        description.lpfnWndProc = Some(DefWindowProcW);
        description.hInstance = instance;
        description.lpszClassName = class.as_ptr();
        RegisterClassExW(&description);
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            class.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    }
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: valid HWND and writable local u32.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

fn click_window_center(hwnd: HWND) {
    let mut prev = POINT { x: 0, y: 0 };
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe {
        GetCursorPos(&mut prev);
        // Ensure hwnd is unobstructed on screen so a real mouse click lands on it.
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        GetWindowRect(hwnd, &mut rect);
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        SetCursorPos(cx, cy);
        std::thread::sleep(Duration::from_millis(40));
        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_LEFTDOWN,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_LEFTUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        let sent = SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
        assert_eq!(sent, 2, "SendInput mouse click failed");
        std::thread::sleep(Duration::from_millis(40));
        SetCursorPos(prev.x, prev.y);
    }
}

#[test]
#[ignore = "moves the desktop's real foreground window and pointer"]
fn fr3_a_window_opened_after_a_click_in_another_app_window_takes_the_foreground() {
    let manager = window_manager_window();
    assert!(
        !manager.is_null(),
        "could not make the window manager's window"
    );
    assert_eq!(
        foreground::window_manager_process_id(),
        Some(std::process::id()),
        "another DSA window manager runs in this session"
    );
    let pipe = fresh_pipe();
    let mut listener = NamedPipeListener::bind(&pipe, TEST_SDDL).expect("bind test pipe");

    // 1. Start the first app window process (e.g. Android Settings).
    let _first = spawn_host(&pipe, "com.example.first");
    let (mut first_conn, _) = listener.accept(Some(WAIT)).expect("accept first host");
    let attach1 = accept_window_host(&mut *first_conn, "test-wm", WAIT).expect("attach first");
    assert_eq!(attach1.package_name, "com.example.first");
    answer_attached(&mut *first_conn, None).expect("answer attached first");
    first_conn
        .send(&encode_body(to_wire(&ToHost::Show {
            task_id: 9101,
            title: "First App".into(),
            width: 360,
            height: 360,
            focused: true,
        })))
        .expect("send Show to first");
    serve_surface_calls(first_conn);

    let hwnd1 = wait_for_visible_task_hwnd(9101, WAIT);
    let pid1 = pid_of(hwnd1);

    // 2. Click inside the first app's client area with real OS mouse input, which makes hwnd1
    // the real foreground window. The click itself passes no right to any process.
    click_window_center(hwnd1);
    let deadline = Instant::now() + Duration::from_secs(3);
    while unsafe { GetForegroundWindow() } != hwnd1 {
        assert!(
            Instant::now() < deadline,
            "first window {hwnd1:?} did not become foreground after real click"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    eprintln!("First window is foreground: pid {pid1} ({hwnd1:?})");

    // 3. Spawn a second, separate app window process and open its focused window (no input hack!).
    let _second = spawn_host(&pipe, "com.example.second");
    let (mut second_conn, _) = listener.accept(Some(WAIT)).expect("accept second host");
    let attach2 = accept_window_host(&mut *second_conn, "test-wm", WAIT).expect("attach second");
    assert_eq!(attach2.package_name, "com.example.second");
    answer_attached(&mut *second_conn, None).expect("answer attached second");

    // As the window manager does before it opens a focused window: the window in front, of
    // another window host, passes its right to the window manager, which passes it to the
    // second window host alone.
    let pid2 = attach2.process_id;
    assert!(
        foreground::take_from_foreground_task_window(pid2, |process| process == pid1),
        "the first app's window did not answer the window manager"
    );
    assert!(
        foreground::pass_to(pid2),
        "the window manager got no right to take the foreground from the first app's window"
    );
    second_conn
        .send(&encode_body(to_wire(&ToHost::Show {
            task_id: 9102,
            title: "Second App".into(),
            width: 360,
            height: 360,
            focused: true,
        })))
        .expect("send Show to second");
    serve_surface_calls(second_conn);

    let hwnd2 = wait_for_visible_task_hwnd(9102, WAIT);
    assert_eq!(
        pid_of(hwnd2),
        pid2,
        "the window is not the second window host's"
    );
    assert_ne!(
        pid1, pid2,
        "windows must belong to two separate OS processes"
    );

    // 4. Verify Windows actually gave the foreground to the newly opened second app window.
    let deadline = Instant::now() + Duration::from_secs(3);
    while unsafe { GetForegroundWindow() } != hwnd2 {
        if Instant::now() >= deadline {
            let fg = unsafe { GetForegroundWindow() };
            panic!(
                "second window {hwnd2:?} (pid {pid2}) did not take foreground from first window \
                 {hwnd1:?} (pid {pid1}); actual foreground is {fg:?} (pid {})",
                pid_of(fg)
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    eprintln!(
        "PASS: foreground moved cleanly from pid {pid1} ({hwnd1:?}) to pid {pid2} ({hwnd2:?})"
    );
}
