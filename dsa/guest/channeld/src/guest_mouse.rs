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
//! - A move to a place on the display says that place, in whole pixels, on the device's two
//!   absolute axes (`ABS_X`, `ABS_Y`). Android's input reader puts its pointer there (a patch
//!   to it, since its own mouse driver only takes relative motion), and on every press, release
//!   and turn of the wheel that follows. So nothing adds up: when the reader falls behind and
//!   the kernel drops what no longer fits the device's queue, the next report is at the right
//!   place again.
//! - A captured move is relative motion (`REL_X`, `REL_Y`) as it is, its fractions kept for the
//!   next one. Android does not move its pointer under capture.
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

use crate::gamepad::{InputEvent, ABS_X, ABS_Y, EV_ABS, EV_KEY, EV_SYN, SYN_REPORT};
use crate::key_map_touch::ABS_MT_SLOT;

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

/// The absolute axes that only make the device's queue longer ([`AXES`]).
const ABS_MT_PRESSURE: u16 = 0x3a;
const ABS_MT_DISTANCE: u16 = 0x3b;

/// The last pixel the place axes can name. The axes carry display pixels as they are, so their
/// range neither follows the display nor scales anything: it only has to hold the largest
/// display, 16384 pixels a side.
pub const LAST_PIXEL: i32 = 65_535;

/// The absolute axes, as (code, minimum, maximum).
///
/// The first two are the pointer's place. The others are never reported and only make the
/// kernel's queue for the device longer: it holds eight of the largest reports the device could
/// send, and one with a hundred contacts is large. When the queue is full the kernel drops all
/// of it, a press among the moves with them. A mouse can move a thousand times a second, three
/// events each time, so the 128 events a plain mouse gets are gone in 43 milliseconds; these
/// 8192 last 2.7 seconds. A device of one axis fewer gets half of that. Android takes a device
/// for a touchscreen by its contacts' positions, which this one does not declare.
pub const AXES: &[(u16, i32, i32)] = &[
    (ABS_X, 0, LAST_PIXEL),
    (ABS_Y, 0, LAST_PIXEL),
    // The kernel takes no more than a hundred slots.
    (ABS_MT_SLOT, 0, 99),
    (ABS_MT_PRESSURE, 0, 1),
    (ABS_MT_DISTANCE, 0, 1),
];

