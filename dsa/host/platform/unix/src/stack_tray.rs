//! What the notification area icon of the Linux and macOS hosts shares: the service reached
//! through its local socket, the watch of the status that fills the icon's [`StatusBoard`],
//! and [Stop all] and [Start] run on a worker thread. The menu, the tooltip, the question and
//! the order of the steps are [`dsa_host_core::stack_tray`]'s; each host supplies its window
//! manager ([`WindowManagerControl`]), its icon and the question's dialog.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dsa_host_core::host_api::{HostApiClient, StatusNews};
use dsa_host_core::session::SessionState;
use dsa_host_core::stack_tray::{self, Stack, StatusBoard};
use dsa_transport::Stop;

use crate::socket::UnixLocalConnector;
use crate::socket_starts::SocketStarts;

/// How long one call to the service may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// The user's window manager as a host reaches it.
pub trait WindowManagerControl: Send {
    /// Whether it runs now.
    fn runs(&mut self) -> bool;
    /// Ends it so that nothing starts it again until [`start`](Self::start); the renderer it
    /// runs ends with it.
    fn end(&mut self) -> Result<(), String>;
    fn start(&mut self) -> Result<(), String>;
}

fn connect(socket: &Path, build: &str) -> Result<HostApiClient, String> {
    HostApiClient::connect(
        &mut UnixLocalConnector {
            path: socket.to_path_buf(),
        },
        build,
        CALL_TIMEOUT,
    )
    .map_err(|e| e.to_string())
}

/// The stack of a Linux or macOS host: the service at `socket`, and its window manager.
pub struct UnixStack<W> {
    pub socket: PathBuf,
    pub board: Arc<StatusBoard>,
    pub window_manager: W,
    pub build: String,
}

impl<W: WindowManagerControl> Stack for UnixStack<W> {
    fn open_app_windows(&mut self) -> Result<usize, String> {
        match self.board.get() {
            None | Some(SessionState::Stopped) => Ok(0),
            Some(_) => Ok(connect(&self.socket, &self.build)?
                .tasks()
                .map_err(|e| e.to_string())?
                .tasks
                .len()),
        }
    }

    fn stop_android(&mut self) -> Result<(), String> {
        if self.board.get() == Some(SessionState::Stopped) {
            return Ok(());
        }
        connect(&self.socket, &self.build)?
            .stop()
            .map(drop)
            .map_err(|e| format!("Android could not be stopped: {e}"))
    }

    fn wait_until_stopped(&mut self) -> Result<(), String> {
        self.board.wait_until_stopped()
    }

    fn window_manager_runs(&mut self) -> bool {
        self.window_manager.runs()
    }

    fn end_window_manager(&mut self) -> Result<(), String> {
        self.window_manager.end()
    }

    fn start_window_manager(&mut self) -> Result<(), String> {
        self.window_manager.start()
    }

    fn start_android(&mut self) -> Result<(), String> {
        connect(&self.socket, &self.build)?
            .start()
            .map(drop)
            .map_err(|e| format!("Android could not be started: {e}"))
    }

    fn start_at_sign_in(&mut self) -> Result<bool, String> {
        stack_tray::read_start_at_sign_in(&mut connect(&self.socket, &self.build)?)
    }

    fn set_start_at_sign_in(&mut self, on: bool) -> Result<bool, String> {
        stack_tray::write_start_at_sign_in(&mut connect(&self.socket, &self.build)?, on)
    }
}

/// Fills `board` from a watch of the status of the service at `socket` until `stop`, and calls
/// `changed` each time the state changes. Between watches it waits for the socket to appear;
/// nothing looks on a timer.
pub fn follow(
    socket: PathBuf,
    build: String,
    board: Arc<StatusBoard>,
    stop: Stop,
    changed: impl Fn() + Send + 'static,
    log: impl Fn(&str) + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("dsa-tray-status".into())
        .spawn(move || {
            dsa_host_core::follower::follow_status(
                &stop,
                &mut SocketStarts::new(socket.clone()),
                || connect(&socket, &build),
                |news| {
                    if let StatusNews::Status(now) = news {
                        if board.set(Some(now.state)) {
                            changed();
                        }
                    }
                },
                |why| {
                    log(why);
                    if board.set(None) {
                        changed();
                    }
                },
            );
        })
}

/// Whether a [Stop all] or a [Start] is under way, so the menu greys both out meanwhile.
#[derive(Debug, Default, Clone)]
pub struct Busy(Arc<AtomicBool>);

impl Busy {
    pub fn get(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Runs [Stop all] (`stop_all`) or [Start] on a thread of its own, unless one runs already.
/// `ask` asks the question before open app windows close and returns whether to go on; it is
/// called on that thread and may wait for the user. `done` is called when it ends.
pub fn run_in_worker<W: WindowManagerControl + 'static>(
    busy: &Busy,
    mut stack: UnixStack<W>,
    stop_all: bool,
    ask: impl FnOnce(usize) -> bool + Send + 'static,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    if busy.0.swap(true, Ordering::SeqCst) {
        return;
    }
    let flag = busy.clone();
    let spawned = std::thread::Builder::new()
        .name("dsa-tray-action".into())
        .spawn(move || {
            let result = if stop_all {
                stack_tray::stop_all(&mut stack, ask).map(drop)
            } else {
                stack_tray::start(&mut stack)
            };
            flag.0.store(false, Ordering::SeqCst);
            done(result);
        });
    if spawned.is_err() {
        busy.0.store(false, Ordering::SeqCst);
    }
}

/// The user's setting to start Android at sign-in, read from the service at `socket` when the
/// menu opens, so the check item shows what the settings app or `dsa settings` last chose.
/// `None` while the service cannot be reached.
pub fn start_at_sign_in(socket: &PathBuf, build: &str) -> Option<bool> {
    connect(socket, build)
        .and_then(|mut client| stack_tray::read_start_at_sign_in(&mut client))
        .ok()
}

/// Turns the user's setting to start Android at sign-in the other way on a thread of its own,
/// so the icon keeps answering while the service writes it. `done` gets what the service kept.
pub fn toggle_start_at_sign_in<W: WindowManagerControl + 'static>(
    mut stack: UnixStack<W>,
    done: impl FnOnce(Result<bool, String>) + Send + 'static,
) {
    let spawned = std::thread::Builder::new()
        .name("dsa-tray-setting".into())
        .spawn(move || done(stack_tray::toggle_start_at_sign_in(&mut stack)));
    if let Err(why) = spawned {
        eprintln!("the setting to start Android at sign-in did not change: {why}");
    }
}
