//! The key map's HUD: how the key hints over a game, the editor and the title bar's key map
//! cells look, as one list of drawing primitives ([`Prim`]) that every host draws as it is.
//!
//! The look is a tactical HUD: 1 pixel lines, monospace labels, corner brackets, and two blues
//! (`#7ea6ff`, `#a9c2ff`) over a near black (`#0b0e15`). It lives here once: Windows draws the
//! list with Direct2D, and Linux and macOS paint it on the CPU
//! ([`crate::key_map_overlay::paint_prims`]), so no host keeps a look of its own that could drift.
//!
//! [`hud`] lays out a [`Scene`] and says where its buttons are ([`HudButton`]), so a host's
//! pointer press is matched against the same rectangles the host drew. Sizes are at 100% and
//! grow with the window's scale.
//!
//! Nothing here names a host operating system API.

use crate::compositor::caption::ClientRect;
use crate::key_map::{
    ControlKind, EditorTab, Mark, Preset, PAD_BUTTONS, PAD_STICK_LEFT, PAD_STICK_NONE,
    PAD_STICK_RIGHT, REPEAT_CHOICES, SENSITIVITY_CHOICES,
};
use crate::key_map_icons::{icon_prims, HudIcon};
use crate::key_map_theme::{
    shape, Body as ThemeBody, Face, Held, Knob, PressLook, Ring, Theme, ThemeId, TitleIcon,
};
use crate::key_map_windows::Scene;
use crate::ui_text::key_map::{HudText, KeyMapText};

/// A color as red, green, blue and alpha, each from 0 to 1, not premultiplied.
pub type Color = (f32, f32, f32, f32);

const fn rgb(hex: u32, alpha: f32) -> Color {
    (
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
        alpha,
    )
}

/// The HUD's colors.
pub mod colors {
    use super::{rgb, Color};

    /// The ground: panels and the title bar's cells sit on it.
    pub const GROUND: Color = rgb(0x0b0e15, 1.0);
    /// A panel over the game.
    pub const PANEL: Color = rgb(0x0b0e15, 0.92);
    /// A control's fill over the game.
    pub const CONTROL: Color = rgb(0x0b0e15, 0.55);
    /// The accent: brackets, a selection, a pressed side.
    pub const ACCENT: Color = rgb(0x7ea6ff, 1.0);
    /// The light accent: labels, a switch that is on.
    pub const ACCENT_LIGHT: Color = rgb(0xa9c2ff, 1.0);
    /// The accent as a line, as a faint line and as a fill.
    pub const ACCENT_LINE: Color = rgb(0x7ea6ff, 0.42);
    pub const ACCENT_DIM: Color = rgb(0x7ea6ff, 0.22);
    pub const ACCENT_FILL: Color = rgb(0x7ea6ff, 0.14);
    /// A pressed joystick side's wedge.
    pub const WEDGE: Color = rgb(0x7ea6ff, 0.55);
    /// A lit control's glow.
    pub const GLOW: Color = rgb(0x7ea6ff, 0.6);
    /// Text, and the quieter text.
    pub const TEXT: Color = rgb(0xe8ebf2, 1.0);
    pub const TEXT_2: Color = rgb(0xa4acbd, 1.0);
    pub const TEXT_3: Color = rgb(0x6d7588, 1.0);
    /// The line between parts of a panel.
    pub const RULE: Color = rgb(0xffffff, 0.14);
    /// A conflict.
    pub const WARN: Color = rgb(0xffb65c, 1.0);
    /// A control that does nothing yet.
    pub const BAD: Color = rgb(0xff6f6f, 1.0);
    /// A switch that is on.
    pub const OK: Color = rgb(0x6fd8b0, 1.0);
    /// A lit control.
    pub const WHITE: Color = (1.0, 1.0, 1.0, 1.0);
    /// The ink on a filled accent.
    pub const INK: Color = rgb(0x0b1020, 1.0);
    /// Over the game while the editor is open.
    pub const DIM: Color = rgb(0x05070c, 0.35);
    /// The editor's grid over the game.
    pub const GRID: Color = rgb(0x7ea6ff, 0.06);
}

/// How text lines up in its rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Center,
    Left,
}

/// One thing to draw. Coordinates are the overlay's (or the title bar's) client pixels; a
/// stroke is centred on its outline.
#[derive(Debug, Clone, PartialEq)]
pub enum Prim {
    /// A rectangle (left, top, right, bottom), filled and outlined as given.
    Rect {
        rect: [f32; 4],
        fill: Option<Color>,
        stroke: Option<(Color, f32)>,
        dashed: bool,
    },
    Circle {
        centre: (f32, f32),
        radius: f32,
        fill: Option<Color>,
        stroke: Option<(Color, f32)>,
        dashed: bool,
    },
    Line {
        from: (f32, f32),
        to: (f32, f32),
        color: Color,
        width: f32,
    },
    /// A filled ring sector around `centre` between `inner` and `outer`, from the angle `start`
    /// (radians, 0 pointing right, growing clockwise on the screen) through `sweep`.
    Wedge {
        centre: (f32, f32),
        inner: f32,
        outer: f32,
        start: f32,
        sweep: f32,
        color: Color,
    },
    Triangle {
        points: [(f32, f32); 3],
        color: Color,
    },
    /// A closed shape through `points` (a hexagon, a slanted or rounded box, a star), filled
    /// and outlined as given.
    Polygon {
        points: Vec<(f32, f32)>,
        fill: Option<Color>,
        stroke: Option<(Color, f32)>,
    },
    /// One of the title bar's icons in `rect`, drawn as the host's own system icon in `color`.
    Icon {
        rect: [f32; 4],
        icon: TitleIcon,
        color: Color,
    },
    /// Text in a monospace face, `px` high, cut at its rectangle.
    Text {
        rect: [f32; 4],
        text: String,
        px: f32,
        bold: bool,
        color: Color,
        align: Align,
    },
}

/// `prim` with every colour's alpha times `opacity`.
fn faded(prim: Prim, opacity: f32) -> Prim {
    if opacity >= 1.0 {
        return prim;
    }
    let fade = |c: Color| (c.0, c.1, c.2, c.3 * opacity);
    let fade_stroke = |s: Option<(Color, f32)>| s.map(|(c, w)| (fade(c), w));
    match prim {
        Prim::Rect {
            rect,
            fill,
            stroke,
            dashed,
        } => Prim::Rect {
            rect,
            fill: fill.map(fade),
            stroke: fade_stroke(stroke),
            dashed,
        },
        Prim::Circle {
            centre,
            radius,
            fill,
            stroke,
            dashed,
        } => Prim::Circle {
            centre,
            radius,
            fill: fill.map(fade),
            stroke: fade_stroke(stroke),
            dashed,
        },
        Prim::Line {
            from,
            to,
            color,
            width,
        } => Prim::Line {
            from,
            to,
            color: fade(color),
            width,
        },
        Prim::Wedge {
            centre,
            inner,
            outer,
            start,
            sweep,
            color,
        } => Prim::Wedge {
            centre,
            inner,
            outer,
            start,
            sweep,
            color: fade(color),
        },
        Prim::Triangle { points, color } => Prim::Triangle {
            points,
            color: fade(color),
        },
        Prim::Polygon {
            points,
            fill,
            stroke,
        } => Prim::Polygon {
            points,
            fill: fill.map(fade),
            stroke: fade_stroke(stroke),
        },
        Prim::Icon { rect, icon, color } => Prim::Icon {
            rect,
            icon,
            color: fade(color),
        },
        Prim::Text {
            rect,
            text,
            px,
            bold,
            color,
            align,
        } => Prim::Text {
            rect,
            text,
            px,
            bold,
            color: fade(color),
            align,
        },
    }
}

/// The HUD's sizes at 100%.
pub mod sizes {
    /// A line.
    pub const LINE: f32 = 1.0;
    /// A corner bracket's line and arm.
    pub const BRACKET: f32 = 2.0;
    pub const BRACKET_ARM: f32 = 8.0;
    /// The smallest half side of a control's mark.
    pub const MARK_MIN: f32 = crate::key_map::MARK_HALF_MIN;
    /// A key's label, and a kind's or detail's below it.
    pub const KEY_TEXT: f32 = 13.0;
    pub const SMALL_TEXT: f32 = 10.0;
    /// The editor's panels.
    pub const MARGIN: f32 = 10.0;
    pub const BAR_HEIGHT: f32 = 30.0;
    pub const PANEL_WIDTH: f32 = 180.0;
    /// The property panel's least and most width: it is as wide as its buttons' words need.
    pub const PROPERTIES_WIDTH: f32 = 230.0;
    pub const PROPERTIES_MAX: f32 = 300.0;
    pub const ROW: f32 = 24.0;
    pub const PANEL_TEXT: f32 = 12.0;
    /// The room inside a panel at its sides, which its title, words and buttons all start at,
    /// and above and below its title.
    pub const PANEL_PAD: f32 = 10.0;
    pub const HEAD_PAD: f32 = 7.0;
    /// The words over a panel's buttons, the room between them and the buttons, between
    /// buttons, and between one such group and the next.
    pub const LABEL_TEXT: f32 = 11.0;
    pub const LABEL_GAP: f32 = 4.0;
    pub const BUTTON_GAP: f32 = 5.0;
    pub const GROUP_GAP: f32 = 9.0;
    /// The room inside a button at its sides.
    pub const BUTTON_PAD: f32 = 6.0;
    /// A row of the editor's header, an icon in it, and a row of the palette.
    pub const HEADER_ROW: f32 = 24.0;
    pub const ICON: f32 = 13.0;
    pub const PALETTE_ROW: f32 = 23.0;
    /// The palette's group words, and its least and most width.
    pub const GROUP_TEXT: f32 = 10.0;
    pub const PALETTE_MIN: f32 = 150.0;
    pub const PALETTE_MAX: f32 = 240.0;
    /// A note across the middle.
    pub const NOTE_WIDTH: f32 = 560.0;
    pub const NOTE_HEIGHT: f32 = 40.0;
    /// The title bar's key map cells.
    pub const CELL_HEIGHT: u32 = 24;
    pub const SWITCH_WIDTH: u32 = 64;
    pub const TOGGLE_WIDTH: u32 = 30;
    pub const PROFILE_MIN: u32 = 56;
    pub const PROFILE_MAX: u32 = 160;
    pub const CELL_GAP: u32 = 6;
    pub const CELL_TEXT: f32 = 11.0;
    /// The room a window's name keeps before the key map cells, at the least.
    pub const NAME_ROOM: u32 = 96;
}

/// How high a line of text `px` high is laid out, as a share of `px`: the monospace face's
/// line, with room for the fallback face that draws Hangul and kana, which is taller.
pub const LINE_HEIGHT: f32 = 1.45;

/// Whether `c` takes a whole em in a monospace face (Hangul, kana, CJK, full width forms);
/// the others take about 0.6 of one.
fn wide(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
    )
}

/// How wide `words` is at `px`, in the HUD's monospace face.
pub fn text_width(words: &str, px: f32) -> f32 {
    words
        .chars()
        .map(|c| match c {
            '\u{2060}' => 0.0,
            c if wide(c) => px,
            _ => px * 0.6,
        })
        .sum()
}

/// How many lines `words` takes at `px` in a line `width` wide, broken at spaces only, as
/// [`kept_words`] keeps a Korean word whole; a word wider than a line alone is broken where
/// it must be.
pub fn line_count(words: &str, px: f32, width: f32) -> usize {
    let width = width.max(px);
    let space = px * 0.6;
    let mut lines = 0;
    for paragraph in words.split('\n') {
        let mut line = 0.0f32;
        lines += 1;
        for word in paragraph.split(' ').filter(|word| !word.is_empty()) {
            let w = text_width(word, px);
            if line > 0.0 && line + space + w <= width {
                line += space + w;
                continue;
            }
            if line > 0.0 {
                lines += 1;
            }
            // A word longer than the line runs over as many lines as it fills.
            let extra = ((w / width).ceil() as usize).max(1) - 1;
            lines += extra;
            line = w - extra as f32 * width;
        }
    }
    lines.max(1)
}

/// The height `words` needs at `px` in a line `width` wide.
pub fn text_height(words: &str, px: f32, width: f32) -> f32 {
    line_count(words, px, width) as f32 * px * LINE_HEIGHT
}

/// How the host's painter lays out text, so the HUD sizes every box to what is drawn in it.
/// The HUD decides where boxes go and how they grow; the painter only says how much room its
/// own face, at its own wrapping, gives the words. The words are given as they are drawn
/// ([`kept_words`] applied).
pub trait TextMeasure: std::fmt::Debug {
    /// How wide `words` is on one line, at `px`.
    fn width(&self, words: &str, px: f32, bold: bool) -> f32;
    /// How high `words` is when wrapped in a line `width` wide, at `px`.
    fn height(&self, words: &str, px: f32, bold: bool, width: f32) -> f32;
    /// The face the next texts are measured in: the design's of the HUD being laid out. A
    /// measure of one face keeps it.
    fn use_face(&self, _face: Face) {}
    /// How wide `words` is on one line in the face the host writes its title bar in, at `px`;
    /// `None` when it does not measure that face.
    fn title_width(&self, _words: &str, _px: f32, _bold: bool) -> Option<f32> {
        None
    }
}

/// A measure from the HUD's monospace face by rule ([`text_width`], [`text_height`]), for a
/// painter that does not measure its text itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct MonospaceEstimate;

impl TextMeasure for MonospaceEstimate {
    fn width(&self, words: &str, px: f32, _bold: bool) -> f32 {
        text_width(words, px)
    }

    fn height(&self, words: &str, px: f32, _bold: bool, width: f32) -> f32 {
        text_height(words, px, width)
    }
}

/// How wide `words` is when drawn by `measure`.
fn drawn_width(measure: &dyn TextMeasure, words: &str, px: f32, bold: bool) -> f32 {
    measure.width(&kept_words(words), px, bold)
}

/// How high `words` is when drawn by `measure` in a line `width` wide.
fn drawn_height(measure: &dyn TextMeasure, words: &str, px: f32, bold: bool, width: f32) -> f32 {
    measure.height(&kept_words(words), px, bold, width.max(1.0))
}

/// `words` with a word joiner (U+2060) between the characters of each word that holds
/// Hangul, so a painter that wraps breaks a Korean line only at its spaces, as an English one,
/// and never inside a word. The joiner takes no room.
pub fn kept_words(words: &str) -> String {
    let hangul = |c: char| matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7A3);
    let mut out = String::with_capacity(words.len());
    let mut previous: Option<char> = None;
    for c in words.chars() {
        if let Some(before) = previous {
            if !before.is_whitespace()
                && !c.is_whitespace()
                && before != '\u{2060}'
                && c != '\u{2060}'
                && (hangul(before) || hangul(c))
            {
                out.push('\u{2060}');
            }
        }
        out.push(c);
        previous = Some(c);
    }
    out
}

/// A part of the editor the user can fold away: the palette and the property panel fold to
/// their title, and the help along the bottom to a small button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FoldPanel {
    Palette,
    Properties,
    Help,
    /// Every panel but the bar, and the help.
    All,
}

/// Which parts of the editor are folded. The host keeps it while it runs, so a part the user
/// folded stays folded as the editor closes and opens again, in every window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Folded {
    pub palette: bool,
    pub properties: bool,
    pub help: bool,
    pub all: bool,
}

impl Folded {
    /// Whether `part` is folded.
    pub fn of(&self, part: FoldPanel) -> bool {
        match part {
            FoldPanel::Palette => self.palette,
            FoldPanel::Properties => self.properties,
            FoldPanel::Help => self.help,
            FoldPanel::All => self.all,
        }
    }

    /// These folds with `part` folded or unfolded the other way.
    pub fn toggled(mut self, part: FoldPanel) -> Folded {
        match part {
            FoldPanel::Palette => self.palette = !self.palette,
            FoldPanel::Properties => self.properties = !self.properties,
            FoldPanel::Help => self.help = !self.help,
            FoldPanel::All => self.all = !self.all,
        }
        self
    }
}

/// How far the panels taller than the overlay are scrolled, in pixels from their top. The
/// layout keeps each within what its panel can scroll.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Scroll {
    pub palette: f32,
    pub properties: f32,
}

impl Scroll {
    /// How far `part` is scrolled.
    pub fn of(&self, part: FoldPanel) -> f32 {
        match part {
            FoldPanel::Palette => self.palette,
            FoldPanel::Properties => self.properties,
            FoldPanel::Help | FoldPanel::All => 0.0,
        }
    }

    /// This scroll with `part` scrolled to `to`.
    pub fn with(mut self, part: FoldPanel, to: f32) -> Scroll {
        match part {
            FoldPanel::Palette => self.palette = to,
            FoldPanel::Properties => self.properties = to,
            FoldPanel::Help | FoldPanel::All => {}
        }
        self
    }
}

/// The body of a panel below its title: `content` pixels of rows from `top`, shown down to
/// the overlay's `limit` at most, and scrolled when they do not fit.
#[derive(Debug, Clone, Copy)]
struct Body {
    top: f32,
    bottom: f32,
    offset: f32,
    reach: f32,
}

impl Body {
    fn new(top: f32, content: f32, limit: f32, asked: f32) -> Body {
        let bottom = (top + content).min(limit).max(top);
        let reach = (top + content - bottom).max(0.0);
        let offset = if asked.is_finite() {
            asked.clamp(0.0, reach)
        } else {
            0.0
        };
        Body {
            top,
            bottom,
            offset,
            reach,
        }
    }

    /// Where a row laid out at `y`, `height` high, shows: `None` when it is scrolled out of the
    /// body, even partly, so no row is drawn over the panel's frame.
    fn place(&self, y: f32, height: f32) -> Option<f32> {
        let at = y - self.offset;
        (at >= self.top - 0.5 && at + height <= self.bottom + 0.5).then_some(at)
    }

    /// Tells the HUD the body scrolls, when it does, and draws where it is scrolled to along
    /// the panel's right side.
    fn scrolls(&self, hud: &mut Hud, part: FoldPanel, panel: [f32; 4], scale: f32) {
        let t = hud.theme.theme();
        if self.reach <= 0.0 {
            return;
        }
        let rect = [panel[0], self.top, panel[2], self.bottom];
        hud.scrolls.push((part, rect, self.reach));
        let shown = self.bottom - self.top;
        let track = shown.max(1.0);
        let thumb = (track * shown / (shown + self.reach)).max(8.0 * scale);
        let at = self.top + (track - thumb) * self.offset / self.reach;
        hud.prims.push(Prim::Rect {
            rect: [
                panel[2] - 4.0 * scale,
                at,
                panel[2] - 2.0 * scale,
                at + thumb,
            ],
            fill: Some(t.palette.accent),
            stroke: None,
            dashed: false,
        });
    }
}

/// What a press on the editor's panels does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HudButton {
    /// Folds the part away, or unfolds it.
    Fold(FoldPanel),
    /// The profile chip: the next profile becomes current.
    NextProfile,
    /// Opens or closes the list of the app's profiles.
    ProfileList,
    /// Opens or closes the profiles' menu: new profiles from the presets.
    ProfileMenu,
    /// Makes the app's profile at this place of its list current.
    PickProfile(usize),
    Undo,
    Redo,
    Tab(EditorTab),
    Save,
    Discard,
    /// Adds a control of the kind in the middle of the game.
    Add(ControlKind),
    /// Adds a profile from the preset and makes it current.
    NewProfile(Preset),
    /// Takes every key and button from the selected control.
    ClearKeys,
    Delete,
    /// A key cell of the selected control: it waits for a key, or stops waiting.
    Capture(usize),
    /// How the selected control works.
    Mode(u32),
    /// Makes the selected control larger (above 0) or smaller by a tenth for each step.
    Resize(i32),
    /// Starts or stops typing the selected control's name.
    Name,
    /// Turns the selected control into the next kind (above 0) or the one before.
    Kind(i32),
    /// Makes the selected control more (above 0) or less opaque by a tenth for each step.
    Opacity(i32),
    /// Shows or hides the selected control's hint while playing.
    Hint,
    /// A copy of the selected control.
    Duplicate,
    /// Stops editing the selected control.
    Done,
    Interval(u32),
    Sensitivity(u32),
    /// Gives the selected control the controller button, or takes it away.
    PadButton(u32),
    Stick(u32),
    /// The next key pressed becomes a key step of the selected macro.
    RecordKeyStep,
    AddTapStep,
    RemoveStep,
    /// Changes the last step's delay by the milliseconds.
    Delay(i32),
    /// Opens or closes the design selector's list.
    ThemeMenu,
    /// Gives the app the design, or makes it follow the default (`None`).
    PickTheme(Option<ThemeId>),
    /// Reads a profile from a file the user picks.
    Import,
    /// Writes the current profile to a file the user picks.
    Export,
    /// Takes every control off the current profile.
    Reset,
}

/// A laid out HUD: what to draw, in order, and where its buttons are.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hud {
    /// The design it is drawn in; its face is the one the host writes every text in.
    pub theme: ThemeId,
    pub prims: Vec<Prim>,
    pub buttons: Vec<(HudButton, [f32; 4])>,
    /// The editor's panels: a press there never reaches the controls under them.
    pub panels: Vec<[f32; 4]>,
    /// The panels whose body scrolls, where the body shows and how far it can scroll, in
    /// pixels.
    pub scrolls: Vec<(FoldPanel, [f32; 4], f32)>,
    /// The caret of the control's name being typed, where the input method's candidate list
    /// goes beside it.
    pub caret: Option<[f32; 4]>,
}

impl Hud {
    /// The button at `point`, if any; the last drawn first.
    pub fn at(&self, (x, y): (f32, f32)) -> Option<HudButton> {
        self.buttons
            .iter()
            .rev()
            .find(|(_, r)| x >= r[0] && x < r[2] && y >= r[1] && y < r[3])
            .map(|(button, _)| *button)
    }

