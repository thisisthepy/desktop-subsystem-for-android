//! DSA's own notification area icon: its menu, tooltip, question and what [Stop all] and
//! [Start] do, through a fake stack.

use std::sync::Arc;

use dsa_host_core::session::SessionState;
use dsa_host_core::stack_tray::toggle_start_at_sign_in;
use dsa_host_core::stack_tray::{
    menu, question, start, stop_all, tooltip, MenuFacts, Stack, StatusBoard, StopAll, StopWait,
    OPEN_SETTINGS, START, START_AT_SIGN_IN, STATE, STOP_ALL,
};
use dsa_host_core::ui_language::{placeholders, UiLanguage};
use dsa_host_core::ui_text::stack_tray::stack_tray_words;

const ALL_STATES: [SessionState; 7] = [
    SessionState::Stopped,
    SessionState::Starting,
    SessionState::Active,
    SessionState::Dozing,
    SessionState::Frozen,
    SessionState::Stopping,
    SessionState::Stalled,
];

/// A stack that records what was done to it, in order.
#[derive(Default)]
struct FakeStack {
    windows: usize,
    wm_runs: bool,
    at_sign_in: bool,
    done: Vec<&'static str>,
}

impl Stack for FakeStack {
    fn open_app_windows(&mut self) -> Result<usize, String> {
        Ok(self.windows)
    }
    fn stop_guest(&mut self) -> Result<(), String> {
        self.done.push("stop android");
        Ok(())
    }
    fn wait_until_stopped(&mut self) -> Result<(), String> {
        self.windows = 0;
        self.done.push("stopped");
        Ok(())
    }
    fn window_manager_runs(&mut self) -> bool {
        self.wm_runs
    }
    fn end_window_manager(&mut self) -> Result<(), String> {
        self.wm_runs = false;
        self.done.push("end wm");
        Ok(())
    }
    fn start_window_manager(&mut self) -> Result<(), String> {
        self.wm_runs = true;
        self.done.push("start wm");
        Ok(())
    }
    fn start_guest(&mut self) -> Result<(), String> {
        self.done.push("start android");
        Ok(())
    }
    fn start_at_sign_in(&mut self) -> Result<bool, String> {
        Ok(self.at_sign_in)
    }
    fn set_start_at_sign_in(&mut self, on: bool) -> Result<bool, String> {
        self.at_sign_in = on;
        self.done
            .push(if on { "sign-in on" } else { "sign-in off" });
        Ok(on)
    }
}

fn enabled(facts: MenuFacts) -> (bool, bool) {
    let items = menu(facts, &stack_tray_words(UiLanguage::English));
    assert_eq!(items[1].id, STOP_ALL);
    assert_eq!(items[2].id, START);
    // The state line can never be chosen; [Open settings] always can.
    assert_eq!((items[0].id, items[0].enabled), (STATE, false));
    assert_eq!((items[4].id, items[4].enabled), (OPEN_SETTINGS, true));
    (items[1].enabled, items[2].enabled)
}

#[test]
fn fr2_tray_items_that_cannot_apply_are_disabled() {
    let facts = |state, window_manager_runs, busy| MenuFacts {
        state,
        window_manager_runs,
        busy,
        start_at_sign_in: Some(true),
    };
    // Stopped with the stack down: only Start.
    assert_eq!(
        enabled(facts(Some(SessionState::Stopped), false, false)),
        (false, true)
    );
    // Stopped but the window manager from sign-in still runs: both.
    assert_eq!(
        enabled(facts(Some(SessionState::Stopped), true, false)),
        (true, true)
    );
    for state in [
        SessionState::Starting,
        SessionState::Active,
        SessionState::Dozing,
        SessionState::Frozen,
        SessionState::Stalled,
    ] {
        assert_eq!(
            enabled(facts(Some(state), true, false)),
            (true, false),
            "{state:?}"
        );
    }
    assert_eq!(
        enabled(facts(Some(SessionState::Stopping), true, false)),
        (false, false)
    );
    assert_eq!(enabled(facts(None, true, false)), (false, false));
    for state in ALL_STATES {
        assert_eq!(
            enabled(facts(Some(state), true, true)),
            (false, false),
            "busy {state:?}"
        );
    }
}

