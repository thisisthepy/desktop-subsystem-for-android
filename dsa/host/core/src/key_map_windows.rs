//! The keyboard to touch map on an app's windows: what every host's window code does with the
//! maps of [`crate::key_map`], with no window system in it.
//!
//! A host keeps one [`KeyMapWindows`] on the thread that runs its task windows, keyed by its own
//! window handle. It hands it each key and mouse button of a task window before the window
//! translates or sends it, the events after which the window can no longer count on hearing a
//! release ([`MapEnd`]), a text field of the app taking or losing the focus, and the editor's
//! pointer and menu. Each call says whether the map took the key, and what the host does next
//! ([`Effects`]): the touches to send the guest, the windows whose overlay and timer change, a
//! map to keep, the mouse to take or let go. The host draws the overlay from [`KeyMapWindows::scene`]
//! and calls [`KeyMapWindows::tick`] at [`KeyMapWindows::due`].
//!
//! The shortcuts (Ctrl+Shift+K turns the map on or off, Ctrl+Shift+H shows or hides the key
//! hints, Ctrl+Shift+E opens or closes the editor, Ctrl+Shift+M turns the mouse view on or
//! off; Command in place of Ctrl on a Mac) are taken only while the app's map has a control
//! (a mouse view, for the last), but for the editor's. While the editor is open every key is
//! the editor's, and none reaches the app.
//!
//! While the mouse view is on, the window locks the pointer for it ([`Effects::view_lock`],
//! which the host hands to [`crate::pointer_lock::PointerLock::mouse_view`]) and gives the
//! mouse's own motion to [`KeyMapWindows::view_motion`] while the lock says the mouse view has
//! it. The mouse view turns off with every event that ends the map's touches but the mouse
//! letting go of a button, with the map turned off and with a text field taking the focus.
//!
//! `dsa key` presses keys in a window that may not have the focus ([`KeyMapWindows::press_keys`]):
//! they go through the map as the keyboard's keys do, but never work a shortcut, and what the
//! map does not take goes to the app as key events ([`Effects::keys`]). Nothing activates or
//! focuses the window for them.
//!
//! Nothing here names a host operating system API.

use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::ime::{ImeEditor, ImeEvent, InputKind};
use crate::input::{PointerAction, PointerEvent, PointerTool};
use crate::key_map::{
    self, editor_hit, key_label, marks, sensitivity_hundredths, sensitivity_label, shortcut_in,
    ControlKind, EditorKey, EditorPart, EditorTab, KeyMap, KeyMapEditor, MapEnd, MapShortcut, Mark,
    Modifiers, PadInput, Preset, SaveCheck, ShortcutStyle, Touch, TouchMapper, TouchPhase, Trigger,
    REPEAT_CHOICES, SENSITIVITY_CHOICES,
};
use crate::key_map_hud::{
    self, CaptionKeyMap, EditorView, Folded, Hud, HudButton, KeyMapCell, MonospaceEstimate, Scroll,
    SelectedView, TextMeasure,
};
use crate::key_map_theme::{self, KeyMapLook, KnobSpring, ThemeId};
use crate::keys::{chord_events, KeyEvent, KeysOutcome, PressedKeys};
use crate::ui_language::UiLanguage;
use crate::ui_text::key_map::{hud_text, HudText, KeyMapText};
use crate::ui_text::key_map_theme::{theme_text, ThemeText};

/// How often a press effect or a springing knob is drawn while it moves: a display's frame.
/// Nothing is drawn for them once they stop.
pub const ANIMATION_FRAME: Duration = Duration::from_millis(16);

/// How long a note ("Key mapping on") shows over the game.
pub const NOTE_TIME: Duration = Duration::from_millis(1500);

/// Where a task's frame is in its window: its size in the task's own pixels, and where it
/// shows in the window's client area (left, top, width, height, in client pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TaskFrame {
    pub task_size: (u32, u32),
    pub in_client: (f32, f32, f32, f32),
    /// The height of the title bar the host draws over the top of the client area now, in
    /// client pixels; 0 while it is hidden (full screen).
    pub title_bar: f32,
}

impl TaskFrame {
    /// The frame's own point and size, for the editor, from a client point of the window.
    pub fn in_frame(&self, (x, y): (f32, f32)) -> ((f32, f32), (f32, f32)) {
        let (left, top, width, height) = self.in_client;
        ((x - left, y - top), (width, height))
    }
}

/// The pointer events that send `touches` (in the task's pixels) to task `task_id` of
/// `task_size`, each kept inside the task.
pub fn pointer_events(task_id: i32, task_size: (u32, u32), touches: &[Touch]) -> Vec<PointerEvent> {
    let (width, height) = (task_size.0.max(1) as f32, task_size.1.max(1) as f32);
    touches
        .iter()
        .map(|touch| {
            let action = match touch.phase {
                TouchPhase::Down => PointerAction::Down,
                TouchPhase::Move => PointerAction::Move,
                TouchPhase::Up => PointerAction::Up,
            };
            let mut event = PointerEvent::new(
                task_id,
                action,
                PointerTool::Touch,
                (
                    touch.x.clamp(0.0, width - 1.0),
                    touch.y.clamp(0.0, height - 1.0),
                ),
            );
            event.pointer_id = touch.pointer_id;
            event.pressure = if touch.phase == TouchPhase::Up {
                0.0
            } else {
                1.0
            };
            event
        })
        .collect()
}

/// What a mouse button asks of the window's hold on the mouse, on a host where a window takes
/// the mouse to hear a button's release off it (Windows). A host whose window system gives the
/// release to the window that saw the press does nothing with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseCapture {
    Take,
    Release,
}

/// The mouse as the host sees it when a button goes down or up: whether the window holds the
/// mouse, whether any button is still held, and whether the window's pointer is locked for the
/// key map's mouse view now ([`crate::pointer_lock::PointerLock::view_has_mouse`]), which the
/// left button's control needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MouseState {
    pub has_capture: bool,
    pub buttons_held: bool,
    pub view_has_mouse: bool,
}

/// What the host does after a call.
#[derive(Debug, Clone, PartialEq)]
pub struct Effects<W> {
    /// The touches to send the guest, in order.
    pub input: Vec<PointerEvent>,
    /// The key events to send the guest after the touches, in order: the keys of `dsa key` the
    /// map did not take.
    pub keys: Vec<KeyEvent>,
    /// The windows whose overlay is drawn again from [`KeyMapWindows::scene`].
    pub redraw: Vec<W>,
    /// The windows whose title bar draws its key map cells again
    /// ([`KeyMapWindows::caption`]).
    pub captions: Vec<W>,
    /// The windows whose timer is set again to [`KeyMapWindows::due`] (or
    /// [`KeyMapWindows::touch_due`]).
    pub timers: Vec<W>,
    /// A map the user made, to keep in the service.
    pub save: Option<KeyMap>,
    pub capture: Option<(W, MouseCapture)>,
    /// The windows whose mouse view turned on (`true`: lock the pointer for it) or off, in
    /// order. A closing window is not named: its lock ends with it.
    pub view_lock: Vec<(W, bool)>,
    /// Lines for the host's log.
    pub log: Vec<String>,
    /// The editor's header asked for a file: the host shows its own file dialog, then hands
    /// the profile it read to [`KeyMapWindows::import_profile`], or writes the text it was
    /// given.
    pub file: Option<(W, FileAsk)>,
}

/// What the editor's header asks of a host's file dialog.
#[derive(Debug, Clone, PartialEq)]
pub enum FileAsk {
    /// Pick a key map file to read into the app's current profile.
    Import,
    /// Save `text` (an exported profile) under a name the user picks, `name` first.
    Export { name: String, text: String },
}

impl<W> Default for Effects<W> {
    fn default() -> Effects<W> {
        Effects {
            input: Vec::new(),
            keys: Vec::new(),
            redraw: Vec::new(),
            captions: Vec::new(),
            timers: Vec::new(),
            save: None,
            capture: None,
            view_lock: Vec::new(),
            log: Vec::new(),
            file: None,
        }
    }
}

impl<W: Copy + PartialEq> Effects<W> {
    fn redraw(&mut self, window: W) {
        if !self.redraw.contains(&window) {
            self.redraw.push(window);
        }
    }

    fn timer(&mut self, window: W) {
        if !self.timers.contains(&window) {
            self.timers.push(window);
        }
    }

    fn caption(&mut self, window: W) {
        if !self.captions.contains(&window) {
            self.captions.push(window);
        }
    }

    /// Takes in what another call asked for, after this one's.
    pub fn extend(&mut self, other: Effects<W>) {
        self.input.extend(other.input);
        self.keys.extend(other.keys);
        for window in other.redraw {
            self.redraw(window);
        }
        for window in other.timers {
            self.timer(window);
        }
        for window in other.captions {
            self.caption(window);
        }
        if other.save.is_some() {
            self.save = other.save;
        }
        if other.capture.is_some() {
            self.capture = other.capture;
        }
        self.view_lock.extend(other.view_lock);
        self.log.extend(other.log);
        if other.file.is_some() {
            self.file = other.file;
        }
    }
}

/// What the overlay over a window shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub marks: Vec<Mark>,
    /// Whether the editor is open: the overlay then takes the pointer and dims the game.
    pub editing: bool,
    /// A short note across the middle.
    pub note: Option<String>,
    /// The editor's instructions along the bottom.
    pub instructions: Option<String>,
    /// The editor's panels, while it is open.
    pub editor: Option<EditorView>,
    /// A warning along the bottom in the warning's color: the conflicts before saving.
    pub warning: Option<String>,
    /// The design the overlay is drawn in: the app's own, else the default.
    pub theme: ThemeId,
    /// The marks pressed a moment ago whose design's effect still shows: which mark, how long
    /// ago, and the seed its scattered parts are placed by.
    pub presses: Vec<(usize, Duration, u32)>,
    /// Whether the user asked the system for less motion: a press only flashes, briefly.
    pub reduced_motion: bool,
    /// The legend along the bottom left: each shortcut's keys and what it does.
    pub legend: Vec<(String, String)>,
    /// The help panel the title bar's help button opens: its title, and its lines as words,
    /// keys and whether the line heads a group.
    pub help: Option<key_map_hud::HelpLines>,
    /// Where the window's content starts, in client pixels: the title bar the host draws in
    /// the client area is above it, and the HUD leaves it alone. Zero in full screen.
    pub top: f32,
}

/// What a command of the editor's menu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditorCommand {
    Add(ControlKind),
    Delete,
    /// The right mouse button works the control.
    RightButton,
    /// The left mouse button works the control, while the mouse view is on.
    LeftButton,
    /// A repeat's interval, in milliseconds.
    Interval(u32),
    /// A mouse view's sensitivity, in hundredths ([`SENSITIVITY_CHOICES`]).
    Sensitivity(u32),
    SaveClose,
    Discard,
}

impl EditorCommand {
    const ADD: u32 = 1;
    const DELETE: u32 = 20;
    const RIGHT_BUTTON: u32 = 21;
    const LEFT_BUTTON: u32 = 22;
    const INTERVAL: u32 = 30;
    const SAVE: u32 = 40;
    const DISCARD: u32 = 41;
    const SENSITIVITY: u32 = 50;

    /// The command's number in a host's menu: never 0, which a menu returns for none.
    pub fn id(self) -> u32 {
        match self {
            EditorCommand::Add(kind) => {
                Self::ADD
                    + ControlKind::ALL
                        .iter()
                        .position(|known| *known == kind)
                        .unwrap_or(0) as u32
            }
            EditorCommand::Delete => Self::DELETE,
            EditorCommand::RightButton => Self::RIGHT_BUTTON,
            EditorCommand::LeftButton => Self::LEFT_BUTTON,
            EditorCommand::Interval(ms) => {
                Self::INTERVAL
                    + REPEAT_CHOICES
                        .iter()
                        .position(|known| *known == ms)
                        .unwrap_or(0) as u32
            }
            EditorCommand::Sensitivity(hundredths) => {
                Self::SENSITIVITY
                    + SENSITIVITY_CHOICES
                        .iter()
                        .position(|known| *known == hundredths)
                        .unwrap_or(0) as u32
            }
            EditorCommand::SaveClose => Self::SAVE,
            EditorCommand::Discard => Self::DISCARD,
        }
    }

    /// The command numbered `id` ([`EditorCommand::id`]).
    pub fn from_id(id: u32) -> Option<EditorCommand> {
        let kinds = ControlKind::ALL.len() as u32;
        let intervals = REPEAT_CHOICES.len() as u32;
        let sensitivities = SENSITIVITY_CHOICES.len() as u32;
        Some(match id {
            id if (Self::SENSITIVITY..Self::SENSITIVITY + sensitivities).contains(&id) => {
                EditorCommand::Sensitivity(SENSITIVITY_CHOICES[(id - Self::SENSITIVITY) as usize])
            }
            Self::DELETE => EditorCommand::Delete,
            Self::RIGHT_BUTTON => EditorCommand::RightButton,
            Self::LEFT_BUTTON => EditorCommand::LeftButton,
            Self::SAVE => EditorCommand::SaveClose,
            Self::DISCARD => EditorCommand::Discard,
            id if (Self::ADD..Self::ADD + kinds).contains(&id) => {
                EditorCommand::Add(ControlKind::ALL[(id - Self::ADD) as usize])
            }
            id if (Self::INTERVAL..Self::INTERVAL + intervals).contains(&id) => {
                EditorCommand::Interval(REPEAT_CHOICES[(id - Self::INTERVAL) as usize])
            }
            _ => return None,
        })
    }
}

/// One line of the editor's menu.
#[derive(Debug, Clone, PartialEq)]
pub enum EditorMenuEntry {
    Item {
        command: EditorCommand,
        label: String,
        checked: bool,
        /// The key that does the same, shown beside the label.
        shortcut: Option<&'static str>,
    },
    Separator,
}

/// The editor's menu, opened at `point` of the window's client area on the control `hit` (or
/// none): what it offers, and what its commands act on.
#[derive(Debug, Clone, PartialEq)]
pub struct EditorMenu {
    pub point: (f32, f32),
    pub hit: Option<usize>,
    pub entries: Vec<EditorMenuEntry>,
}

/// The menu the editor offers at a control (`hit`, with the control), or at an empty place:
/// remove the control, give it the right mouse button or the left one (whose label says it works
/// only while the mouse view is on), a repeat's interval or a mouse view's
/// sensitivity, then a control of each kind to add, and save or discard.
pub fn editor_menu_entries(
    text: &KeyMapText,
    words: &HudText,
    control: Option<&key_map::KeyControl>,
) -> Vec<EditorMenuEntry> {
    let item = |command: EditorCommand, label: &str, checked: bool| EditorMenuEntry::Item {
        command,
        label: label.to_string(),
        checked,
        shortcut: None,
    };
    let mut entries = Vec::new();
    if let Some(control) = control {
        entries.push(item(EditorCommand::Delete, text.delete, false));
        if !matches!(control.kind, ControlKind::Joystick | ControlKind::MouseView) {
            entries.push(item(
                EditorCommand::RightButton,
                text.right_button,
                control.mouse_button == 2,
            ));
            entries.push(item(
                EditorCommand::LeftButton,
                text.left_button,
                control.mouse_button == key_map::LEFT_BUTTON,
            ));
        }
        if control.kind == ControlKind::Repeat {
            for ms in REPEAT_CHOICES {
                entries.push(item(
                    EditorCommand::Interval(ms),
                    &text.every_ms.replace("{ms}", &ms.to_string()),
                    control.interval_ms == ms,
                ));
            }
        }
        if control.kind == ControlKind::MouseView {
            let now = sensitivity_hundredths(control.sensitivity);
            for hundredths in SENSITIVITY_CHOICES {
                entries.push(item(
                    EditorCommand::Sensitivity(hundredths),
                    &text.sensitivity.replace(
                        "{value}",
                        &sensitivity_label(key_map::sensitivity_of(hundredths)),
                    ),
                    now == hundredths,
                ));
            }
        }
        entries.push(EditorMenuEntry::Separator);
    }
    for kind in ControlKind::ALL {
        let label = kind_label(text, words, kind);
        entries.push(item(EditorCommand::Add(kind), label, false));
    }
    entries.push(EditorMenuEntry::Separator);
    entries.push(EditorMenuEntry::Item {
        command: EditorCommand::SaveClose,
        label: text.save_close.to_string(),
        checked: false,
        shortcut: Some("Ctrl+S"),
    });
    entries.push(EditorMenuEntry::Item {
        command: EditorCommand::Discard,
        label: text.discard.to_string(),
        checked: false,
        shortcut: Some("Esc"),
    });
    entries
}

