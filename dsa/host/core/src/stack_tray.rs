//! DSA's own icon in the notification area (the system tray on Windows, the menu bar on macOS,
//! the panel on Linux): what its tooltip and menu say, which items can be chosen, and what
//! [Stop all] and [Start] do.
//!
//! [Stop all] closes every app window, shuts Android down the way any stop does (the guest
//! writes what it has not saved and releases `/data` first), and then ends the window manager,
//! which ends the renderer it runs. What is left is the program that holds the icon and the
//! service. [Start] brings that stack back: the window manager, then Android, whose renderer
//! the window manager starts once Android runs. Before [Stop all] closes open app windows, the
//! user is asked.
//!
//! Everything here is the same on every host. A host supplies the icon and the menu on its
//! desktop, and a [`Stack`] that reaches its service and its window manager. The state comes
//! from a watch of the status ([`crate::follower::follow_status`]), kept in a
//! [`StatusBoard`]: the icon changes when the service says the state changed, and nothing
//! looks on a timer.

use std::sync::{Condvar, Mutex};
use std::time::Duration;

use crate::session::SessionState;
use crate::ui_text::stack_tray::{StackTrayWords, PRODUCT};

/// How long [Stop all] waits for Android to be reported stopped: the time the service gives
/// Android to shut down before it turns it off ([`crate::session::DEFAULT_STOP_TIMEOUT`]).
pub const STOP_WAIT: Duration = crate::session::DEFAULT_STOP_TIMEOUT;

/// The menu item that closes every app window, shuts Android down and ends the window manager
/// and the renderer.
pub const STOP_ALL: u32 = 1;
/// The menu item that brings them back.
pub const START: u32 = 2;
/// The menu's first line, which says the state Android is in. It cannot be chosen.
pub const STATE: u32 = 3;
/// The menu item that opens DSA's settings app. It can always be chosen.
pub const OPEN_SETTINGS: u32 = 4;
/// The check item that says whether Android starts when the user signs in, and turns it on or
/// off. It is the user's own setting, the one the settings app and `dsa settings` change.
pub const START_AT_SIGN_IN: u32 = 5;

/// One item of the icon's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuItem {
    /// [`STATE`], [`STOP_ALL`], [`START`] or [`OPEN_SETTINGS`].
    pub id: u32,
    pub label: &'static str,
    /// False for an item that cannot apply in the current state.
    pub enabled: bool,
    /// For a check item, whether it is checked; `None` for an item that is not one.
    pub checked: Option<bool>,
}

/// What the menu needs to know besides the words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuFacts {
    /// Android's state; `None` while the service cannot be reached.
    pub state: Option<SessionState>,
    /// Whether the user's window manager runs.
    pub window_manager_runs: bool,
    /// Whether a [Stop all] or a [Start] chosen earlier is still under way.
    pub busy: bool,
    /// The user's setting to start Android at sign-in, as the service last said it; `None` while
    /// it cannot be read, which leaves its item unchecked and disabled.
    pub start_at_sign_in: Option<bool>,
}

/// The icon's menu: the state Android is in (a line that cannot be chosen), [Stop all] and
/// [Start], each enabled only when it can apply, the check item [Start Android at sign-in], and
/// [Open settings], always enabled.
///
/// [Stop all] applies while Android runs in any state but `Stopping`, and while it is stopped
/// but the window manager still runs (it started at sign-in), since there is still something
/// to end. [Start] applies once Android is stopped. While the service cannot be reached,
/// while Android is stopping, and while an earlier choice is under way, neither applies.
pub fn menu(facts: MenuFacts, words: &StackTrayWords) -> [TrayMenuItem; 5] {
    let (stop_all, start) = if facts.busy {
        (false, false)
    } else {
        match facts.state {
            None | Some(SessionState::Stopping) => (false, false),
            Some(SessionState::Stopped) => (facts.window_manager_runs, true),
            Some(
                SessionState::Starting
                | SessionState::Active
                | SessionState::Dozing
                | SessionState::Frozen
                | SessionState::Stalled,
            ) => (true, false),
        }
    };
    [
        TrayMenuItem {
            id: STATE,
            label: state_words(facts.state, words),
            enabled: false,
            checked: None,
        },
        TrayMenuItem {
            id: STOP_ALL,
            label: words.stop_all,
            enabled: stop_all,
            checked: None,
        },
        TrayMenuItem {
            id: START,
            label: words.start,
            enabled: start,
            checked: None,
        },
        TrayMenuItem {
            id: START_AT_SIGN_IN,
            label: words.start_at_sign_in,
            enabled: facts.start_at_sign_in.is_some(),
            checked: Some(facts.start_at_sign_in.unwrap_or(false)),
        },
        TrayMenuItem {
            id: OPEN_SETTINGS,
            label: words.open_settings,
            enabled: true,
            checked: None,
        },
    ]
}