#[test]
fn fr2_tray_tooltip_is_the_current_state() {
    let words = stack_tray_words(UiLanguage::English);
    assert_eq!(
        tooltip(Some(SessionState::Active), &words),
        "Desktop Subsystem for Android\nRunning"
    );
    assert!(tooltip(None, &words).ends_with(words.unreachable));
    let korean = stack_tray_words(UiLanguage::Korean);
    assert!(tooltip(Some(SessionState::Stopped), &korean).ends_with("꺼짐"));
}

#[test]
fn fr2_stop_all_asks_first_when_app_windows_are_open() {
    let mut stack = FakeStack {
        windows: 2,
        wm_runs: true,
        ..FakeStack::default()
    };
    let mut asked = None;
    let outcome = stop_all(&mut stack, |count| {
        asked = Some(count);
        false
    });
    assert_eq!(outcome, Ok(StopAll::Cancelled));
    assert_eq!(asked, Some(2));
    assert!(
        stack.done.is_empty(),
        "a cancelled stop changed {:?}",
        stack.done
    );
}

#[test]
fn fr2_stop_all_stops_android_then_ends_the_window_manager() {
    let mut stack = FakeStack {
        windows: 1,
        wm_runs: true,
        ..FakeStack::default()
    };
    assert_eq!(stop_all(&mut stack, |_| true), Ok(StopAll::Done));
    assert_eq!(stack.done, ["stop android", "stopped", "end wm"]);
    assert!(!stack.wm_runs);

    // With no window open nothing is asked.
    let mut stack = FakeStack {
        wm_runs: true,
        ..FakeStack::default()
    };
    let outcome = stop_all(&mut stack, |_| panic!("asked with no window open"));
    assert_eq!(outcome, Ok(StopAll::Done));
}

#[test]
fn fr2_start_brings_the_window_manager_and_android_back() {
    let mut stack = FakeStack::default();
    assert_eq!(start(&mut stack), Ok(()));
    assert_eq!(stack.done, ["start wm", "start android"]);
    let mut stack = FakeStack {
        wm_runs: true,
        ..FakeStack::default()
    };
    assert_eq!(start(&mut stack), Ok(()));
    assert_eq!(stack.done, ["start android"]);
}

#[test]
fn fr2_question_names_the_open_windows() {
    let words = stack_tray_words(UiLanguage::English);
    assert_eq!(question(0, &words), None);
    let asked = question(3, &words).unwrap();
    assert!(asked.body.contains('3'), "{}", asked.body);
    assert_eq!(asked.confirm, "Stop all");
}

#[test]
fn fr2_waiting_for_the_stop_ends_when_the_watch_says_stopped() {
    let board = Arc::new(StatusBoard::new());
    board.set(Some(SessionState::Active));
    let waiter = {
        let board = Arc::clone(&board);
        std::thread::spawn(move || board.wait_until_stopped().is_ok())
    };
    assert!(board.set(Some(SessionState::Stopping)));
    assert!(board.set(Some(SessionState::Stopped)));
    assert!(waiter.join().unwrap());
    assert!(!board.set(Some(SessionState::Stopped)));
}

#[test]
fn fr2_tray_words_read_in_every_language() {
    let english = stack_tray_words(UiLanguage::English);
    for language in UiLanguage::ALL {
        let words = stack_tray_words(language);
        for text in [
            words.stop_all,
            words.start,
            words.open_settings,
            words.start_at_sign_in,
            words.stopped,
            words.starting,
            words.active,
            words.dozing,
            words.frozen,
            words.stalled,
            words.stopping,
            words.unreachable,
            words.ask_title,
            words.cancel,
        ] {
            assert!(!text.trim().is_empty(), "{}", language.tag());
            // The house style has no em dash (U+2014); the character is built from its code so
            // this file does not hold it.
            let em_dash = char::from_u32(0x2014).unwrap();
            assert!(!text.contains(em_dash), "{}: {text}", language.tag());
        }
        assert_eq!(placeholders(words.ask_body), placeholders(english.ask_body));
    }
}