    /// Where button `id` is drawn, if it is.
    pub fn at_button(&self, id: HudButton) -> Option<[f32; 4]> {
        self.buttons
            .iter()
            .find(|(button, _)| *button == id)
            .map(|(_, rect)| *rect)
    }

    /// Whether `point` is on one of the editor's panels, where a press never reaches the
    /// controls below.
    pub fn on_panel(&self, (x, y): (f32, f32)) -> bool {
        self.panels
            .iter()
            .any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3])
    }
}

/// The two corner brackets of `rect`, top left and bottom right, as the approved HUD draws
/// them: just outside the rectangle.
pub fn brackets(rect: [f32; 4], color: Color, scale: f32) -> Vec<Prim> {
    let width = sizes::BRACKET * scale;
    let arm = (sizes::BRACKET_ARM * scale)
        .min((rect[2] - rect[0]) / 2.0)
        .min((rect[3] - rect[1]) / 2.0)
        .max(width);
    let out = width;
    let (l, t, r, b) = (rect[0] - out, rect[1] - out, rect[2] + out, rect[3] + out);
    let line = |from: (f32, f32), to: (f32, f32)| Prim::Line {
        from,
        to,
        color,
        width,
    };
    vec![
        line((l, t), (l + arm, t)),
        line((l, t), (l, t + arm)),
        line((r, b), (r - arm, b)),
        line((r, b), (r, b - arm)),
    ]
}

fn text(rect: [f32; 4], words: &str, px: f32, bold: bool, color: Color, align: Align) -> Prim {
    Prim::Text {
        rect,
        text: kept_words(words),
        px,
        bold,
        color,
        align,
    }
}

fn kind_word(text: &KeyMapText, hud: &HudText, kind: ControlKind) -> String {
    crate::key_map_windows::kind_label(text, hud, kind).to_uppercase()
}

/// A filled and outlined shape: a rectangle's outline in `theme`'s body for a square control,
/// or a circle for a round one.
fn body_prims(
    t: &Theme,
    kind: ControlKind,
    rect: [f32; 4],
    fill: Color,
    outline: (Color, f32),
    scale: f32,
) -> Vec<Prim> {
    let mut out = Vec::new();
    let centre = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
    let half = (rect[2] - rect[0]) / 2.0;
    let shade = t.palette.body_shade;
    if t.round(kind) {
        if shade.3 > 0.0 {
            out.push(Prim::Circle {
                centre: (centre.0, centre.1 + 4.0 * scale),
                radius: half,
                fill: Some(shade),
                stroke: None,
                dashed: false,
            });
        }
        out.push(Prim::Circle {
            centre,
            radius: half,
            fill: Some(fill),
            stroke: Some(outline),
            dashed: false,
        });
        if t.body == ThemeBody::Glass {
            out.push(Prim::Wedge {
                centre,
                inner: 0.0,
                outer: half * 0.94,
                start: std::f32::consts::PI,
                sweep: std::f32::consts::PI,
                color: (1.0, 1.0, 1.0, 0.06),
            });
        }
        return out;
    }
    let outline_of = |points: Vec<(f32, f32)>, fill: Option<Color>, stroke| Prim::Polygon {
        points,
        fill,
        stroke,
    };
    match t.body {
        ThemeBody::Box => {
            out.push(Prim::Rect {
                rect,
                fill: Some(fill),
                stroke: Some(outline),
                dashed: false,
            });
        }
        ThemeBody::Hex => {
            let shaded = [
                rect[0],
                rect[1] + 1.5 * scale,
                rect[2],
                rect[3] + 1.5 * scale,
            ];
            out.push(outline_of(shape::hexagon(shaded), Some(shade), None));
            out.push(outline_of(
                shape::hexagon(rect),
                Some(fill),
                Some((rgb(0x222222, 1.0), 1.5 * scale)),
            ));
            if outline.0 != t.palette.accent_line {
                // A selected, lit or troubled control says so with its line.
                out.push(outline_of(shape::hexagon(rect), None, Some(outline)));
            }
        }
        ThemeBody::Esports => {
            let points = shape::skewed(
                shape::rounded(rect, t.radii.button * 2.0 * scale),
                rect,
                t.skew,
            );
            out.push(outline_of(points, Some(fill), Some(outline)));
        }
        ThemeBody::Bubble => {
            let shaded = [
                rect[0],
                rect[1] + 5.0 * scale,
                rect[2],
                rect[3] + 5.0 * scale,
            ];
            let radius = t.radii.button * 1.6 * scale;
            out.push(outline_of(
                shape::rounded(shaded, radius),
                Some(shade),
                None,
            ));
            out.push(outline_of(
                shape::rounded(rect, radius),
                Some(fill),
                (outline.0 != t.palette.accent_line).then_some(outline),
            ));
        }
        ThemeBody::Glass => {
            let radius = t.radii.button * scale;
            out.push(outline_of(
                shape::rounded(rect, radius),
                Some(fill),
                Some(outline),
            ));
            let top = [rect[0] + 1.0, rect[1] + 1.0, rect[2] - 1.0, centre.1];
            out.push(outline_of(
                shape::rounded(top, radius),
                Some((1.0, 1.0, 1.0, 0.05)),
                None,
            ));
        }
    }
    out
}

/// `rect` grown or shrunk about its centre by (`sx`, `sy`).
fn scaled(rect: [f32; 4], (sx, sy): (f32, f32)) -> [f32; 4] {
    let (cx, cy) = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
    let (hw, hh) = (
        (rect[2] - rect[0]) / 2.0 * sx,
        (rect[3] - rect[1]) / 2.0 * sy,
    );
    [cx - hw, cy - hh, cx + hw, cy + hh]
}

/// A control's mark over the game, at `scale`, in design `t`. `press` is what the design's
/// press effects make of it now, while they run.
#[allow(clippy::too_many_arguments)]
pub fn mark_prims(
    mark: &Mark,
    editing: bool,
    scale: f32,
    text_of: &KeyMapText,
    hud: &HudText,
    measure: &dyn TextMeasure,
    t: &Theme,
    press: Option<&PressLook>,
) -> Vec<Prim> {
    let mut out = Vec::new();
    let p = &t.palette;
    let line = sizes::LINE * scale;
    let lit = mark.lit && !editing;
    let outline = if editing && mark.conflict {
        p.warn
    } else if lit {
        p.lit
    } else if !mark.assigned {
        p.bad
    } else if mark.selected {
        p.accent
    } else {
        p.accent_line
    };
    let bracket = if lit { p.lit } else { p.accent };
    let (cx, cy) = mark.centre;
    // What holding and pressing do to the control's size: the held look first, then the
    // press effect's own motion on top.
    let mut grow = (1.0, 1.0);
    let mut fill_now = None;
    let mut glow = 0.0f32;
    if lit {
        match t.held {
            Held::Fill => fill_now = Some(p.pressed),
            Held::Depth => {
                grow = (0.94, 0.94);
                fill_now = Some(p.pressed);
            }
            Held::Glow => glow = 0.6,
            Held::Squash => grow = (1.08, 0.9),
        }
    }
    if let Some(press) = press {
        grow = (grow.0 * press.scale.0, grow.1 * press.scale.1);
        if press.flash {
            fill_now = Some(p.pressed);
        }
        glow = glow.max(press.glow);
    }
    if let (ControlKind::Swipe, Some(end)) = (mark.kind, mark.swipe_end) {
        out.push(Prim::Line {
            from: mark.centre,
            to: end,
            color: p.accent_line,
            width: line,
        });
        let (dx, dy) = (end.0 - cx, end.1 - cy);
        let length = (dx * dx + dy * dy).sqrt().max(1.0);
        let (ux, uy) = (dx / length, dy / length);
        let head = 7.0 * scale;
        out.push(Prim::Triangle {
            points: [
                end,
                (
                    end.0 - ux * head - uy * head * 0.6,
                    end.1 - uy * head + ux * head * 0.6,
                ),
                (
                    end.0 - ux * head + uy * head * 0.6,
                    end.1 - uy * head - ux * head * 0.6,
                ),
            ],
            color: p.accent_light,
        });
    }
    match mark.kind {
        ControlKind::Joystick => {
            let joy = &t.joy;
            let radius = mark.radius * (grow.0 + grow.1) / 2.0;
            let unit = radius / 50.0;
            if glow > 0.0 {
                out.push(Prim::Circle {
                    centre: mark.centre,
                    radius: radius + 3.0 * scale,
                    fill: None,
                    stroke: Some(((p.glow.0, p.glow.1, p.glow.2, p.glow.3 * glow), 6.0 * scale)),
                    dashed: false,
                });
            }
            if p.body_shade.3 > 0.0 && t.body == ThemeBody::Bubble {
                out.push(Prim::Circle {
                    centre: (cx, cy + 4.0 * scale),
                    radius,
                    fill: Some(p.body_shade),
                    stroke: None,
                    dashed: false,
                });
            }
            out.push(Prim::Circle {
                centre: mark.centre,
                radius,
                fill: Some(fill_now.unwrap_or(p.joy_fill)),
                stroke: Some((outline, if mark.selected { 2.0 * line } else { line })),
                dashed: false,
            });
            match joy.ring {
                Ring::None => {}
                Ring::Dash | Ring::Dot => out.push(Prim::Circle {
                    centre: mark.centre,
                    radius: 44.0 * unit,
                    fill: None,
                    stroke: Some((p.joy_ring, (joy.ring_width * unit).max(line))),
                    dashed: true,
                }),
            }
            // Up, left, down, right: the angles they point to, clockwise from the right.
            let angles = [
                -std::f32::consts::FRAC_PI_2,
                std::f32::consts::PI,
                std::f32::consts::FRAC_PI_2,
                0.0,
            ];
            let knob_r = joy.knob_radius * unit;
            for (side, angle) in angles.iter().enumerate() {
                let pressed = mark.pressed_sides[side] && !editing;
                if pressed && joy.wedge {
                    out.push(Prim::Wedge {
                        centre: mark.centre,
                        inner: knob_r + 3.0 * unit,
                        outer: 47.0 * unit,
                        start: angle - std::f32::consts::FRAC_PI_4,
                        sweep: std::f32::consts::FRAC_PI_2,
                        color: p.wedge,
                    });
                }
                let (ux, uy) = (angle.cos(), angle.sin());
                if joy.arrows {
                    let tip = (cx + ux * radius * 0.94, cy + uy * radius * 0.94);
                    let base = radius * 0.84;
                    let half = radius * 0.07;
                    out.push(Prim::Triangle {
                        points: [
                            tip,
                            (cx + ux * base - uy * half, cy + uy * base + ux * half),
                            (cx + ux * base + uy * half, cy + uy * base - ux * half),
                        ],
                        color: if pressed { p.lit } else { p.joy_arrow },
                    });
                }
                if let Some(letter) = mark.sides.get(side) {
                    let at = (
                        cx + ux * joy.letter_radius * unit,
                        cy + uy * joy.letter_radius * unit,
                    );
                    let px = (joy.letter_px * unit * 2.0).clamp(10.0 * scale, 16.0 * scale);
                    let rect = [at.0 - px * 1.5, at.1 - px, at.0 + px * 1.5, at.1 + px];
                    if p.joy_letter_stroke.3 > 0.0 {
                        for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                            out.push(text(
                                [rect[0] + dx, rect[1] + dy, rect[2] + dx, rect[3] + dy],
                                letter,
                                px,
                                true,
                                p.joy_letter_stroke,
                                Align::Center,
                            ));
                        }
                    }
                    out.push(text(
                        rect,
                        letter,
                        px,
                        pressed || t.key_bold,
                        if pressed { p.lit } else { p.joy_letter },
                        Align::Center,
                    ));
                }
            }
            let knob = (cx + mark.knob.0 * radius, cy + mark.knob.1 * radius);
            if joy.shaft {
                out.push(Prim::Line {
                    from: mark.centre,
                    to: (
                        cx + mark.knob.0 * radius * 0.55,
                        cy + mark.knob.1 * radius * 0.55,
                    ),
                    color: p.joy_shaft,
                    width: knob_r * 0.55,
                });
            }
            let knob_line = if lit { p.lit } else { p.accent };
            match joy.knob {
                Knob::Flat => out.push(Prim::Circle {
                    centre: knob,
                    radius: knob_r,
                    fill: Some(p.accent_fill),
                    stroke: Some((knob_line, line)),
                    dashed: false,
                }),
                Knob::Hollow => out.push(Prim::Circle {
                    centre: knob,
                    radius: knob_r,
                    fill: Some(p.joy_fill),
                    stroke: Some((p.joy_ring, 2.0 * scale)),
                    dashed: false,
                }),
                Knob::Soft => {
                    out.push(Prim::Circle {
                        centre: (knob.0, knob.1 + 3.0 * scale),
                        radius: knob_r,
                        fill: Some(p.body_shade),
                        stroke: None,
                        dashed: false,
                    });
                    out.push(Prim::Circle {
                        centre: knob,
                        radius: knob_r,
                        fill: Some(p.ink),
                        stroke: Some((p.accent_line, line)),
                        dashed: false,
                    });
                }
                Knob::Glass => {
                    out.push(Prim::Circle {
                        centre: knob,
                        radius: knob_r,
                        fill: Some((1.0, 1.0, 1.0, 0.35)),
                        stroke: Some(((1.0, 1.0, 1.0, 0.5), line)),
                        dashed: false,
                    });
                    out.push(Prim::Circle {
                        centre: (knob.0 - knob_r * 0.25, knob.1 - knob_r * 0.3),
                        radius: knob_r * 0.45,
                        fill: Some((1.0, 1.0, 1.0, 0.3)),
                        stroke: None,
                        dashed: false,
                    });
                }
            }
            if mark.sides.is_empty() {
                // A joystick a stick works shows the stick on its knob.
                let px = sizes::SMALL_TEXT * scale;
                out.push(text(
                    [knob.0 - radius, knob.1 - px, knob.0 + radius, knob.1 + px],
                    &mark.detail,
                    px,
                    false,
                    p.accent_light,
                    Align::Center,
                ));
            }
            // The caption under the ring: the kind and how it works, on its own backing.
            if !mark.mode.is_empty() {
                let small = sizes::SMALL_TEXT * scale;
                let under = format!(
                    "{} \u{b7} {}",
                    if mark.name.is_empty() {
                        kind_word(text_of, hud, ControlKind::Joystick)
                    } else {
                        mark.name.clone()
                    },
                    mark.mode
                );
                let below = cy + radius + 4.0 * scale;
                let backing = drawn_width(measure, &under, small, t.caption_bold) + 8.0 * scale;
                let caption = [
                    cx - backing / 2.0,
                    below,
                    cx + backing / 2.0,
                    below + small * LINE_HEIGHT,
                ];
                out.push(Prim::Polygon {
                    points: shape::rounded(caption, t.radii.caption * scale),
                    fill: Some(p.caption_bg),
                    stroke: None,
                });
                out.push(text(
                    caption,
                    &under,
                    small,
                    t.caption_bold,
                    p.caption_text,
                    Align::Center,
                ));
            }
        }
        ControlKind::MouseView | ControlKind::Fire => {
            if let (ControlKind::Fire, Some(fire)) = (mark.kind, mark.swipe_end) {
                // The fire button, with its glyph, where the fire key presses.
                let r = 18.0 * scale;
                out.push(Prim::Circle {
                    centre: fire,
                    radius: r,
                    fill: Some(if mark.lit { p.pressed } else { p.control }),
                    stroke: Some((if mark.lit { p.lit } else { outline }, line)),
                    dashed: false,
                });
                out.push(text(
                    [fire.0 - r, fire.1 - r, fire.0 + r, fire.1 + r],
                    "\u{2295}",
                    sizes::KEY_TEXT * 1.4 * scale,
                    true,
                    p.key_text,
                    Align::Center,
                ));
            }
            out.push(Prim::Circle {
                centre: mark.centre,
                radius: mark.radius,
                // A view covers a large part of the game, so it never hides what is under it,
                // in the editor either.
                fill: Some(p.view_fill),
                stroke: Some((outline, if mark.selected { 2.0 * line } else { line })),
                dashed: true,
            });
            let arm = (mark.radius * 0.12).max(8.0 * scale);
            for (from, to) in [
                ((cx - arm, cy), (cx - arm * 0.35, cy)),
                ((cx + arm * 0.35, cy), (cx + arm, cy)),
                ((cx, cy - arm), (cx, cy - arm * 0.35)),
                ((cx, cy + arm * 0.35), (cx, cy + arm)),
            ] {
                out.push(Prim::Line {
                    from,
                    to,
                    color: p.accent,
                    width: line,
                });
            }
            let px = sizes::KEY_TEXT * scale;
            out.push(text(
                [
                    cx - mark.radius,
                    cy + arm + 2.0,
                    cx + mark.radius,
                    cy + arm + 2.0 + px * LINE_HEIGHT,
                ],
                &mark.label,
                px,
                true,
                p.text,
                Align::Center,
            ));
            let small = sizes::SMALL_TEXT * scale;
            out.push(text(
                [
                    cx - mark.radius,
                    cy + arm + 2.0 + px * LINE_HEIGHT,
                    cx + mark.radius,
                    cy + arm + 2.0 + px * LINE_HEIGHT + small * LINE_HEIGHT,
                ],
                &if !mark.name.is_empty() {
                    mark.name.clone()
                } else if mark.detail.is_empty() {
                    kind_word(text_of, hud, mark.kind)
                } else {
                    format!(
                        "{} \u{b7} {}",
                        kind_word(text_of, hud, mark.kind),
                        mark.detail
                    )
                },
                small,
                t.caption_bold,
                p.accent_light,
                Align::Center,
            ));
        }
        kind => {
            // A skill's reach and a skill wheel's options lie around its button.
            let reaches = matches!(kind, ControlKind::Skill | ControlKind::Wheel);
            if reaches {
                out.push(Prim::Circle {
                    centre: mark.centre,
                    radius: mark.radius,
                    fill: None,
                    stroke: Some((p.accent_dim, line)),
                    dashed: true,
                });
            }
            if kind == ControlKind::Wheel && (mark.wheel_open || editing) {
                for (slot, (ux, uy)) in [(0.0, -1.0), (-1.0, 0.0), (0.0, 1.0), (1.0, 0.0)]
                    .into_iter()
                    .enumerate()
                {
                    let picked = mark.wheel_pick == Some(slot) && mark.wheel_open;
                    out.push(Prim::Circle {
                        centre: (cx + ux * mark.radius, cy + uy * mark.radius),
                        radius: 12.0 * scale,
                        fill: Some(if picked { p.pressed } else { p.control }),
                        stroke: Some((if picked { p.lit } else { outline }, line)),
                        dashed: false,
                    });
                }
            }
            let half = if reaches {
                mark.radius * 0.35
            } else {
                mark.radius
            }
            .max(sizes::MARK_MIN * scale);
            let rest = [cx - half, cy - half, cx + half, cy + half];
            let rect = scaled(rest, grow);
            // A design whose held look is a glow (or a press effect that glows) rings the
            // control; one that fills it shows the pressed fill and the lit outline alone.
            if glow > 0.0 {
                let strength = glow;
                let g = (p.glow.0, p.glow.1, p.glow.2, p.glow.3 * strength.min(1.0));
                let ring = [rect[0] - 2.0, rect[1] - 2.0, rect[2] + 2.0, rect[3] + 2.0];
                out.push(if t.round(kind) {
                    Prim::Circle {
                        centre: mark.centre,
                        radius: (ring[2] - ring[0]) / 2.0,
                        fill: None,
                        stroke: Some((g, 4.0 * scale)),
                        dashed: false,
                    }
                } else {
                    Prim::Polygon {
                        points: shape::skewed(
                            shape::rounded(ring, t.radii.button * scale),
                            ring,
                            t.skew,
                        ),
                        fill: None,
                        stroke: Some((g, 4.0 * scale)),
                    }
                });
            }
            let fill = fill_now.unwrap_or(if kind == ControlKind::Macro {
                p.accent_fill
            } else {
                p.control
            });
            out.extend(body_prims(
                t,
                kind,
                rect,
                fill,
                (outline, if mark.selected { 2.0 * line } else { line }),
                scale,
            ));
            if kind == ControlKind::Hold {
                // A hold's double line.
                let inset = 3.0 * scale;
                let inner = [
                    rect[0] + inset,
                    rect[1] + inset,
                    rect[2] - inset,
                    rect[3] - inset,
                ];
                out.push(if t.round(kind) {
                    Prim::Circle {
                        centre: mark.centre,
                        radius: (inner[2] - inner[0]) / 2.0,
                        fill: None,
                        stroke: Some((outline, line)),
                        dashed: false,
                    }
                } else if t.body == ThemeBody::Hex {
                    Prim::Polygon {
                        points: shape::hexagon(scaled(rect, (0.72, 0.72))),
                        fill: None,
                        stroke: Some((p.ink, 1.5 * scale)),
                    }
                } else {
                    Prim::Polygon {
                        points: shape::skewed(
                            shape::rounded(inner, (t.radii.button * scale - inset).max(0.0)),
                            inner,
                            t.skew,
                        ),
                        fill: None,
                        stroke: Some((outline, line)),
                    }
                });
            }
            if t.body == ThemeBody::Box && !t.round(kind) {
                out.extend(brackets(rect, bracket, scale));
            }
            let px = (half * 0.55).clamp(10.0 * scale, sizes::KEY_TEXT * 1.5 * scale);
            let small = sizes::SMALL_TEXT * scale;
            out.push(text(
                [
                    rect[0],
                    cy - px * (LINE_HEIGHT - 0.5),
                    rect[2],
                    cy + px * 0.5,
                ],
                &mark.label,
                px,
                t.key_bold,
                if lit && t.body != ThemeBody::Hex {
                    p.lit
                } else {
                    p.key_text
                },
                Align::Center,
            ));
            let under = if !mark.name.is_empty() {
                mark.name.clone()
            } else if mark.detail.is_empty() {
                kind_word(text_of, hud, kind)
            } else {
                format!("{} \u{b7} {}", kind_word(text_of, hud, kind), mark.detail)
            };
            // The caption sits below the control, on its own backing.
            let below = rest[3] + 3.0 * scale;
            let backing = (drawn_width(measure, &under, small, t.caption_bold) + 8.0 * scale)
                .min(rest[2] - rest[0] + 2.0 * half);
            let caption = [
                cx - backing / 2.0,
                below,
                cx + backing / 2.0,
                below + small * LINE_HEIGHT,
            ];
            out.push(Prim::Polygon {
                points: shape::rounded(caption, t.radii.caption * scale),
                fill: Some(p.caption_bg),
                stroke: None,
            });
            out.push(text(
                [rest[0] - half, caption[1], rest[2] + half, caption[3]],
                &under,
                small,
                t.caption_bold,
                p.caption_text,
                Align::Center,
            ));
            if editing && mark.conflict {
                let side = 12.0 * scale;
                let badge = [
                    rect[2] - side / 2.0,
                    rect[1] - side / 2.0,
                    rect[2] + side / 2.0,
                    rect[1] + side / 2.0,
                ];
                out.push(Prim::Polygon {
                    points: shape::rounded(badge, t.radii.badge * scale),
                    fill: Some(p.warn),
                    stroke: None,
                });
                out.push(text(
                    badge,
                    "!",
                    side * 0.8,
                    true,
                    rgb(0x2a1800, 1.0),
                    Align::Center,
                ));
            }
            if editing && mark.selected {
                // The handle that resizes the control, on its corner.
                let side = 8.0 * scale;
                out.push(Prim::Rect {
                    rect: [
                        rect[2] - side / 2.0,
                        rect[3] - side / 2.0,
                        rect[2] + side / 2.0,
                        rect[3] + side / 2.0,
                    ],
                    fill: Some(p.accent),
                    stroke: Some((p.ink, line)),
                    dashed: false,
                });
            }
        }
    }
    if editing
        && mark.conflict
        && matches!(mark.kind, ControlKind::Joystick | ControlKind::MouseView)
    {
        out.push(Prim::Circle {
            centre: mark.centre,
            radius: mark.radius + 3.0 * scale,
            fill: None,
            stroke: Some((p.warn, line)),
            dashed: false,
        });
    }
    if let Some(press) = press {
        out.extend(press.prims.iter().cloned());
    }
    out
}

