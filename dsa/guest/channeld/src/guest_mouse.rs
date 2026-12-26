//! The guest's mouse: the input device the host's mouse moves, presses and scrolls through.
//!
//! The host's mouse reaches Android as a real mouse, "DSA mouse" on uinput, not as injected
//! events. Android then treats it as any mouse: its own pointer moves under it (hidden, since
//! the host draws the cursor), hover and buttons reach the window under it, an app that asks an
//! event for its device (`MotionEvent.getDevice()`) finds a mouse with a wheel, and pointer
//! capture hands an app the relative motion it asks for. Injected events cannot do all of that:
//! the input dispatcher counts every one of them as the virtual keyboard's.
//!
//! The agent calls the daemon's `mouse` with each of the host's mouse events, and [`Reports`]
//! turns them into the device's events:
//!
//! - A move to a place on the display becomes relative motion (`REL_X`, `REL_Y`) from the place
//!   the pointer is at. Android moves its pointer by exactly that many pixels, since the
//!   framework does not scale the guest's mouse (a patch to its input manager). The pointer's
//!   place is kept here in whole pixels, so rounding never adds up. It starts from the place
//!   the framework reports ([`MouseCall::Place`]), and is read again whenever it may have
//!   changed behind the daemon's back: when the display changes, after pointer capture, and
//!   when the daemon starts again. A move with no place known is refused
//!   ([`MouseError::Unplaced`]), so the agent reads it and tries once more.
//! - A captured move is relative motion as it is, its fractions kept for the next one. Android
//!   does not move its pointer under capture, but the place is forgotten all the same, so the
//!   next move to a place starts from what the framework says.
//! - The buttons (left, right, middle) are pressed and released as they change.
//! - The wheels come in 120ths of a notch, as the host's do, and go out exactly so on
//!   `REL_WHEEL_HI_RES` and `REL_HWHEEL_HI_RES`. `REL_WHEEL` and `REL_HWHEEL` carry each whole
//!   notch as well, for a reader that only knows those; a turn the other way starts a new one.
//!
//! Each call is one report, ended by `SYN_REPORT`. When the host or the agent goes away, every
//! button still down is released, so no drag outlives the window that started it.
//!
//! The device is made when the daemon starts, before Android's framework, as the key map's
//! touchscreen is: a device that appeared while apps run would reach every app as an input
//! device change. [`CAPABILITIES`] says what it declares and [`Reports`] what it is told, on
//! any platform, so both are tested there; [`uinput`] is the Linux maker.

use std::sync::Mutex;

use crate::gamepad::{InputEvent, EV_KEY, EV_SYN, SYN_REPORT};

/// Relative axes.
pub const EV_REL: u16 = 0x02;

/// The axes of a mouse: movement, the wheel, the tilt wheel and their high resolution forms
/// (120 to a notch).
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;

/// A mouse's buttons: left (`BTN_MOUSE`, which makes Android take the device as a mouse),
/// right, middle, back and forward.
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;

/// The name Android lists the device by, which the agent finds it by.
pub const NAME: &str = "DSA mouse";

/// What the device declares, as (event type, code): the event types first.
pub const CAPABILITIES: &[(u16, u16)] = &[
    (EV_SYN, EV_SYN),
    (EV_SYN, EV_KEY),
    (EV_SYN, EV_REL),
    (EV_KEY, BTN_LEFT),
    (EV_KEY, BTN_RIGHT),
    (EV_KEY, BTN_MIDDLE),
    (EV_KEY, BTN_SIDE),
    (EV_KEY, BTN_EXTRA),
    (EV_REL, REL_X),
    (EV_REL, REL_Y),
    (EV_REL, REL_WHEEL),
    (EV_REL, REL_HWHEEL),
    (EV_REL, REL_WHEEL_HI_RES),
    (EV_REL, REL_HWHEEL_HI_RES),
];

/// The buttons as the agent's call carries them, in Android's numbering
/// (`MotionEvent.BUTTON_PRIMARY`, `BUTTON_SECONDARY`, `BUTTON_TERTIARY`), and the device's
/// button for each. Back and forward stay keys the agent sends, as they were.
pub const BUTTONS: [(i32, u16); 3] = [(1, BTN_LEFT), (2, BTN_RIGHT), (4, BTN_MIDDLE)];

