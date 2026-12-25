//! How a task window is shown: as an ordinary window, filling its monitor, or as a small
//! picture-in-picture window above the others.
//!
//! The app decides first: a task whose app asks to fill the screen gets a window that fills
//! its monitor when the user's setting for that kind of request says the whole screen, or keeps
//! its window when it says inside the window ([`crate::app_windows::full_screen_place`]), and a
//! task in picture-in-picture a small window that stays on top. The user's F11 then turns full
//! screen on or off over that, until the app asks for something else. [`ModeState`] holds one
//! window's side of this; the window host carries out the mode it returns. It names no window
//! system.
//!
//! A window that fills its monitor has no title bar. Where the user's settings for the app turn
//! the top edge reveal on, it shows one while the pointer is at the monitor's top edge
//! ([`caption_revealed`], [`pointer_reveals_caption`]); off, the default, the pointer never
//! brings it out, because in a game the pointer reaches the top all the time. The keyboard
//! brings it out either way (Alt pressed and released), so minimize and close stay in reach.
//!
//! A window that changes mode still changes size only together with a frame of the new size:
//! the size of the monitor (or of the small window) is proposed like any other, the guest is
//! asked for it, and the window takes it when the app has drawn a frame of it.
//!
//! On a computer without a keyboard, a touch or pen dragged down from the top edge does what
//! Alt does ([`EdgeSwipe`]); a touch that starts lower stays the app's.

use crate::input::{ContactPhase, PointerTool, WindowInput};

/// How a task's window is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum WindowMode {
    /// An ordinary window with a title bar.
    #[default]
    Normal,
    /// Covers its whole monitor with no title bar; Alt brings the bar out, and so does the
    /// pointer at the top edge where the user turned that on.
    Fullscreen,
    /// A small window that stays above the others.
    PictureInPicture,
    /// The window shows an app overlay window, not a task: no border, no title bar and no
    /// close button, above the others, see-through where the app drew nothing, and placed by
    /// [`super::overlay_windows`]. Only a window that opened for an overlay has it, and it
    /// never leaves it.
    Overlay,
}

impl WindowMode {
    /// The mode a task's window takes: `fullscreen` when the app asks to fill the screen and
    /// the user's setting puts that on the whole screen.
    pub fn of(fullscreen: bool, picture_in_picture: bool) -> WindowMode {
        if picture_in_picture {
            WindowMode::PictureInPicture
        } else if fullscreen {
            WindowMode::Fullscreen
        } else {
            WindowMode::Normal
        }
    }
}

/// One window's mode: what the app asked for, and the user's F11 over it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModeState {
    app: WindowMode,
    /// What the user's last F11 chose (`true` for full screen) since the app last asked.
    user_fullscreen: Option<bool>,
}

impl ModeState {
    pub fn new() -> ModeState {
        ModeState::default()
    }

    /// The mode the window is shown in.
    pub fn effective(&self) -> WindowMode {
        match self.user_fullscreen {
            Some(true) => WindowMode::Fullscreen,
            Some(false) if self.app == WindowMode::Fullscreen => WindowMode::Normal,
            Some(false) | None => self.app,
        }
    }

    /// The app asks for `mode`. A new request ends what the user chose with F11; the same
    /// request again leaves it. Returns the mode the window is shown in now.
    pub fn app_asks(&mut self, mode: WindowMode) -> WindowMode {
        if mode != self.app {
            self.app = mode;
            self.user_fullscreen = None;
        }
        self.effective()
    }

    /// The user pressed F11: a window in full screen leaves it, any other fills its monitor.
    /// Returns the mode the window is shown in now.
    pub fn toggle_fullscreen(&mut self) -> WindowMode {
        self.user_fullscreen = Some(self.effective() != WindowMode::Fullscreen);
        self.effective()
    }
}

/// How far below a full screen window's top edge the pointer brings its title bar out, in
/// pixels at `dpi`: the top two rows at 100%, so a pointer pushed against the top of the
/// monitor always reaches it.
pub fn reveal_edge(dpi: u32) -> i32 {
    (2 * dpi.max(96) / 96) as i32
}

