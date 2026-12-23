//! Keyboard to touch mapping: a user's map, for one app, of keyboard keys and mouse buttons to
//! touches at points of the app's window, for games that only take touch.
//!
//! A map holds controls of seven kinds ([`ControlKind`]): a tap, a touch held while the key is
//! down, a virtual joystick that four keys (or a controller's stick) move around a centre, a
//! swipe, a tap repeated while the key is down, a mouse view, which turns the mouse's own
//! motion into a drag of a touch inside its area while a shortcut has it on, and a macro, which
//! plays a sequence of keys and taps with delays between them. Any of several keys, a mouse
//! button (the wheel's turns included) and controller buttons may work one control.
//!
//! An app keeps several named maps, its profiles ([`KeyProfile`]); one of them is current and
//! is the one [`KeyMap::controls`] holds. [`Preset`] makes a profile for a kind of game. Every position and size is a fraction of the
//! window's client area, so a control touches the same place of the window whatever its size
//! or its monitor's scale.
//!
//! The service keeps the maps beside the user's other game settings
//! (the subsystem's game settings); the settings apps turn a map on or off, export and import
//! it, and the window that shows the app edits it on the game itself. While a map is on, the
//! window hands each key and mouse button to a [`TouchMapper`], which says whether the key is
//! the map's (and so never reaches the app as a key) and which touches to send instead. While a
//! text field of the game has the focus, the mapper takes no key, so the user can type.
//!
//! Nothing here names a host operating system API.

use std::time::{Duration, Instant};

use dsx_protocol::host_api::types;
use serde::{Deserialize, Serialize};

use dsx_hal::gamepads::{GamepadDetails, GamepadInfo, GamepadState};

use crate::guest_model::GuestModel;
use crate::keys::keycode;

/// The most controls one map holds.
pub const MAX_CONTROLS: usize = 64;

/// The most apps the user keeps a map for.
pub const MAX_MAPS: usize = 500;

/// The smallest and largest radius of a control, as a fraction of the window's smaller side.
pub const MIN_RADIUS: f32 = 0.02;
pub const MAX_RADIUS: f32 = 0.5;

/// The radius a new control gets.
pub const DEFAULT_RADIUS: f32 = 0.05;

/// The radius a new joystick gets.
pub const DEFAULT_JOYSTICK_RADIUS: f32 = 0.12;

/// The shortest and longest time between a repeat control's taps.
pub const MIN_INTERVAL_MS: u32 = 20;
pub const MAX_INTERVAL_MS: u32 = 10_000;

/// The time a new repeat control waits between taps.
pub const DEFAULT_INTERVAL_MS: u32 = 100;

/// The radius a new mouse view gets: a large part of the window, so the drag seldom reaches
/// its edge and presses again.
pub const DEFAULT_VIEW_RADIUS: f32 = 0.3;

/// The fewest and most touch pixels a mouse view moves its touch for each count of the mouse's
/// own motion.
pub const MIN_SENSITIVITY: f32 = 0.1;
pub const MAX_SENSITIVITY: f32 = 10.0;

/// The sensitivity a new mouse view gets: one touch pixel for each count, about as far as the
/// pointer itself goes at the system's middle speed without acceleration.
pub const DEFAULT_SENSITIVITY: f32 = 1.0;

/// The most times one report of the mouse's motion lifts a mouse view's touch at its edge and
/// presses it again at its centre. A report moves a few counts; the rest of a larger one is
/// dropped rather than sent as a burst of presses.
const MAX_VIEW_WRAPS: usize = 4;

/// How long a swipe takes from its point to its end.
pub const SWIPE_TIME: Duration = Duration::from_millis(150);

/// How many moves a swipe makes on its way.
const SWIPE_STEPS: u32 = 6;

/// The pointer ID of a map's first control. The window's own fingers have the host's pointer
/// IDs, which stay far below this, and the guest gives every finger of the one touch its own
/// slot whatever its ID, so a mapped touch and a real finger never take each other's place.
pub const FIRST_POINTER_ID: u32 = 0x4b4d_0000;

/// The mouse buttons a control may take, as the bits of a pointer event's buttons: primary,
/// secondary, middle, back and forward. The primary (left) button works its control only while
/// the mouse view is on, when a shooting game fires with it; otherwise it stays the user's own
/// click on the game ([`TouchMapper::mouse`]).
pub const MOUSE_BUTTONS: [u32; 7] = [LEFT_BUTTON, 2, 4, 8, 16, WHEEL_UP, WHEEL_DOWN];

/// The wheel turned up, as a control's mouse button: each turn taps its control once (a hold
/// or a repeat taps too, since a turn has no release).
pub const WHEEL_UP: u32 = 256;

/// The wheel turned down, as a control's mouse button.
pub const WHEEL_DOWN: u32 = 512;

/// The most keys one control takes, but for a joystick, which takes exactly four.
pub const MAX_KEYS: usize = 4;

/// The most steps one macro plays.
pub const MAX_MACRO_STEPS: usize = 64;

/// The longest delay before one step of a macro.
pub const MAX_MACRO_DELAY_MS: u32 = 10_000;

/// The delay a new step of a macro gets.
pub const DEFAULT_MACRO_DELAY_MS: u32 = 100;

/// A controller stick a joystick or mouse view takes ([`KeyControl::pad_stick`]).
pub const PAD_STICK_NONE: u32 = 0;
pub const PAD_STICK_LEFT: u32 = 1;
pub const PAD_STICK_RIGHT: u32 = 2;

/// How far a stick must lean, of its whole reach, before it moves its control: a stick at rest
/// seldom reads exactly zero.
pub const PAD_DEAD_ZONE: f32 = 0.25;

/// How often a mouse view moves its touch while a controller's stick leans: the stick says how
/// fast the view turns, so the touch moves on as time passes, at about a display's frame rate.
pub const PAD_VIEW_STEP: Duration = Duration::from_millis(16);

/// How many touch pixels a fully leaned stick moves a mouse view's touch at each step, at a
/// sensitivity of 1.
pub const PAD_VIEW_SPEED: f32 = 12.0;

/// The most profiles one app keeps.
pub const MAX_PROFILES: usize = 16;

/// The longest profile name, in characters.
pub const MAX_PROFILE_NAME: usize = 40;

/// The name of the profile of a map made before profiles, whose name is empty.
pub const DEFAULT_PROFILE: &str = "Default";

/// The primary (left) mouse button, as its bit in a pointer event's buttons.
pub const LEFT_BUTTON: u32 = 1;

/// What a control does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ControlKind {
    /// The key touches the point once.
    Tap,
    /// The key holds a touch at the point for as long as it is down.
    Hold,
    /// Four keys (up, left, down, right) move a touch around the centre as far as the radius.
    Joystick,
    /// The key swipes from the point by its direction, and lifts.
    Swipe,
    /// The key taps the point again and again for as long as it is down.
    Repeat,
    /// While its shortcut has it on, the mouse's own motion drags a touch inside the circle of
    /// the radius around the point: pressed at the centre, moved by the motion times the
    /// sensitivity, lifted at the circle's edge and pressed at the centre again. It takes no
    /// key or mouse button, and a map holds at most one.
    MouseView,
    /// The key plays the control's steps in order, each after its delay: a key step sends the
    /// key to the app, a touch step taps its point. Pressed again while it plays, it starts
    /// over.
    Macro,
    /// A mouse view that fires too: while the view is on, the mouse's motion drags its area as a
    /// mouse view does, and its keys or mouse button tap the fire button at its point moved by
    /// (`dx`, `dy`). A map holds one mouse view or aim and fire at most.
    Fire,
    /// The key puts a touch on the skill button; while it is down the touch moves from the
    /// button toward the pointer, as far as the radius, and the release lifts it there.
    Skill,
    /// The wheel turned up, or the first key, pinches out at the point with two touches; the
    /// wheel turned down, or the second key, pinches in. In [`SCROLL_DRAG`] mode one touch drags
    /// down or up instead.
    Scroll,
    /// The first key tilts the device to the left, the second to the right: the
    /// accelerometer's reading turns while the key is down when the app reads the
    /// accelerometer ([`dsx_hal::sensors::tilt`]), and otherwise a touch at the point drags that
    /// way as far as the radius.
    Tilt,
    /// Holding the key opens a wheel of four options around the point, the radius away (up,
    /// left, down, right); the pointer's direction from the point picks one, and the release
    /// taps it.
    Wheel,
}

/// How a joystick works ([`KeyControl::mode`]): its touch starts at its point.
pub const JOYSTICK_FIXED: u32 = 0;
/// A joystick that starts where the pointer is, when that is inside its circle.
pub const JOYSTICK_FLOATING: u32 = 1;
/// A joystick that moves in eight directions only.
pub const JOYSTICK_EIGHT_WAY: u32 = 2;
/// How a scroll control works ([`KeyControl::mode`]): two touches pinch.
pub const SCROLL_PINCH: u32 = 0;
/// One touch drags.
pub const SCROLL_DRAG: u32 = 1;

/// How far a tilt turns the accelerometer's reading, in radians (about 30 degrees).
pub const TILT_ANGLE: f32 = 0.52;

impl ControlKind {
    pub const ALL: [ControlKind; 12] = [
        ControlKind::Tap,
        ControlKind::Hold,
        ControlKind::Joystick,
        ControlKind::Swipe,
        ControlKind::Repeat,
        ControlKind::MouseView,
        ControlKind::Macro,
        ControlKind::Fire,
        ControlKind::Skill,
        ControlKind::Scroll,
        ControlKind::Tilt,
        ControlKind::Wheel,
    ];

    /// Whether a control of this kind takes one key each way (a scroll, a tilt).
    pub fn is_two_keyed(self) -> bool {
        matches!(self, ControlKind::Scroll | ControlKind::Tilt)
    }

    /// Whether the mouse's motion drags this control's area while the view is on: a mouse
    /// view, or an aim and fire.
    pub fn is_view(self) -> bool {
        matches!(self, ControlKind::MouseView | ControlKind::Fire)
    }

    /// The modes a control of this kind works in ([`KeyControl::mode`]): one for most.
    pub fn modes(self) -> u32 {
        match self {
            ControlKind::Joystick => 3,
            ControlKind::Scroll => 2,
            _ => 1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ControlKind::Tap => "tap",
            ControlKind::Hold => "hold",
            ControlKind::Joystick => "joystick",
            ControlKind::Swipe => "swipe",
            ControlKind::Repeat => "repeat",
            ControlKind::MouseView => "mouse-view",
            ControlKind::Macro => "macro",
            ControlKind::Fire => "fire",
            ControlKind::Skill => "skill",
            ControlKind::Scroll => "scroll",
            ControlKind::Tilt => "tilt",
            ControlKind::Wheel => "wheel",
        }
    }

    fn from_wire(kind: i32) -> Option<ControlKind> {
        match types::KeyControlKind::try_from(kind).ok()? {
            types::KeyControlKind::Unspecified => None,
            types::KeyControlKind::Tap => Some(ControlKind::Tap),
            types::KeyControlKind::Hold => Some(ControlKind::Hold),
            types::KeyControlKind::Joystick => Some(ControlKind::Joystick),
            types::KeyControlKind::Swipe => Some(ControlKind::Swipe),
            types::KeyControlKind::Repeat => Some(ControlKind::Repeat),
            types::KeyControlKind::MouseView => Some(ControlKind::MouseView),
            types::KeyControlKind::Macro => Some(ControlKind::Macro),
            types::KeyControlKind::Fire => Some(ControlKind::Fire),
            types::KeyControlKind::Skill => Some(ControlKind::Skill),
            types::KeyControlKind::Scroll => Some(ControlKind::Scroll),
            types::KeyControlKind::Tilt => Some(ControlKind::Tilt),
            types::KeyControlKind::Wheel => Some(ControlKind::Wheel),
        }
    }

    fn to_wire(self) -> i32 {
        (match self {
            ControlKind::Tap => types::KeyControlKind::Tap,
            ControlKind::Hold => types::KeyControlKind::Hold,
            ControlKind::Joystick => types::KeyControlKind::Joystick,
            ControlKind::Swipe => types::KeyControlKind::Swipe,
            ControlKind::Repeat => types::KeyControlKind::Repeat,
            ControlKind::MouseView => types::KeyControlKind::MouseView,
            ControlKind::Macro => types::KeyControlKind::Macro,
            ControlKind::Fire => types::KeyControlKind::Fire,
            ControlKind::Skill => types::KeyControlKind::Skill,
            ControlKind::Scroll => types::KeyControlKind::Scroll,
            ControlKind::Tilt => types::KeyControlKind::Tilt,
            ControlKind::Wheel => types::KeyControlKind::Wheel,
        }) as i32
    }
}

/// What works a control: a key, named by the guest's key code, a mouse button, named by its
/// bit ([`MOUSE_BUTTONS`]), or a controller's button, named by its bit of
/// [`dsx_hal::gamepads::GamepadState::buttons`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Trigger {
    Key(u32),
    Mouse(u32),
    Pad(u32),
}

/// One step of a macro: after `delay_ms` from the step before (or from the press, for the
/// first), a key press and release of `key` (a guest key code), or, when `key` is 0, a tap at
/// (`x`, `y`), fractions of the window's client area.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MacroStep {
    #[serde(default)]
    pub key: u32,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub delay_ms: u32,
}

impl MacroStep {
    /// A step that taps (`x`, `y`) after `delay_ms`.
    pub fn touch(x: f32, y: f32, delay_ms: u32) -> MacroStep {
        MacroStep {
            key: 0,
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            delay_ms: delay_ms.min(MAX_MACRO_DELAY_MS),
        }
    }

    /// A step that presses and releases `key` after `delay_ms`.
    pub fn key(key: u32, delay_ms: u32) -> MacroStep {
        MacroStep {
            key,
            x: 0.0,
            y: 0.0,
            delay_ms: delay_ms.min(MAX_MACRO_DELAY_MS),
        }
    }

    fn checked(&self) -> Result<(), String> {
        if self.delay_ms > MAX_MACRO_DELAY_MS {
            return Err(format!(
                "a macro step waits {} ms; a step waits {MAX_MACRO_DELAY_MS} ms at most",
                self.delay_ms
            ));
        }
        if self.key > keycode::MAX {
            return Err(format!("a macro step's {} is not a key code", self.key));
        }
        let unit = |value: f32| value.is_finite() && (0.0..=1.0).contains(&value);
        if self.key == 0 && (!unit(self.x) || !unit(self.y)) {
            return Err(format!(
                "a macro step taps ({}, {}), outside the window",
                self.x, self.y
            ));
        }
        Ok(())
    }

    fn from_wire(step: &types::MacroStep) -> MacroStep {
        MacroStep {
            key: step.key_code,
            x: step.x,
            y: step.y,
            delay_ms: step.delay_ms,
        }
    }

    fn to_wire(self) -> types::MacroStep {
        types::MacroStep {
            key_code: self.key,
            x: self.x,
            y: self.y,
            delay_ms: self.delay_ms,
        }
    }
}

/// One control of a map. Positions and sizes are fractions of the window's client area: `x`
/// and `dx` of its width, `y` and `dy` of its height, `radius` of its smaller side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyControl {
    pub kind: ControlKind,
    /// The keys: one, or none while the control is worked by a mouse button or has no key yet;
    /// a joystick's four in the order up, left, down, right.
    #[serde(default)]
    pub keys: Vec<u32>,
    /// A mouse button in place of a key; 0 for none.
    #[serde(default)]
    pub mouse_button: u32,
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    /// A swipe's direction and distance.
    #[serde(default)]
    pub dx: f32,
    #[serde(default)]
    pub dy: f32,
    /// A repeat's time between taps, in milliseconds.
    #[serde(default)]
    pub interval_ms: u32,
    /// A mouse view's touch pixels for each count of the mouse's own motion; 0 for the other
    /// kinds.
    #[serde(default)]
    pub sensitivity: f32,
    /// Controller buttons that work the control too, one bit each of
    /// [`dsx_hal::gamepads::GamepadState::buttons`]. A joystick and a mouse view take a stick
    /// instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pad_buttons: Vec<u32>,
    /// A joystick's or mouse view's controller stick ([`PAD_STICK_LEFT`], [`PAD_STICK_RIGHT`]),
    /// or [`PAD_STICK_NONE`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pad_stick: u32,
    /// A macro's steps; empty for the other kinds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<MacroStep>,
    /// Whether the user placed the control themselves: moved or sized it, or added it where
    /// it is. A design that arranges controls its own way leaves such a control where it is.
    #[serde(default, skip_serializing_if = "is_false")]
    pub placed: bool,
    /// How a joystick works ([`JOYSTICK_FIXED`], [`JOYSTICK_FLOATING`],
    /// [`JOYSTICK_EIGHT_WAY`]) or a scroll ([`SCROLL_PINCH`], [`SCROLL_DRAG`]); 0 for the other
    /// kinds.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub mode: u32,
    /// The name the user gave it, shown in its caption and the editor; empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// How opaque it is drawn while playing, in percent ([`MIN_OPACITY`] to 100); 0 for fully.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub opacity: u32,
    /// Its hint is not drawn while playing; it still works.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hint_hidden: bool,
}

/// The faintest a control may be drawn while playing, in percent.
pub const MIN_OPACITY: u32 = 20;

/// The longest name a control may have, in characters.
pub const MAX_NAME: usize = 32;

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl Default for KeyControl {
    /// A tap at the window's top left with no key: what a struct literal fills in from.
    fn default() -> KeyControl {
        KeyControl::new(ControlKind::Tap, 0.0, 0.0)
    }
}

impl KeyControl {
    /// A new control of `kind` at (`x`, `y`) with no key yet, but for a joystick, which starts
    /// on W, A, S and D, and a swipe, which starts upward. A mouse view takes no key; it starts
    /// large, at the middle sensitivity.
    pub fn new(kind: ControlKind, x: f32, y: f32) -> KeyControl {
        KeyControl {
            kind,
            keys: if kind == ControlKind::Joystick {
                WASD.to_vec()
            } else {
                Vec::new()
            },
            mouse_button: 0,
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            radius: match kind {
                ControlKind::Joystick | ControlKind::Skill | ControlKind::Wheel => {
                    DEFAULT_JOYSTICK_RADIUS
                }
                ControlKind::MouseView | ControlKind::Fire => DEFAULT_VIEW_RADIUS,
                _ => DEFAULT_RADIUS,
            },
            // An aim and fire's fire button sits right of and below the middle of its area.
            dx: if kind == ControlKind::Fire { 0.15 } else { 0.0 },
            dy: match kind {
                ControlKind::Swipe => -0.2,
                ControlKind::Fire => 0.15,
                _ => 0.0,
            },
            interval_ms: if kind == ControlKind::Repeat {
                DEFAULT_INTERVAL_MS
            } else {
                0
            },
            sensitivity: if kind.is_view() {
                DEFAULT_SENSITIVITY
            } else {
                0.0
            },
            pad_buttons: Vec::new(),
            pad_stick: PAD_STICK_NONE,
            // A new macro taps its own point at once, so it does something before the user
            // adds steps.
            steps: if kind == ControlKind::Macro {
                vec![MacroStep::touch(x, y, 0)]
            } else {
                Vec::new()
            },
            placed: false,
            mode: 0,
            name: String::new(),
            opacity: 0,
            hint_hidden: false,
        }
    }

    /// What works this control: its keys, its mouse button and its controller buttons.
    pub fn triggers(&self) -> Vec<Trigger> {
        let mut triggers: Vec<Trigger> = self.keys.iter().map(|key| Trigger::Key(*key)).collect();
        if self.mouse_button != 0 {
            triggers.push(Trigger::Mouse(self.mouse_button));
        }
        triggers.extend(self.pad_buttons.iter().map(|bit| Trigger::Pad(*bit)));
        triggers
    }

    /// Whether the control does anything: it has a key, a mouse button or a controller button
    /// or stick, or it is a mouse view, which its shortcut works and which takes none.
    pub fn is_assigned(&self) -> bool {
        self.kind.is_view()
            || !self.triggers().is_empty()
            || (self.kind == ControlKind::Joystick && self.pad_stick != PAD_STICK_NONE)
    }

    /// Whether `trigger` works this control.
    pub fn takes(&self, trigger: Trigger) -> bool {
        match trigger {
            Trigger::Key(key) => self.keys.contains(&key),
            // A scroll that takes the wheel takes it both ways.
            Trigger::Mouse(button)
                if self.kind == ControlKind::Scroll
                    && [WHEEL_UP, WHEEL_DOWN].contains(&self.mouse_button) =>
            {
                [WHEEL_UP, WHEEL_DOWN].contains(&button)
            }
            Trigger::Mouse(button) => self.mouse_button == button,
            Trigger::Pad(bit) => self.pad_buttons.contains(&bit),
        }
    }

    fn checked(&self) -> Result<(), String> {
        if self.name.chars().count() > MAX_NAME {
            return Err(format!(
                "a control's name is longer than {MAX_NAME} characters"
            ));
        }
        if self.opacity != 0 && !(MIN_OPACITY..=100).contains(&self.opacity) {
            return Err(format!(
                "a control's opacity of {}% is not between {MIN_OPACITY}% and 100%",
                self.opacity
            ));
        }
        if self.kind == ControlKind::MouseView {
            if !self.keys.is_empty() || self.mouse_button != 0 || !self.pad_buttons.is_empty() {
                return Err(
                    "a mouse view takes no key or mouse button; its shortcut turns it on".into(),
                );
            }
            if !self.sensitivity.is_finite()
                || !(MIN_SENSITIVITY..=MAX_SENSITIVITY).contains(&self.sensitivity)
            {
                return Err(format!(
                    "a mouse view's sensitivity of {} is not between {MIN_SENSITIVITY} and \
                     {MAX_SENSITIVITY}",
                    self.sensitivity
                ));
            }
        }
        if self.kind == ControlKind::Fire
            && (!self.sensitivity.is_finite()
                || !(MIN_SENSITIVITY..=MAX_SENSITIVITY).contains(&self.sensitivity))
        {
            return Err(format!(
                "an aim and fire's sensitivity of {} is not between {MIN_SENSITIVITY} and \
                 {MAX_SENSITIVITY}",
                self.sensitivity
            ));
        }
        if self.mode >= self.kind.modes() {
            return Err(format!(
                "a {} control has no mode {}",
                self.kind.name(),
                self.mode
            ));
        }
        if self.kind.is_two_keyed() && self.keys.len() > 2 {
            return Err(format!(
                "a {} control takes two keys at most, one each way",
                self.kind.name()
            ));
        }
        if !self.is_assigned() {
            return Err(format!(
                "a {} control has no key or mouse button, so it would do nothing",
                self.kind.name()
            ));
        }
        let unit = |value: f32| value.is_finite() && (0.0..=1.0).contains(&value);
        let signed_unit = |value: f32| value.is_finite() && (-1.0..=1.0).contains(&value);
        if !unit(self.x) || !unit(self.y) {
            return Err(format!(
                "a control at ({}, {}) is outside the window",
                self.x, self.y
            ));
        }
        if !self.radius.is_finite() || !(MIN_RADIUS..=MAX_RADIUS).contains(&self.radius) {
            return Err(format!(
                "a control's size of {} is not between {MIN_RADIUS} and {MAX_RADIUS}",
                self.radius
            ));
        }
        if !signed_unit(self.dx) || !signed_unit(self.dy) {
            return Err("a swipe goes past the window".into());
        }
        for key in &self.keys {
            if *key == 0 || *key > keycode::MAX {
                return Err(format!("{key} is not a key code"));
            }
        }
        if self.mouse_button != 0 && !MOUSE_BUTTONS.contains(&self.mouse_button) {
            return Err(format!(
                "{} is not a mouse button a control can take",
                self.mouse_button
            ));
        }
        for bit in &self.pad_buttons {
            if !bit.is_power_of_two() || bit & dsx_hal::gamepads::buttons::ALL == 0 {
                return Err(format!("{bit} is not a controller button"));
            }
        }
        if self.pad_stick > PAD_STICK_RIGHT {
            return Err(format!("{} is not a controller stick", self.pad_stick));
        }
        let sticks = matches!(self.kind, ControlKind::Joystick | ControlKind::MouseView);
        if self.pad_stick != PAD_STICK_NONE && !sticks {
            return Err(format!(
                "a {} control takes controller buttons, not a stick",
                self.kind.name()
            ));
        }
        if sticks && !self.pad_buttons.is_empty() {
            return Err(format!(
                "a {} control takes a controller stick, not buttons",
                self.kind.name()
            ));
        }
        match self.kind {
            ControlKind::Joystick => {
                if self.mouse_button != 0 {
                    return Err("a joystick takes four keys: up, left, down and right".into());
                }
                // A joystick a stick works may have no keys; with keys it has all four.
                if !(self.keys.is_empty() && self.pad_stick != PAD_STICK_NONE) {
                    if self.keys.len() != 4 {
                        return Err("a joystick takes four keys: up, left, down and right".into());
                    }
                    let mut keys = self.keys.clone();
                    keys.sort_unstable();
                    keys.dedup();
                    if keys.len() != 4 {
                        return Err("a joystick's four keys must differ".into());
                    }
                }
            }
            _ => {
                if self.keys.len() > MAX_KEYS {
                    return Err(format!(
                        "a {} control takes {MAX_KEYS} keys at most, not {}",
                        self.kind.name(),
                        self.keys.len()
                    ));
                }
                let mut keys = self.keys.clone();
                keys.sort_unstable();
                keys.dedup();
                if keys.len() != self.keys.len() {
                    return Err(format!(
                        "a {} control names the same key twice",
                        self.kind.name()
                    ));
                }
            }
        }
        if self.kind == ControlKind::Macro {
            if self.steps.is_empty() {
                return Err("a macro needs a step to play".into());
            }
            if self.steps.len() > MAX_MACRO_STEPS {
                return Err(format!(
                    "a macro plays {MAX_MACRO_STEPS} steps at most, not {}",
                    self.steps.len()
                ));
            }
            for step in &self.steps {
                step.checked()?;
            }
        } else if !self.steps.is_empty() {
            return Err(format!("a {} control plays no steps", self.kind.name()));
        }
        if self.kind == ControlKind::Swipe && self.dx == 0.0 && self.dy == 0.0 {
            return Err("a swipe needs a direction".into());
        }
        if self.kind == ControlKind::Repeat
            && !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&self.interval_ms)
        {
            return Err(format!(
                "a repeat's interval of {} ms is not between {MIN_INTERVAL_MS} and \
                 {MAX_INTERVAL_MS}",
                self.interval_ms
            ));
        }
        Ok(())
    }

    pub fn from_wire(control: &types::KeyControl) -> Option<KeyControl> {
        Some(KeyControl {
            kind: ControlKind::from_wire(control.kind)?,
            keys: control.key_codes.clone(),
            mouse_button: control.mouse_button,
            x: control.x,
            y: control.y,
            radius: control.radius,
            dx: control.dx,
            dy: control.dy,
            interval_ms: control.interval_ms,
            sensitivity: control.sensitivity,
            pad_buttons: control.pad_buttons.clone(),
            pad_stick: control.pad_stick,
            steps: control.steps.iter().map(MacroStep::from_wire).collect(),
            placed: control.placed,
            mode: control.mode,
            name: control.name.clone(),
            opacity: control.opacity,
            hint_hidden: control.hint_hidden,
        })
    }

    pub fn to_wire(&self) -> types::KeyControl {
        types::KeyControl {
            kind: self.kind.to_wire(),
            key_codes: self.keys.clone(),
            mouse_button: self.mouse_button,
            x: self.x,
            y: self.y,
            radius: self.radius,
            dx: self.dx,
            dy: self.dy,
            interval_ms: self.interval_ms,
            sensitivity: self.sensitivity,
            pad_buttons: self.pad_buttons.clone(),
            pad_stick: self.pad_stick,
            steps: self.steps.iter().map(|step| step.to_wire()).collect(),
            placed: self.placed,
            mode: self.mode,
            name: self.name.clone(),
            opacity: self.opacity,
            hint_hidden: self.hint_hidden,
        }
    }
}