/// What a control of `kind` is called in the user's language.
pub fn kind_label(text: &KeyMapText, words: &HudText, kind: ControlKind) -> &'static str {
    match kind {
        ControlKind::Tap => text.tap,
        ControlKind::Hold => text.hold,
        ControlKind::Joystick => text.joystick,
        ControlKind::Swipe => text.swipe,
        ControlKind::Repeat => text.repeat,
        ControlKind::MouseView => text.mouse_view,
        ControlKind::Macro => words.macro_kind,
        ControlKind::Fire => words.kinds.fire,
        ControlKind::Skill => words.kinds.skill,
        ControlKind::Scroll => words.kinds.scroll,
        ControlKind::Tilt => words.kinds.tilt,
        ControlKind::Wheel => words.kinds.wheel,
    }
}

/// One task window's map.
#[derive(Debug, Clone)]
struct MappedWindow {
    package: String,
    task_id: i32,
    mapper: TouchMapper,
    /// The key codes whose release is the map's, after a shortcut it took.
    swallow_up: Vec<u32>,
    editor: Option<KeyMapEditor>,
    /// A short note over the game, and when it ends.
    note: Option<(String, Instant)>,
    /// Whether the window took the mouse for a mapped button.
    captured: bool,
    /// Whether the window was last told to lock the pointer for the mouse view.
    view_locked: bool,
    /// The keys of `dsa key` that went to the app as key events and are still down, in the
    /// order they went down.
    pressed: Vec<u32>,
    /// The warning the editor shows before saving with conflicts, until the map changes.
    warning: Option<String>,
    /// The scale the overlay was last drawn at, which the editor's marks are hit at.
    drawn_scale: f32,
    /// Where the name's caret was last drawn, in client pixels.
    caret: Option<[f32; 4]>,
    /// The marks lit when the overlay was last drawn, so a mark that lights starts its press.
    lit: Vec<usize>,
    /// The presses whose effect shows: which mark, when, and its seed.
    presses: Vec<(usize, Instant, u32)>,
    /// Each joystick's knob spring, and when it last moved.
    springs: HashMap<usize, (KnobSpring, Instant)>,
    /// Whether the title bar's help button opened the help over the game.
    help: bool,
    /// Whether the editor's design selector shows its list.
    menu: bool,
    /// The profiles' list or menu the header shows open, by the part that opened it.
    list: Option<HudButton>,
}

/// The key maps of a host's task windows, on the thread that runs them. `W` is the host's
/// window handle.
#[derive(Debug, Clone)]
pub struct KeyMapWindows<W> {
    style: ShortcutStyle,
    text: KeyMapText,
    words: HudText,
    /// Each app's map as the service keeps it.
    maps: HashMap<String, KeyMap>,
    /// Whether the key hints show over the game while the map is on.
    /// The parts of the editor the user folded away, kept while the host runs.
    /// How far the user scrolled the editor's panels, kept while the host runs.
    scroll: Scroll,
    /// How the host's painter measures the HUD's text.
    measure: Rc<dyn TextMeasure>,
    /// How wide the title bar's labels and chips are in its face, measured when the words or
    /// the painter change ([`key_map_hud::title_ems`]).
    caption_ems: ([f32; 4], [f32; 3]),
    folded: Folded,
    hints: bool,
    /// How the maps are drawn, as the service keeps it.
    look: KeyMapLook,
    /// The designs' words in the user's language.
    theme_text: ThemeText,
    /// Whether the user asked the system for less motion.
    reduced_motion: bool,
    /// The colour of each app, by package, that its title bar's key map accent starts from.
    app_colors: HashMap<String, u32>,
    windows: HashMap<W, MappedWindow>,
    /// Each controller's buttons as its last state said, by pad ID: the editor takes a button
    /// when it goes down.
    pad_held: HashMap<u32, u32>,
    /// Where the clock of the key events this makes starts.
    epoch: Instant,
}

/// Where each window's task frame is, as the host knows it.
pub type FrameOf<'a, W> = &'a dyn Fn(W) -> Option<TaskFrame>;

fn task_size<W: Copy>(frame: FrameOf<'_, W>, window: W) -> (u32, u32) {
    frame(window).map_or((1, 1), |frame| frame.task_size)
}

impl<W: Copy + Eq + Hash> KeyMapWindows<W> {
    /// Lays the HUD's text out with `measure`, the host painter's own measure of its face.
    /// Until a host gives one, the text is measured by the monospace rule
    /// ([`MonospaceEstimate`]).
    pub fn set_text_measure(&mut self, measure: Rc<dyn TextMeasure>) {
        self.measure = measure;
        self.measure_caption();
    }

    /// The words of the title bar's cells, and their shortcuts.
    fn caption_words(&self) -> ([String; 4], [String; 3]) {
        let words = &self.theme_text;
        (
            [
                words.key_mapping.to_string(),
                words.hints.to_string(),
                words.edit_mapping.to_string(),
                words.help.to_string(),
            ],
            [
                MapShortcut::Toggle.keys_in(self.style).to_string(),
                MapShortcut::Hints.keys_in(self.style).to_string(),
                MapShortcut::Edit.keys_in(self.style).to_string(),
            ],
        )
    }

    /// Measures the title bar's words: they change only with the language and the painter.
    fn measure_caption(&mut self) {
        let (labels, chips) = self.caption_words();
        let measure = &*self.measure;
        self.caption_ems = (
            labels.map(|words| key_map_hud::title_ems(measure, &words, true)),
            chips.map(|words| key_map_hud::title_ems(measure, &words, false)),
        );
    }

    /// No window yet, every map empty until the service's arrive, the hints on.
    pub fn new(style: ShortcutStyle, text: KeyMapText) -> KeyMapWindows<W> {
        let mut windows = KeyMapWindows {
            style,
            text,
            words: hud_text(UiLanguage::English),
            maps: HashMap::new(),
            hints: true,
            look: KeyMapLook::default(),
            theme_text: theme_text(UiLanguage::English),
            reduced_motion: false,
            app_colors: HashMap::new(),
            folded: Folded::default(),
            measure: Rc::new(MonospaceEstimate),
            caption_ems: Default::default(),
            scroll: Scroll::default(),
            windows: HashMap::new(),
            pad_held: HashMap::new(),
            epoch: Instant::now(),
        };
        windows.measure_caption();
        windows
    }

    /// The words in the user's language, from now on.
    pub fn set_text(&mut self, text: KeyMapText) {
        self.text = text;
    }

    /// The HUD's words in the user's language, from now on.
    pub fn set_words(&mut self, words: HudText) {
        self.words = words;
    }

    /// The same, with the HUD's words in the user's language.
    pub fn with_words(mut self, words: HudText) -> KeyMapWindows<W> {
        self.words = words;
        self
    }

    pub fn words(&self) -> &HudText {
        &self.words
    }

    /// The designs' words in `language`, from now on.
    pub fn set_language(&mut self, language: UiLanguage) {
        self.theme_text = theme_text(language);
        self.measure_caption();
    }

    /// The same, with the designs' words in `language`.
    pub fn with_language(mut self, language: UiLanguage) -> KeyMapWindows<W> {
        self.set_language(language);
        self
    }

    /// Whether the user asked the system for less motion, as the system says it now; the host
    /// calls it again when the system says the setting changed.
    pub fn set_reduced_motion(&mut self, reduced: bool) -> Effects<W> {
        self.reduced_motion = reduced;
        let mut out = Effects::default();
        for window in self.windows() {
            out.redraw(window);
        }
        out
    }

    /// The colour the app of `package` shows as its own (`0xRRGGBB`), which its title bar's
    /// key map accent starts from; `None` when the app has none.
    pub fn set_app_color(&mut self, package: &str, color: Option<u32>) -> Effects<W> {
        let before = self.app_colors.get(package).copied();
        match color {
            Some(color) => self.app_colors.insert(package.to_string(), color),
            None => self.app_colors.remove(package),
        };
        let mut out = Effects::default();
        if before != color {
            for (window, mapped) in &self.windows {
                if mapped.package == package {
                    out.caption(*window);
                }
            }
        }
        out
    }

    /// How the maps are drawn, as the service keeps it: every window draws again in the design
    /// it now resolves to, and the hints follow the look.
    pub fn set_look(&mut self, look: &KeyMapLook) -> Effects<W> {
        let mut out = Effects::default();
        if *look == self.look {
            return out;
        }
        if look.hide_hints != self.look.hide_hints {
            self.hints = !look.hide_hints;
        }
        self.look = look.clone();
        for window in self.windows() {
            out.redraw(window);
            out.caption(window);
        }
        out
    }

    /// How the maps are drawn now.
    pub fn look(&self) -> &KeyMapLook {
        &self.look
    }

    /// The design the app of `package` is drawn in: its own, else the default.
    pub fn theme_of(&self, package: &str) -> ThemeId {
        key_map_theme::resolve(
            self.maps.get(package).map_or("", |map| map.theme.as_str()),
            self.look.theme_id(),
        )
    }

    /// Whether the key hints show over the game while the map is on.
    pub fn hints(&self) -> bool {
        self.hints
    }
    pub fn text(&self) -> &KeyMapText {
        &self.text
    }

    /// `package`'s map as it is now.
    pub fn map(&self, package: &str) -> KeyMap {
        self.maps
            .get(package)
            .cloned()
            .unwrap_or_else(|| KeyMap::empty(package))
    }

    /// `package`'s map as its design shows and plays it ([`key_map_theme::laid_out`]).
    fn laid(&self, package: &str) -> KeyMap {
        key_map_theme::laid_out(&self.map(package), self.theme_of(package))
    }

    /// Whether `window` is a task window this keeps a map for.
    pub fn has(&self, window: W) -> bool {
        self.windows.contains_key(&window)
    }

    /// Whether the editor is open over `window`.
    pub fn editing(&self, window: W) -> bool {
        self.windows
            .get(&window)
            .is_some_and(|mapped| mapped.editor.is_some())
    }

    /// The windows this keeps a map for.
    pub fn windows(&self) -> Vec<W> {
        self.windows.keys().copied().collect()
    }

    /// Tells the host of every window whose mouse view turned on or off since it was last told,
    /// so it locks or unlocks the pointer for it.
    fn sync_views(&mut self, out: &mut Effects<W>) {
        for (window, mapped) in self.windows.iter_mut() {
            let on = mapped.mapper.view_on();
            if on != mapped.view_locked {
                mapped.view_locked = on;
                out.view_lock.push((*window, on));
            }
        }
    }

    fn lifted(
        &mut self,
        window: W,
        touches: &[Touch],
        frame: FrameOf<'_, W>,
        out: &mut Effects<W>,
    ) {
        let time_ms = Instant::now()
            .saturating_duration_since(self.epoch)
            .as_millis() as u32;
        if let Some(mapped) = self.windows.get_mut(&window) {
            out.input.extend(pointer_events(
                mapped.task_id,
                task_size(frame, window),
                touches,
            ));
            // A macro's key steps go to the app as a key press and release each, after the
            // touches of the same moment.
            for key in mapped.mapper.take_keys() {
                out.keys
                    .extend(chord_events(mapped.task_id, &[key], true, time_ms));
                out.keys
                    .extend(chord_events(mapped.task_id, &[key], false, time_ms));
            }
        }
        out.timer(window);
    }

    /// The hints light what the user works: the window draws them again when they show.
    fn lights(&self, window: W, out: &mut Effects<W>) {
        if self.hints
            && self
                .windows
                .get(&window)
                .is_some_and(|mapped| mapped.editor.is_none() && mapped.mapper.active())
        {
            out.redraw(window);
        }
    }

    /// The service's maps, every one the user has: each window whose app's map changed takes
    /// it, lifting its touches. A window whose map is the same keeps its touches.
    pub fn set_maps(&mut self, maps: &[KeyMap], frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let mut packages: Vec<String> = maps.iter().map(|map| map.package_name.clone()).collect();
        for mapped in self.windows.values() {
            if !packages.contains(&mapped.package) {
                packages.push(mapped.package.clone());
            }
        }
        for package in packages {
            let map = key_map::map_of(maps, &package);
            self.maps.insert(package.clone(), map);
            // The map as its design lays it out: a new look can move its controls too.
            let laid = self.laid(&package);
            let windows: Vec<W> = self
                .windows
                .iter()
                .filter(|(_, mapped)| mapped.package == package && *mapped.mapper.map() != laid)
                .map(|(window, _)| *window)
                .collect();
            for window in windows {
                let touches = match self.windows.get_mut(&window) {
                    Some(mapped) => mapped.mapper.set_map(laid.clone()),
                    None => continue,
                };
                self.lifted(window, &touches, frame, &mut out);
                out.redraw(window);
                out.caption(window);
            }
        }
        self.sync_views(&mut out);
        out
    }

    /// A task window of `package` opened, showing task `task_id`.
    pub fn window_opened(&mut self, window: W, package: &str, task_id: i32) -> Effects<W> {
        let mapper = TouchMapper::new(self.laid(package));
        self.windows.insert(
            window,
            MappedWindow {
                package: package.to_string(),
                task_id,
                mapper,
                swallow_up: Vec::new(),
                editor: None,
                note: None,
                captured: false,
                view_locked: false,
                pressed: Vec::new(),
                warning: None,
                drawn_scale: 1.0,
                caret: None,
                lit: Vec::new(),
                presses: Vec::new(),
                springs: HashMap::new(),
                help: false,
                menu: false,
                list: None,
            },
        );
        let mut out = Effects::default();
        out.redraw(window);
        out.caption(window);
        out
    }

    /// The window shows task `task_id` from now on (a task recreated under a new ID).
    pub fn set_task(&mut self, window: W, task_id: i32, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if mapped.task_id == task_id {
            return out;
        }
        let touches = mapped.mapper.end(MapEnd::WindowClosed);
        self.lifted(window, &touches, frame, &mut out);
        if let Some(mapped) = self.windows.get_mut(&window) {
            mapped.task_id = task_id;
        }
        self.sync_views(&mut out);
        out
    }