/// The small mark the icon carries for the state Android is in, which each host draws in its
/// own way. Most states carry none, so the icon only changes when something needs a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayBadge {
    /// The plain icon.
    None,
    /// Android is not running: a small stop mark.
    Stopped,
    /// Android is stuck or the service cannot be reached: a small "!" mark.
    Attention,
}

impl TrayBadge {
    /// Every badge, in the order the hosts' resources list them.
    pub const ALL: [TrayBadge; 3] = [TrayBadge::None, TrayBadge::Stopped, TrayBadge::Attention];

    /// The suffix the hosts' icon resources carry for the badge: empty for the plain icon.
    pub fn suffix(self) -> &'static str {
        match self {
            TrayBadge::None => "",
            TrayBadge::Stopped => "-stopped",
            TrayBadge::Attention => "-attention",
        }
    }
}

/// The badge for `state`; `None` is a service that cannot be reached.
pub fn badge(state: Option<SessionState>) -> TrayBadge {
    match state {
        None | Some(SessionState::Stalled) => TrayBadge::Attention,
        Some(SessionState::Stopped) => TrayBadge::Stopped,
        Some(
            SessionState::Starting
            | SessionState::Active
            | SessionState::Dozing
            | SessionState::Frozen
            | SessionState::Stopping,
        ) => TrayBadge::None,
    }
}

/// The words for `state`; `None` is a service that cannot be reached.
pub fn state_words(state: Option<SessionState>, words: &StackTrayWords) -> &'static str {
    match state {
        None => words.unreachable,
        Some(SessionState::Stopped) => words.stopped,
        Some(SessionState::Starting) => words.starting,
        Some(SessionState::Active) => words.active,
        Some(SessionState::Dozing) => words.dozing,
        Some(SessionState::Frozen) => words.frozen,
        Some(SessionState::Stalled) => words.stalled,
        Some(SessionState::Stopping) => words.stopping,
    }
}

/// The icon's tooltip: the product, and the state Android is in now.
pub fn tooltip(state: Option<SessionState>, words: &StackTrayWords) -> String {
    format!("{PRODUCT}\n{}", state_words(state, words))
}

/// The question asked before [Stop all] closes `open_windows` app windows, or `None` when no
/// app window is open and nothing is asked.
pub fn question(open_windows: usize, words: &StackTrayWords) -> Option<Question> {
    (open_windows > 0).then(|| Question {
        title: words.ask_title.to_string(),
        body: crate::ui_text::fill(words.ask_body, &[("count", &open_windows.to_string())]),
        confirm: words.stop_all.to_string(),
        cancel: words.cancel.to_string(),
    })
}

/// The words of the question asked before [Stop all].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    pub body: String,
    /// The button that goes on with [Stop all].
    pub confirm: String,
    pub cancel: String,
}

/// The parts of DSA that [Stop all] and [Start] act on, as a host reaches them.
pub trait Stack {
    /// How many app windows are open now.
    fn open_app_windows(&mut self) -> Result<usize, String>;
    /// Asks the service to shut Android down, which closes the windows of its tasks as they
    /// end.
    fn stop_android(&mut self) -> Result<(), String>;
    /// Returns once Android is stopped (or the service is gone), as the watch of the status
    /// says.
    fn wait_until_stopped(&mut self) -> Result<(), String>;
    /// Whether the user's window manager runs.
    fn window_manager_runs(&mut self) -> bool;
    /// Ends the user's window manager, which ends the renderer it runs and closes any app
    /// window still open.
    fn end_window_manager(&mut self) -> Result<(), String>;
    /// Starts the user's window manager.
    fn start_window_manager(&mut self) -> Result<(), String>;
    /// Asks the service to start Android.
    fn start_android(&mut self) -> Result<(), String>;
    /// The user's setting to start Android at sign-in, as the service has it.
    fn start_at_sign_in(&mut self) -> Result<bool, String>;
    /// Asks the service to keep `on` as the user's setting to start Android at sign-in, and
    /// returns what the service kept.
    fn set_start_at_sign_in(&mut self, on: bool) -> Result<bool, String>;
}

