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
    pub const ROW: f32 = 24.0;
    pub const PANEL_TEXT: f32 = 11.0;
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
            fill: Some(colors::ACCENT),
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
}

/// A laid out HUD: what to draw, in order, and where its buttons are.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hud {
    pub prims: Vec<Prim>,
    pub buttons: Vec<(HudButton, [f32; 4])>,
    /// The editor's panels: a press there never reaches the controls under them.
    pub panels: Vec<[f32; 4]>,
    /// The panels whose body scrolls, where the body shows and how far it can scroll, in
    /// pixels.
    pub scrolls: Vec<(FoldPanel, [f32; 4], f32)>,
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
    match kind {
        ControlKind::Tap => text.tap,
        ControlKind::Hold => text.hold,
        ControlKind::Joystick => text.joystick,
        ControlKind::Swipe => text.swipe,
        ControlKind::Repeat => text.repeat,
        ControlKind::MouseView => text.mouse_view,
        ControlKind::Macro => hud.macro_kind,
    }
    .to_uppercase()
}

/// A control's mark over the game, at `scale`.
pub fn mark_prims(
    mark: &Mark,
    editing: bool,
    scale: f32,
    text_of: &KeyMapText,
    hud: &HudText,
    measure: &dyn TextMeasure,
) -> Vec<Prim> {
    let mut out = Vec::new();
    let line = sizes::LINE * scale;
    let lit = mark.lit && !editing;
    let outline = if editing && mark.conflict {
        colors::WARN
    } else if lit {
        colors::WHITE
    } else if !mark.assigned {
        colors::BAD
    } else if mark.selected {
        colors::ACCENT
    } else {
        colors::ACCENT_LINE
    };
    let bracket = if lit { colors::WHITE } else { colors::ACCENT };
    let (cx, cy) = mark.centre;
    if let Some(end) = mark.swipe_end {
        out.push(Prim::Line {
            from: mark.centre,
            to: end,
            color: colors::ACCENT_LINE,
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
            color: colors::ACCENT_LIGHT,
        });
    }
    match mark.kind {
        ControlKind::Joystick => {
            let radius = mark.radius;
            out.push(Prim::Circle {
                centre: mark.centre,
                radius,
                fill: Some(colors::CONTROL),
                stroke: Some((outline, if mark.selected { 2.0 * line } else { line })),
                dashed: false,
            });
            // Up, left, down, right: the angles they point to, clockwise from the right.
            let angles = [
                -std::f32::consts::FRAC_PI_2,
                std::f32::consts::PI,
                std::f32::consts::FRAC_PI_2,
                0.0,
            ];
            for (side, angle) in angles.iter().enumerate() {
                let pressed = mark.pressed_sides[side] && !editing;
                if pressed {
                    out.push(Prim::Wedge {
                        centre: mark.centre,
                        inner: radius * 0.55,
                        outer: radius,
                        start: angle - std::f32::consts::FRAC_PI_4,
                        sweep: std::f32::consts::FRAC_PI_2,
                        color: colors::WEDGE,
                    });
                }
                let (ux, uy) = (angle.cos(), angle.sin());
                let tip = (cx + ux * radius * 0.94, cy + uy * radius * 0.94);
                let base = radius * 0.84;
                let half = radius * 0.07;
                out.push(Prim::Triangle {
                    points: [
                        tip,
                        (cx + ux * base - uy * half, cy + uy * base + ux * half),
                        (cx + ux * base + uy * half, cy + uy * base - ux * half),
                    ],
                    color: if pressed {
                        colors::WHITE
                    } else {
                        rgb(0xa9c2ff, 0.6)
                    },
                });
                if let Some(letter) = mark.sides.get(side) {
                    let at = (cx + ux * radius * 0.66, cy + uy * radius * 0.66);
                    let px = (radius * 0.2).clamp(10.0 * scale, 16.0 * scale);
                    out.push(text(
                        [at.0 - px * 1.5, at.1 - px, at.0 + px * 1.5, at.1 + px],
                        letter,
                        px,
                        pressed,
                        if pressed {
                            colors::WHITE
                        } else {
                            colors::TEXT_2
                        },
                        Align::Center,
                    ));
                }
            }
            let knob = (
                cx + mark.knob.0 * radius * 0.45,
                cy + mark.knob.1 * radius * 0.45,
            );
            out.push(Prim::Circle {
                centre: knob,
                radius: radius * 0.26,
                fill: Some(colors::ACCENT_FILL),
                stroke: Some((if lit { colors::WHITE } else { colors::ACCENT }, line)),
                dashed: false,
            });
            if mark.sides.is_empty() {
                // A joystick a stick works shows the stick on its knob.
                let px = sizes::SMALL_TEXT * scale;
                out.push(text(
                    [knob.0 - radius, knob.1 - px, knob.0 + radius, knob.1 + px],
                    &mark.detail,
                    px,
                    false,
                    colors::ACCENT_LIGHT,
                    Align::Center,
                ));
            }
        }
        ControlKind::MouseView => {
            out.push(Prim::Circle {
                centre: mark.centre,
                radius: mark.radius,
                fill: Some(if editing {
                    colors::CONTROL
                } else {
                    rgb(0x7ea6ff, 0.04)
                }),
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
                    color: colors::ACCENT,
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
                colors::TEXT,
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
                &format!("{} {}", kind_word(text_of, hud, mark.kind), mark.detail),
                small,
                false,
                colors::ACCENT_LIGHT,
                Align::Center,
            ));
        }
        kind => {
            let half = mark.radius.max(sizes::MARK_MIN * scale);
            let rect = [cx - half, cy - half, cx + half, cy + half];
            if lit {
                out.push(Prim::Rect {
                    rect: [rect[0] - 2.0, rect[1] - 2.0, rect[2] + 2.0, rect[3] + 2.0],
                    fill: None,
                    stroke: Some((colors::GLOW, 4.0 * scale)),
                    dashed: false,
                });
            }
            out.push(Prim::Rect {
                rect,
                fill: Some(if kind == ControlKind::Macro {
                    rgb(0x7ea6ff, 0.12)
                } else {
                    colors::CONTROL
                }),
                stroke: Some((outline, if mark.selected { 2.0 * line } else { line })),
                dashed: false,
            });
            if kind == ControlKind::Hold {
                // A hold's double line.
                let inset = 3.0 * scale;
                out.push(Prim::Rect {
                    rect: [
                        rect[0] + inset,
                        rect[1] + inset,
                        rect[2] - inset,
                        rect[3] - inset,
                    ],
                    fill: None,
                    stroke: Some((outline, line)),
                    dashed: false,
                });
            }
            out.extend(brackets(rect, bracket, scale));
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
                true,
                if lit { colors::WHITE } else { colors::TEXT },
                Align::Center,
            ));
            let under = if mark.detail.is_empty() {
                kind_word(text_of, hud, kind)
            } else {
                format!("{} {}", kind_word(text_of, hud, kind), mark.detail)
            };
            let backing = (drawn_width(measure, &under, small, false) + 8.0 * scale)
                .min(rect[2] - rect[0] + 2.0 * half);
            out.push(Prim::Rect {
                rect: [
                    cx - backing / 2.0,
                    cy + px * 0.5,
                    cx + backing / 2.0,
                    cy + px * 0.5 + small * LINE_HEIGHT,
                ],
                fill: Some(colors::PANEL),
                stroke: None,
                dashed: false,
            });
            if editing && mark.selected {
                // The handle that resizes the control, on its corner.
                let side = 7.0 * scale;
                out.push(Prim::Rect {
                    rect: [
                        rect[2] - side / 2.0,
                        rect[3] - side / 2.0,
                        rect[2] + side / 2.0,
                        rect[3] + side / 2.0,
                    ],
                    fill: Some(colors::ACCENT),
                    stroke: Some((colors::INK, line)),
                    dashed: false,
                });
            }
            out.push(text(
                [
                    rect[0] - half,
                    cy + px * 0.5,
                    rect[2] + half,
                    cy + px * 0.5 + small * LINE_HEIGHT,
                ],
                &under,
                small,
                false,
                colors::ACCENT_LIGHT,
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
                out.push(Prim::Rect {
                    rect: badge,
                    fill: Some(colors::WARN),
                    stroke: None,
                    dashed: false,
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
                let side = 8.0 * scale;
                out.push(Prim::Rect {
                    rect: [
                        rect[2] - side / 2.0,
                        rect[3] - side / 2.0,
                        rect[2] + side / 2.0,
                        rect[3] + side / 2.0,
                    ],
                    fill: Some(colors::ACCENT),
                    stroke: Some((colors::INK, line)),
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
            stroke: Some((colors::WARN, line)),
            dashed: false,
        });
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
    let line = sizes::LINE * scale;
    let (fill, stroke, ink) = match (on, enabled) {
        (_, false) => (None, colors::RULE, colors::TEXT_3),
        (true, true) => (
            Some(colors::ACCENT_FILL),
            colors::ACCENT_LINE,
            colors::ACCENT_LIGHT,
        ),
        (false, true) => (None, colors::RULE, colors::TEXT_2),
    };
    hud.prims.push(Prim::Rect {
        rect,
        fill,
        stroke: Some((stroke, line)),
        dashed: false,
    });
    hud.prims.push(text(
        [
            rect[0] + 6.0 * scale,
            rect[1],
            rect[2] - 6.0 * scale,
            rect[3],
        ],
        words,
        sizes::PANEL_TEXT * scale,
        on,
        ink,
        Align::Center,
    ));
    if enabled {
        hud.buttons.push((id, rect));
    }
}

/// How high a panel's title row is for `title` in a panel `width` wide, with room for its fold
/// button: one row, or as many lines as the title wraps to.
fn title_height(measure: &dyn TextMeasure, title: &str, width: f32, scale: f32) -> f32 {
    let row = sizes::ROW * scale;
    if title.is_empty() {
        return 0.0;
    }
    let room = width - 8.0 * scale - row;
    (drawn_height(
        measure,
        &format!("// {title}"),
        sizes::PANEL_TEXT * scale,
        true,
        room,
    ) + 6.0 * scale)
        .max(row)
}

/// A panel's frame with its brackets and its title, and with `fold` the button in its top
/// right corner that folds it to its title or opens it again.
fn panel(
    hud: &mut Hud,
    measure: &dyn TextMeasure,
    rect: [f32; 4],
    title: &str,
    fold: Option<(FoldPanel, bool)>,
    scale: f32,
) {
    let row = sizes::ROW * scale;
    hud.prims.push(Prim::Rect {
        rect,
        fill: Some(colors::PANEL),
        stroke: Some((colors::ACCENT_DIM, sizes::LINE * scale)),
        dashed: false,
    });
    hud.prims.extend(brackets(rect, colors::ACCENT, scale));
    if !title.is_empty() {
        let width = rect[2] - rect[0];
        hud.prims.push(text(
            [
                rect[0] + 8.0 * scale,
                rect[1],
                rect[2] - row,
                rect[1] + title_height(measure, title, width, scale),
            ],
            &format!("// {title}"),
            sizes::PANEL_TEXT * scale,
            true,
            colors::ACCENT_LIGHT,
            Align::Left,
        ));
    }
    if let Some((part, folded)) = fold {
        let button = [rect[2] - row, rect[1], rect[2], rect[1] + row];
        let sign = match (part, folded) {
            (FoldPanel::Help, _) => "\u{00d7}",
            (_, true) => "\u{25b8}",
            (_, false) => "\u{25be}",
        };
        hud.prims.push(text(
            button,
            sign,
            sizes::PANEL_TEXT * 1.2 * scale,
            true,
            colors::ACCENT_LIGHT,
            Align::Center,
        ));
        hud.buttons.push((HudButton::Fold(part), button));
    }
}
/// The editor's panels in an overlay `size` wide and high: the bar across the top, the palette
/// on the left and the selected control's properties on the right. The rectangles the panels
/// cover come back too, so a press there never reaches the controls under them.
pub fn editor_panels(
    view: &EditorView,
    size: (f32, f32),
    scale: f32,
    text_of: &KeyMapText,
    words: &HudText,
    hud: &mut Hud,
    measure: &dyn TextMeasure,
) -> Vec<[f32; 4]> {
    let m = sizes::MARGIN * scale;
    let row = sizes::ROW * scale;
    let gap = 4.0 * scale;
    let mut covered = Vec::new();
    // The bar: profile chip, undo, redo, the two tabs, save, discard.
    let bar = [m, m, size.0 - m, m + sizes::BAR_HEIGHT * scale];
    panel(hud, measure, bar, "", None, scale);
    covered.push(bar);
    let inner_top = bar[1] + 3.0 * scale;
    let inner_bottom = bar[3] - 3.0 * scale;
    // A button of the bar is as wide as its words need, at the least its usual width.
    let fits = |least: f32, label: &str| {
        least.max(drawn_width(measure, label, sizes::PANEL_TEXT, true) + 14.0)
    };
    let mut x = bar[0] + 6.0 * scale;
    let mut next = |width: f32| {
        let rect = [x, inner_top, x + width * scale, inner_bottom];
        x += width * scale + gap;
        rect
    };
    let profile = format!("{} \u{25b8} {}", words.profile, view.profile);
    button(
        hud,
        HudButton::NextProfile,
        next(170.0),
        &profile,
        true,
        view.profiles > 1,
        scale,
    );
    button(
        hud,
        HudButton::Undo,
        next(fits(64.0, words.undo)),
        words.undo,
        false,
        view.can_undo,
        scale,
    );
    button(
        hud,
        HudButton::Redo,
        next(fits(64.0, words.redo)),
        words.redo,
        false,
        view.can_redo,
        scale,
    );
    button(
        hud,
        HudButton::Tab(EditorTab::Keyboard),
        next(fits(76.0, words.keys_tab)),
        words.keys_tab,
        view.tab == EditorTab::Keyboard,
        true,
        scale,
    );
    button(
        hud,
        HudButton::Tab(EditorTab::Gamepad),
        next(fits(76.0, words.pad_tab)),
        words.pad_tab,
        view.tab == EditorTab::Gamepad,
        true,
        scale,
    );
    // Hides every panel but the bar, and the help, or shows them again.
    button(
        hud,
        HudButton::Fold(FoldPanel::All),
        next(fits(32.0, "\u{25a4}")),
        if view.folded.all {
            "\u{25a1}"
        } else {
            "\u{25a4}"
        },
        view.folded.all,
        true,
        scale,
    );
    let mut right = bar[2] - 6.0 * scale;
    let mut from_right = |width: f32| {
        let rect = [right - width * scale, inner_top, right, inner_bottom];
        right -= width * scale + gap;
        rect
    };
    button(
        hud,
        HudButton::Save,
        from_right(fits(84.0, words.save)),
        words.save,
        true,
        true,
        scale,
    );
    button(
        hud,
        HudButton::Discard,
        from_right(fits(84.0, words.discard)),
        words.discard,
        false,
        true,
        scale,
    );

    if view.folded.all {
        return covered;
    }
    // The palette: a control of each kind, then a new profile from each preset. Each row is
    // as high as its words need, and the panel as high as its rows.
    let width = sizes::PANEL_WIDTH * scale;
    let top = bar[3] + m;
    // The panels stay inside the overlay: a body that does not fit scrolls.
    let limit = (size.1 - m - row * 0.5).max(top + row);
    let px = sizes::PANEL_TEXT * scale;
    // A button's words sit 6 px in from its sides, and the button 6 px in from the panel's.
    let fit = |label: &str, cell: f32| -> f32 {
        (drawn_height(measure, label, px, true, cell - 12.0 * scale) + 6.0 * scale).max(row)
    };
    let header = format!("// {}", words.new_profile);
    let header_height =
        (drawn_height(measure, &header, px, true, width - 16.0 * scale) + 6.0 * scale).max(row);
    let mut entries: Vec<(Option<HudButton>, String, f32)> = Vec::new();
    for kind in ControlKind::ALL {
        let label = kind_word(text_of, words, kind);
        let height = fit(&label, width - 12.0 * scale);
        entries.push((Some(HudButton::Add(kind)), label, height));
    }
    entries.push((None, header, header_height));
    for preset in Preset::ALL {
        let label = preset_word(words, preset).to_string();
        let height = fit(&label, width - 12.0 * scale);
        entries.push((Some(HudButton::NewProfile(preset)), label, height));
    }
    let folded = view.folded.palette;
    let palette_title = title_height(measure, words.controls, width, scale);
    let content = if folded {
        0.0
    } else {
        entries.iter().map(|(_, _, h)| h).sum::<f32>()
    };
    let body = Body::new(top + palette_title, content, limit, view.scroll.palette);
    let palette = [
        m,
        top,
        m + width,
        body.bottom + if folded { 0.0 } else { row * 0.5 },
    ];
    panel(
        hud,
        measure,
        palette,
        words.controls,
        Some((FoldPanel::Palette, folded)),
        scale,
    );
    covered.push(palette);
    if !folded {
        body.scrolls(hud, FoldPanel::Palette, palette, scale);
        let mut y = palette[1] + palette_title;
        for (id, label, height) in &entries {
            let nominal = y;
            y += height;
            let Some(y) = body.place(nominal, *height) else {
                continue;
            };
            match id {
                Some(id) => button(
                    hud,
                    *id,
                    [
                        palette[0] + 6.0 * scale,
                        y + 2.0,
                        palette[2] - 6.0 * scale,
                        y + height - 2.0,
                    ],
                    label,
                    false,
                    true,
                    scale,
                ),
                None => hud.prims.push(text(
                    [
                        palette[0] + 8.0 * scale,
                        y,
                        palette[2] - 8.0 * scale,
                        y + height,
                    ],
                    label,
                    px,
                    true,
                    colors::ACCENT_LIGHT,
                    Align::Left,
                )),
            }
        }
    }
    // The property panel.
    let Some(selected) = &view.selected else {
        return covered;
    };
    let left = size.0 - m - width;
    let mut rows: Vec<Vec<(HudButton, String, bool, bool)>> = Vec::new();
    let mut lines: Vec<(usize, String, Color)> = Vec::new();
    let note = |rows: &Vec<Vec<(HudButton, String, bool, bool)>>| rows.len();
    match view.tab {
        EditorTab::Keyboard => {
            if selected.kind != ControlKind::MouseView {
                let keys = if selected.keys.is_empty() {
                    "-".to_string()
                } else {
                    selected.keys.join(" ")
                };
                lines.push((note(&rows), format!("{}: {keys}", words.keys), colors::TEXT));
                lines.push((
                    note(&rows),
                    if view.recording {
                        words.press_step.to_string()
                    } else {
                        words.press_key.to_string()
                    },
                    if view.recording {
                        colors::WARN
                    } else {
                        colors::TEXT_3
                    },
                ));
                rows.push(vec![(
                    HudButton::ClearKeys,
                    words.clear.to_string(),
                    false,
                    true,
                )]);
            }
        }
        EditorTab::Gamepad => {
            if matches!(
                selected.kind,
                ControlKind::Joystick | ControlKind::MouseView
            ) {
                lines.push((note(&rows), words.stick.to_string(), colors::TEXT));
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
                lines.push((note(&rows), words.pad_buttons.to_string(), colors::TEXT));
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
            lines.push((note(&rows), words.interval.to_string(), colors::TEXT));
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
            lines.push((note(&rows), words.sensitivity.to_string(), colors::TEXT));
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
                colors::TEXT,
            ));
            let shown = selected.steps.len().min(8);
            for (at, step) in selected.steps[selected.steps.len() - shown..]
                .iter()
                .enumerate()
            {
                let number = selected.steps.len() - shown + at + 1;
                lines.push((note(&rows), format!("{number:>2} {step}"), colors::TEXT_2));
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
    rows.push(vec![(
        HudButton::Delete,
        words.delete.to_string(),
        false,
        true,
    )]);
    let folded = view.folded.properties;
    let title = kind_word(text_of, words, selected.kind);
    let properties_title = title_height(measure, &title, width, scale);
    let inner = width - 12.0 * scale;
    let line_room = width - 14.0 * scale;
    let line_height = |words_line: &str| {
        (drawn_height(measure, words_line, px, false, line_room) + 6.0 * scale).max(row)
    };
    let row_height = |cells: &Vec<(HudButton, String, bool, bool)>| -> f32 {
        let cell = (inner - gap * (cells.len() as f32 - 1.0)) / cells.len().max(1) as f32;
        cells
            .iter()
            .map(|(_, label, _, _)| fit(label, cell))
            .fold(row, f32::max)
    };
    let content = if folded {
        0.0
    } else {
        lines.iter().map(|(_, l, _)| line_height(l)).sum::<f32>()
            + rows.iter().map(row_height).sum::<f32>()
    };
    let body = Body::new(
        top + properties_title,
        content,
        limit,
        view.scroll.properties,
    );
    let properties = [
        left,
        top,
        left + width,
        body.bottom + if folded { 0.0 } else { row * 0.5 },
    ];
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
        return covered;
    }
    body.scrolls(hud, FoldPanel::Properties, properties, scale);
    let mut y = properties[1] + properties_title;
    for at in 0..=rows.len() {
        for (_, words_line, color) in lines.iter().filter(|(before, _, _)| *before == at) {
            let height = line_height(words_line);
            let nominal = y;
            y += height;
            let Some(y) = body.place(nominal, height) else {
                continue;
            };
            hud.prims.push(text(
                [
                    properties[0] + 8.0 * scale,
                    y,
                    properties[2] - 6.0 * scale,
                    y + height,
                ],
                words_line,
                px,
                false,
                *color,
                Align::Left,
            ));
        }
        let Some(cells) = rows.get(at) else {
            break;
        };
        let height = row_height(cells);
        let nominal = y;
        y += height;
        let Some(y) = body.place(nominal, height) else {
            continue;
        };
        let cell = (inner - gap * (cells.len() as f32 - 1.0)) / cells.len() as f32;
        let mut x = properties[0] + 6.0 * scale;
        for (id, label, on, enabled) in cells {
            button(
                hud,
                *id,
                [x, y + 2.0, x + cell, y + height - 2.0],
                label,
                *on,
                *enabled,
                scale,
            );
            x += cell + gap;
        }
    }
    covered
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
            colors::ACCENT_LIGHT,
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
/// The whole HUD of `scene` over an overlay of `size` at `scale`: the dim and grid while the
/// editor is open, the marks, the editor's panels, the warning and the note, in drawing order.
pub fn hud(
    scene: &Scene,
    size: (f32, f32),
    scale: f32,
    text_of: &KeyMapText,
    words: &HudText,
    measure: &dyn TextMeasure,
) -> Hud {
    let mut out = Hud::default();
    let scale = scale.max(0.5);
    if scene.editing {
        out.prims.push(Prim::Rect {
            rect: [0.0, 0.0, size.0, size.1],
            fill: Some(colors::DIM),
            stroke: None,
            dashed: false,
        });
        let step = (size.0 / 40.0).max(12.0 * scale);
        let mut x = step;
        while x < size.0 {
            out.prims.push(Prim::Line {
                from: (x, 0.0),
                to: (x, size.1),
                color: colors::GRID,
                width: sizes::LINE * scale,
            });
            x += step;
        }
        let mut y = step;
        while y < size.1 {
            out.prims.push(Prim::Line {
                from: (0.0, y),
                to: (size.0, y),
                color: colors::GRID,
                width: sizes::LINE * scale,
            });
            y += step;
        }
    }
    for mark in &scene.marks {
        out.prims.extend(mark_prims(
            mark,
            scene.editing,
            scale,
            text_of,
            words,
            measure,
        ));
    }
    if let Some(view) = &scene.editor {
        let panels = editor_panels(view, size, scale, text_of, words, &mut out, measure);
        out.panels = panels;
    }
    let bottom = size.1 - sizes::MARGIN * scale;
    if let Some(warning) = &scene.warning {
        banner(
            &mut out,
            measure,
            warning,
            size.0,
            Place::Bottom(bottom),
            colors::WARN,
            scale,
            None,
        );
    } else if let Some(instructions) = &scene.instructions {
        let folded = scene.editor.as_ref().is_some_and(|view| view.folded.help);
        let hidden = scene.editor.as_ref().is_some_and(|view| view.folded.all);
        if !hidden {
            banner(
                &mut out,
                measure,
                instructions,
                size.0,
                Place::Bottom(bottom),
                colors::TEXT_2,
                scale,
                Some((FoldPanel::Help, folded)),
            );
        }
    }
    if let Some(note) = &scene.note {
        banner(
            &mut out,
            measure,
            note,
            size.0,
            Place::Middle(size.1 / 2.0),
            colors::ACCENT_LIGHT,
            scale,
            None,
        );
    }
    out
}

/// The cells of a title bar's key map buttons, in client pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyMapCell {
    /// Turns the map on or off.
    Switch,
    /// Shows or hides the key hints.
    Hints,
    /// Opens or closes the editor.
    Edit,
    /// The current profile: the next becomes current.
    Profile,
}

impl KeyMapCell {
    /// Every cell, left to right.
    pub const ALL: [KeyMapCell; 4] = [
        KeyMapCell::Switch,
        KeyMapCell::Hints,
        KeyMapCell::Edit,
        KeyMapCell::Profile,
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionKeyMap {
    pub on: bool,
    pub hints: bool,
    pub editing: bool,
    pub profile: String,
}

/// The title bar's key map cells: where each is, left to right, in client pixels.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyMapCells {
    pub cells: Vec<(KeyMapCell, ClientRect)>,
}

impl KeyMapCells {
    /// The cells of a title bar laid out as `layout`, for a profile named `profile`: they
    /// stand at the right of the title, ending a gap before the window's buttons. None when the
    /// band is too narrow to keep [`sizes::NAME_ROOM`] for the window's name, or too low for
    /// them: the window's own buttons never move for them.
    pub fn of(
        layout: &crate::compositor::caption::CaptionLayout,
        dpi: u32,
        profile: &str,
    ) -> KeyMapCells {
        use crate::compositor::caption::scaled;
        let height = scaled(sizes::CELL_HEIGHT, dpi);
        if height + 4 > layout.height {
            return KeyMapCells::default();
        }
        let gap = scaled(sizes::CELL_GAP, dpi) as i32;
        let chars = profile.chars().count() as u32;
        let profile_width = scaled(
            (24 + 7 * chars).clamp(sizes::PROFILE_MIN, sizes::PROFILE_MAX),
            dpi,
        );
        let widths = [
            (KeyMapCell::Switch, scaled(sizes::SWITCH_WIDTH, dpi)),
            (KeyMapCell::Hints, scaled(sizes::TOGGLE_WIDTH, dpi)),
            (KeyMapCell::Edit, scaled(sizes::TOGGLE_WIDTH, dpi)),
            (KeyMapCell::Profile, profile_width),
        ];
        let total: i32 = widths.iter().map(|(_, w)| *w as i32 + gap).sum();
        let end = layout.buttons_left() - layout.title_end as i32;
        let start = end - total + gap;
        let name_starts = (2 * layout.padding + layout.icon) as i32;
        if start < name_starts + scaled(sizes::NAME_ROOM, dpi) as i32 {
            return KeyMapCells::default();
        }
        let top = ((layout.height - height) / 2) as i32;
        let mut x = start;
        let cells = widths
            .iter()
            .map(|(cell, width)| {
                let rect = (x, top, *width, height);
                x += *width as i32 + gap;
                (*cell, rect)
            })
            .collect();
        KeyMapCells { cells }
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

    /// The cells drawn, at `scale`, showing `state`.
    pub fn prims(&self, state: &CaptionKeyMap, words: &HudText, scale: f32) -> Vec<Prim> {
        let mut out = Vec::new();
        let line = sizes::LINE * scale;
        let px = sizes::CELL_TEXT * scale;
        for (cell, (x, y, w, h)) in &self.cells {
            let rect = [
                *x as f32,
                *y as f32,
                (*x + *w as i32) as f32,
                (*y + *h as i32) as f32,
            ];
            let on = match cell {
                KeyMapCell::Switch => state.on,
                KeyMapCell::Hints => state.hints,
                KeyMapCell::Edit => state.editing,
                KeyMapCell::Profile => false,
            };
            out.push(Prim::Rect {
                rect,
                fill: Some(if *cell == KeyMapCell::Edit && on {
                    colors::ACCENT
                } else if on {
                    colors::ACCENT_FILL
                } else {
                    colors::GROUND
                }),
                stroke: Some((
                    if on {
                        colors::ACCENT_LINE
                    } else {
                        colors::RULE
                    },
                    line,
                )),
                dashed: *cell == KeyMapCell::Profile,
            });
            match cell {
                KeyMapCell::Switch => {
                    // The switch: its track, its knob, and the map's state beside it.
                    let track = [
                        rect[0] + 6.0 * scale,
                        rect[1] + (rect[3] - rect[1]) / 2.0 - 6.0 * scale,
                    ];
                    let track = [
                        track[0],
                        track[1],
                        track[0] + 28.0 * scale,
                        track[1] + 12.0 * scale,
                    ];
                    out.push(Prim::Rect {
                        rect: track,
                        fill: None,
                        stroke: Some((if on { colors::ACCENT } else { colors::RULE }, line)),
                        dashed: false,
                    });
                    let knob_left = if on {
                        track[0] + 15.0 * scale
                    } else {
                        track[0] + 2.0 * scale
                    };
                    out.push(Prim::Rect {
                        rect: [
                            knob_left,
                            track[1] + 2.0 * scale,
                            knob_left + 11.0 * scale,
                            track[3] - 2.0 * scale,
                        ],
                        fill: Some(if on { colors::ACCENT } else { colors::TEXT_3 }),
                        stroke: None,
                        dashed: false,
                    });
                    out.push(text(
                        [
                            track[2] + 4.0 * scale,
                            rect[1],
                            rect[2] - 2.0 * scale,
                            rect[3],
                        ],
                        if on { words.on } else { words.off },
                        px,
                        true,
                        if on { colors::OK } else { colors::TEXT_3 },
                        Align::Center,
                    ));
                }
                KeyMapCell::Hints => {
                    // An eye: an outline and its pupil.
                    let centre = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
                    let ink = if on {
                        colors::ACCENT_LIGHT
                    } else {
                        colors::TEXT_3
                    };
                    out.push(Prim::Circle {
                        centre,
                        radius: 5.0 * scale,
                        fill: None,
                        stroke: Some((ink, line)),
                        dashed: false,
                    });
                    out.push(Prim::Circle {
                        centre,
                        radius: 2.0 * scale,
                        fill: Some(ink),
                        stroke: None,
                        dashed: false,
                    });
                    if !on {
                        out.push(Prim::Line {
                            from: (centre.0 - 7.0 * scale, centre.1 + 7.0 * scale),
                            to: (centre.0 + 7.0 * scale, centre.1 - 7.0 * scale),
                            color: ink,
                            width: line,
                        });
                    }
                }
                KeyMapCell::Edit => {
                    // A pencil: its body and point.
                    let ink = if on { colors::INK } else { colors::TEXT_2 };
                    let centre = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
                    let r = 5.5 * scale;
                    out.push(Prim::Line {
                        from: (centre.0 - r * 0.6, centre.1 + r * 0.6),
                        to: (centre.0 + r, centre.1 - r),
                        color: ink,
                        width: 2.0 * line,
                    });
                    out.push(Prim::Triangle {
                        points: [
                            (centre.0 - r, centre.1 + r),
                            (centre.0 - r * 0.85, centre.1 + r * 0.25),
                            (centre.0 - r * 0.25, centre.1 + r * 0.85),
                        ],
                        color: ink,
                    });
                }
                KeyMapCell::Profile => {
                    out.push(text(
                        [
                            rect[0] + 6.0 * scale,
                            rect[1],
                            rect[2] - 6.0 * scale,
                            rect[3],
                        ],
                        &state.profile,
                        px,
                        true,
                        colors::ACCENT_LIGHT,
                        Align::Center,
                    ));
                }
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
        }
    }

    #[test]
    fn fr44_the_editor_text_boxes_grow_to_hold_their_words() {
        let text = key_map_text(UiLanguage::Korean);
        let words = hud_text(UiLanguage::Korean);
        let view = EditorView {
            tab: EditorTab::Keyboard,
            can_undo: true,
            can_redo: true,
            profile: "기본".into(),
            profiles: 1,
            recording: false,
            folded: Folded::default(),
            scroll: Scroll::default(),
            selected: Some(SelectedView {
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
        shown.instructions = Some(text.instructions.to_string());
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
            // The help along the bottom holds all its lines inside the overlay.
            let help = drawn
                .prims
                .iter()
                .find_map(|prim| match prim {
                    Prim::Text { rect, text, .. } if text.contains("Esc") => Some(*rect),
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
    fn fr44_the_editor_panels_fold_to_their_titles() {
        let text = key_map_text(UiLanguage::English);
        let words = hud_text(UiLanguage::English);
        let view = |folded: Folded| EditorView {
            tab: EditorTab::Keyboard,
            can_undo: false,
            can_redo: false,
            profile: "Default".into(),
            profiles: 1,
            recording: false,
            folded,
            scroll: Scroll::default(),
            selected: Some(SelectedView {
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
            can_undo: false,
            can_redo: false,
            profile: "기본".into(),
            profiles: 1,
            recording: false,
            selected: Some(SelectedView {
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
        assert!(top
            .at_button(HudButton::NewProfile(Preset::Empty))
            .is_none());
        // Scrolled to the end, the last row shows and the first does not.
        let end = drawn(Scroll {
            palette: palette.2,
            properties: 0.0,
        });
        assert!(end
            .at_button(HudButton::NewProfile(Preset::Empty))
            .is_some());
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
        let tap = mark_prims(&marks[0], false, 1.0, &text, &words, &MonospaceEstimate);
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
        let quiet = mark_prims(&marks[0], false, 1.0, &text, &words, &MonospaceEstimate);
        marks[0].lit = true;
        let lit = mark_prims(&marks[0], false, 1.0, &text, &words, &MonospaceEstimate);
        assert!(!quiet.iter().any(|prim| matches!(prim, Prim::Rect { stroke: Some((color, _)), .. } if *color == colors::GLOW)));
        assert!(lit.iter().any(|prim| matches!(prim, Prim::Rect { stroke: Some((color, _)), .. } if *color == colors::GLOW)));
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
        let drawn = mark_prims(joystick, false, 1.0, &text, &words, &MonospaceEstimate);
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
        // The D letter is drawn white and bold; the others are not.
        assert!(drawn.iter().any(|prim| matches!(prim, Prim::Text { text, bold: true, color, .. } if text == "D" && *color == colors::WHITE)));
        assert!(drawn
            .iter()
            .any(|prim| matches!(prim, Prim::Text { text, bold: false, .. } if text == "W")));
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
            can_undo: true,
            can_redo: false,
            profile: "Default".into(),
            profiles: 2,
            recording: false,
            folded: Folded::default(),
            scroll: Scroll::default(),
            selected: Some(SelectedView {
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
            HudButton::NextProfile,
            HudButton::Undo,
            HudButton::Save,
            HudButton::Discard,
            HudButton::Add(ControlKind::Macro),
            HudButton::NewProfile(Preset::Shooter),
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
        let cells = KeyMapCells::of(&layout, 96, "Default");
        let kinds: Vec<KeyMapCell> = cells.cells.iter().map(|(cell, _)| *cell).collect();
        assert_eq!(
            kinds,
            vec![
                KeyMapCell::Switch,
                KeyMapCell::Hints,
                KeyMapCell::Edit,
                KeyMapCell::Profile
            ]
        );
        let (x, y, w, h) = cells.cells[3].1;
        assert!(x + w as i32 <= layout.buttons_left());
        assert_eq!(
            cells.at(f64::from(x) + 2.0, f64::from(y + h as i32 / 2)),
            Some(KeyMapCell::Profile)
        );
        let (x, y, _, h) = cells.cells[0].1;
        assert_eq!(
            cells.at(f64::from(x) + 2.0, f64::from(y + h as i32 / 2)),
            Some(KeyMapCell::Switch)
        );
        // The window's own buttons are where they were.
        let words = hud_text(UiLanguage::English);
        let state = CaptionKeyMap {
            on: true,
            hints: true,
            editing: false,
            profile: "Default".into(),
        };
        assert!(!cells.prims(&state, &words, 1.0).is_empty());
    }

    #[test]
    fn fr44_a_narrow_title_bar_drops_the_key_map_cells() {
        let layout = CaptionLayout::new(360, 32, 96, 4);
        assert!(KeyMapCells::of(&layout, 96, "Default").cells.is_empty());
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
        let cells = KeyMapCells::of(&layout, 96, "Default");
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