/// W, A, S and D as a joystick's up, left, down and right.
pub const WASD: [u32; 4] = [
    keycode::A + (b'w' - b'a') as u32,
    keycode::A,
    keycode::A + (b's' - b'a') as u32,
    keycode::A + (b'd' - b'a') as u32,
];

/// The arrow keys as a joystick's up, left, down and right.
pub const ARROWS: [u32; 4] = [
    keycode::DPAD_UP,
    keycode::DPAD_LEFT,
    keycode::DPAD_DOWN,
    keycode::DPAD_RIGHT,
];

/// A named map of an app besides the one in use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyProfile {
    pub name: String,
    #[serde(default)]
    pub controls: Vec<KeyControl>,
}

/// The user's key map for one app: its current profile's controls, and its other profiles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyMap {
    pub package_name: String,
    /// Whether the map is on for the app. Off until the user turns it on.
    #[serde(default)]
    pub on: bool,
    /// The current profile's controls.
    #[serde(default)]
    pub controls: Vec<KeyControl>,
    /// The current profile's name; empty for a map made before profiles, which reads as
    /// [`DEFAULT_PROFILE`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    /// The app's other profiles, in the order the user made them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<KeyProfile>,
    /// The design the app's key map is drawn in (a [`crate::key_map_theme::ThemeId`]'s stored
    /// name); empty while the app follows the default design.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub theme: String,
}

impl Default for KeyMap {
    fn default() -> KeyMap {
        KeyMap::empty("")
    }
}

impl KeyMap {
    /// An empty map for `package`, off.
    pub fn empty(package: &str) -> KeyMap {
        KeyMap {
            package_name: package.to_string(),
            on: false,
            controls: Vec::new(),
            profile: String::new(),
            profiles: Vec::new(),
            theme: String::new(),
        }
    }

    /// Whether the map says nothing: off, without controls and without other profiles. Such a
    /// map is not kept.
    pub fn is_empty(&self) -> bool {
        !self.on && self.controls.is_empty() && self.profiles.is_empty() && self.theme.is_empty()
    }

    /// The current profile's name as the user sees it.
    pub fn profile_name(&self) -> &str {
        if self.profile.is_empty() {
            DEFAULT_PROFILE
        } else {
            &self.profile
        }
    }

    /// Every profile's name, the current one first, then the others in their order.
    pub fn profile_names(&self) -> Vec<String> {
        std::iter::once(self.profile_name().to_string())
            .chain(self.profiles.iter().map(|profile| profile.name.clone()))
            .collect()
    }

    fn has_profile(&self, name: &str) -> bool {
        self.profile_names()
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name.trim()))
    }

    /// The map with the profile `name` current. The one current before is kept among the
    /// others, at the end, so going through them in turn ([`KeyMap::next_profile`]) comes back
    /// to it last.
    pub fn switched(&self, name: &str) -> Result<KeyMap, String> {
        if self.profile_name().eq_ignore_ascii_case(name.trim()) {
            return Ok(self.clone());
        }
        let Some(at) = self
            .profiles
            .iter()
            .position(|profile| profile.name.eq_ignore_ascii_case(name.trim()))
        else {
            return Err(format!(
                "{} has no profile named {name:?}",
                self.package_name
            ));
        };
        let mut map = self.clone();
        let next = map.profiles.remove(at);
        map.profiles.push(KeyProfile {
            name: self.profile_name().to_string(),
            controls: std::mem::take(&mut map.controls),
        });
        map.profile = next.name;
        map.controls = next.controls;
        Ok(map)
    }

    /// The map with the next profile current, as the title bar's profile chip goes through
    /// them; the same map when it has one profile.
    pub fn next_profile(&self) -> KeyMap {
        match self.profiles.first() {
            Some(next) => self
                .switched(&next.name.clone())
                .unwrap_or_else(|_| self.clone()),
            None => self.clone(),
        }
    }

    /// The map with a new profile `name` made from `preset` current; the one current before is
    /// kept among the others.
    pub fn with_profile(&self, name: &str, preset: Preset) -> Result<KeyMap, String> {
        let name = name.trim();
        check_profile_name(name)?;
        if self.has_profile(name) {
            return Err(format!(
                "{} already has a profile named {name:?}",
                self.package_name
            ));
        }
        if self.profiles.len() + 1 >= MAX_PROFILES {
            return Err(format!("an app keeps {MAX_PROFILES} profiles at most"));
        }
        let mut map = self.clone();
        map.profiles.push(KeyProfile {
            name: self.profile_name().to_string(),
            controls: std::mem::take(&mut map.controls),
        });
        map.profile = name.to_string();
        map.controls = preset.controls();
        Ok(map)
    }

    /// The map with the profile `from` named `to`.
    pub fn renamed(&self, from: &str, to: &str) -> Result<KeyMap, String> {
        let to = to.trim();
        check_profile_name(to)?;
        let mut map = self.clone();
        if self.profile_name().eq_ignore_ascii_case(from.trim()) {
            if !to.eq_ignore_ascii_case(self.profile_name()) && self.has_profile(to) {
                return Err(format!(
                    "{} already has a profile named {to:?}",
                    self.package_name
                ));
            }
            map.profile = to.to_string();
            return Ok(map);
        }
        let Some(profile) = map
            .profiles
            .iter_mut()
            .find(|profile| profile.name.eq_ignore_ascii_case(from.trim()))
        else {
            return Err(format!(
                "{} has no profile named {from:?}",
                self.package_name
            ));
        };
        if !to.eq_ignore_ascii_case(from.trim()) && self.has_profile(to) {
            return Err(format!(
                "{} already has a profile named {to:?}",
                self.package_name
            ));
        }
        profile.name = to.to_string();
        Ok(map)
    }

    /// The map without the profile `name`. Removing the current profile makes the next one
    /// current; the last profile cannot be removed, only emptied.
    pub fn without_profile(&self, name: &str) -> Result<KeyMap, String> {
        if self.profiles.is_empty() {
            return Err("an app keeps one profile at least; clear its controls instead".into());
        }
        if self.profile_name().eq_ignore_ascii_case(name.trim()) {
            let mut map = self.clone();
            let next = map.profiles.remove(0);
            map.profile = next.name;
            map.controls = next.controls;
            return Ok(map);
        }
        let mut map = self.clone();
        let before = map.profiles.len();
        map.profiles
            .retain(|profile| !profile.name.eq_ignore_ascii_case(name.trim()));
        if map.profiles.len() == before {
            return Err(format!(
                "{} has no profile named {name:?}",
                self.package_name
            ));
        }
        Ok(map)
    }

    /// The map with `imported`'s current profile in it and current: it replaces a profile of
    /// the same name, or is added. The map's other profiles and whether it is on stay as they
    /// are.
    pub fn with_imported(&self, imported: &KeyMap) -> Result<KeyMap, String> {
        let name = imported.profile_name().to_string();
        let mut map = if self.has_profile(&name) {
            self.switched(&name)?
        } else {
            self.with_profile(&name, Preset::Empty)?
        };
        map.controls = imported.controls.clone();
        Ok(map)
    }

    /// The indices of the controls that share a key or button with another control. The first
    /// of them takes it while the user plays ([`KeyMap::control_of`]); the editor marks them
    /// all and warns before it saves.
    pub fn conflicts(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for (index, control) in self.controls.iter().enumerate() {
            let shared = control.triggers().into_iter().any(|trigger| {
                self.controls
                    .iter()
                    .enumerate()
                    .any(|(other, known)| other != index && known.takes(trigger))
            });
            if shared {
                out.push(index);
            }
        }
        out
    }

    /// Checks the map, as a client sent it: a package name of `guest`'s, at most
    /// [`MAX_PROFILES`] profiles with names that differ, and in each at most [`MAX_CONTROLS`]
    /// controls, each with a key or button, within the window and of a valid shape. A key or
    /// button on two controls is kept ([`KeyMap::conflicts`]): the first takes it.
    pub fn checked(self, guest: &GuestModel) -> Result<KeyMap, String> {
        if !guest.apps.is_valid_package(&self.package_name) {
            return Err(format!(
                "{:?} is not an {} package name",
                self.package_name, guest.name
            ));
        }
        if self.profiles.len() + 1 > MAX_PROFILES {
            return Err(format!("an app keeps {MAX_PROFILES} profiles at most"));
        }
        if !self.profile.is_empty() {
            check_profile_name(&self.profile)?;
        }
        let names = self.profile_names();
        for (at, name) in names.iter().enumerate() {
            if at > 0 {
                check_profile_name(name)?;
            }
            if names[..at]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
            {
                return Err(format!("two profiles are named {name:?}"));
            }
        }
        for profile in &self.profiles {
            KeyMap {
                package_name: self.package_name.clone(),
                on: false,
                controls: profile.controls.clone(),
                profile: profile.name.clone(),
                profiles: Vec::new(),
                theme: String::new(),
            }
            .checked_controls()?;
        }
        self.checked_controls()
    }

    fn checked_controls(self) -> Result<KeyMap, String> {
        if self.controls.len() > MAX_CONTROLS {
            return Err(format!(
                "a key map holds {MAX_CONTROLS} controls at most, not {}",
                self.controls.len()
            ));
        }
        if self
            .controls
            .iter()
            .filter(|control| control.kind.is_view())
            .count()
            > 1
        {
            return Err(
                "a key map holds one mouse view at most: the mouse's motion drags one touch".into(),
            );
        }
        for control in &self.controls {
            control.checked()?;
        }
        Ok(self)
    }

    /// The map a local API message carries; a control of a kind this host does not know is
    /// left out.
    pub fn from_wire(map: &types::KeyMap) -> KeyMap {
        let controls = |controls: &[types::KeyControl]| {
            controls
                .iter()
                .filter_map(KeyControl::from_wire)
                .collect::<Vec<_>>()
        };
        KeyMap {
            package_name: map.package_name.clone(),
            on: map.on,
            controls: controls(&map.controls),
            profile: map.profile.clone(),
            profiles: map
                .profiles
                .iter()
                .map(|profile| KeyProfile {
                    name: profile.name.clone(),
                    controls: controls(&profile.controls),
                })
                .collect(),
            theme: map.theme.clone(),
        }
    }

    pub fn to_wire(&self) -> types::KeyMap {
        types::KeyMap {
            package_name: self.package_name.clone(),
            on: self.on,
            controls: self.controls.iter().map(KeyControl::to_wire).collect(),
            profile: self.profile.clone(),
            profiles: self
                .profiles
                .iter()
                .map(|profile| types::KeyProfile {
                    name: profile.name.clone(),
                    controls: profile.controls.iter().map(KeyControl::to_wire).collect(),
                })
                .collect(),
            theme: self.theme.clone(),
        }
    }

    /// The map's mouse view, if it has one.
    pub fn view_control(&self) -> Option<usize> {
        self.controls
            .iter()
            .position(|control| control.kind.is_view())
    }

    /// The control `trigger` works, if any: the first that names it.
    pub fn control_of(&self, trigger: Trigger) -> Option<usize> {
        self.controls
            .iter()
            .position(|control| control.takes(trigger))
    }

    /// The map with `trigger` added to the control at `index`, or taken from it when it has
    /// it: the editor's key capture, which gives one control several keys. Another control that
    /// has the same key keeps it, and both show as a conflict ([`KeyMap::conflicts`]). A
    /// joystick takes an arrow key as the four arrows and any of W, A, S and D as those four; a
    /// mouse view takes no key.
    pub fn toggled(&self, index: usize, trigger: Trigger) -> KeyMap {
        let mut map = self.clone();
        let Some(control) = map.controls.get_mut(index) else {
            return map;
        };
        match (control.kind, trigger) {
            (ControlKind::MouseView, _) => {}
            (ControlKind::Joystick, Trigger::Key(key)) if ARROWS.contains(&key) => {
                control.keys = ARROWS.to_vec();
            }
            (ControlKind::Joystick, Trigger::Key(key)) if WASD.contains(&key) => {
                control.keys = WASD.to_vec();
            }
            (ControlKind::Joystick, _) => {}
            (_, Trigger::Key(key)) => {
                if let Some(at) = control.keys.iter().position(|known| *known == key) {
                    control.keys.remove(at);
                } else if control.keys.len() < MAX_KEYS {
                    control.keys.push(key);
                }
            }
            (_, Trigger::Mouse(button)) => {
                control.mouse_button = if control.mouse_button == button {
                    0
                } else {
                    button
                };
            }
            (_, Trigger::Pad(bit)) => {
                if let Some(at) = control.pad_buttons.iter().position(|known| *known == bit) {
                    control.pad_buttons.remove(at);
                } else {
                    control.pad_buttons.push(bit);
                }
            }
        }
        map
    }

    /// The map with `trigger` working the control at `index` alone: it is taken from any other
    /// control that had it. A joystick takes an arrow key as the four arrows and any of W, A, S
    /// and D as those four; any other key leaves it as it is.
    pub fn assigned(&self, index: usize, trigger: Trigger) -> KeyMap {
        let mut map = self.clone();
        let Some(control) = map.controls.get(index).cloned() else {
            return map;
        };
        let wanted: Vec<u32> = match (control.kind, trigger) {
            // A mouse view takes no key or button: its shortcut works it.
            (ControlKind::MouseView, _) => return map,
            (ControlKind::Joystick, Trigger::Key(key)) if ARROWS.contains(&key) => ARROWS.to_vec(),
            (ControlKind::Joystick, Trigger::Key(key)) if WASD.contains(&key) => WASD.to_vec(),
            (ControlKind::Joystick, _) => return map,
            (_, Trigger::Key(key)) => vec![key],
            (_, Trigger::Mouse(_)) => Vec::new(),
            (_, Trigger::Pad(_)) => return map.toggled(index, trigger),
        };
        let taken: Vec<Trigger> = match trigger {
            Trigger::Mouse(button) => vec![Trigger::Mouse(button)],
            Trigger::Key(_) => wanted.iter().map(|key| Trigger::Key(*key)).collect(),
            Trigger::Pad(_) => Vec::new(),
        };
        for (other_index, other) in map.controls.iter_mut().enumerate() {
            if other_index == index {
                continue;
            }
            if other.kind == ControlKind::Joystick {
                // A joystick gives up all four keys or none: half a joystick does nothing.
                if other
                    .keys
                    .iter()
                    .any(|key| taken.contains(&Trigger::Key(*key)))
                {
                    other.keys.clear();
                }
            } else {
                other
                    .keys
                    .retain(|key| !taken.contains(&Trigger::Key(*key)));
            }
            if taken.contains(&Trigger::Mouse(other.mouse_button)) {
                other.mouse_button = 0;
            }
        }
        let control = &mut map.controls[index];
        match trigger {
            Trigger::Key(_) => {
                control.keys = wanted;
                control.mouse_button = 0;
            }
            Trigger::Mouse(button) => {
                control.keys.clear();
                control.mouse_button = button;
            }
            Trigger::Pad(_) => {}
        }
        map
    }

    /// The map without the controls that cannot work, and how many it left out: a control
    /// with no key or mouse button (its mark shows "?"), which would do nothing, and a joystick
    /// that gave up its keys, and a mouse view after the first, which the mouse's one motion
    /// cannot drag. A mouse view takes no key and is kept: its shortcut works it. What the
    /// editor made, a map read from a file and a map read from the settings are kept this way,
    /// so no map anyone keeps holds such a control.
    pub fn without_broken(&self) -> (KeyMap, usize) {
        let mut map = self.clone();
        let mut view_seen = false;
        map.controls.retain(|control| {
            if control.kind.is_view() {
                let first = !view_seen;
                view_seen = true;
                return first;
            }
            control.is_assigned()
                && (control.kind != ControlKind::Joystick
                    || control.keys.len() == 4
                    || (control.keys.is_empty() && control.pad_stick != PAD_STICK_NONE))
        });
        let left_out = self.controls.len() - map.controls.len();
        (map, left_out)
    }
}

/// `maps` with `map` in place of its app's: removed when it says nothing, otherwise added or
/// replaced, sorted by package name.
pub fn replace(maps: &[KeyMap], map: KeyMap) -> Result<Vec<KeyMap>, String> {
    let mut list: Vec<KeyMap> = maps
        .iter()
        .filter(|known| known.package_name != map.package_name)
        .cloned()
        .collect();
    if !map.is_empty() {
        if list.len() >= MAX_MAPS {
            return Err(format!(
                "key maps are kept for {MAX_MAPS} apps at most; delete another app's first"
            ));
        }
        list.push(map);
    }
    list.sort_by(|a, b| a.package_name.cmp(&b.package_name));
    Ok(list)
}

/// The map of `package` among `maps`, or an empty one.
pub fn map_of(maps: &[KeyMap], package: &str) -> KeyMap {
    maps.iter()
        .find(|map| map.package_name == package)
        .cloned()
        .unwrap_or_else(|| KeyMap::empty(package))
}

/// What a subsystem gives its key maps: the guest whose apps they are for, and the names its
/// exported files and its messages carry. A subsystem fills one once, as a `const`.
#[derive(Debug, Clone, Copy)]
pub struct KeyMapModel {
    /// The guest, whose package rule a map's app must meet and whose name a refusal gives.
    pub guest: &'static GuestModel,
    /// What the first line of an exported map says it is.
    pub format: &'static str,
    /// The subsystem's short name, which a refused file is said not to be a key map of.
    pub product: &'static str,
    /// The subsystem's command that presses keys in a window, as a log line names it.
    pub key_command: &'static str,
}

/// What a subsystem gives the key map's code through a type: its [`KeyMapModel`].
pub trait KeyMapOwner {
    fn model() -> &'static KeyMapModel;
}

/// The version of the export format this host writes: one profile of an app, with its name.
pub const EXPORT_VERSION: u32 = 2;

/// The oldest version of the export format this host reads: version 1 held an app's one map,
/// with no profile name.
pub const OLDEST_EXPORT_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Exported {
    format: String,
    version: u32,
    #[serde(flatten)]
    map: KeyMap,
}

/// The current profile of a map as a file the user keeps or gives to someone: JSON that names
/// its format, the app, the profile and its controls. The app's other profiles stay out: each
/// profile is exported on its own ([`export_profile`]).
pub fn export(model: &KeyMapModel, map: &KeyMap) -> String {
    let exported = Exported {
        format: model.format.into(),
        version: EXPORT_VERSION,
        map: KeyMap {
            profiles: Vec::new(),
            // A profile file carries keys, not the look the user chose for the app here.
            theme: String::new(),
            ..map.clone()
        },
    };
    serde_json::to_string_pretty(&exported).unwrap_or_default() + "\n"
}

/// The profile `name` of `map` as a file ([`export`]).
pub fn export_profile(model: &KeyMapModel, map: &KeyMap, name: &str) -> Result<String, String> {
    Ok(export(model, &map.switched(name)?))
}

/// The profile a file made by [`export`] holds, as a map with that profile current, checked
/// as the service checks a map, and how many controls it left out because they could not work
/// ([`KeyMap::without_broken`]): a file exported before such controls were refused may hold
/// some. A file of version 1, which held an app's one map, reads as its default profile. The
/// caller puts the profile into the app's map with [`KeyMap::with_imported`].
pub fn import(model: &KeyMapModel, text: &str) -> Result<(KeyMap, usize), String> {
    let exported: Exported = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("this is not a {} key map file: {e}", model.product))?;
    if exported.format != model.format {
        return Err(format!(
            "this file holds {:?}, not a {} key map",
            exported.format, model.product
        ));
    }
    if !(OLDEST_EXPORT_VERSION..=EXPORT_VERSION).contains(&exported.version) {
        return Err(format!(
            "this key map file is of version {}; this {} reads versions \
             {OLDEST_EXPORT_VERSION} to {EXPORT_VERSION}",
            exported.version, model.product
        ));
    }
    let map = KeyMap {
        profiles: Vec::new(),
        ..exported.map
    };
    let (map, left_out) = map.without_broken();
    Ok((map.checked(model.guest)?, left_out))
}

fn check_profile_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("a profile needs a name".into());
    }
    if name.chars().count() > MAX_PROFILE_NAME {
        return Err(format!(
            "a profile's name is {MAX_PROFILE_NAME} characters at most"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("a profile's name holds no control characters".into());
    }
    Ok(())
}

/// A kind of game a new profile starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Preset {
    /// A first or third person shooter: a joystick on W, A, S and D, a mouse view, fire on the
    /// left button, aim on the right, jump, crouch, reload and a weapon swap on the wheel.
    Shooter,
    /// A MOBA: a joystick, four skills on Q, W, E and R, two spells on D and F, an attack,
    /// recall on B and the shop on P.
    Moba,
    /// An action RPG: a joystick, an attack, three skills, a dodge, a potion and the map.
    ActionRpg,
    /// No controls.
    Empty,
}

impl Preset {
    pub const ALL: [Preset; 4] = [
        Preset::Shooter,
        Preset::Moba,
        Preset::ActionRpg,
        Preset::Empty,
    ];

    /// The preset's name in the CLI and the settings apps' JSON.
    pub fn name(self) -> &'static str {
        match self {
            Preset::Shooter => "shooter",
            Preset::Moba => "moba",
            Preset::ActionRpg => "action-rpg",
            Preset::Empty => "empty",
        }
    }

    /// The preset named `name` ([`Preset::name`]).
    pub fn from_name(name: &str) -> Option<Preset> {
        Preset::ALL
            .into_iter()
            .find(|preset| preset.name().eq_ignore_ascii_case(name.trim()))
    }

    /// The controls a profile made from the preset starts with, placed where games of the
    /// kind usually put their buttons.
    pub fn controls(self) -> Vec<KeyControl> {
        let letter = |c: char| keycode::letter(c).unwrap_or(keycode::SPACE);
        let tap = |x: f32, y: f32, keys: Vec<u32>| KeyControl {
            keys,
            ..KeyControl::new(ControlKind::Tap, x, y)
        };
        let joystick = KeyControl {
            pad_stick: PAD_STICK_LEFT,
            ..KeyControl::new(ControlKind::Joystick, 0.16, 0.72)
        };
        match self {
            Preset::Shooter => vec![
                joystick,
                KeyControl {
                    pad_stick: PAD_STICK_RIGHT,
                    ..KeyControl::new(ControlKind::MouseView, 0.62, 0.45)
                },
                KeyControl {
                    mouse_button: LEFT_BUTTON,
                    pad_buttons: vec![dsx_hal::gamepads::buttons::RIGHT_SHOULDER],
                    ..KeyControl::new(ControlKind::Hold, 0.86, 0.62)
                },
                KeyControl {
                    mouse_button: 2,
                    pad_buttons: vec![dsx_hal::gamepads::buttons::LEFT_SHOULDER],
                    ..KeyControl::new(ControlKind::Tap, 0.78, 0.48)
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::A],
                    ..tap(0.9, 0.8, vec![keycode::SPACE])
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::B],
                    ..tap(0.8, 0.86, vec![letter('c')])
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::X],
                    ..tap(0.7, 0.86, vec![letter('r')])
                },
                KeyControl {
                    mouse_button: WHEEL_UP,
                    pad_buttons: vec![dsx_hal::gamepads::buttons::Y],
                    ..tap(0.5, 0.9, Vec::new())
                },
            ],
            Preset::Moba => vec![
                joystick,
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::A],
                    ..tap(0.88, 0.8, vec![keycode::SPACE])
                },
                tap(0.74, 0.86, vec![letter('q')]),
                tap(0.76, 0.72, vec![letter('w')]),
                tap(0.82, 0.62, vec![letter('e')]),
                tap(0.92, 0.6, vec![letter('r')]),
                tap(0.62, 0.9, vec![letter('d')]),
                tap(0.68, 0.9, vec![letter('f')]),
                tap(0.04, 0.4, vec![letter('b')]),
                tap(0.04, 0.3, vec![letter('p')]),
            ],
            Preset::ActionRpg => vec![
                joystick,
                KeyControl {
                    mouse_button: 2,
                    pad_buttons: vec![dsx_hal::gamepads::buttons::A],
                    ..tap(0.88, 0.8, vec![keycode::SPACE])
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::X],
                    ..tap(0.76, 0.84, vec![keycode::NUM_0 + 1])
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::Y],
                    ..tap(0.78, 0.7, vec![keycode::NUM_0 + 2])
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::RIGHT_SHOULDER],
                    ..tap(0.86, 0.62, vec![keycode::NUM_0 + 3])
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::B],
                    ..tap(0.94, 0.66, vec![keycode::SHIFT_LEFT])
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::LEFT_SHOULDER],
                    ..tap(0.6, 0.9, vec![letter('h')])
                },
                KeyControl {
                    pad_buttons: vec![dsx_hal::gamepads::buttons::BACK],
                    ..tap(0.92, 0.1, vec![letter('m')])
                },
            ],
            Preset::Empty => Vec::new(),
        }
    }
}

/// How a key or button is written on its control's mark: short, as on a key cap.
pub fn trigger_label(trigger: Trigger) -> String {
    match trigger {
        Trigger::Key(key) => key_label(key),
        Trigger::Mouse(button) => mouse_label(button).to_string(),
        Trigger::Pad(bit) => pad_label(bit).to_string(),
    }
}

/// How a controller button is written on a control's mark, as on an Xbox controller.
pub fn pad_label(bit: u32) -> &'static str {
    use dsx_hal::gamepads::buttons::*;
    match bit {
        A => "A",
        B => "B",
        X => "X",
        Y => "Y",
        LEFT_SHOULDER => "LB",
        RIGHT_SHOULDER => "RB",
        BACK => "View",
        START => "Menu",
        GUIDE => "Guide",
        LEFT_THUMB => "LS",
        RIGHT_THUMB => "RS",
        DPAD_UP => "D\u{2191}",
        DPAD_DOWN => "D\u{2193}",
        DPAD_LEFT => "D\u{2190}",
        DPAD_RIGHT => "D\u{2192}",
        _ => "?",
    }
}

/// How a controller stick is written on its control's mark.
pub fn stick_label(stick: u32) -> &'static str {
    match stick {
        PAD_STICK_LEFT => "L-Stick",
        PAD_STICK_RIGHT => "R-Stick",
        _ => "",
    }
}

/// Every controller button a control may take, in the order the editor's gamepad tab offers
/// them.
pub const PAD_BUTTONS: [u32; 15] = {
    use dsx_hal::gamepads::buttons::*;
    [
        A,
        B,
        X,
        Y,
        LEFT_SHOULDER,
        RIGHT_SHOULDER,
        BACK,
        START,
        GUIDE,
        LEFT_THUMB,
        RIGHT_THUMB,
        DPAD_UP,
        DPAD_DOWN,
        DPAD_LEFT,
        DPAD_RIGHT,
    ]
};

/// How a mouse button is written on a control's mark.
pub fn mouse_label(button: u32) -> &'static str {
    match button {
        LEFT_BUTTON => "LMB",
        2 => "RMB",
        4 => "MMB",
        8 => "M4",
        16 => "M5",
        WHEEL_UP => "Wheel\u{2191}",
        WHEEL_DOWN => "Wheel\u{2193}",
        _ => "?",
    }
}

/// How a key is written on a control's mark.
pub fn key_label(key: u32) -> String {
    use keycode::*;
    if (A..=Z).contains(&key) {
        return char::from(b'A' + (key - A) as u8).to_string();
    }
    if (NUM_0..=NUM_9).contains(&key) {
        return char::from(b'0' + (key - NUM_0) as u8).to_string();
    }
    if (NUMPAD_0..=NUMPAD_9).contains(&key) {
        return format!("Num{}", key - NUMPAD_0);
    }
    if (F1..=F12).contains(&key) {
        return format!("F{}", key - F1 + 1);
    }
    let name = match key {
        DPAD_UP => "\u{2191}",
        DPAD_DOWN => "\u{2193}",
        DPAD_LEFT => "\u{2190}",
        DPAD_RIGHT => "\u{2192}",
        SPACE => "Space",
        ENTER | NUMPAD_ENTER => "Enter",
        TAB => "Tab",
        ESCAPE => "Esc",
        DEL => "Bksp",
        FORWARD_DEL => "Del",
        SHIFT_LEFT => "LShift",
        SHIFT_RIGHT => "RShift",
        CTRL_LEFT => "LCtrl",
        CTRL_RIGHT => "RCtrl",
        ALT_LEFT => "LAlt",
        ALT_RIGHT => "RAlt",
        CAPS_LOCK => "Caps",
        GRAVE => "`",
        MINUS => "-",
        EQUALS => "=",
        LEFT_BRACKET => "[",
        RIGHT_BRACKET => "]",
        BACKSLASH => "\\",
        SEMICOLON => ";",
        APOSTROPHE => "'",
        COMMA => ",",
        PERIOD => ".",
        SLASH => "/",
        PAGE_UP => "PgUp",
        PAGE_DOWN => "PgDn",
        MOVE_HOME => "Home",
        MOVE_END => "End",
        INSERT => "Ins",
        NUMPAD_DIVIDE => "Num/",
        NUMPAD_MULTIPLY => "Num*",
        NUMPAD_SUBTRACT => "Num-",
        NUMPAD_ADD => "Num+",
        NUMPAD_DOT => "Num.",
        _ => return format!("#{key}"),
    };
    name.to_string()
}