/// How a [Stop all] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopAll {
    /// Android is stopped and the window manager is gone.
    Done,
    /// The user was asked and said no; nothing changed.
    Cancelled,
}

/// [Stop all]: asks first when app windows are open (`ask` gets how many and returns whether
/// to go on), then shuts Android down, waits until it is stopped, and ends the window manager.
///
/// The window manager ends last: while Android runs, the service starts it again, because
/// Android cannot draw without it.
pub fn stop_all(stack: &mut dyn Stack, ask: impl FnOnce(usize) -> bool) -> Result<StopAll, String> {
    let open = stack.open_app_windows()?;
    if open > 0 && !ask(open) {
        return Ok(StopAll::Cancelled);
    }
    stack.stop_android()?;
    stack.wait_until_stopped()?;
    if stack.window_manager_runs() {
        stack.end_window_manager()?;
    }
    Ok(StopAll::Done)
}

/// [Start]: starts the window manager when it does not run, then Android. The window manager
/// starts the renderer once Android runs.
pub fn start(stack: &mut dyn Stack) -> Result<(), String> {
    if !stack.window_manager_runs() {
        stack.start_window_manager()?;
    }
    stack.start_android()
}

/// Android's state as the watch of the status last said it, which the icon's tooltip shows and
/// [`Stack::wait_until_stopped`] waits on. `None` while the service cannot be reached.
#[derive(Debug, Default)]
pub struct StatusBoard {
    state: Mutex<Option<SessionState>>,
    changed: Condvar,
}

impl StatusBoard {
    pub fn new() -> StatusBoard {
        StatusBoard::default()
    }

    /// Takes what the watch said. True when the state changed.
    pub fn set(&self, state: Option<SessionState>) -> bool {
        let mut now = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let changed = *now != state;
        *now = state;
        drop(now);
        if changed {
            self.changed.notify_all();
        }
        changed
    }

    pub fn get(&self) -> Option<SessionState> {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until the watch says Android is stopped or the service is gone, for at most
    /// `limit`. True when it did. The watch wakes the wait; the limit is only for a service
    /// that never says so.
    pub fn wait_until_stopped_within(&self, limit: Duration) -> bool {
        let now = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (_state, waited) = self
            .changed
            .wait_timeout_while(now, limit, |state| {
                !matches!(state, None | Some(SessionState::Stopped))
            })
            .unwrap_or_else(|e| e.into_inner());
        !waited.timed_out()
    }

    /// [`wait_until_stopped_within`](Self::wait_until_stopped_within) the time the service
    /// gives Android to shut down ([`STOP_WAIT`]). Past it the service has turned Android off,
    /// so the state has come unless the service is stuck; then the window manager is left
    /// running and the reason is returned.
    pub fn wait_until_stopped(&self) -> Result<(), String> {
        if self.wait_until_stopped_within(STOP_WAIT) {
            Ok(())
        } else {
            Err(format!(
                "Android was not reported stopped within {} s, so the window manager is left \
                 running",
                STOP_WAIT.as_secs()
            ))
        }
    }
}

/// [Start Android at sign-in]: turns the user's setting the other way from what the service
/// has now, and returns what the service kept. Android itself is left as it is: the setting
/// only decides what the next sign-in does.
pub fn toggle_start_at_sign_in(stack: &mut dyn Stack) -> Result<bool, String> {
    let now = stack.start_at_sign_in()?;
    stack.set_start_at_sign_in(!now)
}

/// The user's setting to start Android at sign-in, read through `client`. Every host's
/// [`Stack::start_at_sign_in`] reads it this way.
pub fn read_start_at_sign_in(client: &mut crate::host_api::HostApiClient) -> Result<bool, String> {
    client
        .settings()
        .map(|report| report.settings.start_at_sign_in)
        .map_err(|e| e.to_string())
}

/// Keeps `on` as the user's setting to start Android at sign-in through `client`, leaving every
/// other setting as the service has it. Every host's [`Stack::set_start_at_sign_in`] writes it
/// this way.
pub fn write_start_at_sign_in(
    client: &mut crate::host_api::HostApiClient,
    on: bool,
) -> Result<bool, String> {
    let mut settings = client.settings().map_err(|e| e.to_string())?.settings;
    settings.start_at_sign_in = on;
    client
        .set_settings(&settings)
        .map(|report| report.settings.start_at_sign_in)
        .map_err(|e| e.to_string())
}