/// What the editor's panels show ([`Scene::editor`]).
#[derive(Debug, Clone, PartialEq)]
pub struct EditorView {
    pub tab: EditorTab,
    pub can_undo: bool,
    pub can_redo: bool,
    pub profile: String,
    /// How many profiles the app has.
    pub profiles: usize,
    /// Whether the next key becomes a macro's key step.
    pub recording: bool,
    pub selected: Option<SelectedView>,
    /// The parts of the editor the user folded away.
    pub folded: Folded,
    /// How far the user scrolled the panels that are taller than the overlay.
    pub scroll: Scroll,
    /// The design selector's words: the app's own design, or the default's with its mark.
    pub design: String,
    /// The design selector's list while it is open: following the default first, then each
    /// design, and which is chosen.
    pub menu: Option<Vec<ThemeEntry>>,
    /// The profiles' list or menu while one is open: the header's part it opens under, and
    /// its entries.
    pub list: Option<(HudButton, Vec<MenuEntry>)>,
    /// The header's other words.
    pub bar: BarWords,
}

/// An entry of the design selector's list: the design (`None` follows the default), its
/// words, and whether it is chosen.
pub type ThemeEntry = (Option<ThemeId>, String, bool);

/// The help panel: its title, and its lines as words, keys and whether the line heads a group.
pub type HelpLines = (String, Vec<(String, String, bool)>);

/// The words of the editor's header beyond [`HudText`]'s.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BarWords {
    /// Saves the map and closes the editor.
    pub save: String,
    /// Closes the editor and leaves the map as it was when the editor opened.
    pub cancel_edits: String,
    pub import: String,
    pub export: String,
    pub reset: String,
    /// The tab that places controls on the screen.
    pub screen: String,
    /// The word before the profile selector.
    pub profile: String,
    /// The palette's note beside its title, and its groups.
    pub drag_to_place: String,
    pub basic: String,
    pub move_and_view: String,
    pub actions: String,
    /// A joystick's fixed mode, and the foot's duplicate.
    pub fixed: &'static str,
    pub duplicate: String,
}

/// The selected control, as the property panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectedView {
    pub kind: ControlKind,
    /// Its keys and mouse button, as written on key caps.
    pub keys: Vec<String>,
    /// Its controller buttons, as bits.
    pub pad_buttons: Vec<u32>,
    pub pad_stick: u32,
    pub interval_ms: u32,
    pub sensitivity: u32,
    /// A macro's steps, as the panel writes them.
    pub steps: Vec<String>,
    /// Its key cells: each cell's name (empty when the control has one cell), its key as
    /// written on a key cap (empty when it has none), and whether another control shares it.
    pub cells: Vec<(String, String, bool)>,
    /// The cell that waits for a key, if one does.
    pub capturing: Option<usize>,
    /// How it works ([`crate::key_map::KeyControl::mode`]).
    pub mode: u32,
    /// Its size, in percent of a new control's.
    pub size: u32,
    /// The name the user gave it, and whether it is being typed.
    pub name: String,
    pub naming: bool,
    /// What the input method is composing into the name, drawn underlined at its end.
    pub composing: String,
    /// How opaque it is drawn while playing, in percent.
    pub opacity: u32,
    /// Whether its hint is hidden while playing.
    pub hint_hidden: bool,
}

/// One row-wide button of a panel, as drawn: its frame, its words, and whether it is on.
fn button(
    hud: &mut Hud,
    id: HudButton,
    rect: [f32; 4],
    words: &str,
    on: bool,
    enabled: bool,
    scale: f32,
) {
    let t = hud.theme.theme();
    let p = &t.palette;
    let line = sizes::LINE * scale;
    let (fill, stroke, ink) = match (on, enabled) {
        (_, false) => (p.button_bg, p.button_line, p.text_3),
        (true, true) => (p.on_bg, p.on_bg, p.on_text),
        (false, true) => (p.button_bg, p.button_line, p.button_text),
    };
    let outline = button_outline(t, rect, scale);
    if p.button_shade.3 > 0.0 {
        let shade = [
            rect[0],
            rect[1] + 3.0 * scale,
            rect[2],
            rect[3] + 3.0 * scale,
        ];
        hud.prims.push(Prim::Polygon {
            points: button_outline(t, shade, scale),
            fill: Some(p.button_shade),
            stroke: None,
        });
    }
    hud.prims.push(Prim::Polygon {
        points: outline,
        fill: Some(fill),
        stroke: (stroke.3 > 0.0).then_some((stroke, line)),
    });
    hud.prims.push(text(
        [
            rect[0] + sizes::BUTTON_PAD * scale,
            rect[1],
            rect[2] - sizes::BUTTON_PAD * scale,
            rect[3],
        ],
        words,
        sizes::PANEL_TEXT * scale,
        on || t.frame != crate::key_map_theme::Frame::Cut,
        ink,
        Align::Center,
    ));
    if enabled {
        hud.buttons.push((id, rect));
    }
}

/// The caret at the end of the name being typed in its button `rect`, and the underline under
/// what the input method composes there, as a text field shows them.
fn name_caret(
    hud: &mut Hud,
    measure: &dyn TextMeasure,
    rect: [f32; 4],
    selected: &SelectedView,
    scale: f32,
) {
    let t = hud.theme.theme();
    let px = sizes::PANEL_TEXT * scale;
    let typed = drawn_width(measure, &selected.name, px, true);
    let composed = drawn_width(
        measure,
        &format!("{}{}", selected.name, selected.composing),
        px,
        true,
    );
    // The label is centred in the button, inside its sides' room.
    let pad = sizes::BUTTON_PAD * scale;
    let inner = (rect[0] + pad, rect[2] - pad);
    let left = ((inner.0 + inner.1) / 2.0 - composed / 2.0).max(inner.0);
    let mid = (rect[1] + rect[3]) / 2.0;
    let (top, bottom) = (mid - px * 0.6, mid + px * 0.6);
    let ink = t.palette.on_text;
    let line = sizes::LINE * scale;
    if !selected.composing.is_empty() {
        hud.prims.push(Prim::Line {
            from: ((left + typed).min(inner.1), bottom),
            to: ((left + composed).min(inner.1), bottom),
            color: ink,
            width: line,
        });
    }
    let at = (left + composed + line).min(inner.1);
    hud.prims.push(Prim::Line {
        from: (at, top),
        to: (at, bottom),
        color: ink,
        width: line,
    });
    hud.caret = Some([at, top, at + line, bottom]);
}

/// A panel button's outline in design `t`: rounded by its radius, or, for the esports frame,
/// cut slanted at both ends.
fn button_outline(t: &Theme, rect: [f32; 4], scale: f32) -> Vec<(f32, f32)> {
    if t.frame == crate::key_map_theme::Frame::Esports {
        let cut = 6.0 * scale;
        return vec![
            (rect[0] + cut, rect[1]),
            (rect[2], rect[1]),
            (rect[2] - cut, rect[3]),
            (rect[0], rect[3]),
        ];
    }
    shape::rounded(rect, t.radii.button * scale)
}

/// How high a panel's title row is for `title` in a panel `width` wide, with room for its fold
/// button: one row, or as many lines as the title wraps to.
fn title_height(t: &Theme, measure: &dyn TextMeasure, title: &str, width: f32, scale: f32) -> f32 {
    if title.is_empty() {
        return 0.0;
    }
    let room = width - sizes::PANEL_PAD * scale - fold_room(scale);
    (drawn_height(
        measure,
        &t.head.title(title),
        sizes::PANEL_TEXT * scale,
        true,
        room,
    ) + 2.0 * sizes::HEAD_PAD * scale)
        .ceil()
}

/// The room a panel's fold button takes at the right of its title. Its arrow, whose icon has
/// a quarter of its square empty at each side, ends where the panel's buttons end.
fn fold_room(scale: f32) -> f32 {
    (sizes::PANEL_PAD + sizes::ICON * 0.75 + sizes::BUTTON_GAP) * scale
}

/// A panel's frame in its design (a cut frame's corner brackets, an esports frame's accent
/// along the top, a soft frame's shade) with its title, and with `fold` the button in its top
/// right corner that folds it to its title or opens it again.
fn panel(
    hud: &mut Hud,
    measure: &dyn TextMeasure,
    rect: [f32; 4],
    title: &str,
    fold: Option<(FoldPanel, bool)>,
    scale: f32,
) {
    use crate::key_map_theme::Frame;
    let t = hud.theme.theme();
    let p = &t.palette;
    let row = sizes::ROW * scale;
    let radius = t.radii.panel * scale;
    if t.frame == Frame::Soft {
        let shade = [
            rect[0],
            rect[1] + 4.0 * scale,
            rect[2],
            rect[3] + 4.0 * scale,
        ];
        hud.prims.push(Prim::Polygon {
            points: shape::rounded(shade, radius),
            fill: Some(p.button_shade),
            stroke: None,
        });
    }
    hud.prims.push(Prim::Polygon {
        points: shape::rounded(rect, radius),
        fill: Some(p.panel),
        stroke: (t.panel_line > 0.0 && p.panel_line.3 > 0.0)
            .then_some((p.panel_line, t.panel_line * scale)),
    });
    match t.frame {
        Frame::Cut => hud.prims.extend(brackets(rect, p.accent, scale)),
        Frame::Esports => hud.prims.push(Prim::Line {
            from: (rect[0] + radius, rect[1] + scale),
            to: (rect[2] - radius, rect[1] + scale),
            color: p.accent_light,
            width: 2.0 * scale,
        }),
        Frame::Quest | Frame::Soft | Frame::Glass => {}
    }
    let mut head = row;
    if !title.is_empty() {
        let width = rect[2] - rect[0];
        let height = title_height(t, measure, title, width, scale);
        head = height;
        if p.head_bg.3 > 0.0 {
            hud.prims.push(Prim::Rect {
                rect: [
                    rect[0] + 1.0,
                    rect[1] + 1.0,
                    rect[2] - 1.0,
                    rect[1] + height,
                ],
                fill: Some(p.head_bg),
                stroke: None,
                dashed: false,
            });
        }
        hud.prims.push(text(
            [
                rect[0] + sizes::PANEL_PAD * scale,
                rect[1],
                rect[2] - fold_room(scale),
                rect[1] + height,
            ],
            &t.head.title(title),
            sizes::PANEL_TEXT * scale,
            true,
            p.head_text,
            Align::Left,
        ));
        // The rule under the title, unless the title is all there is of the panel.
        if rect[3] > rect[1] + height + 1.0 {
            let line = sizes::LINE * scale;
            hud.prims.push(Prim::Line {
                from: (rect[0] + line, rect[1] + height),
                to: (rect[2] - line, rect[1] + height),
                color: p.accent_dim,
                width: line,
            });
        }
    }
    if let Some((part, folded)) = fold {
        let side = sizes::ICON * scale;
        let (cx, cy) = if title.is_empty() {
            (rect[2] - row / 2.0, rect[1] + row / 2.0)
        } else {
            (
                rect[2] - (sizes::PANEL_PAD + sizes::ICON * 0.25) * scale,
                rect[1] + head / 2.0,
            )
        };
        let half = row / 2.0;
        let button = [cx - half, cy - half, cx + half, cy + half];
        let sign = match (part, folded) {
            (FoldPanel::Help, _) => HudIcon::Close,
            (_, true) => HudIcon::Down,
            (_, false) => HudIcon::Up,
        };
        hud.prims.extend(icon_prims(
            sign,
            [
                cx - side / 2.0,
                cy - side / 2.0,
                cx + side / 2.0,
                cy + side / 2.0,
            ],
            p.text_3,
        ));
        hud.buttons.push((HudButton::Fold(part), button));
    }
}
/// How a part of the editor's header is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// Words only, in the quiet text color: PROFILE.
    Label,
    /// A field with its words and a chevron that opens a list.
    Select,
    /// A button with its icon, if any, and its words.
    Plain,
    /// A square button with an icon or a glyph alone.
    Square,
    /// The button that saves, always in the on color.
    Primary,
}

/// One part of the editor's header.
#[derive(Debug, Clone)]
struct Part {
    id: Option<HudButton>,
    words: String,
    icon: Option<HudIcon>,
    look: Look,
    on: bool,
    enabled: bool,
}

/// An entry of a list the header opens: what it does, its words and whether it is chosen.
pub type MenuEntry = (HudButton, String, bool);

/// How wide the header draws `part`.
fn part_width(part: &Part, measure: &dyn TextMeasure, px: f32, scale: f32) -> f32 {
    let words = |bold: bool| drawn_width(measure, &part.words, px, bold);
    let width = match part.look {
        Look::Label => words(false) + 2.0 * scale,
        // Its sides, its words, the gap and the arrow.
        Look::Select => words(false) + (2.0 * SELECT_PAD + 5.0 + SELECT_ARROW) * scale,
        Look::Square => sizes::HEADER_ROW * 26.0 / 24.0 * scale,
        Look::Plain | Look::Primary => {
            let bold = part.on || part.look == Look::Primary;
            let icon = if part.icon.is_some() {
                sizes::ICON * scale + 5.0 * scale
            } else {
                0.0
            };
            18.0 * scale + icon + words(bold)
        }
    };
    // Whole pixels, so every part's edges are drawn as sharp as the next one's.
    width.ceil()
}

/// The room inside a selector of the header at its sides, and its arrow's side, at 100%.
const SELECT_PAD: f32 = 9.0;
const SELECT_ARROW: f32 = 10.0;

/// Draws `part` of the header in `rect`, and makes it a button.
fn header_part(
    hud: &mut Hud,
    measure: &dyn TextMeasure,
    part: &Part,
    rect: [f32; 4],
    px: f32,
    scale: f32,
) {
    let t = hud.theme.theme();
    let p = &t.palette;
    let line = sizes::LINE * scale;
    let faded = |c: Color| {
        if part.enabled {
            c
        } else {
            (c.0, c.1, c.2, c.3 * 0.35)
        }
    };
    let centre_y = (rect[1] + rect[3]) / 2.0;
    let icon_side = sizes::ICON * scale;
    match part.look {
        Look::Label => {
            hud.prims
                .push(text(rect, &part.words, px, false, p.text_3, Align::Left));
            return;
        }
        Look::Select => {
            hud.prims.push(Prim::Polygon {
                points: shape::rounded(rect, t.radii.button * scale),
                fill: Some(p.field),
                stroke: Some((if part.on { p.accent } else { p.accent_dim }, line)),
            });
            hud.prims.push(text(
                [
                    rect[0] + SELECT_PAD * scale,
                    rect[1],
                    rect[2] - (SELECT_PAD + SELECT_ARROW) * scale,
                    rect[3],
                ],
                &part.words,
                px,
                false,
                p.button_text,
                Align::Left,
            ));
            let side = SELECT_ARROW * scale;
            let x = rect[2] - SELECT_PAD * scale - side;
            hud.prims.extend(icon_prims(
                if part.on { HudIcon::Up } else { HudIcon::Down },
                [x, centre_y - side / 2.0, x + side, centre_y + side / 2.0],
                p.button_text,
            ));
        }
        Look::Plain | Look::Square | Look::Primary => {
            let on = part.on || part.look == Look::Primary;
            let (fill, stroke, ink) = if on {
                (p.on_bg, p.on_bg, p.on_text)
            } else {
                (p.button_bg, p.button_line, p.button_text)
            };
            let outline = button_outline(t, rect, scale);
            if p.button_shade.3 > 0.0 {
                let shade = [
                    rect[0],
                    rect[1] + 3.0 * scale,
                    rect[2],
                    rect[3] + 3.0 * scale,
                ];
                hud.prims.push(Prim::Polygon {
                    points: button_outline(t, shade, scale),
                    fill: Some(faded(p.button_shade)),
                    stroke: None,
                });
            }
            hud.prims.push(Prim::Polygon {
                points: outline,
                fill: Some(faded(fill)),
                stroke: (stroke.3 > 0.0).then_some((faded(stroke), line)),
            });
            let ink = faded(ink);
            let words = if part.words.is_empty() {
                0.0
            } else {
                drawn_width(measure, &part.words, px, on)
            };
            let icon = part.icon.map_or(0.0, |_| {
                icon_side
                    + if part.words.is_empty() {
                        0.0
                    } else {
                        5.0 * scale
                    }
            });
            let mut x = (rect[0] + rect[2] - words - icon) / 2.0;
            if let Some(which) = part.icon {
                hud.prims.extend(icon_prims(
                    which,
                    [
                        x,
                        centre_y - icon_side / 2.0,
                        x + icon_side,
                        centre_y + icon_side / 2.0,
                    ],
                    ink,
                ));
                x += icon;
            }
            if !part.words.is_empty() {
                let size = if part.look == Look::Square {
                    px * 1.2
                } else {
                    px
                };
                // The words' box is as high as the face says they need, about the button's
                // middle, even where that is more than the button: a square button's glyph is
                // written larger than the button's own text.
                let need = measure.height(&part.words, size, on, words + 2.0);
                let half = (rect[3] - rect[1]).max(need) / 2.0;
                hud.prims.push(text(
                    [x - 1.0, centre_y - half, x + words + 1.0, centre_y + half],
                    &part.words,
                    size,
                    on,
                    ink,
                    Align::Center,
                ));
            }
        }
    }
    if let (Some(id), true) = (part.id, part.enabled) {
        hud.buttons.push((id, rect));
    }
}

/// A kind of control's name in the editor's palette.
fn kind_name(text: &KeyMapText, hud: &HudText, kind: ControlKind) -> String {
    crate::key_map_windows::kind_label(text, hud, kind).to_string()
}

/// A kind of control's glyph in the editor's palette.
fn kind_glyph(kind: ControlKind) -> &'static str {
    match kind {
        ControlKind::Tap => "\u{25cb}",
        ControlKind::Hold => "\u{25ce}",
        ControlKind::Repeat => "\u{226b}",
        ControlKind::Joystick => "\u{271b}",
        ControlKind::MouseView => "\u{2316}",
        ControlKind::Swipe => "\u{2192}",
        ControlKind::Macro => "\u{25b6}",
        ControlKind::Fire => "\u{2295}",
        ControlKind::Skill => "\u{2197}",
        ControlKind::Scroll => "\u{21d5}",
        ControlKind::Tilt => "\u{27f2}",
        ControlKind::Wheel => "\u{2726}",
    }
}

/// A button of the property panel: what it does, its words, and whether it is on and can be
/// pressed.
type PanelCell = (HudButton, String, bool, bool);