/// Whether a window that fills its monitor shows its title bar, with the pointer at `pointer_y`
/// (client pixels from its top; `None` while the pointer is not over the window), the bar's
/// band `band` pixels high and the window at `dpi`. It comes out when the pointer reaches the
/// top edge, and stays while the pointer is over the band, so its buttons can be pressed; it
/// hides once the pointer goes below the band or leaves the window. `shown` is whether it
/// shows now.
pub fn caption_revealed(shown: bool, pointer_y: Option<i32>, band: u32, dpi: u32) -> bool {
    match pointer_y {
        None => false,
        Some(y) if y < reveal_edge(dpi) => true,
        Some(y) => shown && y < band as i32,
    }
}

/// Whether the pointer keeps a full screen window's title bar out, as [`caption_revealed`]
/// says, when the user's settings for the app turn the top edge reveal on (`top_edge_reveal`,
/// [`crate::app_windows::top_edge_reveals`]). Off, the pointer never brings the bar out, and
/// takes away one it brought out before the setting was turned off; a bar the keyboard brought
/// out is the keyboard's to take away, and the window does not ask this for it.
pub fn pointer_reveals_caption(
    top_edge_reveal: bool,
    shown: bool,
    pointer_y: Option<i32>,
    band: u32,
    dpi: u32,
) -> bool {
    top_edge_reveal && caption_revealed(shown, pointer_y, band, dpi)
}

/// Whether a window shown in `mode` may draw its title bar now: always where it has one, and
/// in a window that fills its monitor only while the bar is brought out (`revealed`, by the
/// pointer where the setting allows it, or by the keyboard). Everything else that would draw
/// the bar (a new title, tone or band colour from the app's frames, the window's activation,
/// the app's own title bar controls) waits while it is hidden, whatever way the window came
/// to fill its monitor: F11, or the app asking for it as its window opens, before its first
/// frame. An overlay window has no title bar.
pub fn caption_on_screen(mode: WindowMode, revealed: bool) -> bool {
    match mode {
        WindowMode::Normal | WindowMode::PictureInPicture => true,
        WindowMode::Fullscreen => revealed,
        WindowMode::Overlay => false,
    }
}

/// Where a picture-in-picture window of a task `task` pixels in size goes on a work area of
/// `work` (left, top, right, bottom): a quarter of the work area's width at most, a third of
/// its height, the task's shape kept, and `margin` pixels from its bottom right corner. A task
/// smaller than that keeps its size. Returns the client area's left, top, width and height.
pub fn picture_in_picture_place(
    task: (u32, u32),
    work: (i32, i32, i32, i32),
    margin: i32,
) -> (i32, i32, u32, u32) {
    let (left, top, right, bottom) = work;
    let area_width = (right - left).max(1) as u32;
    let area_height = (bottom - top).max(1) as u32;
    let bound = ((area_width / 4).max(1), (area_height / 3).max(1));
    let (width, height) = super::task_windows::fit_within(task, bound);
    let x = (right - margin - width as i32).max(left);
    let y = (bottom - margin - height as i32).max(top);
    (x, y, width, height)
}

/// How far below a full screen window's top edge a touch or pen may land and still start the
/// edge swipe ([`EdgeSwipe`]), in pixels at `dpi`: 8 at 100% (about 2 mm), so a finger that
/// comes in from the bezel lands in it while a game's own swipes, which start lower, never do.
/// Android starts its status bar swipe anywhere in the 24 dp status bar, which a full screen
/// game would lose to it; this band is narrower for that reason.
pub fn swipe_start_edge(dpi: u32) -> f64 {
    8.0 * f64::from(dpi.max(96)) / 96.0
}

/// How far down an edge swipe must go before it brings the title bar out, in pixels at `dpi`:
/// Android's system gesture distance (`system_gestures_distance_threshold`, 24 dp, a dp being
/// 1/160 inch), about 15 pixels at 100%.
pub fn swipe_distance(dpi: u32) -> f64 {
    24.0 * f64::from(dpi.max(96)) / 160.0
}

/// How long after it lands an edge swipe may reach [`swipe_distance`], in milliseconds:
/// Android's system gesture timeout (`SWIPE_TIMEOUT_MS`). A slower drag is the app's.
pub const SWIPE_TIMEOUT_MS: u32 = 500;