    /// A task window is closing: its touches lift, and it is forgotten. The host stops its
    /// timer and drops its overlay.
    pub fn window_closed(&mut self, window: W, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mut mapped) = self.windows.remove(&window) else {
            return out;
        };
        let touches = mapped.mapper.end(MapEnd::WindowClosed);
        out.input = pointer_events(mapped.task_id, task_size(frame, window), &touches);
        out
    }

    /// A text field of the app took the keyboard focus in the window's task, or lost it: the
    /// map takes no key while one has it.
    pub fn text_field(&mut self, window: W, focused: bool, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        let touches = mapped.mapper.set_text_field(focused);
        self.lifted(window, &touches, frame, &mut out);
        out.redraw(window);
        self.sync_views(&mut out);
        out
    }

    /// The window can no longer count on hearing the releases of what the map holds: the
    /// touches the map holds lift, as [`TouchMapper::end`] says for `why`.
    pub fn ended(&mut self, window: W, why: MapEnd, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if why == MapEnd::MouseLost {
            mapped.captured = false;
        }
        let touches = mapped.mapper.end(why);
        self.lifted(window, &touches, frame, &mut out);
        self.sync_views(&mut out);
        out
    }

    /// Whether the mouse view is on in `window`.
    pub fn view_on(&self, window: W) -> bool {
        self.windows
            .get(&window)
            .is_some_and(|mapped| mapped.mapper.view_on())
    }

    /// The mouse moved by (`dx`, `dy`) of its own counts while the window's pointer lock says
    /// the mouse view has its motion ([`crate::pointer_lock::PointerLock::view_motion`]): the
    /// view's touch drags by it.
    pub fn view_motion(
        &mut self,
        window: W,
        dx: f32,
        dy: f32,
        frame: FrameOf<'_, W>,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let size = frame(window).map(|frame| frame.task_size);
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        let touches = mapped.mapper.view_motion(dx, dy);
        if let Some(mapped) = self.windows.get(&window) {
            out.input.extend(pointer_events(
                mapped.task_id,
                task_size(frame, window),
                &touches,
            ));
        }
        out
    }

    /// The pointer moved to `point` of the window's client area, or left it (`None`): a held
    /// skill follows it, a floating joystick starts where it is, and an open skill wheel picks
    /// the option it points at. Every host calls it for each move over a window with a map;
    /// the move still goes to the app as before.
    pub fn pointer_at(
        &mut self,
        window: W,
        point: Option<(f32, f32)>,
        frame: FrameOf<'_, W>,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let Some(task) = frame(window) else {
            return out;
        };
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if mapped.editor.is_some() {
            return out;
        }
        let (width, height) = (task.task_size.0 as f32, task.task_size.1 as f32);
        mapped.mapper.set_size(width, height);
        // The task's own pixels, as the mapper's touches are.
        let at = point.map(|(x, y)| {
            let (left, top, shown_width, shown_height) = task.in_client;
            (
                (x - left) * width / shown_width.max(1.0),
                (y - top) * height / shown_height.max(1.0),
            )
        });
        let wheels: Vec<Option<usize>> = (0..mapped.mapper.map().controls.len())
            .map(|index| mapped.mapper.wheel_pick(index))
            .collect();
        let touches = mapped.mapper.pointer_at(at);
        let open = (0..wheels.len()).any(|index| mapped.mapper.wheel_open(index));
        let picks_moved =
            (0..wheels.len()).any(|index| mapped.mapper.wheel_pick(index) != wheels[index]);
        let task_id = mapped.task_id;
        out.input
            .extend(pointer_events(task_id, task.task_size, &touches));
        if open && picks_moved {
            out.redraw(window);
        }
        out
    }

    /// The window's pointer lock took the mouse's motion from the mouse view for a while (an
    /// app of the window took pointer capture; [`crate::pointer_lock::LockStep::view_lost`]):
    /// the view's touch lifts, and it stays on.
    pub fn view_lost(&mut self, window: W, frame: FrameOf<'_, W>) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        let touches = mapped.mapper.view_paused();
        self.lifted(window, &touches, frame, &mut out);
        out
    }

    /// The mouse view turns on or off in the window, as its shortcut does, and the window says
    /// so for a moment. It turns on only while the map is on (a note says how to turn it on
    /// otherwise).
    pub fn toggle_view(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Effects<W> {
        let mut out = Effects::default();
        let size = frame(window).map(|frame| frame.task_size);
        let style = self.style;
        let text = self.text;
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        let on = !mapped.mapper.view_on();
        let touches = mapped.mapper.set_view(on);
        let note = if on && !mapped.mapper.view_on() {
            format!("{} ({})", text.off, MapShortcut::Toggle.keys_in(style))
        } else if on {
            text.view_on.to_string()
        } else {
            text.view_off.to_string()
        };
        mapped.note = Some((note, now + NOTE_TIME));
        self.lifted(window, &touches, frame, &mut out);
        out.redraw(window);
        self.sync_views(&mut out);
        out
    }

    fn has_view(&self, package: &str) -> bool {
        self.maps
            .get(package)
            .is_some_and(|map| map.view_control().is_some())
    }

    /// Whether the map holds a mouse button on `window`, whose release the window must hear.
    pub fn holds_mouse(&self, window: W) -> bool {
        self.windows
            .get(&window)
            .is_some_and(|mapped| mapped.mapper.holds_mouse())
    }

    /// When the window's next touch is due (a swipe's step, a repeat's tap).
    pub fn touch_due(&self, window: W) -> Option<Instant> {
        self.windows.get(&window)?.mapper.next_due()
    }

    /// When the window's note ends.
    pub fn note_until(&self, window: W) -> Option<Instant> {
        self.windows
            .get(&window)?
            .note
            .as_ref()
            .map(|(_, until)| *until)
    }

    /// When [`KeyMapWindows::tick`] is next due for the window: its next touch or the end of
    /// its note, whichever comes first.
    pub fn due(&self, window: W) -> Option<Instant> {
        [
            self.touch_due(window),
            self.note_until(window),
            self.animation_due(window),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// When the window's overlay draws its next frame of a press effect or a springing knob:
    /// one frame after it was last drawn, and never while nothing moves.
    pub fn animation_due(&self, window: W) -> Option<Instant> {
        let mapped = self.windows.get(&window)?;
        let pressing = mapped.presses.iter().map(|(_, at, _)| *at);
        let springing = mapped.springs.values().map(|(_, at)| *at);
        pressing
            .chain(springing)
            .max()
            .map(|last| last + ANIMATION_FRAME)
    }

    /// Sends what is due at `now` on the window, and ends a note whose time is over.
    pub fn tick(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        let touches = mapped.mapper.tick(now);
        if mapped.note.as_ref().is_some_and(|(_, until)| now >= *until) {
            mapped.note = None;
            out.redraw(window);
        }
        if !mapped.presses.is_empty() || !mapped.springs.is_empty() {
            // The next frame of what moves; the scene drops each once it stops.
            out.redraw(window);
            out.timer(window);
        }
        self.lifted(window, &touches, frame, &mut out);
        out
    }

    fn has_controls(&self, package: &str) -> bool {
        self.maps
            .get(package)
            .is_some_and(|map| map.controls.iter().any(key_map::KeyControl::is_assigned))
    }

    /// A key of the window went down or up, with `held` modifiers: whether the map took it
    /// (and so it goes no further), and what the host does.
    pub fn key(
        &mut self,
        window: W,
        code: u32,
        down: bool,
        held: Modifiers,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> (bool, Effects<W>) {
        let (taken, mut out) = self.key_in(window, code, down, held, frame, now);
        self.sync_views(&mut out);
        (taken, out)
    }

    fn key_in(
        &mut self,
        window: W,
        code: u32,
        down: bool,
        held: Modifiers,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> (bool, Effects<W>) {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return (false, out);
        };
        if !down {
            if let Some(at) = mapped.swallow_up.iter().position(|known| *known == code) {
                mapped.swallow_up.remove(at);
                return (true, out);
            }
        }
        let package = mapped.package.clone();
        if down {
            let pressed = shortcut_in(self.style, code, held);
            let taken = match pressed {
                Some(MapShortcut::Edit) => true,
                Some(MapShortcut::Toggle | MapShortcut::Hints) => self.has_controls(&package),
                // Not while the editor is open: the mouse is the editor's then.
                Some(MapShortcut::View) => {
                    self.has_view(&package)
                        && self
                            .windows
                            .get(&window)
                            .is_some_and(|mapped| mapped.editor.is_none())
                }
                None => false,
            };
            if taken {
                if let Some(mapped) = self.windows.get_mut(&window) {
                    mapped.swallow_up.push(code);
                }
                match pressed {
                    Some(MapShortcut::Edit) => out = self.toggle_editor(window, true, frame, now),
                    Some(MapShortcut::Toggle) => out = self.toggle_on(window, frame, now),
                    Some(MapShortcut::View) => out = self.toggle_view(window, frame, now),
                    Some(MapShortcut::Hints) => out = self.toggle_hints(),
                    None => {}
                }
                return (true, out);
            }
        }
        let Some(mapped) = self.windows.get_mut(&window) else {
            return (false, out);
        };
        if let Some(editor) = mapped.editor.as_mut() {
            // Every key is the editor's while it is open, and none reaches the app.
            // While a list of the header is open, Esc closes only that list.
            if down
                && code == crate::keys::keycode::ESCAPE
                && (mapped.menu || mapped.list.is_some())
            {
                mapped.menu = false;
                mapped.list = None;
                out.redraw(window);
                return (true, out);
            }
            if down {
                match editor.key_held(code, held) {
                    EditorKey::Cancel => out = self.toggle_editor(window, false, frame, now),
                    EditorKey::Save => out = self.toggle_editor(window, true, frame, now),
                    EditorKey::Changed => {
                        mapped.warning = None;
                        out.redraw(window);
                    }
                    EditorKey::Nothing => {}
                }
            }
            return (true, out);
        }
        let size = frame(window).map(|frame| frame.task_size);
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        match mapped.mapper.press(Trigger::Key(code), down, now) {
            Some(touches) => {
                self.lifted(window, &touches, frame, &mut out);
                self.lights(window, &mut out);
                (true, out)
            }
            None => (false, out),
        }
    }

    /// Keys `dsa key` presses in the window together, in the order given (`down`), or releases
    /// in the reverse order, as the keyboard's would there: the app's map takes a key it has
    /// a control for and touches for it, and the others go to the app as key events with the
    /// modifiers among them held. A shortcut of the map is never taken from them, and nothing
    /// here activates or focuses the window. While the editor is open over the window, every
    /// key is the editor's, so a press is refused ([`KeysOutcome::EditorOpen`]); a release
    /// still lifts what an earlier press did. A window this keeps no map for has none
    /// ([`KeysOutcome::NoWindow`]). The outcome says how the window took the keys, for the
    /// press's answer.
    pub fn press_keys(
        &mut self,
        window: W,
        key_codes: &[u32],
        down: bool,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> (KeysOutcome, Effects<W>) {
        let mut out = Effects::default();
        let time_ms = now.saturating_duration_since(self.epoch).as_millis() as u32;
        let size = frame(window).map(|frame| frame.task_size);
        let Some(mapped) = self.windows.get_mut(&window) else {
            return (KeysOutcome::NoWindow, out);
        };
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        let mut touches = Vec::new();
        let mut pressed = PressedKeys::default();
        let to_app: Vec<u32> = if down {
            if mapped.editor.is_some() {
                out.log.push(format!(
                    "key map: refused the keys dsa key pressed in a window of {}: the key map \
                     editor is open over it",
                    mapped.package
                ));
                return (KeysOutcome::EditorOpen, out);
            }
            let mut to_app = Vec::new();
            for code in key_codes {
                if mapped.pressed.contains(code) {
                    continue;
                }
                match mapped.mapper.press(Trigger::Key(*code), true, now) {
                    Some(lifted) => {
                        touches.extend(lifted);
                        pressed.mapped += 1;
                    }
                    None => to_app.push(*code),
                }
            }
            mapped.pressed.extend(&to_app);
            to_app
        } else {
            let to_app: Vec<u32> = key_codes
                .iter()
                .copied()
                .filter(|code| mapped.pressed.contains(code))
                .collect();
            mapped.pressed.retain(|code| !to_app.contains(code));
            for code in key_codes.iter().rev() {
                if to_app.contains(code) {
                    continue;
                }
                if let Some(lifted) = mapped.mapper.press(Trigger::Key(*code), false, now) {
                    touches.extend(lifted);
                }
            }
            to_app
        };
        out.keys = chord_events(mapped.task_id, &to_app, down, time_ms);
        if down {
            pressed.key_events = to_app.len() as u32;
        }
        self.lifted(window, &touches, frame, &mut out);
        self.lights(window, &mut out);
        self.sync_views(&mut out);
        (KeysOutcome::Pressed(pressed), out)
    }

    /// A mouse button of the window went down or up (`button` is a bit of
    /// [`crate::input::buttons`]): whether the map took it, and what the host does. A mapped
    /// button takes the mouse while it is down, so its release comes back to the window even
    /// off it; the window lets go once the map holds no button and no other button is down.
    /// The left button works its control only while the mouse view is on and has the mouse
    /// (`mouse.view_has_mouse`); otherwise it is the app's, as a click or, while the app holds
    /// pointer capture, as the captured mouse's button ([`TouchMapper::mouse`]).
    pub fn mouse(
        &mut self,
        window: W,
        button: u32,
        down: bool,
        mouse: MouseState,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> (bool, Effects<W>) {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return (false, out);
        };
        if mapped.editor.is_some() {
            return (false, out);
        }
        if let Some(frame) = frame(window) {
            mapped
                .mapper
                .set_size(frame.task_size.0 as f32, frame.task_size.1 as f32);
        }
        let Some(touches) = mapped.mapper.mouse(button, down, mouse.view_has_mouse, now) else {
            return (false, out);
        };
        out.capture = if down && mapped.mapper.holds_mouse() && !mouse.has_capture {
            mapped.captured = true;
            Some((window, MouseCapture::Take))
        } else if !down && mapped.captured && !mapped.mapper.holds_mouse() && !mouse.buttons_held {
            mapped.captured = false;
            mouse.has_capture.then_some((window, MouseCapture::Release))
        } else {
            None
        };
        self.lifted(window, &touches, frame, &mut out);
        self.lights(window, &mut out);
        (true, out)
    }

    /// A controller's state changed while the window has the keyboard focus (the window
    /// manager sends it on each change): its buttons and sticks work the controls bound to
    /// them, and in the editor's gamepad tab a button pressed is given to the selected
    /// control, or taken from it.
    pub fn pad(
        &mut self,
        window: W,
        input: PadInput,
        connected: bool,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let size = frame(window).map(|frame| frame.task_size);
        let held = if connected { input.buttons } else { 0 };
        let before = self.pad_held.insert(input.pad_id, held).unwrap_or(0);
        if !connected {
            self.pad_held.remove(&input.pad_id);
        }
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if let Some(editor) = mapped.editor.as_mut() {
            if editor.tab == EditorTab::Gamepad {
                // A button just pressed, not one held through other changes of the state.
                let pressed = held & !before;
                for bit in key_map::PAD_BUTTONS {
                    if pressed & bit != 0 && editor.assign(Trigger::Pad(bit)) {
                        mapped.warning = None;
                        out.redraw(window);
                    }
                }
            }
            return out;
        }
        if let Some((width, height)) = size {
            mapped.mapper.set_size(width as f32, height as f32);
        }
        let touches = mapped.mapper.pad(input, connected, now);
        self.lifted(window, &touches, frame, &mut out);
        self.lights(window, &mut out);
        out
    }

    /// Shows or hides the key hints over every window, as their shortcut and the title bar's
    /// toggle do.
    pub fn toggle_hints(&mut self) -> Effects<W> {
        let mut out = Effects::default();
        self.hints = !self.hints;
        for other in self.windows() {
            out.redraw(other);
            out.caption(other);
        }
        out
    }

    /// What the window's title bar shows of its app's key map, or `None` when the app has no
    /// map: its key map cells are shown only then.
    pub fn caption(&self, window: W) -> Option<CaptionKeyMap> {
        let mapped = self.windows.get(&window)?;
        let map = self.maps.get(&mapped.package)?;
        if map.is_empty() || (map.controls.is_empty() && map.profiles.is_empty()) {
            return None;
        }
        let (labels, chips) = self.caption_words();
        Some(CaptionKeyMap {
            on: map.on,
            hints: self.hints,
            editing: mapped.editor.is_some(),
            help: mapped.help,
            profile: map.profile_name().to_string(),
            labels,
            chips,
            label_ems: self.caption_ems.0,
            chip_ems: self.caption_ems.1,
            app_color: self
                .app_colors
                .get(&mapped.package)
                .map_or(0, |rgb| 0xff00_0000 | rgb),
        })
    }

    /// The title bar's key map cell `cell` was pressed on the window: the switch turns the map
    /// on or off, the eye shows or hides the hints, the pencil opens or closes the editor, and
    /// the help button shows or hides what each shortcut does.
    pub fn caption_click(
        &mut self,
        window: W,
        cell: KeyMapCell,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Effects<W> {
        let mut out = match cell {
            KeyMapCell::Switch => self.toggle_on(window, frame, now),
            KeyMapCell::Hints => self.toggle_hints(),
            KeyMapCell::Edit => self.toggle_editor(window, true, frame, now),
            KeyMapCell::Help => self.toggle_help(window),
        };
        out.caption(window);
        out
    }

    /// Shows or hides the help over the window: the editor's help panel while it is open, else
    /// the shortcuts over the game.
    pub fn toggle_help(&mut self, window: W) -> Effects<W> {
        let mut out = Effects::default();
        let editing = self.editing(window);
        if editing {
            self.folded = self.folded.toggled(key_map_hud::FoldPanel::Help);
        } else if let Some(mapped) = self.windows.get_mut(&window) {
            mapped.help = !mapped.help;
        }
        out.redraw(window);
        out.caption(window);
        out
    }

    /// The window's app takes its next profile, which is kept so; every window of the app
    /// takes it, and the window says which for a moment.
    pub fn next_profile(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Effects<W> {
        let mut out = Effects::default();
        let Some(package) = self
            .windows
            .get(&window)
            .map(|mapped| mapped.package.clone())
        else {
            return out;
        };
        if self.editing(window) {
            if let Some(editor) = self
                .windows
                .get_mut(&window)
                .and_then(|mapped| mapped.editor.as_mut())
            {
                if editor.next_profile() {
                    out.redraw(window);
                }
            }
            return out;
        }
        let map = self.map(&package).next_profile();
        if map == self.map(&package) {
            return out;
        }
        let note = format!("{} \u{25b8} {}", self.words.profile, map.profile_name());
        self.maps.insert(package.clone(), map.clone());
        out.save = Some(map.clone());
        for other in self.windows() {
            let Some(mapped) = self.windows.get_mut(&other) else {
                continue;
            };
            if mapped.package != package {
                continue;
            }
            let touches = mapped.mapper.set_map(map.clone());
            if other == window {
                mapped.note = Some((note.clone(), now + NOTE_TIME));
            }
            self.lifted(other, &touches, frame, &mut out);
            out.redraw(other);
            out.caption(other);
        }
        self.sync_views(&mut out);
        out
    }

    /// The map turns on or off for the window's app, and is kept so: every window of the app
    /// takes it, and the window says so for a moment.
    pub fn toggle_on(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Effects<W> {
        let mut out = Effects::default();
        let Some(package) = self
            .windows
            .get(&window)
            .map(|mapped| mapped.package.clone())
        else {
            return out;
        };
        let mut map = self.map(&package);
        map.on = !map.on;
        let on = map.on;
        self.maps.insert(package.clone(), map.clone());
        out.save = Some(map);
        let note = if on { self.text.on } else { self.text.off }.to_string();
        for other in self.windows() {
            let Some(mapped) = self.windows.get_mut(&other) else {
                continue;
            };
            if mapped.package != package {
                continue;
            }
            let touches = mapped.mapper.set_on(on);
            if other == window {
                mapped.note = Some((note.clone(), now + NOTE_TIME));
            }
            self.lifted(other, &touches, frame, &mut out);
            out.redraw(other);
            out.caption(other);
        }
        self.sync_views(&mut out);
        out
    }

    /// Opens the editor over the window, or closes it, keeping what it made when `keep`. A
    /// map whose controls share keys is not kept at the first try: the editor stays open and
    /// warns ([`SaveCheck::Conflicts`]), and the next try keeps it.
    pub fn toggle_editor(
        &mut self,
        window: W,
        keep: bool,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let Some(package) = self
            .windows
            .get(&window)
            .map(|mapped| mapped.package.clone())
        else {
            return out;
        };
        let current = self.laid(&package);
        let stored = self.map(&package);
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        if keep {
            if let Some(SaveCheck::Conflicts(count)) =
                mapped.editor.as_mut().map(KeyMapEditor::save_check)
            {
                mapped.warning = Some(self.words.conflicts.replace("{count}", &count.to_string()));
                out.redraw(window);
                return out;
            }
        }
        mapped.warning = None;
        out.caption(window);
        match mapped.editor.take() {
            Some(editor) => {
                if keep {
                    let (made, left_out) = editor.finished();
                    if left_out > 0 {
                        // A control with no key or mouse button would do nothing: it is not
                        // kept, and the note over the game says so.
                        out.log.push(format!(
                            "key map: left out {left_out} control(s) of {package} with no key or mouse button"
                        ));
                        if let Some(mapped) = self.windows.get_mut(&window) {
                            mapped.note = Some((self.text.not_kept.to_string(), now + NOTE_TIME));
                        }
                        out.timer(window);
                    }
                    let made = key_map_theme::settled(&made, &current, &stored);
                    if made != stored {
                        // Saved as edited, on or off as it was: a map stays off until the user
                        // turns it on, so a map that is off says how, unless the note already
                        // says what was not kept.
                        match made.checked() {
                            Ok(map) => {
                                if !map.on && !map.controls.is_empty() && left_out == 0 {
                                    let note = format!(
                                        "{} ({})",
                                        self.text.off,
                                        MapShortcut::Toggle.keys_in(self.style)
                                    );
                                    if let Some(mapped) = self.windows.get_mut(&window) {
                                        mapped.note = Some((note, now + NOTE_TIME));
                                    }
                                    out.timer(window);
                                }
                                self.maps.insert(package.clone(), map.clone());
                                out.save = Some(map);
                            }
                            Err(why) => out
                                .log
                                .push(format!("key map: the edited map was not kept: {why}")),
                        }
                    }
                }
                let map = self.laid(&package);
                for other in self.windows() {
                    let Some(mapped) = self.windows.get_mut(&other) else {
                        continue;
                    };
                    if mapped.package != package {
                        continue;
                    }
                    // Each window's touches lift at their own window's size.
                    let touches = mapped.mapper.set_map(map.clone());
                    self.lifted(other, &touches, frame, &mut out);
                    out.redraw(other);
                }
            }
            None => {
                let touches = mapped.mapper.end(MapEnd::EditorOpened);
                mapped.editor = Some(KeyMapEditor::new(current));
                self.lifted(window, &touches, frame, &mut out);
                out.redraw(window);
            }
        }
        self.sync_views(&mut out);
        out
    }

    /// The design selector's words for the app of `package`: its own design's name, or the
    /// default's with its mark while it follows the default.
    fn design_words(&self, package: &str) -> String {
        let own = self.maps.get(package).map_or("", |map| map.theme.as_str());
        match ThemeId::from_key(own) {
            Some(id) if !own.is_empty() => self.theme_text.name(id).to_string(),
            _ => self.theme_text.follows(self.look.theme_id()),
        }
    }

    /// The design selector's list: following the default first, then each design, with the
    /// app's choice marked.
    fn menu_entries(&self, package: &str) -> Vec<key_map_hud::ThemeEntry> {
        let own = self
            .maps
            .get(package)
            .and_then(|map| (!map.theme.is_empty()).then(|| ThemeId::from_key(&map.theme)))
            .flatten();
        std::iter::once((
            None,
            self.theme_text.follows(self.look.theme_id()),
            own.is_none(),
        ))
        .chain(ThemeId::ALL.iter().map(|id| {
            (
                Some(*id),
                self.theme_text.name(*id).to_string(),
                own == Some(*id),
            )
        }))
        .collect()
    }

    /// The legend along the bottom left: the editor's keys while it is open, else the
    /// shortcuts over the game.
    fn legend(&self, window: W) -> Vec<(String, String)> {
        let words = &self.theme_text;
        let style = self.style;
        let Some(mapped) = self.windows.get(&window) else {
            return Vec::new();
        };
        let modifier = match style {
            ShortcutStyle::Control => "Ctrl",
            ShortcutStyle::Command => "\u{2318}",
        };
        if mapped.editor.is_some() {
            vec![
                ("Del".to_string(), words.delete.to_string()),
                (format!("{modifier}+D"), words.duplicate.to_string()),
                (format!("{modifier}+Z"), self.words.undo.to_string()),
                (format!("{modifier}+S"), self.words.save.to_string()),
                ("Esc".to_string(), words.cancel_edits.to_string()),
                (
                    MapShortcut::Edit.keys_in(style).to_string(),
                    words.close_editor.to_string(),
                ),
            ]
        } else {
            let on = self.maps.get(&mapped.package).is_some_and(|map| map.on);
            let mut items = vec![
                (
                    MapShortcut::Toggle.keys_in(style).to_string(),
                    if on { words.map_off } else { words.map_on }.to_string(),
                ),
                (
                    MapShortcut::Edit.keys_in(style).to_string(),
                    words.edit.to_string(),
                ),
            ];
            if self
                .maps
                .get(&mapped.package)
                .is_some_and(|map| map.view_control().is_some())
            {
                items.push((
                    MapShortcut::View.keys_in(style).to_string(),
                    words.mouse_view.to_string(),
                ));
            }
            items
        }
    }

    /// The help panel's title and lines: what works in the editor, and what works in the game.
    fn help_lines(&self, _window: W) -> Option<key_map_hud::HelpLines> {
        let words = &self.theme_text;
        let style = self.style;
        let modifier = match style {
            ShortcutStyle::Control => "Ctrl",
            ShortcutStyle::Command => "\u{2318}",
        };
        let line = |what: &str, keys: String| (what.to_string(), keys, false);
        Some((
            words.help.to_string(),
            vec![
                (words.in_editor.to_string(), String::new(), true),
                line(words.add_control, words.click_list.to_string()),
                line(words.drag, words.move_.to_string()),
                line(words.resize, words.drag_edge.to_string()),
                line(words.delete, "Del".to_string()),
                line(words.duplicate, format!("{modifier}+D")),
                line(
                    words.undo_redo,
                    format!("{modifier}+Z / {modifier}+Shift+Z"),
                ),
                (words.in_game.to_string(), String::new(), true),
                line(
                    words.toggle_mapping,
                    MapShortcut::Toggle.keys_in(style).to_string(),
                ),
                line(
                    words.toggle_editor,
                    MapShortcut::Edit.keys_in(style).to_string(),
                ),
                line(
                    words.show_hints,
                    MapShortcut::Hints.keys_in(style).to_string(),
                ),
                line(
                    words.mouse_view,
                    MapShortcut::View.keys_in(style).to_string(),
                ),
            ],
        ))
    }

    /// What the overlay over the window shows at `now`, or `None` when nothing does.
    pub fn scene(&mut self, window: W, frame: FrameOf<'_, W>, now: Instant) -> Option<Scene> {
        let frame = frame(window);
        let hints = self.hints;
        let instructions = self.text.instructions.to_string();
        let package = self.windows.get(&window)?.package.clone();
        let theme = self.theme_of(&package);
        let effects = !self.look.no_press_effects;
        let reduced = self.reduced_motion;
        let legend = self.legend(window);
        let help = self.help_lines(window);
        let design = self.design_words(&package);
        let menu = self.menu_entries(&package);
        let bar = key_map_hud::BarWords {
            save: self.words.save.to_string(),
            cancel_edits: self.theme_text.cancel_edits.to_string(),
            import: self.theme_text.import.to_string(),
            export: self.theme_text.export.to_string(),
            reset: self.theme_text.reset.to_string(),
            screen: self.theme_text.screen.to_string(),
            profile: self.theme_text.profile.to_string(),
            drag_to_place: self.theme_text.drag_to_place.to_string(),
            basic: self.theme_text.basic.to_string(),
            move_and_view: self.theme_text.move_and_view.to_string(),
            actions: self.theme_text.actions.to_string(),
            fixed: self.theme_text.fixed,
            duplicate: self.theme_text.duplicate.to_string(),
        };
        let mapped = self.windows.get_mut(&window)?;
        if mapped.note.as_ref().is_some_and(|(_, until)| now >= *until) {
            mapped.note = None;
        }
        let frame = frame?;
        let (left, top, width, height) = frame.in_client;
        let editing = mapped.editor.is_some();
        mapped
            .mapper
            .set_size(frame.task_size.0 as f32, frame.task_size.1 as f32);
        let joy = &theme.theme().joy;
        let fixed = self.theme_text.fixed;
        let mut marks = match &mapped.editor {
            Some(editor) => marks(&editor.map, (left, top), (width, height), editor.selected),
            None if hints && mapped.mapper.active() => {
                let mut marks = marks(mapped.mapper.map(), (left, top), (width, height), None);
                let mut lit_now = Vec::new();
                for mark in &mut marks {
                    mark.lit = mapped.mapper.lit(mark.index);
                    if mark.lit {
                        lit_now.push(mark.index);
                        // A mark that lights starts its press effect.
                        if effects && !mapped.lit.contains(&mark.index) {
                            let seed = (now.saturating_duration_since(self.epoch).as_micros()
                                as u32)
                                ^ (mark.index as u32).wrapping_mul(0x9e37_79b9);
                            mapped.presses.retain(|(index, _, _)| *index != mark.index);
                            mapped.presses.push((mark.index, now, seed));
                        }
                    }
                    let (sides, push) = mapped.mapper.joystick_state(mark.index);
                    mark.pressed_sides = sides;
                    mark.wheel_open = mapped.mapper.wheel_open(mark.index);
                    mark.wheel_pick = mapped.mapper.wheel_pick(mark.index);
                    if mark.kind == ControlKind::Joystick {
                        // The knob springs toward where the keys push it, frame by frame,
                        // and rests once it is there.
                        let goal = KnobSpring::goal(push, joy);
                        let (spring, last) = mapped
                            .springs
                            .remove(&mark.index)
                            .unwrap_or((KnobSpring::default(), now));
                        let mut spring = spring;
                        let dt = now.saturating_duration_since(last).as_secs_f32();
                        spring.step(goal, joy, if reduced { 1.0 } else { dt });
                        if reduced {
                            spring.at = goal;
                            spring.speed = (0.0, 0.0);
                        }
                        mark.knob = spring.at;
                        if spring.moving(goal) {
                            mapped.springs.insert(mark.index, (spring, now));
                        }
                    } else {
                        mark.knob = push;
                    }
                }
                mapped.lit = lit_now;
                marks
            }
            None => {
                mapped.lit.clear();
                Vec::new()
            }
        };
        // A joystick's caption says how it works: fixed, floating or in eight directions.
        for mark in &mut marks {
            if mark.kind == ControlKind::Joystick {
                let modes = self.words.kinds.modes(ControlKind::Joystick, fixed);
                mark.mode = modes
                    .get(mark.control_mode as usize)
                    .unwrap_or(&fixed)
                    .to_string();
            }
        }
        let length = key_map_theme::press_length(theme.theme(), reduced);
        mapped
            .presses
            .retain(|(_, at, _)| now.saturating_duration_since(*at) < length);
        let presses: Vec<(usize, Duration, u32)> = mapped
            .presses
            .iter()
            .map(|(index, at, seed)| (*index, now.saturating_duration_since(*at), *seed))
            .collect();
        // A mouse view is worked by its shortcut, written as this host writes it.
        for mark in &mut marks {
            if mark.kind == ControlKind::MouseView {
                mark.label = MapShortcut::View.keys_in(self.style).to_string();
            }
        }
        let note = mapped.note.as_ref().map(|(text, _)| text.clone());
        let help = (mapped.help && !editing).then_some(help).flatten();
        if !editing && marks.is_empty() && note.is_none() && help.is_none() {
            return None;
        }
        let menu = mapped.menu.then_some(menu);
        let words = self.words;
        let list = mapped.list.zip(mapped.editor.as_ref()).map(|(at, editor)| {
            let entries = if at == HudButton::ProfileList {
                let current = editor.map.profile_name().to_string();
                editor
                    .map
                    .profile_names()
                    .into_iter()
                    .enumerate()
                    .map(|(index, name)| {
                        let chosen = name == current;
                        (HudButton::PickProfile(index), name, chosen)
                    })
                    .collect()
            } else {
                Preset::ALL
                    .iter()
                    .map(|preset| {
                        (
                            HudButton::NewProfile(*preset),
                            format!(
                                "{} {}",
                                words.new_profile,
                                key_map_hud::preset_name(&words, *preset)
                            ),
                            false,
                        )
                    })
                    .collect()
            };
            (at, entries)
        });
        let editor = mapped.editor.as_ref().map(|editor| {
            let mut view = editor_view(editor, &self.words, self.folded, self.scroll);
            view.design = design;
            view.menu = menu;
            view.list = list;
            view.bar = bar;
            view
        });
        Some(Scene {
            marks,
            editing,
            note,
            instructions: editing.then_some(instructions),
            editor,
            warning: mapped.warning.clone(),
            theme,
            presses,
            reduced_motion: reduced,
            legend: if editing || hints { legend } else { Vec::new() },
            help,
            top: frame.in_client.1.max(frame.title_bar).max(0.0),
        })
    }

    /// The overlay's HUD over the window at `now`: the scene laid out over a client area of
    /// `client` pixels at `scale`, as every host draws it ([`key_map_hud::hud`]).
    pub fn hud(
        &mut self,
        window: W,
        frame: FrameOf<'_, W>,
        client: (f32, f32),
        scale: f32,
        now: Instant,
    ) -> Option<Hud> {
        if let Some(mapped) = self.windows.get_mut(&window) {
            mapped.drawn_scale = scale;
        }
        let scene = self.scene(window, frame, now)?;
        self.measure.use_face(scene.theme.theme().face);
        let drawn = key_map_hud::hud(
            &scene,
            client,
            scale,
            &self.text,
            &self.words,
            &*self.measure,
        );
        if let Some(mapped) = self.windows.get_mut(&window) {
            mapped.caret = drawn.caret;
        }
        Some(drawn)
    }

    /// The editor's left button went down at `point` (client pixels) of a client area of
    /// `client` pixels at `scale`: `None` when the point is off the editor's panels, so the
    /// press is the controls' ([`KeyMapWindows::editor_press`]); otherwise what the panel's
    /// button there did.
    pub fn editor_click(
        &mut self,
        window: W,
        point: (f32, f32),
        client: (f32, f32),
        scale: f32,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Option<Effects<W>> {
        if !self.editing(window) {
            return None;
        }
        let hud = self.hud(window, frame, client, scale, now)?;
        let Some(button) = hud.at(point) else {
            // A press on a panel but off its buttons does nothing.
            return hud.on_panel(point).then(Effects::default);
        };
        Some(self.hud_button(window, button, frame, now))
    }

    /// The wheel turned by `notches` (positive away from the user) over `point` (client pixels)
    /// of a client area of `client` pixels at `scale`, with the editor open: a panel whose body
    /// scrolls, under the point, scrolls by three rows a notch. `None` when no such panel is
    /// there, so the wheel goes on to the selected control.
    #[allow(clippy::too_many_arguments)]
    pub fn editor_wheel(
        &mut self,
        window: W,
        point: (f32, f32),
        notches: f32,
        client: (f32, f32),
        scale: f32,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Option<Effects<W>> {
        if !self.editing(window) || !notches.is_finite() {
            return None;
        }
        let hud = self.hud(window, frame, client, scale, now)?;
        let (x, y) = point;
        let (part, _, reach) = hud
            .scrolls
            .iter()
            .find(|(_, r, _)| x >= r[0] && x < r[2] && y >= r[1] && y < r[3])?;
        let step = 3.0 * key_map_hud::sizes::ROW * scale.max(0.5);
        let to = (self.scroll.of(*part) - notches * step).clamp(0.0, *reach);
        self.scroll = self.scroll.with(*part, to);
        let mut out = Effects::default();
        out.redraw(window);
        Some(out)
    }

    /// Does what the editor's panel button `button` says.
    pub fn hud_button(
        &mut self,
        window: W,
        button: HudButton,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Effects<W> {
        match button {
            HudButton::Save => return self.toggle_editor(window, true, frame, now),
            HudButton::Discard => return self.toggle_editor(window, false, frame, now),
            HudButton::NextProfile => return self.next_profile(window, frame, now),
            HudButton::Fold(part) => {
                self.folded = self.folded.toggled(part);
                let mut out = Effects::default();
                out.redraw(window);
                if part == key_map_hud::FoldPanel::Help {
                    out.caption(window);
                }
                return out;
            }
            HudButton::ThemeMenu => {
                let mut out = Effects::default();
                if let Some(mapped) = self.windows.get_mut(&window) {
                    mapped.menu = !mapped.menu;
                    mapped.list = None;
                    out.redraw(window);
                }
                return out;
            }
            HudButton::ProfileList | HudButton::ProfileMenu => {
                let mut out = Effects::default();
                if let Some(mapped) = self.windows.get_mut(&window) {
                    mapped.list = (mapped.list != Some(button)).then_some(button);
                    mapped.menu = false;
                    out.redraw(window);
                }
                return out;
            }
            HudButton::PickTheme(theme) => return self.pick_theme(window, theme, frame),
            HudButton::Import => {
                return Effects {
                    file: Some((window, FileAsk::Import)),
                    ..Effects::default()
                };
            }
            HudButton::Export => {
                let mut out = Effects::default();
                if let Some(editor) = self
                    .windows
                    .get(&window)
                    .and_then(|mapped| mapped.editor.as_ref())
                {
                    let map = editor.finished().0;
                    out.file = Some((
                        window,
                        FileAsk::Export {
                            name: format!("{}-{}.json", map.package_name, map.profile_name()),
                            text: key_map::export(&map),
                        },
                    ));
                }
                return out;
            }
            _ => {}
        }
        let mut out = Effects::default();
        let size = frame(window).map(|frame| (frame.in_client.2, frame.in_client.3));
        let words = self.words;
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        let Some(editor) = mapped.editor.as_mut() else {
            return out;
        };
        // A pick from a list closes it.
        if matches!(button, HudButton::PickProfile(_) | HudButton::NewProfile(_)) {
            mapped.list = None;
            out.redraw(window);
        }
        let changed = match button {
            HudButton::PickProfile(index) => editor.pick_profile(index),
            HudButton::Undo => editor.undo(),
            HudButton::Redo => editor.redo(),
            HudButton::Tab(tab) => {
                editor.tab = tab;
                editor.recording_step = false;
                true
            }
            HudButton::Add(kind) => {
                let size = size.unwrap_or((1.0, 1.0));
                editor.add(kind, (size.0 / 2.0, size.1 / 2.0), size)
            }
            HudButton::NewProfile(preset) => {
                editor.new_profile(preset, key_map_hud::preset_name(&words, preset))
            }
            HudButton::ClearKeys => editor.clear_keys(),
            HudButton::Capture(slot) => editor.capture(slot),
            HudButton::Mode(mode) => editor
                .selected
                .is_some_and(|index| editor.set_mode(index, mode)),
            HudButton::Resize(steps) => editor
                .selected
                .is_some_and(|index| editor.resize_by(index, steps)),
            HudButton::Name => editor.name(),
            HudButton::Kind(step) => editor.selected.is_some_and(|index| {
                let kinds = ControlKind::ALL;
                let at = kinds
                    .iter()
                    .position(|kind| *kind == editor.map.controls[index].kind)
                    .unwrap_or(0) as i32;
                // The next kind that way the control can turn into (a view only when the map
                // has none).
                (1..kinds.len() as i32).any(|turn| {
                    let to = (at + step.signum() * turn).rem_euclid(kinds.len() as i32);
                    editor.set_kind(index, kinds[to as usize])
                })
            }),
            HudButton::Opacity(steps) => editor
                .selected
                .is_some_and(|index| editor.opacity_by(index, steps)),
            HudButton::Hint => editor
                .selected
                .is_some_and(|index| editor.toggle_hint(index)),
            HudButton::Duplicate => editor.duplicate(),
            HudButton::Done => editor.deselect(),
            HudButton::Delete => match editor.selected {
                Some(index) => {
                    editor.delete(index);
                    true
                }
                None => false,
            },
            HudButton::Interval(ms) => match editor.selected {
                Some(index) => {
                    editor.set_interval(index, ms);
                    true
                }
                None => false,
            },
            HudButton::Sensitivity(hundredths) => match editor.selected {
                Some(index) => {
                    editor.set_sensitivity(index, hundredths);
                    true
                }
                None => false,
            },
            HudButton::PadButton(bit) => editor.assign(Trigger::Pad(bit)),
            HudButton::Stick(stick) => editor.set_stick(stick),
            HudButton::RecordKeyStep => {
                editor.recording_step = !editor.recording_step;
                true
            }
            HudButton::AddTapStep => editor.add_touch_step(),
            HudButton::RemoveStep => editor.remove_last_step(),
            HudButton::Delay(by) => editor.change_last_delay(i64::from(by)),
            HudButton::Reset => editor.reset(),
            HudButton::Save
            | HudButton::Discard
            | HudButton::NextProfile
            | HudButton::Fold(_)
            | HudButton::ThemeMenu
            | HudButton::ProfileList
            | HudButton::ProfileMenu
            | HudButton::PickTheme(_)
            | HudButton::Import
            | HudButton::Export => false,
        };
        if changed {
            mapped.warning = None;
            out.redraw(window);
        }
        out
    }

    /// Whether the window's editor is typing a control's name: the host then also gives it
    /// the text its keys make ([`KeyMapWindows::editor_text`]).
    pub fn naming(&self, window: W) -> bool {
        self.windows
            .get(&window)
            .and_then(|mapped| mapped.editor.as_ref())
            .is_some_and(|editor| editor.naming())
    }

    /// The name being typed as the editor the host's input method types into: its text with
    /// the cursor at the end, and what is being composed as the composition there. `None`
    /// while no name is being typed, when the host goes back to the app's own editor.
    pub fn name_editor(&self, window: W) -> Option<ImeEditor> {
        let editor = self.windows.get(&window)?.editor.as_ref()?;
        if !editor.naming() {
            return None;
        }
        let name = &editor.map.controls[editor.selected?].name;
        let composing = editor.composing();
        let start = name.encode_utf16().count() as u32;
        let end = start + composing.encode_utf16().count() as u32;
        Some(ImeEditor {
            kind: InputKind::Text,
            text: format!("{name}{composing}"),
            text_start: 0,
            selection: (end, end),
            composition: (end > start).then_some((start, end)),
        })
    }

    /// Where the name's caret was last drawn, in client pixels, for the input method's
    /// candidate list; `None` while no name is being typed.
    pub fn name_caret(&self, window: W) -> Option<[f32; 4]> {
        self.windows
            .get(&window)
            .filter(|mapped| mapped.editor.as_ref().is_some_and(|editor| editor.naming()))
            .and_then(|mapped| mapped.caret)
    }

    /// What the host's input method did while the window's editor types a control's name:
    /// its composition shows in the name, underlined, and its commit goes into it. True when
    /// the name took it; false when no name is being typed, and the event is the app's.
    pub fn name_ime(&mut self, window: W, event: &ImeEvent) -> (bool, Effects<W>) {
        let mut out = Effects::default();
        let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
            .filter(|editor| editor.naming())
        else {
            return (false, out);
        };
        let changed = match event {
            ImeEvent::Composition { text, .. } => editor.compose(text),
            ImeEvent::Commit { text, .. } => editor.typed(text),
            ImeEvent::DeleteSurrounding { before, .. } => editor.delete_before(*before as usize),
            _ => false,
        };
        if changed {
            out.redraw(window);
        }
        (true, out)
    }

    /// `text` the keys made while the window's editor types a control's name.
    pub fn editor_text(&mut self, window: W, text: &str) -> Effects<W> {
        let mut out = Effects::default();
        if let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
        {
            if editor.typed(text) {
                out.redraw(window);
            }
        }
        out
    }

    /// Gives the window's app the design `theme`, or makes it follow the default (`None`); it
    /// is kept at once, and every window of the app draws in it.
    pub fn pick_theme(
        &mut self,
        window: W,
        theme: Option<ThemeId>,
        frame: FrameOf<'_, W>,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let Some(package) = self
            .windows
            .get(&window)
            .map(|mapped| mapped.package.clone())
        else {
            return out;
        };
        if let Some(mapped) = self.windows.get_mut(&window) {
            mapped.menu = false;
        }
        out.redraw(window);
        let mut map = self.map(&package);
        let key = theme.map_or(String::new(), |id| id.key().to_string());
        if map.theme == key {
            return out;
        }
        map.theme = key.clone();
        if let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
        {
            // The editor keeps the design with what it makes, so closing it keeps both.
            editor.map.theme = key;
        }
        self.maps.insert(package.clone(), map.clone());
        out.save = Some(map);
        // A design with a layout of its own moves the controls the user has not placed, and
        // the touches follow; an open editor keeps what it holds until it closes.
        let laid = self.laid(&package);
        for other in self.windows() {
            let touches = match self.windows.get_mut(&other) {
                Some(mapped) if mapped.package == package => {
                    if mapped.editor.is_none() && *mapped.mapper.map() != laid {
                        mapped.mapper.set_map(laid.clone())
                    } else {
                        Vec::new()
                    }
                }
                _ => continue,
            };
            self.lifted(other, &touches, frame, &mut out);
            out.redraw(other);
            out.caption(other);
        }
        out
    }

    /// The profile a host read from the file the user picked ([`FileAsk::Import`]) goes into
    /// the editor over the window as one change to undo, and is kept.
    pub fn import_profile(&mut self, window: W, text: &str) -> Effects<W> {
        let mut out = Effects::default();
        let Some(mapped) = self.windows.get_mut(&window) else {
            return out;
        };
        let Some(editor) = mapped.editor.as_mut() else {
            return out;
        };
        match key_map::import(text).and_then(|(profile, _)| editor.import(&profile)) {
            Ok(()) => {
                mapped.warning = None;
                out.redraw(window);
            }
            Err(why) => {
                out.log
                    .push(format!("key map: the file was not read: {why}"));
                mapped.note = Some((why, Instant::now() + NOTE_TIME));
                out.redraw(window);
                out.timer(window);
            }
        }
        out
    }

    /// The part of a control under `point` (client pixels) while the editor is open, for the
    /// pointer's shape.
    pub fn editor_part(
        &self,
        window: W,
        point: (f32, f32),
        frame: FrameOf<'_, W>,
    ) -> Option<EditorPart> {
        let frame = frame(window)?;
        let mapped = self.windows.get(&window)?;
        let mapped_scale = mapped.drawn_scale;
        let editor = mapped.editor.as_ref()?;
        let (at, size) = frame.in_frame(point);
        editor_hit(&editor.map, size, at, mapped_scale).map(|(_, part)| part)
    }

    /// The editor's left button went down at `point` (client pixels): whether a drag began,
    /// which wants the pointer until the button comes up.
    pub fn editor_press(
        &mut self,
        window: W,
        point: (f32, f32),
        frame: FrameOf<'_, W>,
    ) -> (bool, Effects<W>) {
        let mut out = Effects::default();
        let Some(frame) = frame(window) else {
            return (false, out);
        };
        let scale = self
            .windows
            .get(&window)
            .map_or(1.0, |mapped| mapped.drawn_scale);
        let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
        else {
            return (false, out);
        };
        let (at, size) = frame.in_frame(point);
        editor.press(at, size, scale);
        if let Some(mapped) = self.windows.get_mut(&window) {
            mapped.warning = None;
        }
        out.redraw(window);
        let dragging = self
            .windows
            .get(&window)
            .and_then(|mapped| mapped.editor.as_ref())
            .is_some_and(KeyMapEditor::dragging);
        (dragging, out)
    }

    /// The editor's pointer moved to `point` (client pixels).
    pub fn editor_drag(
        &mut self,
        window: W,
        point: (f32, f32),
        frame: FrameOf<'_, W>,
    ) -> Effects<W> {
        let mut out = Effects::default();
        let Some(frame) = frame(window) else {
            return out;
        };
        let changed = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
            .is_some_and(|editor| {
                let (at, size) = frame.in_frame(point);
                editor.drag_to(at, size)
            });
        if changed {
            out.redraw(window);
        }
        out
    }

    /// The editor's left button came up.
    pub fn editor_release(&mut self, window: W) -> Effects<W> {
        let out = Effects::default();
        if let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
        {
            editor.release();
        }
        out
    }

    /// A mouse button other than the left and right ones went down in the editor: the
    /// selected control takes it.
    pub fn editor_button(&mut self, window: W, button: u32) -> Effects<W> {
        let mut out = Effects::default();
        let assigned = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
            .is_some_and(|editor| editor.captured(Trigger::Mouse(button)));
        if assigned {
            out.redraw(window);
        }
        out
    }

    /// The editor's menu at `point` (client pixels), read before it opens: a host's menu may
    /// run its own loop.
    pub fn editor_menu(
        &self,
        window: W,
        point: (f32, f32),
        frame: FrameOf<'_, W>,
    ) -> Option<EditorMenu> {
        let frame = frame(window)?;
        let mapped = self.windows.get(&window)?;
        let mapped_scale = mapped.drawn_scale;
        let editor = mapped.editor.as_ref()?;
        let (at, size) = frame.in_frame(point);
        let hit = editor_hit(&editor.map, size, at, mapped_scale).map(|(index, _)| index);
        let control = hit.and_then(|index| editor.map.controls.get(index));
        Some(EditorMenu {
            point,
            hit,
            entries: editor_menu_entries(&self.text, &self.words, control),
        })
    }

    /// Does `command` chosen in `menu`.
    pub fn editor_command(
        &mut self,
        window: W,
        menu: &EditorMenu,
        command: EditorCommand,
        frame: FrameOf<'_, W>,
        now: Instant,
    ) -> Effects<W> {
        match command {
            EditorCommand::SaveClose => return self.toggle_editor(window, true, frame, now),
            EditorCommand::Discard => return self.toggle_editor(window, false, frame, now),
            _ => {}
        }
        let mut out = Effects::default();
        let Some(task_frame) = frame(window) else {
            return out;
        };
        let Some(editor) = self
            .windows
            .get_mut(&window)
            .and_then(|mapped| mapped.editor.as_mut())
        else {
            return out;
        };
        let (at, size) = task_frame.in_frame(menu.point);
        match (command, menu.hit) {
            (EditorCommand::Delete, Some(index)) => editor.delete(index),
            (EditorCommand::RightButton, Some(index)) => {
                editor.selected = Some(index);
                editor.assign_only(Trigger::Mouse(2));
            }
            (EditorCommand::LeftButton, Some(index)) => {
                editor.selected = Some(index);
                editor.assign_only(Trigger::Mouse(key_map::LEFT_BUTTON));
            }
            (EditorCommand::Interval(ms), Some(index)) => editor.set_interval(index, ms),
            (EditorCommand::Sensitivity(hundredths), Some(index)) => {
                editor.set_sensitivity(index, hundredths)
            }
            (EditorCommand::Add(kind), _) => {
                editor.add(kind, at, size);
            }
            _ => {}
        }
        out.redraw(window);
        out
    }
}

/// What the editor's panels show of `editor`.
fn editor_view(
    editor: &KeyMapEditor,
    words: &HudText,
    folded: Folded,
    scroll: Scroll,
) -> EditorView {
    let cells_of = |index: usize, control: &key_map::KeyControl| -> Vec<(String, String, bool)> {
        // A trigger another control has too.
        let shared = |trigger: Trigger| {
            editor
                .map
                .controls
                .iter()
                .enumerate()
                .any(|(other, known)| other != index && known.takes(trigger))
        };
        let slots = key_map::key_slots(control.kind);
        if slots == 1 {
            let triggers: Vec<Trigger> = control
                .triggers()
                .into_iter()
                .filter(|trigger| !matches!(trigger, Trigger::Pad(_)))
                .collect();
            let name = words.kinds.slot(control.kind, 0).unwrap_or("").to_string();
            let label = triggers
                .iter()
                .map(|trigger| key_map::trigger_label(*trigger))
                .collect::<Vec<_>>()
                .join(" / ");
            return vec![(name, label, triggers.into_iter().any(shared))];
        }
        (0..slots)
            .map(|slot| {
                let trigger = match control.keys.get(slot) {
                    Some(key) => Some(Trigger::Key(*key)),
                    None if slot == 0 && control.mouse_button != 0 => {
                        Some(Trigger::Mouse(control.mouse_button))
                    }
                    None => None,
                };
                (
                    words
                        .kinds
                        .slot(control.kind, slot)
                        .unwrap_or("")
                        .to_string(),
                    trigger.map(key_map::trigger_label).unwrap_or_default(),
                    trigger.is_some_and(shared),
                )
            })
            .collect()
    };
    let selected = editor
        .selected
        .and_then(|index| {
            editor
                .map
                .controls
                .get(index)
                .map(|control| (index, control))
        })
        .map(|(index, control)| SelectedView {
            cells: cells_of(index, control),
            capturing: editor.capturing(),
            mode: control.mode,
            name: control.name.clone(),
            naming: editor.naming(),
            composing: editor.composing().to_string(),
            opacity: if control.opacity == 0 {
                100
            } else {
                control.opacity
            },
            hint_hidden: control.hint_hidden,
            size: (control.radius / key_map::KeyControl::new(control.kind, 0.0, 0.0).radius * 100.0)
                .round() as u32,
            kind: control.kind,
            keys: control
                .triggers()
                .into_iter()
                .filter(|trigger| !matches!(trigger, Trigger::Pad(_)))
                .map(key_map::trigger_label)
                .collect(),
            pad_buttons: control.pad_buttons.clone(),
            pad_stick: control.pad_stick,
            interval_ms: control.interval_ms,
            sensitivity: sensitivity_hundredths(control.sensitivity),
            steps: control
                .steps
                .iter()
                .map(|step| {
                    let what = if step.key == 0 {
                        format!(
                            "{} {:.0}%,{:.0}%",
                            words.tap_step,
                            step.x * 100.0,
                            step.y * 100.0
                        )
                    } else {
                        key_label(step.key)
                    };
                    format!("+{}ms {what}", step.delay_ms)
                })
                .collect(),
        });
    EditorView {
        tab: editor.tab,
        can_undo: editor.can_undo(),
        can_redo: editor.can_redo(),
        profile: editor.map.profile_name().to_string(),
        profiles: editor.map.profile_names().len(),
        recording: editor.recording_step,
        selected,
        folded,
        scroll,
        design: String::new(),
        menu: None,
        list: None,
        bar: key_map_hud::BarWords::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_map::{KeyControl, KeyMap};
    use crate::key_map_hud::FoldPanel;
    use crate::keys::{keycode, KeysOutcome, PressedKeys};
    use crate::ui_language::UiLanguage;
    use crate::ui_text::key_map::key_map_text;

    const GAME: &str = "com.example.game";

    fn frame(_: u32) -> Option<TaskFrame> {
        Some(TaskFrame {
            task_size: (1000, 500),
            in_client: (0.0, 0.0, 1000.0, 500.0),
            title_bar: 0.0,
        })
    }

    fn space_tap(on: bool) -> KeyMap {
        let mut control = KeyControl::new(ControlKind::Tap, 0.5, 0.5);
        control.keys = vec![keycode::SPACE];
        KeyMap {
            package_name: GAME.into(),
            on,
            controls: vec![control],
            ..KeyMap::default()
        }
    }

    fn host() -> KeyMapWindows<u32> {
        KeyMapWindows::new(ShortcutStyle::Control, key_map_text(UiLanguage::English))
    }

    fn ctrl() -> Modifiers {
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        }
    }

    fn save_key() -> u32 {
        keycode::letter('s').unwrap()
    }

    fn ctrl_shift() -> Modifiers {
        Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        }
    }

    #[test]
    fn fr44_a_tap_key_touches_its_point_down_and_up_and_never_reaches_the_app() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        let (taken, out) = windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        assert!(taken);
        // The press and the lift go together; the guest gives the lift a frame of its own.
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Down, PointerAction::Up]);
        for event in &out.input {
            assert_eq!((event.x, event.y), (500.0, 250.0));
            assert_eq!(event.task_id, 7);
        }
        assert_eq!(windows.due(1), None, "nothing waits on a timer");
        let (taken, out) = windows.key(1, keycode::SPACE, false, Modifiers::default(), &frame, now);
        assert!(taken);
        assert!(out.input.is_empty());
    }

    #[test]
    fn fr44_the_map_is_off_by_default_and_the_shortcut_turns_it_on_and_keeps_it() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(false)], &frame);
        let now = Instant::now();
        let (taken, _) = windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        assert!(!taken, "a map that is off takes no key");
        let k = keycode::letter('k').unwrap();
        let (taken, out) = windows.key(1, k, true, ctrl_shift(), &frame, now);
        assert!(taken);
        assert!(out.save.as_ref().is_some_and(|map| map.on));
        assert!(windows.scene(1, &frame, now).and_then(|s| s.note).is_some());
        // The shortcut's release is the map's too.
        assert!(windows.key(1, k, false, ctrl_shift(), &frame, now).0);
        // The service's echo of the same map lifts nothing.
        let (_, out) = windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        assert_eq!(out.input.len(), 2);
        let echoed = windows.set_maps(&[space_tap(true)], &frame);
        assert!(echoed.input.is_empty());
    }

    #[test]
    fn fr44_every_event_that_ends_the_map_lifts_a_held_touch_once() {
        for why in [
            MapEnd::FocusLost,
            MapEnd::SystemLoop,
            MapEnd::EditorOpened,
            MapEnd::WindowClosed,
        ] {
            let mut windows = host();
            windows.window_opened(1, GAME, 7);
            let mut map = space_tap(true);
            map.controls[0].kind = ControlKind::Hold;
            windows.set_maps(&[map], &frame);
            let now = Instant::now();
            windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
            let out = match why {
                MapEnd::WindowClosed => windows.window_closed(1, &frame),
                MapEnd::EditorOpened => windows.toggle_editor(1, true, &frame, now),
                why => windows.ended(1, why, &frame),
            };
            let ups = out
                .input
                .iter()
                .filter(|event| event.action == PointerAction::Up)
                .count();
            assert_eq!(ups, 1, "{why:?}");
            let again = windows.ended(1, MapEnd::FocusLost, &frame);
            assert!(again.input.is_empty(), "{why:?}");
        }
    }

    #[test]
    fn fr44_a_mapped_mouse_button_lifts_when_the_window_loses_the_mouse() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let mut map = space_tap(true);
        map.controls[0].kind = ControlKind::Hold;
        map.controls[0].keys.clear();
        map.controls[0].mouse_button = 2;
        windows.set_maps(&[map], &frame);
        let now = Instant::now();
        let (taken, out) = windows.mouse(1, 2, true, MouseState::default(), &frame, now);
        assert!(taken);
        assert_eq!(out.capture, Some((1, MouseCapture::Take)));
        assert!(windows.holds_mouse(1));
        let out = windows.ended(1, MapEnd::MouseLost, &frame);
        assert_eq!(out.input[0].action, PointerAction::Up);
        assert!(!windows.holds_mouse(1));
    }

    #[test]
    fn fr44_text_fields_still_get_keys() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        windows.text_field(1, true, &frame);
        let (taken, _) = windows.key(
            1,
            keycode::SPACE,
            true,
            Modifiers::default(),
            &frame,
            Instant::now(),
        );
        assert!(!taken);
    }

    #[test]
    fn fr44_the_wheel_scrolls_a_panel_taller_than_a_short_window() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let now = Instant::now();
        windows.toggle_editor(1, true, &frame, now);
        let client = (1000.0, 260.0);
        let palette = |windows: &mut KeyMapWindows<u32>| {
            windows
                .hud(1, &frame, client, 1.0, now)
                .unwrap()
                .scrolls
                .into_iter()
                .find(|(part, _, _)| *part == FoldPanel::Palette)
                .expect("the palette scrolls in a short window")
        };
        let (_, body, reach) = palette(&mut windows);
        let over = ((body[0] + body[2]) / 2.0, (body[1] + body[3]) / 2.0);
        // Off the panels the wheel is the selected control's.
        assert!(windows
            .editor_wheel(1, (500.0, 200.0), -1.0, client, 1.0, &frame, now)
            .is_none());
        let out = windows
            .editor_wheel(1, over, -1.0, client, 1.0, &frame, now)
            .unwrap();
        assert!(out.redraw.contains(&1));
        let scrolled = windows
            .scene(1, &frame, now)
            .unwrap()
            .editor
            .unwrap()
            .scroll;
        assert!(scrolled.palette > 0.0 && scrolled.palette <= reach);
        for _ in 0..50 {
            windows.editor_wheel(1, over, -1.0, client, 1.0, &frame, now);
        }
        let end = windows
            .scene(1, &frame, now)
            .unwrap()
            .editor
            .unwrap()
            .scroll;
        assert_eq!(end.palette, reach);
        windows.editor_wheel(1, over, 100.0, client, 1.0, &frame, now);
        let back = windows
            .scene(1, &frame, now)
            .unwrap()
            .editor
            .unwrap()
            .scroll;
        assert_eq!(back.palette, 0.0);
    }

    #[test]
    fn fr44_the_editor_panels_fold_and_stay_folded_while_the_host_runs() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let now = Instant::now();
        windows.toggle_editor(1, true, &frame, now);
        let folded = |windows: &mut KeyMapWindows<u32>| {
            windows
                .scene(1, &frame, now)
                .and_then(|scene| scene.editor)
                .map(|view| view.folded)
                .unwrap()
        };
        assert_eq!(folded(&mut windows), Folded::default());
        for part in [FoldPanel::Palette, FoldPanel::Properties, FoldPanel::Help] {
            let out = windows.hud_button(1, HudButton::Fold(part), &frame, now);
            assert!(out.redraw.contains(&1));
        }
        let all = Folded {
            palette: true,
            properties: true,
            help: true,
            all: false,
        };
        assert_eq!(folded(&mut windows), all);
        // Closed and opened again, and in another window, the editor stays as the user left it.
        windows.toggle_editor(1, true, &frame, now);
        windows.toggle_editor(1, true, &frame, now);
        assert_eq!(folded(&mut windows), all);
        windows.hud_button(1, HudButton::Fold(FoldPanel::Help), &frame, now);
        assert!(!folded(&mut windows).help);
    }

    #[test]
    fn fr44_a_name_takes_the_input_methods_composition_and_commit() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        let menu = windows.editor_menu(1, (100.0, 100.0), &frame).unwrap();
        windows.editor_command(1, &menu, EditorCommand::Add(ControlKind::Tap), &frame, now);
        // It has a key: a control with none does nothing, so it is not kept.
        windows.hud_button(1, HudButton::Capture(0), &frame, now);
        windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        let composing = |text: &str| ImeEvent::Composition {
            task_id: 7,
            text: text.into(),
            cursor: text.encode_utf16().count() as u32,
        };
        // No name is typed: the input method's events are the app's.
        assert!(!windows.name_ime(1, &composing("ㅈ")).0);
        assert_eq!(windows.name_editor(1), None);
        windows.hud_button(1, HudButton::Name, &frame, now);
        assert!(windows.naming(1));
        // Composing shows at the name's end as its composition, and a caret is drawn there.
        let (taken, out) = windows.name_ime(1, &composing("ㅈ"));
        assert!(taken && !out.redraw.is_empty());
        windows.name_ime(1, &composing("점"));
        let editor = windows.name_editor(1).unwrap();
        assert_eq!(editor.text, "점");
        assert_eq!(
            (editor.composition, editor.selection),
            (Some((0, 1)), (1, 1))
        );
        let hud = windows.hud(1, &frame, (1920.0, 1080.0), 1.0, now).unwrap();
        assert!(hud.caret.is_some());
        assert_eq!(windows.name_caret(1), hud.caret);
        // The commit replaces the composition; the next composes after it.
        windows.name_ime(
            1,
            &ImeEvent::Commit {
                task_id: 7,
                text: "점".into(),
            },
        );
        windows.name_ime(1, &composing("ㅍ"));
        let editor = windows.name_editor(1).unwrap();
        assert_eq!(
            (editor.text.as_str(), editor.composition),
            ("점ㅍ", Some((1, 2)))
        );
        // Ending the name keeps what was being composed, as an input method commits on blur.
        windows.key(1, keycode::ENTER, true, Modifiers::default(), &frame, now);
        assert!(!windows.naming(1));
        assert_eq!(windows.name_editor(1), None);
        assert_eq!(windows.name_caret(1), None);
        let (_, out) = windows.key(1, save_key(), true, ctrl(), &frame, now);
        assert_eq!(out.save.expect("the map is kept").controls[0].name, "점ㅍ");
    }

    #[test]
    fn fr44_saving_while_a_name_is_composed_keeps_the_composition() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        let menu = windows.editor_menu(1, (100.0, 100.0), &frame).unwrap();
        windows.editor_command(1, &menu, EditorCommand::Add(ControlKind::Tap), &frame, now);
        windows.hud_button(1, HudButton::Capture(0), &frame, now);
        windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        windows.hud_button(1, HudButton::Name, &frame, now);
        windows.name_ime(
            1,
            &ImeEvent::Composition {
                task_id: 7,
                text: "점".into(),
                cursor: 1,
            },
        );
        // No Enter: Ctrl+S ends the name itself.
        let (_, out) = windows.key(1, save_key(), true, ctrl(), &frame, now);
        assert_eq!(out.save.expect("the map is kept").controls[0].name, "점");
    }

    #[test]
    fn fr44_the_editor_opens_takes_every_key_and_saves_what_it_made_on_ctrl_s() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        let (taken, _) = windows.key(1, e, true, ctrl_shift(), &frame, now);
        assert!(taken && windows.editing(1));
        let menu = windows.editor_menu(1, (100.0, 100.0), &frame).unwrap();
        assert_eq!(menu.hit, None);
        assert!(menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item {
                command: EditorCommand::Add(ControlKind::Joystick),
                ..
            }
        )));
        windows.editor_command(1, &menu, EditorCommand::Add(ControlKind::Tap), &frame, now);
        windows.hud_button(1, HudButton::Capture(0), &frame, now);
        let (taken, _) = windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        assert!(taken, "the key is the editor's");
        let scene = windows.scene(1, &frame, now).unwrap();
        assert!(scene.editing && scene.instructions.is_some());
        assert_eq!(scene.marks.len(), 1);
        let (_, out) = windows.key(1, save_key(), true, ctrl(), &frame, now);
        let saved = out.save.expect("the map is kept");
        assert_eq!(saved.controls[0].keys, vec![keycode::SPACE]);
        assert!(!saved.on, "a new map stays off until the user turns it on");
        assert!(!windows.editing(1));
    }

    #[test]
    fn fr44_esc_drops_the_edits_and_closes_the_editor() {
        // The owner decided on 2026-12-15 that Esc cancels the edits and closes the editor.
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        let menu = windows.editor_menu(1, (100.0, 100.0), &frame).unwrap();
        windows.editor_command(1, &menu, EditorCommand::Add(ControlKind::Tap), &frame, now);
        windows.hud_button(1, HudButton::Capture(0), &frame, now);
        windows.key(1, keycode::ENTER, true, Modifiers::default(), &frame, now);
        assert_eq!(windows.scene(1, &frame, now).unwrap().marks.len(), 2);
        let (taken, out) = windows.key(1, keycode::ESCAPE, true, Modifiers::default(), &frame, now);
        assert!(taken && !windows.editing(1));
        assert_eq!(out.save, None);
        assert_eq!(windows.map(GAME).controls.len(), 1);
        // The legend names both keys.
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        let legend = windows.scene(1, &frame, now).unwrap().legend;
        assert!(legend.iter().any(|(keys, _)| keys == "Esc"));
        assert!(legend.iter().any(|(keys, _)| keys == "Ctrl+S"));
    }

    #[test]
    fn fr44_esc_closes_only_an_open_list_or_a_waiting_key() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        // A list of the header is open: Esc closes the list, not the editor.
        windows.hud_button(1, HudButton::ProfileList, &frame, now);
        assert!(windows
            .scene(1, &frame, now)
            .unwrap()
            .editor
            .unwrap()
            .list
            .is_some());
        windows.key(1, keycode::ESCAPE, true, Modifiers::default(), &frame, now);
        assert!(windows.editing(1));
        assert!(windows
            .scene(1, &frame, now)
            .unwrap()
            .editor
            .unwrap()
            .list
            .is_none());
        windows.hud_button(1, HudButton::ThemeMenu, &frame, now);
        windows.key(1, keycode::ESCAPE, true, Modifiers::default(), &frame, now);
        assert!(windows.editing(1));
        assert!(windows
            .scene(1, &frame, now)
            .unwrap()
            .editor
            .unwrap()
            .menu
            .is_none());
        // A macro step waiting for its key: Esc cancels only that.
        let mut editor = KeyMapEditor::new(space_tap(true));
        editor.selected = Some(0);
        editor.recording_step = true;
        assert_eq!(editor.key(keycode::ESCAPE), EditorKey::Changed);
        assert!(!editor.recording_step);
        assert_eq!(editor.key(keycode::ESCAPE), EditorKey::Cancel);
    }

    #[test]
    fn fr44_the_editor_keeps_no_control_without_a_key_and_says_so() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        // A hold is added and closed over with no key given to it.
        let menu = windows.editor_menu(1, (100.0, 100.0), &frame).unwrap();
        windows.editor_command(1, &menu, EditorCommand::Add(ControlKind::Hold), &frame, now);
        assert_eq!(windows.scene(1, &frame, now).unwrap().marks.len(), 2);
        let (_, out) = windows.key(1, save_key(), true, ctrl(), &frame, now);
        assert!(!windows.editing(1));
        // The map stays as it was: nothing to save, and the window keeps only the tap.
        assert_eq!(out.save, None);
        assert_eq!(windows.map(GAME).controls.len(), 1);
        assert!(out.log.iter().any(|line| line.contains("no key")));
        let text = key_map_text(UiLanguage::English);
        assert_eq!(
            windows.scene(1, &frame, now).and_then(|scene| scene.note),
            Some(text.not_kept.to_string())
        );
    }

    #[test]
    fn fr44_the_editor_menus_commands_keep_their_numbers() {
        for kind in ControlKind::ALL {
            let command = EditorCommand::Add(kind);
            assert_eq!(EditorCommand::from_id(command.id()), Some(command));
        }
        for ms in REPEAT_CHOICES {
            let command = EditorCommand::Interval(ms);
            assert_eq!(EditorCommand::from_id(command.id()), Some(command));
        }
        for command in [
            EditorCommand::Delete,
            EditorCommand::RightButton,
            EditorCommand::LeftButton,
            EditorCommand::SaveClose,
            EditorCommand::Discard,
        ] {
            assert_eq!(EditorCommand::from_id(command.id()), Some(command));
            assert_ne!(command.id(), 0);
        }
        assert_eq!(EditorCommand::from_id(0), None);
    }

    #[test]
    fn fr44_a_point_of_the_window_is_made_a_point_of_the_frame() {
        let frame = TaskFrame {
            task_size: (1000, 500),
            in_client: (100.0, 50.0, 1000.0, 500.0),
            title_bar: 0.0,
        };
        assert_eq!(
            frame.in_frame((600.0, 300.0)),
            ((500.0, 250.0), (1000.0, 500.0))
        );
    }

    fn view_map(on: bool) -> KeyMap {
        let mut map = space_tap(on);
        let mut view = KeyControl::new(ControlKind::MouseView, 0.5, 0.5);
        view.radius = 0.2;
        map.controls.push(view);
        map
    }

    fn m() -> u32 {
        keycode::letter('m').unwrap()
    }

    #[test]
    fn fr44_the_mouse_view_shortcut_turns_it_on_and_off_with_the_pointer_lock() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        let now = Instant::now();
        let (taken, out) = windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert!(taken);
        assert_eq!(out.view_lock, vec![(1, true)]);
        assert!(windows.view_on(1));
        let text = key_map_text(UiLanguage::English);
        assert_eq!(
            windows.scene(1, &frame, now).and_then(|scene| scene.note),
            Some(text.view_on.to_string())
        );
        // Its release is the map's too.
        assert!(windows.key(1, m(), false, ctrl_shift(), &frame, now).0);
        // The mouse's motion drags a touch from the area's centre, in the task's pixels.
        let out = windows.view_motion(1, 10.0, 0.0, &frame);
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Down, PointerAction::Move]);
        assert_eq!((out.input[1].x, out.input[1].y), (510.0, 250.0));
        assert_eq!(out.input[1].task_id, 7);
        // Pressed again, it turns off: the touch lifts and the pointer is let go.
        let (_, out) = windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert_eq!(out.view_lock, vec![(1, false)]);
        assert_eq!(out.input.len(), 1);
        assert_eq!(out.input[0].action, PointerAction::Up);
        assert!(windows.view_motion(1, 10.0, 0.0, &frame).input.is_empty());
        // A map with no mouse view leaves the shortcut to the app.
        let mut plain = host();
        plain.window_opened(1, GAME, 7);
        plain.set_maps(&[space_tap(true)], &frame);
        assert!(!plain.key(1, m(), true, ctrl_shift(), &frame, now).0);
    }

    #[test]
    fn fr44_the_mouse_view_stays_off_while_the_map_is_off() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(false)], &frame);
        let now = Instant::now();
        let (taken, out) = windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert!(taken);
        assert!(out.view_lock.is_empty());
        assert!(!windows.view_on(1));
        let note = windows.scene(1, &frame, now).and_then(|scene| scene.note);
        assert!(note.is_some_and(|note| note.contains("Ctrl+Shift+K")));
    }

    #[test]
    fn fr44_every_end_of_the_map_turns_the_mouse_view_off_and_lets_the_pointer_go() {
        for why in [
            MapEnd::FocusLost,
            MapEnd::SystemLoop,
            MapEnd::EditorOpened,
            MapEnd::Minimized,
        ] {
            let mut windows = host();
            windows.window_opened(1, GAME, 7);
            windows.set_maps(&[view_map(true)], &frame);
            let now = Instant::now();
            windows.key(1, m(), true, ctrl_shift(), &frame, now);
            windows.view_motion(1, 5.0, 5.0, &frame);
            let out = match why {
                MapEnd::EditorOpened => windows.toggle_editor(1, true, &frame, now),
                why => windows.ended(1, why, &frame),
            };
            assert_eq!(out.view_lock, vec![(1, false)], "{why:?}");
            let ups = out
                .input
                .iter()
                .filter(|event| event.action == PointerAction::Up)
                .count();
            assert_eq!(ups, 1, "{why:?}");
            assert!(!windows.view_on(1), "{why:?}");
        }
        // A text field taking the focus, and the map turned off, do the same.
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        let now = Instant::now();
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert_eq!(
            windows.text_field(1, true, &frame).view_lock,
            vec![(1, false)]
        );
        windows.text_field(1, false, &frame);
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        let k = keycode::letter('k').unwrap();
        let (_, out) = windows.key(1, k, true, ctrl_shift(), &frame, now);
        assert_eq!(out.view_lock, vec![(1, false)]);
        // The mouse letting go of a mapped button leaves it on.
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        let out = windows.ended(1, MapEnd::MouseLost, &frame);
        assert!(out.view_lock.is_empty());
        assert!(windows.view_on(1));
    }

    /// The view map with its tap on the left button.
    fn left_view_map() -> KeyMap {
        let mut map = view_map(true);
        map.controls[0].keys.clear();
        map.controls[0].mouse_button = key_map::LEFT_BUTTON;
        map
    }

    fn locked_for_view() -> MouseState {
        MouseState {
            view_has_mouse: true,
            ..MouseState::default()
        }
    }

    #[test]
    fn fr44_the_left_button_triggers_its_control_only_while_the_mouse_view_is_on() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[left_view_map()], &frame);
        let now = Instant::now();
        // The mouse view is off: the left button goes to the app as its click.
        let (taken, out) = windows.mouse(1, 1, true, MouseState::default(), &frame, now);
        assert!(!taken);
        assert!(out.input.is_empty());
        assert!(
            !windows
                .mouse(1, 1, false, MouseState::default(), &frame, now)
                .0
        );
        // On, with the pointer locked for it: the left button taps the control's point, and
        // neither its press nor its release reaches the app.
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert!(windows.view_on(1));
        let (taken, out) = windows.mouse(1, 1, true, locked_for_view(), &frame, now);
        assert!(taken);
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Down, PointerAction::Up]);
        assert_eq!((out.input[0].x, out.input[0].y), (500.0, 250.0));
        assert_eq!(out.input[0].task_id, 7);
        assert!(windows.mouse(1, 1, false, locked_for_view(), &frame, now).0);
        // While the app holds pointer capture the pointer is locked for the app, not the mouse
        // view: the captured left button is the app's.
        windows.view_lost(1, &frame);
        assert!(windows.view_on(1));
        assert!(
            !windows
                .mouse(1, 1, true, MouseState::default(), &frame, now)
                .0
        );
        assert!(
            !windows
                .mouse(1, 1, false, MouseState::default(), &frame, now)
                .0
        );
        // Turned off: the app's click again.
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert!(!windows.view_on(1));
        assert!(!windows.mouse(1, 1, true, locked_for_view(), &frame, now).0);
        assert!(!windows.mouse(1, 1, false, locked_for_view(), &frame, now).0);
    }

    #[test]
    fn fr44_the_left_buttons_hold_lifts_when_the_mouse_view_turns_off_and_its_release_is_kept() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let mut map = left_view_map();
        map.controls[0].kind = ControlKind::Hold;
        windows.set_maps(&[map], &frame);
        let now = Instant::now();
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        let (taken, out) = windows.mouse(1, 1, true, locked_for_view(), &frame, now);
        assert!(taken);
        assert_eq!(out.capture, Some((1, MouseCapture::Take)));
        assert!(windows.holds_mouse(1));
        // The shortcut turns the view off with the button still down: the hold lifts once.
        let (_, out) = windows.key(1, m(), true, ctrl_shift(), &frame, now);
        assert_eq!(out.view_lock, vec![(1, false)]);
        let ups = out
            .input
            .iter()
            .filter(|event| event.action == PointerAction::Up)
            .count();
        assert_eq!(ups, 1);
        // The release the app never saw pressed stays the map's, and lets the mouse go.
        let held = MouseState {
            has_capture: true,
            ..MouseState::default()
        };
        let (taken, out) = windows.mouse(1, 1, false, held, &frame, now);
        assert!(taken);
        assert!(out.input.is_empty());
        assert_eq!(out.capture, Some((1, MouseCapture::Release)));
    }

    #[test]
    fn fr44_the_editor_gives_a_control_the_left_button_and_says_it_needs_the_mouse_view() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        // The tap sits at the view's centre, over it: its menu.
        let menu = windows.editor_menu(1, (500.0, 250.0), &frame).unwrap();
        let text = key_map_text(UiLanguage::English);
        assert!(menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item {
                command: EditorCommand::LeftButton,
                label,
                checked: false,
                ..
            } if label == text.left_button
        )));
        assert!(text.left_button.contains("mouse view"));
        windows.editor_command(1, &menu, EditorCommand::LeftButton, &frame, now);
        let scene = windows.scene(1, &frame, now).unwrap();
        assert_eq!(scene.marks[0].label, "LMB");
        let (_, out) = windows.key(1, save_key(), true, ctrl(), &frame, now);
        let saved = out.save.expect("the map is kept");
        assert_eq!(saved.controls[0].mouse_button, key_map::LEFT_BUTTON);
        assert!(saved.controls[0].keys.is_empty());
    }

    #[test]
    fn fr44_an_apps_capture_lifts_the_mouse_views_touch_and_leaves_it_on() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[view_map(true)], &frame);
        let now = Instant::now();
        windows.key(1, m(), true, ctrl_shift(), &frame, now);
        windows.view_motion(1, 5.0, 0.0, &frame);
        let out = windows.view_lost(1, &frame);
        assert_eq!(out.input.len(), 1);
        assert_eq!(out.input[0].action, PointerAction::Up);
        assert!(out.view_lock.is_empty());
        assert!(windows.view_on(1));
        // Back from the app, the next motion presses at the centre again.
        let out = windows.view_motion(1, 5.0, 0.0, &frame);
        assert_eq!(out.input[0].action, PointerAction::Down);
        assert_eq!((out.input[0].x, out.input[0].y), (500.0, 250.0));
    }

    #[test]
    fn fr44_the_editor_adds_a_mouse_view_and_sets_its_sensitivity() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        let menu = windows.editor_menu(1, (500.0, 250.0), &frame).unwrap();
        let text = key_map_text(UiLanguage::English);
        assert!(menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item {
                command: EditorCommand::Add(ControlKind::MouseView),
                label,
                ..
            } if label == text.mouse_view
        )));
        windows.editor_command(
            1,
            &menu,
            EditorCommand::Add(ControlKind::MouseView),
            &frame,
            now,
        );
        // Its menu offers the sensitivities, the one it has checked, and no mouse button.
        let menu = windows.editor_menu(1, (500.0, 250.0), &frame).unwrap();
        assert_eq!(menu.hit, Some(0));
        let choices: Vec<(u32, bool)> = menu
            .entries
            .iter()
            .filter_map(|entry| match entry {
                EditorMenuEntry::Item {
                    command: EditorCommand::Sensitivity(hundredths),
                    checked,
                    ..
                } => Some((*hundredths, *checked)),
                _ => None,
            })
            .collect();
        assert_eq!(choices.len(), SENSITIVITY_CHOICES.len());
        assert!(choices.contains(&(100, true)));
        assert!(!menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item {
                command: EditorCommand::RightButton,
                ..
            }
        )));
        assert!(menu.entries.iter().any(|entry| matches!(
            entry,
            EditorMenuEntry::Item { label, .. } if label == "Sensitivity \u{d7}2"
        )));
        windows.editor_command(1, &menu, EditorCommand::Sensitivity(200), &frame, now);
        let scene = windows.scene(1, &frame, now).unwrap();
        assert_eq!(scene.marks[0].label, "Ctrl+Shift+M");
        assert_eq!(scene.marks[0].radius, 0.3 * 500.0);
        // Ctrl+S keeps it, with no key.
        let (_, out) = windows.key(1, save_key(), true, ctrl(), &frame, now);
        let saved = out.save.expect("the mouse view is kept");
        assert_eq!(saved.controls[0].kind, ControlKind::MouseView);
        assert_eq!(saved.controls[0].sensitivity, 2.0);
        // The sensitivity commands keep their numbers.
        for hundredths in SENSITIVITY_CHOICES {
            let command = EditorCommand::Sensitivity(hundredths);
            assert_eq!(EditorCommand::from_id(command.id()), Some(command));
        }
    }

    fn joystick_map(on: bool) -> KeyMap {
        let mut joystick = KeyControl::new(ControlKind::Joystick, 0.25, 0.5);
        joystick.keys = key_map::WASD.to_vec();
        KeyMap {
            package_name: GAME.into(),
            on,
            controls: vec![joystick],
            ..KeyMap::default()
        }
    }

    fn w() -> u32 {
        keycode::letter('w').unwrap()
    }

    #[test]
    fn fr44_dsa_key_goes_through_the_key_map_without_moving_focus() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(true)], &frame);
        let now = Instant::now();
        // `dsa key <app> W --hold 500`: the joystick's finger lands and moves up...
        let (outcome, out) = windows.press_keys(1, &[w()], true, &frame, now);
        // The answer says the map took it.
        assert_eq!(
            outcome,
            KeysOutcome::Pressed(PressedKeys {
                mapped: 1,
                key_events: 0
            })
        );
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Down, PointerAction::Move]);
        let pointer = out.input[0].pointer_id;
        assert!(pointer >= key_map::FIRST_POINTER_ID, "a key map pointer");
        assert!(out.input.iter().all(|event| event.pointer_id == pointer
            && event.task_id == 7
            && event.tool == PointerTool::Touch));
        assert!(out.input[1].y < out.input[0].y, "W moves the finger up");
        assert!(out.keys.is_empty(), "the map took W");
        // ...and nothing asks the window to take the focus or the mouse.
        assert_eq!(out.capture, None);
        assert!(out.view_lock.is_empty() && out.save.is_none());
        // Held until the release comes, 500 ms later: nothing waits on the window's timer.
        assert_eq!(windows.due(1), None);
        let (_, out) =
            windows.press_keys(1, &[w()], false, &frame, now + Duration::from_millis(500));
        let actions: Vec<PointerAction> = out.input.iter().map(|event| event.action).collect();
        assert_eq!(actions, vec![PointerAction::Up]);
        assert_eq!(out.input[0].pointer_id, pointer);
        assert_eq!(out.capture, None);
        assert!(out.keys.is_empty());
    }

    #[test]
    fn fr44_a_key_bound_to_a_joystick_sends_no_key_and_no_escape_to_the_app() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(true)], &frame);
        let now = Instant::now();
        let mut touches = Vec::new();
        // W pressed with the editor closed, auto-repeated twice by the keyboard, released.
        for (down, after) in [(true, 0), (true, 30), (true, 60), (false, 120)] {
            let (taken, out) = windows.key(
                1,
                w(),
                down,
                Modifiers::default(),
                &frame,
                now + Duration::from_millis(after),
            );
            assert!(taken, "the map keeps W from the window's own key path");
            assert!(
                out.keys.is_empty(),
                "no key event, Escape or other, reaches the app"
            );
            assert_eq!(out.capture, None);
            assert!(out.view_lock.is_empty());
            touches.extend(out.input.iter().map(|event| event.action));
        }
        // Only the joystick's finger: down and its move, nothing on the repeats, then up.
        assert_eq!(
            touches,
            vec![PointerAction::Down, PointerAction::Move, PointerAction::Up]
        );
    }

    #[test]
    fn fr44_dsa_key_without_a_map_is_a_key_event() {
        use crate::keys::KeyAction;
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(false)], &frame);
        let now = Instant::now();
        let (outcome, down) = windows.press_keys(1, &[w()], true, &frame, now);
        assert_eq!(
            outcome,
            KeysOutcome::Pressed(PressedKeys {
                mapped: 0,
                key_events: 1
            })
        );
        assert!(down.input.is_empty(), "no touch while the map is off");
        let (_, up) =
            windows.press_keys(1, &[w()], false, &frame, now + Duration::from_millis(500));
        let keys: Vec<(u32, KeyAction, i32)> = down
            .keys
            .iter()
            .chain(&up.keys)
            .map(|event| (event.key_code, event.action, event.task_id))
            .collect();
        assert_eq!(
            keys,
            vec![(w(), KeyAction::Down, 7), (w(), KeyAction::Up, 7)]
        );
        assert_eq!(
            up.keys[0]
                .event_time_ms
                .wrapping_sub(down.keys[0].event_time_ms),
            500,
            "held as long as asked"
        );
    }

    #[test]
    fn fr44_dsa_key_never_works_a_shortcut_and_holds_its_modifiers() {
        use crate::keys::{meta, KeyAction};
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(false)], &frame);
        let now = Instant::now();
        let k = keycode::letter('k').unwrap();
        let chord = [keycode::CTRL_LEFT, keycode::SHIFT_LEFT, k];
        let (_, out) = windows.press_keys(1, &chord, true, &frame, now);
        // Ctrl+Shift+K reaches the app; the map stays off.
        assert!(out.save.is_none());
        assert!(
            windows.scene(1, &frame, now).is_none(),
            "no note over the game"
        );
        let last = out.keys.last().unwrap();
        assert_eq!((last.key_code, last.action), (k, KeyAction::Down));
        assert_eq!(
            last.meta_state,
            meta::CTRL_ON | meta::CTRL_LEFT_ON | meta::SHIFT_ON | meta::SHIFT_LEFT_ON
        );
        let (_, out) = windows.press_keys(1, &chord, false, &frame, now);
        let order: Vec<u32> = out.keys.iter().map(|event| event.key_code).collect();
        assert_eq!(order, vec![k, keycode::SHIFT_LEFT, keycode::CTRL_LEFT]);
        assert_eq!(out.keys.last().unwrap().meta_state, 0);
    }

    #[test]
    fn fr44_dsa_key_is_refused_while_the_key_map_editor_is_open() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[joystick_map(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        // The editor takes every key: the press is refused, and nothing reaches the app.
        let (outcome, out) = windows.press_keys(1, &[w()], true, &frame, now);
        assert_eq!(outcome, KeysOutcome::EditorOpen);
        assert!(out.keys.is_empty() && out.input.is_empty());
        assert!(windows.editing(1), "the editor stays open");
        // A window the map does not know shows no task.
        let (outcome, _) = windows.press_keys(2, &[w()], true, &frame, now);
        assert_eq!(outcome, KeysOutcome::NoWindow);
    }

    #[test]
    fn fr44_a_window_of_another_app_keeps_its_own_map() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.window_opened(2, "com.example.other", 8);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        assert!(
            windows
                .key(1, keycode::SPACE, true, Modifiers::default(), &frame, now)
                .0
        );
        assert!(
            !windows
                .key(2, keycode::SPACE, true, Modifiers::default(), &frame, now)
                .0
        );
    }

    #[test]
    fn fr44_saving_with_a_conflict_warns_first() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        let e = keycode::letter('e').unwrap();
        windows.key(1, e, true, ctrl_shift(), &frame, now);
        // A second control takes Space too.
        let menu = windows.editor_menu(1, (100.0, 100.0), &frame).unwrap();
        windows.editor_command(1, &menu, EditorCommand::Add(ControlKind::Hold), &frame, now);
        windows.hud_button(1, HudButton::Capture(0), &frame, now);
        windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        // The first try to save warns and keeps the editor open.
        let (_, out) = windows.key(1, save_key(), true, ctrl(), &frame, now);
        assert_eq!(out.save, None);
        assert!(windows.editing(1));
        let warning = windows
            .scene(1, &frame, now)
            .and_then(|scene| scene.warning);
        assert!(warning.is_some_and(|words| words.contains('2')));
        // The next keeps the map, and the first control takes the key.
        let (_, out) = windows.key(1, save_key(), true, ctrl(), &frame, now);
        let saved = out.save.expect("the map is kept");
        assert_eq!(saved.conflicts(), vec![0, 1]);
        assert_eq!(saved.control_of(Trigger::Key(keycode::SPACE)), Some(0));
        assert!(!windows.editing(1));
    }

    #[test]
    fn fr44_an_app_draws_in_its_own_design_else_the_default_and_a_change_redraws_it() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        assert_eq!(windows.scene(1, &frame, now).unwrap().theme, ThemeId::Sf);
        let out = windows.set_look(&KeyMapLook::default().with_theme(ThemeId::Neon));
        assert!(out.redraw.contains(&1) && out.captions.contains(&1));
        assert_eq!(windows.scene(1, &frame, now).unwrap().theme, ThemeId::Neon);
        // The app's own design wins, and is kept at once.
        let out = windows.pick_theme(1, Some(ThemeId::Arcade), &frame);
        assert_eq!(
            out.save.as_ref().map(|map| map.theme.as_str()),
            Some("arcade")
        );
        assert_eq!(
            windows.scene(1, &frame, now).unwrap().theme,
            ThemeId::Arcade
        );
        // Following the default again.
        let out = windows.pick_theme(1, None, &frame);
        assert_eq!(out.save.as_ref().map(|map| map.theme.as_str()), Some(""));
        assert_eq!(windows.scene(1, &frame, now).unwrap().theme, ThemeId::Neon);
    }

    #[test]
    fn fr44_the_design_selector_lists_the_default_first_with_its_mark() {
        let mut windows = host().with_language(UiLanguage::Korean);
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        windows.set_look(&KeyMapLook::default().with_theme(ThemeId::Neon));
        let now = Instant::now();
        windows.toggle_editor(1, true, &frame, now);
        windows.hud_button(1, HudButton::ThemeMenu, &frame, now);
        let view = windows.scene(1, &frame, now).unwrap().editor.unwrap();
        assert_eq!(view.design, "네온(기본)");
        let menu = view.menu.unwrap();
        assert_eq!(menu.len(), 7);
        assert_eq!(menu[0], (None, "네온(기본)".to_string(), true));
        assert_eq!(menu[1].0, Some(ThemeId::Sf));
    }

    #[test]
    fn fr44_changes_wait_for_save_and_cancel_edits_returns_to_the_opening_map() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        windows.toggle_editor(1, true, &frame, now);
        let out = windows.hud_button(1, HudButton::Add(ControlKind::Joystick), &frame, now);
        assert!(out.save.is_none(), "a change waits for Save");
        // Cancel edits closes the editor and keeps the map it opened with.
        let out = windows.hud_button(1, HudButton::Discard, &frame, now);
        assert!(out.save.is_none());
        assert!(!windows.editing(1));
        assert_eq!(windows.map(GAME).controls.len(), 1);
        // Save keeps what the editor made.
        windows.toggle_editor(1, true, &frame, now);
        windows.hud_button(1, HudButton::Add(ControlKind::Joystick), &frame, now);
        let out = windows.hud_button(1, HudButton::Save, &frame, now);
        let kept = out.save.expect("Save keeps the new joystick");
        assert_eq!(kept.controls.len(), 2);
        assert!(!windows.editing(1));
    }

    #[test]
    fn fr44_a_press_shows_its_effect_for_its_length_and_then_nothing_waits() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        assert!(windows.scene(1, &frame, now).unwrap().presses.is_empty());
        windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, now);
        let scene = windows.scene(1, &frame, now).unwrap();
        assert_eq!(scene.presses.len(), 1);
        assert!(
            windows.animation_due(1).is_some(),
            "the effect draws its frames"
        );
        windows.key(1, keycode::SPACE, false, Modifiers::default(), &frame, now);
        let later = now + Duration::from_secs(2);
        assert!(windows.scene(1, &frame, later).unwrap().presses.is_empty());
        assert_eq!(
            windows.animation_due(1),
            None,
            "nothing is drawn once it ends"
        );

        // With the effects off, a press shows none.
        windows.set_look(&KeyMapLook {
            no_press_effects: true,
            ..KeyMapLook::default()
        });
        windows.key(1, keycode::SPACE, true, Modifiers::default(), &frame, later);
        assert!(windows.scene(1, &frame, later).unwrap().presses.is_empty());
    }

    #[test]
    fn fr44_the_title_bar_help_shows_the_shortcuts_over_the_game() {
        let mut windows = host();
        windows.window_opened(1, GAME, 7);
        windows.set_maps(&[space_tap(true)], &frame);
        let now = Instant::now();
        let caption = windows.caption(1).unwrap();
        assert_eq!(caption.chips[0], "Ctrl+Shift+K");
        assert!(!caption.help);
        windows.caption_click(1, KeyMapCell::Help, &frame, now);
        assert!(windows.caption(1).unwrap().help);
        let help = windows.scene(1, &frame, now).unwrap().help.unwrap();
        assert!(help.1.iter().any(|(_, keys, _)| keys == "Ctrl+Shift+E"));
        windows.caption_click(1, KeyMapCell::Help, &frame, now);
        assert!(windows.scene(1, &frame, now).unwrap().help.is_none());
    }
}