/// A part of the property panel: a line of words, or a row of buttons.
enum PanelItem<'a> {
    Words(&'a str, Color),
    Buttons(&'a [PanelCell]),
}

/// The editor's panels in an overlay `size` wide and high: the bar across the top, the palette
/// on the left and the selected control's properties on the right. The rectangles the panels
/// cover come back too, so a press there never reaches the controls under them. The panels end
/// above the `legend`'s rectangle where they stand over it.
#[allow(clippy::too_many_arguments)]
pub fn editor_panels(
    view: &EditorView,
    size: (f32, f32),
    scale: f32,
    text_of: &KeyMapText,
    words: &HudText,
    hud: &mut Hud,
    measure: &dyn TextMeasure,
    legend: Option<[f32; 4]>,
) -> Vec<[f32; 4]> {
    let t = hud.theme.theme();
    let m = (sizes::MARGIN * scale).round();
    let row = (sizes::ROW * scale).round();
    let mut covered = Vec::new();
    // The header, as the approved design lays it out: PROFILE, the profile selector and the
    // profiles' menu; the app's design; the screen and controller tabs; undo, redo, cancel
    // edits and save; import, export, reset, the toggle that hides every panel, and help.
    // It is as wide as its parts, in the middle of the top, and its groups wrap onto more
    // rows when the overlay is narrower.
    let px = sizes::PANEL_TEXT * scale;
    let part = |id: Option<HudButton>, words: &str, icon: Option<HudIcon>, look: Look| Part {
        id,
        words: words.to_string(),
        icon,
        look,
        on: false,
        enabled: true,
    };
    let mut profile = part(
        Some(HudButton::ProfileList),
        &view.profile,
        None,
        Look::Select,
    );
    profile.on = view.list.as_ref().map(|(at, _)| *at) == Some(HudButton::ProfileList);
    let mut manage = part(Some(HudButton::ProfileMenu), "\u{22ef}", None, Look::Square);
    manage.on = view.list.as_ref().map(|(at, _)| *at) == Some(HudButton::ProfileMenu);
    let mut screen = part(
        Some(HudButton::Tab(EditorTab::Keyboard)),
        &view.bar.screen,
        Some(HudIcon::Keyboard),
        Look::Plain,
    );
    screen.on = view.tab == EditorTab::Keyboard;
    let mut pad = part(
        Some(HudButton::Tab(EditorTab::Gamepad)),
        words.pad_tab,
        Some(HudIcon::Gamepad),
        Look::Plain,
    );
    pad.on = view.tab == EditorTab::Gamepad;
    let mut undo = part(Some(HudButton::Undo), "", Some(HudIcon::Undo), Look::Square);
    undo.enabled = view.can_undo;
    let mut redo = part(Some(HudButton::Redo), "", Some(HudIcon::Redo), Look::Square);
    redo.enabled = view.can_redo;
    let mut all = part(
        Some(HudButton::Fold(FoldPanel::All)),
        if view.folded.all {
            "\u{25a1}"
        } else {
            "\u{25a4}"
        },
        None,
        Look::Square,
    );
    all.on = view.folded.all;
    let mut help = part(
        Some(HudButton::Fold(FoldPanel::Help)),
        "",
        Some(HudIcon::Help),
        Look::Square,
    );
    help.on = !view.folded.help;
    let mut tools = vec![
        part(
            Some(HudButton::Import),
            &view.bar.import,
            Some(HudIcon::Import),
            Look::Plain,
        ),
        part(
            Some(HudButton::Export),
            &view.bar.export,
            Some(HudIcon::Export),
            Look::Plain,
        ),
        part(
            Some(HudButton::Reset),
            &view.bar.reset,
            Some(HudIcon::Reset),
            Look::Plain,
        ),
        all,
    ];
    // With every panel hidden the help is hidden too, and so is its button.
    if !view.folded.all {
        tools.push(help);
    }
    let mut design = part(Some(HudButton::ThemeMenu), &view.design, None, Look::Select);
    design.on = view.menu.is_some();
    let groups: Vec<(Vec<Part>, bool)> = vec![
        (
            vec![
                part(None, &view.bar.profile, None, Look::Label),
                profile,
                manage,
            ],
            false,
        ),
        (vec![design], false),
        (vec![screen, pad], true),
        (
            vec![
                undo,
                redo,
                part(
                    Some(HudButton::Discard),
                    &view.bar.cancel_edits,
                    Some(HudIcon::Close),
                    Look::Plain,
                ),
                part(
                    Some(HudButton::Save),
                    &view.bar.save,
                    Some(HudIcon::Check),
                    Look::Primary,
                ),
            ],
            false,
        ),
        (tools, false),
    ];
    // The gap between parts, as the approved design spaces its header and panels.
    let gap = (sizes::BUTTON_GAP * scale).round();
    // Tabs share an edge in a design of square buttons; round ones stand apart, or their
    // corners would meet in notches.
    let tab_gap = if t.radii.button > 0.0 { gap } else { 0.0 };
    let widths: Vec<Vec<f32>> = groups
        .iter()
        .map(|(parts, _)| {
            parts
                .iter()
                .map(|part| part_width(part, measure, px, scale))
                .collect()
        })
        .collect();
    // Between groups: the gap, a rule one pixel wide with two pixels either side, the gap.
    let sep = 2.0 * gap + (5.0 * scale).round();
    let group_width = |index: usize| {
        let (_, joined) = &groups[index];
        let g = &widths[index];
        let between = if *joined { tab_gap } else { gap };
        g.iter().sum::<f32>() + between * (g.len() as f32 - 1.0)
    };
    let pad_x = (7.0 * scale).round();
    let pad_y = (5.0 * scale).round();
    let room = size.0 - 2.0 * m - 2.0 * pad_x;
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = 0.0f32;
    for index in 0..groups.len() {
        let w = group_width(index);
        let last = rows.last_mut().expect("a row");
        if !last.is_empty() && used + sep + w > room {
            rows.push(vec![index]);
            used = w;
        } else {
            used += if last.is_empty() { w } else { sep + w };
            last.push(index);
        }
    }
    let row_width = |r: &Vec<usize>| {
        r.iter().map(|i| group_width(*i)).sum::<f32>() + sep * (r.len() as f32 - 1.0).max(0.0)
    };
    let line_height = (sizes::HEADER_ROW * scale).round();
    let bar_width = rows.iter().map(row_width).fold(0.0, f32::max) + 2.0 * pad_x;
    let bar_height = rows.len() as f32 * (line_height + gap) - gap + 2.0 * pad_y;
    let left = ((size.0 - bar_width) / 2.0).floor();
    let bar = [
        left.max(m),
        m,
        (left + bar_width).min(size.0 - m),
        m + bar_height,
    ];
    panel(hud, measure, bar, "", None, scale);
    covered.push(bar);
    let mut anchors: Vec<(HudButton, [f32; 4])> = Vec::new();
    for (r, members) in rows.iter().enumerate() {
        let mut x = ((size.0 - row_width(members)) / 2.0).floor();
        let y = bar[1] + pad_y + r as f32 * (line_height + gap);
        for (n, index) in members.iter().enumerate() {
            if n > 0 {
                // The thin rule between groups.
                let at = x + sep / 2.0;
                hud.prims.push(Prim::Line {
                    from: (at, y + (line_height - 18.0 * scale) / 2.0),
                    to: (at, y + (line_height + 18.0 * scale) / 2.0),
                    color: t.palette.accent_dim,
                    width: sizes::LINE * scale,
                });
                x += sep;
            }
            let (parts, joined) = &groups[*index];
            for (i, (part, w)) in parts.iter().zip(&widths[*index]).enumerate() {
                if i > 0 {
                    x += if *joined { tab_gap } else { gap };
                }
                let rect = [x, y, x + w, y + line_height];
                if let Some(id) = part.id {
                    anchors.push((id, rect));
                }
                header_part(hud, measure, part, rect, px, scale);
                x += w;
            }
        }
    }
    // A list opens under the part it belongs to, over everything else.
    let anchor_of = |id: HudButton| anchors.iter().find(|(at, _)| *at == id).map(|(_, r)| *r);
    let list: Option<(HudButton, Vec<MenuEntry>)> = match (&view.menu, &view.list) {
        (Some(entries), _) => Some((
            HudButton::ThemeMenu,
            entries
                .iter()
                .map(|(id, label, chosen)| (HudButton::PickTheme(*id), label.clone(), *chosen))
                .collect(),
        )),
        (None, Some((at, entries))) => Some((*at, entries.clone())),
        (None, None) => None,
    };
    let deferred_menu = list.and_then(|(at, entries)| {
        let anchor = anchor_of(at)?;
        let width = entries
            .iter()
            .map(|(_, label, _)| {
                // The list's and the entry's sides, the check's column, and a little more than
                // the words, so rounding never wraps them.
                drawn_width(measure, label, px, true)
                    + (MENU_CHECK + 2.0 * MENU_PAD + sizes::BUTTON_PAD + 2.0) * scale
            })
            .fold((anchor[2] - anchor[0]).max(80.0 * scale), f32::max)
            .ceil();
        let top = anchor[3] + gap;
        let left = anchor[0].min(size.0 - m - width).max(m);
        Some((
            [
                left,
                top,
                left + width,
                top + entries.len() as f32 * row + 2.0 * MENU_PAD * scale,
            ],
            entries,
        ))
    });

    if view.folded.all {
        return finish_panels(hud, &deferred_menu, covered, scale);
    }
    // The palette: its title with the note that controls are dragged on, then the kinds of
    // control in their groups, each with its glyph. It is as wide as its words, within its
    // least and most.
    let top = bar[3] + m;
    // The panels stay inside the overlay: a body that does not fit scrolls.
    let limit = |left: f32, right: f32| {
        legend
            .filter(|legend| legend[0] < right && legend[2] > left)
            .map_or(size.1 - m - row * 0.5, |legend| legend[1] - m)
            .max(top + row)
    };
    let groups: [(&str, &[ControlKind]); 3] = [
        (
            &view.bar.basic,
            &[ControlKind::Tap, ControlKind::Hold, ControlKind::Repeat],
        ),
        (
            &view.bar.move_and_view,
            &[
                ControlKind::Joystick,
                ControlKind::MouseView,
                ControlKind::Fire,
            ],
        ),
        (
            &view.bar.actions,
            &[
                ControlKind::Skill,
                ControlKind::Swipe,
                ControlKind::Scroll,
                ControlKind::Tilt,
                ControlKind::Wheel,
                ControlKind::Macro,
            ],
        ),
    ];
    let small = sizes::GROUP_TEXT * scale;
    let item = sizes::PALETTE_ROW * scale;
    let glyph = 16.0 * scale;
    let inner = sizes::PANEL_PAD * scale;
    let head = hud.theme.theme().head.title(words.controls);
    let head_width = drawn_width(measure, &head, px, true)
        + 8.0 * scale
        + drawn_width(measure, &view.bar.drag_to_place, small, false)
        + inner
        + fold_room(scale)
        + 2.0;
    let item_width = groups
        .iter()
        .flat_map(|(_, kinds)| kinds.iter())
        .map(|kind| {
            drawn_width(measure, &kind_name(text_of, words, *kind), px, false)
                + glyph
                + 6.0 * scale
                + 12.0 * scale
                + 2.0 * inner
        })
        .fold(0.0, f32::max);
    let width = head_width
        .max(item_width)
        .clamp(sizes::PALETTE_MIN * scale, sizes::PALETTE_MAX * scale)
        .ceil();
    // A group's word is as high as the face draws it in the room between the palette's sides.
    let group_height =
        |label: &str| drawn_height(measure, label, small, false, width - 2.0 * inner);
    let mut entries: Vec<(Option<ControlKind>, String, f32)> = Vec::new();
    for (n, (group, kinds)) in groups.iter().enumerate() {
        let above = if n == 0 { 0.0 } else { 6.0 * scale };
        entries.push((
            None,
            group.to_string(),
            above + group_height(group) + 3.0 * scale,
        ));
        for kind in kinds.iter() {
            entries.push((Some(*kind), kind_name(text_of, words, *kind), item));
        }
    }
    let folded = view.folded.palette;
    let palette_title = title_height(hud.theme.theme(), measure, words.controls, width, scale);
    let content = if folded {
        0.0
    } else {
        8.0 * scale + entries.iter().map(|(_, _, h)| h).sum::<f32>() + 10.0 * scale
    };
    let body = Body::new(
        top + palette_title,
        content,
        limit(m, m + width),
        view.scroll.palette,
    );
    let palette = [m, top, m + width, body.bottom];
    panel(
        hud,
        measure,
        palette,
        words.controls,
        Some((FoldPanel::Palette, folded)),
        scale,
    );
    // The note beside the title.
    let note_left = palette[0] + inner + drawn_width(measure, &head, px, true) + 8.0 * scale;
    let shade = t.palette.head_text;
    hud.prims.push(text(
        [
            note_left,
            palette[1],
            palette[2] - fold_room(scale),
            palette[1] + palette_title,
        ],
        &view.bar.drag_to_place,
        small,
        false,
        (shade.0, shade.1, shade.2, shade.3 * 0.7),
        Align::Left,
    ));
    covered.push(palette);
    if !folded {
        body.scrolls(hud, FoldPanel::Palette, palette, scale);
        let mut y = palette[1] + palette_title + 8.0 * scale;
        for (kind, label, height) in &entries {
            let nominal = y;
            y += height;
            let Some(y) = body.place(nominal, *height) else {
                continue;
            };
            let (l, r) = (palette[0] + inner, palette[2] - inner);
            match kind {
                Some(kind) => {
                    let rect = [l, y, r, y + height];
                    hud.prims.push(text(
                        [l + 5.0 * scale, y, l + 5.0 * scale + glyph, y + height],
                        kind_glyph(*kind),
                        px,
                        true,
                        t.palette.button_text,
                        Align::Center,
                    ));
                    hud.prims.push(text(
                        [l + 5.0 * scale + glyph + 6.0 * scale, y, r, y + height],
                        label,
                        px,
                        false,
                        t.palette.text,
                        Align::Left,
                    ));
                    hud.buttons.push((HudButton::Add(*kind), rect));
                }
                None => hud.prims.push(text(
                    [
                        l,
                        y + height - group_height(label) - 3.0 * scale,
                        r,
                        y + height - 3.0 * scale,
                    ],
                    label,
                    small,
                    false,
                    t.palette.text_3,
                    Align::Left,
                )),
            }
        }
    }
    // While a key cell waits, a bar along the bottom says what it takes and how to leave it.
    if view
        .selected
        .as_ref()
        .is_some_and(|selected| selected.capturing.is_some())
    {
        let parts = [
            words.kinds.press_a_key.to_string(),
            words.kinds.mouse_too.to_string(),
            words.kinds.esc_cancels.to_string(),
            words.kinds.backspace_clears.to_string(),
        ];
        let gap = 14.0 * scale;
        let widths: Vec<f32> = parts
            .iter()
            .enumerate()
            .map(|(at, words)| drawn_width(measure, words, px, at == 0))
            .collect();
        let width = widths.iter().sum::<f32>() + gap * (parts.len() as f32 + 1.0);
        let height = row + 8.0 * scale;
        let left = ((size.0 - width) / 2.0).max(m);
        let bar = [
            left,
            size.1 - m - height,
            (left + width).min(size.0 - m),
            size.1 - m,
        ];
        panel(hud, measure, bar, "", None, scale);
        covered.push(bar);
        let mut x = bar[0] + gap;
        for (at, (part, w)) in parts.iter().zip(&widths).enumerate() {
            hud.prims.push(text(
                [x, bar[1], x + w + 1.0, bar[3]],
                part,
                px,
                at == 0,
                if at == 0 {
                    t.palette.accent_light
                } else {
                    t.palette.text_2
                },
                Align::Left,
            ));
            x += w + gap;
        }
    }
    // The property panel.
    let Some(selected) = &view.selected else {
        return finish_panels(hud, &deferred_menu, covered, scale);
    };
    let pad = (sizes::PANEL_PAD * scale).round();
    let group_gap = (sizes::GROUP_GAP * scale).round();
    let label_gap = (sizes::LABEL_GAP * scale).round();
    let label_px = sizes::LABEL_TEXT * scale;
    let fit = |label: &str, cell: f32| -> f32 {
        let room = cell - 2.0 * sizes::BUTTON_PAD * scale;
        (drawn_height(measure, label, px, true, room) + 6.0 * scale)
            .max(row)
            .ceil()
    };
    let mut rows: Vec<Vec<PanelCell>> = Vec::new();
    let mut lines: Vec<(usize, String, Color)> = Vec::new();
    let note = |rows: &Vec<Vec<PanelCell>>| rows.len();
    match view.tab {
        EditorTab::Keyboard => {
            // What the control does, then its key cells: each waits for a key once clicked.
            lines.push((
                note(&rows),
                words.kinds.description(selected.kind).to_string(),
                t.palette.text_2,
            ));
            if !selected.cells.is_empty() {
                lines.push((
                    note(&rows),
                    format!(
                        "{}  \u{b7}  {}",
                        words.kinds.assign_key, words.kinds.cell_hint
                    ),
                    t.palette.text_3,
                ));
                for chunk in selected.cells.chunks(2).enumerate() {
                    let (row_at, cells) = chunk;
                    rows.push(
                        cells
                            .iter()
                            .enumerate()
                            .map(|(at, (name, key, _))| {
                                let slot = row_at * 2 + at;
                                let waiting = selected.capturing == Some(slot);
                                let key = if waiting {
                                    words.kinds.press_a_key.to_string()
                                } else if key.is_empty() {
                                    "-".to_string()
                                } else {
                                    key.clone()
                                };
                                let label = if name.is_empty() {
                                    key
                                } else {
                                    format!("{name}  {key}")
                                };
                                (HudButton::Capture(slot), label, waiting, true)
                            })
                            .collect(),
                    );
                }
            }
            if view.recording {
                lines.push((note(&rows), words.press_step.to_string(), t.palette.warn));
            }
            // Its name, typed in place once clicked, and its kind, turned either way.
            lines.push((note(&rows), words.kinds.name.to_string(), t.palette.text));
            let name = if selected.naming {
                format!("{}{}", selected.name, selected.composing)
            } else if selected.name.is_empty() {
                kind_name(text_of, words, selected.kind)
            } else {
                selected.name.clone()
            };
            rows.push(vec![(HudButton::Name, name, selected.naming, true)]);
            lines.push((note(&rows), words.kinds.kind.to_string(), t.palette.text));
            rows.push(vec![
                (HudButton::Kind(-1), "\u{2039}".to_string(), false, true),
                (
                    HudButton::Kind(0),
                    kind_name(text_of, words, selected.kind),
                    false,
                    false,
                ),
                (HudButton::Kind(1), "\u{203a}".to_string(), false, true),
            ]);
            // How it works, for a kind that works more than one way.
            let modes = words.kinds.modes(selected.kind, view.bar.fixed);
            if !modes.is_empty() {
                lines.push((note(&rows), words.kinds.mode.to_string(), t.palette.text));
                rows.push(
                    modes
                        .iter()
                        .enumerate()
                        .map(|(mode, name)| {
                            (
                                HudButton::Mode(mode as u32),
                                name.to_string(),
                                selected.mode == mode as u32,
                                true,
                            )
                        })
                        .collect(),
                );
            }
            lines.push((
                note(&rows),
                format!("{} {}%", words.kinds.size, selected.size),
                t.palette.text,
            ));
            rows.push(vec![
                (HudButton::Resize(-1), "\u{2212}".to_string(), false, true),
                (HudButton::Resize(1), "+".to_string(), false, true),
            ]);
            lines.push((
                note(&rows),
                format!("{} {}%", words.kinds.opacity, selected.opacity),
                t.palette.text,
            ));
            rows.push(vec![
                (HudButton::Opacity(-1), "\u{2212}".to_string(), false, true),
                (HudButton::Opacity(1), "+".to_string(), false, true),
            ]);
        }
        EditorTab::Gamepad => {
            if matches!(
                selected.kind,
                ControlKind::Joystick | ControlKind::MouseView
            ) {
                lines.push((note(&rows), words.stick.to_string(), t.palette.text));
                rows.push(
                    [
                        (PAD_STICK_NONE, words.none),
                        (PAD_STICK_LEFT, words.left_stick),
                        (PAD_STICK_RIGHT, words.right_stick),
                    ]
                    .iter()
                    .map(|(stick, label)| {
                        (
                            HudButton::Stick(*stick),
                            label.to_string(),
                            selected.pad_stick == *stick,
                            true,
                        )
                    })
                    .collect(),
                );
            } else {
                lines.push((note(&rows), words.pad_buttons.to_string(), t.palette.text));
                for chunk in PAD_BUTTONS.chunks(4) {
                    rows.push(
                        chunk
                            .iter()
                            .map(|bit| {
                                (
                                    HudButton::PadButton(*bit),
                                    crate::key_map::pad_label(*bit).to_string(),
                                    selected.pad_buttons.contains(bit),
                                    true,
                                )
                            })
                            .collect(),
                    );
                }
            }
        }
    }
    match selected.kind {
        ControlKind::Repeat => {
            lines.push((note(&rows), words.interval.to_string(), t.palette.text));
            rows.push(
                REPEAT_CHOICES
                    .iter()
                    .map(|ms| {
                        (
                            HudButton::Interval(*ms),
                            ms.to_string(),
                            selected.interval_ms == *ms,
                            true,
                        )
                    })
                    .collect(),
            );
        }
        ControlKind::MouseView => {
            lines.push((note(&rows), words.sensitivity.to_string(), t.palette.text));
            for chunk in SENSITIVITY_CHOICES.chunks(3) {
                rows.push(
                    chunk
                        .iter()
                        .map(|hundredths| {
                            (
                                HudButton::Sensitivity(*hundredths),
                                crate::key_map::sensitivity_label(crate::key_map::sensitivity_of(
                                    *hundredths,
                                )),
                                selected.sensitivity == *hundredths,
                                true,
                            )
                        })
                        .collect(),
                );
            }
        }
        ControlKind::Macro => {
            lines.push((
                note(&rows),
                format!("{} ({})", words.steps, selected.steps.len()),
                t.palette.text,
            ));
            let shown = selected.steps.len().min(8);
            for (at, step) in selected.steps[selected.steps.len() - shown..]
                .iter()
                .enumerate()
            {
                let number = selected.steps.len() - shown + at + 1;
                lines.push((note(&rows), format!("{number:>2} {step}"), t.palette.text_2));
            }
            rows.push(vec![
                (
                    HudButton::RecordKeyStep,
                    words.add_key_step.to_string(),
                    view.recording,
                    true,
                ),
                (
                    HudButton::AddTapStep,
                    words.add_tap_step.to_string(),
                    false,
                    true,
                ),
            ]);
            rows.push(vec![
                (HudButton::Delay(-100), "-100 ms".into(), false, true),
                (HudButton::Delay(100), "+100 ms".into(), false, true),
                (
                    HudButton::RemoveStep,
                    words.remove_step.to_string(),
                    false,
                    selected.steps.len() > 1,
                ),
            ]);
        }
        _ => {}
    }
    // Whether its hint shows while playing.
    rows.push(vec![(
        HudButton::Hint,
        words.kinds.show_hint.to_string(),
        !selected.hint_hidden,
        true,
    )]);
    // The foot: duplicate, delete, and done.
    rows.push(vec![
        (
            HudButton::Duplicate,
            view.bar.duplicate.clone(),
            false,
            !selected.kind.is_view(),
        ),
        (HudButton::Delete, words.delete.to_string(), false, true),
        (HudButton::Done, words.kinds.done.to_string(), true, true),
    ]);
    // Rows of one grid keep its columns where the last row is short of buttons.
    let columns = |cells: &[PanelCell]| match cells.first() {
        Some((HudButton::PadButton(_), ..)) => 4,
        Some((HudButton::Capture(_), ..)) => selected.cells.len().clamp(1, 2),
        _ => cells.len().max(1),
    };
    // How wide a button must be for its words to stay on one line.
    let need = |cell: &PanelCell| {
        (drawn_width(measure, &cell.1, px, true) + 2.0 * sizes::BUTTON_PAD * scale).ceil() + 1.0
    };
    // The panel is as wide as its widest row of equal buttons needs, within its least and most
    // width and never more than its share of the overlay.
    let width = rows
        .iter()
        .map(|cells| {
            let columns = columns(cells) as f32;
            let widest = cells.iter().map(need).fold(0.0, f32::max);
            widest * columns + gap * (columns - 1.0) + 2.0 * pad
        })
        .fold(sizes::PROPERTIES_WIDTH * scale, f32::max)
        .min((sizes::PROPERTIES_MAX * scale).min(size.0 * 0.45))
        .max(sizes::PROPERTIES_WIDTH * scale)
        .round();
    let left = size.0 - m - width;
    let folded = view.folded.properties;
    let title = kind_word(text_of, words, selected.kind);
    let properties_title = title_height(hud.theme.theme(), measure, &title, width, scale);
    let inner = width - 2.0 * pad;
    let line_height =
        |words_line: &str| drawn_height(measure, words_line, label_px, false, inner).ceil();
    // Equal buttons where every one holds its words; else each has the room its words need and
    // an equal share of what is left, so no word is broken while another button has room.
    let cell_widths = |cells: &[PanelCell]| -> Vec<f32> {
        let columns = columns(cells) as f32;
        let room = inner - gap * (columns - 1.0);
        let equal = room / columns;
        let needs: Vec<f32> = cells.iter().map(need).collect();
        let spare = room - needs.iter().sum::<f32>();
        if needs.iter().all(|n| *n <= equal) || spare < 0.0 || cells.len() as f32 != columns {
            vec![equal; cells.len()]
        } else {
            needs.iter().map(|n| n + spare / columns).collect()
        }
    };
    let row_height = |cells: &[PanelCell]| -> f32 {
        cells
            .iter()
            .zip(cell_widths(cells))
            .map(|((_, label, _, _), cell)| fit(label, cell))
            .fold(row, f32::max)
    };
    // The panel from the top, each part with the room above it and its height: a label stands
    // close over its buttons, the buttons of one choice close together, and each group apart
    // from the next.
    let mut items: Vec<(f32, f32, PanelItem<'_>)> = Vec::new();
    for at in 0..=rows.len() {
        let mut labelled = false;
        for (_, words_line, color) in lines.iter().filter(|(before, _, _)| *before == at) {
            // A macro's steps are one list under their heading.
            let listed = labelled && *color == t.palette.text_2;
            let above = match (items.is_empty(), listed) {
                (true, _) => 0.0,
                (_, true) => label_gap / 2.0,
                _ => group_gap,
            };
            let height = line_height(words_line);
            items.push((above, height, PanelItem::Words(words_line, *color)));
            labelled = true;
        }
        let Some(cells) = rows.get(at) else {
            break;
        };
        let apart = matches!(
            cells.first(),
            Some((HudButton::Hint | HudButton::Duplicate, ..))
        );
        let above = match (items.is_empty(), labelled, apart) {
            (true, ..) => 0.0,
            (_, true, _) => label_gap,
            (_, _, true) => group_gap,
            _ => gap,
        };
        items.push((above, row_height(cells), PanelItem::Buttons(cells)));
    }
    let content = if folded {
        0.0
    } else {
        2.0 * pad + items.iter().map(|(above, h, _)| above + h).sum::<f32>()
    };
    let body = Body::new(
        top + properties_title,
        content,
        limit(left, left + width),
        view.scroll.properties,
    );
    let properties = [left, top, left + width, body.bottom];
    panel(
        hud,
        measure,
        properties,
        &title,
        Some((FoldPanel::Properties, folded)),
        scale,
    );
    covered.push(properties);
    if folded {
        return finish_panels(hud, &deferred_menu, covered, scale);
    }
    body.scrolls(hud, FoldPanel::Properties, properties, scale);
    let mut y = properties[1] + properties_title + pad;
    for (above, height, item) in &items {
        let nominal = y + above;
        y = nominal + height;
        let Some(y) = body.place(nominal, *height) else {
            continue;
        };
        let mut x = properties[0] + pad;
        match item {
            PanelItem::Words(words_line, color) => hud.prims.push(text(
                [x, y, properties[2] - pad, y + height],
                words_line,
                label_px,
                false,
                *color,
                Align::Left,
            )),
            PanelItem::Buttons(cells) => {
                for ((id, label, on, enabled), cell) in cells.iter().zip(cell_widths(cells)) {
                    let rect = [x.round(), y, (x + cell).round(), y + height];
                    button(hud, *id, rect, label, *on, *enabled, scale);
                    if *id == HudButton::Name && selected.naming {
                        name_caret(hud, measure, rect, selected, scale);
                    }
                    x += cell + gap;
                }
            }
        }
    }
    finish_panels(hud, &deferred_menu, covered, scale)
}

/// The design selector's list, when it is open, drawn over the panels; and the rectangles the
/// panels cover, with the list's.
fn finish_panels(
    hud: &mut Hud,
    menu: &Option<([f32; 4], Vec<MenuEntry>)>,
    mut covered: Vec<[f32; 4]>,
    scale: f32,
) -> Vec<[f32; 4]> {
    let Some((rect, entries)) = menu else {
        return covered;
    };
    let t = hud.theme.theme();
    let row = (sizes::ROW * scale).round();
    let pad = MENU_PAD * scale;
    hud.prims.push(Prim::Polygon {
        points: shape::rounded(*rect, t.radii.panel * scale),
        fill: Some(t.palette.field),
        stroke: Some((t.palette.accent_line, sizes::LINE * scale)),
    });
    let mut y = rect[1] + pad;
    for (id, label, chosen) in entries {
        let line = [rect[0] + pad, y, rect[2] - pad, y + row];
        if *chosen {
            hud.prims.push(Prim::Polygon {
                points: shape::rounded(line, t.radii.button * scale),
                fill: Some(t.palette.accent_fill),
                stroke: None,
            });
        }
        // The check stands in a column of its own, and every name starts at the same place
        // after it, chosen or not: the default's entry lines up with the designs under it.
        let check = [
            line[0] + 6.0 * scale,
            line[1],
            line[0] + MENU_CHECK * scale,
            line[3],
        ];
        if *chosen {
            hud.prims.push(text(
                check,
                "\u{2713}",
                sizes::PANEL_TEXT * scale,
                true,
                t.palette.text,
                Align::Left,
            ));
        }
        hud.prims.push(text(
            [
                check[2],
                line[1],
                line[2] - sizes::BUTTON_PAD * scale,
                line[3],
            ],
            label,
            sizes::PANEL_TEXT * scale,
            *chosen,
            t.palette.text,
            Align::Left,
        ));
        hud.buttons.push((*id, line));
        y += row;
    }
    covered.push(*rect);
    covered
}

/// How far a list's names start from its left edge at 100%: the check's column.
const MENU_CHECK: f32 = 24.0;

/// The room between a list's frame and its entries at 100%.
const MENU_PAD: f32 = 4.0;

/// The legend along the bottom left: each shortcut as key chips, then what it does. A design
/// that splits shortcuts draws one chip a key ("Ctrl" "+" "Shift" "+" "K").
fn legend(
    hud: &mut Hud,
    measure: &dyn TextMeasure,
    items: &[(String, String)],
    size: (f32, f32),
    scale: f32,
) {
    if items.is_empty() {
        return;
    }
    let t = hud.theme.theme();
    let p = &t.palette;
    let m = sizes::MARGIN * scale;
    let px = sizes::PANEL_TEXT * scale;
    let chip_pad = 4.0 * scale;
    let item_gap = 14.0 * scale;
    let inner = 4.0 * scale;
    // What a shortcut does stands a little off its last key, which has an edge of its own.
    let said = 6.0 * scale;
    // A line is as high as the face draws the tallest of its words, with room for the chips'
    // edges above and below.
    let tall = |words: &str| {
        let width = drawn_width(measure, words, px, false) + 2.0;
        drawn_height(measure, words, px, false, width)
    };
    let height = items
        .iter()
        .map(|(keys, what)| tall(keys).max(tall(what)))
        .fold(px * LINE_HEIGHT, f32::max)
        + 4.0 * scale;
    let chips_of = |keys: &str| -> Vec<String> {
        if t.legend_split && keys.contains('+') {
            keys.split('+').map(str::to_string).collect()
        } else {
            vec![keys.to_string()]
        }
    };
    let plus = drawn_width(measure, "+", px, true);
    let item_width = |(keys, what): &(String, String)| {
        let chips = chips_of(keys);
        chips
            .iter()
            .map(|c| drawn_width(measure, c, px, false) + 2.0 * chip_pad)
            .sum::<f32>()
            + (chips.len() as f32 - 1.0) * (plus + 2.0 * inner)
            + said
            + drawn_width(measure, what, px, false)
    };
    let room = size.0 - 2.0 * m - 20.0 * scale;
    let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = 0.0;
    for (i, item) in items.iter().enumerate() {
        let w = item_width(item);
        let last = lines.last_mut().expect("a line");
        if !last.is_empty() && used + item_gap + w > room {
            lines.push(vec![i]);
            used = w;
        } else {
            used += if last.is_empty() { w } else { item_gap + w };
            last.push(i);
        }
    }
    let width = lines
        .iter()
        .map(|l| {
            l.iter().map(|i| item_width(&items[*i])).sum::<f32>()
                + item_gap * (l.len() as f32 - 1.0).max(0.0)
        })
        .fold(0.0, f32::max)
        + 20.0 * scale;
    let total = lines.len() as f32 * (height + 4.0 * scale) + 6.0 * scale;
    let rect = [m, size.1 - m - total, m + width, size.1 - m];
    hud.prims.push(Prim::Polygon {
        points: shape::rounded(rect, t.radii.panel * scale),
        fill: Some(p.panel),
        stroke: (t.panel_line > 0.0 && p.panel_line.3 > 0.0)
            .then_some((p.panel_line, t.panel_line * scale)),
    });
    for (n, line) in lines.iter().enumerate() {
        let mut x = rect[0] + 10.0 * scale;
        let y = rect[1] + 5.0 * scale + n as f32 * (height + 4.0 * scale);
        for i in line {
            let (keys, what) = &items[*i];
            for (c, chip) in chips_of(keys).iter().enumerate() {
                if c > 0 {
                    x += inner;
                    hud.prims.push(text(
                        [x, y, x + plus, y + height],
                        "+",
                        px,
                        true,
                        p.text_2,
                        Align::Center,
                    ));
                    x += plus + inner;
                }
                let w = drawn_width(measure, chip, px, false) + 2.0 * chip_pad;
                let r = [x, y + 1.0, x + w, y + height - 1.0];
                hud.prims.push(Prim::Polygon {
                    points: shape::rounded(r, t.radii.button * 0.6 * scale),
                    fill: (p.kbd_bg.3 > 0.0).then_some(p.kbd_bg),
                    stroke: Some((p.accent_line, sizes::LINE * scale)),
                });
                hud.prims
                    .push(text(r, chip, px, false, p.text, Align::Center));
                x += w;
            }
            x += said;
            let w = drawn_width(measure, what, px, false);
            hud.prims.push(text(
                [x, y, x + w + 2.0, y + height],
                what,
                px,
                false,
                p.text_2,
                Align::Left,
            ));
            x += w + item_gap;
        }
    }
    hud.panels.push(rect);
}

/// The help panel: what each shortcut does, by group, as rows of words and keys, in the
/// middle of the overlay, with a button that closes it.
fn help_panel(
    hud: &mut Hud,
    measure: &dyn TextMeasure,
    title: &str,
    rows: &[(String, String, bool)],
    size: (f32, f32),
    scale: f32,
) {
    let t = hud.theme.theme();
    let p = &t.palette;
    let px = sizes::PANEL_TEXT * 1.05 * scale;
    let row = sizes::ROW * scale;
    let words_width = rows
        .iter()
        .map(|(w, _, _)| drawn_width(measure, w, px, false))
        .fold(0.0, f32::max);
    let keys_width = rows
        .iter()
        .map(|(_, k, _)| drawn_width(measure, k, px, false) + 10.0 * scale)
        .fold(0.0, f32::max);
    let width = (words_width + keys_width + 44.0 * scale).min(size.0 - 2.0 * sizes::MARGIN * scale);
    let head = title_height(t, measure, title, width, scale);
    let height = head + rows.len() as f32 * row + 10.0 * scale;
    let left = (size.0 - width) / 2.0;
    let top = ((size.1 - height) / 2.0).max(sizes::MARGIN * scale);
    let rect = [left, top, left + width, top + height];
    panel(
        hud,
        measure,
        rect,
        title,
        Some((FoldPanel::Help, false)),
        scale,
    );
    let mut y = top + head + 4.0 * scale;
    for (words, keys, heading) in rows {
        if *heading {
            hud.prims.push(text(
                [left + 10.0 * scale, y, rect[2] - 10.0 * scale, y + row],
                words,
                px,
                true,
                p.head_text,
                Align::Left,
            ));
        } else {
            hud.prims.push(text(
                [
                    left + 10.0 * scale,
                    y,
                    rect[2] - keys_width - 14.0 * scale,
                    y + row,
                ],
                words,
                px,
                false,
                p.text_2,
                Align::Left,
            ));
            let chip = [
                rect[2] - keys_width - 10.0 * scale,
                y + 2.0,
                rect[2] - 10.0 * scale,
                y + row - 2.0,
            ];
            hud.prims.push(Prim::Polygon {
                points: shape::rounded(chip, t.radii.button * 0.6 * scale),
                fill: (p.kbd_bg.3 > 0.0).then_some(p.kbd_bg),
                stroke: Some((p.accent_line, sizes::LINE * scale)),
            });
            hud.prims
                .push(text(chip, keys, px, false, p.text, Align::Center));
        }
        y += row;
    }
    hud.panels.push(rect);
}

fn preset_word(words: &HudText, preset: Preset) -> &'static str {
    match preset {
        Preset::Shooter => words.shooter,
        Preset::Moba => words.moba,
        Preset::ActionRpg => words.action_rpg,
        Preset::Empty => words.empty,
    }
}

/// The word a new profile made from `preset` is named by.
pub fn preset_name(words: &HudText, preset: Preset) -> &'static str {
    preset_word(words, preset)
}