/// What a window does with one touch or pen input of a window that fills its monitor, as
/// [`EdgeSwipe::input`] says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SwipeStep {
    /// The input goes to the app as it came.
    Deliver(WindowInput),
    /// The input finished an edge swipe: the window sends the app this input (the contact,
    /// cancelled), so the app keeps no half gesture, and brings the title bar out as Alt does.
    Reveal(WindowInput),
    /// The input belongs to an edge swipe already recognised and reaches nobody.
    Drop,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum SwipeState {
    #[default]
    Idle,
    /// A contact landed in the top edge band at `start`, at `landed` milliseconds.
    Watching {
        pointer_id: u32,
        start: (f64, f64),
        landed: u32,
    },
    /// The contact made an edge swipe; the rest of it is taken from the app.
    Claimed { pointer_id: u32 },
}

/// Recognises a touch or pen dragged down from the top edge of a window that fills its
/// monitor, the way a phone's status bar is pulled down. On a computer without a keyboard it
/// does what Alt does, so the hidden title bar's minimize and close stay in reach.
///
/// One finger or pen lands within [`swipe_start_edge`] of the top and, within
/// [`SWIPE_TIMEOUT_MS`], moves down by [`swipe_distance`] or more, further down than sideways.
/// Until then every input goes to the app unchanged: a touch that starts below the band, goes
/// sideways or up, is too slow, or is joined by a second finger is the app's. Once it is
/// recognised the app's contact is cancelled and the rest of it reaches nobody. The mouse is
/// never part of it. Every host feeds its window's touch and pen input through one of these
/// while the window fills its monitor; the window system's own timestamps (milliseconds,
/// wrapping) come with each input, so nothing waits on a timer.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EdgeSwipe {
    state: SwipeState,
}

impl EdgeSwipe {
    pub fn new() -> EdgeSwipe {
        EdgeSwipe::default()
    }

    /// Forgets a swipe under way, as when the window stops filling its monitor. A contact
    /// already claimed stays claimed, so its rest never reaches the app half way.
    pub fn reset(&mut self) {
        if let SwipeState::Watching { .. } = self.state {
            self.state = SwipeState::Idle;
        }
    }