/// One notch of a wheel in its high resolution form.
pub const NOTCH: i32 = 120;

/// What the agent asks of the mouse, as its `mouse` call numbers it in `kind`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MouseCall {
    /// 0: the pointer goes to (`x`, `y`), pixels of the display.
    MoveTo { x: f32, y: f32 },
    /// 1: the pointer is at (`x`, `y`): the framework says so. Nothing is reported.
    Place { x: f32, y: f32 },
    /// 2: the mouse moved by (`dx`, `dy`) under pointer capture.
    Captured { dx: f32, dy: f32 },
}

impl MouseCall {
    /// The call `kind` names, with its two numbers.
    pub fn from_call(kind: i32, x: f32, y: f32) -> Option<MouseCall> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        match kind {
            0 => Some(MouseCall::MoveTo { x, y }),
            1 => Some(MouseCall::Place { x, y }),
            2 => Some(MouseCall::Captured { dx: x, dy: y }),
            _ => None,
        }
    }
}

/// Why a call reported nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MouseError {
    /// A move to a place, with no place of the pointer known: the agent places it first.
    Unplaced,
    /// The device did not take the report.
    Device(String),
}

impl std::fmt::Display for MouseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MouseError::Unplaced => f.write_str("the guest's pointer has no known place"),
            MouseError::Device(why) => f.write_str(why),
        }
    }
}

/// One wheel: the notches turned so far in one direction, in 120ths.
#[derive(Debug, Default, Clone, Copy)]
struct Wheel {
    turned: i32,
}

impl Wheel {
    /// The whole notches `amount` 120ths complete, keeping the rest. A turn the other way
    /// drops what was left of the last one.
    fn notches(&mut self, amount: i32) -> i32 {
        if amount == 0 {
            return 0;
        }
        if self.turned != 0 && (self.turned > 0) != (amount > 0) {
            self.turned = 0;
        }
        self.turned = self.turned.saturating_add(amount);
        let whole = self.turned / NOTCH;
        self.turned -= whole * NOTCH;
        whole
    }
}

/// What the device has been told: the pointer's place, the buttons down and the wheels.
#[derive(Debug, Default)]
pub struct Reports {
    /// The pointer's place in whole pixels, when known.
    place: Option<(i64, i64)>,
    /// Captured motion's fractions not yet reported.
    remainder: (f32, f32),
    /// The buttons down, in Android's numbering.
    buttons: i32,
    wheel: Wheel,
    hwheel: Wheel,
}

/// A coordinate as a whole pixel.
fn pixel(value: f32) -> i64 {
    value.round() as i64
}

