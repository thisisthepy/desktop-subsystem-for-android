//! `dsa-tray` on Linux: DSA's own icon in the desktop's panel, with [Stop all] and [Start].
//!
//! Starts with the desktop session (the user unit `dsa-tray.service` the packages install) and holds
//! only the icon and its menu. It is not the compositor's, because [Stop all] ends the
//! compositor and the icon stays to bring it back.
//!
//! [Stop all] ends the compositor with SIGTERM, to the process its lock names. Its systemd user
//! unit restarts it only on failure, and an end by SIGTERM is not one, so it stays down until
//! [Start], which starts the unit again (or the program, where there is no unit). The renderer
//! ends with the compositor: it dies with its parent and with its connection.

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("dsa-tray runs on Linux only");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match linux::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("dsa-tray: {why}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::os::fd::AsRawFd;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::sync::Arc;

    use dsa_host_core::stack_tray::{self, MenuFacts, StatusBoard, TrayMenuItem};
    use dsa_host_core::ui_text::stack_tray::{stack_tray_words, StackTrayWords, PRODUCT};
    use dsa_host_linux::shell::status_item::{ItemEvent, ItemFacts, StatusItem, ICON_NAME};
    use dsa_host_unix::stack_tray::{follow, run_in_worker, Busy, UnixStack, WindowManagerControl};
    use dsa_transport::Stop;
    use zbus::zvariant::Value;

    const UNIT: &str = "dsa-compositor.service";

    fn runtime_dir() -> Option<PathBuf> {
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
    }

    /// The compositor of this session, through its lock in the runtime folder.
    struct Compositor;

    impl Compositor {
        fn lock_path() -> Option<PathBuf> {
            runtime_dir().map(|dir| dir.join("dsa-compositor.lock"))
        }

        /// The process that holds the lock, while one does.
        fn holder() -> Option<i32> {
            let path = Self::lock_path()?;
            let file = std::fs::File::open(&path).ok()?;
            // SAFETY: tries a shared lock on a file this process holds open; it is released
            // when the file closes.
            let free = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0;
            if free {
                return None;
            }
            std::fs::read_to_string(&path).ok()?.trim().parse().ok()
        }
    }

    impl WindowManagerControl for Compositor {
        fn runs(&mut self) -> bool {
            Self::holder().is_some()
        }

        fn end(&mut self) -> Result<(), String> {
            let Some(pid) = Self::holder() else {
                return Ok(());
            };
            // SAFETY: sends a signal to the process the compositor's lock names.
            if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
                Ok(())
            } else {
                Err(format!(
                    "the compositor (process {pid}) could not be ended: {}",
                    std::io::Error::last_os_error()
                ))
            }
        }

        fn start(&mut self) -> Result<(), String> {
            let by_unit = std::process::Command::new("systemctl")
                .args(["--user", "start", UNIT])
                .status()
                .is_ok_and(|status| status.success());
            if by_unit {
                return Ok(());
            }
            let program = std::env::current_exe()
                .map_err(|e| e.to_string())?
                .with_file_name("dsa-compositor");
            std::process::Command::new(&program)
                .stdin(std::process::Stdio::null())
                .spawn()
                .map(drop)
                .map_err(|e| format!("could not start {}: {e}", program.display()))
        }
    }

    struct Facts {
        board: Arc<StatusBoard>,
        busy: Busy,
        words: StackTrayWords,
        socket: PathBuf,
        build: String,
    }

    impl ItemFacts for Facts {
        fn tooltip(&self) -> String {
            stack_tray::tooltip(self.board.get(), &self.words)
        }

        fn badge(&self) -> stack_tray::TrayBadge {
            stack_tray::badge(self.board.get())
        }

        fn menu(&self) -> Vec<TrayMenuItem> {
            stack_tray::menu(
                MenuFacts {
                    state: self.board.get(),
                    window_manager_runs: Compositor.runs(),
                    busy: self.busy.get(),
                    // Read when the menu is asked for, so it shows what the settings app or
                    // `dsa settings` last chose.
                    start_at_sign_in: dsa_host_unix::stack_tray::start_at_sign_in(
                        &self.socket,
                        &self.build,
                    ),
                },
                &self.words,
            )
            .to_vec()
        }
    }

    /// Asks before [Stop all] closes `open` app windows, as a notification with the two
    /// answers as its actions, and waits for the answer. Closing it is a no.
    fn ask(open: usize, words: &StackTrayWords) -> bool {
        let Some(question) = stack_tray::question(open, words) else {
            return true;
        };
        let asked = || -> zbus::Result<bool> {
            const SERVICE: &str = "org.freedesktop.Notifications";
            const PATH: &str = "/org/freedesktop/Notifications";
            let connection = zbus::blocking::Connection::session()?;
            let proxy = zbus::blocking::Proxy::new(&connection, SERVICE, PATH, SERVICE)?;
            // Listening starts before the question is shown, so no answer is missed.
            let signals = proxy.receive_all_signals()?;
            let mut hints: HashMap<&str, Value> = HashMap::new();
            hints.insert("urgency", Value::from(1u8));
            hints.insert("resident", Value::from(true));
            let actions = vec![
                "stop-all",
                question.confirm.as_str(),
                "cancel",
                question.cancel.as_str(),
            ];
            let id: u32 = proxy.call(
                "Notify",
                &(
                    PRODUCT,
                    0u32,
                    ICON_NAME,
                    question.title.as_str(),
                    question.body.as_str(),
                    actions,
                    hints,
                    0i32,
                ),
            )?;
            for message in signals {
                let header = message.header();
                match header
                    .member()
                    .map(|member| member.as_str().to_string())
                    .as_deref()
                {
                    Some("ActionInvoked") => {
                        if let Ok((of, action)) = message.body().deserialize::<(u32, String)>() {
                            if of == id {
                                let _ = proxy.call_method("CloseNotification", &(id,));
                                return Ok(action == "stop-all");
                            }
                        }
                    }
                    Some("NotificationClosed") => {
                        if let Ok((of, _)) = message.body().deserialize::<(u32, u32)>() {
                            if of == id {
                                return Ok(false);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(false)
        };
        asked().unwrap_or_else(|e| {
            eprintln!("dsa-tray: the question could not be asked: {e}");
            false
        })
    }

    /// Holds a lock in the session's runtime folder while the icon runs; `None` when another
    /// icon holds it.
    fn single_instance() -> Result<Option<std::fs::File>, String> {
        let dir = runtime_dir()
            .ok_or("XDG_RUNTIME_DIR is not set; the icon runs in a desktop session")?;
        let path = dir.join("dsa-tray.lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        // SAFETY: locks a file this process holds open.
        let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        Ok(locked.then_some(file))
    }

    /// Opens DSA's settings app, installed beside this program.
    fn open_settings() {
        let opened = std::env::current_exe()
            .map(|this| this.with_file_name("dsa-settings"))
            .and_then(|program| {
                std::process::Command::new(program)
                    .stdin(std::process::Stdio::null())
                    .spawn()
                    // Reaped when it ends, so no zombie is left.
                    .map(|mut child| {
                        std::thread::spawn(move || child.wait());
                    })
            });
        if let Err(why) = opened {
            eprintln!("dsa-tray: the settings app could not be opened: {why}");
        }
    }

    pub fn run() -> Result<(), String> {
        let Some(_lock) = single_instance()? else {
            return Ok(());
        };
        let words = stack_tray_words(dsa_host_linux::interface_language::ui_language());
        let board = Arc::new(StatusBoard::new());
        let busy = Busy::default();
        let socket = dsa_host_linux::compositor::session::socket_path();
        let build = format!("dsa-tray {}", env!("CARGO_PKG_VERSION"));
        let (events, received) = mpsc::channel();
        let item = StatusItem::open(
            Arc::new(Facts {
                board: board.clone(),
                busy: busy.clone(),
                words,
                socket: socket.clone(),
                build: build.clone(),
            }),
            events.clone(),
        )?;
        let stop = Stop::new();
        let changed = events.clone();
        let _watch = follow(
            socket.clone(),
            build.clone(),
            board.clone(),
            stop.clone(),
            move || {
                let _ = changed.send(ItemEvent::Changed);
            },
            |why| eprintln!("dsa-tray: {why}"),
        )
        .map_err(|e| format!("cannot watch the status: {e}"))?;
        // SIGTERM and SIGINT, which the session sends at logout, end the loop below.
        let ended = events.clone();
        let signalled = Stop::new();
        dsa_host_unix::signals::stop_on_signals(signalled.clone())
            .map_err(|e| format!("the stop signals cannot be handled: {e}"))?;
        std::thread::Builder::new()
            .name("dsa-tray-signals".into())
            .spawn(move || {
                signalled.wait();
                let _ = ended.send(ItemEvent::Quit);
            })
            .map_err(|e| e.to_string())?;
        for event in received {
            match event {
                ItemEvent::Changed => item.changed(),
                ItemEvent::Quit => break,
                ItemEvent::Chosen(id) if id == stack_tray::STOP_ALL || id == stack_tray::START => {
                    let stack = UnixStack {
                        socket: socket.clone(),
                        board: board.clone(),
                        window_manager: Compositor,
                        build: build.clone(),
                    };
                    let done = events.clone();
                    run_in_worker(
                        &busy,
                        stack,
                        id == stack_tray::STOP_ALL,
                        move |open| ask(open, &words),
                        move |result| {
                            if let Err(why) = result {
                                eprintln!("dsa-tray: {why}");
                            }
                            let _ = done.send(ItemEvent::Changed);
                        },
                    );
                    item.changed();
                }
                ItemEvent::Chosen(stack_tray::OPEN_SETTINGS) => open_settings(),
                ItemEvent::Chosen(stack_tray::START_AT_SIGN_IN) => {
                    let stack = UnixStack {
                        socket: socket.clone(),
                        board: board.clone(),
                        window_manager: Compositor,
                        build: build.clone(),
                    };
                    let done = events.clone();
                    dsa_host_unix::stack_tray::toggle_start_at_sign_in(stack, move |result| {
                        if let Err(why) = result {
                            eprintln!("dsa-tray: the setting to start Android at sign-in did not change: {why}");
                        }
                        let _ = done.send(ItemEvent::Changed);
                    });
                }
                ItemEvent::Chosen(_) => {}
            }
        }
        stop.stop();
        Ok(())
    }
}