/// The label of a whole control: its key, its mouse button, a joystick's four keys, a mouse
/// view's shortcut (as a host whose shortcuts take Ctrl writes it; [`control_label_in`] for a
/// host whose shortcuts take Command), or nothing yet.
pub fn control_label(control: &KeyControl) -> String {
    control_label_in(control, ShortcutStyle::Control)
}

/// The label of a whole control on a host whose shortcuts take `style`'s modifier.
pub fn control_label_in(control: &KeyControl, style: ShortcutStyle) -> String {
    if control.kind == ControlKind::MouseView {
        return MapShortcut::View.keys_in(style).into();
    }
    if control.kind == ControlKind::Joystick {
        if control.keys == WASD {
            return "WASD".into();
        }
        if control.keys == ARROWS {
            return "\u{2191}\u{2190}\u{2193}\u{2192}".into();
        }
        return control
            .keys
            .iter()
            .map(|key| key_label(*key))
            .collect::<Vec<_>>()
            .join("");
    }
    let labels: Vec<String> = control
        .triggers()
        .into_iter()
        .filter(|trigger| !matches!(trigger, Trigger::Pad(_)))
        .map(trigger_label)
        .collect();
    if labels.is_empty() {
        // A control a controller alone works shows its buttons.
        return control
            .pad_buttons
            .first()
            .map(|bit| pad_label(*bit).to_string())
            .unwrap_or_else(|| "?".into());
    }
    labels.join("/")
}

/// The shortcuts a window with a key map takes while the user plays: Ctrl+Shift with a
/// letter, which a game rarely asks for and typing never makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapShortcut {
    /// Ctrl+Shift+K: turns the app's map on or off.
    Toggle,
    /// Ctrl+Shift+H: shows or hides the key hints over the game.
    Hints,
    /// Ctrl+Shift+E: opens the editor over the game, or closes it.
    Edit,
    /// Ctrl+Shift+M: turns the map's mouse view on or off. M for the mouse; like the others it
    /// is a letter no game asks for with Ctrl and Shift, and no system takes.
    View,
}

impl MapShortcut {
    /// How the shortcut is written on a host whose shortcuts take Ctrl.
    pub fn keys(self) -> &'static str {
        self.keys_in(ShortcutStyle::Control)
    }

    /// How the shortcut is written on a host whose shortcuts take `style`'s modifier.
    pub fn keys_in(self, style: ShortcutStyle) -> &'static str {
        match (style, self) {
            (ShortcutStyle::Control, MapShortcut::Toggle) => "Ctrl+Shift+K",
            (ShortcutStyle::Control, MapShortcut::Hints) => "Ctrl+Shift+H",
            (ShortcutStyle::Control, MapShortcut::Edit) => "Ctrl+Shift+E",
            (ShortcutStyle::Control, MapShortcut::View) => "Ctrl+Shift+M",
            (ShortcutStyle::Command, MapShortcut::Toggle) => "\u{21e7}\u{2318}K",
            (ShortcutStyle::Command, MapShortcut::Hints) => "\u{21e7}\u{2318}H",
            (ShortcutStyle::Command, MapShortcut::Edit) => "\u{21e7}\u{2318}E",
            (ShortcutStyle::Command, MapShortcut::View) => "\u{21e7}\u{2318}M",
        }
    }
}

/// Which modifier a host's own shortcuts take with Shift: Ctrl on most hosts, as their
/// programs' shortcuts do, and Command on a host where every program's commands are on Command
/// and Ctrl is left to what runs inside (here, the game).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutStyle {
    Control,
    Command,
}

/// The modifiers held with a key, as the host reads them. `meta` is the system key, the
/// Super key, or the Command key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

/// The shortcut a key pressed with `held` is, if any, on a host of `style`: its modifier and
/// Shift, and no other.
pub fn shortcut_in(style: ShortcutStyle, key: u32, held: Modifiers) -> Option<MapShortcut> {
    let (ctrl, meta) = match style {
        ShortcutStyle::Control => (held.ctrl, held.meta),
        // Where shortcuts take Command, Command takes Ctrl's place, and Ctrl the system key's.
        ShortcutStyle::Command => (held.meta, held.ctrl),
    };
    shortcut(key, ctrl, held.shift, held.alt, meta)
}

/// The shortcut a key pressed with these modifiers is, if any. Alt or the system key with it
/// makes none, so AltGr (Ctrl+Alt) never does.
pub fn shortcut(key: u32, ctrl: bool, shift: bool, alt: bool, meta: bool) -> Option<MapShortcut> {
    if !ctrl || !shift || alt || meta {
        return None;
    }
    let letter = |c: char| keycode::letter(c);
    if Some(key) == letter('k') {
        Some(MapShortcut::Toggle)
    } else if Some(key) == letter('h') {
        Some(MapShortcut::Hints)
    } else if Some(key) == letter('e') {
        Some(MapShortcut::Edit)
    } else if Some(key) == letter('m') {
        Some(MapShortcut::View)
    } else {
        None
    }
}

/// What a mapped touch does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
}

/// One touch a [`TouchMapper`] sends, at a point of the window's client area in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Touch {
    pub pointer_id: u32,
    pub phase: TouchPhase,
    pub x: f32,
    pub y: f32,
}

/// A touch to send later: a swipe's moves and lift.
#[derive(Debug, Clone, Copy)]
struct Pending {
    at: Instant,
    touch: Touch,
}

/// An event after which the window can no longer count on seeing the release of a key or
/// mouse button the map holds, or after which the map must not touch: each one ends the map's
/// touches, as [`TouchMapper::end`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapEnd {
    /// The window lost the keyboard focus: the keys' releases go to another window.
    FocusLost,
    /// The window entered a loop of the system's own (moving or sizing it with the pointer, its
    /// window menu) that takes the keys and buttons before the window's map sees them.
    SystemLoop,
    /// The editor opened over the window: every key is the editor's while it is open.
    EditorOpened,
    /// The window is closing: nothing is left to lift its touches later.
    WindowClosed,
    /// The window was minimized: the user left the game, and its keys go elsewhere.
    Minimized,
    /// The mapped mouse buttons were released where the window does not hear it: another
    /// window took the mouse from it. Only the controls the mouse works end.
    MouseLost,
}

/// The state of one control while its key is down.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Held {
    /// A hold's touch, or a joystick's at its point.
    Down { x: f32, y: f32 },
    /// A repeat, with when it taps next.
    Repeating { next: Instant },
}

/// Turns keys and mouse buttons into touches by one app's map, for one window.
///
/// The window gives it every key and mapped mouse button while the window has the keyboard
/// focus ([`TouchMapper::press`]), and calls [`TouchMapper::tick`] by
/// [`TouchMapper::next_due`] for the touches that come later. A key the mapper takes never
/// reaches the app as a key: neither its press, its repeats nor its release.
///
/// Every touch the mapper puts down is lifted exactly once: by its own key's release, at once
/// (a tap, each of a repeat's taps), by its own time (a swipe), or by an event that ends the
/// map's touches ([`MapEnd`], a new map, the map turned off, a text field taking the focus).
/// After such an event a key still held works nothing until it is pressed again, since its
/// release may never come.
///
/// A tap's press and lift, and a joystick's press and first move, go out together. The guest
/// holds a contact's later events back until the app has had its press in a frame of its
/// own, so a game that reads its touches once a frame sees the press; a fixed wait here would
/// be either too short for a slow frame or a delay on every tap for a fast one.
#[derive(Debug, Clone)]
pub struct TouchMapper {
    map: KeyMap,
    /// The window's client area, in pixels.
    size: (f32, f32),
    /// Whether a text field of the app has the focus, which turns the map off.
    text_field: bool,
    /// The keys and buttons the mapper took and that are still down.
    down: Vec<Trigger>,
    /// The keys the mapper took before an event ended its touches, whose releases are still
    /// the mapper's (so the app never sees a release it never saw pressed), but which work no
    /// control until they are pressed again.
    released_unseen: Vec<Trigger>,
    /// Each control's state while its key is down, by index.
    held: Vec<Option<Held>>,
    /// The pointers that are down, by control index.
    touching: Vec<Option<(f32, f32)>>,
    pending: Vec<Pending>,
    /// A macro's key steps still to come: when, the control's index, and the key.
    pending_keys: Vec<(Instant, usize, u32)>,
    /// The keys macro steps pressed since the window last took them ([`TouchMapper::take_keys`]).
    keys_out: Vec<u32>,
    /// Whether the mouse view is on: its shortcut turned it on, and nothing ended the map's
    /// touches since.
    view_on: bool,
    /// Each controller's buttons and sticks as its last state said, by pad ID.
    pads: Vec<PadInput>,
    /// When a leaning stick next moves the mouse view's touch, while one leans.
    view_stick_next: Option<Instant>,
    /// Where the window's pointer is, in the window's pixels, as it last said; `None` while
    /// it is outside the window.
    pointer: Option<(f32, f32)>,
    /// A floating joystick's centre while its touch is down, by index.
    origin: Vec<Option<(f32, f32)>>,
}

/// A controller's state as the window hears it: its buttons, one bit each of
/// [`dsx_hal::gamepads::GamepadState::buttons`], and its sticks from -1 (left, or up) to 1.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PadInput {
    pub pad_id: u32,
    pub buttons: u32,
    pub left: (f32, f32),
    pub right: (f32, f32),
}

impl PadInput {
    /// A controller's state from the sticks' raw values (-32768 to 32767).
    pub fn of(pad_id: u32, buttons: u32, left: (i32, i32), right: (i32, i32)) -> PadInput {
        let unit = |value: i32| (value as f32 / 32767.0).clamp(-1.0, 1.0);
        PadInput {
            pad_id,
            buttons,
            left: (unit(left.0), unit(left.1)),
            right: (unit(right.0), unit(right.1)),
        }
    }

    fn stick(&self, stick: u32) -> (f32, f32) {
        let (x, y) = match stick {
            PAD_STICK_LEFT => self.left,
            PAD_STICK_RIGHT => self.right,
            _ => (0.0, 0.0),
        };
        if (x * x + y * y).sqrt() < PAD_DEAD_ZONE {
            (0.0, 0.0)
        } else {
            (x, y)
        }
    }
}

impl TouchMapper {
    pub fn new(map: KeyMap) -> TouchMapper {
        let count = map.controls.len();
        TouchMapper {
            map,
            size: (0.0, 0.0),
            text_field: false,
            view_on: false,
            down: Vec::new(),
            released_unseen: Vec::new(),
            held: vec![None; count],
            touching: vec![None; 2 * MAX_CONTROLS],
            pending: Vec::new(),
            pending_keys: Vec::new(),
            keys_out: Vec::new(),
            pads: Vec::new(),
            view_stick_next: None,
            pointer: None,
            origin: vec![None; count],
        }
    }

    pub fn map(&self) -> &KeyMap {
        &self.map
    }

    /// Whether keys turn into touches now: the map is on, has a control, and no text field has
    /// the focus.
    pub fn active(&self) -> bool {
        self.map.on && !self.text_field && self.map.controls.iter().any(KeyControl::is_assigned)
    }

    /// Takes a new map, lifting every touch of the old one first.
    pub fn set_map(&mut self, map: KeyMap) -> Vec<Touch> {
        let lifted = self.release_all();
        let count = map.controls.len();
        self.map = map;
        self.held = vec![None; count];
        self.touching = vec![None; 2 * MAX_CONTROLS];
        self.origin = vec![None; count];
        lifted
    }

    /// Turns the map on or off, as the shortcut does; off lifts every touch.
    pub fn set_on(&mut self, on: bool) -> Vec<Touch> {
        self.map.on = on;
        if on {
            Vec::new()
        } else {
            self.release_all()
        }
    }

    /// The window's client area changed size.
    pub fn set_size(&mut self, width: f32, height: f32) {
        self.size = (width.max(0.0), height.max(0.0));
    }

    /// A text field of the app took the focus, or lost it. While one has it, keys reach the
    /// app as they are, so the user can type, and the mapper lifts every touch it holds.
    pub fn set_text_field(&mut self, focused: bool) -> Vec<Touch> {
        self.text_field = focused;
        if focused {
            self.release_all()
        } else {
            Vec::new()
        }
    }

    fn pointer(index: usize) -> u32 {
        FIRST_POINTER_ID + index as u32
    }

    /// Where control `index` sits on the window now, in pixels.
    fn point(&self, index: usize) -> (f32, f32) {
        let control = &self.map.controls[index];
        (control.x * self.size.0, control.y * self.size.1)
    }

    fn touch(&mut self, index: usize, phase: TouchPhase, (x, y): (f32, f32)) -> Touch {
        self.touching[index] = match phase {
            TouchPhase::Up => None,
            _ => Some((x, y)),
        };
        Touch {
            pointer_id: Self::pointer(index),
            phase,
            x,
            y,
        }
    }

    /// Lifts control `index`'s touch now if it is down, dropping what was still to come of it.
    fn lift_now(&mut self, index: usize, out: &mut Vec<Touch>) {
        let second = MAX_CONTROLS + index;
        let (pointer, other) = (Self::pointer(index), Self::pointer(second));
        self.pending.retain(|pending| {
            pending.touch.pointer_id != pointer && pending.touch.pointer_id != other
        });
        self.pending_keys.retain(|(_, of, _)| *of != index);
        for finger in [index, second] {
            if let Some(at) = self.touching[finger] {
                out.push(self.touch(finger, TouchPhase::Up, at));
            }
        }
        if let Some(origin) = self.origin.get_mut(index) {
            *origin = None;
        }
    }

    /// A tap of control `index`'s touch at `point`.
    fn tap_at(&mut self, index: usize, point: (f32, f32), out: &mut Vec<Touch>) {
        self.lift_now(index, out);
        out.push(self.touch(index, TouchPhase::Down, point));
        out.push(self.touch(index, TouchPhase::Up, point));
    }

    /// Control `index`'s reach, in pixels: its radius of the window's smaller side.
    fn reach(&self, index: usize) -> f32 {
        self.map.controls[index]
            .radius
            .clamp(MIN_RADIUS, MAX_RADIUS)
            * self.size.0.min(self.size.1)
    }

    /// Schedules `finger`'s touch to move from `from` to `to` over a swipe's time, and lift.
    fn glide(
        &mut self,
        finger: usize,
        from: (f32, f32),
        to: (f32, f32),
        now: Instant,
        out: &mut Vec<Touch>,
    ) {
        out.push(self.touch(finger, TouchPhase::Down, from));
        let pointer_id = Self::pointer(finger);
        for step in 1..=SWIPE_STEPS {
            let part = step as f32 / SWIPE_STEPS as f32;
            self.pending.push(Pending {
                at: now + SWIPE_TIME * step / SWIPE_STEPS,
                touch: Touch {
                    pointer_id,
                    phase: TouchPhase::Move,
                    x: from.0 + (to.0 - from.0) * part,
                    y: from.1 + (to.1 - from.1) * part,
                },
            });
        }
        self.pending.push(Pending {
            at: now + SWIPE_TIME + Duration::from_millis(1),
            touch: Touch {
                pointer_id,
                phase: TouchPhase::Up,
                x: to.0,
                y: to.1,
            },
        });
    }

    /// A scroll's gesture one way: out (the wheel up, or its first key) or in.
    fn scroll(&mut self, index: usize, out_way: bool, now: Instant, out: &mut Vec<Touch>) {
        self.lift_now(index, out);
        let (x, y) = self.point(index);
        let reach = self.reach(index);
        let clamp =
            |p: (f32, f32), size: (f32, f32)| (p.0.clamp(0.0, size.0), p.1.clamp(0.0, size.1));
        let size = self.size;
        if self.map.controls[index].mode == SCROLL_DRAG {
            // The wheel up shows what is above: the finger drags down.
            let way = if out_way { 1.0 } else { -1.0 };
            let to = clamp((x, y + way * reach), size);
            self.glide(index, (x, y), to, now, out);
            return;
        }
        // Two fingers on a line through the point move apart (out) or together (in).
        let (near, far) = (reach * 0.25, reach);
        let (from, to) = if out_way { (near, far) } else { (far, near) };
        let second = MAX_CONTROLS + index;
        self.glide(
            index,
            clamp((x - from, y), size),
            clamp((x - to, y), size),
            now,
            out,
        );
        self.glide(
            second,
            clamp((x + from, y), size),
            clamp((x + to, y), size),
            now,
            out,
        );
    }

    /// Which way the tilt keys of control `index` that are down tilt it: -1 left, 1 right, 0.
    fn tilt_way(&self, index: usize) -> f32 {
        let keys = &self.map.controls[index].keys;
        let down = |slot: usize| {
            keys.get(slot)
                .is_some_and(|key| self.down.contains(&Trigger::Key(*key)))
        };
        f32::from(u8::from(down(1))) - f32::from(u8::from(down(0)))
    }

    /// Tilts by the tilt keys down now: the accelerometer's reading when an app reads it, and
    /// otherwise a drag from the control's point that way.
    fn tilt(&mut self, index: usize, out: &mut Vec<Touch>) {
        let way = self.tilt_way(index);
        let cell = dsx_hal::sensors::tilt();
        if cell.read() {
            cell.set(way * TILT_ANGLE);
            return;
        }
        cell.set(0.0);
        if way == 0.0 {
            self.held[index] = None;
            self.lift_now(index, out);
            return;
        }
        let (x, y) = self.point(index);
        if self.touching[index].is_none() {
            out.push(self.touch(index, TouchPhase::Down, (x, y)));
        }
        let to = ((x + way * self.reach(index)).clamp(0.0, self.size.0), y);
        out.push(self.touch(index, TouchPhase::Move, to));
        self.held[index] = Some(Held::Down { x: to.0, y: to.1 });
    }

    /// Where a skill's touch belongs: from its button toward the pointer, as far as its reach.
    fn skill_point(&self, index: usize) -> (f32, f32) {
        let centre = self.point(index);
        let Some(at) = self.pointer else {
            return centre;
        };
        let (dx, dy) = (at.0 - centre.0, at.1 - centre.1);
        let length = (dx * dx + dy * dy).sqrt();
        let reach = self.reach(index);
        if length <= reach || length == 0.0 {
            return at;
        }
        (
            centre.0 + dx / length * reach,
            centre.1 + dy / length * reach,
        )
    }

    /// The option of a skill wheel the pointer picks now (0 up, 1 left, 2 down, 3 right), if
    /// it is far enough from the wheel's middle to pick one.
    pub fn wheel_pick(&self, index: usize) -> Option<usize> {
        let control = self.map.controls.get(index)?;
        if control.kind != ControlKind::Wheel {
            return None;
        }
        let centre = self.point(index);
        let at = self.pointer?;
        let (dx, dy) = (at.0 - centre.0, at.1 - centre.1);
        if (dx * dx + dy * dy).sqrt() < self.reach(index) * 0.3 {
            return None;
        }
        Some(if dx.abs() > dy.abs() {
            if dx < 0.0 {
                1
            } else {
                3
            }
        } else if dy < 0.0 {
            0
        } else {
            2
        })
    }

    /// Whether skill wheel `index` is open: its key is down.
    pub fn wheel_open(&self, index: usize) -> bool {
        self.map.controls.get(index).is_some_and(|control| {
            control.kind == ControlKind::Wheel
                && control
                    .triggers()
                    .iter()
                    .any(|trigger| self.down.contains(trigger))
        })
    }

    /// The window's pointer moved to `point` (the window's pixels), or left it (`None`): a
    /// held skill follows it. The touches to send now.
    pub fn pointer_at(&mut self, point: Option<(f32, f32)>) -> Vec<Touch> {
        self.pointer = point;
        let mut out = Vec::new();
        for index in 0..self.held.len() {
            if self.map.controls[index].kind == ControlKind::Skill && self.touching[index].is_some()
            {
                let to = self.skill_point(index);
                if self.touching[index] != Some(to) {
                    out.push(self.touch(index, TouchPhase::Move, to));
                }
            }
        }
        out
    }

    /// Whether a held control follows the pointer now (a skill or a skill wheel), so the
    /// window passes its moves on.
    pub fn follows_pointer(&self) -> bool {
        (0..self.held.len()).any(|index| {
            matches!(
                self.map.controls[index].kind,
                ControlKind::Skill | ControlKind::Wheel
            ) && self.lit(index)
        })
    }

    /// A tap at control `index`'s point: down and up together. The guest puts the lift in a
    /// later frame of the app than the press.
    fn tap(&mut self, index: usize, out: &mut Vec<Touch>) {
        self.lift_now(index, out);
        let point = self.point(index);
        out.push(self.touch(index, TouchPhase::Down, point));
        out.push(self.touch(index, TouchPhase::Up, point));
    }

    fn swipe(&mut self, index: usize, now: Instant, out: &mut Vec<Touch>) {
        self.lift_now(index, out);
        let (x, y) = self.point(index);
        let control = &self.map.controls[index];
        let (end_x, end_y) = (
            (control.x + control.dx).clamp(0.0, 1.0) * self.size.0,
            (control.y + control.dy).clamp(0.0, 1.0) * self.size.1,
        );
        out.push(self.touch(index, TouchPhase::Down, (x, y)));
        let pointer_id = Self::pointer(index);
        for step in 1..=SWIPE_STEPS {
            let part = step as f32 / SWIPE_STEPS as f32;
            let at = now + SWIPE_TIME * step / SWIPE_STEPS;
            let point = (x + (end_x - x) * part, y + (end_y - y) * part);
            self.pending.push(Pending {
                at,
                touch: Touch {
                    pointer_id,
                    phase: TouchPhase::Move,
                    x: point.0,
                    y: point.1,
                },
            });
        }
        self.pending.push(Pending {
            at: now + SWIPE_TIME + Duration::from_millis(1),
            touch: Touch {
                pointer_id,
                phase: TouchPhase::Up,
                x: end_x,
                y: end_y,
            },
        });
    }

    /// Where a joystick's touch belongs while the keys in `self.down` are held: its centre
    /// moved toward the direction they make together, as far as its radius.
    fn joystick_point(&self, index: usize) -> (f32, f32) {
        let control = &self.map.controls[index];
        let held = |slot: usize| {
            control
                .keys
                .get(slot)
                .is_some_and(|key| self.down.contains(&Trigger::Key(*key)))
        };
        let x = f32::from(u8::from(held(3))) - f32::from(u8::from(held(1)));
        let y = f32::from(u8::from(held(2))) - f32::from(u8::from(held(0)));
        let length = (x * x + y * y).sqrt();
        let (centre_x, centre_y) = self.origin[index].unwrap_or_else(|| self.point(index));
        let reach = control.radius * self.size.0.min(self.size.1);
        let (x, y) = if length > 0.0 {
            (x / length, y / length)
        } else {
            // No key leans it: the controller's stick does, as far as it leans.
            let (x, y) = self.stick(control.pad_stick);
            let length = (x * x + y * y).sqrt();
            if length > 1.0 {
                (x / length, y / length)
            } else {
                (x, y)
            }
        };
        if x == 0.0 && y == 0.0 {
            return (centre_x, centre_y);
        }
        let (x, y) = if control.mode == JOYSTICK_EIGHT_WAY {
            eight_way(x, y)
        } else {
            (x, y)
        };
        (
            (centre_x + x * reach).clamp(0.0, self.size.0),
            (centre_y + y * reach).clamp(0.0, self.size.1),
        )
    }

    /// Where a floating joystick starts: the pointer, when it is inside the joystick's circle;
    /// `None` for a fixed one, or with the pointer outside.
    fn floating_origin(&self, index: usize) -> Option<(f32, f32)> {
        if self.map.controls[index].mode != JOYSTICK_FLOATING {
            return None;
        }
        let at = self.pointer?;
        let centre = self.point(index);
        let (dx, dy) = (at.0 - centre.0, at.1 - centre.1);
        ((dx * dx + dy * dy).sqrt() <= self.reach(index)).then_some(at)
    }