/// A pixel difference as a relative axis value.
fn delta(value: i64) -> i32 {
    value.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

impl Reports {
    /// The pointer's place, when known.
    pub fn place(&self) -> Option<(i64, i64)> {
        self.place
    }

    /// The buttons down, in Android's numbering.
    pub fn buttons(&self) -> i32 {
        self.buttons
    }

    /// The events for one call: `call`, then the buttons as `buttons` says, then `wheel` and
    /// `hwheel` 120ths of a notch, in one report. Nothing when nothing changes.
    pub fn events(
        &mut self,
        call: MouseCall,
        buttons: i32,
        wheel: i32,
        hwheel: i32,
    ) -> Result<Vec<InputEvent>, MouseError> {
        let (mut dx, mut dy) = (0i32, 0i32);
        match call {
            MouseCall::Place { x, y } => {
                self.place = Some((pixel(x), pixel(y)));
                self.remainder = (0.0, 0.0);
            }
            MouseCall::MoveTo { x, y } => {
                let Some((from_x, from_y)) = self.place else {
                    return Err(MouseError::Unplaced);
                };
                let to = (pixel(x), pixel(y));
                dx = delta(to.0.saturating_sub(from_x));
                dy = delta(to.1.saturating_sub(from_y));
                self.place = Some((
                    from_x.saturating_add(dx as i64),
                    from_y.saturating_add(dy as i64),
                ));
            }
            MouseCall::Captured { dx: x, dy: y } => {
                // Android does not move its pointer under capture, and its place when the
                // capture ends is the framework's to say.
                self.place = None;
                let total = (self.remainder.0 + x, self.remainder.1 + y);
                let whole = (total.0.trunc(), total.1.trunc());
                self.remainder = (total.0 - whole.0, total.1 - whole.1);
                dx = whole.0.clamp(i32::MIN as f32, i32::MAX as f32) as i32;
                dy = whole.1.clamp(i32::MIN as f32, i32::MAX as f32) as i32;
            }
        }
        let mut events = Vec::new();
        if dx != 0 {
            events.push(InputEvent::new(EV_REL, REL_X, dx));
        }
        if dy != 0 {
            events.push(InputEvent::new(EV_REL, REL_Y, dy));
        }
        for (bit, code) in BUTTONS {
            let now = buttons & bit != 0;
            if now != (self.buttons & bit != 0) {
                events.push(InputEvent::new(EV_KEY, code, i32::from(now)));
            }
        }
        self.buttons = buttons & BUTTONS.iter().fold(0, |all, (bit, _)| all | bit);
        if wheel != 0 {
            events.push(InputEvent::new(EV_REL, REL_WHEEL_HI_RES, wheel));
            let notches = self.wheel.notches(wheel);
            if notches != 0 {
                events.push(InputEvent::new(EV_REL, REL_WHEEL, notches));
            }
        }
        if hwheel != 0 {
            events.push(InputEvent::new(EV_REL, REL_HWHEEL_HI_RES, hwheel));
            let notches = self.hwheel.notches(hwheel);
            if notches != 0 {
                events.push(InputEvent::new(EV_REL, REL_HWHEEL, notches));
            }
        }
        if !events.is_empty() {
            events.push(InputEvent::new(EV_SYN, SYN_REPORT, 0));
        }
        Ok(events)
    }

    /// The events that release every button still down, in one report; nothing when none is.
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let mut events = Vec::new();
        for (bit, code) in BUTTONS {
            if self.buttons & bit != 0 {
                events.push(InputEvent::new(EV_KEY, code, 0));
            }
        }
        self.buttons = 0;
        if !events.is_empty() {
            events.push(InputEvent::new(EV_SYN, SYN_REPORT, 0));
        }
        events
    }

    /// Forgets the pointer's place: the next move to a place waits for the framework's.
    pub fn forget_place(&mut self) {
        self.place = None;
        self.remainder = (0.0, 0.0);
    }
}

/// The guest's mouse device.
pub trait MouseDevice: Send {
    /// Reports `events` on the device, in one write.
    fn write(&mut self, events: &[InputEvent]) -> Result<(), String>;
}

/// The guest's mouse and what it has been told.
pub struct GuestMouse {
    state: Mutex<MouseState>,
}

struct MouseState {
    reports: Reports,
    device: Box<dyn MouseDevice>,
}

impl GuestMouse {
    pub fn new(device: Box<dyn MouseDevice>) -> GuestMouse {
        GuestMouse {
            state: Mutex::new(MouseState {
                reports: Reports::default(),
                device,
            }),
        }
    }

    /// One call of the agent's: `call`, the buttons down after it, and the wheels' 120ths.
    pub fn report(
        &self,
        call: MouseCall,
        buttons: i32,
        wheel: i32,
        hwheel: i32,
    ) -> Result<(), MouseError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let MouseState { reports, device } = &mut *state;
        let events = reports.events(call, buttons, wheel, hwheel)?;
        if events.is_empty() {
            return Ok(());
        }
        device.write(&events).map_err(MouseError::Device)
    }

    /// Releases every button still down, as when the host or the agent goes away. Says so when
    /// there were any.
    pub fn release_all(&self, why: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let events = state.reports.release_all();
        if events.is_empty() {
            return;
        }
        eprintln!("dsa-channeld: {why}: releasing the mouse buttons still down");
        if let Err(error) = state.device.write(&events) {
            eprintln!("dsa-channeld: the guest's mouse did not take the release: {error}");
        }
    }

    /// The agent went away: its buttons are released, and the place it gave is forgotten, since
    /// the next agent reads it anew.
    pub fn agent_gone(&self) {
        self.release_all("the agent is gone");
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reports
            .forget_place();
    }

    /// The pointer's place as the daemon knows it.
    pub fn place(&self) -> Option<(i64, i64)> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reports
            .place()
    }

    /// The buttons down.
    pub fn buttons(&self) -> i32 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reports
            .buttons()
    }
}