/// What the device declares beside its absolute axes ([`AXES`]), as (event type, code): the
/// event types first.
pub const CAPABILITIES: &[(u16, u16)] = &[
    (EV_SYN, EV_SYN),
    (EV_SYN, EV_KEY),
    (EV_SYN, EV_REL),
    (EV_SYN, EV_ABS),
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
            2 => Some(MouseCall::Captured { dx: x, dy: y }),
            _ => None,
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

/// What the device has been told: the buttons down and the wheels.
#[derive(Debug, Default)]
pub struct Reports {
    /// Captured motion's fractions not yet reported.
    remainder: (f32, f32),
    /// The buttons down, in Android's numbering.
    buttons: i32,
    wheel: Wheel,
    hwheel: Wheel,
}

/// A coordinate as a whole pixel of the display.
fn pixel(value: f32) -> i32 {
    value.round().clamp(0.0, LAST_PIXEL as f32) as i32
}

impl Reports {
    /// The buttons down, in Android's numbering.
    pub fn buttons(&self) -> i32 {
        self.buttons
    }

    /// The events for one call: `call`, then the buttons as `buttons` says, then `wheel` and
    /// `hwheel` 120ths of a notch, in one report. A move always says its place; the kernel passes
    /// on only an axis that changed, and nothing when none did.
    pub fn events(
        &mut self,
        call: MouseCall,
        buttons: i32,
        wheel: i32,
        hwheel: i32,
    ) -> Vec<InputEvent> {
        let mut events = Vec::new();
        match call {
            MouseCall::MoveTo { x, y } => {
                self.remainder = (0.0, 0.0);
                events.push(InputEvent::new(EV_ABS, ABS_X, pixel(x)));
                events.push(InputEvent::new(EV_ABS, ABS_Y, pixel(y)));
            }
            MouseCall::Captured { dx, dy } => {
                let total = (self.remainder.0 + dx, self.remainder.1 + dy);
                let whole = (total.0.trunc(), total.1.trunc());
                self.remainder = (total.0 - whole.0, total.1 - whole.1);
                for (code, value) in [(REL_X, whole.0), (REL_Y, whole.1)] {
                    let value = value.clamp(i32::MIN as f32, i32::MAX as f32) as i32;
                    if value != 0 {
                        events.push(InputEvent::new(EV_REL, code, value));
                    }
                }
            }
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
        events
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
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let MouseState { reports, device } = &mut *state;
        let events = reports.events(call, buttons, wheel, hwheel);
        if events.is_empty() {
            return Ok(());
        }
        device.write(&events)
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

    use super::{MouseDevice, AXES, CAPABILITIES, EV_REL, NAME};
    use crate::gamepad::uinput::{
        event_bytes, ioctl, set_bit, InputAbsinfo, InputId, UinputAbsSetup, UinputSetup, DEVICE,
        EVENT_SIZE, UI_ABS_SETUP, UI_DEV_CREATE, UI_DEV_SETUP, UI_SET_ABSBIT, UI_SET_EVBIT,
        UI_SET_KEYBIT,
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
        for &(code, _, _) in AXES {
            set_bit(&file, UI_SET_ABSBIT, code)?;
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
        for &(code, minimum, maximum) in AXES {
            let mut axis = UinputAbsSetup {
                code,
                absinfo: InputAbsinfo {
                    value: 0,
                    minimum,
                    maximum,
                    fuzz: 0,
                    flat: 0,
                    resolution: 0,
                },
            };
            // The image's check tells a daemon that says places from an older one by this text.
            ioctl(&file, UI_ABS_SETUP, &mut axis)
                .map_err(|e| format!("the mouse's place axes: {e}"))?;
        }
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

    fn axis(code: u16) -> Option<(i32, i32)> {
        AXES.iter()
            .find(|a| a.0 == code)
            .map(|&(_, minimum, maximum)| (minimum, maximum))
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
        assert!(declares(EV_SYN, EV_ABS));
        // Neither the positions of contacts nor a touch: Android would take it for a
        // touchscreen (or, with the touch and ABS_X and ABS_Y, for an old one).
        assert_eq!(axis(0x35), None);
        assert_eq!(axis(0x36), None);
        assert!(!declares(EV_KEY, 0x14a));
        // Nor a stylus' pressure, nor a gamepad's or a joystick's button.
        assert_eq!(axis(0x18), None);
        assert!(CAPABILITIES
            .iter()
            .all(|c| c.0 != EV_KEY || (0x110..0x118).contains(&c.1)));
        // The agent and Android's input reader find it by this name.
        assert_eq!(NAME, "DSA mouse");
        assert!(NAME.len() < 80);
    }

    #[test]
    fn fr5_the_place_axes_name_every_pixel_of_the_largest_display() {
        for code in [ABS_X, ABS_Y] {
            let (minimum, maximum) = axis(code).unwrap();
            assert_eq!(minimum, 0);
            assert!(maximum >= 16_383);
        }
        let mut reports = Reports::default();
        for at in [0, 1, 1919, 8191, 16_382, 16_383] {
            let events = reports.events(
                MouseCall::MoveTo {
                    x: at as f32,
                    y: (16_383 - at) as f32,
                },
                0,
                0,
                0,
            );
            assert_eq!(
                events,
                vec![place(ABS_X, at), place(ABS_Y, 16_383 - at), SYN]
            );
        }
    }

    /// The events the kernel's evdev keeps for one reader of a device with these axes and
    /// `relative` relative ones, as `input_estimate_events_per_packet` and
    /// `evdev_compute_buffer_size` count them. Declaring `ABS_MT_SLOT` makes the kernel add
    /// `ABS_MT_TRACKING_ID` itself.
    fn queue(axes: &[(u16, i32, i32)], relative: usize) -> usize {
        let slots = axes
            .iter()
            .find(|a| a.0 == ABS_MT_SLOT)
            .map_or(0, |a| a.2 as usize + 1);
        let contact = |code: u16| (ABS_MT_SLOT..=0x3d).contains(&code);
        let mut events = slots + 1 + relative + 7;
        for &(code, _, _) in axes {
            events += if contact(code) { slots } else { 1 };
        }
        if slots > 0 {
            events += slots;
        }
        (events * 8).max(64).next_power_of_two()
    }

    #[test]
    fn fr5_the_mouses_queue_holds_over_two_seconds_of_the_fastest_mouse() {
        let relative = CAPABILITIES.iter().filter(|c| c.0 == EV_REL).count();
        assert_eq!(queue(&[], relative), 128, "a plain mouse");
        let held = queue(AXES, relative);
        assert_eq!(held, 8192);
        // Two axes and the end of the report, a thousand times a second.
        assert!(held / 3 > 2_000);
        // The kernel refuses more than a hundred slots.
        assert!(axis(ABS_MT_SLOT).unwrap().1 <= 99);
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

    fn place(code: u16, value: i32) -> InputEvent {
        InputEvent::new(EV_ABS, code, value)
    }

    fn key(code: u16, down: bool) -> InputEvent {
        InputEvent::new(EV_KEY, code, i32::from(down))
    }

    const SYN: InputEvent = InputEvent::new(EV_SYN, SYN_REPORT, 0);

    #[test]
    fn fr5_a_move_says_its_place_in_whole_pixels() {
        let mut reports = Reports::default();
        // The first move needs no place to start from, and no later one depends on it.
        for (x, y, at) in [
            (103.6, 48.0, (104, 48)),
            (104.4, 48.4, (104, 48)),
            (-3.0, 1e9, (0, LAST_PIXEL)),
        ] {
            assert_eq!(
                reports.events(MouseCall::MoveTo { x, y }, 0, 0, 0),
                vec![place(ABS_X, at.0), place(ABS_Y, at.1), SYN]
            );
        }
    }

    #[test]
    fn fr5_captured_motion_is_relative_and_keeps_its_fractions() {
        let mut reports = Reports::default();
        let first = reports.events(MouseCall::Captured { dx: 0.6, dy: -1.5 }, 0, 0, 0);
        assert_eq!(first, vec![rel(REL_Y, -1), SYN]);
        let second = reports.events(MouseCall::Captured { dx: 0.6, dy: -0.5 }, 0, 0, 0);
        assert_eq!(second, vec![rel(REL_X, 1), rel(REL_Y, -1), SYN]);
        // A captured move that moves nothing reports nothing.
        assert!(reports
            .events(MouseCall::Captured { dx: 0.0, dy: 0.0 }, 0, 0, 0)
            .is_empty());
        // The capture ends, and a move to a place says it at once.
        assert_eq!(
            reports.events(MouseCall::MoveTo { x: 1.0, y: 2.0 }, 0, 0, 0),
            vec![place(ABS_X, 1), place(ABS_Y, 2), SYN]
        );
    }

    #[test]
    fn fr5_buttons_press_and_release_as_they_change() {
        let mut reports = Reports::default();
        let at = MouseCall::MoveTo { x: 2.0, y: 0.0 };
        let placed = [place(ABS_X, 2), place(ABS_Y, 0)];
        let press = reports.events(at, 1 | 4, 0, 0);
        assert_eq!(press[..2], placed);
        assert_eq!(
            press[2..],
            [key(BTN_LEFT, true), key(BTN_MIDDLE, true), SYN]
        );
        let swap = reports.events(at, 2 | 4, 0, 0);
        assert_eq!(swap[..2], placed);
        assert_eq!(swap[2..], [key(BTN_LEFT, false), key(BTN_RIGHT, true), SYN]);
        // Back and forward are not the device's to press.
        assert_eq!(reports.events(at, 2 | 4 | 8 | 16, 0, 0)[2..], [SYN]);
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
            reports.events(call, 0, 60, 0),
            vec![rel(REL_WHEEL_HI_RES, 60), SYN]
        );
        assert_eq!(
            reports.events(call, 0, 90, 0),
            vec![rel(REL_WHEEL_HI_RES, 90), rel(REL_WHEEL, 1), SYN]
        );
        // A turn the other way starts a new notch.
        assert_eq!(
            reports.events(call, 0, -100, 0),
            vec![rel(REL_WHEEL_HI_RES, -100), SYN]
        );
        assert_eq!(
            reports.events(call, 0, -20, -240),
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
    fn fr5_the_wheel_comes_from_a_mouse_device_in_fractions_of_a_notch() {
        // What Android makes of the wheel: a mouse's scroll, REL_WHEEL_HI_RES over 120. The
        // whole notches on REL_WHEEL are not added, since the device has the finer axis.
        let mut reports = Reports::default();
        for (turned, notches) in [(120, 1.0), (-120, -1.0), (60, 0.5), (15, 0.125)] {
            let events = reports.events(MouseCall::MoveTo { x: 9.0, y: 9.0 }, 0, turned, 0);
            let scroll: f32 = events
                .iter()
                .filter(|e| e.kind == EV_REL && e.code == REL_WHEEL_HI_RES)
                .map(|e| e.value as f32 / NOTCH as f32)
                .sum();
            assert_eq!(scroll, notches);
        }
        assert!(declares(EV_KEY, BTN_LEFT) && declares(EV_REL, REL_WHEEL_HI_RES));
    }

    /// The kernel's side of the device and Android's input reader, as far as an overrun needs
    /// them. evdev keeps the state of every axis and key, passes on only what changed, and
    /// when the reader's queue is full keeps `SYN_DROPPED` and the newest event alone. The
    /// reader then drops events up to the next `SYN_REPORT`, takes the state from the kernel,
    /// cancels what was pressed, and goes on.
    struct Android {
        room: usize,
        queue: Vec<InputEvent>,
        kernel: std::collections::HashMap<(u16, u16), i32>,
        reader: std::collections::HashMap<(u16, u16), i32>,
        dropping: bool,
        overruns: usize,
        /// The left button as the apps were last told, and what they were told: where the
        /// button went down and up, and that a press was cancelled.
        down: bool,
        told: Vec<(&'static str, i32, i32)>,
    }

    const SYN_DROPPED: u16 = 3;

    impl Android {
        fn new(room: usize) -> Android {
            Android {
                room,
                queue: Vec::new(),
                kernel: Default::default(),
                reader: Default::default(),
                dropping: false,
                overruns: 0,
                down: false,
                told: Vec::new(),
            }
        }

        fn take(&mut self, events: Vec<InputEvent>) {
            let mut changed = false;
            for event in events {
                let kept = event.kind == EV_ABS || event.kind == EV_KEY;
                if kept
                    && self.kernel.insert((event.kind, event.code), event.value)
                        == Some(event.value)
                {
                    continue;
                }
                if event.kind == EV_SYN && !changed {
                    continue;
                }
                changed = true;
                self.queue.push(event);
                if self.queue.len() == self.room {
                    self.queue = vec![InputEvent::new(EV_SYN, SYN_DROPPED, 0), event];
                }
            }
        }

        fn read(&mut self) {
            for event in std::mem::take(&mut self.queue) {
                match (event.kind, event.code) {
                    (EV_SYN, SYN_DROPPED) => {
                        self.dropping = true;
                        self.overruns += 1;
                    }
                    (EV_SYN, _) if self.dropping => {
                        self.dropping = false;
                        self.reader = self.kernel.clone();
                        if std::mem::take(&mut self.down) {
                            self.told.push(("cancel", 0, 0));
                        }
                    }
                    (EV_SYN, _) => {
                        let now = self.value(EV_KEY, BTN_LEFT) != 0;
                        if now != self.down {
                            self.down = now;
                            let what = if now { "down" } else { "up" };
                            self.told.push((
                                what,
                                self.value(EV_ABS, ABS_X),
                                self.value(EV_ABS, ABS_Y),
                            ));
                        }
                    }
                    _ if self.dropping => {}
                    (kind, code) => {
                        self.reader.insert((kind, code), event.value);
                    }
                }
            }
        }

        fn value(&self, kind: u16, code: u16) -> i32 {
            self.reader.get(&(kind, code)).copied().unwrap_or(0)
        }
    }

    fn at(x: i32, y: i32) -> MouseCall {
        MouseCall::MoveTo {
            x: x as f32,
            y: y as f32,
        }
    }

    /// Enough moves to fill `android`'s queue at least once while nobody reads it.
    fn overrun(android: &mut Android, reports: &mut Reports, buttons: i32) {
        for step in 0..android.room as i32 {
            android.take(reports.events(at(100 + step % 700, 100 + step % 500), buttons, 0, 0));
        }
    }

    #[test]
    fn fr5_a_press_after_an_overrun_lands_where_the_host_pressed() {
        let mut android = Android::new(128);
        let mut reports = Reports::default();
        android.take(reports.events(at(10, 10), 0, 0, 0));
        android.read();
        overrun(&mut android, &mut reports, 0);
        android.read();
        assert!(android.overruns > 0);
        // The press comes at the place the last move already said: the kernel passes on the
        // button alone, and the reader has the place from the kernel.
        let last = 127;
        android.take(reports.events(at(100 + last, 100 + last), 0, 0, 0));
        android.take(reports.events(at(100 + last, 100 + last), 1, 0, 0));
        android.take(reports.events(at(100 + last, 100 + last), 0, 0, 0));
        android.read();
        assert_eq!(android.told, vec![("down", 227, 227), ("up", 227, 227)]);
    }

    #[test]
    fn fr5_an_overrun_leaves_no_button_held_and_no_half_click() {
        // The release is lost: the press is cancelled, and the button is up.
        let mut android = Android::new(128);
        let mut reports = Reports::default();
        android.take(reports.events(at(10, 10), 1, 0, 0));
        android.read();
        android.take(reports.events(at(10, 10), 0, 0, 0));
        overrun(&mut android, &mut reports, 0);
        android.read();
        android.take(reports.events(at(50, 60), 0, 0, 0));
        android.read();
        assert_eq!(android.told, vec![("down", 10, 10), ("cancel", 0, 0)]);
        assert!(!android.down);

        // The press is lost and the button is still held: it goes down with the next report,
        // where the pointer is then, and its release is a whole click.
        let mut android = Android::new(128);
        let mut reports = Reports::default();
        android.take(reports.events(at(10, 10), 1, 0, 0));
        overrun(&mut android, &mut reports, 1);
        android.take(reports.events(at(50, 60), 1, 0, 0));
        android.take(reports.events(at(50, 60), 0, 0, 0));
        android.read();
        assert_eq!(android.told.len(), 2);
        assert_eq!(android.told[0].0, "down");
        assert_ne!(android.told[0], ("down", 10, 10));
        assert_eq!(android.told[1], ("up", 50, 60));

        // Both are lost: no click, and nothing held.
        let mut android = Android::new(128);
        let mut reports = Reports::default();
        android.take(reports.events(at(10, 10), 1, 0, 0));
        android.take(reports.events(at(10, 10), 0, 0, 0));
        overrun(&mut android, &mut reports, 0);
        android.read();
        android.take(reports.events(at(50, 60), 0, 0, 0));
        android.read();
        assert!(android.told.is_empty() && !android.down);
    }

    #[test]
    fn fr5_a_click_during_two_seconds_the_reader_stands_still_is_kept() {
        let mut reports = Reports::default();
        let relative = CAPABILITIES.iter().filter(|c| c.0 == EV_REL).count();
        let mut android = Android::new(queue(AXES, relative));
        for step in 0..1_000 {
            android.take(reports.events(at(step, 1_000 - step), 0, 0, 0));
        }
        android.take(reports.events(at(321, 123), 1, 0, 0));
        android.take(reports.events(at(321, 123), 0, 0, 0));
        for step in 0..1_000 {
            android.take(reports.events(at(step, 1_000 - step), 0, 0, 0));
        }
        android.read();
        assert_eq!(android.overruns, 0);
        assert_eq!(android.told, vec![("down", 321, 123), ("up", 321, 123)]);
    }

    #[test]
    fn fr5_the_buttons_are_released_when_the_agent_goes() {
        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        let mouse = GuestMouse::new(Box::new(Recorder(written.clone())));
        mouse
            .report(MouseCall::MoveTo { x: 1.0, y: 1.0 }, 1, 0, 0)
            .unwrap();
        assert_eq!(mouse.buttons(), 1);
        mouse.release_all("the agent is gone");
        assert_eq!(mouse.buttons(), 0);
        let written = written.lock().unwrap();
        assert_eq!(written.len(), 2);
        assert_eq!(written[1], vec![key(BTN_LEFT, false), SYN]);
    }

    #[test]
    fn fr5_a_call_names_one_of_two_kinds() {
        assert_eq!(
            MouseCall::from_call(0, 1.0, 2.0),
            Some(MouseCall::MoveTo { x: 1.0, y: 2.0 })
        );
        assert_eq!(
            MouseCall::from_call(2, 1.0, 2.0),
            Some(MouseCall::Captured { dx: 1.0, dy: 2.0 })
        );
        assert_eq!(MouseCall::from_call(1, 1.0, 2.0), None);
        assert_eq!(MouseCall::from_call(3, 1.0, 2.0), None);
        assert_eq!(MouseCall::from_call(0, f32::NAN, 2.0), None);
    }
}