    /// Where the controllers lean `stick`, past the dead zone: the one that leans it most.
    fn stick(&self, stick: u32) -> (f32, f32) {
        self.pads
            .iter()
            .map(|pad| pad.stick(stick))
            .max_by(|a, b| {
                (a.0 * a.0 + a.1 * a.1)
                    .partial_cmp(&(b.0 * b.0 + b.1 * b.1))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or((0.0, 0.0))
    }

    /// Whether control `index` is worked now: a key, button or controller button of it is
    /// down, a stick leans it, or its touch is down. The hints light it.
    pub fn lit(&self, index: usize) -> bool {
        let Some(control) = self.map.controls.get(index) else {
            return false;
        };
        control
            .triggers()
            .iter()
            .any(|trigger| self.down.contains(trigger))
            || self.touching.get(index).is_some_and(Option::is_some)
            || (control.pad_stick != PAD_STICK_NONE && self.stick(control.pad_stick) != (0.0, 0.0))
    }

    /// A joystick's sides that are pressed now (up, left, down, right), and where its knob
    /// stands from its centre, as a fraction of its radius on each axis (-1 to 1): toward the
    /// pressed side, or between two for a diagonal.
    pub fn joystick_state(&self, index: usize) -> ([bool; 4], (f32, f32)) {
        let Some(control) = self.map.controls.get(index) else {
            return ([false; 4], (0.0, 0.0));
        };
        if control.kind != ControlKind::Joystick || !self.active() {
            return ([false; 4], (0.0, 0.0));
        }
        let mut sides = [false; 4];
        for (slot, side) in sides.iter_mut().enumerate() {
            *side = control
                .keys
                .get(slot)
                .is_some_and(|key| self.down.contains(&Trigger::Key(*key)));
        }
        let (stick_x, stick_y) = self.stick(control.pad_stick);
        if sides == [false; 4] && (stick_x, stick_y) != (0.0, 0.0) {
            sides = [
                stick_y < -PAD_DEAD_ZONE,
                stick_x < -PAD_DEAD_ZONE,
                stick_y > PAD_DEAD_ZONE,
                stick_x > PAD_DEAD_ZONE,
            ];
        }
        let reach = control.radius * self.size.0.min(self.size.1);
        if reach <= 0.0 {
            return (sides, (0.0, 0.0));
        }
        let centre = self.point(index);
        let at = self.joystick_point(index);
        (
            sides,
            (
                ((at.0 - centre.0) / reach).clamp(-1.0, 1.0),
                ((at.1 - centre.1) / reach).clamp(-1.0, 1.0),
            ),
        )
    }

    /// The keys macro steps pressed since the last call, in order: the window sends each to
    /// the app as a key press and release.
    pub fn take_keys(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.keys_out)
    }

    /// Plays control `index`'s macro from its first step.
    fn play_macro(&mut self, index: usize, now: Instant, out: &mut Vec<Touch>) {
        self.lift_now(index, out);
        let pointer_id = Self::pointer(index);
        let steps = self.map.controls[index].steps.clone();
        let mut at = now;
        for step in steps.iter().take(MAX_MACRO_STEPS) {
            at += Duration::from_millis(u64::from(step.delay_ms.min(MAX_MACRO_DELAY_MS)));
            if step.key != 0 {
                if at <= now {
                    self.keys_out.push(step.key);
                } else {
                    self.pending_keys.push((at, index, step.key));
                }
                continue;
            }
            let point = (step.x * self.size.0, step.y * self.size.1);
            for phase in [TouchPhase::Down, TouchPhase::Up] {
                let touch = Touch {
                    pointer_id,
                    phase,
                    x: point.0,
                    y: point.1,
                };
                if at <= now {
                    out.push(self.touch(index, phase, point));
                } else {
                    self.pending.push(Pending { at, touch });
                }
            }
        }
    }

    /// A controller's state changed (`connected` false: it went away, and lets go of all it
    /// held): its buttons press and release the controls they work, as keys do, and its sticks
    /// lean the joysticks and turn the mouse view that take them. The touches to send now.
    pub fn pad(&mut self, input: PadInput, connected: bool, now: Instant) -> Vec<Touch> {
        let mut out = Vec::new();
        let before = self
            .pads
            .iter()
            .find(|pad| pad.pad_id == input.pad_id)
            .copied()
            .unwrap_or(PadInput {
                pad_id: input.pad_id,
                ..PadInput::default()
            });
        let input = if connected {
            input
        } else {
            PadInput {
                pad_id: input.pad_id,
                ..PadInput::default()
            }
        };
        self.pads.retain(|pad| pad.pad_id != input.pad_id);
        if connected {
            self.pads.push(input);
        }
        let other_buttons: u32 = self
            .pads
            .iter()
            .map(|pad| pad.buttons)
            .fold(0, |a, b| a | b)
            & !input.buttons;
        let changed = before.buttons ^ input.buttons;
        for bit in PAD_BUTTONS {
            if changed & bit == 0 || other_buttons & bit != 0 {
                continue;
            }
            let down = input.buttons & bit != 0;
            if let Some(touches) = self.press(Trigger::Pad(bit), down, now) {
                out.extend(touches);
            }
        }
        if !self.active() {
            return out;
        }
        for index in 0..self.map.controls.len() {
            let control = &self.map.controls[index];
            if control.kind != ControlKind::Joystick || control.pad_stick == PAD_STICK_NONE {
                continue;
            }
            let keys_down = control
                .keys
                .iter()
                .any(|key| self.down.contains(&Trigger::Key(*key)));
            if keys_down {
                // The keys lean it now; the stick waits until they let go.
                continue;
            }
            let leaning = self.stick(control.pad_stick) != (0.0, 0.0);
            match (leaning, self.touching[index].is_some()) {
                (true, was) => {
                    if !was {
                        let centre = self.point(index);
                        out.push(self.touch(index, TouchPhase::Down, centre));
                    }
                    let point = self.joystick_point(index);
                    if self.touching[index] != Some(point) {
                        out.push(self.touch(index, TouchPhase::Move, point));
                    }
                }
                (false, true) => self.lift_now(index, &mut out),
                (false, false) => {}
            }
        }
        self.view_stick_next = self.view_stick_leans().then_some(now + PAD_VIEW_STEP);
        out
    }

    /// Whether a stick leans the mouse view now, so it turns on as time passes.
    fn view_stick_leans(&self) -> bool {
        self.map.view_control().is_some_and(|index| {
            let stick = self.map.controls[index].pad_stick;
            stick != PAD_STICK_NONE && self.active() && self.stick(stick) != (0.0, 0.0)
        })
    }

    /// The mouse view's touch moved by a leaning stick, one step: as the mouse's motion moves
    /// it, by the stick's lean times [`PAD_VIEW_SPEED`]. A stick works the view whether or not
    /// its shortcut has it on, since it takes nothing from the mouse.
    fn view_stick_step(&mut self, out: &mut Vec<Touch>) {
        let Some(index) = self.map.view_control() else {
            return;
        };
        let (x, y) = self.stick(self.map.controls[index].pad_stick);
        let on = self.view_on;
        self.view_on = true;
        out.extend(self.view_motion(x * PAD_VIEW_SPEED, y * PAD_VIEW_SPEED));
        self.view_on = on;
    }

    /// A key or mapped mouse button went down (`down`) or up. `None` when the mapper does not
    /// take it, so it reaches the app as it is; otherwise the touches to send now (perhaps
    /// none, for a key's repeats).
    pub fn press(&mut self, trigger: Trigger, down: bool, now: Instant) -> Option<Vec<Touch>> {
        if let Some(at) = self
            .released_unseen
            .iter()
            .position(|known| *known == trigger)
        {
            self.released_unseen.remove(at);
            if !down {
                // The release of a key held when the map's touches ended: still the mapper's,
                // and it lifts nothing, since nothing of it is down.
                return Some(Vec::new());
            }
            // Pressed again (or repeating after the window got the focus back): a press like
            // any other from here.
        }
        let taken = self.down.contains(&trigger);
        if !down {
            if !taken {
                return None;
            }
            self.down.retain(|known| *known != trigger);
            let mut out = Vec::new();
            if let Some(index) = self.map.control_of(trigger) {
                self.released(index, now, &mut out);
            }
            return Some(out);
        }
        if taken {
            // A repeat of a key the mapper holds.
            return Some(Vec::new());
        }
        if !self.active() {
            return None;
        }
        let index = self.map.control_of(trigger)?;
        self.down.push(trigger);
        let mut out = Vec::new();
        if matches!(
            self.map.controls[index].kind,
            ControlKind::Hold | ControlKind::Repeat
        ) && self.held[index].is_some()
        {
            // Another key of the same control holds it already: this one keeps it held too.
            return Some(out);
        }
        match self.map.controls[index].kind {
            ControlKind::Tap => self.tap(index, &mut out),
            ControlKind::Hold => {
                self.lift_now(index, &mut out);
                let point = self.point(index);
                out.push(self.touch(index, TouchPhase::Down, point));
                self.held[index] = Some(Held::Down {
                    x: point.0,
                    y: point.1,
                });
            }
            ControlKind::Swipe => self.swipe(index, now, &mut out),
            ControlKind::Repeat => {
                let interval = self.interval(index);
                self.tap(index, &mut out);
                self.held[index] = Some(Held::Repeating {
                    next: now + interval,
                });
            }
            ControlKind::Joystick => {
                if self.touching[index].is_none() {
                    self.origin[index] = self.floating_origin(index);
                }
                let point = self.joystick_point(index);
                if self.touching[index].is_none() {
                    // The finger lands on the centre and then moves, as a player's would, so
                    // the game sees a drag.
                    let centre = self.origin[index].unwrap_or_else(|| self.point(index));
                    out.push(self.touch(index, TouchPhase::Down, centre));
                }
                out.push(self.touch(index, TouchPhase::Move, point));
                self.held[index] = Some(Held::Down {
                    x: point.0,
                    y: point.1,
                });
            }
            // No key works a mouse view; its shortcut and the mouse's motion do.
            ControlKind::MouseView => {}
            ControlKind::Macro => self.play_macro(index, now, &mut out),
            ControlKind::Fire => {
                let control = &self.map.controls[index];
                let fire = (
                    (control.x + control.dx).clamp(0.0, 1.0) * self.size.0,
                    (control.y + control.dy).clamp(0.0, 1.0) * self.size.1,
                );
                // The fire button has a pointer of its own: the view's touch stays down.
                let second = MAX_CONTROLS + index;
                if let Some(at) = self.touching[second] {
                    out.push(self.touch(second, TouchPhase::Up, at));
                }
                out.push(self.touch(second, TouchPhase::Down, fire));
                out.push(self.touch(second, TouchPhase::Up, fire));
            }
            ControlKind::Skill => {
                self.lift_now(index, &mut out);
                let button = self.point(index);
                out.push(self.touch(index, TouchPhase::Down, button));
                let to = self.skill_point(index);
                if to != button {
                    out.push(self.touch(index, TouchPhase::Move, to));
                }
                self.held[index] = Some(Held::Down { x: to.0, y: to.1 });
            }
            ControlKind::Scroll => {
                let control = &self.map.controls[index];
                let in_way = trigger == Trigger::Mouse(WHEEL_DOWN)
                    || (control.keys.len() > 1 && trigger == Trigger::Key(control.keys[1]));
                self.scroll(index, !in_way, now, &mut out);
            }
            ControlKind::Tilt => self.tilt(index, &mut out),
            // The wheel opens; its release taps what the pointer picks.
            ControlKind::Wheel => {}
        }
        Some(out)
    }

    /// A mouse button went down (`down`) or up, as [`TouchMapper::press`] takes a key.
    /// `view_has_mouse` says whether the window's pointer is locked for the mouse view now
    /// ([`crate::pointer_lock::PointerLock::view_has_mouse`]). The left button presses its
    /// control only then: with the mouse view off, or while an app of the window holds pointer
    /// capture, a left press is the app's (`None`), as a click or as the captured mouse's
    /// button, and so is its release.
    pub fn mouse(
        &mut self,
        button: u32,
        down: bool,
        view_has_mouse: bool,
        now: Instant,
    ) -> Option<Vec<Touch>> {
        let trigger = Trigger::Mouse(button);
        if button == WHEEL_UP || button == WHEEL_DOWN {
            // A turn of the wheel has no release: it presses its control and lets go at once.
            if !down {
                return None;
            }
            let mut out = self.press(trigger, true, now)?;
            out.extend(self.press(trigger, false, now).unwrap_or_default());
            return Some(out);
        }
        if button == LEFT_BUTTON && down && !(self.view_on && view_has_mouse) {
            // A release the map still waited for after its control let go is not the map's
            // once the button is the app's again: the app hears this press, and its release.
            self.released_unseen.retain(|known| *known != trigger);
            return None;
        }
        self.press(trigger, down, now)
    }

    /// The left button's control lets go while the button may still be down: the mouse view
    /// turned off, or an app took the mouse from it. Its touch lifts as if the button came up,
    /// and the button's release, if it comes, is still the map's.
    fn left_let_go(&mut self, out: &mut Vec<Touch>) {
        let trigger = Trigger::Mouse(LEFT_BUTTON);
        if !self.down.contains(&trigger) {
            return;
        }
        self.down.retain(|known| *known != trigger);
        if let Some(index) = self.map.control_of(trigger) {
            self.released(index, Instant::now(), out);
        }
        if !self.released_unseen.contains(&trigger) {
            self.released_unseen.push(trigger);
        }
    }

    /// Whether the mouse view is on.
    pub fn view_on(&self) -> bool {
        self.view_on
    }

    /// Turns the mouse view on or off, as its shortcut does: the touches to send now. It turns
    /// on only while the map is active and has a mouse view; off lifts its touch.
    pub fn set_view(&mut self, on: bool) -> Vec<Touch> {
        let mut out = Vec::new();
        if on {
            self.view_on = self.active() && self.map.view_control().is_some();
        } else {
            self.view_on = false;
            self.view_lost(&mut out);
            self.left_let_go(&mut out);
        }
        out
    }

    /// The mouse view lost the mouse's motion for a while (an app of the window took pointer
    /// capture): its touch lifts, and the next motion presses it again at the centre. It stays
    /// on. The left button's control lets go too: the button is the app's while it holds the
    /// mouse.
    pub fn view_paused(&mut self) -> Vec<Touch> {
        let mut out = Vec::new();
        self.view_lost(&mut out);
        self.left_let_go(&mut out);
        out
    }

    fn view_lost(&mut self, out: &mut Vec<Touch>) {
        if let Some(index) = self.map.view_control() {
            self.lift_now(index, out);
        }
    }

    /// The mouse moved by (`dx`, `dy`) of its own counts while the mouse view has its motion:
    /// the touches that drag the view's touch by the motion times its sensitivity. The first
    /// motion presses at the area's centre. A motion that would leave the area (its circle,
    /// within the window) moves the touch to the edge, lifts it there, presses again at the
    /// centre and goes on with the rest of the motion from there.
    pub fn view_motion(&mut self, dx: f32, dy: f32) -> Vec<Touch> {
        let mut out = Vec::new();
        let Some(index) = self.map.view_control() else {
            return out;
        };
        if !self.view_on || !self.active() || self.size.0 <= 0.0 || self.size.1 <= 0.0 {
            return out;
        }
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return out;
        }
        let sensitivity = self.map.controls[index]
            .sensitivity
            .clamp(MIN_SENSITIVITY, MAX_SENSITIVITY);
        let centre = self.point(index);
        let radius = self.map.controls[index]
            .radius
            .clamp(MIN_RADIUS, MAX_RADIUS)
            * self.size.0.min(self.size.1);
        let mut motion = (dx * sensitivity, dy * sensitivity);
        let mut from = match self.touching[index] {
            Some(at) => at,
            None => {
                out.push(self.touch(index, TouchPhase::Down, centre));
                centre
            }
        };
        for _ in 0..=MAX_VIEW_WRAPS {
            let to = (from.0 + motion.0, from.1 + motion.1);
            match view_exit(centre, radius, self.size, from, to) {
                None => {
                    out.push(self.touch(index, TouchPhase::Move, to));
                    return out;
                }
                // At the centre and still no room this way (a centre on the window's edge):
                // nothing to drag toward.
                Some(part) if part <= 0.0 && from == centre => return out,
                Some(part) => {
                    let edge = (from.0 + motion.0 * part, from.1 + motion.1 * part);
                    if edge != from {
                        out.push(self.touch(index, TouchPhase::Move, edge));
                    }
                    out.push(self.touch(index, TouchPhase::Up, edge));
                    out.push(self.touch(index, TouchPhase::Down, centre));
                    motion = (motion.0 * (1.0 - part), motion.1 * (1.0 - part));
                    from = centre;
                    if motion.0.abs() < f32::EPSILON && motion.1.abs() < f32::EPSILON {
                        return out;
                    }
                }
            }
        }
        // The rest of a motion far larger than the area is dropped: the touch waits at the
        // centre for the next.
        out
    }

    fn interval(&self, index: usize) -> Duration {
        Duration::from_millis(u64::from(
            self.map.controls[index]
                .interval_ms
                .clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS),
        ))
    }

    fn released(&mut self, index: usize, _now: Instant, out: &mut Vec<Touch>) {
        let still_down = self.map.controls[index]
            .triggers()
            .iter()
            .any(|trigger| self.down.contains(trigger));
        match self.map.controls[index].kind {
            // A tap, a swipe and a macro finish on their own; no key works a mouse view.
            ControlKind::Tap
            | ControlKind::Swipe
            | ControlKind::MouseView
            | ControlKind::Macro
            | ControlKind::Fire
            | ControlKind::Scroll => {}
            ControlKind::Skill if still_down => {}
            ControlKind::Skill => {
                self.held[index] = None;
                self.lift_now(index, out);
            }
            ControlKind::Tilt => self.tilt(index, out),
            ControlKind::Wheel if still_down => {}
            ControlKind::Wheel => {
                if let Some(pick) = self.wheel_pick(index) {
                    let (x, y) = self.point(index);
                    let reach = self.reach(index);
                    let (ux, uy) = [(0.0, -1.0), (-1.0, 0.0), (0.0, 1.0), (1.0, 0.0)][pick];
                    let at = (
                        (x + ux * reach).clamp(0.0, self.size.0),
                        (y + uy * reach).clamp(0.0, self.size.1),
                    );
                    self.tap_at(index, at, out);
                }
            }
            // Another key of the control is still down and keeps it held.
            ControlKind::Hold | ControlKind::Repeat if still_down => {}
            ControlKind::Hold => {
                self.held[index] = None;
                self.lift_now(index, out);
            }
            ControlKind::Repeat => {
                // The last tap has lifted; no new one starts.
                self.held[index] = None;
            }
            ControlKind::Joystick => {
                let any_down = self.map.controls[index]
                    .keys
                    .iter()
                    .any(|key| self.down.contains(&Trigger::Key(*key)));
                if any_down {
                    let point = self.joystick_point(index);
                    out.push(self.touch(index, TouchPhase::Move, point));
                    self.held[index] = Some(Held::Down {
                        x: point.0,
                        y: point.1,
                    });
                } else {
                    self.held[index] = None;
                    self.lift_now(index, out);
                }
            }
        }
    }

    /// The touches that are due by `now`: a swipe's steps, a repeat's next tap.
    pub fn tick(&mut self, now: Instant) -> Vec<Touch> {
        let mut out = Vec::new();
        self.pending_keys.sort_by_key(|(at, _, _)| *at);
        while self
            .pending_keys
            .first()
            .is_some_and(|(at, _, _)| *at <= now)
        {
            let (_, _, key) = self.pending_keys.remove(0);
            self.keys_out.push(key);
        }
        if self.view_stick_next.is_some_and(|next| next <= now) {
            self.view_stick_step(&mut out);
            self.view_stick_next = self.view_stick_leans().then_some(now + PAD_VIEW_STEP);
        }
        self.pending.sort_by_key(|pending| pending.at);
        while self.pending.first().is_some_and(|first| first.at <= now) {
            let pending = self.pending.remove(0);
            let index = (pending.touch.pointer_id - FIRST_POINTER_ID) as usize;
            if index < self.touching.len() {
                out.push(self.touch(
                    index,
                    pending.touch.phase,
                    (pending.touch.x, pending.touch.y),
                ));
            }
        }
        for index in 0..self.held.len() {
            if let Some(Held::Repeating { next }) = self.held[index] {
                if next <= now {
                    let interval = self.interval(index);
                    self.tap(index, &mut out);
                    // A late tick does not make up the taps it missed.
                    let base = now
                        .checked_sub(interval)
                        .map_or(next, |early| next.max(early));
                    self.held[index] = Some(Held::Repeating {
                        next: base + interval,
                    });
                }
            }
        }
        out
    }

    /// When [`TouchMapper::tick`] has something to do next, if anything.
    pub fn next_due(&self) -> Option<Instant> {
        let pending = self.pending.iter().map(|pending| pending.at);
        let keys = self.pending_keys.iter().map(|(at, _, _)| *at);
        let repeats = self.held.iter().filter_map(|held| match held {
            Some(Held::Repeating { next }) => Some(*next),
            _ => None,
        });
        pending
            .chain(keys)
            .chain(repeats)
            .chain(self.view_stick_next)
            .min()
    }

    /// Ends the map's touches for `why`: the touches to send now. Every event but
    /// [`MapEnd::MouseLost`] lifts every touch, drops what was still to come (a swipe's steps,
    /// a repeat's taps), turns the mouse view off and lets go of every key and button the
    /// mapper holds:
    /// their releases, if they come, are still the mapper's, but a key works nothing again
    /// until it is pressed again. [`MapEnd::MouseLost`] does that for the mouse buttons alone,
    /// whose releases will not come; it leaves the mouse view, which is the mouse's motion and
    /// not a button, as it is (a window lets go of the mouse after each mapped button too).
    pub fn end(&mut self, why: MapEnd) -> Vec<Touch> {
        match why {
            MapEnd::FocusLost
            | MapEnd::SystemLoop
            | MapEnd::EditorOpened
            | MapEnd::WindowClosed
            | MapEnd::Minimized => self.release_all(),
            MapEnd::MouseLost => {
                let mut out = Vec::new();
                let buttons: Vec<Trigger> = self
                    .down
                    .iter()
                    .copied()
                    .filter(|trigger| matches!(trigger, Trigger::Mouse(_)))
                    .collect();
                self.released_unseen
                    .retain(|trigger| !matches!(trigger, Trigger::Mouse(_)));
                for button in buttons {
                    self.down.retain(|known| *known != button);
                    if let Some(index) = self.map.control_of(button) {
                        // A tap and a swipe finish on their own; a hold or a repeat ends as if
                        // the button came up.
                        self.released(index, Instant::now(), &mut out);
                    }
                }
                out
            }
        }
    }

    /// Lifts every touch at once, turns the mouse view off and lets go of every key it holds.
    fn release_all(&mut self) -> Vec<Touch> {
        let mut out = Vec::new();
        self.view_on = false;
        self.pending.clear();
        self.pending_keys.clear();
        self.view_stick_next = None;
        // A controller's buttons still held work nothing until pressed again, as keys.
        for pad in &mut self.pads {
            *pad = PadInput {
                pad_id: pad.pad_id,
                ..PadInput::default()
            };
        }
        self.held.fill(None);
        self.origin.fill(None);
        dsx_hal::sensors::tilt().set(0.0);
        for index in 0..self.touching.len() {
            if let Some(at) = self.touching[index] {
                out.push(self.touch(index, TouchPhase::Up, at));
            }
        }
        for trigger in self.down.drain(..) {
            if !self.released_unseen.contains(&trigger) {
                self.released_unseen.push(trigger);
            }
        }
        out
    }

    /// Whether `trigger` is a key or button the mapper holds, whose release is its own.
    pub fn holds(&self, trigger: Trigger) -> bool {
        self.down.contains(&trigger) || self.released_unseen.contains(&trigger)
    }

    /// Whether any touch of the map is down now.
    pub fn touching(&self) -> bool {
        self.touching.iter().any(Option::is_some)
    }

    /// Whether the mapper holds a mouse button, whose release the window must hear.
    pub fn holds_mouse(&self) -> bool {
        self.down
            .iter()
            .any(|trigger| matches!(trigger, Trigger::Mouse(_)))
    }
}

/// How far along the way from `from` to `to` (0 to 1) a mouse view's touch leaves its area:
/// the circle of `radius` around `centre`, within a window of `size`. `None` when `to` is still
/// inside; 0 when `from` already is not (the window became smaller under the touch).
fn view_exit(
    centre: (f32, f32),
    radius: f32,
    size: (f32, f32),
    from: (f32, f32),
    to: (f32, f32),
) -> Option<f32> {
    let inside = |(x, y): (f32, f32)| {
        let (ox, oy) = (x - centre.0, y - centre.1);
        ox * ox + oy * oy <= radius * radius
            && (0.0..=size.0).contains(&x)
            && (0.0..=size.1).contains(&y)
    };
    if !inside(from) {
        return Some(0.0);
    }
    if inside(to) {
        return None;
    }
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    // The circle: |from - centre + t d| = radius, at the root past `from`.
    let (ox, oy) = (from.0 - centre.0, from.1 - centre.1);
    let a = dx * dx + dy * dy;
    let b = 2.0 * (ox * dx + oy * dy);
    let c = ox * ox + oy * oy - radius * radius;
    let mut part: f32 = 1.0;
    if a > 0.0 {
        let root = ((-b + (b * b - 4.0 * a * c).max(0.0).sqrt()) / (2.0 * a)).clamp(0.0, 1.0);
        part = part.min(root);
    }
    // The window's sides.
    for (start, step, end) in [(from.0, dx, size.0), (from.1, dy, size.1)] {
        if step > 0.0 && start + step > end {
            part = part.min((end - start) / step);
        } else if step < 0.0 && start + step < 0.0 {
            part = part.min(-start / step);
        }
    }
    Some(part.clamp(0.0, 1.0))
}

/// The part of a control the pointer is on, in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorPart {
    /// The control's mark: dragging it moves the control.
    Body,
    /// The ring at the mark's edge: dragging it resizes the control.
    Edge,
    /// A swipe's end: dragging it sets the swipe's direction and distance.
    SwipeEnd,
}

/// The control and part of it at `point` (client pixels) of a window of `size`, in the editor:
/// the topmost (last) control whose part is there. A swipe's end is looked at first, then the
/// edges, then the bodies, so a small control is never hidden by a large one's body.
pub fn editor_hit(
    map: &KeyMap,
    size: (f32, f32),
    point: (f32, f32),
    scale: f32,
) -> Option<(usize, EditorPart)> {
    let smaller = size.0.min(size.1);
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    // The band that resizes straddles the drawn outline, as far out as in.
    let edge_width = (smaller * 0.012).max(EDGE_BAND * scale);
    let distance = |x: f32, y: f32| ((point.0 - x).powi(2) + (point.1 - y).powi(2)).sqrt();
    for (index, control) in map.controls.iter().enumerate().rev() {
        if matches!(control.kind, ControlKind::Swipe | ControlKind::Fire) {
            let end = (
                (control.x + control.dx) * size.0,
                (control.y + control.dy) * size.1,
            );
            // An aim and fire's button is drawn larger than a swipe's arrow head.
            let reach = if control.kind == ControlKind::Fire {
                18.0 * scale
            } else {
                edge_width * 1.5
            };
            if distance(end.0, end.1) <= reach {
                return Some((index, EditorPart::SwipeEnd));
            }
        }
    }
    // How far the point is from the centre, and the outline's reach, in the shape the mark is
    // drawn in: a ring for a joystick and a mouse view, a square for the others, no smaller
    // than the smallest mark.
    let reach = |control: &KeyControl| -> (f32, f32) {
        let (cx, cy) = (control.x * size.0, control.y * size.1);
        let radius = (control.radius * smaller).max(MARK_RADIUS_MIN);
        if drawn_round(control.kind) {
            (distance(cx, cy), radius)
        } else {
            let from = (point.0 - cx).abs().max((point.1 - cy).abs());
            (from, radius.max(MARK_HALF_MIN * scale))
        }
    };
    for (index, control) in map.controls.iter().enumerate().rev() {
        let (from_centre, outline) = reach(control);
        if (from_centre - outline).abs() <= edge_width {
            return Some((index, EditorPart::Edge));
        }
    }
    // A mouse view's area is large and lies under the controls inside it: their bodies come
    // first.
    for views in [false, true] {
        for (index, control) in map.controls.iter().enumerate().rev() {
            if control.kind.is_view() != views {
                continue;
            }
            let (from_centre, outline) = reach(control);
            if from_centre < outline {
                return Some((index, EditorPart::Body));
            }
        }
    }
    None
}

/// Half the width of the band at a mark's outline that resizes it, in pixels at 96 dpi.
pub const EDGE_BAND: f32 = 6.0;

/// The smallest radius a mark is drawn with, in pixels.
pub const MARK_RADIUS_MIN: f32 = 4.0;

/// The smallest half side a square mark is drawn with, in pixels at 96 dpi.
pub const MARK_HALF_MIN: f32 = 14.0;

/// Whether a control's mark is drawn as a ring (a joystick, a mouse view); the others are
/// squares.
pub fn drawn_round(kind: ControlKind) -> bool {
    matches!(
        kind,
        ControlKind::Joystick
            | ControlKind::MouseView
            | ControlKind::Fire
            | ControlKind::Skill
            | ControlKind::Wheel
    )
}

/// `control` as `part` of it is dragged to `point` (client pixels) of a window of `size`,
/// starting from `start` as it was when the drag began and the pointer at `from`.
pub fn editor_drag(
    start: &KeyControl,
    part: EditorPart,
    size: (f32, f32),
    from: (f32, f32),
    point: (f32, f32),
) -> KeyControl {
    let mut control = start.clone();
    if size.0 <= 0.0 || size.1 <= 0.0 {
        return control;
    }
    let smaller = size.0.min(size.1);
    match part {
        EditorPart::Body => {
            control.x = (start.x + (point.0 - from.0) / size.0).clamp(0.0, 1.0);
            control.y = (start.y + (point.1 - from.1) / size.1).clamp(0.0, 1.0);
            // A swipe keeps its end inside the window.
            control.dx = control.dx.clamp(-control.x, 1.0 - control.x);
            control.dy = control.dy.clamp(-control.y, 1.0 - control.y);
        }
        EditorPart::Edge => {
            let centre = (start.x * size.0, start.y * size.1);
            let reach = if drawn_round(start.kind) {
                ((point.0 - centre.0).powi(2) + (point.1 - centre.1).powi(2)).sqrt()
            } else {
                // A square grows from the side or the corner that is dragged.
                (point.0 - centre.0).abs().max((point.1 - centre.1).abs())
            };
            control.radius = (reach / smaller).clamp(MIN_RADIUS, MAX_RADIUS);
        }
        EditorPart::SwipeEnd => {
            let end_x = (point.0 / size.0).clamp(0.0, 1.0);
            let end_y = (point.1 / size.1).clamp(0.0, 1.0);
            control.dx = end_x - start.x;
            control.dy = end_y - start.y;
            if control.dx == 0.0 && control.dy == 0.0 {
                control.dy = start.dy;
                control.dx = start.dx;
            }
        }
    }
    control
}

/// The intervals the editor offers a repeat control, in milliseconds.
pub const REPEAT_CHOICES: [u32; 4] = [50, 100, 200, 500];