/// Where a banner goes: its bottom at the height given, or its middle.
#[derive(Debug, Clone, Copy)]
enum Place {
    Bottom(f32),
    Middle(f32),
}

/// A banner across the overlay. Its words wrap in it and it grows to hold them all. With
/// `fold`, it has a button in its corner that folds it to a small button along the bottom,
/// which opens it again; the banner and the button take presses from the controls under them.
#[allow(clippy::too_many_arguments)]
fn banner(
    hud: &mut Hud,
    measure: &dyn TextMeasure,
    words: &str,
    width: f32,
    place: Place,
    color: Color,
    scale: f32,
    fold: Option<(FoldPanel, bool)>,
) {
    let t = hud.theme.theme();
    let row = sizes::ROW * scale;
    if let Some((part, true)) = fold {
        let bottom = match place {
            Place::Bottom(bottom) => bottom,
            Place::Middle(middle) => middle + row / 2.0,
        };
        let rect = [
            width / 2.0 - row / 2.0,
            bottom - row,
            width / 2.0 + row / 2.0,
            bottom,
        ];
        panel(hud, measure, rect, "", None, scale);
        hud.prims.push(text(
            rect,
            "?",
            sizes::PANEL_TEXT * 1.2 * scale,
            true,
            t.palette.accent_light,
            Align::Center,
        ));
        hud.buttons.push((HudButton::Fold(part), rect));
        hud.panels.push(rect);
        return;
    }
    let box_width = (width - 2.0 * sizes::MARGIN * scale).min(sizes::NOTE_WIDTH * scale);
    let left = (width - box_width) / 2.0;
    let px = sizes::PANEL_TEXT * 1.15 * scale;
    let pad = 10.0 * scale;
    // The fold button keeps a corner of its own, beside the words.
    let words_right = left + box_width - if fold.is_some() { row } else { pad };
    let height = (drawn_height(measure, words, px, false, words_right - left - pad) + 2.0 * pad)
        .max(sizes::NOTE_HEIGHT * scale);
    let top = match place {
        Place::Bottom(bottom) => bottom - height,
        Place::Middle(middle) => middle - height / 2.0,
    };
    let rect = [left, top, left + box_width, top + height];
    panel(hud, measure, rect, "", fold, scale);
    hud.prims.push(text(
        [rect[0] + pad, rect[1] + pad, words_right, rect[3] - pad],
        words,
        px,
        false,
        color,
        Align::Center,
    ));
    if fold.is_some() {
        hud.panels.push(rect);
    }
}
/// The whole HUD of `scene` over an overlay of `size` at `scale`, in the scene's design: the dim
/// and grid while the editor is open, the marks with their press effects, the editor's panels,
/// the legend, the help, the warning and the note, in drawing order. Every text is moved by
/// its face's ink shift ([`Face::ink_shift`]), so it sits on its box's centre.
pub fn hud(
    scene: &Scene,
    size: (f32, f32),
    scale: f32,
    text_of: &KeyMapText,
    words: &HudText,
    measure: &dyn TextMeasure,
) -> Hud {
    let mut out = Hud {
        theme: scene.theme,
        ..Hud::default()
    };
    let t = scene.theme.theme();
    let scale = scale.max(0.5);
    // The window's own title bar sits above `top`: nothing is drawn over it, so its buttons
    // stay visible and take the pointer.
    let top = scene.top.clamp(0.0, (size.1 - 1.0).max(0.0));
    if scene.editing {
        out.prims.push(Prim::Rect {
            rect: [0.0, top, size.0, size.1],
            fill: Some(t.palette.dim),
            stroke: None,
            dashed: false,
        });
        let step = (size.0 / 40.0).max(12.0 * scale);
        let mut x = step;
        while x < size.0 {
            out.prims.push(Prim::Line {
                from: (x, top),
                to: (x, size.1),
                color: t.palette.grid,
                width: sizes::LINE * scale,
            });
            x += step;
        }
        let mut y = top + step;
        while y < size.1 {
            out.prims.push(Prim::Line {
                from: (0.0, y),
                to: (size.0, y),
                color: t.palette.grid,
                width: sizes::LINE * scale,
            });
            y += step;
        }
    }
    for mark in &scene.marks {
        // A control whose hint the user hid still works while playing, undrawn.
        if mark.hint_hidden && !scene.editing {
            continue;
        }
        let press = scene
            .presses
            .iter()
            .find(|(index, _, _)| *index == mark.index)
            .map(|(_, elapsed, seed)| {
                let half = mark.radius.max(sizes::MARK_MIN * scale);
                let rect = [
                    mark.centre.0 - half,
                    mark.centre.1 - half,
                    mark.centre.0 + half,
                    mark.centre.1 + half,
                ];
                crate::key_map_theme::press_look(
                    t,
                    rect,
                    t.round(mark.kind),
                    *elapsed,
                    *seed,
                    scale,
                    scene.reduced_motion,
                )
            });
        let drawn = mark_prims(
            mark,
            scene.editing,
            scale,
            text_of,
            words,
            measure,
            t,
            press.as_ref(),
        );
        // While playing, a control is as opaque as the user set it.
        let opacity = if scene.editing || mark.opacity == 0 {
            1.0
        } else {
            mark.opacity as f32 / 100.0
        };
        out.prims
            .extend(drawn.into_iter().map(|prim| faded(prim, opacity)));
    }
    // The panels, the legend and the banners are laid out in the area below the title bar,
    // then moved down onto it.
    let mut chrome = Hud {
        theme: scene.theme,
        ..Hud::default()
    };
    let size = (size.0, size.1 - top);
    let mut keys = Hud {
        theme: scene.theme,
        ..Hud::default()
    };
    legend(&mut keys, measure, &scene.legend, size, scale);
    if let Some(view) = &scene.editor {
        let panels = editor_panels(
            view,
            size,
            scale,
            text_of,
            words,
            &mut chrome,
            measure,
            keys.panels.first().copied(),
        );
        chrome.panels = panels;
    }
    // While a key cell waits, every key is its answer: the shortcuts do nothing, and the bar
    // that says what the cell takes stands where their legend would.
    let capturing = scene
        .editor
        .as_ref()
        .and_then(|view| view.selected.as_ref())
        .is_some_and(|selected| selected.capturing.is_some());
    if !capturing || scene.editor.as_ref().is_some_and(|view| view.folded.all) {
        chrome.prims.append(&mut keys.prims);
        chrome.panels.append(&mut keys.panels);
    }
    if let Some((title, rows)) = &scene.help {
        help_panel(&mut chrome, measure, title, rows, size, scale);
    }
    let bottom = size.1 - sizes::MARGIN * scale;
    if let Some(warning) = &scene.warning {
        banner(
            &mut chrome,
            measure,
            warning,
            size.0,
            Place::Bottom(bottom),
            t.palette.warn,
            scale,
            None,
        );
    }
    if let Some(note) = &scene.note {
        banner(
            &mut chrome,
            measure,
            note,
            size.0,
            Place::Middle(size.1 / 2.0),
            t.palette.accent_light,
            scale,
            None,
        );
    }
    let down = |r: [f32; 4]| [r[0], r[1] + top, r[2], r[3] + top];
    out.prims.extend(shifted(chrome.prims, (0.0, top)));
    out.buttons
        .extend(chrome.buttons.into_iter().map(|(b, r)| (b, down(r))));
    out.panels.extend(chrome.panels.into_iter().map(down));
    out.caret = chrome.caret.map(down);
    out.scrolls.extend(
        chrome
            .scrolls
            .into_iter()
            .map(|(p, r, reach)| (p, down(r), reach)),
    );
    let shift = t.face.ink_shift();
    if shift != 0.0 {
        for prim in &mut out.prims {
            if let Prim::Text { rect, px, .. } = prim {
                rect[1] += shift * *px;
                rect[3] += shift * *px;
            }
        }
    }
    out
}