    /// Follows one input of the window at `dpi`, `time` milliseconds by the window system's
    /// clock, and says what the window does with it. `armed` is whether the window fills its
    /// monitor with its title bar hidden now: only then does a new swipe start, while the rest
    /// of one already recognised is taken from the app either way, as the bar comes out under
    /// it.
    pub fn input(&mut self, input: WindowInput, dpi: u32, time: u32, armed: bool) -> SwipeStep {
        let WindowInput::Contact {
            tool,
            pointer_id,
            phase,
            position,
            ..
        } = input
        else {
            return SwipeStep::Deliver(input);
        };
        if tool == PointerTool::Mouse {
            return SwipeStep::Deliver(input);
        }
        let ends = matches!(phase, ContactPhase::Up | ContactPhase::Cancel);
        match self.state {
            SwipeState::Claimed {
                pointer_id: claimed,
            } if claimed == pointer_id => {
                if ends {
                    self.state = SwipeState::Idle;
                }
                return SwipeStep::Drop;
            }
            // Another contact while one is claimed is the app's.
            SwipeState::Claimed { .. } => return SwipeStep::Deliver(input),
            SwipeState::Watching { .. } if !armed => {
                self.state = SwipeState::Idle;
                return SwipeStep::Deliver(input);
            }
            SwipeState::Watching {
                pointer_id: watched,
                start,
                landed,
            } => {
                if watched != pointer_id {
                    // A second finger makes it a gesture of the app's.
                    if phase == ContactPhase::Down {
                        self.state = SwipeState::Idle;
                    }
                    return SwipeStep::Deliver(input);
                }
                if ends {
                    self.state = SwipeState::Idle;
                    return SwipeStep::Deliver(input);
                }
                if phase != ContactPhase::Move {
                    return SwipeStep::Deliver(input);
                }
                let down = position.1 - start.1;
                let sideways = (position.0 - start.0).abs();
                let late = time.wrapping_sub(landed) > SWIPE_TIMEOUT_MS;
                let distance = swipe_distance(dpi);
                if late || (sideways >= distance && sideways >= down) || down <= -distance {
                    self.state = SwipeState::Idle;
                    return SwipeStep::Deliver(input);
                }
                if down >= distance && down > sideways {
                    self.state = SwipeState::Claimed { pointer_id };
                    let cancel = match input {
                        WindowInput::Contact {
                            tool,
                            pointer_id,
                            position,
                            pressure,
                            buttons,
                            tilt,
                            ..
                        } => WindowInput::Contact {
                            tool,
                            pointer_id,
                            phase: ContactPhase::Cancel,
                            position,
                            pressure,
                            buttons,
                            tilt,
                        },
                        other => other,
                    };
                    return SwipeStep::Reveal(cancel);
                }
                return SwipeStep::Deliver(input);
            }
            SwipeState::Idle => {}
        }
        if !armed {
            return SwipeStep::Deliver(input);
        }
        if phase == ContactPhase::Down && position.1 >= 0.0 && position.1 < swipe_start_edge(dpi) {
            self.state = SwipeState::Watching {
                pointer_id,
                start: position,
                landed: time,
            };
        }
        SwipeStep::Deliver(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finger(pointer_id: u32, phase: ContactPhase, position: (f64, f64)) -> WindowInput {
        WindowInput::Contact {
            tool: PointerTool::Touch,
            pointer_id,
            phase,
            position,
            pressure: None,
            buttons: 0,
            tilt: (0.0, 0.0),
        }
    }

    #[test]
    fn fr30_a_touch_dragged_down_from_the_top_edge_reveals_the_caption_like_alt() {
        for dpi in [96, 144, 192] {
            let mut swipe = EdgeSwipe::new();
            let landed = finger(1, ContactPhase::Down, (400.0, 1.0));
            // The touch reaches the app until it is recognised.
            assert_eq!(
                swipe.input(landed, dpi, 1000, true),
                SwipeStep::Deliver(landed)
            );
            let short = finger(1, ContactPhase::Move, (402.0, swipe_distance(dpi) - 1.0));
            assert_eq!(
                swipe.input(short, dpi, 1050, true),
                SwipeStep::Deliver(short)
            );
            let far = finger(1, ContactPhase::Move, (404.0, 1.0 + swipe_distance(dpi)));
            // Recognised: the app's contact is cancelled where it is, and the bar comes out.
            assert_eq!(
                swipe.input(far, dpi, 1100, true),
                SwipeStep::Reveal(finger(
                    1,
                    ContactPhase::Cancel,
                    (404.0, 1.0 + swipe_distance(dpi))
                ))
            );
            // The rest of the contact reaches nobody.
            let more = finger(1, ContactPhase::Move, (404.0, 200.0));
            assert_eq!(swipe.input(more, dpi, 1150, true), SwipeStep::Drop);
            let up = finger(1, ContactPhase::Up, (404.0, 200.0));
            assert_eq!(swipe.input(up, dpi, 1200, true), SwipeStep::Drop);
            // The next touch is the app's again.
            let next = finger(2, ContactPhase::Down, (300.0, 300.0));
            assert_eq!(swipe.input(next, dpi, 1300, true), SwipeStep::Deliver(next));
        }
        // A pen does the same.
        let mut swipe = EdgeSwipe::new();
        let pen = |phase, y| WindowInput::Contact {
            tool: PointerTool::Pen,
            pointer_id: 7,
            phase,
            position: (10.0, y),
            pressure: Some(0.5),
            buttons: 0,
            tilt: (0.0, 0.0),
        };
        swipe.input(pen(ContactPhase::Down, 0.0), 96, 0, true);
        assert!(matches!(
            swipe.input(pen(ContactPhase::Move, 40.0), 96, 100, true),
            SwipeStep::Reveal(_)
        ));
    }

    #[test]
    fn fr30_a_touch_that_starts_below_the_top_edge_goes_to_the_app() {
        for dpi in [96, 144, 192] {
            let mut swipe = EdgeSwipe::new();
            let below = swipe_start_edge(dpi);
            for (time, input) in [
                finger(1, ContactPhase::Down, (400.0, below)),
                finger(1, ContactPhase::Move, (400.0, below + 300.0)),
                finger(1, ContactPhase::Up, (400.0, below + 300.0)),
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(
                    swipe.input(input, dpi, time as u32 * 10, true),
                    SwipeStep::Deliver(input)
                );
            }
        }
        // The mouse never swipes, wherever it presses.
        let mut swipe = EdgeSwipe::new();
        let press = WindowInput::MouseButton {
            button: crate::input::MouseButton::Left,
            down: true,
            position: (10.0, 0.0),
        };
        assert_eq!(swipe.input(press, 96, 0, true), SwipeStep::Deliver(press));
        let mouse = |phase, y| WindowInput::Contact {
            tool: PointerTool::Mouse,
            pointer_id: 1,
            phase,
            position: (10.0, y),
            pressure: None,
            buttons: 0,
            tilt: (0.0, 0.0),
        };
        swipe.input(mouse(ContactPhase::Down, 0.0), 96, 0, true);
        let moved = mouse(ContactPhase::Move, 100.0);
        assert_eq!(swipe.input(moved, 96, 10, true), SwipeStep::Deliver(moved));
    }

    #[test]
    fn fr30_the_edge_swipe_starts_only_while_the_window_fills_its_monitor_without_its_bar() {
        // Not armed (an ordinary window, or the bar already out): a drag from the top is the
        // app's.
        let mut swipe = EdgeSwipe::new();
        let landed = finger(1, ContactPhase::Down, (100.0, 0.0));
        assert_eq!(
            swipe.input(landed, 96, 0, false),
            SwipeStep::Deliver(landed)
        );
        let moved = finger(1, ContactPhase::Move, (100.0, 100.0));
        assert_eq!(swipe.input(moved, 96, 10, false), SwipeStep::Deliver(moved));
        // A swipe recognised while armed keeps the rest of its contact from the app after the
        // bar came out and the window disarmed it.
        let mut swipe = EdgeSwipe::new();
        swipe.input(landed, 96, 0, true);
        assert!(matches!(
            swipe.input(moved, 96, 10, true),
            SwipeStep::Reveal(_)
        ));
        let more = finger(1, ContactPhase::Move, (100.0, 150.0));
        assert_eq!(swipe.input(more, 96, 20, false), SwipeStep::Drop);
        let up = finger(1, ContactPhase::Up, (100.0, 150.0));
        assert_eq!(swipe.input(up, 96, 30, false), SwipeStep::Drop);
        let next = finger(2, ContactPhase::Down, (100.0, 300.0));
        assert_eq!(swipe.input(next, 96, 40, false), SwipeStep::Deliver(next));
    }

    #[test]
    fn fr30_a_sideways_upward_or_slow_drag_from_the_top_edge_goes_to_the_app() {
        let distance = swipe_distance(96);
        let delivered = |inputs: &[(u32, WindowInput)]| {
            let mut swipe = EdgeSwipe::new();
            inputs.iter().all(|(time, input)| {
                swipe.input(*input, 96, *time, true) == SwipeStep::Deliver(*input)
            })
        };
        // Further sideways than down.
        assert!(delivered(&[
            (0, finger(1, ContactPhase::Down, (100.0, 0.0))),
            (
                50,
                finger(
                    1,
                    ContactPhase::Move,
                    (100.0 + distance * 2.0, distance * 1.5)
                )
            ),
            (
                60,
                finger(
                    1,
                    ContactPhase::Move,
                    (100.0 + distance * 2.0, distance * 3.0)
                )
            ),
        ]));
        // Sideways first, then down: the swipe was given up.
        assert!(delivered(&[
            (0, finger(1, ContactPhase::Down, (100.0, 0.0))),
            (50, finger(1, ContactPhase::Move, (100.0 + distance, 0.0))),
            (
                60,
                finger(1, ContactPhase::Move, (100.0 + distance, distance * 4.0))
            ),
        ]));
        // Reaches the distance only after the timeout, the clock wrapping on the way.
        let landed = u32::MAX - 100;
        assert!(delivered(&[
            (landed, finger(1, ContactPhase::Down, (100.0, 0.0))),
            (
                landed.wrapping_add(SWIPE_TIMEOUT_MS + 1),
                finger(1, ContactPhase::Move, (100.0, distance * 2.0))
            ),
        ]));
        // A second finger makes it the app's gesture.
        assert!(delivered(&[
            (0, finger(1, ContactPhase::Down, (100.0, 0.0))),
            (10, finger(2, ContactPhase::Down, (300.0, 200.0))),
            (50, finger(1, ContactPhase::Move, (100.0, distance * 2.0))),
        ]));
        // Lifted before the distance.
        assert!(delivered(&[
            (0, finger(1, ContactPhase::Down, (100.0, 0.0))),
            (50, finger(1, ContactPhase::Up, (100.0, distance / 2.0))),
            (60, finger(1, ContactPhase::Down, (100.0, 100.0))),
            (
                70,
                finger(1, ContactPhase::Move, (100.0, 100.0 + distance * 2.0))
            ),
        ]));
        // Within time it still counts after a slow start.
        let mut swipe = EdgeSwipe::new();
        swipe.input(finger(1, ContactPhase::Down, (100.0, 0.0)), 96, 0, true);
        assert!(matches!(
            swipe.input(
                finger(1, ContactPhase::Move, (100.0, distance)),
                96,
                SWIPE_TIMEOUT_MS,
                true
            ),
            SwipeStep::Reveal(_)
        ));
        // A swipe under way is forgotten when the window stops filling its monitor.
        let mut swipe = EdgeSwipe::new();
        swipe.input(finger(1, ContactPhase::Down, (100.0, 0.0)), 96, 0, true);
        swipe.reset();
        let moved = finger(1, ContactPhase::Move, (100.0, distance * 2.0));
        assert_eq!(swipe.input(moved, 96, 10, true), SwipeStep::Deliver(moved));
    }

    #[test]
    fn fr30_an_app_that_fills_the_screen_gets_a_window_that_fills_its_monitor() {
        let mut mode = ModeState::new();
        assert_eq!(mode.effective(), WindowMode::Normal);
        assert_eq!(
            mode.app_asks(WindowMode::of(true, false)),
            WindowMode::Fullscreen
        );
        assert_eq!(
            mode.app_asks(WindowMode::of(false, false)),
            WindowMode::Normal
        );
    }

    #[test]
    fn fr30_f11_turns_full_screen_on_and_off_over_what_the_app_asked() {
        let mut mode = ModeState::new();
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Fullscreen);
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Normal);
        // An app in full screen leaves it for the user's F11, and the same request again does
        // not take it back.
        mode.app_asks(WindowMode::Fullscreen);
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Normal);
        assert_eq!(mode.app_asks(WindowMode::Fullscreen), WindowMode::Normal);
        // A new request from the app ends the user's choice.
        assert_eq!(mode.app_asks(WindowMode::Normal), WindowMode::Normal);
        assert_eq!(
            mode.app_asks(WindowMode::Fullscreen),
            WindowMode::Fullscreen
        );
    }

    #[test]
    fn fr30_f11_toggles_whole_screen_full_screen_whatever_the_setting() {
        // An app whose full screen the setting keeps inside its window: its window is an
        // ordinary one, and F11 still fills the monitor and comes back.
        let mut mode = ModeState::new();
        assert_eq!(
            mode.app_asks(WindowMode::of(false, false)),
            WindowMode::Normal
        );
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Fullscreen);
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Normal);
        // One the setting puts on the whole screen leaves it with F11.
        assert_eq!(
            mode.app_asks(WindowMode::of(true, false)),
            WindowMode::Fullscreen
        );
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Normal);
        assert_eq!(mode.toggle_fullscreen(), WindowMode::Fullscreen);
    }

    #[test]
    fn fr30_the_caption_appears_at_the_top_edge_in_full_screen() {
        let band = 32;
        // Hidden while the pointer is in the app.
        assert!(!caption_revealed(false, Some(400), band, 96));
        assert!(!caption_revealed(false, Some(10), band, 96));
        // The top edge brings it out, at every scale.
        assert!(caption_revealed(false, Some(0), band, 96));
        assert!(caption_revealed(false, Some(1), band, 96));
        assert!(!caption_revealed(false, Some(2), band, 96));
        assert!(caption_revealed(false, Some(3), band * 2, 192));
        // It stays while the pointer is over the band, so minimize and close can be pressed.
        assert!(caption_revealed(true, Some(20), band, 96));
        assert!(caption_revealed(true, Some(31), band, 96));
        // It hides below the band and when the pointer leaves the window.
        assert!(!caption_revealed(true, Some(32), band, 96));
        assert!(!caption_revealed(true, None, band, 96));
    }

    #[test]
    fn fr30_the_pointer_at_the_top_edge_shows_nothing_unless_the_setting_is_on() {
        let band = 32;
        // Off, the default: the top edge brings nothing out, at any scale or place.
        for y in [Some(0), Some(1), Some(20), Some(400), None] {
            assert!(!pointer_reveals_caption(false, false, y, band, 96));
            assert!(!pointer_reveals_caption(false, false, y, band * 2, 192));
        }
        // A bar the pointer brought out before the setting went off goes at the next move.
        assert!(!pointer_reveals_caption(false, true, Some(10), band, 96));
        // On, it is today's reveal: out at the top edge, kept over the band, gone below it.
        assert!(pointer_reveals_caption(true, false, Some(0), band, 96));
        assert!(pointer_reveals_caption(true, false, Some(3), band * 2, 192));
        assert!(!pointer_reveals_caption(true, false, Some(10), band, 96));
        assert!(pointer_reveals_caption(true, true, Some(31), band, 96));
        assert!(!pointer_reveals_caption(true, true, Some(32), band, 96));
        assert!(!pointer_reveals_caption(true, true, None, band, 96));
    }

    #[test]
    fn fr30_a_window_opened_full_screen_by_its_app_hides_its_caption_by_default() {
        let band = 32;
        // A window opens as an ordinary one, with its title bar.
        let mut mode = ModeState::new();
        assert!(caption_on_screen(mode.effective(), false));
        // The app asks for full screen as its window opens, before its first frame: the bar
        // is hidden, and the frames, tone and activation that follow do not bring it back.
        let shown = mode.app_asks(WindowMode::of(true, false));
        assert_eq!(shown, WindowMode::Fullscreen);
        let mut revealed = false;
        assert!(!caption_on_screen(shown, revealed));
        // The pointer at the top edge brings nothing out with the default setting.
        for y in [Some(0), Some(1), Some(20), None] {
            revealed = pointer_reveals_caption(false, revealed, y, band, 96);
            assert!(!caption_on_screen(shown, revealed));
        }
        // Alt brings it out, and taking it away hides it again.
        assert!(caption_on_screen(shown, true));
        assert!(!caption_on_screen(shown, false));
        // Leaving full screen gives the window its title bar back, as F11 does.
        let shown = mode.toggle_fullscreen();
        assert_eq!(shown, WindowMode::Normal);
        assert!(caption_on_screen(shown, false));
        // The same holds when F11 is the way in, and for the app's later request.
        let shown = mode.toggle_fullscreen();
        assert!(!caption_on_screen(shown, false));
        let shown = mode.app_asks(WindowMode::Normal);
        assert!(caption_on_screen(shown, false));
        let shown = mode.app_asks(WindowMode::Fullscreen);
        assert!(!caption_on_screen(shown, false));
        // A picture-in-picture window keeps its title bar; an overlay never has one.
        assert!(caption_on_screen(WindowMode::PictureInPicture, false));
        assert!(!caption_on_screen(WindowMode::Overlay, true));
    }

    #[test]
    fn fr30_picture_in_picture_wins_over_full_screen() {
        assert_eq!(WindowMode::of(true, true), WindowMode::PictureInPicture);
        let mut mode = ModeState::new();
        assert_eq!(
            mode.app_asks(WindowMode::PictureInPicture),
            WindowMode::PictureInPicture
        );
    }

    #[test]
    fn fr30_a_picture_in_picture_window_is_small_and_sits_in_the_bottom_right_corner() {
        let (x, y, width, height) = picture_in_picture_place((1280, 720), (0, 0, 1920, 1040), 16);
        assert_eq!((width, height), (480, 270));
        assert_eq!((x, y), (1920 - 16 - 480, 1040 - 16 - 270));
        // A task smaller than that keeps its size.
        let (_, _, width, height) = picture_in_picture_place((320, 180), (0, 0, 1920, 1040), 16);
        assert_eq!((width, height), (320, 180));
    }
}