/// The sensitivities the editor offers a mouse view, in hundredths (100 is one touch pixel for
/// each count of the mouse).
pub const SENSITIVITY_CHOICES: [u32; 6] = [25, 50, 100, 150, 200, 400];

/// A sensitivity in hundredths as the control keeps it.
pub fn sensitivity_of(hundredths: u32) -> f32 {
    (hundredths as f32 / 100.0).clamp(MIN_SENSITIVITY, MAX_SENSITIVITY)
}

/// A control's sensitivity in hundredths, as the editor's choices name it.
pub fn sensitivity_hundredths(sensitivity: f32) -> u32 {
    (sensitivity * 100.0).round().max(0.0) as u32
}

/// How a sensitivity is written beside its control: "x1.5", with no needless zeros.
pub fn sensitivity_label(sensitivity: f32) -> String {
    let hundredths = sensitivity_hundredths(sensitivity);
    let whole = hundredths / 100;
    let part = hundredths % 100;
    if part == 0 {
        format!("\u{d7}{whole}")
    } else if part % 10 == 0 {
        format!("\u{d7}{whole}.{}", part / 10)
    } else {
        format!("\u{d7}{whole}.{part:02}")
    }
}

/// One control as the window draws it over the game: where, how large, and its label, in the
/// window's client pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub index: usize,
    pub kind: ControlKind,
    pub centre: (f32, f32),
    pub radius: f32,
    pub label: String,
    /// Whether the editor has it selected.
    pub selected: bool,
    /// A swipe's end.
    pub swipe_end: Option<(f32, f32)>,
    /// Whether it has a key or button yet.
    pub assigned: bool,
    /// Whether it shares a key or button with another control ([`KeyMap::conflicts`]).
    pub conflict: bool,
    /// Whether the user works it now: it lights.
    pub lit: bool,
    /// A joystick's four keys as written inside its ring (up, left, down, right); empty for
    /// the other kinds and for a joystick only a stick works.
    pub sides: Vec<String>,
    /// A joystick's sides pressed now (up, left, down, right).
    pub pressed_sides: [bool; 4],
    /// Where a joystick's knob stands from its centre, as a fraction of its radius.
    pub knob: (f32, f32),
    /// What the mark says below its key: the controller's buttons or stick, a repeat's
    /// interval, a macro's step count.
    pub detail: String,
    /// How a joystick works, as its caption names it after its kind ("Fixed"); empty for
    /// the other kinds and until the window names it.
    pub mode: String,
    /// The control's own mode ([`KeyControl::mode`]).
    pub control_mode: u32,
    /// Whether a skill wheel is open (its key is down), and the option the pointer picks.
    pub wheel_open: bool,
    pub wheel_pick: Option<usize>,
    /// The name the user gave the control, its opacity ([`KeyControl::opacity`]), and whether
    /// its hint is hidden while playing.
    pub name: String,
    pub opacity: u32,
    pub hint_hidden: bool,
}

/// What a mark says below its key ([`Mark::detail`]).
fn mark_detail(control: &KeyControl) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !control.pad_buttons.is_empty() && !control.keys.is_empty() {
        parts.push(
            control
                .pad_buttons
                .iter()
                .map(|bit| pad_label(*bit))
                .collect::<Vec<_>>()
                .join("/"),
        );
    }
    if control.pad_stick != PAD_STICK_NONE {
        parts.push(stick_label(control.pad_stick).to_string());
    }
    match control.kind {
        ControlKind::Repeat => parts.push(format!("{} ms", control.interval_ms)),
        ControlKind::Macro => parts.push(format!("{} \u{25b8}", control.steps.len())),
        ControlKind::MouseView | ControlKind::Fire => {
            parts.push(sensitivity_label(control.sensitivity))
        }
        _ => {}
    }
    parts.join(" ")
}

/// The marks of `map`'s controls over a frame at `origin` of `size` (client pixels), with the
/// control at `selected` marked so. None is lit; the window lights what the user works
/// ([`TouchMapper::lit`]).
pub fn marks(
    map: &KeyMap,
    origin: (f32, f32),
    size: (f32, f32),
    selected: Option<usize>,
) -> Vec<Mark> {
    let smaller = size.0.min(size.1);
    let conflicts = map.conflicts();
    map.controls
        .iter()
        .enumerate()
        .map(|(index, control)| Mark {
            index,
            kind: control.kind,
            centre: (origin.0 + control.x * size.0, origin.1 + control.y * size.1),
            radius: (control.radius * smaller).max(4.0),
            label: control_label(control),
            selected: selected == Some(index),
            // A swipe's end, and an aim and fire's fire button.
            swipe_end: matches!(control.kind, ControlKind::Swipe | ControlKind::Fire).then_some((
                origin.0 + (control.x + control.dx) * size.0,
                origin.1 + (control.y + control.dy) * size.1,
            )),
            assigned: control.is_assigned(),
            conflict: conflicts.contains(&index),
            lit: false,
            sides: if control.kind == ControlKind::Joystick && control.keys.len() == 4 {
                control.keys.iter().map(|key| key_label(*key)).collect()
            } else {
                Vec::new()
            },
            pressed_sides: [false; 4],
            knob: (0.0, 0.0),
            detail: mark_detail(control),
            mode: String::new(),
            control_mode: control.mode,
            wheel_open: false,
            wheel_pick: None,
            name: control.name.clone(),
            opacity: control.opacity,
            hint_hidden: control.hint_hidden,
        })
        .collect()
}

/// The direction (`x`, `y`) turned to the nearest of eight (every 45 degrees), as long as it
/// was.
pub fn eight_way(x: f32, y: f32) -> (f32, f32) {
    let length = (x * x + y * y).sqrt();
    if length == 0.0 {
        return (0.0, 0.0);
    }
    let step = std::f32::consts::FRAC_PI_4;
    let angle = (y.atan2(x) / step).round() * step;
    (angle.cos() * length, angle.sin() * length)
}

/// How many key cells a control of `kind` has: a joystick's four sides, a scroll's and a
/// tilt's two ways, none for a mouse view, and one for the others.
pub fn key_slots(kind: ControlKind) -> usize {
    match kind {
        ControlKind::Joystick => 4,
        ControlKind::Scroll | ControlKind::Tilt => 2,
        ControlKind::MouseView => 0,
        _ => 1,
    }
}

/// What a key does in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorKey {
    /// Esc: the edits since the editor opened are dropped and the editor closes.
    Cancel,
    /// Ctrl+S (Command+S): the editor saves what it made and closes.
    Save,
    /// The key changed the map (deleted or assigned a control, undid or redid a change).
    Changed,
    /// Nothing to do (no control selected).
    Nothing,
}

/// The editor's tab: which keys the property panel assigns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditorTab {
    /// Keyboard keys and mouse buttons.
    Keyboard,
    /// A controller's buttons and sticks.
    Gamepad,
}

/// Whether the editor may save now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveCheck {
    /// Nothing stands in the way.
    Ready,
    /// This many controls share a key or button: the editor warns once, and saving again keeps
    /// them, the first control taking the key.
    Conflicts(usize),
}

/// The editor over a game's window: the map being edited, the control selected, the drag
/// under way, and the changes it can undo and redo until it closes. Points are in the frame's
/// own pixels, from its top left; `size` is the frame's.
#[derive(Debug, Clone)]
pub struct KeyMapEditor {
    pub map: KeyMap,
    pub selected: Option<usize>,
    pub tab: EditorTab,
    /// Whether the next key the user presses becomes a key step of the selected macro, rather
    /// than a key that works it.
    pub recording_step: bool,
    /// The key cell that waits for a key: the control's index and the cell's slot (a
    /// joystick's up, left, down or right; a scroll's or tilt's first or second way; 0 for the
    /// others). Keys go to a control only through a cell the user clicked.
    capturing: Option<(usize, usize)>,
    /// The control whose name is being typed.
    naming: Option<usize>,
    /// What the input method is composing into that name, not yet committed.
    composing: String,
    drag: Option<(usize, EditorPart, KeyControl, (f32, f32))>,
    /// The map as it was before each change, the latest last.
    undo: Vec<(KeyMap, Option<usize>)>,
    /// The maps undone, the latest undone last.
    redo: Vec<(KeyMap, Option<usize>)>,
    /// The map as it was when the drag under way began.
    drag_start: Option<KeyMap>,
    /// Whether the user was told of the conflicts the map has now.
    warned: Option<Vec<usize>>,
}

impl KeyMapEditor {
    pub fn new(map: KeyMap) -> KeyMapEditor {
        KeyMapEditor {
            map,
            selected: None,
            tab: EditorTab::Keyboard,
            recording_step: false,
            capturing: None,
            naming: None,
            composing: String::new(),
            drag: None,
            undo: Vec::new(),
            redo: Vec::new(),
            drag_start: None,
            warned: None,
        }
    }

    /// The selected control's key cell that waits for a key, if one does.
    pub fn capturing(&self) -> Option<usize> {
        match (self.capturing, self.selected) {
            (Some((index, slot)), Some(selected)) if index == selected => Some(slot),
            _ => None,
        }
    }

    /// The selected control's key cell `slot` waits for a key, or stops waiting when it was
    /// waiting already. False when nothing is selected or the control has no such cell.
    pub fn capture(&mut self, slot: usize) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        let Some(control) = self.map.controls.get(index) else {
            return false;
        };
        if slot >= key_slots(control.kind) {
            return false;
        }
        self.recording_step = false;
        self.capturing = if self.capturing() == Some(slot) {
            None
        } else {
            Some((index, slot))
        };
        true
    }

    /// Gives the waiting key cell `trigger` and stops waiting; false when no cell waits.
    pub fn captured(&mut self, trigger: Trigger) -> bool {
        let (Some(slot), Some(index)) = (self.capturing(), self.selected) else {
            return false;
        };
        self.capturing = None;
        let Some(control) = self.map.controls.get(index).cloned() else {
            return false;
        };
        let next = match (control.kind, trigger) {
            (ControlKind::Joystick, Trigger::Key(key)) => {
                let mut keys = if control.keys.len() == 4 {
                    control.keys.clone()
                } else {
                    WASD.to_vec()
                };
                // A key the joystick has on another side changes places with this one.
                if let Some(other) = keys.iter().position(|known| *known == key) {
                    keys.swap(other, slot);
                } else {
                    keys[slot] = key;
                }
                Some(keys)
            }
            (kind, Trigger::Key(key)) if kind.is_two_keyed() => {
                let mut keys = control.keys.clone();
                keys.resize(2, 0);
                keys.retain(|known| *known != key);
                keys.resize(2, 0);
                keys[slot] = key;
                if keys[1 - slot] == 0 {
                    keys.retain(|known| *known != 0);
                }
                // The first way stays first: a lone second key keeps its place with no first.
                Some(if slot == 1 && control.keys.is_empty() {
                    vec![key]
                } else {
                    keys
                })
            }
            _ => None,
        };
        match next {
            Some(keys) if keys != control.keys => {
                self.change(index, |control| control.keys = keys);
                true
            }
            Some(_) => true,
            None => self.assign(trigger),
        }
    }

    /// Takes the waiting key cell's key away and stops waiting: Backspace in the cell.
    fn cleared_cell(&mut self) -> bool {
        let (Some(slot), Some(index)) = (self.capturing(), self.selected) else {
            return false;
        };
        self.capturing = None;
        let kind = self.map.controls[index].kind;
        if kind == ControlKind::Joystick {
            // Half a joystick does nothing: its keys stay.
            return false;
        }
        self.change(index, |control| {
            if kind.is_two_keyed() {
                if slot < control.keys.len() {
                    control.keys.remove(slot);
                }
            } else {
                control.keys.clear();
                control.mouse_button = 0;
            }
        })
    }

    /// Keeps the map as it is now for undo, before a change.
    fn changing(&mut self) {
        self.undo.push((self.map.clone(), self.selected));
        self.redo.clear();
    }

    /// Whether there is a change to undo, and one to redo.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Goes back one change; false when there is none.
    pub fn undo(&mut self) -> bool {
        let Some((map, selected)) = self.undo.pop() else {
            return false;
        };
        self.redo
            .push((std::mem::replace(&mut self.map, map), self.selected));
        self.selected = selected.filter(|index| *index < self.map.controls.len());
        self.drag = None;
        self.recording_step = false;
        true
    }

    /// Goes forward again one change undone; false when there is none.
    pub fn redo(&mut self) -> bool {
        let Some((map, selected)) = self.redo.pop() else {
            return false;
        };
        self.undo
            .push((std::mem::replace(&mut self.map, map), self.selected));
        self.selected = selected.filter(|index| *index < self.map.controls.len());
        self.drag = None;
        self.recording_step = false;
        true
    }

    /// The left button went down at `point`: the control there is selected and its drag
    /// begins, or nothing is selected.
    pub fn press(&mut self, point: (f32, f32), size: (f32, f32), scale: f32) {
        self.recording_step = false;
        match editor_hit(&self.map, size, point, scale) {
            Some((index, part)) => {
                self.selected = Some(index);
                self.drag = Some((index, part, self.map.controls[index].clone(), point));
                self.drag_start = Some(self.map.clone());
            }
            None => {
                self.selected = None;
                self.drag = None;
            }
        }
    }

    /// The pointer moved to `point`; true when a drag changed the map.
    pub fn drag_to(&mut self, point: (f32, f32), size: (f32, f32)) -> bool {
        let Some((index, part, start, from)) = &self.drag else {
            return false;
        };
        let moved = editor_drag(start, *part, size, *from, point);
        if self.map.controls.get(*index) == Some(&moved) {
            return false;
        }
        self.map.controls[*index] = moved;
        true
    }

    /// The left button went up: the drag ends, and what it changed is one change to undo.
    pub fn release(&mut self) {
        self.drag = None;
        if let Some(start) = self.drag_start.take() {
            if start != self.map {
                self.undo.push((start, self.selected));
                self.redo.clear();
            }
        }
    }

    /// Whether a drag is under way.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Adds a control of `kind` at `point` and selects it; false when the map is full, or when
    /// it is a second mouse view (the existing one is selected instead).
    pub fn add(&mut self, kind: ControlKind, point: (f32, f32), size: (f32, f32)) -> bool {
        if self.map.controls.len() >= MAX_CONTROLS || size.0 <= 0.0 || size.1 <= 0.0 {
            return false;
        }
        if kind.is_view() {
            if let Some(index) = self.map.view_control() {
                self.selected = Some(index);
                self.drag = None;
                return false;
            }
        }
        self.changing();
        let mut control = KeyControl::new(kind, point.0 / size.0, point.1 / size.1);
        // A swipe keeps its end inside the window.
        control.dy = control.dy.clamp(-control.y, 1.0 - control.y);
        if control.kind == ControlKind::Swipe && control.dy == 0.0 {
            control.dy = 0.2_f32.min(1.0 - control.y);
        }
        self.map.controls.push(control);
        let index = self.map.controls.len() - 1;
        // A joystick starts on W, A, S and D: any other control that had them gives them up.
        if kind == ControlKind::Joystick {
            self.map = self.map.assigned(index, Trigger::Key(WASD[0]));
        }
        self.selected = Some(index);
        self.drag = None;
        self.recording_step = false;
        true
    }

    /// Adds a copy of the selected control beside it, with no keys, and selects the copy;
    /// false when nothing is selected or the map is full. A mouse view has no copy: a map
    /// holds one.
    pub fn duplicate(&mut self) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        let Some(control) = self.map.controls.get(index).cloned() else {
            return false;
        };
        if control.kind.is_view() || self.map.controls.len() >= MAX_CONTROLS {
            return false;
        }
        self.changing();
        let mut copy = control;
        copy.x = (copy.x + 0.04).min(1.0);
        copy.y = (copy.y + 0.04).min(1.0);
        if copy.kind != ControlKind::Joystick {
            copy.keys.clear();
        }
        copy.mouse_button = 0;
        copy.pad_buttons.clear();
        self.map.controls.push(copy);
        self.selected = Some(self.map.controls.len() - 1);
        self.drag = None;
        self.recording_step = false;
        true
    }

    /// Takes every control off the profile being edited, as one change to undo; false when it
    /// has none.
    pub fn reset(&mut self) -> bool {
        if self.map.controls.is_empty() {
            return false;
        }
        self.changing();
        self.map.controls.clear();
        self.selected = None;
        self.drag = None;
        self.recording_step = false;
        true
    }

    /// Puts `imported`'s profile into the map being edited and makes it current, as one change
    /// to undo ([`KeyMap::with_imported`]).
    pub fn import(&mut self, imported: &KeyMap) -> Result<(), String> {
        let map = self.map.with_imported(imported)?;
        self.changing();
        self.map = map;
        self.selected = None;
        self.drag = None;
        self.recording_step = false;
        Ok(())
    }

    /// Moves the control at `index` by `dx` and `dy` of the window, keeping it inside.
    pub fn nudge(&mut self, index: usize, dx: f32, dy: f32) -> bool {
        self.change(index, |control| {
            control.x = (control.x + dx).clamp(0.0, 1.0);
            control.y = (control.y + dy).clamp(0.0, 1.0);
        })
    }

    /// Removes the control at `index`.
    pub fn delete(&mut self, index: usize) {
        if index < self.map.controls.len() {
            self.changing();
            self.map.controls.remove(index);
        }
        self.selected = None;
        self.drag = None;
        self.recording_step = false;
    }

    /// Changes the control at `index` as `change` does, as one change to undo; false when
    /// there is no such control or nothing changed.
    fn change(&mut self, index: usize, change: impl FnOnce(&mut KeyControl)) -> bool {
        let Some(control) = self.map.controls.get(index) else {
            return false;
        };
        let mut changed = control.clone();
        change(&mut changed);
        if &changed == control {
            return false;
        }
        self.changing();
        self.map.controls[index] = changed;
        true
    }

    /// A repeat control's interval.
    pub fn set_interval(&mut self, index: usize, interval_ms: u32) {
        self.change(index, |control| {
            control.interval_ms = interval_ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS)
        });
    }

    /// How control `index` works ([`KeyControl::mode`]), within the modes its kind has.
    pub fn set_mode(&mut self, index: usize, mode: u32) -> bool {
        self.change(index, |control| {
            if mode < control.kind.modes() {
                control.mode = mode;
            }
        })
    }

    /// Makes control `index` larger (`steps` above 0) or smaller by a tenth of its size for
    /// each step, within the sizes a control may have.
    pub fn resize_by(&mut self, index: usize, steps: i32) -> bool {
        self.change(index, |control| {
            let factor = 1.0 + 0.1 * steps as f32;
            control.radius = (control.radius * factor).clamp(MIN_RADIUS, MAX_RADIUS);
            control.placed = true;
        })
    }

    /// Whether the selected control's name is being typed.
    pub fn naming(&self) -> bool {
        self.naming.is_some() && self.naming == self.selected
    }

    /// Starts typing the selected control's name, or stops when it was under way. The name's
    /// change is one step to undo however many characters it took.
    pub fn name(&mut self) -> bool {
        if self.naming() {
            self.end_naming();
            return true;
        }
        let Some(index) = self.selected else {
            return false;
        };
        if index >= self.map.controls.len() {
            return false;
        }
        self.capturing = None;
        self.recording_step = false;
        self.changing();
        self.naming = Some(index);
        self.composing.clear();
        true
    }

    /// Ends typing the name: what the input method was composing stays in it, as an input
    /// method commits its composition when the field loses the focus.
    fn end_naming(&mut self) {
        let composing = std::mem::take(&mut self.composing);
        self.typed(&composing);
        self.naming = None;
    }

    /// What the input method is composing into the name, not yet committed.
    pub fn composing(&self) -> &str {
        if self.naming() {
            &self.composing
        } else {
            ""
        }
    }

    /// The input method's composition in the name is now `text`; empty removes it. False when
    /// no name is being typed.
    pub fn compose(&mut self, text: &str) -> bool {
        if !self.naming() {
            return false;
        }
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if text == self.composing {
            return false;
        }
        self.composing = text;
        true
    }

    /// The input method deletes `count` characters before the name's end (its cursor), as it
    /// does when it corrects what it typed.
    pub fn delete_before(&mut self, count: usize) -> bool {
        let Some(control) = self
            .naming
            .filter(|_| self.naming())
            .and_then(|at| self.map.controls.get_mut(at))
        else {
            return false;
        };
        let keep = control.name.chars().count().saturating_sub(count);
        let before = control.name.len();
        control.name = control.name.chars().take(keep).collect();
        control.name.len() != before
    }

    /// `text` typed into the name being typed: control characters are left out, and the name
    /// stops at [`MAX_NAME`] characters. False when no name is being typed.
    pub fn typed(&mut self, text: &str) -> bool {
        let Some(index) = self.naming.filter(|_| self.naming()) else {
            return false;
        };
        let had_composition = !std::mem::take(&mut self.composing).is_empty();
        let Some(control) = self.map.controls.get_mut(index) else {
            return false;
        };
        let before = control.name.clone();
        for c in text.chars().filter(|c| !c.is_control()) {
            if control.name.chars().count() >= MAX_NAME {
                break;
            }
            control.name.push(c);
        }
        control.name != before || had_composition
    }

    /// Control `index` turned into a control of `kind` where it is: it keeps its place, size,
    /// name, opacity and hint, and the keys the new kind has cells for. False when `kind` is a
    /// view and the map has a view already.
    pub fn set_kind(&mut self, index: usize, kind: ControlKind) -> bool {
        let Some(control) = self.map.controls.get(index) else {
            return false;
        };
        if control.kind == kind {
            return false;
        }
        if kind.is_view()
            && self
                .map
                .controls
                .iter()
                .enumerate()
                .any(|(at, other)| at != index && other.kind.is_view())
        {
            return false;
        }
        let mut next = KeyControl::new(kind, control.x, control.y);
        next.name = control.name.clone();
        next.opacity = control.opacity;
        next.hint_hidden = control.hint_hidden;
        next.placed = control.placed;
        if !kind.is_view() && kind != ControlKind::Joystick {
            next.keys = control.keys.iter().copied().take(key_slots(kind)).collect();
            next.mouse_button = control.mouse_button;
            next.pad_buttons = control.pad_buttons.clone();
        }
        self.capturing = None;
        self.naming = None;
        self.composing.clear();
        self.change(index, |control| *control = next)
    }

    /// Makes control `index` more (`steps` above 0) or less opaque by a tenth for each step,
    /// from [`MIN_OPACITY`] to fully.
    pub fn opacity_by(&mut self, index: usize, steps: i32) -> bool {
        self.change(index, |control| {
            let now = if control.opacity == 0 {
                100
            } else {
                control.opacity
            } as i32;
            let next = (now + 10 * steps).clamp(MIN_OPACITY as i32, 100) as u32;
            control.opacity = if next == 100 { 0 } else { next };
        })
    }

    /// Shows control `index`'s hint while playing, or hides it.
    pub fn toggle_hint(&mut self, index: usize) -> bool {
        self.change(index, |control| control.hint_hidden = !control.hint_hidden)
    }

    /// Stops editing the selected control: nothing is selected after.
    pub fn deselect(&mut self) -> bool {
        let was = self.selected.is_some();
        if self.naming() {
            self.end_naming();
        }
        self.selected = None;
        self.naming = None;
        self.capturing = None;
        self.recording_step = false;
        was
    }

    /// A mouse view's sensitivity, in hundredths ([`SENSITIVITY_CHOICES`]).
    pub fn set_sensitivity(&mut self, index: usize, hundredths: u32) {
        self.change(index, |control| {
            if control.kind.is_view() {
                control.sensitivity = sensitivity_of(hundredths);
            }
        });
    }

    /// Gives the selected control `trigger` beside the keys it has, or takes it away when it
    /// has it: one control takes several keys. A key another control has stays there too, and
    /// both show as a conflict. False when none is selected.
    pub fn assign(&mut self, trigger: Trigger) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        let toggled = self.map.toggled(index, trigger);
        if toggled != self.map {
            self.changing();
            self.map = toggled;
        }
        true
    }

    /// Makes `trigger` the only key or mouse button of the selected control, taking it from
    /// any other control that had it ([`KeyMap::assigned`]): the editor's menu commands that
    /// give a control a mouse button. False when none is selected.
    pub fn assign_only(&mut self, trigger: Trigger) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        let assigned = self.map.assigned(index, trigger);
        if assigned != self.map {
            self.changing();
            self.map = assigned;
        }
        true
    }

    /// Takes every key, mouse button and controller button from the selected control.
    pub fn clear_keys(&mut self) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        self.change(index, |control| {
            if control.kind != ControlKind::Joystick {
                control.keys.clear();
            }
            control.mouse_button = 0;
            control.pad_buttons.clear();
        })
    }

    /// Gives the selected joystick or mouse view a controller stick, or none.
    pub fn set_stick(&mut self, stick: u32) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        self.change(index, |control| {
            if matches!(control.kind, ControlKind::Joystick | ControlKind::MouseView)
                && stick <= PAD_STICK_RIGHT
            {
                control.pad_stick = stick;
            }
        })
    }

    /// Adds a step to the selected macro: a tap at its own point, after the default delay.
    pub fn add_touch_step(&mut self) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        self.change(index, |control| {
            if control.kind == ControlKind::Macro && control.steps.len() < MAX_MACRO_STEPS {
                control.steps.push(MacroStep::touch(
                    control.x,
                    control.y,
                    DEFAULT_MACRO_DELAY_MS,
                ));
            }
        })
    }

    /// Adds a key step to the selected macro, after the default delay.
    pub fn add_key_step(&mut self, key: u32) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        self.change(index, |control| {
            if control.kind == ControlKind::Macro && control.steps.len() < MAX_MACRO_STEPS {
                control
                    .steps
                    .push(MacroStep::key(key, DEFAULT_MACRO_DELAY_MS));
            }
        })
    }

    /// Removes the last step of the selected macro, keeping one.
    pub fn remove_last_step(&mut self) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        self.change(index, |control| {
            if control.steps.len() > 1 {
                control.steps.pop();
            }
        })
    }

    /// Changes the delay before the last step of the selected macro by `by` milliseconds,
    /// within 0 and [`MAX_MACRO_DELAY_MS`].
    pub fn change_last_delay(&mut self, by: i64) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        self.change(index, |control| {
            if let Some(step) = control.steps.last_mut() {
                step.delay_ms =
                    (i64::from(step.delay_ms) + by).clamp(0, i64::from(MAX_MACRO_DELAY_MS)) as u32;
            }
        })
    }

    /// Makes the profile `name` current, as one change to undo.
    pub fn switch_profile(&mut self, name: &str) -> bool {
        match self.map.switched(name) {
            Ok(map) if map != self.map => {
                self.changing();
                self.map = map;
                self.selected = None;
                true
            }
            _ => false,
        }
    }

    /// Makes the next profile current ([`KeyMap::next_profile`]).
    pub fn next_profile(&mut self) -> bool {
        let next = self.map.next_profile();
        if next == self.map {
            return false;
        }
        self.changing();
        self.map = next;
        self.selected = None;
        true
    }

    /// Makes the profile at `index` of [`KeyMap::profile_names`] current. False when it
    /// already is, or there is none there.
    pub fn pick_profile(&mut self, index: usize) -> bool {
        let Some(name) = self.map.profile_names().get(index).cloned() else {
            return false;
        };
        let Ok(next) = self.map.switched(&name) else {
            return false;
        };
        if next == self.map {
            return false;
        }
        self.changing();
        self.map = next;
        self.selected = None;
        true
    }

    /// Adds a profile made from `preset` and makes it current. Its name is the preset's word
    /// in the user's language (`label`), numbered when the app has one of that name already.
    pub fn new_profile(&mut self, preset: Preset, label: &str) -> bool {
        let mut name = label.to_string();
        let mut number = 2;
        while self
            .map
            .profile_names()
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&name))
        {
            name = format!("{label} {number}");
            number += 1;
        }
        match self.map.with_profile(&name, preset) {
            Ok(map) => {
                self.changing();
                self.map = map;
                self.selected = None;
                true
            }
            Err(_) => false,
        }
    }

    /// A key pressed while the editor is open: Esc cancels the edits and closes it (or, while
    /// a macro step waits for its key, cancels only that), Ctrl+S saves and closes it, Ctrl+Z
    /// undoes and Ctrl+Y (or
    /// Ctrl+Shift+Z) redoes, Delete or Backspace removes the selected control, and any other
    /// key is given to the selected control, or taken from it when it has it. While a macro
    /// records a step, the key becomes its step.
    pub fn key(&mut self, key: u32) -> EditorKey {
        self.key_held(key, Modifiers::default())
    }

    /// [`KeyMapEditor::key`] with the modifiers held, for undo and redo.
    pub fn key_held(&mut self, key: u32, held: Modifiers) -> EditorKey {
        // While a name is typed, its text comes through `typed`; Esc and Enter end it and
        // Backspace takes its last character.
        if self.naming() {
            if key == keycode::ESCAPE || key == keycode::ENTER {
                self.end_naming();
                return EditorKey::Changed;
            }
            if key == keycode::DEL {
                if let Some(control) = self.selected.and_then(|at| self.map.controls.get_mut(at)) {
                    control.name.pop();
                }
                return EditorKey::Changed;
            }
            if !held.ctrl && !held.meta {
                return EditorKey::Nothing;
            }
        }
        if key == keycode::ESCAPE {
            if self.recording_step {
                self.recording_step = false;
                return EditorKey::Changed;
            }
            // A key cell waiting for a key stops waiting, and nothing else happens.
            if self.capturing().is_some() {
                self.capturing = None;
                return EditorKey::Changed;
            }
            return EditorKey::Cancel;
        }
        if self.capturing().is_some() && !held.ctrl && !held.meta {
            if key == keycode::DEL {
                self.cleared_cell();
                return EditorKey::Changed;
            }
            if self.tab == EditorTab::Keyboard {
                self.captured(Trigger::Key(key));
                return EditorKey::Changed;
            }
        }
        let command = held.ctrl || held.meta;
        if command && !held.alt {
            let z = keycode::letter('z');
            let y = keycode::letter('y');
            let d = keycode::letter('d');
            if Some(key) == keycode::letter('s') && !held.shift {
                return EditorKey::Save;
            }
            let done = if Some(key) == z && !held.shift {
                self.undo()
            } else if (Some(key) == z && held.shift) || Some(key) == y {
                self.redo()
            } else if Some(key) == d && !held.shift {
                self.duplicate()
            } else {
                return EditorKey::Nothing;
            };
            return if done {
                EditorKey::Changed
            } else {
                EditorKey::Nothing
            };
        }
        let Some(index) = self.selected else {
            return EditorKey::Nothing;
        };
        if self.recording_step {
            self.recording_step = false;
            self.add_key_step(key);
            return EditorKey::Changed;
        }
        if key == keycode::FORWARD_DEL || key == keycode::DEL {
            self.delete(index);
            return EditorKey::Changed;
        }
        if held.alt && !held.shift {
            // Alt and an arrow move the selected control by a hundredth of the window; a bare
            // arrow stays a key the control can take.
            let step = match key {
                keycode::DPAD_LEFT => Some((-0.01, 0.0)),
                keycode::DPAD_RIGHT => Some((0.01, 0.0)),
                keycode::DPAD_UP => Some((0.0, -0.01)),
                keycode::DPAD_DOWN => Some((0.0, 0.01)),
                _ => None,
            };
            if let Some((dx, dy)) = step {
                return if self.nudge(index, dx, dy) {
                    EditorKey::Changed
                } else {
                    EditorKey::Nothing
                };
            }
        }
        // A key goes to a control only through the key cell the user clicked.
        EditorKey::Nothing
    }

    /// Whether saving may go ahead: a map whose controls share keys is saved only once the
    /// user was told so ([`SaveCheck::Conflicts`]) and asked to save again with the same
    /// conflicts.
    pub fn save_check(&mut self) -> SaveCheck {
        // A name still being typed ends here, with what the input method was composing in it.
        if self.naming() {
            self.end_naming();
        }
        let conflicts = self.map.conflicts();
        if conflicts.is_empty() || self.warned.as_ref() == Some(&conflicts) {
            return SaveCheck::Ready;
        }
        let count = conflicts.len();
        self.warned = Some(conflicts);
        SaveCheck::Conflicts(count)
    }

    /// What the editor made, to keep, and how many controls it left out: the map without the
    /// controls that cannot work ([`KeyMap::without_broken`]).
    pub fn finished(&self) -> (KeyMap, usize) {
        self.map.without_broken()
    }
}