impl Hud {
    /// The face every text of the HUD is written in.
    pub fn face(&self) -> Face {
        self.theme.theme().face
    }
}

/// The cells of a title bar's key map buttons, in client pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyMapCell {
    /// Turns the map on or off.
    Switch,
    /// Shows or hides the key hints, and the shortcut chips on these buttons.
    Hints,
    /// Opens or closes the editor.
    Edit,
    /// Shows or hides the help: what each shortcut does.
    Help,
}

impl KeyMapCell {
    /// Every cell, left to right.
    pub const ALL: [KeyMapCell; 4] = [
        KeyMapCell::Switch,
        KeyMapCell::Hints,
        KeyMapCell::Edit,
        KeyMapCell::Help,
    ];

    /// The cell's place in [`KeyMapCell::ALL`], which a window message can carry.
    pub fn index(self) -> usize {
        self as usize
    }

    /// The cell at `index` of [`KeyMapCell::ALL`].
    pub fn from_index(index: usize) -> Option<KeyMapCell> {
        KeyMapCell::ALL.get(index).copied()
    }
}

/// What the title bar's key map cells show.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptionKeyMap {
    pub on: bool,
    pub hints: bool,
    pub editing: bool,
    pub help: bool,
    /// The current profile's name.
    pub profile: String,
    /// The words beside the switch, the eye and the pencil, and the help's name.
    pub labels: [String; 4],
    /// The shortcut of the switch, the eye and the pencil, as this host writes it; shown as
    /// chips while the hints are on.
    pub chips: [String; 3],
    /// How wide each label and each chip's words are in the title bar's own face, as a share
    /// of their size ([`title_ems`]).
    pub label_ems: [f32; 4],
    pub chip_ems: [f32; 3],
    /// The app's own color (0xAARRGGBB, 0 for none), which the buttons' accent is made from
    /// ([`crate::key_map_theme::title_accent`]).
    pub app_color: u32,
}

/// How wide `words` is in the title bar's face, as a share of the size it is written in:
/// measured by the host's painter, or by rule when it does not measure that face.
pub fn title_ems(measure: &dyn TextMeasure, words: &str, bold: bool) -> f32 {
    const AT: f32 = 100.0;
    if words.is_empty() {
        return 0.0;
    }
    measure
        .title_width(&kept_words(words), AT, bold)
        .unwrap_or_else(|| text_width(words, AT))
        / AT
}

/// How a platform's title bar draws the key map buttons: the platform's own button shapes and
/// sizes at 100%, its title bar's color and its accent. The buttons follow the platform, not the
/// key map's design.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitleStyle {
    /// A button's height and corner radius ([`crate::key_map_theme::PILL`] for a capsule).
    pub height: f32,
    pub radius: f32,
    /// The room inside a button at its sides, between its parts, and between buttons.
    pub pad: f32,
    pub inner: f32,
    pub gap: f32,
    pub icon: f32,
    pub text_px: f32,
    pub chip_px: f32,
    pub chip_pad: f32,
    pub chip_radius: f32,
    /// The switch's track and knob.
    pub track: (f32, f32),
    pub knob: f32,
    /// The help button's side.
    pub help: f32,
    /// Whether the eye that is on is marked by a line along its bottom (Windows) rather than
    /// a filled capsule.
    pub eye_underline: bool,
    /// The title bar's color, the system's accent, and the switch's line when off.
    pub bar: Color,
    pub accent: Color,
    pub off: Color,
}

impl TitleStyle {
    /// Windows 11: Fluent buttons, 8 pixel corners, a subtle fill.
    pub const WINDOWS: TitleStyle = TitleStyle {
        height: 30.0,
        radius: 8.0,
        pad: 12.0,
        inner: 8.0,
        gap: 8.0,
        icon: 16.0,
        text_px: 13.0,
        chip_px: 12.0,
        chip_pad: 6.0,
        chip_radius: 5.0,
        track: (34.0, 18.0),
        knob: 12.0,
        help: 26.0,
        eye_underline: true,
        bar: rgb(0x202020, 1.0),
        accent: rgb(0x4cc2ff, 1.0),
        off: rgb(0xc5c5c5, 1.0),
    };
    /// macOS: capsule controls in a unified title bar.
    pub const MACOS: TitleStyle = TitleStyle {
        height: 24.0,
        radius: crate::key_map_theme::PILL,
        pad: 10.0,
        inner: 6.0,
        gap: 6.0,
        icon: 15.0,
        text_px: 12.0,
        chip_px: 11.0,
        chip_pad: 5.0,
        chip_radius: crate::key_map_theme::PILL,
        track: (26.0, 15.0),
        knob: 12.0,
        help: 24.0,
        eye_underline: false,
        bar: rgb(0x333337, 1.0),
        accent: rgb(0x0a84ff, 1.0),
        off: rgb(0xffffff, 0.18),
    };
    /// GNOME: Adwaita pill buttons in a header bar.
    pub const GNOME: TitleStyle = TitleStyle {
        height: 34.0,
        radius: crate::key_map_theme::PILL,
        pad: 14.0,
        inner: 8.0,
        gap: 6.0,
        icon: 16.0,
        text_px: 12.5,
        chip_px: 11.0,
        chip_pad: 6.0,
        chip_radius: crate::key_map_theme::PILL,
        track: (40.0, 22.0),
        knob: 16.0,
        help: 34.0,
        eye_underline: false,
        bar: rgb(0x303030, 1.0),
        accent: rgb(0x3584e4, 1.0),
        off: rgb(0xffffff, 0.18),
    };
}

/// The title bar the key map cells sit on now: its color, whether its own name and glyphs are
/// light (over a dark bar) or dark, and whether its window is the active one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitleBarLook {
    pub bar: Color,
    pub light_ink: bool,
    pub active: bool,
}

impl TitleBarLook {
    /// The look of a title bar whose glyphs are in `tone`, over `fill` (0xAARRGGBB) when the
    /// band has one, else the system's bar of that tone.
    pub fn of(
        tone: crate::compositor::caption::CaptionTone,
        active: bool,
        fill: Option<u32>,
    ) -> TitleBarLook {
        let light_ink = tone == crate::compositor::caption::CaptionTone::LightGlyphs;
        let bar = match fill.filter(|f| f >> 24 != 0) {
            Some(f) => rgb(f & 0xff_ffff, 1.0),
            None if light_ink => rgb(0x202020, 1.0),
            None => rgb(0xf3f3f3, 1.0),
        };
        TitleBarLook {
            bar,
            light_ink,
            active,
        }
    }

    /// The active dark bar a platform's style is drawn on by default.
    pub fn of_style(style: &TitleStyle) -> TitleBarLook {
        TitleBarLook {
            bar: style.bar,
            light_ink: crate::key_map_theme::luminance(style.bar) < 0.18,
            active: true,
        }
    }
}

/// The colors the title bar's key map cells are drawn in on a bar, each opaque and chosen
/// for contrast with the bar: words at least 4.5 to 1, lines and shapes at least 3 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitleColors {
    /// The words, the icons and the chips' words and lines: the title's own ink, dimmed a
    /// little while the window is not the active one.
    pub ink: Color,
    /// The eye's icon and words while the hints are off.
    pub quiet: Color,
    /// The switch's track while on, the pencil and the eye's line: the app's color, else
    /// the system's accent, made to stand out from the bar.
    pub accent: Color,
    /// The switch's knob while on: white on a dark accent, black on a light one.
    pub knob_on: Color,
    /// The chips' fill: a faint tint of the ink.
    pub chip_fill: Color,
}

/// `over` laid at `alpha` on `under`, as one opaque color.
fn over(over: Color, alpha: f32, under: Color) -> Color {
    let a = alpha.clamp(0.0, 1.0);
    (
        over.0 * a + under.0 * (1.0 - a),
        over.1 * a + under.1 * (1.0 - a),
        over.2 * a + under.2 * (1.0 - a),
        1.0,
    )
}

/// `ink` on `bar` at `alpha`, or as little less dim as keeps it `least` to 1 against the bar.
fn dimmed(ink: Color, alpha: f32, bar: Color, least: f32) -> Color {
    use crate::key_map_theme::contrast;
    let mut a = alpha;
    while a < 1.0 && contrast(over(ink, a, bar), bar) < least {
        a = (a + 0.05).min(1.0);
    }
    over(ink, a, bar)
}

/// The colors of the title bar's key map cells on `look`, with the app's color `app_color`
/// (0xAARRGGBB, 0 for none) and the platform's accent from `style`.
pub fn title_colors(look: &TitleBarLook, style: &TitleStyle, app_color: u32) -> TitleColors {
    use crate::key_map_theme::{contrast, title_accent};
    let base = if look.light_ink {
        (1.0, 1.0, 1.0, 1.0)
    } else {
        (0.0, 0.0, 0.0, 1.0)
    };
    // Inactive, the words dim as the title does, but never below 4.5 to 1.
    let ink = if look.active {
        base
    } else {
        dimmed(base, 0.72, look.bar, 4.5)
    };
    let quiet = dimmed(base, 0.6, look.bar, 4.5);
    let app = (app_color >> 24 != 0).then(|| rgb(app_color & 0xff_ffff, 1.0));
    let mut accent = title_accent(Some(app.unwrap_or(style.accent)), style.accent, look.bar);
    if contrast(accent, look.bar) < 3.0 {
        // Neither the app's color nor the system's accent stands out: the ink does.
        accent = ink;
    }
    let white = (1.0, 1.0, 1.0, 1.0);
    let black = (0.0, 0.0, 0.0, 1.0);
    let knob_on = if contrast(white, accent) >= contrast(black, accent) {
        white
    } else {
        black
    };
    TitleColors {
        ink,
        quiet,
        accent,
        knob_on,
        chip_fill: over(ink, 0.08, look.bar),
    }
}

/// What a title bar too narrow for every part of the buttons leaves out, in order: first the
/// shortcut chips, then the words of the switch and the eye, then the pencil's words. A
/// button whose words are left out keeps its icon, and its name stays its accessible name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Fold {
    #[default]
    Whole,
    NoChips,
    NoLabels,
    IconsOnly,
}

/// The title bar's key map cells: where each is, left to right, in client pixels, and what
/// they leave out to fit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyMapCells {
    pub cells: Vec<(KeyMapCell, ClientRect)>,
    pub fold: Fold,
    pub style: Option<TitleStyle>,
}

impl KeyMapCells {
    /// How wide each cell is at `fold`, at `k` (the scale), for `state`.
    fn widths(state: &CaptionKeyMap, style: &TitleStyle, fold: Fold, k: f32) -> [f32; 4] {
        let chips = state.hints && fold == Fold::Whole;
        let label = |n: usize, shown: bool| {
            if shown {
                style.inner * k + state.label_ems[n] * style.text_px * k
            } else {
                0.0
            }
        };
        let chip = |n: usize| {
            if chips {
                style.inner * k + state.chip_ems[n] * style.chip_px * k + 2.0 * style.chip_pad * k
            } else {
                0.0
            }
        };
        let words = fold < Fold::NoLabels;
        [
            2.0 * style.pad * k + style.track.0 * k + label(0, words) + chip(0),
            2.0 * style.pad * k + style.icon * k + label(1, words) + chip(1),
            2.0 * style.pad * k + style.icon * k + label(2, fold < Fold::IconsOnly) + chip(2),
            style.help * k,
        ]
    }

    /// The cells of a title bar laid out as `layout` at `dpi`, showing `state` in the
    /// platform's `style`: they stand at the right of the title, ending a gap before the
    /// window's buttons, leaving out what does not fit ([`Fold`]). None when even the icons
    /// alone leave less than [`sizes::NAME_ROOM`] for the window's name, or the band is too
    /// low for them: the window's own buttons never move for them.
    pub fn of(
        layout: &crate::compositor::caption::CaptionLayout,
        dpi: u32,
        state: &CaptionKeyMap,
        style: &TitleStyle,
    ) -> KeyMapCells {
        use crate::compositor::caption::scaled;
        let k = dpi as f32 / 96.0;
        let height = ((style.height * k).round() as u32).min(layout.height.saturating_sub(4));
        if height < scaled(16, dpi) {
            return KeyMapCells::default();
        }
        let gap = (style.gap * k).round() as i32;
        // In a band lower than the buttons, what is in them shrinks with them, so a button is
        // as wide as what is drawn in it.
        let inside = (height as f32 / style.height).max(0.5);
        let end = layout.buttons_left() - layout.title_end as i32;
        let name_starts = (2 * layout.padding + layout.icon) as i32;
        for fold in [Fold::Whole, Fold::NoChips, Fold::NoLabels, Fold::IconsOnly] {
            let widths = Self::widths(state, style, fold, inside).map(|w| w.ceil() as i32);
            let total: i32 = widths.iter().map(|w| w + gap).sum();
            let start = end - total + gap;
            if start < name_starts + scaled(sizes::NAME_ROOM, dpi) as i32 {
                continue;
            }
            let top = ((layout.height - height) / 2) as i32;
            let mut x = start;
            let cells = KeyMapCell::ALL
                .iter()
                .zip(widths)
                .map(|(cell, width)| {
                    let side = if *cell == KeyMapCell::Help {
                        (width as u32).min(height)
                    } else {
                        height
                    };
                    let rect = (x, top + (height - side) as i32 / 2, width as u32, side);
                    x += width + gap;
                    (*cell, rect)
                })
                .collect();
            return KeyMapCells {
                cells,
                fold,
                style: Some(*style),
            };
        }
        KeyMapCells::default()
    }

    /// The left edge of the first cell: the window's name ends a gap before it.
    pub fn left(&self) -> Option<i32> {
        self.cells.first().map(|(_, rect)| rect.0)
    }

    /// The cell a client point is on.
    pub fn at(&self, x: f64, y: f64) -> Option<KeyMapCell> {
        self.cells
            .iter()
            .find(|(_, rect)| crate::compositor::caption::in_cell(*rect, x, y))
            .map(|(cell, _)| *cell)
    }

    /// The cells drawn, at `scale`, showing `state`, in the platform's look: white words and
    /// icons, the switch, an eye that is lit while the hints show, the pencil in the app's
    /// accent, and the help. The icons are the host's own ([`Prim::Icon`]).
    pub fn prims(&self, state: &CaptionKeyMap) -> Vec<Prim> {
        match self.style {
            Some(style) => self.prims_on(state, &TitleBarLook::of_style(&style)),
            None => Vec::new(),
        }
    }

    /// The cells as drawn on the title bar `look`: every color is the bar's own ink or
    /// accent, so they read on light and dark bars, active or not ([`title_colors`]).
    pub fn prims_on(&self, state: &CaptionKeyMap, look: &TitleBarLook) -> Vec<Prim> {
        use crate::key_map_theme::PILL;
        let Some(style) = self.style else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let k = self
            .cells
            .first()
            .map_or(1.0, |(_, r)| r.3 as f32 / style.height)
            .max(0.5);
        let line = k.max(1.0);
        let colors = title_colors(look, &style, state.app_color);
        let accent = colors.accent;
        let white = colors.ink;
        let mix = |c: Color, a: f32| (c.0, c.1, c.2, a);
        let chips = state.hints && self.fold == Fold::Whole;
        let words = self.fold < Fold::NoLabels;
        let radius = |side: f32| {
            if style.radius >= PILL {
                side / 2.0
            } else {
                style.radius * k
            }
        };
        for (cell, (x, y, w, h)) in &self.cells {
            let rect = [
                *x as f32,
                *y as f32,
                (*x + *w as i32) as f32,
                (*y + *h as i32) as f32,
            ];
            let centre_y = (rect[1] + rect[3]) / 2.0;
            let mut at = rect[0] + style.pad * k;
            let (ink, n) = match cell {
                KeyMapCell::Switch => {
                    out.push(Prim::Polygon {
                        points: shape::rounded(rect, radius(rect[3] - rect[1])),
                        fill: Some(mix(white, 0.06)),
                        stroke: None,
                    });
                    let (tw, th) = (style.track.0 * k, style.track.1 * k);
                    let track = [at, centre_y - th / 2.0, at + tw, centre_y + th / 2.0];
                    // As Windows 11 draws a switch: off, an outline and a knob in the ink;
                    // on, a track of the accent and a knob that stands out from it.
                    out.push(Prim::Polygon {
                        points: shape::rounded(track, th / 2.0),
                        fill: state.on.then_some(accent),
                        stroke: Some((if state.on { accent } else { white }, line)),
                    });
                    let knob = style.knob * k;
                    let travel = tw - knob - (th - knob);
                    let kx = track[0] + (th - knob) / 2.0 + if state.on { travel } else { 0.0 };
                    out.push(Prim::Circle {
                        centre: (kx + knob / 2.0, centre_y),
                        radius: knob / 2.0,
                        fill: Some(if state.on { colors.knob_on } else { white }),
                        stroke: None,
                        dashed: false,
                    });
                    at = track[2];
                    (white, 0)
                }
                KeyMapCell::Hints => {
                    if state.hints {
                        if style.eye_underline {
                            out.push(Prim::Polygon {
                                points: shape::rounded(rect, radius(rect[3] - rect[1])),
                                fill: Some(mix(white, 0.09)),
                                stroke: Some((mix(white, 0.07), line)),
                            });
                            out.push(Prim::Line {
                                from: (rect[0] + radius(rect[3] - rect[1]), rect[3] - line),
                                to: (rect[2] - radius(rect[3] - rect[1]), rect[3] - line),
                                color: accent,
                                width: 2.0 * line,
                            });
                        } else {
                            out.push(Prim::Polygon {
                                points: shape::rounded(rect, (rect[3] - rect[1]) / 2.0),
                                fill: Some(mix(white, 0.16)),
                                stroke: None,
                            });
                        }
                    }
                    let ink = if state.hints { white } else { colors.quiet };
                    out.push(Prim::Icon {
                        rect: [
                            at,
                            centre_y - style.icon * k / 2.0,
                            at + style.icon * k,
                            centre_y + style.icon * k / 2.0,
                        ],
                        icon: TitleIcon::Eye,
                        color: ink,
                    });
                    at += style.icon * k;
                    (ink, 1)
                }
                KeyMapCell::Edit => {
                    let (fill, edge) = if state.editing {
                        (0.18, 1.0)
                    } else {
                        (0.10, 0.55)
                    };
                    out.push(Prim::Polygon {
                        points: shape::rounded(rect, radius(rect[3] - rect[1])),
                        fill: Some(mix(accent, fill)),
                        stroke: Some((mix(accent, edge), line)),
                    });
                    out.push(Prim::Icon {
                        rect: [
                            at,
                            centre_y - style.icon * k / 2.0,
                            at + style.icon * k,
                            centre_y + style.icon * k / 2.0,
                        ],
                        icon: TitleIcon::Pen,
                        color: accent,
                    });
                    at += style.icon * k;
                    (white, 2)
                }
                KeyMapCell::Help => {
                    if state.help {
                        out.push(Prim::Circle {
                            centre: ((rect[0] + rect[2]) / 2.0, centre_y),
                            radius: (rect[2] - rect[0]) / 2.0,
                            fill: Some(mix(white, 0.08)),
                            stroke: None,
                            dashed: false,
                        });
                    }
                    let side = style.icon * k;
                    let cx = (rect[0] + rect[2]) / 2.0;
                    out.push(Prim::Icon {
                        rect: [
                            cx - side / 2.0,
                            centre_y - side / 2.0,
                            cx + side / 2.0,
                            centre_y + side / 2.0,
                        ],
                        icon: TitleIcon::Help,
                        color: white,
                    });
                    continue;
                }
            };
            let shows_words = if n == 2 {
                self.fold < Fold::IconsOnly
            } else {
                words
            };
            if shows_words {
                let px = style.text_px * k;
                let width = state.label_ems[n] * px;
                at += style.inner * k;
                out.push(text(
                    [at, rect[1], at + width + 2.0, rect[3]],
                    &state.labels[n],
                    px,
                    true,
                    ink,
                    Align::Left,
                ));
                at += width;
            }
            if chips {
                let px = style.chip_px * k;
                let width = state.chip_ems[n] * px + 2.0 * style.chip_pad * k;
                at += style.inner * k;
                let chip_h = px * 1.5;
                let chip = [
                    at,
                    centre_y - chip_h / 2.0,
                    at + width,
                    centre_y + chip_h / 2.0,
                ];
                let r = if style.chip_radius >= PILL {
                    chip_h / 2.0
                } else {
                    style.chip_radius * k
                };
                out.push(Prim::Polygon {
                    points: shape::rounded(chip, r),
                    fill: Some(colors.chip_fill),
                    stroke: Some((white, line)),
                });
                out.push(text(chip, &state.chips[n], px, false, white, Align::Center));
            }
        }
        out
    }
}

impl KeyMapCells {
    /// The part of the band the cells cover, from a gap before the first to the end of the
    /// last, in client pixels: the window's name is cut there, and the cells drawn over it.
    pub fn cover(&self, dpi: u32) -> Option<(i32, i32)> {
        let gap = crate::compositor::caption::scaled(sizes::CELL_GAP, dpi) as i32;
        let (_, (x, _, _, _)) = self.cells.first()?;
        let (_, (last, _, width, _)) = self.cells.last()?;
        Some((x - gap, last + *width as i32))
    }
}