/// The guest's mouse through Linux's uinput.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod uinput {
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    use super::{MouseDevice, CAPABILITIES, EV_REL, NAME};
    use crate::gamepad::uinput::{
        event_bytes, ioctl, set_bit, InputId, UinputSetup, DEVICE, EVENT_SIZE, UI_DEV_CREATE,
        UI_DEV_SETUP, UI_SET_EVBIT, UI_SET_KEYBIT,
    };
    use crate::gamepad::{InputEvent, EV_KEY, EV_SYN};

    /// `UI_SET_RELBIT`: `_IOW('U', 102, int)`.
    const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;

    /// A device the system makes, not one on a bus a person plugs in: Android takes it as
    /// built in, so it belongs to the one display.
    const BUS_VIRTUAL: u16 = 0x06;

    /// The guest's mouse on uinput, destroyed when dropped (when the daemon ends).
    struct UinputMouse {
        file: File,
    }

    impl MouseDevice for UinputMouse {
        fn write(&mut self, events: &[InputEvent]) -> Result<(), String> {
            let mut bytes = Vec::with_capacity(events.len() * EVENT_SIZE);
            for event in events {
                bytes.extend_from_slice(&event_bytes(event));
            }
            self.file
                .write_all(&bytes)
                .map_err(|e| format!("writing to {DEVICE}: {e}"))
        }
    }

    /// Makes the guest's mouse on `/dev/uinput`.
    pub fn make() -> Result<Box<dyn MouseDevice>, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(DEVICE)
            .map_err(|e| format!("opening {DEVICE}: {e}"))?;
        for &(kind, code) in CAPABILITIES {
            let request = match kind {
                EV_SYN => UI_SET_EVBIT,
                EV_KEY => UI_SET_KEYBIT,
                EV_REL => UI_SET_RELBIT,
                _ => {
                    return Err(format!(
                        "the mouse declares an event type {kind:#x} it cannot set"
                    ))
                }
            };
            set_bit(&file, request, code)?;
        }
        let mut name = [0u8; 80];
        name[..NAME.len()].copy_from_slice(NAME.as_bytes());
        let mut setup = UinputSetup {
            id: InputId {
                bustype: BUS_VIRTUAL,
                vendor: 0,
                product: 0,
                version: 1,
            },
            name,
            ff_effects_max: 0,
        };
        ioctl(&file, UI_DEV_SETUP, &mut setup)?;
        ioctl(&file, UI_DEV_CREATE, std::ptr::null_mut::<u8>())?;
        Ok(Box::new(UinputMouse { file }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declares(kind: u16, code: u16) -> bool {
        CAPABILITIES.contains(&(kind, code))
    }

    #[test]
    fn fr5_the_guests_mouse_is_a_mouse_with_both_wheels_in_parts_of_a_notch() {
        // Android lists a device as a mouse (SOURCE_MOUSE) when it has BTN_MOUSE and moves
        // on both axes, and gives it AXIS_VSCROLL and AXIS_HSCROLL for the two wheels.
        for (kind, code) in [
            (EV_KEY, BTN_LEFT),
            (EV_REL, REL_X),
            (EV_REL, REL_Y),
            (EV_REL, REL_WHEEL),
            (EV_REL, REL_HWHEEL),
            (EV_REL, REL_WHEEL_HI_RES),
            (EV_REL, REL_HWHEEL_HI_RES),
        ] {
            assert!(declares(kind, code), "the mouse lacks {kind:#x}/{code:#x}");
        }
        // Each event type it uses is declared, before any code of that type.
        for kind in [EV_KEY, EV_REL] {
            let at = CAPABILITIES.iter().position(|c| *c == (EV_SYN, kind));
            let first = CAPABILITIES.iter().position(|c| c.0 == kind);
            assert!(at.is_some() && at < first, "event type {kind:#x}");
        }
        // No absolute axis and no touch: Android would take it for a touchscreen.
        assert!(CAPABILITIES.iter().all(|c| c.0 != 0x03));
        assert!(!declares(EV_KEY, 0x14a));
        // The agent finds it by this name.
        assert_eq!(NAME, "DSA mouse");
        assert!(NAME.len() < 80);
    }

    /// Records what the device was told.
    struct Recorder(std::sync::Arc<Mutex<Vec<Vec<InputEvent>>>>);

    impl MouseDevice for Recorder {
        fn write(&mut self, events: &[InputEvent]) -> Result<(), String> {
            self.0.lock().unwrap().push(events.to_vec());
            Ok(())
        }
    }

    fn rel(code: u16, value: i32) -> InputEvent {
        InputEvent::new(EV_REL, code, value)
    }

    fn key(code: u16, down: bool) -> InputEvent {
        InputEvent::new(EV_KEY, code, i32::from(down))
    }

    const SYN: InputEvent = InputEvent::new(EV_SYN, SYN_REPORT, 0);

    #[test]
    fn fr5_a_move_to_a_place_is_whole_pixels_from_the_pointers_place() {
        let mut reports = Reports::default();
        assert_eq!(
            reports.events(MouseCall::MoveTo { x: 5.0, y: 5.0 }, 0, 0, 0),
            Err(MouseError::Unplaced)
        );
        reports
            .events(MouseCall::Place { x: 100.4, y: 50.0 }, 0, 0, 0)
            .unwrap();
        assert_eq!(reports.place(), Some((100, 50)));
        let events = reports
            .events(MouseCall::MoveTo { x: 103.6, y: 48.0 }, 0, 0, 0)
            .unwrap();
        assert_eq!(events, vec![rel(REL_X, 4), rel(REL_Y, -2), SYN]);
        // Rounding never adds up: the place is kept in whole pixels.
        for _ in 0..10 {
            reports
                .events(MouseCall::MoveTo { x: 104.4, y: 48.4 }, 0, 0, 0)
                .unwrap();
        }
        assert_eq!(reports.place(), Some((104, 48)));
        // A move to where it is reports nothing.
        assert!(reports
            .events(MouseCall::MoveTo { x: 104.0, y: 48.0 }, 0, 0, 0)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn fr5_captured_motion_keeps_its_fractions_and_forgets_the_place() {
        let mut reports = Reports::default();
        reports
            .events(MouseCall::Place { x: 10.0, y: 10.0 }, 0, 0, 0)
            .unwrap();
        let first = reports
            .events(MouseCall::Captured { dx: 0.6, dy: -1.5 }, 0, 0, 0)
            .unwrap();
        assert_eq!(first, vec![rel(REL_Y, -1), SYN]);
        let second = reports
            .events(MouseCall::Captured { dx: 0.6, dy: -0.5 }, 0, 0, 0)
            .unwrap();
        assert_eq!(second, vec![rel(REL_X, 1), rel(REL_Y, -1), SYN]);
        assert_eq!(reports.place(), None);
        assert_eq!(
            reports.events(MouseCall::MoveTo { x: 1.0, y: 1.0 }, 0, 0, 0),
            Err(MouseError::Unplaced)
        );
    }

    #[test]
    fn fr5_buttons_press_and_release_as_they_change() {
        let mut reports = Reports::default();
        reports
            .events(MouseCall::Place { x: 0.0, y: 0.0 }, 0, 0, 0)
            .unwrap();
        let press = reports
            .events(MouseCall::MoveTo { x: 2.0, y: 0.0 }, 1 | 4, 0, 0)
            .unwrap();
        assert_eq!(
            press,
            vec![
                rel(REL_X, 2),
                key(BTN_LEFT, true),
                key(BTN_MIDDLE, true),
                SYN
            ]
        );
        let swap = reports
            .events(MouseCall::MoveTo { x: 2.0, y: 0.0 }, 2 | 4, 0, 0)
            .unwrap();
        assert_eq!(swap, vec![key(BTN_LEFT, false), key(BTN_RIGHT, true), SYN]);
        // Back and forward are not the device's to press.
        assert!(reports
            .events(MouseCall::MoveTo { x: 2.0, y: 0.0 }, 2 | 4 | 8 | 16, 0, 0)
            .unwrap()
            .is_empty());
        assert_eq!(
            reports.release_all(),
            vec![key(BTN_RIGHT, false), key(BTN_MIDDLE, false), SYN]
        );
        assert!(reports.release_all().is_empty());
    }

    #[test]
    fn fr5_the_wheel_turns_in_120ths_with_each_whole_notch() {
        let mut reports = Reports::default();
        let call = MouseCall::Captured { dx: 0.0, dy: 0.0 };
        assert_eq!(
            reports.events(call, 0, 60, 0).unwrap(),
            vec![rel(REL_WHEEL_HI_RES, 60), SYN]
        );
        assert_eq!(
            reports.events(call, 0, 90, 0).unwrap(),
            vec![rel(REL_WHEEL_HI_RES, 90), rel(REL_WHEEL, 1), SYN]
        );
        // A turn the other way starts a new notch.
        assert_eq!(
            reports.events(call, 0, -100, 0).unwrap(),
            vec![rel(REL_WHEEL_HI_RES, -100), SYN]
        );
        assert_eq!(
            reports.events(call, 0, -20, -240).unwrap(),
            vec![
                rel(REL_WHEEL_HI_RES, -20),
                rel(REL_WHEEL, -1),
                rel(REL_HWHEEL_HI_RES, -240),
                rel(REL_HWHEEL, -2),
                SYN
            ]
        );
    }

    #[test]
    fn fr5_the_buttons_are_released_when_the_agent_goes() {
        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        let mouse = GuestMouse::new(Box::new(Recorder(written.clone())));
        assert_eq!(
            mouse.report(MouseCall::MoveTo { x: 1.0, y: 1.0 }, 1, 0, 0),
            Err(MouseError::Unplaced)
        );
        mouse
            .report(MouseCall::Place { x: 1.0, y: 1.0 }, 0, 0, 0)
            .unwrap();
        mouse
            .report(MouseCall::MoveTo { x: 1.0, y: 1.0 }, 1, 0, 0)
            .unwrap();
        assert_eq!(mouse.buttons(), 1);
        mouse.agent_gone();
        assert_eq!(mouse.buttons(), 0);
        assert_eq!(mouse.place(), None);
        let written = written.lock().unwrap();
        assert_eq!(written.len(), 2);
        assert_eq!(written[1], vec![key(BTN_LEFT, false), SYN]);
    }

    #[test]
    fn fr5_a_call_names_one_of_three_kinds() {
        assert_eq!(
            MouseCall::from_call(0, 1.0, 2.0),
            Some(MouseCall::MoveTo { x: 1.0, y: 2.0 })
        );
        assert_eq!(
            MouseCall::from_call(1, 1.0, 2.0),
            Some(MouseCall::Place { x: 1.0, y: 2.0 })
        );
        assert_eq!(
            MouseCall::from_call(2, 1.0, 2.0),
            Some(MouseCall::Captured { dx: 1.0, dy: 2.0 })
        );
        assert_eq!(MouseCall::from_call(3, 1.0, 2.0), None);
        assert_eq!(MouseCall::from_call(0, f32::NAN, 2.0), None);
    }

    #[test]
    fn fr5_extreme_finite_coordinates_do_not_overflow() {
        let mut reports = Reports::default();
        let place = MouseCall::from_call(1, -1e20, 1e20).expect("finite place");
        let move_to = MouseCall::from_call(0, 1e20, -1e20).expect("finite move");
        assert!(reports.events(place, 0, 0, 0).unwrap().is_empty());
        assert_eq!(
            reports.events(move_to, 0, 0, 0).unwrap(),
            vec![rel(REL_X, i32::MAX), rel(REL_Y, i32::MIN), SYN]
        );
    }
}