/// What changed of the controllers from one signal to the next, as a window's key map hears
/// it: each controller whose buttons or sticks changed, and each that went away.
#[derive(Debug, Default)]
pub struct PadChanges {
    last: Vec<PadInput>,
}

impl PadChanges {
    /// The controllers whose state changed since the last call (`true`: connected), with
    /// each that is gone (`false`).
    pub fn changed(
        &mut self,
        pads: &[(GamepadInfo, GamepadState, GamepadDetails)],
    ) -> Vec<(PadInput, bool)> {
        let now: Vec<PadInput> = pads
            .iter()
            .map(|(info, state, _)| {
                PadInput::of(
                    info.pad_id,
                    state.buttons,
                    (i32::from(state.left_x), i32::from(state.left_y)),
                    (i32::from(state.right_x), i32::from(state.right_y)),
                )
            })
            .collect();
        let mut out = Vec::new();
        for gone in &self.last {
            if !now.iter().any(|pad| pad.pad_id == gone.pad_id) {
                out.push((*gone, false));
            }
        }
        for pad in &now {
            if !self.last.contains(pad) {
                out.push((*pad, true));
            }
        }
        self.last = now;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_model::TEST_GUEST;

    /// A subsystem's key maps, for the tests.
    const TEST_MAPS: KeyMapModel = KeyMapModel {
        guest: &TEST_GUEST,
        format: "test-key-map",
        product: "Test",
        key_command: "test key",
    };

    const SPACE: u32 = keycode::SPACE;

    #[test]
    fn fr44_the_editor_places_moves_assigns_and_removes_controls() {
        let size = (1000.0, 500.0);
        let mut editor = KeyMapEditor::new(KeyMap::empty("com.example.game"));
        assert!(editor.add(ControlKind::Tap, (500.0, 250.0), size));
        assert_eq!(editor.selected, Some(0));
        // A key goes to the control only through its key cell, once clicked.
        assert_eq!(editor.key(SPACE), EditorKey::Nothing);
        assert!(editor.capture(0));
        assert_eq!(editor.key(SPACE), EditorKey::Changed);
        assert_eq!(editor.map.controls[0].keys, vec![SPACE]);
        // Dragged by its body to the right.
        editor.press((500.0, 250.0), size, 1.0);
        assert!(editor.dragging());
        assert!(editor.drag_to((600.0, 250.0), size));
        editor.release();
        assert!((editor.map.controls[0].x - 0.6).abs() < 1e-6);
        // A joystick added takes WASD; a key with nothing selected does nothing.
        assert!(editor.add(ControlKind::Joystick, (200.0, 350.0), size));
        assert_eq!(editor.map.controls[1].keys, WASD.to_vec());
        editor.press((900.0, 30.0), size, 1.0);
        assert_eq!(editor.selected, None);
        assert_eq!(
            editor.key(keycode::letter('q').unwrap()),
            EditorKey::Nothing
        );
        // Delete removes the selected control; Esc cancels and closes.
        editor.press((600.0, 250.0), size, 1.0);
        assert_eq!(editor.key(keycode::FORWARD_DEL), EditorKey::Changed);
        assert_eq!(editor.map.controls.len(), 1);
        assert_eq!(editor.key(keycode::ESCAPE), EditorKey::Cancel);
        let (kept, left_out) = editor.finished();
        assert_eq!(left_out, 0);
        assert!(kept.clone().checked(&TEST_GUEST).is_ok());
        assert_eq!(kept.controls[0].kind, ControlKind::Joystick);
        // The marks follow the frame.
        let marks = marks(&kept, (10.0, 20.0), size, Some(0));
        assert_eq!(marks[0].centre, (210.0, 370.0));
        assert!(marks[0].selected);
        assert_eq!(marks[0].label, "WASD");
    }

    fn key(letter: char) -> u32 {
        keycode::letter(letter).unwrap()
    }

    fn tap_at(x: f32, y: f32, k: u32) -> KeyControl {
        KeyControl {
            keys: vec![k],
            ..KeyControl::new(ControlKind::Tap, x, y)
        }
    }

    fn game_map() -> KeyMap {
        KeyMap {
            package_name: "com.example.game".into(),
            on: true,
            profile: String::new(),
            profiles: Vec::new(),
            theme: String::new(),
            controls: vec![
                tap_at(0.9, 0.8, SPACE),
                KeyControl {
                    x: 0.2,
                    y: 0.7,
                    ..KeyControl::new(ControlKind::Joystick, 0.2, 0.7)
                },
                KeyControl {
                    keys: vec![key('f')],
                    ..KeyControl::new(ControlKind::Hold, 0.5, 0.5)
                },
                KeyControl {
                    keys: vec![key('r')],
                    interval_ms: 100,
                    ..KeyControl::new(ControlKind::Repeat, 0.6, 0.4)
                },
                KeyControl {
                    keys: vec![key('q')],
                    dx: 0.0,
                    dy: -0.2,
                    ..KeyControl::new(ControlKind::Swipe, 0.5, 0.5)
                },
                KeyControl {
                    mouse_button: 2,
                    ..KeyControl::new(ControlKind::Tap, 0.1, 0.1)
                },
            ],
        }
    }

    fn mapper() -> TouchMapper {
        let mut mapper = TouchMapper::new(game_map());
        mapper.set_size(1000.0, 500.0);
        mapper
    }

    #[test]
    fn fr44_a_tap_key_sends_one_touch_down_and_up_at_its_point() {
        let mut mapper = mapper();
        let now = Instant::now();
        let tapped = mapper.press(Trigger::Key(SPACE), true, now).unwrap();
        let at = |phase| Touch {
            pointer_id: FIRST_POINTER_ID,
            phase,
            x: 900.0,
            y: 400.0,
        };
        assert_eq!(tapped, vec![at(TouchPhase::Down), at(TouchPhase::Up)]);
        // Its repeats and its release are the mapper's and send nothing more.
        assert_eq!(mapper.press(Trigger::Key(SPACE), true, now), Some(vec![]));
        assert_eq!(mapper.press(Trigger::Key(SPACE), false, now), Some(vec![]));
        assert!(!mapper.touching());
    }

    #[test]
    fn fr44_a_tap_sends_its_press_and_its_lift_together_with_no_timer() {
        // The host waits for nothing: the guest puts the lift in a later frame of the app.
        let mut mapper = mapper();
        let now = Instant::now();
        let tapped = mapper.press(Trigger::Key(SPACE), true, now).unwrap();
        let phases: Vec<TouchPhase> = tapped.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert_eq!(mapper.next_due(), None, "no lift is left for a timer");
        // A repeat's every tap is a press and a lift together too.
        let first = mapper.press(Trigger::Key(key('r')), true, now).unwrap();
        let phases: Vec<TouchPhase> = first.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert_eq!(mapper.next_due(), Some(now + Duration::from_millis(100)));
        let next = mapper.tick(now + Duration::from_millis(100));
        let phases: Vec<TouchPhase> = next.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert!(!mapper.touching());
    }

    #[test]
    fn fr44_a_held_joystick_key_moves_the_touch_from_the_centre_and_holds_it_until_release() {
        let mut mapper = mapper();
        let now = Instant::now();
        let reach = DEFAULT_JOYSTICK_RADIUS * 500.0;
        let pressed = mapper.press(Trigger::Key(key('d')), true, now).unwrap();
        let pointer = FIRST_POINTER_ID + 1;
        assert_eq!(
            pressed,
            vec![
                Touch {
                    pointer_id: pointer,
                    phase: TouchPhase::Down,
                    x: 200.0,
                    y: 350.0
                },
                Touch {
                    pointer_id: pointer,
                    phase: TouchPhase::Move,
                    x: 200.0 + reach,
                    y: 350.0
                }
            ]
        );
        // Held: nothing lifts it.
        assert!(mapper.tick(now + Duration::from_secs(5)).is_empty());
        // W as well: up and right together, at the same reach.
        let both = mapper.press(Trigger::Key(key('w')), true, now).unwrap();
        assert_eq!(both.len(), 1);
        let diagonal = reach / 2f32.sqrt();
        assert!((both[0].x - (200.0 + diagonal)).abs() < 0.01);
        assert!((both[0].y - (350.0 - diagonal)).abs() < 0.01);
        // D up: straight up.
        let up_only = mapper.press(Trigger::Key(key('d')), false, now).unwrap();
        assert_eq!(up_only[0].phase, TouchPhase::Move);
        assert!((up_only[0].y - (350.0 - reach)).abs() < 0.01);
        // W up: every key is up, and the touch ends.
        let end = mapper.press(Trigger::Key(key('w')), false, now).unwrap();
        assert_eq!(end.len(), 1);
        assert_eq!(end[0].phase, TouchPhase::Up);
    }

    #[test]
    fn fr44_hold_swipe_repeat_and_a_mouse_button_touch_as_their_kinds_say() {
        let mut mapper = mapper();
        let now = Instant::now();
        // Hold: down while the key is, up when it is released.
        let hold = mapper.press(Trigger::Key(key('f')), true, now).unwrap();
        assert_eq!(hold[0].phase, TouchPhase::Down);
        assert!(mapper.tick(now + Duration::from_secs(1)).is_empty());
        let lifted = mapper.press(Trigger::Key(key('f')), false, now).unwrap();
        assert_eq!(lifted[0].phase, TouchPhase::Up);

        // Swipe: down at its point, moves up, lifts at its end.
        let start = mapper.press(Trigger::Key(key('q')), true, now).unwrap();
        assert_eq!((start[0].x, start[0].y), (500.0, 250.0));
        let rest = mapper.tick(now + SWIPE_TIME + Duration::from_millis(5));
        assert_eq!(rest.last().unwrap().phase, TouchPhase::Up);
        assert!((rest.last().unwrap().y - 150.0).abs() < 0.01);
        assert!(rest[..rest.len() - 1]
            .iter()
            .all(|touch| touch.phase == TouchPhase::Move));

        // Repeat: a tap now, and another every interval while held.
        let first = mapper.press(Trigger::Key(key('r')), true, now).unwrap();
        assert_eq!(first[0].phase, TouchPhase::Down);
        let later = mapper.tick(now + Duration::from_millis(100));
        let downs = later
            .iter()
            .filter(|touch| touch.phase == TouchPhase::Down)
            .count();
        assert_eq!(downs, 1);
        mapper.press(Trigger::Key(key('r')), false, now);
        let after = mapper.tick(now + Duration::from_millis(500));
        assert!(after.iter().all(|touch| touch.phase != TouchPhase::Down));

        // The secondary mouse button works its tap.
        let click = mapper.press(Trigger::Mouse(2), true, now).unwrap();
        assert_eq!((click[0].x, click[0].y), (100.0, 50.0));
        // A key the map does not name reaches the app.
        assert_eq!(mapper.press(Trigger::Key(key('z')), true, now), None);
    }

    #[test]
    fn fr44_controls_touch_the_same_place_of_the_window_whatever_its_size() {
        let mut mapper = mapper();
        let now = Instant::now();
        for (width, height) in [(1000.0, 500.0), (2560.0, 1440.0), (640.0, 360.0)] {
            mapper.set_size(width, height);
            let touch = mapper.press(Trigger::Key(SPACE), true, now).unwrap()[0];
            assert!((touch.x / width - 0.9).abs() < 1e-6);
            assert!((touch.y / height - 0.8).abs() < 1e-6);
            mapper.press(Trigger::Key(SPACE), false, now);
        }
    }

    #[test]
    fn fr44_a_focused_text_field_lets_mapped_keys_through_as_typing() {
        let mut mapper = mapper();
        let now = Instant::now();
        let hold = mapper.press(Trigger::Key(key('f')), true, now).unwrap();
        assert_eq!(hold.len(), 1);
        // A text field takes the focus: the held touch lifts, and keys go to the field.
        let lifted = mapper.set_text_field(true);
        assert_eq!(lifted[0].phase, TouchPhase::Up);
        assert_eq!(mapper.press(Trigger::Key(SPACE), true, now), None);
        assert_eq!(mapper.press(Trigger::Key(SPACE), false, now), None);
        // The F that was down before is still the mapper's to release.
        assert_eq!(
            mapper.press(Trigger::Key(key('f')), false, now),
            Some(vec![])
        );
        // The field loses the focus: the map works again.
        mapper.set_text_field(false);
        assert!(mapper.press(Trigger::Key(SPACE), true, now).is_some());
    }

    #[test]
    fn fr44_a_map_that_is_off_takes_no_key_and_turning_it_off_lifts_every_touch() {
        let mut mapper = mapper();
        let now = Instant::now();
        mapper.press(Trigger::Key(key('f')), true, now);
        let lifted = mapper.set_on(false);
        assert_eq!(lifted.len(), 1);
        assert_eq!(mapper.press(Trigger::Key(SPACE), true, now), None);
        assert!(!mapper.active());
        let mut off = TouchMapper::new(KeyMap {
            on: false,
            ..game_map()
        });
        off.set_size(100.0, 100.0);
        assert_eq!(off.press(Trigger::Key(SPACE), true, now), None);
    }

    /// What the guest sees of the mapper's touches: every pointer down, and every one lifted.
    /// It fails a test on a pointer put down twice, lifted twice or lifted without going down.
    #[derive(Default)]
    struct Sink {
        down: Vec<u32>,
        downs: usize,
        ups: usize,
    }

    impl Sink {
        fn take(&mut self, touches: &[Touch]) {
            for touch in touches {
                match touch.phase {
                    TouchPhase::Down => {
                        assert!(
                            !self.down.contains(&touch.pointer_id),
                            "pointer {:#x} went down twice",
                            touch.pointer_id
                        );
                        self.down.push(touch.pointer_id);
                        self.downs += 1;
                    }
                    TouchPhase::Move => assert!(
                        self.down.contains(&touch.pointer_id),
                        "pointer {:#x} moved while up",
                        touch.pointer_id
                    ),
                    TouchPhase::Up => {
                        let at = self
                            .down
                            .iter()
                            .position(|id| *id == touch.pointer_id)
                            .unwrap_or_else(|| {
                                panic!("pointer {:#x} lifted while up", touch.pointer_id)
                            });
                        self.down.remove(at);
                        self.ups += 1;
                    }
                }
            }
        }

        /// Every pointer that went down came up, once.
        fn all_lifted(&self) {
            assert!(self.down.is_empty(), "still down: {:x?}", self.down);
            assert_eq!(self.downs, self.ups);
        }
    }

    /// The mapper with a hold on F, the WASD joystick, a repeat on R and a swipe on Q down,
    /// and a tap on Space.
    fn everything_held(mapper: &mut TouchMapper, sink: &mut Sink, now: Instant) {
        for trigger in [
            Trigger::Key(key('f')),
            Trigger::Key(key('w')),
            Trigger::Key(key('d')),
            Trigger::Key(key('r')),
            Trigger::Key(key('q')),
            Trigger::Key(SPACE),
        ] {
            sink.take(&mapper.press(trigger, true, now).unwrap());
        }
        sink.take(&mapper.tick(now + Duration::from_millis(10)));
        assert!(mapper.touching());
        assert!(!sink.down.is_empty());
    }

    /// After an event ended the touches: the releases that come still are the mapper's and
    /// lift nothing, time sends nothing, and every touch came up once.
    fn nothing_after(mapper: &mut TouchMapper, sink: &mut Sink, now: Instant) {
        sink.all_lifted();
        assert!(!mapper.touching());
        assert_eq!(mapper.next_due(), None);
        for trigger in [
            Trigger::Key(key('f')),
            Trigger::Key(key('w')),
            Trigger::Key(key('d')),
            Trigger::Key(key('r')),
            Trigger::Key(key('q')),
            Trigger::Key(SPACE),
        ] {
            assert_eq!(mapper.press(trigger, false, now), Some(vec![]));
        }
        sink.take(&mapper.tick(now + Duration::from_secs(10)));
        sink.all_lifted();
    }

    #[test]
    fn fr44_every_ending_event_lifts_every_touch_of_the_map_once() {
        for why in [
            MapEnd::FocusLost,
            MapEnd::SystemLoop,
            MapEnd::EditorOpened,
            MapEnd::WindowClosed,
        ] {
            let mut mapper = mapper();
            let mut sink = Sink::default();
            let now = Instant::now();
            everything_held(&mut mapper, &mut sink, now);
            sink.take(&mapper.end(why));
            nothing_after(&mut mapper, &mut sink, now);
            // Ending again lifts nothing more.
            assert!(mapper.end(why).is_empty(), "{why:?} lifted twice");
        }
    }

    #[test]
    fn fr44_turning_the_map_off_a_new_map_or_a_text_field_lifts_every_touch_once() {
        let now = Instant::now();
        let ends: [fn(&mut TouchMapper) -> Vec<Touch>; 3] = [
            |mapper| mapper.set_on(false),
            |mapper| mapper.set_map(game_map()),
            |mapper| mapper.set_text_field(true),
        ];
        for end in ends {
            let mut mapper = mapper();
            let mut sink = Sink::default();
            everything_held(&mut mapper, &mut sink, now);
            sink.take(&end(&mut mapper));
            nothing_after(&mut mapper, &mut sink, now);
        }
    }

    #[test]
    fn fr44_a_key_held_through_a_lost_focus_does_not_hold_the_joystick_afterwards() {
        let mut mapper = mapper();
        let mut sink = Sink::default();
        let now = Instant::now();
        // W down; the window loses the focus and W comes up in another window.
        sink.take(&mapper.press(Trigger::Key(key('w')), true, now).unwrap());
        sink.take(&mapper.end(MapEnd::FocusLost));
        sink.all_lifted();
        // Back in the window: D alone moves the joystick right, not up and right, and its
        // release ends the touch, which W (whose release never came) does not hold down.
        let pressed = mapper.press(Trigger::Key(key('d')), true, now).unwrap();
        sink.take(&pressed);
        let reach = DEFAULT_JOYSTICK_RADIUS * 500.0;
        assert!((pressed.last().unwrap().x - (200.0 + reach)).abs() < 0.01);
        assert!((pressed.last().unwrap().y - 350.0).abs() < 0.01);
        sink.take(&mapper.press(Trigger::Key(key('d')), false, now).unwrap());
        sink.all_lifted();
        // W pressed again works as any press.
        sink.take(&mapper.press(Trigger::Key(key('w')), true, now).unwrap());
        assert!(mapper.touching());
        sink.take(&mapper.press(Trigger::Key(key('w')), false, now).unwrap());
        sink.all_lifted();
    }

    #[test]
    fn fr44_a_mouse_button_released_out_of_hearing_lifts_its_touch_once() {
        let mut map = game_map();
        // A hold on the middle button and a repeat on the back button.
        map.controls.push(KeyControl {
            mouse_button: 4,
            ..KeyControl::new(ControlKind::Hold, 0.3, 0.3)
        });
        map.controls.push(KeyControl {
            mouse_button: 8,
            interval_ms: 100,
            ..KeyControl::new(ControlKind::Repeat, 0.4, 0.4)
        });
        let mut mapper = TouchMapper::new(map);
        mapper.set_size(1000.0, 500.0);
        let mut sink = Sink::default();
        let now = Instant::now();
        sink.take(&mapper.press(Trigger::Mouse(4), true, now).unwrap());
        sink.take(&mapper.press(Trigger::Mouse(8), true, now).unwrap());
        sink.take(&mapper.press(Trigger::Key(key('f')), true, now).unwrap());
        assert!(mapper.holds_mouse());
        sink.take(&mapper.end(MapEnd::MouseLost));
        assert!(!mapper.holds_mouse());
        // The repeat taps no more once its last tap lifts; the key's hold is untouched.
        sink.take(&mapper.tick(now + Duration::from_secs(5)));
        assert_eq!(sink.down, vec![FIRST_POINTER_ID + 2]);
        sink.take(&mapper.press(Trigger::Key(key('f')), false, now).unwrap());
        sink.all_lifted();
    }

    #[test]
    fn fr44_a_tap_is_lifted_once_whatever_ends_the_map_after_it() {
        let mut mapper = mapper();
        let mut sink = Sink::default();
        let now = Instant::now();
        sink.take(&mapper.press(Trigger::Key(SPACE), true, now).unwrap());
        sink.take(&mapper.end(MapEnd::FocusLost));
        sink.take(&mapper.tick(now + Duration::from_secs(1)));
        sink.all_lifted();
        assert_eq!(sink.downs, 1);
    }

    #[test]
    fn fr44_key_mapping_is_off_for_every_app_until_turned_on() {
        let map = map_of(&[], "com.example.game");
        assert!(!map.on);
        assert!(map.controls.is_empty());
        assert!(map.is_empty());
        // An imported or edited map is off unless it says on.
        let parsed: KeyMap =
            serde_json::from_str(r#"{"package_name":"com.example.game"}"#).unwrap();
        assert!(!parsed.on);
    }

    #[test]
    fn fr44_an_exported_map_imports_as_the_same_map() {
        let map = game_map();
        let text = export(&TEST_MAPS, &map);
        assert!(text.contains("\"format\": \"test-key-map\""));
        assert_eq!(import(&TEST_MAPS, &text).unwrap(), (map.clone(), 0));
        assert!(import(&TEST_MAPS, "{}").is_err());
        assert!(import(&TEST_MAPS, &text.replace("test-key-map", "something-else")).is_err());
        assert!(text.contains(&format!("\"version\": {EXPORT_VERSION}")));
        assert!(import(
            &TEST_MAPS,
            &text.replace(&format!("\"version\": {EXPORT_VERSION}"), "\"version\": 9")
        )
        .is_err());
        // It survives the local API as well.
        assert_eq!(KeyMap::from_wire(&map.to_wire()), map);
    }

    #[test]
    fn fr44_a_control_without_a_key_is_never_kept() {
        let mut map = game_map();
        map.controls
            .push(KeyControl::new(ControlKind::Hold, 0.3, 0.3));
        // Sent as it is, the map is refused.
        assert!(map.clone().checked(&TEST_GUEST).is_err());
        // A file that holds one imports without it, and says how many it left out.
        let (imported, left_out) = import(&TEST_MAPS, &export(&TEST_MAPS, &map)).unwrap();
        assert_eq!(left_out, 1);
        assert_eq!(imported, game_map());
        // The editor leaves it out of what it keeps.
        let mut editor = KeyMapEditor::new(game_map());
        assert!(editor.add(ControlKind::Tap, (300.0, 150.0), (1000.0, 500.0)));
        let (kept, left_out) = editor.finished();
        assert_eq!((kept, left_out), (game_map(), 1));
        // A joystick that gave up its keys is not kept either.
        let mut broken = game_map();
        broken.controls[1].keys.clear();
        assert_eq!(broken.without_broken().1, 1);
    }

    #[test]
    fn fr44_a_map_with_a_bad_control_is_refused_and_a_key_on_two_controls_is_kept() {
        assert!(game_map().checked(&TEST_GUEST).is_ok());
        // A key on two controls is a conflict the editor warns of, not an error: the first
        // control takes it.
        let mut two = game_map();
        two.controls.push(tap_at(0.3, 0.3, SPACE));
        assert!(two.clone().checked(&TEST_GUEST).is_ok());
        assert_eq!(two.conflicts(), vec![0, 6]);
        assert_eq!(two.control_of(Trigger::Key(SPACE)), Some(0));
        let mut outside = game_map();
        outside.controls[0].x = 1.5;
        assert!(outside.checked(&TEST_GUEST).is_err());
        // The left button may work a control (while the mouse view is on); a bit that is no
        // button a control takes may not.
        let mut left_button = game_map();
        left_button.controls[5].mouse_button = LEFT_BUTTON;
        assert!(left_button.checked(&TEST_GUEST).is_ok());
        let mut not_a_button = game_map();
        not_a_button.controls[5].mouse_button = 32;
        assert!(not_a_button.checked(&TEST_GUEST).is_err());
        let mut short_joystick = game_map();
        short_joystick.controls[1].keys.pop();
        assert!(short_joystick.checked(&TEST_GUEST).is_err());
        let mut fast = game_map();
        fast.controls[3].interval_ms = 5;
        assert!(fast.checked(&TEST_GUEST).is_err());
        let bad_package = KeyMap {
            package_name: "not a package".into(),
            ..game_map()
        };
        assert!(bad_package.checked(&TEST_GUEST).is_err());
    }

    #[test]
    fn fr44_assigning_a_key_takes_it_from_the_control_that_had_it() {
        let map = game_map();
        // Space goes to the hold control: the tap gives it up.
        let moved = map.assigned(2, Trigger::Key(SPACE));
        assert_eq!(moved.controls[2].keys, vec![SPACE]);
        assert!(moved.controls[0].keys.is_empty());
        // The tap, left with no key, is not kept.
        assert!(moved.clone().checked(&TEST_GUEST).is_err());
        let (kept, left_out) = moved.without_broken();
        assert_eq!(left_out, 1);
        assert!(kept.checked(&TEST_GUEST).is_ok());
        // An arrow makes the joystick the arrows; S on a tap takes the joystick's WASD away.
        let arrows = map.assigned(1, Trigger::Key(keycode::DPAD_LEFT));
        assert_eq!(arrows.controls[1].keys, ARROWS.to_vec());
        let broken = map.assigned(0, Trigger::Key(key('s')));
        assert!(broken.controls[1].keys.is_empty());
        assert_eq!(broken.without_broken().0.controls.len(), 5);
        // A mouse button replaces a key.
        let mouse = map.assigned(0, Trigger::Mouse(4));
        assert_eq!(mouse.controls[0].mouse_button, 4);
        assert!(mouse.controls[0].keys.is_empty());
    }

    #[test]
    fn fr44_the_shortcuts_toggle_the_map_show_the_hints_and_open_the_editor() {
        assert_eq!(
            shortcut(key('k'), true, true, false, false),
            Some(MapShortcut::Toggle)
        );
        assert_eq!(
            shortcut(key('h'), true, true, false, false),
            Some(MapShortcut::Hints)
        );
        assert_eq!(
            shortcut(key('e'), true, true, false, false),
            Some(MapShortcut::Edit)
        );
        // Not without Shift, and never with Alt (AltGr).
        assert_eq!(shortcut(key('k'), true, false, false, false), None);
        assert_eq!(shortcut(key('k'), true, true, true, false), None);
    }

    #[test]
    fn fr44_a_mac_takes_the_shortcuts_on_command_and_shift() {
        let command_shift = Modifiers {
            meta: true,
            shift: true,
            ..Modifiers::default()
        };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            shortcut_in(ShortcutStyle::Command, key('e'), command_shift),
            Some(MapShortcut::Edit)
        );
        // Ctrl+Shift stays the game's where shortcuts take Command, and Command+Shift the
        // guest's elsewhere.
        assert_eq!(
            shortcut_in(ShortcutStyle::Command, key('e'), ctrl_shift),
            None
        );
        assert_eq!(
            shortcut_in(ShortcutStyle::Control, key('k'), ctrl_shift),
            Some(MapShortcut::Toggle)
        );
        assert_eq!(
            shortcut_in(ShortcutStyle::Control, key('k'), command_shift),
            None
        );
        assert_eq!(MapShortcut::Edit.keys(), "Ctrl+Shift+E");
        assert_eq!(
            MapShortcut::Edit.keys_in(ShortcutStyle::Command),
            "\u{21e7}\u{2318}E"
        );
    }

    #[test]
    fn fr44_the_editor_resizes_a_control_on_its_drawn_border() {
        let mut map = game_map();
        let size = (1000.0, 500.0);
        // The tap is a square of half side 25 px at (900, 400): its corner is on its border.
        assert_eq!(
            editor_hit(&map, size, (925.0, 425.0), 1.0),
            Some((0, EditorPart::Edge))
        );
        // A small tap is drawn no smaller than the smallest mark, 28 px at twice the scale:
        // the border pixel resizes, a point well inside moves it.
        map.controls[0].radius = 0.01;
        assert_eq!(
            editor_hit(&map, size, (928.0, 400.0), 2.0),
            Some((0, EditorPart::Edge))
        );
        assert_eq!(
            editor_hit(&map, size, (938.0, 400.0), 2.0),
            Some((0, EditorPart::Edge))
        );
        assert_eq!(
            editor_hit(&map, size, (910.0, 400.0), 2.0),
            Some((0, EditorPart::Body))
        );
        // Dragging a square's corner out grows it to the corner's side.
        map.controls[0].radius = 0.05;
        let grown = editor_drag(
            &map.controls[0],
            EditorPart::Edge,
            size,
            (925.0, 425.0),
            (950.0, 450.0),
        );
        assert!((grown.radius - 0.1).abs() < 1e-6);
    }

    #[test]
    fn fr44_the_editor_moves_resizes_and_points_a_swipe() {
        let map = game_map();
        let size = (1000.0, 500.0);
        // The tap's body at (900, 400), radius 25 px.
        assert_eq!(
            editor_hit(&map, size, (900.0, 400.0), 1.0),
            Some((0, EditorPart::Body))
        );
        assert_eq!(
            editor_hit(&map, size, (925.0, 400.0), 1.0),
            Some((0, EditorPart::Edge))
        );
        assert_eq!(editor_hit(&map, size, (700.0, 50.0), 1.0), None);
        let moved = editor_drag(
            &map.controls[0],
            EditorPart::Body,
            size,
            (900.0, 400.0),
            (800.0, 300.0),
        );
        assert!((moved.x - 0.8).abs() < 1e-6 && (moved.y - 0.6).abs() < 1e-6);
        let grown = editor_drag(
            &map.controls[0],
            EditorPart::Edge,
            size,
            (925.0, 400.0),
            (950.0, 400.0),
        );
        assert!((grown.radius - 0.1).abs() < 1e-6);
        // The swipe's end, at (500, 150), dragged to the right.
        assert_eq!(
            editor_hit(&map, size, (500.0, 150.0), 1.0),
            Some((4, EditorPart::SwipeEnd))
        );
        let pointed = editor_drag(
            &map.controls[4],
            EditorPart::SwipeEnd,
            size,
            (500.0, 150.0),
            (700.0, 250.0),
        );
        assert!((pointed.dx - 0.2).abs() < 1e-6 && pointed.dy.abs() < 1e-6);
    }

    /// A map with a tap on Space and a mouse view in the middle of a 1000 x 500 window, its
    /// circle 100 px across from its centre.
    fn view_map(sensitivity: f32) -> KeyMap {
        KeyMap {
            package_name: "com.example.game".into(),
            on: true,
            profile: String::new(),
            profiles: Vec::new(),
            theme: String::new(),
            controls: vec![
                tap_at(0.9, 0.8, SPACE),
                KeyControl {
                    radius: 0.2,
                    sensitivity,
                    ..KeyControl::new(ControlKind::MouseView, 0.5, 0.5)
                },
            ],
        }
    }

    fn view_mapper(sensitivity: f32) -> TouchMapper {
        let mut mapper = TouchMapper::new(view_map(sensitivity));
        mapper.set_size(1000.0, 500.0);
        mapper
    }

    /// The pointers of a map's only control: its own, and its second finger's, which comes
    /// after every control's own.
    const FIRST: u32 = FIRST_POINTER_ID;
    const SECOND: u32 = FIRST_POINTER_ID + MAX_CONTROLS as u32;

    /// `touch` is the mouse view's of [`view_map`], the map's second control, at (`x`, `y`).
    fn near(touch: &Touch, phase: TouchPhase, x: f32, y: f32) -> bool {
        near_by(FIRST_POINTER_ID + 1, touch, phase, x, y)
    }

    fn near_by(pointer_id: u32, touch: &Touch, phase: TouchPhase, x: f32, y: f32) -> bool {
        touch.pointer_id == pointer_id
            && touch.phase == phase
            && (touch.x - x).abs() < 0.05
            && (touch.y - y).abs() < 0.05
    }

    /// A mapper of a window 1000 by 500 with `controls` alone, on.
    fn only(controls: Vec<KeyControl>) -> TouchMapper {
        let mut mapper = TouchMapper::new(KeyMap {
            controls,
            ..game_map()
        });
        mapper.set_size(1000.0, 500.0);
        mapper
    }

    #[test]
    fn fr44_aim_and_fire_turns_the_view_and_fires_with_the_left_button() {
        let mut mapper = only(vec![KeyControl {
            mouse_button: LEFT_BUTTON,
            ..KeyControl::new(ControlKind::Fire, 0.5, 0.5)
        }]);
        let now = Instant::now();
        // Off, the left button is the app's click.
        assert_eq!(mapper.mouse(LEFT_BUTTON, true, true, now), None);
        assert!(mapper.set_view(true).is_empty());
        // The mouse's motion drags the view's touch from the area's middle.
        let moved = mapper.view_motion(10.0, 0.0);
        assert!(near_by(FIRST, &moved[0], TouchPhase::Down, 500.0, 250.0));
        // The left button taps the fire button with a pointer of its own, and the view's touch
        // stays down.
        let fired = mapper.mouse(LEFT_BUTTON, true, true, now).unwrap();
        assert_eq!(fired.len(), 2);
        assert!(near_by(SECOND, &fired[0], TouchPhase::Down, 650.0, 325.0));
        assert!(near_by(SECOND, &fired[1], TouchPhase::Up, 650.0, 325.0));
        assert_ne!(fired[0].pointer_id, moved[0].pointer_id);
        assert!(mapper.touching());
        // One view or aim and fire to a map.
        let two = KeyMap {
            controls: vec![
                KeyControl::new(ControlKind::MouseView, 0.5, 0.5),
                KeyControl {
                    keys: vec![SPACE],
                    ..KeyControl::new(ControlKind::Fire, 0.5, 0.5)
                },
            ],
            ..game_map()
        };
        assert!(two.checked(&TEST_GUEST).is_err());
    }

    #[test]
    fn fr44_a_skill_aims_toward_the_pointer_and_casts_on_release() {
        let q = key('q');
        let mut mapper = only(vec![KeyControl {
            keys: vec![q],
            ..KeyControl::new(ControlKind::Skill, 0.5, 0.5)
        }]);
        let now = Instant::now();
        // The pointer is far right of the button: the touch goes as far as the reach (0.12 of
        // 500, 60 px) that way.
        mapper.pointer_at(Some((900.0, 250.0)));
        let pressed = mapper.press(Trigger::Key(q), true, now).unwrap();
        assert!(near_by(FIRST, &pressed[0], TouchPhase::Down, 500.0, 250.0));
        assert!(near_by(FIRST, &pressed[1], TouchPhase::Move, 560.0, 250.0));
        assert!(mapper.follows_pointer());
        // Inside the reach it follows the pointer itself.
        let followed = mapper.pointer_at(Some((500.0, 220.0)));
        assert!(near_by(FIRST, &followed[0], TouchPhase::Move, 500.0, 220.0));
        // The release casts: the touch lifts where it is.
        let cast = mapper.press(Trigger::Key(q), false, now).unwrap();
        assert!(near_by(FIRST, &cast[0], TouchPhase::Up, 500.0, 220.0));
        assert!(!mapper.touching());
        assert!(mapper.pointer_at(Some((0.0, 0.0))).is_empty());
    }

    #[test]
    fn fr44_the_wheel_pinches_or_scrolls_at_the_control() {
        let mut mapper = only(vec![KeyControl {
            mouse_button: WHEEL_UP,
            radius: 0.2,
            ..KeyControl::new(ControlKind::Scroll, 0.5, 0.5)
        }]);
        let now = Instant::now();
        // The wheel up: two fingers on either side move apart.
        let out = mapper.mouse(WHEEL_UP, true, false, now).unwrap();
        let downs: Vec<&Touch> = out
            .iter()
            .filter(|touch| touch.phase == TouchPhase::Down)
            .collect();
        assert_eq!(downs.len(), 2);
        assert_ne!(downs[0].pointer_id, downs[1].pointer_id);
        assert!(near_by(FIRST, downs[0], TouchPhase::Down, 475.0, 250.0));
        assert!(near_by(SECOND, downs[1], TouchPhase::Down, 525.0, 250.0));
        let later = mapper.tick(now + SWIPE_TIME * 2);
        let ups: Vec<&Touch> = later
            .iter()
            .filter(|touch| touch.phase == TouchPhase::Up)
            .collect();
        assert!(near_by(FIRST, ups[0], TouchPhase::Up, 400.0, 250.0));
        assert!(near_by(SECOND, ups[1], TouchPhase::Up, 600.0, 250.0));
        // The wheel down brings them together.
        let out = mapper.mouse(WHEEL_DOWN, true, false, now).unwrap();
        assert!(out
            .iter()
            .any(|touch| near_by(FIRST, touch, TouchPhase::Down, 400.0, 250.0)));
        mapper.tick(now + SWIPE_TIME * 2);
        // In the drag mode one finger drags down for the wheel up.
        let mut drag = only(vec![KeyControl {
            mouse_button: WHEEL_UP,
            radius: 0.2,
            mode: SCROLL_DRAG,
            ..KeyControl::new(ControlKind::Scroll, 0.5, 0.5)
        }]);
        let out = drag.mouse(WHEEL_UP, true, false, now).unwrap();
        assert_eq!(out.len(), 1);
        let later = drag.tick(now + SWIPE_TIME * 2);
        assert!(near_by(
            FIRST,
            later.last().unwrap(),
            TouchPhase::Up,
            500.0,
            350.0
        ));
    }

    #[test]
    fn fr44_tilt_sends_a_tilted_reading_or_drags() {
        // An app that reads the accelerometer: its reading turns.
        let upright = dsx_hal::sensors::HostReading::Acceleration {
            x: 0.0,
            y: 0.0,
            z: 9.8,
        };
        let dsx_hal::sensors::HostReading::Acceleration { x, z, .. } =
            dsx_hal::sensors::tilted(upright, TILT_ANGLE)
        else {
            panic!("an acceleration stays one");
        };
        assert!(x > 4.0 && z < 9.8);
        // No app reads it here: the keys drag from the point instead.
        let (a, d) = (key('a'), key('d'));
        let mut mapper = only(vec![KeyControl {
            keys: vec![a, d],
            ..KeyControl::new(ControlKind::Tilt, 0.5, 0.5)
        }]);
        let now = Instant::now();
        let left = mapper.press(Trigger::Key(a), true, now).unwrap();
        assert!(near_by(FIRST, &left[0], TouchPhase::Down, 500.0, 250.0));
        assert!(near_by(FIRST, &left[1], TouchPhase::Move, 475.0, 250.0));
        let up = mapper.press(Trigger::Key(a), false, now).unwrap();
        assert!(near_by(FIRST, &up[0], TouchPhase::Up, 475.0, 250.0));
        let right = mapper.press(Trigger::Key(d), true, now).unwrap();
        assert!(near_by(FIRST, &right[1], TouchPhase::Move, 525.0, 250.0));
    }

    #[test]
    fn fr44_the_skill_wheel_taps_the_option_the_pointer_picks() {
        let e = key('e');
        let mut mapper = only(vec![KeyControl {
            keys: vec![e],
            ..KeyControl::new(ControlKind::Wheel, 0.5, 0.5)
        }]);
        let now = Instant::now();
        assert_eq!(mapper.press(Trigger::Key(e), true, now), Some(vec![]));
        assert!(mapper.wheel_open(0));
        // The pointer left of the middle picks the left option.
        mapper.pointer_at(Some((400.0, 255.0)));
        assert_eq!(mapper.wheel_pick(0), Some(1));
        let tapped = mapper.press(Trigger::Key(e), false, now).unwrap();
        assert!(near_by(FIRST, &tapped[0], TouchPhase::Down, 440.0, 250.0));
        assert!(near_by(FIRST, &tapped[1], TouchPhase::Up, 440.0, 250.0));
        assert!(!mapper.wheel_open(0));
        // Near the middle nothing is picked, and the release taps nothing.
        mapper.press(Trigger::Key(e), true, now);
        mapper.pointer_at(Some((502.0, 250.0)));
        assert_eq!(mapper.press(Trigger::Key(e), false, now), Some(vec![]));
    }

    #[test]
    fn fr44_a_floating_joystick_starts_at_the_pointer() {
        let w = WASD[0];
        let mut mapper = only(vec![KeyControl {
            mode: JOYSTICK_FLOATING,
            ..KeyControl::new(ControlKind::Joystick, 0.5, 0.5)
        }]);
        let now = Instant::now();
        // Inside its circle (60 px): it starts at the pointer.
        mapper.pointer_at(Some((520.0, 270.0)));
        let out = mapper.press(Trigger::Key(w), true, now).unwrap();
        assert!(near_by(FIRST, &out[0], TouchPhase::Down, 520.0, 270.0));
        assert!(near_by(FIRST, &out[1], TouchPhase::Move, 520.0, 210.0));
        mapper.press(Trigger::Key(w), false, now);
        // Outside it: at its own point, as a fixed one.
        mapper.pointer_at(Some((900.0, 50.0)));
        let out = mapper.press(Trigger::Key(w), true, now).unwrap();
        assert!(near_by(FIRST, &out[0], TouchPhase::Down, 500.0, 250.0));
    }

    #[test]
    fn fr44_an_eight_way_joystick_snaps_its_direction() {
        let (x, y) = eight_way(1.0, 0.3);
        assert!((x - 1.044).abs() < 0.01 && y.abs() < 1e-5);
        let (x, y) = eight_way(0.8, 0.6);
        assert!((x - y).abs() < 1e-5);
        let mut mapper = only(vec![KeyControl {
            mode: JOYSTICK_EIGHT_WAY,
            pad_stick: PAD_STICK_LEFT,
            keys: Vec::new(),
            ..KeyControl::new(ControlKind::Joystick, 0.5, 0.5)
        }]);
        let now = Instant::now();
        let out = mapper.pad(
            PadInput {
                pad_id: 1,
                left: (0.9, 0.3),
                ..PadInput::default()
            },
            true,
            now,
        );
        let last = out.last().unwrap();
        assert!((last.y - 250.0).abs() < 1e-3, "{out:?}");
    }

    #[test]
    fn fr44_a_control_is_named_turned_into_another_kind_faded_and_its_hint_hidden() {
        let size = (1000.0, 500.0);
        let mut editor = KeyMapEditor::new(KeyMap::empty("com.example.game"));
        assert!(editor.add(ControlKind::Tap, (500.0, 250.0), size));
        editor.capture(0);
        editor.key(SPACE);
        // The name is typed in place: Backspace takes a character and Enter ends it.
        assert!(editor.name());
        assert!(editor.naming());
        assert!(editor.typed("Jumpx\u{7}"));
        assert_eq!(editor.key(keycode::DEL), EditorKey::Changed);
        assert_eq!(
            editor.key(SPACE),
            EditorKey::Nothing,
            "a key types no key while naming"
        );
        assert_eq!(editor.key(keycode::ENTER), EditorKey::Changed);
        assert!(!editor.naming());
        assert_eq!(editor.map.controls[0].name, "Jump");
        assert_eq!(editor.map.controls[0].keys, vec![SPACE]);
        assert!(!editor.typed("more"));
        // A name is one step to undo.
        assert!(editor.undo());
        assert_eq!(editor.map.controls[0].name, "");
        assert!(editor.redo());
        // Turned into a hold where it is, it keeps its name and its key.
        let x = editor.map.controls[0].x;
        assert!(editor.set_kind(0, ControlKind::Hold));
        let control = &editor.map.controls[0];
        assert_eq!(
            (control.kind, control.x, control.name.as_str()),
            (ControlKind::Hold, x, "Jump")
        );
        assert_eq!(control.keys, vec![SPACE]);
        // A view only when the map has none.
        assert!(editor.add(ControlKind::MouseView, (200.0, 200.0), size));
        assert!(!editor.set_kind(0, ControlKind::Fire));
        // Opacity in tenths, never under the floor, full kept as 0.
        assert!(editor.opacity_by(0, -3));
        assert_eq!(editor.map.controls[0].opacity, 70);
        editor.opacity_by(0, -20);
        assert_eq!(editor.map.controls[0].opacity, MIN_OPACITY);
        editor.opacity_by(0, 20);
        assert_eq!(editor.map.controls[0].opacity, 0);
        editor.opacity_by(0, -5);
        // The hint hidden, and all of it crosses the wire and is checked.
        assert!(editor.toggle_hint(0));
        let map = editor.map.clone();
        assert!(map.clone().checked(&TEST_GUEST).is_ok());
        assert_eq!(KeyMap::from_wire(&map.to_wire()), map);
        let mark = &marks(&map, (0.0, 0.0), size, None)[0];
        assert_eq!(
            (mark.name.as_str(), mark.opacity, mark.hint_hidden),
            ("Jump", 50, true)
        );
        let mut faint = map.clone();
        faint.controls[0].opacity = 10;
        assert!(faint.checked(&TEST_GUEST).is_err());
        let mut long = map;
        long.controls[0].name = "x".repeat(MAX_NAME + 1);
        assert!(long.checked(&TEST_GUEST).is_err());
    }

    #[test]
    fn fr44_a_key_cell_takes_keys_only_once_clicked() {
        let mut editor = KeyMapEditor::new(KeyMap::empty("com.example.game"));
        let size = (1000.0, 500.0);
        assert!(editor.add(ControlKind::Joystick, (500.0, 250.0), size));
        // Not clicked: a key does nothing.
        assert_eq!(editor.key(key('i')), EditorKey::Nothing);
        // The up cell clicked takes I in place of W.
        assert!(editor.capture(0));
        assert_eq!(editor.capturing(), Some(0));
        assert_eq!(editor.key(key('i')), EditorKey::Changed);
        assert_eq!(editor.map.controls[0].keys[0], key('i'));
        assert_eq!(editor.capturing(), None);
        // Esc in a waiting cell cancels only the wait.
        assert!(editor.capture(1));
        assert_eq!(editor.key(keycode::ESCAPE), EditorKey::Changed);
        assert_eq!(editor.capturing(), None);
        assert_eq!(editor.map.controls[0].keys[1], WASD[1]);
        // A scroll's two ways; Backspace clears the waiting one.
        assert!(editor.add(ControlKind::Scroll, (200.0, 200.0), size));
        assert!(editor.capture(0));
        editor.key(key('r'));
        assert!(editor.capture(1));
        editor.key(key('f'));
        assert_eq!(editor.map.controls[1].keys, vec![key('r'), key('f')]);
        assert!(editor.capture(1));
        editor.key(keycode::DEL);
        assert_eq!(editor.map.controls[1].keys, vec![key('r')]);
        // A mouse view has no key cell.
        assert!(editor.add(ControlKind::MouseView, (500.0, 250.0), size));
        assert!(!editor.capture(0));
    }

    #[test]
    fn fr44_mouse_view_drags_a_touch_in_its_area() {
        let mut mapper = view_mapper(1.0);
        let mut sink = Sink::default();
        // Off until its shortcut turns it on: the mouse's motion does nothing.
        assert!(mapper.view_motion(10.0, 0.0).is_empty());
        assert!(mapper.set_view(true).is_empty());
        assert!(mapper.view_on());
        // The first motion presses at the centre and moves by it.
        let first = mapper.view_motion(10.0, 0.0);
        sink.take(&first);
        assert_eq!(first.len(), 2);
        assert!(near(&first[0], TouchPhase::Down, 500.0, 250.0));
        assert!(near(&first[1], TouchPhase::Move, 510.0, 250.0));
        // The next moves on from there, holding the touch down.
        let next = mapper.view_motion(30.0, -40.0);
        sink.take(&next);
        assert_eq!(next.len(), 1);
        assert!(near(&next[0], TouchPhase::Move, 540.0, 210.0));
        // A motion past the circle's edge lifts at the edge, presses at the centre again and
        // goes on there with the rest of the motion.
        let edge_x = 500.0 + (100.0_f32 * 100.0 - 40.0 * 40.0).sqrt();
        let wrapped = mapper.view_motion(100.0, 0.0);
        sink.take(&wrapped);
        assert_eq!(wrapped.len(), 4, "{wrapped:?}");
        assert!(near(&wrapped[0], TouchPhase::Move, edge_x, 210.0));
        assert!(near(&wrapped[1], TouchPhase::Up, edge_x, 210.0));
        assert!(near(&wrapped[2], TouchPhase::Down, 500.0, 250.0));
        let rest = 100.0 - (edge_x - 540.0);
        assert!(near(&wrapped[3], TouchPhase::Move, 500.0 + rest, 250.0));
        // Turning it off lifts the touch once.
        sink.take(&mapper.set_view(false));
        sink.all_lifted();
        assert!(mapper.view_motion(5.0, 5.0).is_empty());
        // The sensitivity scales the motion.
        let mut doubled = view_mapper(2.0);
        doubled.set_view(true);
        let moved = doubled.view_motion(10.0, -5.0);
        assert!(near(&moved[1], TouchPhase::Move, 520.0, 240.0));
        let mut halved = view_mapper(0.5);
        halved.set_view(true);
        let moved = halved.view_motion(10.0, -5.0);
        assert!(near(&moved[1], TouchPhase::Move, 505.0, 247.5));
    }

    #[test]
    fn fr44_a_mouse_view_never_drags_its_touch_out_of_the_window() {
        let mut map = view_map(1.0);
        // A circle that reaches past the window's right side.
        map.controls[1].x = 0.95;
        let mut mapper = TouchMapper::new(map);
        mapper.set_size(1000.0, 500.0);
        let mut sink = Sink::default();
        mapper.set_view(true);
        let moved = mapper.view_motion(80.0, 0.0);
        sink.take(&moved);
        assert!(near(&moved[1], TouchPhase::Move, 1000.0, 250.0));
        assert!(near(&moved[2], TouchPhase::Up, 1000.0, 250.0));
        assert!(near(&moved[3], TouchPhase::Down, 950.0, 250.0));
        assert!(moved.iter().all(|touch| touch.x <= 1000.0));
        // A motion far larger than the area presses again a few times at most, and waits at
        // the centre.
        let huge = mapper.view_motion(100_000.0, 0.0);
        sink.take(&huge);
        let presses = huge
            .iter()
            .filter(|touch| touch.phase == TouchPhase::Down)
            .count();
        assert!(presses <= MAX_VIEW_WRAPS + 1);
        sink.take(&mapper.set_view(false));
        sink.all_lifted();
    }

    #[test]
    fn fr44_the_mouse_view_turns_on_only_with_the_map_and_off_with_every_end() {
        // A map that is off, or that has no mouse view, turns nothing on.
        let mut off = TouchMapper::new(KeyMap {
            on: false,
            ..view_map(1.0)
        });
        off.set_size(1000.0, 500.0);
        off.set_view(true);
        assert!(!off.view_on());
        let mut none = mapper();
        none.set_view(true);
        assert!(!none.view_on());
        for why in [
            MapEnd::FocusLost,
            MapEnd::SystemLoop,
            MapEnd::EditorOpened,
            MapEnd::WindowClosed,
            MapEnd::Minimized,
        ] {
            let mut mapper = view_mapper(1.0);
            let mut sink = Sink::default();
            mapper.set_view(true);
            sink.take(&mapper.view_motion(3.0, 3.0));
            sink.take(&mapper.end(why));
            sink.all_lifted();
            assert!(!mapper.view_on(), "{why:?}");
            assert!(mapper.view_motion(3.0, 3.0).is_empty(), "{why:?}");
        }
        // The mouse letting go of a mapped button leaves the mouse view on.
        let mut mapper = view_mapper(1.0);
        mapper.set_view(true);
        mapper.view_motion(3.0, 3.0);
        assert!(mapper.end(MapEnd::MouseLost).is_empty());
        assert!(mapper.view_on());
        // A text field, the map turned off and a new map turn it off too.
        let ends: [fn(&mut TouchMapper) -> Vec<Touch>; 3] = [
            |mapper| mapper.set_text_field(true),
            |mapper| mapper.set_on(false),
            |mapper| mapper.set_map(view_map(1.0)),
        ];
        for end in ends {
            let mut mapper = view_mapper(1.0);
            let mut sink = Sink::default();
            mapper.set_view(true);
            sink.take(&mapper.view_motion(3.0, 3.0));
            sink.take(&end(&mut mapper));
            sink.all_lifted();
            assert!(!mapper.view_on());
        }
    }

    #[test]
    fn fr44_a_paused_mouse_view_lifts_its_touch_and_presses_again_at_the_centre() {
        let mut mapper = view_mapper(1.0);
        let mut sink = Sink::default();
        mapper.set_view(true);
        sink.take(&mapper.view_motion(20.0, 0.0));
        sink.take(&mapper.view_paused());
        sink.all_lifted();
        assert!(mapper.view_on());
        let again = mapper.view_motion(5.0, 0.0);
        sink.take(&again);
        assert!(near(&again[0], TouchPhase::Down, 500.0, 250.0));
        assert!(near(&again[1], TouchPhase::Move, 505.0, 250.0));
    }

    #[test]
    fn fr44_a_map_with_a_mouse_view_and_no_key_is_kept_and_round_trips() {
        let map = view_map(1.5);
        assert!(map.clone().checked(&TEST_GUEST).is_ok());
        // A map whose only control is the mouse view works: its shortcut works it.
        let alone = KeyMap {
            controls: vec![map.controls[1].clone()],
            ..map.clone()
        };
        assert!(alone.clone().checked(&TEST_GUEST).is_ok());
        assert_eq!(alone.without_broken(), (alone.clone(), 0));
        assert!(TouchMapper::new(alone).active());
        // The file and the local API keep its kind and sensitivity.
        let text = export(&TEST_MAPS, &map);
        assert!(text.contains("\"mouse-view\""));
        assert!(text.contains("\"sensitivity\": 1.5"));
        assert_eq!(import(&TEST_MAPS, &text).unwrap(), (map.clone(), 0));
        assert_eq!(KeyMap::from_wire(&map.to_wire()), map);
        assert_eq!(
            map.to_wire().controls[1].kind,
            types::KeyControlKind::MouseView as i32
        );
        // A second mouse view is refused, and left out of a file that holds one.
        let mut two = map.clone();
        two.controls
            .push(KeyControl::new(ControlKind::MouseView, 0.2, 0.2));
        assert!(two.clone().checked(&TEST_GUEST).is_err());
        let (kept, left_out) = import(&TEST_MAPS, &export(&TEST_MAPS, &two)).unwrap();
        assert_eq!((kept, left_out), (map.clone(), 1));
        // A key or button on a mouse view, or a sensitivity out of bounds, is refused.
        let mut keyed = map.clone();
        keyed.controls[1].keys = vec![key('v')];
        assert!(keyed.checked(&TEST_GUEST).is_err());
        let mut fast = map.clone();
        fast.controls[1].sensitivity = 50.0;
        assert!(fast.checked(&TEST_GUEST).is_err());
        let mut still = map.clone();
        still.controls[1].sensitivity = 0.0;
        assert!(still.checked(&TEST_GUEST).is_err());
        // Assigning a key to it changes nothing.
        assert_eq!(map.assigned(1, Trigger::Key(key('v'))), map);
    }

    #[test]
    fn fr44_the_editor_adds_one_mouse_view_and_sets_its_sensitivity() {
        let size = (1000.0, 500.0);
        let mut editor = KeyMapEditor::new(KeyMap::empty("com.example.game"));
        assert!(editor.add(ControlKind::Tap, (500.0, 250.0), size));
        assert!(editor.add(ControlKind::MouseView, (500.0, 250.0), size));
        let view = &editor.map.controls[1];
        assert_eq!(view.kind, ControlKind::MouseView);
        assert_eq!(view.radius, DEFAULT_VIEW_RADIUS);
        assert_eq!(view.sensitivity, DEFAULT_SENSITIVITY);
        // A second one selects the first instead.
        editor.selected = Some(0);
        assert!(!editor.add(ControlKind::MouseView, (100.0, 100.0), size));
        assert_eq!(editor.selected, Some(1));
        assert_eq!(editor.map.controls.len(), 2);
        editor.set_sensitivity(1, 250);
        assert_eq!(editor.map.controls[1].sensitivity, 2.5);
        editor.set_sensitivity(1, 5_000);
        assert_eq!(editor.map.controls[1].sensitivity, MAX_SENSITIVITY);
        // The tap inside its area is still found by its body; the area's edge resizes it.
        assert_eq!(
            editor_hit(&editor.map, size, (500.0, 250.0), 1.0),
            Some((0, EditorPart::Body))
        );
        assert_eq!(
            editor_hit(&editor.map, size, (650.0, 250.0), 1.0),
            Some((1, EditorPart::Edge))
        );
        assert_eq!(
            editor_hit(&editor.map, size, (600.0, 250.0), 1.0),
            Some((1, EditorPart::Body))
        );
        // It is kept with no key; its mark names its shortcut.
        let (kept, left_out) = editor.finished();
        assert_eq!(left_out, 1, "the tap had no key");
        assert_eq!(kept.controls[0].kind, ControlKind::MouseView);
        assert!(kept.clone().checked(&TEST_GUEST).is_ok());
        let mark = &marks(&kept, (0.0, 0.0), size, None)[0];
        assert_eq!(mark.label, "Ctrl+Shift+M");
        assert!(mark.assigned);
        assert_eq!(sensitivity_label(2.5), "\u{d7}2.5");
        assert_eq!(sensitivity_label(1.0), "\u{d7}1");
        assert_eq!(sensitivity_label(0.25), "\u{d7}0.25");
    }

    #[test]
    fn fr44_keys_are_labelled_as_on_a_key_cap() {
        assert_eq!(key_label(key('w')), "W");
        assert_eq!(key_label(SPACE), "Space");
        assert_eq!(key_label(keycode::F1 + 4), "F5");
        assert_eq!(control_label(&game_map().controls[1]), "WASD");
        assert_eq!(control_label(&game_map().controls[5]), "RMB");
        assert_eq!(
            control_label(&KeyControl::new(ControlKind::Tap, 0.5, 0.5)),
            "?"
        );
    }

    /// A map whose hold the left button works, with a mouse view.
    fn left_hold_map() -> KeyMap {
        KeyMap {
            package_name: "com.example.game".into(),
            on: true,
            profile: String::new(),
            profiles: Vec::new(),
            theme: String::new(),
            controls: vec![
                KeyControl {
                    mouse_button: LEFT_BUTTON,
                    ..KeyControl::new(ControlKind::Hold, 0.8, 0.8)
                },
                KeyControl::new(ControlKind::MouseView, 0.5, 0.5),
            ],
        }
    }

    #[test]
    fn fr44_the_mapper_takes_the_left_button_only_while_the_mouse_view_has_the_mouse() {
        let now = Instant::now();
        let mut mapper = TouchMapper::new(left_hold_map());
        mapper.set_size(1000.0, 500.0);
        // The mouse view is off: the left button is the app's click, press and release.
        assert_eq!(mapper.mouse(LEFT_BUTTON, true, false, now), None);
        assert_eq!(mapper.mouse(LEFT_BUTTON, false, false, now), None);
        // The view on but the pointer not locked for it (an app holds capture): still the
        // app's.
        mapper.set_view(true);
        assert!(mapper.view_on());
        assert_eq!(mapper.mouse(LEFT_BUTTON, true, false, now), None);
        assert_eq!(mapper.mouse(LEFT_BUTTON, false, false, now), None);
        // The view on and holding the mouse: the left button holds its touch, and its release
        // lifts it. Neither reaches the app.
        let down = mapper
            .mouse(LEFT_BUTTON, true, true, now)
            .expect("the map's");
        assert_eq!(down.len(), 1);
        assert_eq!(down[0].phase, TouchPhase::Down);
        assert_eq!((down[0].x, down[0].y), (800.0, 400.0));
        assert!(mapper.holds_mouse());
        let up = mapper
            .mouse(LEFT_BUTTON, false, true, now)
            .expect("the map's");
        assert_eq!(up.len(), 1);
        assert_eq!(up[0].phase, TouchPhase::Up);
        // Off again: the app's click once more.
        mapper.set_view(false);
        assert_eq!(mapper.mouse(LEFT_BUTTON, true, true, now), None);
        assert_eq!(mapper.mouse(LEFT_BUTTON, false, true, now), None);
    }

    #[test]
    fn fr44_the_left_buttons_control_lets_go_when_the_mouse_view_loses_the_mouse() {
        let now = Instant::now();
        for paused in [false, true] {
            let mut mapper = TouchMapper::new(left_hold_map());
            mapper.set_size(1000.0, 500.0);
            mapper.set_view(true);
            mapper
                .mouse(LEFT_BUTTON, true, true, now)
                .expect("the map's");
            // The view turned off (its shortcut), or an app took capture, with the button down:
            // the touch lifts once.
            let lifted = if paused {
                mapper.view_paused()
            } else {
                mapper.set_view(false)
            };
            let ups = lifted
                .iter()
                .filter(|touch| touch.phase == TouchPhase::Up)
                .count();
            assert_eq!(ups, 1, "paused: {paused}");
            assert!(!mapper.holds_mouse(), "paused: {paused}");
            // The button's release, when it comes, is still the map's and lifts nothing more.
            assert_eq!(
                mapper.mouse(LEFT_BUTTON, false, false, now),
                Some(Vec::new()),
                "paused: {paused}"
            );
            // The next press with the view off (or without the mouse) is the app's, release too.
            assert_eq!(mapper.mouse(LEFT_BUTTON, true, false, now), None);
            assert_eq!(mapper.mouse(LEFT_BUTTON, false, false, now), None);
        }
    }

    #[test]
    fn fr44_the_left_button_works_a_tap_and_a_repeat_while_the_mouse_view_is_on() {
        let now = Instant::now();
        for kind in [ControlKind::Tap, ControlKind::Repeat] {
            let mut map = left_hold_map();
            map.controls[0].kind = kind;
            map.controls[0].interval_ms = DEFAULT_INTERVAL_MS;
            assert!(map.clone().checked(&TEST_GUEST).is_ok(), "{kind:?}");
            let mut mapper = TouchMapper::new(map);
            mapper.set_size(1000.0, 500.0);
            mapper.set_view(true);
            let down = mapper
                .mouse(LEFT_BUTTON, true, true, now)
                .expect("the map's");
            let phases: Vec<TouchPhase> = down.iter().map(|touch| touch.phase).collect();
            assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up], "{kind:?}");
            if kind == ControlKind::Repeat {
                assert!(mapper.next_due().is_some(), "a held repeat taps again");
            }
            mapper
                .mouse(LEFT_BUTTON, false, true, now)
                .expect("the map's");
            assert_eq!(mapper.next_due(), None, "{kind:?}");
        }
    }

    #[test]
    fn fr44_the_left_button_is_kept_exported_and_imported_with_its_label() {
        let map = left_hold_map();
        let (imported, left_out) = import(&TEST_MAPS, &export(&TEST_MAPS, &map)).unwrap();
        assert_eq!((imported.clone(), left_out), (map.clone(), 0));
        assert_eq!(imported.controls[0].mouse_button, LEFT_BUTTON);
        assert_eq!(control_label(&imported.controls[0]), "LMB");
        let wire = KeyMap::from_wire(&map.to_wire());
        assert_eq!(wire, map);
        // The editor gives the left button to a control, and takes it from any other.
        let mut both = map.clone();
        both.controls.push(KeyControl {
            keys: vec![SPACE],
            ..KeyControl::new(ControlKind::Tap, 0.2, 0.2)
        });
        let moved = both.assigned(2, Trigger::Mouse(LEFT_BUTTON));
        assert_eq!(moved.controls[2].mouse_button, LEFT_BUTTON);
        assert_eq!(moved.controls[0].mouse_button, 0);
    }

    #[test]
    fn fr44_a_control_takes_several_keys() {
        let mut map = game_map();
        // The hold on F takes G too: either works it, and it lets go when both are up.
        let g = key('g');
        map = map.toggled(2, Trigger::Key(g));
        assert_eq!(map.controls[2].keys, vec![key('f'), g]);
        assert!(map.clone().checked(&TEST_GUEST).is_ok());
        let mut mapper = TouchMapper::new(map.clone());
        mapper.set_size(1000.0, 500.0);
        let now = Instant::now();
        let down = mapper.press(Trigger::Key(g), true, now).unwrap();
        assert_eq!(down.len(), 1);
        assert_eq!(down[0].phase, TouchPhase::Down);
        // F too: the touch stays as it is.
        assert_eq!(
            mapper.press(Trigger::Key(key('f')), true, now),
            Some(vec![])
        );
        assert_eq!(mapper.press(Trigger::Key(g), false, now), Some(vec![]));
        let up = mapper.press(Trigger::Key(key('f')), false, now).unwrap();
        assert_eq!(up.len(), 1);
        assert_eq!(up[0].phase, TouchPhase::Up);
        // Toggling a key off takes it away; five keys are too many.
        assert_eq!(
            map.toggled(2, Trigger::Key(g)).controls[2].keys,
            vec![key('f')]
        );
        let mut many = game_map();
        many.controls[2].keys = (0..5).map(|n| keycode::A + n).collect();
        assert!(many.checked(&TEST_GUEST).is_err());
    }

    #[test]
    fn fr44_the_wheel_taps_its_control() {
        let mut map = game_map();
        map.controls.push(KeyControl {
            mouse_button: WHEEL_UP,
            ..KeyControl::new(ControlKind::Hold, 0.3, 0.3)
        });
        assert!(map.clone().checked(&TEST_GUEST).is_ok());
        assert_eq!(mouse_label(WHEEL_DOWN), "Wheel\u{2193}");
        let mut mapper = TouchMapper::new(map);
        mapper.set_size(1000.0, 500.0);
        let now = Instant::now();
        let turned = mapper.mouse(WHEEL_UP, true, false, now).unwrap();
        let phases: Vec<TouchPhase> = turned.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert!(!mapper.touching());
        assert_eq!(mapper.mouse(WHEEL_DOWN, true, false, now), None);
    }

    #[test]
    fn fr44_a_conflict_marks_both_controls() {
        let mut map = game_map();
        map.controls.push(tap_at(0.3, 0.3, SPACE));
        let marks = marks(&map, (0.0, 0.0), (1000.0, 500.0), None);
        let conflicted: Vec<usize> = marks
            .iter()
            .filter(|mark| mark.conflict)
            .map(|mark| mark.index)
            .collect();
        assert_eq!(conflicted, vec![0, 6]);
        // The editor's key capture adds the key and leaves the other control's.
        let mut editor = KeyMapEditor::new(game_map());
        editor.selected = Some(2);
        assert!(editor.capture(0));
        assert_eq!(editor.key(SPACE), EditorKey::Changed);
        assert_eq!(editor.map.conflicts(), vec![0, 2]);
        assert_eq!(editor.save_check(), SaveCheck::Conflicts(2));
    }

    #[test]
    fn fr44_undo_and_redo_go_back_and_forth_until_the_editor_closes() {
        let size = (1000.0, 500.0);
        let mut editor = KeyMapEditor::new(KeyMap::empty("com.example.game"));
        assert!(!editor.can_undo());
        assert!(editor.add(ControlKind::Tap, (500.0, 250.0), size));
        editor.capture(0);
        editor.key(SPACE);
        // A drag is one change, however far it went.
        editor.press((500.0, 250.0), size, 1.0);
        editor.drag_to((550.0, 250.0), size);
        editor.drag_to((600.0, 250.0), size);
        editor.release();
        let moved = editor.map.clone();
        assert!(editor.undo());
        assert!((editor.map.controls[0].x - 0.5).abs() < 1e-6);
        assert!(editor.undo());
        assert!(editor.map.controls[0].keys.is_empty());
        assert!(editor.undo());
        assert!(editor.map.controls.is_empty());
        assert!(!editor.undo());
        assert!(editor.redo() && editor.redo() && editor.redo());
        assert_eq!(editor.map, moved);
        assert!(!editor.redo());
        // Ctrl+Z and Ctrl+Y do the same; a new change drops what was undone.
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        assert_eq!(
            editor.key_held(keycode::letter('z').unwrap(), ctrl),
            EditorKey::Changed
        );
        assert_eq!(
            editor.key_held(keycode::letter('y').unwrap(), ctrl),
            EditorKey::Changed
        );
        assert_eq!(editor.map, moved);
        editor.undo();
        editor.delete(0);
        assert!(!editor.can_redo());
    }

    #[test]
    fn fr44_a_pad_button_works_its_control() {
        let mut map = game_map();
        map.controls[0].pad_buttons = vec![dsx_hal::gamepads::buttons::A];
        assert!(map.clone().checked(&TEST_GUEST).is_ok());
        let mut mapper = TouchMapper::new(map);
        mapper.set_size(1000.0, 500.0);
        let now = Instant::now();
        let pressed = mapper.pad(
            PadInput::of(1, dsx_hal::gamepads::buttons::A, (0, 0), (0, 0)),
            true,
            now,
        );
        let phases: Vec<TouchPhase> = pressed.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert!(mapper.lit(0));
        // The same state again (a stick moved) presses nothing; the release lets go.
        assert!(mapper
            .pad(
                PadInput::of(1, dsx_hal::gamepads::buttons::A, (10, 0), (0, 0)),
                true,
                now
            )
            .is_empty());
        mapper.pad(PadInput::of(1, 0, (0, 0), (0, 0)), true, now);
        assert!(!mapper.lit(0));
    }

    #[test]
    fn fr44_a_pad_stick_moves_the_joystick() {
        let mut map = game_map();
        map.controls[1].pad_stick = PAD_STICK_LEFT;
        assert!(map.clone().checked(&TEST_GUEST).is_ok());
        let mut mapper = TouchMapper::new(map);
        mapper.set_size(1000.0, 500.0);
        let now = Instant::now();
        // Full right on the left stick: the touch lands on the centre and moves its radius
        // right.
        let moved = mapper.pad(PadInput::of(1, 0, (32767, 0), (0, 0)), true, now);
        assert_eq!(moved[0].phase, TouchPhase::Down);
        assert_eq!(moved[1].phase, TouchPhase::Move);
        let reach = 0.12 * 500.0;
        assert!((moved[1].x - (200.0 + reach)).abs() < 0.5);
        let (sides, knob) = mapper.joystick_state(1);
        assert_eq!(sides, [false, false, false, true]);
        assert!((knob.0 - 1.0).abs() < 1e-3);
        // Back in the dead zone: it lifts.
        let lifted = mapper.pad(PadInput::of(1, 0, (1000, 0), (0, 0)), true, now);
        assert_eq!(lifted.len(), 1);
        assert_eq!(lifted[0].phase, TouchPhase::Up);
        // A controller that goes away lets go of what it held.
        mapper.pad(PadInput::of(1, 0, (32767, 0), (0, 0)), true, now);
        let gone = mapper.pad(PadInput::of(1, 0, (0, 0), (0, 0)), false, now);
        assert_eq!(gone.last().map(|touch| touch.phase), Some(TouchPhase::Up));
    }

    #[test]
    fn fr44_the_joystick_state_follows_its_keys_and_lights_the_diagonal() {
        let mut mapper = mapper();
        let now = Instant::now();
        mapper.press(Trigger::Key(key('w')), true, now);
        mapper.press(Trigger::Key(key('d')), true, now);
        let (sides, knob) = mapper.joystick_state(1);
        assert_eq!(sides, [true, false, false, true]);
        assert!(knob.0 > 0.5 && knob.1 < -0.5);
        assert!(mapper.lit(1));
    }

    #[test]
    fn fr44_an_app_keeps_several_profiles_and_one_is_current() {
        let map = game_map();
        assert_eq!(map.profile_name(), DEFAULT_PROFILE);
        let sniper = map.with_profile("Sniper", Preset::Empty).unwrap();
        assert_eq!(sniper.profile_name(), "Sniper");
        assert!(sniper.controls.is_empty());
        assert_eq!(sniper.profile_names(), vec!["Sniper", DEFAULT_PROFILE]);
        assert!(sniper.with_profile("sniper", Preset::Empty).is_err());
        let back = sniper.switched(DEFAULT_PROFILE).unwrap();
        assert_eq!(back.controls, map.controls);
        assert_eq!(back.next_profile().profile_name(), "Sniper");
        let renamed = back.renamed("Sniper", "Scope").unwrap();
        assert_eq!(renamed.profile_names(), vec![DEFAULT_PROFILE, "Scope"]);
        let removed = renamed.without_profile(DEFAULT_PROFILE).unwrap();
        assert_eq!(removed.profile_name(), "Scope");
        assert!(removed.without_profile("Scope").is_err());
        // The service keeps them, and the wire carries them.
        assert!(renamed.clone().checked(&TEST_GUEST).is_ok());
        assert_eq!(KeyMap::from_wire(&renamed.to_wire()), renamed);
        let mut twins = renamed.clone();
        twins.profiles.push(KeyProfile {
            name: "scope".into(),
            controls: Vec::new(),
        });
        assert!(twins.checked(&TEST_GUEST).is_err());
    }

    #[test]
    fn fr44_each_preset_makes_a_working_profile() {
        for preset in Preset::ALL {
            let map = KeyMap::empty("com.example.game")
                .with_profile(preset.name(), preset)
                .unwrap();
            let (kept, left_out) = map.without_broken();
            assert_eq!(left_out, 0, "{preset:?}");
            assert!(kept.checked(&TEST_GUEST).is_ok(), "{preset:?}");
            assert_eq!(Preset::from_name(preset.name()), Some(preset));
            assert_eq!(map.controls.is_empty(), preset == Preset::Empty);
        }
    }

    #[test]
    fn fr44_a_profile_exports_and_imports_unchanged() {
        let map = game_map().with_profile("Sniper", Preset::Shooter).unwrap();
        let file = export(&TEST_MAPS, &map);
        assert!(file.contains("\"version\": 2"));
        assert!(file.contains("\"profile\": \"Sniper\""));
        let (imported, left_out) = import(&TEST_MAPS, &file).unwrap();
        assert_eq!(left_out, 0);
        assert_eq!(imported.profile_name(), "Sniper");
        assert_eq!(imported.controls, map.controls);
        assert!(imported.profiles.is_empty(), "one profile a file");
        // Into a map that has it: replaced and current, the others kept.
        let other = map.switched(DEFAULT_PROFILE).unwrap();
        let merged = other.with_imported(&imported).unwrap();
        assert_eq!(merged.profile_name(), "Sniper");
        assert_eq!(merged.controls, map.controls);
        assert_eq!(merged.profile_names().len(), 2);
        assert_eq!(
            export_profile(&TEST_MAPS, &other, "Sniper").unwrap(),
            export(&TEST_MAPS, &map)
        );
    }

    #[test]
    fn fr44_a_version_1_file_still_imports() {
        let file = r#"{
  "format": "test-key-map",
  "version": 1,
  "package_name": "com.example.game",
  "on": true,
  "controls": [
    { "kind": "tap", "keys": [62], "x": 0.9, "y": 0.8, "radius": 0.05 }
  ]
}"#;
        let (map, left_out) = import(&TEST_MAPS, file).unwrap();
        assert_eq!(left_out, 0);
        assert_eq!(map.profile_name(), DEFAULT_PROFILE);
        assert_eq!(map.controls[0].keys, vec![SPACE]);
        assert!(import(
            &TEST_MAPS,
            &file.replace("\"version\": 1", "\"version\": 3")
        )
        .is_err());
    }

    #[test]
    fn fr44_a_macro_plays_its_steps_with_their_delays() {
        let mut control = KeyControl {
            keys: vec![key('m')],
            ..KeyControl::new(ControlKind::Macro, 0.5, 0.5)
        };
        control.steps = vec![
            MacroStep::touch(0.1, 0.1, 0),
            MacroStep::key(key('x'), 200),
            MacroStep::touch(0.9, 0.9, 300),
        ];
        let map = KeyMap {
            controls: vec![control],
            ..game_map()
        };
        assert!(map.clone().checked(&TEST_GUEST).is_ok());
        let mut mapper = TouchMapper::new(map);
        mapper.set_size(1000.0, 500.0);
        let now = Instant::now();
        let first = mapper.press(Trigger::Key(key('m')), true, now).unwrap();
        assert_eq!(first.len(), 2);
        assert!((first[0].x - 100.0).abs() < 1e-3);
        assert!(mapper.take_keys().is_empty());
        assert_eq!(mapper.next_due(), Some(now + Duration::from_millis(200)));
        assert!(mapper.tick(now + Duration::from_millis(199)).is_empty());
        assert!(mapper.take_keys().is_empty());
        assert!(mapper.tick(now + Duration::from_millis(200)).is_empty());
        assert_eq!(mapper.take_keys(), vec![key('x')]);
        let last = mapper.tick(now + Duration::from_millis(500));
        let phases: Vec<TouchPhase> = last.iter().map(|touch| touch.phase).collect();
        assert_eq!(phases, vec![TouchPhase::Down, TouchPhase::Up]);
        assert!((last[0].x - 900.0).abs() < 1e-3);
        assert_eq!(mapper.next_due(), None);
        // Releasing the key does not stop it; the editor records steps.
        mapper.press(Trigger::Key(key('m')), false, now);
        let mut editor = KeyMapEditor::new(KeyMap::empty("com.example.game"));
        editor.add(ControlKind::Macro, (500.0, 250.0), (1000.0, 500.0));
        editor.recording_step = true;
        assert_eq!(editor.key(key('q')), EditorKey::Changed);
        assert_eq!(editor.map.controls[0].steps.len(), 2);
        assert_eq!(editor.map.controls[0].steps[1].key, key('q'));
        assert!(editor.change_last_delay(20_000));
        assert_eq!(editor.map.controls[0].steps[1].delay_ms, MAX_MACRO_DELAY_MS);
    }

    #[test]
    fn fr44_a_macro_over_its_limits_is_refused() {
        let mut control = KeyControl {
            keys: vec![key('m')],
            ..KeyControl::new(ControlKind::Macro, 0.5, 0.5)
        };
        let map = |control: &KeyControl| KeyMap {
            controls: vec![control.clone()],
            ..game_map()
        };
        control.steps = vec![MacroStep::touch(0.5, 0.5, 0); MAX_MACRO_STEPS];
        assert!(map(&control).checked(&TEST_GUEST).is_ok());
        control.steps.push(MacroStep::touch(0.5, 0.5, 0));
        assert!(map(&control).checked(&TEST_GUEST).is_err());
        control.steps = vec![MacroStep {
            delay_ms: MAX_MACRO_DELAY_MS + 1,
            ..MacroStep::touch(0.5, 0.5, 0)
        }];
        assert!(map(&control).checked(&TEST_GUEST).is_err());
        control.steps.clear();
        assert!(map(&control).checked(&TEST_GUEST).is_err());
    }

    #[test]
    fn fr44_ctrl_d_duplicates_the_selected_control_and_alt_arrows_move_it() {
        let mut map = KeyMap::empty("com.example.game");
        map.controls.push(KeyControl {
            keys: vec![keycode::SPACE],
            ..KeyControl::new(ControlKind::Tap, 0.5, 0.5)
        });
        let mut editor = KeyMapEditor::new(map);
        editor.selected = Some(0);
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        let d = keycode::letter('d').unwrap();
        assert_eq!(editor.key_held(d, ctrl), EditorKey::Changed);
        assert_eq!(editor.map.controls.len(), 2);
        assert_eq!(editor.selected, Some(1));
        assert!(
            editor.map.controls[1].keys.is_empty(),
            "a copy takes no key"
        );
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };
        let x = editor.map.controls[1].x;
        assert_eq!(
            editor.key_held(keycode::DPAD_RIGHT, alt),
            EditorKey::Changed
        );
        assert!((editor.map.controls[1].x - x - 0.01).abs() < 1e-5);
        // A bare arrow is still a key the control takes, through its key cell.
        editor.capture(0);
        editor.key_held(keycode::DPAD_LEFT, Modifiers::default());
        assert_eq!(editor.map.controls[1].keys, vec![keycode::DPAD_LEFT]);
        assert!(editor.undo());
    }
}