/// `prims` moved `dx` pixels to the right and `dy` down.
pub fn shifted(prims: Vec<Prim>, (dx, dy): (f32, f32)) -> Vec<Prim> {
    let at = |(x, y): (f32, f32)| (x + dx, y + dy);
    let rect = |r: [f32; 4]| [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy];
    prims
        .into_iter()
        .map(|prim| match prim {
            Prim::Rect {
                rect: r,
                fill,
                stroke,
                dashed,
            } => Prim::Rect {
                rect: rect(r),
                fill,
                stroke,
                dashed,
            },
            Prim::Circle {
                centre,
                radius,
                fill,
                stroke,
                dashed,
            } => Prim::Circle {
                centre: at(centre),
                radius,
                fill,
                stroke,
                dashed,
            },
            Prim::Line {
                from,
                to,
                color,
                width,
            } => Prim::Line {
                from: at(from),
                to: at(to),
                color,
                width,
            },
            Prim::Wedge {
                centre,
                inner,
                outer,
                start,
                sweep,
                color,
            } => Prim::Wedge {
                centre: at(centre),
                inner,
                outer,
                start,
                sweep,
                color,
            },
            Prim::Triangle { points, color } => Prim::Triangle {
                points: points.map(at),
                color,
            },
            Prim::Polygon {
                points,
                fill,
                stroke,
            } => Prim::Polygon {
                points: points.into_iter().map(at).collect(),
                fill,
                stroke,
            },
            Prim::Icon {
                rect: r,
                icon,
                color,
            } => Prim::Icon {
                rect: rect(r),
                icon,
                color,
            },
            Prim::Text {
                rect: r,
                text,
                px,
                bold,
                color,
                align,
            } => Prim::Text {
                rect: rect(r),
                text,
                px,
                bold,
                color,
                align,
            },
        })
        .collect()
}