#[test]
fn fr2_waiting_for_the_stop_is_bounded_by_the_service_stop_time() {
    // The tray waits no longer than the service gives Android to shut down.
    assert_eq!(
        dsa_host_core::stack_tray::STOP_WAIT,
        dsa_host_core::session::DEFAULT_STOP_TIMEOUT
    );
    let board = StatusBoard::new();
    board.set(Some(SessionState::Active));
    assert!(!board.wait_until_stopped_within(std::time::Duration::from_millis(20)));
}

#[test]
fn fr2_tray_menu_says_the_state_and_opens_the_settings() {
    let words = stack_tray_words(UiLanguage::Korean);
    let items = menu(
        MenuFacts {
            state: Some(SessionState::Active),
            window_manager_runs: true,
            busy: false,
            start_at_sign_in: Some(true),
        },
        &words,
    );
    assert_eq!(items[0].label, "실행 중");
    assert_eq!(items[4].label, "DSA 설정 열기…");
    let unreachable = menu(
        MenuFacts {
            state: None,
            window_manager_runs: false,
            busy: true,
            start_at_sign_in: None,
        },
        &words,
    );
    assert_eq!(unreachable[0].label, words.unreachable);
    assert!(unreachable[4].enabled);
}

#[test]
fn fr2_tray_toggles_start_at_sign_in() {
    let words = stack_tray_words(UiLanguage::English);
    let facts = |start_at_sign_in| MenuFacts {
        state: Some(SessionState::Stopped),
        window_manager_runs: true,
        busy: false,
        start_at_sign_in,
    };
    // The check item shows the setting the service has, whatever Android's state.
    let on = menu(facts(Some(true)), &words);
    assert_eq!(on[3].id, START_AT_SIGN_IN);
    assert_eq!(on[3].label, "Start Android at sign-in");
    assert_eq!((on[3].enabled, on[3].checked), (true, Some(true)));
    let off = menu(facts(Some(false)), &words);
    assert_eq!((off[3].enabled, off[3].checked), (true, Some(false)));
    // A setting that cannot be read is neither shown checked nor changed.
    let unknown = menu(facts(None), &words);
    assert_eq!(
        (unknown[3].enabled, unknown[3].checked),
        (false, Some(false))
    );
    // The other items are not check items.
    for item in [&on[0], &on[1], &on[2], &on[4]] {
        assert_eq!(item.checked, None, "{}", item.label);
    }

    // Choosing it flips the setting through the service and leaves Android alone.
    let mut stack = FakeStack {
        at_sign_in: true,
        ..FakeStack::default()
    };
    assert_eq!(toggle_start_at_sign_in(&mut stack), Ok(false));
    assert_eq!(toggle_start_at_sign_in(&mut stack), Ok(true));
    assert_eq!(stack.done, ["sign-in off", "sign-in on"]);
}

#[test]
fn fr2_the_tray_badge_follows_the_state() {
    use dsa_host_core::stack_tray::{badge, TrayBadge};
    assert_eq!(badge(Some(SessionState::Stopped)), TrayBadge::Stopped);
    assert_eq!(badge(Some(SessionState::Stalled)), TrayBadge::Attention);
    // A service that cannot be reached needs a look too.
    assert_eq!(badge(None), TrayBadge::Attention);
    for state in [
        SessionState::Starting,
        SessionState::Active,
        SessionState::Dozing,
        SessionState::Frozen,
        SessionState::Stopping,
    ] {
        assert_eq!(badge(Some(state)), TrayBadge::None, "{state:?}");
    }
    assert_eq!(
        TrayBadge::ALL.map(TrayBadge::suffix),
        ["", "-stopped", "-attention"]
    );
}