/// Lays the key map cells onto a title bar image: `image` is premultiplied BGRA rows
/// `image_width` wide, whose band starts at column `band_start` (client x 0) and is
/// `height` rows high. The band's columns `cover` ([`KeyMapCells::cover`]) take the band's
/// own background (its first column), cutting the window's name there, and `cells` (the
/// cells drawn as premultiplied BGRA, `cover`'s width by `height`, from its left edge) go
/// over them.
pub fn cells_onto_band(
    image: &mut [u8],
    image_width: u32,
    band_start: u32,
    height: u32,
    cover: (i32, i32),
    cells: &[u8],
) {
    let (image_width, band_start) = (image_width as usize, band_start as usize);
    let width = (cover.1 - cover.0).max(0) as usize;
    if cover.0 < 0 || cells.len() < width * height as usize * 4 {
        return;
    }
    for y in 0..height as usize {
        let row = y * image_width * 4;
        let Some(base) = image.get(row + band_start * 4..row + band_start * 4 + 4) else {
            return;
        };
        let base: [u8; 4] = [base[0], base[1], base[2], base[3]];
        for x in 0..width {
            let at = row + (band_start + cover.0 as usize + x) * 4;
            let Some(pixel) = image.get_mut(at..at + 4) else {
                break;
            };
            let src = &cells[(y * width + x) * 4..(y * width + x) * 4 + 4];
            let keep = 255 - u32::from(src[3]);
            for channel in 0..4 {
                pixel[channel] =
                    (u32::from(src[channel]) + (u32::from(base[channel]) * keep + 127) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::caption::CaptionLayout;
    use crate::key_map::{marks, KeyControl, KeyMap, WASD};
    use crate::ui_language::UiLanguage;
    use crate::ui_text::key_map::{hud_text, key_map_text};

    fn game() -> KeyMap {
        KeyMap {
            package_name: "com.example.game".into(),
            on: true,
            controls: vec![
                KeyControl {
                    keys: vec![crate::keys::keycode::SPACE],
                    ..KeyControl::new(ControlKind::Tap, 0.8, 0.8)
                },
                KeyControl::new(ControlKind::Joystick, 0.2, 0.7),
            ],
            ..KeyMap::default()
        }
    }

    /// A painter whose face is wider and taller than the estimate: every character an em,
    /// lines 1.8 em, wrapped by character. The HUD must follow what the painter says.
    #[derive(Debug)]
    struct FakeMeasure;

    impl TextMeasure for FakeMeasure {
        fn width(&self, words: &str, px: f32, _bold: bool) -> f32 {
            words.chars().filter(|c| *c != '\u{2060}').count() as f32 * px
        }

        fn height(&self, words: &str, px: f32, bold: bool, width: f32) -> f32 {
            let lines = (self.width(words, px, bold) / width.max(px))
                .ceil()
                .max(1.0);
            lines * px * 1.8
        }
    }

    fn scene(marks: Vec<Mark>, editor: Option<EditorView>) -> Scene {
        Scene {
            editing: editor.is_some(),
            marks,
            note: None,
            instructions: None,
            editor,
            warning: None,
            theme: ThemeId::Sf,
            presses: Vec::new(),
            reduced_motion: false,
            legend: Vec::new(),
            help: None,
            top: 0.0,
        }
    }

    /// The highest point `prim` reaches.
    fn top_of(prim: &Prim) -> f32 {
        match prim {
            Prim::Rect { rect, .. } | Prim::Icon { rect, .. } | Prim::Text { rect, .. } => rect[1],
            Prim::Circle { centre, radius, .. } => centre.1 - radius,
            Prim::Line { from, to, .. } => from.1.min(to.1),
            Prim::Wedge { centre, outer, .. } => centre.1 - outer,
            Prim::Triangle { points, .. } => points.iter().map(|p| p.1).fold(f32::MAX, f32::min),
            Prim::Polygon { points, .. } => points.iter().map(|p| p.1).fold(f32::MAX, f32::min),
            #[allow(unreachable_patterns)]
            _ => f32::MAX,
        }
    }

    #[test]
    fn fr44_a_control_draws_as_opaque_as_set_and_not_at_all_with_its_hint_hidden() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        let size = (1000.0, 500.0);
        let alphas = |shown: &Scene| -> Vec<f32> {
            hud(shown, size, 1.0, &text, &words, &FakeMeasure)
                .prims
                .iter()
                .filter_map(|prim| match prim {
                    Prim::Text { color, .. } => Some(color.3),
                    _ => None,
                })
                .collect()
        };
        let mut map = KeyMap {
            controls: vec![KeyControl {
                keys: vec![crate::keys::keycode::SPACE],
                ..KeyControl::new(ControlKind::Tap, 0.5, 0.5)
            }],
            ..KeyMap::default()
        };
        let full = alphas(&scene(marks(&map, (0.0, 0.0), size, None), None));
        assert!(!full.is_empty());
        map.controls[0].opacity = 50;
        let half = alphas(&scene(marks(&map, (0.0, 0.0), size, None), None));
        assert_eq!(full.len(), half.len());
        for (full, half) in full.iter().zip(&half) {
            assert!((full * 0.5 - half).abs() < 1e-5);
        }
        map.controls[0].hint_hidden = true;
        let shown = scene(marks(&map, (0.0, 0.0), size, None), None);
        let empty = scene(Vec::new(), None);
        assert_eq!(
            hud(&shown, size, 1.0, &text, &words, &FakeMeasure).prims,
            hud(&empty, size, 1.0, &text, &words, &FakeMeasure).prims
        );
    }

    #[test]
    fn fr44_the_hud_never_draws_over_the_title_bar() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        let view = EditorView {
            tab: EditorTab::Keyboard,
            design: "SF".into(),
            menu: Some(vec![(None, "SF".into(), true)]),
            list: None,
            bar: BarWords::default(),
            can_undo: true,
            can_redo: true,
            profile: "Default".into(),
            profiles: 2,
            recording: false,
            folded: Folded::default(),
            scroll: Scroll::default(),
            selected: None,
        };
        let bar = 60.0;
        for theme in ThemeId::ALL {
            for editing in [true, false] {
                let mut shown = scene(Vec::new(), editing.then(|| view.clone()));
                shown.theme = theme;
                shown.top = bar;
                shown.warning = Some("warning".into());
                shown.note = Some("note".into());
                shown.legend = vec![("Ctrl+Shift+K".into(), "key map".into())];
                shown.help = Some(("help".into(), vec![("w".into(), "k".into(), false)]));
                let drawn = hud(&shown, (1920.0, 1080.0), 1.5, &text, &words, &FakeMeasure);
                assert!(!drawn.prims.is_empty());
                for prim in &drawn.prims {
                    assert!(
                        top_of(prim) >= bar,
                        "{theme:?} draws over the title bar: {prim:?}"
                    );
                }
                for (_, rect) in &drawn.buttons {
                    assert!(rect[1] >= bar, "{theme:?} has a button over the title bar");
                }
                for rect in drawn
                    .panels
                    .iter()
                    .chain(drawn.scrolls.iter().map(|s| &s.1))
                {
                    assert!(rect[1] >= bar, "{theme:?} has a panel over the title bar");
                }
            }
        }
    }

    #[test]
    fn fr44_the_editor_text_boxes_grow_to_hold_their_words() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        let view = EditorView {
            tab: EditorTab::Keyboard,
            design: String::new(),
            menu: None,
            list: None,
            bar: BarWords::default(),
            can_undo: true,
            can_redo: true,
            profile: "기본".into(),
            profiles: 1,
            recording: false,
            folded: Folded::default(),
            scroll: Scroll::default(),
            selected: Some(SelectedView {
                cells: Vec::new(),
                capturing: None,
                mode: 0,
                size: 100,
                name: String::new(),
                naming: false,
                composing: String::new(),
                opacity: 100,
                hint_hidden: false,
                kind: ControlKind::Joystick,
                keys: vec!["W".into(), "A".into(), "S".into(), "D".into()],
                pad_buttons: Vec::new(),
                pad_stick: 0,
                interval_ms: 0,
                sensitivity: 0,
                steps: Vec::new(),
            }),
        };
        let mut shown = scene(Vec::new(), Some(view));
        // The editor's keys go along the bottom in the legend.
        shown.legend = vec![
            ("Del".into(), "Delete".into()),
            ("Ctrl+Shift+E".into(), "Close editor".into()),
        ];
        for (size, scale) in [
            ((800.0, 600.0), 1.0),
            ((1280.0, 720.0), 1.5),
            ((640.0, 900.0), 2.0),
        ] {
            let drawn = hud(&shown, size, scale, &text, &words, &FakeMeasure);
            for prim in &drawn.prims {
                if let Prim::Text { rect, text, px, .. } = prim {
                    let need = FakeMeasure.height(text, *px, false, rect[2] - rect[0]);
                    assert!(
                        rect[3] - rect[1] + 0.5 >= need,
                        "{text:?} at {scale}x needs {need} px, has {}",
                        rect[3] - rect[1]
                    );
                }
            }
            // The legend along the bottom stays inside the overlay.
            let help = drawn
                .prims
                .iter()
                .find_map(|prim| match prim {
                    Prim::Text { rect, text, .. } if text.contains("Close editor") => Some(*rect),
                    _ => None,
                })
                .unwrap();
            assert!(help[3] <= size.1 && help[1] >= 0.0);
        }
    }

    #[test]
    fn fr44_korean_words_are_kept_whole_where_the_hud_wraps() {
        let kept = kept_words("저장하고 닫습니다. Esc를");
        assert_eq!(
            kept,
            "저\u{2060}장\u{2060}하\u{2060}고 닫\u{2060}습\u{2060}니\u{2060}다\u{2060}. Esc\u{2060}를"
        );
        // Two words that do not fit one line break between them, never inside one.
        assert_eq!(line_count("저장하고 닫습니다", 10.0, 50.0), 2);
        assert_eq!(kept_words("Save and close"), "Save and close");
    }

    #[test]
    fn fr44_the_editor_header_and_palette_follow_the_approved_design() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let bar = BarWords {
            profile: "PROFILE".into(),
            screen: "Screen".into(),
            basic: "Basic".into(),
            move_and_view: "Move and view".into(),
            actions: "Actions".into(),
            drag_to_place: "Drag to place".into(),
            ..BarWords::default()
        };
        let view = EditorView {
            tab: EditorTab::Keyboard,
            design: "Picked".into(),
            menu: None,
            list: Some((
                HudButton::ProfileList,
                vec![(HudButton::PickProfile(0), "Default".into(), true)],
            )),
            bar,
            can_undo: true,
            can_redo: true,
            profile: "Default".into(),
            profiles: 1,
            recording: false,
            folded: Folded::default(),
            scroll: Scroll::default(),
            selected: None,
        };
        let drawn = hud(
            &scene(Vec::new(), Some(view)),
            (1920.0, 1080.0),
            1.5,
            &text,
            &words,
            &MonospaceEstimate,
        );
        // The header's parts, each a button, and its open list.
        for button in [
            HudButton::ProfileList,
            HudButton::ProfileMenu,
            HudButton::ThemeMenu,
            HudButton::Tab(EditorTab::Keyboard),
            HudButton::Tab(EditorTab::Gamepad),
            HudButton::Undo,
            HudButton::Redo,
            HudButton::Discard,
            HudButton::Save,
            HudButton::Import,
            HudButton::Export,
            HudButton::Reset,
            HudButton::Fold(FoldPanel::Help),
            HudButton::PickProfile(0),
        ] {
            assert!(drawn.at_button(button).is_some(), "{button:?}");
        }
        // Undo and redo are icons alone: nothing written says "Undo".
        assert!(!drawn
            .prims
            .iter()
            .any(|prim| matches!(prim, Prim::Text { text, .. } if text == "Undo")));
        let said = |words: &str| {
            drawn
                .prims
                .iter()
                .any(|prim| matches!(prim, Prim::Text { text, .. } if text == words))
        };
        // The palette: its groups, every kind with its glyph, and no presets.
        for words in [
            "PROFILE",
            "Screen",
            "Basic",
            "Move and view",
            "Actions",
            "Drag to place",
        ] {
            assert!(said(words), "{words}");
        }
        for kind in ControlKind::ALL {
            assert!(drawn.at_button(HudButton::Add(kind)).is_some(), "{kind:?}");
            assert!(said(kind_glyph(kind)), "{kind:?}");
        }
        assert!(drawn
            .buttons
            .iter()
            .all(|(button, _)| !matches!(button, HudButton::NewProfile(_))));
    }

    #[test]
    fn fr44_the_design_list_starts_every_name_in_one_column_and_checks_only_the_choice() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        let view = EditorView {
            tab: EditorTab::Keyboard,
            design: "SF".into(),
            menu: Some(vec![
                (None, "SF(\u{ae30}\u{bcf8})".into(), false),
                (Some(ThemeId::Sf), "SF".into(), true),
                (Some(ThemeId::Neon), "\u{b124}\u{c628}".into(), false),
            ]),
            list: None,
            bar: BarWords::default(),
            can_undo: false,
            can_redo: false,
            profile: "Default".into(),
            profiles: 1,
            recording: false,
            folded: Folded::default(),
            scroll: Scroll::default(),
            selected: None,
        };
        let drawn = hud(
            &scene(Vec::new(), Some(view)),
            (1280.0, 720.0),
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
        );
        // The list is drawn over everything else, so its entry is the last of a name: the
        // header's selector shows the chosen design's name too. Words are drawn with their
        // Hangul kept whole.
        let left_of = |name: &str| {
            let name = kept_words(name);
            drawn
                .prims
                .iter()
                .rev()
                .find_map(|prim| match prim {
                    Prim::Text { rect, text, .. } if *text == name => Some(rect[0]),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{name}"))
        };
        let default = left_of("SF(\u{ae30}\u{bcf8})");
        assert_eq!(default, left_of("SF"));
        assert_eq!(default, left_of("\u{b124}\u{c628}"));
        let checks = drawn
            .prims
            .iter()
            .filter(|prim| matches!(prim, Prim::Text { text, .. } if text == "\u{2713}"))
            .count();
        assert_eq!(checks, 1);
    }

    /// An editor whose control of `kind` is selected, as its property panel shows it.
    fn selected_view(kind: ControlKind, tab: EditorTab) -> EditorView {
        EditorView {
            tab,
            design: "SF".into(),
            menu: None,
            list: None,
            bar: BarWords::default(),
            can_undo: false,
            can_redo: false,
            profile: "Default".into(),
            profiles: 1,
            recording: false,
            folded: Folded::default(),
            scroll: Scroll::default(),
            selected: Some(SelectedView {
                cells: ["W", "A", "S"]
                    .iter()
                    .map(|key| ("Up".to_string(), key.to_string(), false))
                    .collect(),
                capturing: None,
                mode: 0,
                size: 100,
                name: String::new(),
                naming: false,
                composing: String::new(),
                opacity: 100,
                hint_hidden: false,
                kind,
                keys: Vec::new(),
                pad_buttons: Vec::new(),
                pad_stick: 0,
                interval_ms: 100,
                sensitivity: 100,
                steps: vec!["tap".into()],
            }),
        }
    }

    #[test]
    fn fr44_the_property_panel_keeps_one_margin_and_one_grid() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        for theme in ThemeId::ALL {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                for (kind, tab) in [
                    (ControlKind::Joystick, EditorTab::Keyboard),
                    (ControlKind::Macro, EditorTab::Keyboard),
                    (ControlKind::Repeat, EditorTab::Gamepad),
                ] {
                    let mut shown = scene(Vec::new(), Some(selected_view(kind, tab)));
                    shown.theme = theme;
                    let drawn = hud(
                        &shown,
                        (3840.0, 2160.0),
                        scale,
                        &text,
                        &words,
                        &MonospaceEstimate,
                    );
                    let at = |button: HudButton| drawn.at_button(button).expect("a button");
                    let (first, done) = (at(HudButton::Duplicate), at(HudButton::Done));
                    let hint = at(HudButton::Hint);
                    let panel = drawn
                        .panels
                        .iter()
                        .copied()
                        .find(|p| p[0] < hint[0] && p[2] > hint[2] && p[1] < hint[1])
                        .expect("the property panel");
                    // The same margin at both sides and below, for every row.
                    let pad = (sizes::PANEL_PAD * scale).round();
                    for (left, right) in [(hint[0], hint[2]), (first[0], done[2])] {
                        assert_eq!(left - panel[0], pad, "{theme:?} {kind:?} at {scale}x");
                        assert!((panel[2] - right - pad).abs() <= 1.0);
                    }
                    assert!((panel[3] - done[3] - pad).abs() <= 1.0);
                    // The words over the buttons start where the buttons do.
                    let heads = drawn.prims.iter().filter_map(|prim| match prim {
                        Prim::Text {
                            rect,
                            align: Align::Left,
                            px,
                            ..
                        } if rect[0] > panel[0]
                            && rect[1] > panel[1] + 1.0
                            && rect[2] < panel[2] =>
                        {
                            Some((rect[0], *px))
                        }
                        _ => None,
                    });
                    for (left, px) in heads {
                        assert_eq!(left, hint[0], "words of {px} px");
                    }
                    // A short last row keeps the columns of the rows over it.
                    let column = |a: HudButton, b: HudButton| {
                        let (a, b) = (at(a), at(b));
                        assert_eq!((a[0], a[2]), (b[0], b[2]), "{theme:?} at {scale}x");
                    };
                    if tab == EditorTab::Gamepad {
                        column(
                            HudButton::PadButton(PAD_BUTTONS[0]),
                            HudButton::PadButton(PAD_BUTTONS[12]),
                        );
                        column(
                            HudButton::PadButton(PAD_BUTTONS[2]),
                            HudButton::PadButton(PAD_BUTTONS[14]),
                        );
                    } else {
                        column(HudButton::Capture(0), HudButton::Capture(2));
                    }
                }
            }
        }
    }

    #[test]
    fn fr44_the_property_panels_words_are_not_broken_inside_a_button() {
        for language in [UiLanguage::English, UiLanguage::Korean] {
            let text = key_map_text(language);
            let words = hud_text(language);
            for kind in ControlKind::ALL {
                let mut view = selected_view(kind, EditorTab::Keyboard);
                view.bar.duplicate = "Duplicate".into();
                view.bar.fixed = "Fixed";
                let drawn = hud(
                    &scene(Vec::new(), Some(view)),
                    (1920.0, 1080.0),
                    1.0,
                    &text,
                    &words,
                    &MonospaceEstimate,
                );
                for (button, rect) in &drawn.buttons {
                    if !matches!(
                        button,
                        HudButton::Mode(_)
                            | HudButton::Duplicate
                            | HudButton::Delete
                            | HudButton::Done
                    ) {
                        continue;
                    }
                    assert!(
                        rect[3] - rect[1] <= sizes::ROW + 1.0,
                        "{button:?} of {kind:?} wraps: {rect:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn fr44_the_panels_end_above_the_legend() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        let mut shown = scene(
            Vec::new(),
            Some(selected_view(ControlKind::Macro, EditorTab::Keyboard)),
        );
        shown.legend = (0..12)
            .map(|n| (format!("Ctrl+{n}"), "Does something".to_string()))
            .collect();
        let drawn = hud(
            &shown,
            (1280.0, 560.0),
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
        );
        let legend = *drawn.panels.last().unwrap();
        assert!(legend[3] > 500.0);
        for panel in &drawn.panels[..drawn.panels.len() - 1] {
            assert!(panel[3] < legend[1], "{panel:?} is under {legend:?}");
        }
    }

    #[test]
    fn fr44_a_lists_names_stay_on_one_line() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let mut view = selected_view(ControlKind::Tap, EditorTab::Keyboard);
            let name = "\u{ce90}\u{c8fc}\u{c5bc}(\u{ae30}\u{bcf8})";
            view.menu = Some(vec![(None, name.into(), true)]);
            view.selected = None;
            let drawn = hud(
                &scene(Vec::new(), Some(view)),
                (1920.0, 1080.0),
                scale,
                &text,
                &words,
                &FakeMeasure,
            );
            let kept = kept_words(name);
            let (rect, px) = drawn
                .prims
                .iter()
                .find_map(|prim| match prim {
                    Prim::Text { rect, text, px, .. } if *text == kept => Some((*rect, *px)),
                    _ => None,
                })
                .expect("the entry");
            assert!(
                rect[2] - rect[0] >= FakeMeasure.width(&kept, px, true) + 1.0,
                "{rect:?} at {scale}x"
            );
        }
    }

    #[test]
    fn fr44_the_bar_of_a_waiting_key_cell_is_not_covered_by_the_legend() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let mut view = selected_view(ControlKind::Tap, EditorTab::Keyboard);
        let legend = vec![("Del".to_string(), "Delete it".to_string())];
        let says = |view: &EditorView, what: &str| {
            let mut shown = scene(Vec::new(), Some(view.clone()));
            shown.legend = legend.clone();
            hud(
                &shown,
                (1920.0, 1080.0),
                1.0,
                &text,
                &words,
                &MonospaceEstimate,
            )
            .prims
            .iter()
            .any(|prim| matches!(prim, Prim::Text { text, .. } if text == what))
        };
        assert!(says(&view, "Delete it"));
        view.selected.as_mut().unwrap().capturing = Some(0);
        assert!(says(&view, words.kinds.esc_cancels));
        assert!(!says(&view, "Delete it"));
    }

    #[test]
    fn fr44_the_title_bars_buttons_have_the_same_room_at_both_sides() {
        let style = TitleStyle::WINDOWS;
        // A band lower than the buttons, as a window's is, and one with room for them.
        for height in [32, 40] {
            for dpi in [96, 120, 144, 192] {
                let layout = CaptionLayout::new(3000, height * dpi / 96, dpi, 4);
                let state = caption_state();
                let cells = KeyMapCells::of(&layout, dpi, &state, &style);
                let (_, (x, _, w, h)) = cells.cells[0];
                let k = h as f32 / style.height;
                let end = cells
                    .prims(&state)
                    .iter()
                    .filter_map(|prim| match prim {
                        Prim::Text { rect, text, .. } if *text == state.chips[0] => Some(rect[2]),
                        _ => None,
                    })
                    .next()
                    .expect("the switch's chip");
                let right = (x + w as i32) as f32 - end;
                assert!(
                    (right - style.pad * k).abs() <= 1.0,
                    "{right} of {} in a band of {height} at {dpi}",
                    style.pad * k
                );
            }
        }
    }

    #[test]
    fn fr44_the_editor_panels_fold_to_their_titles() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let view = |folded: Folded| EditorView {
            tab: EditorTab::Keyboard,
            design: String::new(),
            menu: None,
            list: None,
            bar: BarWords::default(),
            can_undo: false,
            can_redo: false,
            profile: "Default".into(),
            profiles: 1,
            recording: false,
            folded,
            scroll: Scroll::default(),
            selected: Some(SelectedView {
                cells: Vec::new(),
                capturing: None,
                mode: 0,
                size: 100,
                name: String::new(),
                naming: false,
                composing: String::new(),
                opacity: 100,
                hint_hidden: false,
                kind: ControlKind::Tap,
                keys: vec!["Q".into()],
                pad_buttons: Vec::new(),
                pad_stick: 0,
                interval_ms: 0,
                sensitivity: 0,
                steps: Vec::new(),
            }),
        };
        let drawn = |folded: Folded| {
            let mut shown = scene(Vec::new(), Some(view(folded)));
            shown.instructions = Some(text.instructions.to_string());
            hud(
                &shown,
                (1280.0, 720.0),
                1.0,
                &text,
                &words,
                &MonospaceEstimate,
            )
        };
        let open = drawn(Folded::default());
        for part in [FoldPanel::Palette, FoldPanel::Properties, FoldPanel::Help] {
            assert!(open.at_button(HudButton::Fold(part)).is_some(), "{part:?}");
        }
        assert!(open.at_button(HudButton::Add(ControlKind::Tap)).is_some());
        assert!(open.at_button(HudButton::Delete).is_some());
        let folded = drawn(Folded {
            palette: true,
            properties: true,
            help: true,
            all: false,
        });
        assert!(folded.at_button(HudButton::Add(ControlKind::Tap)).is_none());
        assert!(folded.at_button(HudButton::Delete).is_none());
        let help = text_of_help(&text);
        assert!(!folded
            .prims
            .iter()
            .any(|prim| matches!(prim, Prim::Text { text: drawn, .. } if *drawn == help)));
        // Each folded part keeps the button that opens it again.
        for part in [FoldPanel::Palette, FoldPanel::Properties, FoldPanel::Help] {
            let rect = folded.at_button(HudButton::Fold(part)).unwrap();
            assert!(folded.on_panel(((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0)));
        }
        // The bar's toggle hides every panel and the help, and shows them again.
        let hidden = drawn(Folded {
            all: true,
            ..Folded::default()
        });
        assert!(hidden.at_button(HudButton::Fold(FoldPanel::All)).is_some());
        assert!(hidden.at_button(HudButton::Add(ControlKind::Tap)).is_none());
        assert!(hidden.at_button(HudButton::Delete).is_none());
        assert!(hidden.at_button(HudButton::Fold(FoldPanel::Help)).is_none());
    }

    #[test]
    fn fr44_the_editor_panels_stay_inside_a_short_window_and_scroll() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        let view = |scroll: Scroll| EditorView {
            tab: EditorTab::Keyboard,
            design: String::new(),
            menu: None,
            list: None,
            bar: BarWords::default(),
            can_undo: false,
            can_redo: false,
            profile: "기본".into(),
            profiles: 1,
            recording: false,
            selected: Some(SelectedView {
                cells: Vec::new(),
                capturing: None,
                mode: 0,
                size: 100,
                name: String::new(),
                naming: false,
                composing: String::new(),
                opacity: 100,
                hint_hidden: false,
                kind: ControlKind::Macro,
                keys: vec!["Q".into()],
                pad_buttons: Vec::new(),
                pad_stick: 0,
                interval_ms: 0,
                sensitivity: 0,
                steps: (0..8).map(|n| format!("tap {n}")).collect(),
            }),
            folded: Folded::default(),
            scroll,
        };
        let size = (1000.0, 300.0);
        let drawn = |scroll: Scroll| {
            hud(
                &scene(Vec::new(), Some(view(scroll))),
                size,
                1.0,
                &text,
                &words,
                &FakeMeasure,
            )
        };
        let top = drawn(Scroll::default());
        for panel in &top.panels {
            assert!(panel[3] <= size.1, "{panel:?} runs off the window");
        }
        for (_, rect) in &top.buttons {
            assert!(rect[3] <= size.1, "{rect:?} runs off the window");
        }
        let palette = top
            .scrolls
            .iter()
            .find(|(part, _, _)| *part == FoldPanel::Palette)
            .copied()
            .expect("the palette scrolls");
        assert!(top
            .scrolls
            .iter()
            .any(|(part, _, _)| *part == FoldPanel::Properties));
        assert!(top.at_button(HudButton::Add(ControlKind::Tap)).is_some());
        // The presets are in the profiles' menu now, as the approved design has them; the
        // palette ends with its last kind.
        assert!(top.at_button(HudButton::Add(ControlKind::Macro)).is_none());
        // Scrolled to the end, the last row shows and the first does not.
        let end = drawn(Scroll {
            palette: palette.2,
            properties: 0.0,
        });
        assert!(end.at_button(HudButton::Add(ControlKind::Macro)).is_some());
        assert!(end.at_button(HudButton::Add(ControlKind::Tap)).is_none());
        // Scrolling past the end stays at the end.
        assert_eq!(
            drawn(Scroll {
                palette: palette.2 * 10.0,
                properties: 0.0,
            }),
            end
        );
    }

    fn text_of_help(text: &KeyMapText) -> String {
        kept_words(text.instructions)
    }

    #[test]
    fn fr44_the_hud_is_one_list_of_primitives_every_host_draws() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let marks = marks(&game(), (0.0, 0.0), (1000.0, 500.0), None);
        let drawn = hud(
            &scene(marks.clone(), None),
            (1000.0, 500.0),
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
        );
        // The same scene gives the same list: nothing is left to a host to decide.
        assert_eq!(
            drawn,
            hud(
                &scene(marks, None),
                (1000.0, 500.0),
                1.0,
                &text,
                &words,
                &MonospaceEstimate
            )
        );
        assert!(drawn.buttons.is_empty());
        assert!(drawn
            .prims
            .iter()
            .any(|prim| matches!(prim, Prim::Text { text, .. } if text == "Space")));
        // The CPU painter draws the list: the pixels under the tap's mark are not empty.
        let pixels =
            crate::key_map_overlay::paint_prims(&drawn.prims, (1000, 500), &mut |_, _, _, _| None);
        let at = ((400 * 1000) + 800) * 4;
        assert!(pixels[at + 3] > 0);
    }

    #[test]
    fn fr44_the_hud_uses_the_approved_colors_and_corner_brackets() {
        assert_eq!(colors::ACCENT, rgb(0x7ea6ff, 1.0));
        assert_eq!(colors::ACCENT_LIGHT, rgb(0xa9c2ff, 1.0));
        assert_eq!(colors::GROUND, rgb(0x0b0e15, 1.0));
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let marks = marks(&game(), (0.0, 0.0), (1000.0, 500.0), None);
        let tap = mark_prims(
            &marks[0],
            false,
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
            ThemeId::Sf.theme(),
            None,
        );
        let bracket_lines = tap
            .iter()
            .filter(|prim| matches!(prim, Prim::Line { color, width, .. } if *color == colors::ACCENT && *width == sizes::BRACKET))
            .count();
        assert_eq!(bracket_lines, 4);
        assert!(tap.iter().any(|prim| matches!(prim, Prim::Rect { stroke: Some((_, width)), .. } if *width == sizes::LINE)));
    }

    #[test]
    fn fr44_a_pressed_control_lights() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let mut marks = marks(&game(), (0.0, 0.0), (1000.0, 500.0), None);
        let quiet = mark_prims(
            &marks[0],
            false,
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
            ThemeId::Sf.theme(),
            None,
        );
        marks[0].lit = true;
        let lit = mark_prims(
            &marks[0],
            false,
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
            ThemeId::Sf.theme(),
            None,
        );
        // SF's held look fills the control and lights its outline.
        let p = &ThemeId::Sf.theme().palette;
        let held = |prims: &[Prim]| {
            prims.iter().any(|prim| match prim {
                Prim::Rect {
                    fill: Some(fill),
                    stroke: Some((line, _)),
                    ..
                }
                | Prim::Polygon {
                    fill: Some(fill),
                    stroke: Some((line, _)),
                    ..
                } => *fill == p.pressed && *line == p.lit,
                _ => false,
            })
        };
        assert!(!held(&quiet));
        assert!(held(&lit));
    }

    #[test]
    fn fr44_a_joystick_says_how_it_works_under_its_ring() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let mut marks = marks(&game(), (0.0, 0.0), (1000.0, 500.0), None);
        let joystick = &mut marks[1];
        joystick.mode = "Fixed".into();
        let drawn = mark_prims(
            joystick,
            true,
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
            ThemeId::Sf.theme(),
            None,
        );
        let caption = format!("{} \u{b7} Fixed", text.joystick.to_uppercase());
        let under = drawn.iter().find_map(|prim| match prim {
            Prim::Text { rect, text, .. } if *text == caption => Some(*rect),
            _ => None,
        });
        assert!(under.expect("the caption")[1] > joystick.centre.1 + joystick.radius);
    }

    #[test]
    fn fr44_the_joystick_lights_the_pressed_side_and_moves_its_knob() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let mut marks = marks(&game(), (0.0, 0.0), (1000.0, 500.0), None);
        let joystick = &mut marks[1];
        assert_eq!(joystick.sides, vec!["W", "A", "S", "D"]);
        assert_eq!(WASD.len(), 4);
        joystick.lit = true;
        joystick.pressed_sides = [false, false, false, true];
        joystick.knob = (1.0, 0.0);
        let drawn = mark_prims(
            joystick,
            false,
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
            ThemeId::Sf.theme(),
            None,
        );
        // One wedge, toward the right.
        let wedges: Vec<f32> = drawn
            .iter()
            .filter_map(|prim| match prim {
                Prim::Wedge { start, sweep, .. } => Some(start + sweep / 2.0),
                _ => None,
            })
            .collect();
        assert_eq!(wedges.len(), 1);
        assert!(wedges[0].abs() < 1e-5);
        // The D letter is drawn white; the others are not. SF writes every letter bold.
        assert!(drawn.iter().any(|prim| matches!(prim, Prim::Text { text, bold: true, color, .. } if text == "D" && *color == colors::WHITE)));
        assert!(drawn
            .iter()
            .any(|prim| matches!(prim, Prim::Text { text, color, .. } if text == "W" && *color != colors::WHITE)));
        // The knob stands right of the centre.
        let knob = drawn.iter().rev().find_map(|prim| match prim {
            Prim::Circle {
                centre,
                fill: Some(fill),
                ..
            } if *fill == colors::ACCENT_FILL => Some(*centre),
            _ => None,
        });
        let centre = joystick.centre;
        assert!(knob.unwrap().0 > centre.0 && (knob.unwrap().1 - centre.1).abs() < 1e-3);
    }

    #[test]
    fn fr44_the_editor_panels_have_their_buttons_where_they_are_drawn() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let view = EditorView {
            tab: EditorTab::Keyboard,
            design: String::new(),
            menu: None,
            list: None,
            bar: BarWords::default(),
            can_undo: true,
            can_redo: false,
            profile: "Default".into(),
            profiles: 2,
            recording: false,
            folded: Folded::default(),
            scroll: Scroll::default(),
            selected: Some(SelectedView {
                cells: Vec::new(),
                capturing: None,
                mode: 0,
                size: 100,
                name: String::new(),
                naming: false,
                composing: String::new(),
                opacity: 100,
                hint_hidden: false,
                kind: ControlKind::Macro,
                keys: vec!["Q".into()],
                pad_buttons: Vec::new(),
                pad_stick: 0,
                interval_ms: 0,
                sensitivity: 0,
                steps: vec!["tap".into()],
            }),
        };
        let drawn = hud(
            &scene(Vec::new(), Some(view)),
            (1280.0, 720.0),
            1.0,
            &text,
            &words,
            &MonospaceEstimate,
        );
        let find = |id: HudButton| {
            drawn
                .buttons
                .iter()
                .find(|(b, _)| *b == id)
                .map(|(_, r)| *r)
        };
        for id in [
            // The approved header has the profile selector and the profiles' menu in place of
            // the next-profile button and the preset buttons.
            HudButton::ProfileList,
            HudButton::ProfileMenu,
            HudButton::Undo,
            HudButton::Save,
            HudButton::Discard,
            HudButton::Add(ControlKind::Macro),
            HudButton::RecordKeyStep,
            HudButton::AddTapStep,
            HudButton::Delete,
        ] {
            let rect = find(id).unwrap_or_else(|| panic!("{id:?}"));
            let middle = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
            assert_eq!(drawn.at(middle), Some(id));
        }
        // Redo has nothing to redo: drawn, but no button to press.
        assert_eq!(find(HudButton::Redo), None);
    }

    #[test]
    fn fr44_the_title_bar_has_the_key_map_cells_left_of_the_buttons() {
        let layout = CaptionLayout::new(1200, 32, 96, 4);
        let state = caption_state();
        let cells = KeyMapCells::of(&layout, 96, &state, &TitleStyle::WINDOWS);
        let kinds: Vec<KeyMapCell> = cells.cells.iter().map(|(cell, _)| *cell).collect();
        assert_eq!(
            kinds,
            vec![
                KeyMapCell::Switch,
                KeyMapCell::Hints,
                KeyMapCell::Edit,
                KeyMapCell::Help
            ]
        );
        let (x, y, w, h) = cells.cells[3].1;
        assert!(x + w as i32 <= layout.buttons_left());
        assert_eq!(
            cells.at(f64::from(x) + 2.0, f64::from(y + h as i32 / 2)),
            Some(KeyMapCell::Help)
        );
        let (x, y, _, h) = cells.cells[0].1;
        assert_eq!(
            cells.at(f64::from(x) + 2.0, f64::from(y + h as i32 / 2)),
            Some(KeyMapCell::Switch)
        );
        assert!(!cells.prims(&state).is_empty());
    }

    #[test]
    fn fr44_the_title_bar_switch_and_chips_stand_out_on_light_and_dark_bars() {
        use crate::compositor::caption::CaptionTone;
        use crate::key_map_theme::contrast;
        let layout = CaptionLayout::new(1600, 32, 96, 4);
        for style in [TitleStyle::WINDOWS, TitleStyle::MACOS, TitleStyle::GNOME] {
            for tone in [CaptionTone::LightGlyphs, CaptionTone::DarkGlyphs] {
                for active in [true, false] {
                    for app in [0, 0xffff_ee00, 0xff00_1040, 0xff4c_c2ff] {
                        let look = TitleBarLook::of(tone, active, None);
                        let c = title_colors(&look, &style, app);
                        let what = format!("{tone:?}, active {active}, app {app:08x}");
                        assert!(contrast(c.ink, look.bar) >= 4.5, "words, {what}");
                        assert!(contrast(c.ink, c.chip_fill) >= 4.5, "chip words, {what}");
                        assert!(contrast(c.quiet, look.bar) >= 4.5, "quiet eye, {what}");
                        assert!(contrast(c.accent, look.bar) >= 3.0, "track on, {what}");
                        assert!(contrast(c.knob_on, c.accent) >= 3.0, "knob on, {what}");
                        // Off, the switch is an outline and a knob in the ink.
                        let mut state = caption_state();
                        state.on = false;
                        state.app_color = app;
                        let cells = KeyMapCells::of(&layout, 96, &state, &style);
                        let drawn = cells.prims_on(&state, &look);
                        assert!(drawn.iter().any(|p| matches!(
                            p,
                            Prim::Polygon { fill: None, stroke: Some((ink, _)), .. } if *ink == c.ink
                        )));
                        assert!(drawn.iter().any(|p| matches!(
                            p,
                            Prim::Text { text, color, .. } if text == "Ctrl+Shift+K" && *color == c.ink
                        )));
                    }
                }
            }
        }
    }

    fn caption_state() -> CaptionKeyMap {
        CaptionKeyMap {
            on: true,
            hints: true,
            editing: false,
            help: false,
            profile: "Default".into(),
            labels: [
                "Key mapping".into(),
                "Hints".into(),
                "Edit key mapping".into(),
                "Help".into(),
            ],
            chips: [
                "Ctrl+Shift+K".into(),
                "Ctrl+Shift+H".into(),
                "Ctrl+Shift+E".into(),
            ],
            label_ems: [6.6, 3.0, 9.6, 2.4],
            chip_ems: [7.2; 3],
            app_color: 0,
        }
    }

    #[test]
    fn fr44_the_title_bar_folds_chips_then_words_before_it_drops_the_buttons() {
        let state = caption_state();
        let wide = KeyMapCells::of(
            &CaptionLayout::new(1600, 32, 96, 4),
            96,
            &state,
            &TitleStyle::WINDOWS,
        );
        assert_eq!(wide.fold, Fold::Whole);
        let narrower = KeyMapCells::of(
            &CaptionLayout::new(620, 32, 96, 4),
            96,
            &state,
            &TitleStyle::WINDOWS,
        );
        assert!(narrower.fold > Fold::Whole, "{:?}", narrower.fold);
        assert_eq!(narrower.cells.len(), 4);
        // With the hints off no chip shows, so the words fit sooner.
        let quiet = CaptionKeyMap {
            hints: false,
            ..state
        };
        let quiet = KeyMapCells::of(
            &CaptionLayout::new(1600, 32, 96, 4),
            96,
            &quiet,
            &TitleStyle::WINDOWS,
        );
        assert!(quiet.cells[0].1 .2 < wide.cells[0].1 .2);
    }

    #[test]
    fn fr44_a_narrow_title_bar_drops_the_key_map_cells() {
        let layout = CaptionLayout::new(360, 32, 96, 4);
        assert!(
            KeyMapCells::of(&layout, 96, &caption_state(), &TitleStyle::WINDOWS)
                .cells
                .is_empty()
        );
        let wide = CaptionLayout::new(1200, 32, 96, 4);
        assert_eq!(
            wide.button_rect(crate::compositor::caption::CaptionButton::Close),
            CaptionLayout::new(1200, 32, 96, 4)
                .button_rect(crate::compositor::caption::CaptionButton::Close)
        );
    }

    #[test]
    fn fr44_the_title_bar_cells_cover_the_name_and_keep_the_buttons() {
        let layout = crate::compositor::caption::CaptionLayout::new(1200, 31, 96, 0);
        let cells = KeyMapCells::of(&layout, 96, &caption_state(), &TitleStyle::WINDOWS);
        let (left, right) = cells.cover(96).unwrap();
        assert!(right <= layout.buttons_left());
        let (width, height) = (1201u32, layout.height);
        // A band of one color with "name" pixels where the cells go.
        let mut image = vec![0u8; (width * height * 4) as usize];
        for pixel in image.chunks_mut(4) {
            pixel.copy_from_slice(&[10, 20, 30, 255]);
        }
        let name_at = ((left + 2) as usize + 1) * 4;
        image[name_at..name_at + 4].copy_from_slice(&[255, 255, 255, 255]);
        let cover_width = (right - left) as usize;
        let clear = vec![0u8; cover_width * height as usize * 4];
        cells_onto_band(&mut image, width, 1, height, (left, right), &clear);
        assert_eq!(&image[name_at..name_at + 4], &[10, 20, 30, 255]);
        let moved = shifted(
            vec![Prim::Line {
                from: (1.0, 2.0),
                to: (3.0, 4.0),
                color: colors::ACCENT,
                width: 1.0,
            }],
            (10.0, 0.0),
        );
        assert!(matches!(
            moved[0],
            Prim::Line {
                from: (11.0, 2.0),
                ..
            }
        ));
    }
}
