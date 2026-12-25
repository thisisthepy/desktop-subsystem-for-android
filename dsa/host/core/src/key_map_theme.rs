//! The key map HUD's designs ("themes"): SF, tactical, fantasy, neon, casual and arcade.
//!
//! A design is data: one [`Theme`] of tokens each (colors, radii, the renderer of a panel's
//! frame and of a control's body, the joystick's look and spring, the press effects and what a
//! held control does). The HUD ([`crate::key_map_hud`]) reads only these tokens; no code
//! branches on which design it draws, so a new design is a new row of [`THEMES`].
//!
//! The user picks a default design for every app, and may pick another for one app
//! ([`ThemeChoice`]); the app's own choice wins ([`resolve`]).
//!
//! The title bar's buttons are not part of a design: they follow the host's platform
//! ([`TitleIcon`], [`title_accent`]).
//!
//! Nothing here names a host operating system API.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::key_map::{ControlKind, KeyControl, KeyMap};

/// A color as red, green, blue and alpha, each from 0 to 1, not premultiplied.
pub type Color = (f32, f32, f32, f32);

/// `hex` (0xRRGGBB) at `alpha`.
pub const fn rgb(hex: u32, alpha: f32) -> Color {
    (
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
        alpha,
    )
}

/// Which design. The order is the order every settings app and the editor's menu list them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeId {
    /// The original tactical HUD: square frames, corner brackets, a monospace face.
    #[default]
    Sf,
    /// SF's shapes in amber, with a scan line on a press.
    Tactical,
    /// A restrained mobile RPG HUD: white hexagon buttons with black labels.
    Fantasy,
    /// An esports glass panel: cyan and magenta neon, slanted keys.
    Neon,
    /// A cosy cream speech bubble: very round corners, mint and yellow.
    Casual,
    /// Glass buttons with a joystick knob that is pushed and springs back.
    Arcade,
}

impl ThemeId {
    pub const ALL: [ThemeId; 6] = [
        ThemeId::Sf,
        ThemeId::Tactical,
        ThemeId::Fantasy,
        ThemeId::Neon,
        ThemeId::Casual,
        ThemeId::Arcade,
    ];

    /// The design's stored name: what the settings keep, the local API carries and `dsa keymap
    /// theme` takes.
    pub fn key(self) -> &'static str {
        match self {
            ThemeId::Sf => "sf",
            ThemeId::Tactical => "tactical",
            ThemeId::Fantasy => "fantasy",
            ThemeId::Neon => "neon",
            ThemeId::Casual => "casual",
            ThemeId::Arcade => "arcade",
        }
    }

    /// The design stored as `key`; `None` for a name no design has (an empty one included).
    /// "basic" is SF's earlier name.
    pub fn from_key(key: &str) -> Option<ThemeId> {
        let key = key.trim().to_ascii_lowercase();
        if key == "basic" {
            return Some(ThemeId::Sf);
        }
        ThemeId::ALL.into_iter().find(|id| id.key() == key)
    }

    /// The design's tokens.
    pub fn theme(self) -> &'static Theme {
        &THEMES[ThemeId::ALL.iter().position(|id| *id == self).unwrap_or(0)]
    }
}

/// What the user chose: the default design, and the apps with one of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThemeChoice {
    pub default: ThemeId,
}

/// The design an app's windows draw: the app's own choice (`app`, a stored name, empty when it
/// follows the default), else the default. A name no design has follows the default too, so a
/// newer DSA's design never breaks an older one's HUD.
pub fn resolve(app: &str, default: ThemeId) -> ThemeId {
    ThemeId::from_key(app).unwrap_or(default)
}

/// How the user's key maps are drawn: the default design every app without its own follows,
/// whether the key hints show over a game, and whether a press shows its design's effect. The
/// service keeps it beside the maps and sends it with them, so every window takes a change at
/// once from the watch of the maps.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyMapLook {
    /// The default design's stored name; empty for SF.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub theme: String,
    #[serde(default)]
    pub hide_hints: bool,
    #[serde(default)]
    pub no_press_effects: bool,
}

impl KeyMapLook {
    /// The default design.
    pub fn theme_id(&self) -> ThemeId {
        ThemeId::from_key(&self.theme).unwrap_or_default()
    }

    /// The look with `theme` as the default design.
    pub fn with_theme(&self, theme: ThemeId) -> KeyMapLook {
        KeyMapLook {
            theme: if theme == ThemeId::Sf {
                String::new()
            } else {
                theme.key().to_string()
            },
            ..self.clone()
        }
    }

    /// The look a local API message carries; a design this DSA does not know is refused.
    pub fn from_wire(
        look: &dsa_protocol::host_api::types::KeyMapLook,
    ) -> Result<KeyMapLook, String> {
        if !look.theme.is_empty() && ThemeId::from_key(&look.theme).is_none() {
            return Err(format!("there is no key map design named {:?}", look.theme));
        }
        Ok(KeyMapLook {
            theme: look.theme.trim().to_ascii_lowercase(),
            hide_hints: look.hide_hints,
            no_press_effects: look.no_press_effects,
        })
    }

    pub fn to_wire(&self) -> dsa_protocol::host_api::types::KeyMapLook {
        dsa_protocol::host_api::types::KeyMapLook {
            theme: self.theme.clone(),
            hide_hints: self.hide_hints,
            no_press_effects: self.no_press_effects,
        }
    }
}

/// The face a design writes in. Each host maps it to its own font: the face's family and,
/// where the font's own ascent and descent put the glyphs off the centre of their line, the
/// shift that puts them back ([`Face::ink_shift`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    /// A monospace face (Cascadia Mono, SF Mono, the system's monospace).
    Mono,
    /// A plain sans gothic (Malgun Gothic, Apple SD Gothic Neo, Noto Sans CJK).
    Gothic,
    /// A display sans (Segoe UI Variable Display, SF Pro Display, Cantarell).
    Display,
    /// A rounded face (NanumSquareRound, Hiragino Maru Gothic, a rounded fallback).
    Round,
    /// A text sans (Segoe UI Variable Text, SF Pro Text, Noto Sans).
    Text,
}

impl Face {
    /// How far, as a share of the text's size, a centred line's glyphs are drawn down so their
    /// ink sits on the line box's centre. NanumSquareRound reserves a large descent (ascent
    /// 85%, descent 26%), so centred glyphs sit about 5% of the size above centre; Segoe UI
    /// Variable is the other way (ascent 108%, descent 25%) and sits about 5% low. The values
    /// are those of the approved design's metric overrides (ascent 91% and descent 20% for
    /// the round face, 103% and 30% for Segoe UI Variable), which come from measuring the
    /// glyph boxes.
    pub fn ink_shift(self) -> f32 {
        match self {
            Face::Round => 0.05,
            Face::Display | Face::Text => -0.05,
            Face::Mono | Face::Gothic => 0.0,
        }
    }
}

/// A design's colors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// A panel over the game, and a field inside one.
    pub panel: Color,
    pub field: Color,
    /// A control's fill over the game, and a mouse view's.
    pub control: Color,
    pub view_fill: Color,
    /// The accent, its light form, as a line, as a faint line and as a fill.
    pub accent: Color,
    pub accent_light: Color,
    pub accent_line: Color,
    pub accent_dim: Color,
    pub accent_fill: Color,
    /// Text, and the quieter text.
    pub text: Color,
    pub text_2: Color,
    pub text_3: Color,
    /// The ink on a filled accent.
    pub ink: Color,
    pub warn: Color,
    pub bad: Color,
    pub ok: Color,
    /// A held control's fill, and a lit control's line.
    pub pressed: Color,
    pub lit: Color,
    pub grid: Color,
    pub dim: Color,
    /// A key's label on its control.
    pub key_text: Color,
    /// The caption under a control, and its backing.
    pub caption_text: Color,
    pub caption_bg: Color,
    /// A panel's title, and its row's fill.
    pub head_text: Color,
    pub head_bg: Color,
    /// A button of a panel: its words, its line, its fill, and the shade under it.
    pub button_text: Color,
    pub button_line: Color,
    pub button_bg: Color,
    pub button_shade: Color,
    /// A button that is on.
    pub on_bg: Color,
    pub on_text: Color,
    /// A panel's line, and a key chip's fill.
    pub panel_line: Color,
    pub kbd_bg: Color,
    /// The joystick's pressed wedge, ring, arrows, letters and letter outline, and the shaft.
    pub wedge: Color,
    pub joy_ring: Color,
    pub joy_arrow: Color,
    pub joy_letter: Color,
    pub joy_letter_stroke: Color,
    pub joy_shaft: Color,
    /// A joystick's own fill, where it differs from a button's (the fantasy design's white
    /// buttons sit beside a dark joystick).
    pub joy_fill: Color,
    /// A key cell's fill in the property panel.
    pub cell_bg: Color,
    /// The shade under a bubble body (casual), clear for the others.
    pub body_shade: Color,
    /// The rule between parts of a panel.
    pub rule: Color,
    /// A lit control's glow.
    pub glow: Color,
    /// The colors sparks and confetti take, in turn.
    pub sparks: &'static [Color],
    pub confetti: &'static [Color],
}

/// A design's corner radii at 100%, in pixels. [`PILL`] rounds a side fully.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Radii {
    pub panel: f32,
    pub button: f32,
    pub caption: f32,
    pub switch: f32,
    pub badge: f32,
    pub led: f32,
}

/// A radius that rounds the shorter side fully.
pub const PILL: f32 = 999.0;

/// How a panel's frame is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Frame {
    /// Square, a 1 pixel line and corner brackets.
    Cut,
    /// A translucent dark plate with a thin light line and a lighter title row.
    Quest,
    /// Glass with a 2 pixel accent line along its top; buttons are slanted.
    Esports,
    /// A cream bubble without a line, with a shade under it.
    Soft,
    /// Frosted glass with a faint line.
    Glass,
}

/// How a control's body is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Body {
    /// A square with a 1 pixel line and corner brackets.
    Box,
    /// A white hexagon with a black label.
    Hex,
    /// A rounded box slanted by [`Theme::skew`], with a neon line.
    Esports,
    /// A rounded bubble with a shade under it.
    Bubble,
    /// A rounded glass button with a highlight along its top.
    Glass,
}

/// The ring around a joystick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ring {
    None,
    Dash,
    Dot,
}

/// A joystick's knob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Knob {
    /// A flat disc in the accent's fill.
    Flat,
    /// A ring.
    Hollow,
    /// A soft disc with a shade.
    Soft,
    /// A glass disc with a highlight.
    Glass,
}

/// How a joystick looks and how its knob moves. Sizes are on a 100 unit wide joystick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JoyStyle {
    pub ring: Ring,
    pub ring_width: f32,
    /// Whether arrows point at the four sides.
    pub arrows: bool,
    pub knob: Knob,
    pub knob_radius: f32,
    /// How far from the centre the side letters sit, and how big they are at 100%.
    pub letter_radius: f32,
    pub letter_px: f32,
    /// Whether a shaft joins the centre and the knob.
    pub shaft: bool,
    /// How far the knob moves at full push.
    pub travel: f32,
    /// The knob's spring toward where the keys push it: its stiffness and damping.
    pub spring_k: f32,
    pub spring_d: f32,
    /// Whether the pressed side shows a wedge.
    pub wedge: bool,
    /// Whether a fast knob leaves fading copies behind it.
    pub trail: bool,
}

/// A press ripple's shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shape {
    Circle,
    /// A square turned by 45 degrees that turns back as it grows, with a cross in it.
    Diamond,
}

/// One effect a press shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Effect {
    /// The control's fill flashes the pressed color and its line turns white.
    Flash,
    /// Four corner brackets grow out of the control and fade.
    Brackets,
    /// A ring grows out of the control and fades.
    Ripple(Shape),
    /// A bright line scans down the control over faint scan lines.
    Scan,
    /// Four-pointed stars fly out.
    Sparks(u8),
    /// The control shrinks, overshoots and settles.
    Bounce,
    /// The control glows in flickers.
    Glow,
    /// A fading, growing copy of the control.
    Trail,
    /// The control squashes wide, then tall, and settles.
    Squish,
    /// Confetti jumps up and falls.
    Confetti(u8),
    /// A ring grows and a white dot shrinks in the middle.
    RingDot,
    /// The control sinks in and comes back.
    Depth,
}

impl Effect {
    /// How long the effect runs at full motion.
    pub fn length(self) -> Duration {
        Duration::from_millis(match self {
            Effect::Flash => 140,
            Effect::Brackets => 380,
            Effect::Ripple(_) => 500,
            Effect::Scan => 450,
            Effect::Sparks(_) => 700,
            Effect::Bounce => 420,
            Effect::Glow => 500,
            Effect::Trail => 450,
            Effect::Squish => 460,
            Effect::Confetti(_) => 800,
            Effect::RingDot => 550,
            Effect::Depth => 220,
        })
    }
}

/// What a control that is held down looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Held {
    /// Filled with the pressed color.
    Fill,
    /// Sunk in a little.
    Depth,
    /// Glowing.
    Glow,
    /// Squashed wide.
    Squash,
}

/// A panel title's decoration: what goes before and after it, and whether it is upper case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub open: &'static str,
    pub close: &'static str,
    pub caps: bool,
}

impl Head {
    /// `title` as a panel's title row writes it.
    pub fn title(&self, title: &str) -> String {
        let words = if self.caps {
            title.to_uppercase()
        } else {
            title.to_string()
        };
        format!("{}{}{}", self.open, words, self.close)
    }
}

/// One design's tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub id: ThemeId,
    pub palette: Palette,
    pub radii: Radii,
    /// A panel's line width at 100%; 0 for none.
    pub panel_line: f32,
    pub frame: Frame,
    pub body: Body,
    pub face: Face,
    /// Whether a key's label is bold.
    pub key_bold: bool,
    /// Whether the caption under a control is bold.
    pub caption_bold: bool,
    /// The slant of a square body, in degrees (negative leans right).
    pub skew: f32,
    /// The kinds drawn round; the others are drawn square (or as the body's own shape).
    pub round_kinds: &'static [ControlKind],
    pub head: Head,
    /// Whether a shortcut in the legend is split into one chip a key ("Ctrl" "+" "Shift").
    pub legend_split: bool,
    pub joy: JoyStyle,
    pub press: &'static [Effect],
    pub held: Held,
}

impl Theme {
    /// Whether controls of `kind` are drawn round.
    pub fn round(&self, kind: ControlKind) -> bool {
        self.round_kinds.contains(&kind)
    }

    /// A radius at `scale` that never rounds more than half of `side`.
    pub fn radius(radius: f32, scale: f32, side: f32) -> f32 {
        (radius * scale).min(side / 2.0).max(0.0)
    }
}

const SF_SPARKS: [Color; 2] = [rgb(0xa9c2ff, 1.0), rgb(0xffffff, 1.0)];
const SF_CONFETTI: [Color; 1] = [rgb(0xa9c2ff, 1.0)];
const AMBER_SPARKS: [Color; 2] = [rgb(0xffd479, 1.0), rgb(0xffffff, 1.0)];
const WHITE: [Color; 1] = [rgb(0xffffff, 1.0)];
const NEON_SPARKS: [Color; 2] = [rgb(0x00e5ff, 1.0), rgb(0xff2bd6, 1.0)];
const NEON_CONFETTI: [Color; 1] = [rgb(0x00e5ff, 1.0)];
const CASUAL_SPARKS: [Color; 1] = [rgb(0x7bc96f, 1.0)];
const CASUAL_CONFETTI: [Color; 5] = [
    rgb(0x7bc96f, 1.0),
    rgb(0xf8d94a, 1.0),
    rgb(0x19c8b9, 1.0),
    rgb(0xf5a3a3, 1.0),
    rgb(0xa7d98f, 1.0),
];
const CLEAR: Color = (0.0, 0.0, 0.0, 0.0);

const SF_PALETTE: Palette = Palette {
    panel: rgb(0x0b0e15, 0.92),
    field: rgb(0x0b0e15, 1.0),
    control: rgb(0x0b0e15, 0.55),
    view_fill: rgb(0x7ea6ff, 0.04),
    accent: rgb(0x7ea6ff, 1.0),
    accent_light: rgb(0xa9c2ff, 1.0),
    accent_line: rgb(0x7ea6ff, 0.42),
    accent_dim: rgb(0x7ea6ff, 0.22),
    accent_fill: rgb(0x7ea6ff, 0.14),
    text: rgb(0xe8ebf2, 1.0),
    text_2: rgb(0xa4acbd, 1.0),
    text_3: rgb(0x6d7588, 1.0),
    ink: rgb(0x0b1020, 1.0),
    warn: rgb(0xffb65c, 1.0),
    bad: rgb(0xff6f6f, 1.0),
    ok: rgb(0x6fd8b0, 1.0),
    pressed: rgb(0x7ea6ff, 0.45),
    lit: rgb(0xffffff, 1.0),
    grid: rgb(0x7ea6ff, 0.06),
    dim: rgb(0x05070c, 0.35),
    key_text: rgb(0xe8ebf2, 1.0),
    caption_text: rgb(0xa9c2ff, 1.0),
    caption_bg: rgb(0x0b0e15, 0.8),
    head_text: rgb(0xa9c2ff, 1.0),
    head_bg: CLEAR,
    button_text: rgb(0xa9c2ff, 1.0),
    button_line: rgb(0x7ea6ff, 0.22),
    button_bg: CLEAR,
    button_shade: CLEAR,
    on_bg: rgb(0x7ea6ff, 1.0),
    on_text: rgb(0x0b1020, 1.0),
    panel_line: rgb(0x7ea6ff, 0.42),
    kbd_bg: CLEAR,
    wedge: rgb(0x7ea6ff, 0.55),
    joy_ring: rgb(0xa9c2ff, 1.0),
    joy_arrow: rgb(0xa9c2ff, 0.6),
    joy_letter: rgb(0xe8ebf2, 1.0),
    joy_letter_stroke: CLEAR,
    joy_shaft: CLEAR,
    joy_fill: rgb(0x0b0e15, 0.55),
    cell_bg: rgb(0x7ea6ff, 0.08),
    body_shade: CLEAR,
    rule: rgb(0xffffff, 0.14),
    glow: rgb(0x7ea6ff, 0.6),
    sparks: &SF_SPARKS,
    confetti: &SF_CONFETTI,
};

const TACTICAL_PALETTE: Palette = Palette {
    accent: rgb(0xf5b82e, 1.0),
    accent_light: rgb(0xffd479, 1.0),
    accent_line: rgb(0xf5b82e, 0.45),
    accent_dim: rgb(0xf5b82e, 0.24),
    accent_fill: rgb(0xf5b82e, 0.14),
    view_fill: rgb(0xf5b82e, 0.04),
    panel: rgb(0x100d07, 0.93),
    field: rgb(0x110e08, 1.0),
    control: rgb(0x100d07, 0.55),
    text: rgb(0xf3eee2, 1.0),
    text_2: rgb(0xbdb29b, 1.0),
    text_3: rgb(0x7c725f, 1.0),
    ink: rgb(0x1b1300, 1.0),
    pressed: rgb(0xf5b82e, 0.45),
    grid: rgb(0xf5b82e, 0.06),
    key_text: rgb(0xf3eee2, 1.0),
    caption_text: rgb(0xffd479, 1.0),
    caption_bg: rgb(0x100d07, 0.82),
    head_text: rgb(0xffd479, 1.0),
    button_text: rgb(0xffd479, 1.0),
    button_line: rgb(0xf5b82e, 0.24),
    on_bg: rgb(0xf5b82e, 1.0),
    on_text: rgb(0x1b1300, 1.0),
    panel_line: rgb(0xf5b82e, 0.45),
    wedge: rgb(0xf5b82e, 0.55),
    joy_ring: rgb(0xffd479, 1.0),
    joy_arrow: rgb(0xffd479, 0.6),
    joy_letter: rgb(0xf3eee2, 1.0),
    cell_bg: rgb(0xf5b82e, 0.09),
    glow: rgb(0xf5b82e, 0.6),
    sparks: &AMBER_SPARKS,
    ..SF_PALETTE
};

const FANTASY_PALETTE: Palette = Palette {
    panel: rgb(0x1e1e1e, 0.72),
    field: rgb(0xffffff, 0.08),
    control: rgb(0xf4f4f2, 1.0),
    view_fill: rgb(0xffffff, 0.04),
    accent: rgb(0xffffff, 1.0),
    accent_light: rgb(0xffffff, 1.0),
    accent_line: rgb(0xffffff, 0.35),
    accent_dim: rgb(0xffffff, 0.14),
    accent_fill: rgb(0xffffff, 0.1),
    text: rgb(0xffffff, 1.0),
    text_2: rgb(0xd6d6d6, 1.0),
    text_3: rgb(0x9a9a9a, 1.0),
    ink: rgb(0x111111, 1.0),
    warn: rgb(0xe0a030, 1.0),
    bad: rgb(0xd84a3a, 1.0),
    ok: rgb(0x5ab06a, 1.0),
    pressed: rgb(0xffffff, 1.0),
    lit: rgb(0xffffff, 1.0),
    grid: rgb(0xffffff, 0.04),
    dim: rgb(0x000000, 0.25),
    key_text: rgb(0x111111, 1.0),
    caption_text: rgb(0xffffff, 1.0),
    caption_bg: rgb(0x141414, 0.7),
    head_text: rgb(0xffffff, 1.0),
    head_bg: rgb(0xffffff, 0.08),
    button_text: rgb(0xffffff, 1.0),
    button_line: rgb(0xffffff, 0.25),
    button_bg: rgb(0xffffff, 0.06),
    button_shade: CLEAR,
    on_bg: rgb(0xffffff, 1.0),
    on_text: rgb(0x111111, 1.0),
    panel_line: rgb(0xffffff, 0.28),
    kbd_bg: rgb(0xffffff, 0.1),
    wedge: rgb(0xffffff, 0.25),
    joy_ring: rgb(0xffffff, 1.0),
    joy_arrow: rgb(0xffffff, 0.7),
    joy_letter: rgb(0xffffff, 1.0),
    joy_letter_stroke: CLEAR,
    joy_shaft: CLEAR,
    joy_fill: rgb(0x141414, 0.45),
    cell_bg: rgb(0xffffff, 0.08),
    body_shade: rgb(0x000000, 0.35),
    rule: rgb(0xffffff, 0.18),
    glow: rgb(0xffffff, 0.6),
    sparks: &WHITE,
    confetti: &WHITE,
};

const NEON_PALETTE: Palette = Palette {
    panel: rgb(0x0b0d1f, 0.72),
    field: rgb(0xffffff, 0.06),
    control: rgb(0x0a0c1a, 0.4),
    view_fill: rgb(0x00e5ff, 0.03),
    accent: rgb(0xff2bd6, 1.0),
    accent_light: rgb(0x00e5ff, 1.0),
    accent_line: rgb(0x00e5ff, 0.53),
    accent_dim: rgb(0x00e5ff, 0.13),
    accent_fill: rgb(0xff2bd6, 0.14),
    text: rgb(0xeafcff, 1.0),
    text_2: rgb(0xc6d0e0, 1.0),
    text_3: rgb(0x7d86a0, 1.0),
    ink: rgb(0x05060f, 1.0),
    warn: rgb(0xffe14d, 1.0),
    bad: rgb(0xff4d6d, 1.0),
    ok: rgb(0x4dffb8, 1.0),
    pressed: rgb(0x00e5ff, 0.3),
    lit: rgb(0xffffff, 1.0),
    grid: rgb(0x00e5ff, 0.05),
    dim: rgb(0x050610, 0.4),
    key_text: rgb(0xeafcff, 1.0),
    caption_text: rgb(0x7df3ff, 1.0),
    caption_bg: rgb(0x0a0c1a, 0.7),
    head_text: rgb(0xffffff, 1.0),
    head_bg: CLEAR,
    button_text: rgb(0xffffff, 1.0),
    button_line: rgb(0xffffff, 0.13),
    button_bg: rgb(0xffffff, 0.06),
    button_shade: CLEAR,
    on_bg: rgb(0xff2bd6, 1.0),
    on_text: rgb(0xffffff, 1.0),
    panel_line: rgb(0xffffff, 0.13),
    kbd_bg: CLEAR,
    wedge: rgb(0xff2bd6, 0.4),
    joy_ring: rgb(0xe6fbff, 1.0),
    joy_arrow: rgb(0x8a93a6, 1.0),
    joy_letter: rgb(0x7df3ff, 1.0),
    joy_letter_stroke: CLEAR,
    joy_shaft: CLEAR,
    joy_fill: rgb(0x0a0c1a, 0.45),
    cell_bg: rgb(0x00e5ff, 0.08),
    body_shade: CLEAR,
    rule: rgb(0xffffff, 0.13),
    glow: rgb(0x00e5ff, 0.55),
    sparks: &NEON_SPARKS,
    confetti: &NEON_CONFETTI,
};

const CASUAL_PALETTE: Palette = Palette {
    panel: rgb(0xfbf6ea, 1.0),
    field: rgb(0xfffdf3, 1.0),
    control: rgb(0xfdf9ee, 1.0),
    view_fill: CLEAR,
    accent: rgb(0x10a596, 1.0),
    accent_light: rgb(0x3fd6c6, 1.0),
    accent_line: rgb(0x725d42, 0.35),
    accent_dim: rgb(0x725d42, 0.16),
    accent_fill: rgb(0x19c8b9, 0.14),
    text: rgb(0x725d42, 1.0),
    text_2: rgb(0x7a6548, 1.0),
    text_3: rgb(0xb3a283, 1.0),
    ink: rgb(0xffffff, 1.0),
    warn: rgb(0xf5a623, 1.0),
    bad: rgb(0xef6b6b, 1.0),
    ok: rgb(0x7bc96f, 1.0),
    pressed: rgb(0xfff3b0, 1.0),
    lit: rgb(0xffffff, 1.0),
    grid: rgb(0xffffff, 0.06),
    dim: rgb(0x281e0a, 0.2),
    key_text: rgb(0x725d42, 1.0),
    caption_text: rgb(0x725d42, 1.0),
    caption_bg: rgb(0xfbf6ea, 1.0),
    head_text: rgb(0x0e8f83, 1.0),
    head_bg: CLEAR,
    button_text: rgb(0x725d42, 1.0),
    button_line: CLEAR,
    button_bg: rgb(0xf3ecdb, 1.0),
    button_shade: rgb(0xe2d6b4, 1.0),
    on_bg: rgb(0x10a596, 1.0),
    on_text: rgb(0xffffff, 1.0),
    panel_line: CLEAR,
    kbd_bg: rgb(0xf3ecdb, 1.0),
    wedge: rgb(0x7bc96f, 0.45),
    joy_ring: rgb(0xc9b98f, 1.0),
    joy_arrow: rgb(0x7bc96f, 1.0),
    joy_letter: rgb(0x725d42, 1.0),
    joy_letter_stroke: CLEAR,
    joy_shaft: CLEAR,
    joy_fill: rgb(0xfdf9ee, 1.0),
    cell_bg: rgb(0xfffdf3, 1.0),
    body_shade: rgb(0xe2d6b4, 1.0),
    rule: rgb(0x725d42, 0.16),
    glow: rgb(0xfff3b0, 0.8),
    sparks: &CASUAL_SPARKS,
    confetti: &CASUAL_CONFETTI,
};

const ARCADE_PALETTE: Palette = Palette {
    panel: rgb(0x141822, 0.66),
    field: rgb(0x000000, 0.3),
    control: rgb(0xffffff, 0.08),
    view_fill: CLEAR,
    accent: rgb(0x7ea6ff, 1.0),
    accent_light: rgb(0xa9c2ff, 1.0),
    accent_line: rgb(0xffffff, 0.14),
    accent_dim: rgb(0xffffff, 0.08),
    accent_fill: rgb(0x7ea6ff, 0.14),
    text: rgb(0xe8ebf2, 1.0),
    text_2: rgb(0xa4acbd, 1.0),
    text_3: rgb(0x6d7588, 1.0),
    ink: rgb(0x0b1020, 1.0),
    warn: rgb(0xffb65c, 1.0),
    bad: rgb(0xff6f6f, 1.0),
    ok: rgb(0x6fd8b0, 1.0),
    pressed: rgb(0x7ea6ff, 0.55),
    lit: rgb(0xffffff, 1.0),
    grid: rgb(0xffffff, 0.035),
    dim: rgb(0x05070c, 0.42),
    key_text: rgb(0xffffff, 1.0),
    caption_text: rgb(0xe8ebf2, 1.0),
    caption_bg: rgb(0x0a0c12, 0.8),
    head_text: rgb(0xe8ebf2, 1.0),
    head_bg: CLEAR,
    button_text: rgb(0xa4acbd, 1.0),
    button_line: CLEAR,
    button_bg: CLEAR,
    button_shade: CLEAR,
    on_bg: rgb(0x7ea6ff, 1.0),
    on_text: rgb(0x0b1020, 1.0),
    panel_line: rgb(0xffffff, 0.08),
    kbd_bg: rgb(0xffffff, 0.07),
    wedge: rgb(0x7ea6ff, 0.25),
    joy_ring: rgb(0xffffff, 0.25),
    joy_arrow: CLEAR,
    joy_letter: rgb(0xffffff, 1.0),
    joy_letter_stroke: rgb(0x000000, 0.55),
    joy_shaft: rgb(0xffffff, 0.35),
    joy_fill: rgb(0xffffff, 0.08),
    cell_bg: rgb(0xffffff, 0.07),
    body_shade: CLEAR,
    rule: rgb(0xffffff, 0.1),
    glow: rgb(0x7ea6ff, 0.6),
    sparks: &SF_CONFETTI,
    confetti: &SF_CONFETTI,
};

const SQUARE: Radii = Radii {
    panel: 0.0,
    button: 0.0,
    caption: 0.0,
    switch: 0.0,
    badge: 0.0,
    led: 0.0,
};

const SF_ROUND: [ControlKind; 1] = [ControlKind::Joystick];
const FANTASY_ROUND: [ControlKind; 1] = [ControlKind::Joystick];
const NEON_ROUND: [ControlKind; 1] = [ControlKind::Joystick];
const ARCADE_ROUND: [ControlKind; 6] = [
    ControlKind::Joystick,
    ControlKind::Tap,
    ControlKind::Hold,
    ControlKind::Repeat,
    ControlKind::Swipe,
    ControlKind::Macro,
];

const SF_JOY: JoyStyle = JoyStyle {
    ring: Ring::Dash,
    ring_width: 0.5,
    arrows: true,
    knob: Knob::Flat,
    knob_radius: 18.0,
    letter_radius: 36.0,
    letter_px: 10.0,
    shaft: false,
    travel: 9.0,
    spring_k: 520.0,
    spring_d: 46.0,
    wedge: true,
    trail: false,
};

const SF_PRESS: [Effect; 3] = [
    Effect::Flash,
    Effect::Brackets,
    Effect::Ripple(Shape::Diamond),
];
const TACTICAL_PRESS: [Effect; 3] = [Effect::Flash, Effect::Scan, Effect::Brackets];
const FANTASY_PRESS: [Effect; 1] = [Effect::Ripple(Shape::Circle)];
const NEON_PRESS: [Effect; 2] = [Effect::Glow, Effect::Ripple(Shape::Circle)];
const CASUAL_PRESS: [Effect; 2] = [Effect::Squish, Effect::Confetti(9)];
const ARCADE_PRESS: [Effect; 2] = [Effect::Depth, Effect::RingDot];

const NO_HEAD: Head = Head {
    open: "",
    close: "",
    caps: false,
};

const SF: Theme = Theme {
    id: ThemeId::Sf,
    palette: SF_PALETTE,
    radii: SQUARE,
    panel_line: 1.0,
    frame: Frame::Cut,
    body: Body::Box,
    face: Face::Mono,
    key_bold: true,
    caption_bold: false,
    skew: 0.0,
    round_kinds: &SF_ROUND,
    head: Head {
        open: "[ ",
        close: " ]",
        caps: true,
    },
    legend_split: true,
    joy: SF_JOY,
    press: &SF_PRESS,
    held: Held::Fill,
};

/// Every design, in [`ThemeId::ALL`]'s order.
pub static THEMES: [Theme; 6] = [
    SF,
    Theme {
        id: ThemeId::Tactical,
        palette: TACTICAL_PALETTE,
        press: &TACTICAL_PRESS,
        ..SF
    },
    Theme {
        id: ThemeId::Fantasy,
        palette: FANTASY_PALETTE,
        radii: Radii {
            panel: 2.0,
            button: 2.0,
            caption: 2.0,
            switch: PILL,
            badge: 2.0,
            led: PILL,
        },
        panel_line: 1.0,
        frame: Frame::Quest,
        body: Body::Hex,
        face: Face::Gothic,
        key_bold: true,
        caption_bold: true,
        skew: 0.0,
        round_kinds: &FANTASY_ROUND,
        head: NO_HEAD,
        legend_split: false,
        joy: JoyStyle {
            ring: Ring::None,
            ring_width: 1.2,
            arrows: true,
            knob: Knob::Flat,
            knob_radius: 17.0,
            letter_radius: 37.0,
            letter_px: 10.0,
            shaft: false,
            travel: 18.0,
            spring_k: 340.0,
            spring_d: 24.0,
            wedge: true,
            trail: false,
        },
        press: &FANTASY_PRESS,
        held: Held::Squash,
    },
    Theme {
        id: ThemeId::Neon,
        palette: NEON_PALETTE,
        radii: Radii {
            panel: 4.0,
            button: 3.0,
            caption: 3.0,
            switch: PILL,
            badge: PILL,
            led: PILL,
        },
        panel_line: 1.0,
        frame: Frame::Esports,
        body: Body::Esports,
        face: Face::Display,
        key_bold: true,
        caption_bold: true,
        skew: -8.0,
        round_kinds: &NEON_ROUND,
        head: NO_HEAD,
        legend_split: true,
        joy: JoyStyle {
            ring: Ring::None,
            ring_width: 2.0,
            arrows: true,
            knob: Knob::Hollow,
            knob_radius: 19.0,
            letter_radius: 40.0,
            letter_px: 10.0,
            shaft: false,
            travel: 20.0,
            spring_k: 380.0,
            spring_d: 26.0,
            wedge: true,
            trail: true,
        },
        press: &NEON_PRESS,
        held: Held::Glow,
    },
    Theme {
        id: ThemeId::Casual,
        palette: CASUAL_PALETTE,
        radii: Radii {
            panel: 15.0,
            button: 9.0,
            caption: 7.0,
            switch: PILL,
            badge: PILL,
            led: PILL,
        },
        panel_line: 0.0,
        frame: Frame::Soft,
        body: Body::Bubble,
        face: Face::Round,
        key_bold: true,
        caption_bold: true,
        skew: 0.0,
        round_kinds: &NEON_ROUND,
        head: NO_HEAD,
        legend_split: true,
        joy: JoyStyle {
            ring: Ring::Dot,
            ring_width: 1.6,
            arrows: true,
            knob: Knob::Soft,
            knob_radius: 19.0,
            letter_radius: 37.0,
            letter_px: 10.5,
            shaft: false,
            travel: 15.0,
            spring_k: 260.0,
            spring_d: 12.0,
            wedge: true,
            trail: false,
        },
        press: &CASUAL_PRESS,
        held: Held::Squash,
    },
    Theme {
        id: ThemeId::Arcade,
        palette: ARCADE_PALETTE,
        radii: Radii {
            panel: 14.0,
            button: 8.0,
            caption: 6.0,
            switch: PILL,
            badge: PILL,
            led: PILL,
        },
        panel_line: 1.0,
        frame: Frame::Glass,
        body: Body::Glass,
        face: Face::Text,
        key_bold: true,
        caption_bold: false,
        skew: 0.0,
        round_kinds: &ARCADE_ROUND,
        head: NO_HEAD,
        legend_split: false,
        joy: JoyStyle {
            ring: Ring::None,
            ring_width: 0.0,
            arrows: false,
            knob: Knob::Glass,
            knob_radius: 19.0,
            letter_radius: 37.0,
            letter_px: 10.0,
            shaft: true,
            travel: 28.0,
            spring_k: 340.0,
            spring_d: 15.0,
            wedge: false,
            trail: false,
        },
        press: &ARCADE_PRESS,
        held: Held::Depth,
    },
];

/// Outlines for the bodies and frames the designs draw, as points around the shape (clockwise
/// on the screen), so every host fills them as one polygon.
pub mod shape {
    /// `rect` (left, top, right, bottom) with corners rounded by `radius`.
    pub fn rounded(rect: [f32; 4], radius: f32) -> Vec<(f32, f32)> {
        let r = radius
            .min((rect[2] - rect[0]) / 2.0)
            .min((rect[3] - rect[1]) / 2.0)
            .max(0.0);
        if r < 0.5 {
            return vec![
                (rect[0], rect[1]),
                (rect[2], rect[1]),
                (rect[2], rect[3]),
                (rect[0], rect[3]),
            ];
        }
        let steps = ((r / 2.0).ceil() as usize).clamp(2, 12);
        let corners = [
            (rect[2] - r, rect[1] + r, -std::f32::consts::FRAC_PI_2),
            (rect[2] - r, rect[3] - r, 0.0),
            (rect[0] + r, rect[3] - r, std::f32::consts::FRAC_PI_2),
            (rect[0] + r, rect[1] + r, std::f32::consts::PI),
        ];
        let mut out = Vec::with_capacity(4 * (steps + 1));
        for (cx, cy, from) in corners {
            for step in 0..=steps {
                let a = from + std::f32::consts::FRAC_PI_2 * step as f32 / steps as f32;
                out.push((cx + r * a.cos(), cy + r * a.sin()));
            }
        }
        out
    }

    /// The flat-topped hexagon the fantasy design draws a button as, inside `rect`.
    pub fn hexagon(rect: [f32; 4]) -> Vec<(f32, f32)> {
        let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
        let at = |x: f32, y: f32| (rect[0] + w * x, rect[1] + h * y);
        vec![
            at(0.27, 0.08),
            at(0.73, 0.08),
            at(0.96, 0.5),
            at(0.73, 0.92),
            at(0.27, 0.92),
            at(0.04, 0.5),
        ]
    }

    /// `points` slanted by `degrees` about the centre of `rect` (negative leans right).
    pub fn skewed(points: Vec<(f32, f32)>, rect: [f32; 4], degrees: f32) -> Vec<(f32, f32)> {
        if degrees == 0.0 {
            return points;
        }
        let k = (-degrees).to_radians().tan();
        let cy = (rect[1] + rect[3]) / 2.0;
        points
            .into_iter()
            .map(|(x, y)| (x - (y - cy) * k, y))
            .collect()
    }

    /// A four-pointed star `size` across at `centre`, turned by `turn` radians.
    pub fn star(centre: (f32, f32), size: f32, turn: f32) -> Vec<(f32, f32)> {
        let (outer, inner) = (size / 2.0, size * 0.16);
        (0..8)
            .map(|i| {
                let a = turn + std::f32::consts::FRAC_PI_4 * i as f32 - std::f32::consts::FRAC_PI_2;
                let r = if i % 2 == 0 { outer } else { inner };
                (centre.0 + r * a.cos(), centre.1 + r * a.sin())
            })
            .collect()
    }

    /// A square `side` across at `centre`, turned by `turn` radians.
    pub fn square(centre: (f32, f32), side: f32, turn: f32) -> Vec<(f32, f32)> {
        let r = side / std::f32::consts::SQRT_2;
        (0..4)
            .map(|i| {
                let a = turn + std::f32::consts::FRAC_PI_4 + std::f32::consts::FRAC_PI_2 * i as f32;
                (centre.0 + r * a.cos(), centre.1 + r * a.sin())
            })
            .collect()
    }
}

/// How long the longest of `theme`'s press effects runs, or, with `reduced` motion, how long
/// its short form runs.
pub fn press_length(theme: &Theme, reduced: bool) -> Duration {
    if reduced {
        return REDUCED_PRESS;
    }
    theme
        .press
        .iter()
        .map(|effect| effect.length())
        .max()
        .unwrap_or_default()
}

/// How long every effect runs when the user asked the system for less motion: a press still
/// shows, briefly and without moving the control.
pub const REDUCED_PRESS: Duration = Duration::from_millis(100);

/// What the press effects make of a control at one moment: how it is scaled about its centre
/// (wide, high), whether its fill flashes, how much it glows (0 to 1), and the shapes drawn
/// around it (rings, brackets, sparks), as the HUD's primitives.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PressLook {
    pub scale: (f32, f32),
    pub flash: bool,
    pub glow: f32,
    pub prims: Vec<crate::key_map_hud::Prim>,
}

/// A small deterministic random number in 0 to 1 for the `n`th particle of press `seed`, so
/// the same press draws the same particles on every frame and in every test.
fn noise(seed: u32, n: u32) -> f32 {
    let mut x = seed
        .wrapping_mul(0x9e37_79b9)
        .wrapping_add(n.wrapping_mul(0x85eb_ca6b));
    x ^= x >> 15;
    x = x.wrapping_mul(0x2c1b_3c6d);
    x ^= x >> 12;
    (x & 0xffff) as f32 / 65535.0
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// Interpolates the key frames `frames` (time 0 to 1, value) at `t`.
fn keyed(frames: &[(f32, f32)], t: f32) -> f32 {
    for pair in frames.windows(2) {
        let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
        if t <= t1 {
            let part = if t1 > t0 { (t - t0) / (t1 - t0) } else { 1.0 };
            return v0 + (v1 - v0) * part.clamp(0.0, 1.0);
        }
    }
    frames.last().map_or(1.0, |frame| frame.1)
}

fn with_alpha(color: Color, alpha: f32) -> Color {
    (color.0, color.1, color.2, color.3 * alpha.clamp(0.0, 1.0))
}

/// The press effects of `theme` on a control drawn in `rect` (round or not), `elapsed` after
/// the press, at `scale`. `seed` tells one press from another for the particles. With
/// `reduced` motion only the flash and a glow show, for [`REDUCED_PRESS`]; nothing moves.
pub fn press_look(
    theme: &Theme,
    rect: [f32; 4],
    round: bool,
    elapsed: Duration,
    seed: u32,
    scale: f32,
    reduced: bool,
) -> PressLook {
    use crate::key_map_hud::Prim;
    let mut look = PressLook {
        scale: (1.0, 1.0),
        ..PressLook::default()
    };
    let p = &theme.palette;
    let centre = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
    let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
    let reach = w.max(h);
    let line = (2.0 * scale).max(2.0);
    if reduced {
        if elapsed < REDUCED_PRESS {
            look.flash = true;
            look.glow = 1.0 - elapsed.as_secs_f32() / REDUCED_PRESS.as_secs_f32();
        }
        return look;
    }
    for effect in theme.press {
        let length = effect.length().as_secs_f32();
        let t = elapsed.as_secs_f32() / length;
        if !(0.0..1.0).contains(&t) {
            continue;
        }
        match *effect {
            Effect::Flash => look.flash = true,
            Effect::Brackets => {
                let grow = 0.92 + (1.45 - 0.92) * ease_out(t);
                let alpha = 1.0 - t;
                let (hw, hh) = (
                    (w + 8.0 * scale) * grow / 2.0,
                    (h + 8.0 * scale) * grow / 2.0,
                );
                let arm = (hw.min(hh) * 2.0) * 0.26;
                let color = with_alpha(p.accent_light, alpha);
                let (l, tp, r, b) = (centre.0 - hw, centre.1 - hh, centre.0 + hw, centre.1 + hh);
                for (corner, dx, dy) in [
                    ((l, tp), 1.0, 1.0),
                    ((r, tp), -1.0, 1.0),
                    ((l, b), 1.0, -1.0),
                    ((r, b), -1.0, -1.0),
                ] {
                    look.prims.push(Prim::Line {
                        from: corner,
                        to: (corner.0 + dx * arm, corner.1),
                        color,
                        width: line,
                    });
                    look.prims.push(Prim::Line {
                        from: corner,
                        to: (corner.0, corner.1 + dy * arm),
                        color,
                        width: line,
                    });
                }
            }
            Effect::Ripple(shape) => {
                let grow = 0.3 + 1.2 * ease_out(t);
                let side = reach * 1.05 * grow;
                let color = with_alpha(p.accent_light, 1.0 - t);
                match shape {
                    Shape::Circle => look.prims.push(Prim::Circle {
                        centre,
                        radius: side / 2.0,
                        fill: None,
                        stroke: Some((color, line)),
                        dashed: false,
                    }),
                    Shape::Diamond => {
                        let turn = std::f32::consts::FRAC_PI_4 * (1.0 - ease_out(t));
                        look.prims.push(Prim::Polygon {
                            points: shape::square(centre, side, turn),
                            fill: None,
                            stroke: Some((color, line)),
                        });
                        let half = side * 0.75;
                        look.prims.push(Prim::Line {
                            from: (centre.0 - half, centre.1),
                            to: (centre.0 + half, centre.1),
                            color,
                            width: 1.0,
                        });
                        look.prims.push(Prim::Line {
                            from: (centre.0, centre.1 - half),
                            to: (centre.0, centre.1 + half),
                            color,
                            width: 1.0,
                        });
                    }
                }
            }
            Effect::Scan => {
                let alpha = keyed(
                    &[(0.0, 1.0), (0.3, 1.0), (0.45, 0.3), (0.6, 1.0), (1.0, 0.0)],
                    t,
                );
                let box_ = [rect[0] - 3.0, rect[1] - 3.0, rect[2] + 3.0, rect[3] + 3.0];
                look.prims.push(Prim::Rect {
                    rect: box_,
                    fill: None,
                    stroke: Some((with_alpha(p.accent_light, alpha), 1.0_f32.max(scale))),
                    dashed: false,
                });
                let mut y = box_[1] + 3.0 * scale;
                while y < box_[3] {
                    look.prims.push(Prim::Line {
                        from: (box_[0], y),
                        to: (box_[2], y),
                        color: with_alpha(p.accent_fill, alpha),
                        width: 1.0,
                    });
                    y += 4.0 * scale;
                }
                let sweep = (elapsed.as_secs_f32() / 0.32).min(1.0);
                let at = box_[1] + (box_[3] - box_[1]) * (sweep * 1.35 - 0.3);
                if at > box_[1] && at < box_[3] {
                    look.prims.push(Prim::Line {
                        from: (box_[0], at),
                        to: (box_[2], at),
                        color: with_alpha(p.lit, 0.9 * alpha),
                        width: 2.0 * scale,
                    });
                }
            }
            Effect::Sparks(count) | Effect::Confetti(count) => {
                let confetti = matches!(effect, Effect::Confetti(_));
                let colors = if confetti { p.confetti } else { p.sparks };
                for i in 0..u32::from(count) {
                    let r = |k: u32| noise(seed, i * 4 + k);
                    let color = colors[i as usize % colors.len().max(1)];
                    let (x, y, size, alpha);
                    if confetti {
                        let dx = (r(0) - 0.5) * reach * 1.6;
                        let up = -reach * (0.5 + r(1) * 0.4);
                        let down = reach * (0.3 + r(2) * 0.4);
                        let rise = keyed(&[(0.0, 0.0), (0.4, 1.0), (1.0, 1.0)], ease_out(t));
                        let fall = keyed(&[(0.0, 0.0), (0.4, 0.0), (1.0, 1.0)], t);
                        x = centre.0 + dx * (0.7 * rise + 0.3 * fall);
                        y = centre.1 - h * 0.3 + up * rise * (1.0 - fall) + down * fall;
                        size = reach * (0.08 + r(3) * 0.07) * (0.3 + 0.7 * rise);
                        alpha = 1.0 - fall;
                    } else {
                        let a = i as f32 / f32::from(count) * std::f32::consts::TAU + r(0) * 0.4;
                        let d = reach * (0.6 + r(1) * 0.6) * ease_out(t);
                        x = centre.0 + a.cos() * d;
                        y = centre.1 + a.sin() * d;
                        size = reach * (0.12 + r(2) * 0.12) * (0.4 + 0.6 * t);
                        alpha = keyed(&[(0.0, 1.0), (0.7, 1.0), (1.0, 0.0)], t);
                    }
                    let turn = r(3) * std::f32::consts::TAU * t;
                    let points = if confetti && i % 2 == 1 {
                        shape::rounded(
                            [
                                x - size / 2.0,
                                y - size / 2.0,
                                x + size / 2.0,
                                y + size / 2.0,
                            ],
                            size / 2.0,
                        )
                    } else if confetti {
                        shape::square((x, y), size, turn)
                    } else {
                        shape::star((x, y), size, turn)
                    };
                    look.prims.push(Prim::Polygon {
                        points,
                        fill: Some(with_alpha(color, alpha)),
                        stroke: None,
                    });
                }
            }
            Effect::Bounce => {
                let s = keyed(
                    &[
                        (0.0, 1.0),
                        (0.25, 0.84),
                        (0.6, 1.12),
                        (0.8, 0.97),
                        (1.0, 1.0),
                    ],
                    t,
                );
                look.scale = (look.scale.0 * s, look.scale.1 * s);
            }
            Effect::Squish => {
                let sx = keyed(
                    &[
                        (0.0, 1.0),
                        (0.2, 1.2),
                        (0.45, 0.88),
                        (0.7, 1.05),
                        (1.0, 1.0),
                    ],
                    t,
                );
                let sy = keyed(
                    &[
                        (0.0, 1.0),
                        (0.2, 0.78),
                        (0.45, 1.12),
                        (0.7, 0.96),
                        (1.0, 1.0),
                    ],
                    t,
                );
                look.scale = (look.scale.0 * sx, look.scale.1 * sy);
            }
            Effect::Depth => {
                let s = keyed(&[(0.0, 1.0), (0.35, 0.88), (1.0, 1.0)], t);
                look.scale = (look.scale.0 * s, look.scale.1 * s);
            }
            Effect::Glow => {
                // Flickers as the approved design's steps: bright, off, brighter, faint,
                // bright, gone.
                let g = match t {
                    t if t < 0.12 => 0.8,
                    t if t < 0.22 => 0.0,
                    t if t < 0.34 => 1.0,
                    t if t < 0.48 => 0.3,
                    _ => 0.7 * (1.0 - t) / 0.52,
                };
                look.glow = look.glow.max(g);
            }
            Effect::Trail => {
                let grow = 1.0 + 0.35 * t;
                let (hw, hh) = (w * grow / 2.0, h * grow / 2.0);
                let ghost = [centre.0 - hw, centre.1 - hh, centre.0 + hw, centre.1 + hh];
                let color = with_alpha(p.accent_light, 0.8 * (1.0 - t));
                look.prims.push(if round {
                    Prim::Circle {
                        centre,
                        radius: hw,
                        fill: None,
                        stroke: Some((color, line)),
                        dashed: false,
                    }
                } else {
                    Prim::Polygon {
                        points: shape::rounded(ghost, theme.radii.button * scale),
                        fill: None,
                        stroke: Some((color, line)),
                    }
                });
            }
            Effect::RingDot => {
                let grow = 0.3 + 1.2 * ease_out(t);
                look.prims.push(Prim::Circle {
                    centre,
                    radius: reach * 0.9 * grow / 2.0,
                    fill: None,
                    stroke: Some((rgb_alpha(0xa9c2ff, 0.95 * (1.0 - t)), 2.0 * scale)),
                    dashed: false,
                });
                let dot_t = (elapsed.as_secs_f32() / 0.4).min(1.0);
                if dot_t < 1.0 {
                    look.prims.push(Prim::Circle {
                        centre,
                        radius: 6.0 * scale * (1.2 - 0.8 * dot_t),
                        fill: Some(with_alpha(p.lit, 1.0 - dot_t)),
                        stroke: None,
                        dashed: false,
                    });
                }
            }
        }
    }
    look
}

const fn rgb_alpha(hex: u32, alpha: f32) -> Color {
    rgb(hex, alpha)
}

/// A joystick knob's spring: where the knob is from the centre and how fast it moves, as
/// fractions of the joystick's radius. It moves only while it has somewhere to go, so a host
/// draws frames for it only then ([`KnobSpring::moving`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct KnobSpring {
    pub at: (f32, f32),
    pub speed: (f32, f32),
}

impl KnobSpring {
    /// Where the keys push the knob, as `push` (each axis from -1 to 1), at full travel of
    /// `joy`, as a fraction of the radius.
    pub fn goal(push: (f32, f32), joy: &JoyStyle) -> (f32, f32) {
        let travel = joy.travel / 50.0;
        (push.0 * travel, push.1 * travel)
    }

    /// Moves the knob `dt` seconds toward `goal`; settles it there when it is close enough
    /// and slow enough to stop.
    pub fn step(&mut self, goal: (f32, f32), joy: &JoyStyle, dt: f32) {
        let dt = dt.clamp(0.0, 0.033);
        let (k, d) = (joy.spring_k, joy.spring_d);
        self.speed.0 += (k * (goal.0 - self.at.0) - d * self.speed.0) * dt;
        self.speed.1 += (k * (goal.1 - self.at.1) - d * self.speed.1) * dt;
        self.at.0 += self.speed.0 * dt;
        self.at.1 += self.speed.1 * dt;
        if !self.moving(goal) {
            self.at = goal;
            self.speed = (0.0, 0.0);
        }
    }

    /// Whether the knob still moves toward `goal`.
    pub fn moving(&self, goal: (f32, f32)) -> bool {
        // The approved design stops at 0.02 of its 100 unit joystick, the same share here.
        (goal.0 - self.at.0).abs()
            + (goal.1 - self.at.1).abs()
            + self.speed.0.abs()
            + self.speed.1.abs()
            > 0.0004 * 50.0
    }
}

/// An icon of the title bar's key map buttons. Each host draws its own system icon for it:
/// Windows a Segoe Fluent Icons glyph, macOS an SF Symbol, GNOME an Adwaita symbolic icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleIcon {
    Help,
    /// The key hints.
    Eye,
    /// The editor.
    Pen,
}

impl TitleIcon {
    /// The Segoe Fluent Icons (or Segoe MDL2 Assets) glyph.
    pub fn fluent_glyph(self) -> char {
        match self {
            TitleIcon::Help => '\u{E9CE}',
            TitleIcon::Eye => '\u{E7B3}',
            TitleIcon::Pen => '\u{E70F}',
        }
    }

    /// The SF Symbol's name.
    pub fn sf_symbol(self) -> &'static str {
        match self {
            TitleIcon::Help => "questionmark.circle",
            TitleIcon::Eye => "eye",
            TitleIcon::Pen => "pencil",
        }
    }

    /// The freedesktop (Adwaita) symbolic icon's name.
    pub fn symbolic_name(self) -> &'static str {
        match self {
            TitleIcon::Help => "dialog-question-symbolic",
            TitleIcon::Eye => "view-reveal-symbolic",
            TitleIcon::Pen => "document-edit-symbolic",
        }
    }
}

fn channel_light(c: f32) -> f32 {
    if c <= 0.039_28 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// A color's relative luminance (WCAG).
pub fn luminance(color: Color) -> f32 {
    0.2126 * channel_light(color.0)
        + 0.7152 * channel_light(color.1)
        + 0.0722 * channel_light(color.2)
}

/// The contrast ratio of two colors (WCAG), from 1 to 21.
pub fn contrast(a: Color, b: Color) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

fn to_hsl(c: Color) -> (f32, f32, f32) {
    let (r, g, b) = (c.0, c.1, c.2);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h.rem_euclid(360.0), s, l)
}

fn from_hsl(h: f32, s: f32, l: f32, alpha: f32) -> Color {
    let f = |n: f32| {
        let k = (n + h / 30.0) % 12.0;
        let a = s * l.min(1.0 - l);
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    (f(0.0), f(8.0), f(4.0), alpha)
}

/// The accent of an app's title bar buttons: the app's own color (`app`: its task
/// description's primary color, else its theme's colorPrimary, else its icon's dominant
/// color), moved in lightness only (hue and saturation kept) until it has 3:1 contrast with
/// the title bar (`bar`); the system's accent (`system`) when the app gives none or no
/// lightness reaches 3:1.
pub fn title_accent(app: Option<Color>, system: Color, bar: Color) -> Color {
    let Some(color) = app else {
        return system;
    };
    let (h, s, mut l) = to_hsl(color);
    let dark = luminance(bar) < 0.2;
    let mut c = (color.0, color.1, color.2, 1.0);
    for _ in 0..40 {
        if contrast(c, bar) >= 3.0 {
            return c;
        }
        l = (l + if dark { 0.02 } else { -0.02 }).clamp(0.0, 1.0);
        c = from_hsl(h, s, l, 1.0);
    }
    if contrast(c, bar) >= 3.0 {
        c
    } else {
        system
    }
}

/// A place a design gives a control of its own: its centre as fractions of the window's width
/// and height, and its radius as a fraction of the window's smaller side.
pub type Slot = (f32, f32, f32);

/// Where the design puts the action controls (taps, holds, repeats, swipes and macros) the
/// user has not placed themselves, biggest first; empty for a design that leaves every control
/// where it is. Fantasy packs them in a honeycomb at the bottom right, in hexes of three sizes.
pub fn layout(id: ThemeId) -> &'static [Slot] {
    match id {
        ThemeId::Fantasy => &[
            (0.894, 0.805, 0.0756),
            (0.822, 0.695, 0.0667),
            (0.936, 0.650, 0.0444),
            (0.760, 0.805, 0.0444),
            (0.814, 0.885, 0.0444),
        ],
        _ => &[],
    }
}

/// Whether the design's layout places controls of `kind`.
fn arranged(kind: ControlKind) -> bool {
    matches!(
        kind,
        ControlKind::Tap
            | ControlKind::Hold
            | ControlKind::Repeat
            | ControlKind::Swipe
            | ControlKind::Macro
    )
}

/// `map` as design `id` shows and plays it: its action controls the user has not placed go to
/// the design's slots, in order, until the slots run out. Touches follow what is shown.
pub fn laid_out(map: &KeyMap, id: ThemeId) -> KeyMap {
    let slots = layout(id);
    if slots.is_empty() {
        return map.clone();
    }
    let mut laid = map.clone();
    let mut free = slots.iter();
    for control in laid.controls.iter_mut() {
        if control.placed || !arranged(control.kind) {
            continue;
        }
        let Some(&(x, y, radius)) = free.next() else {
            break;
        };
        control.x = x;
        control.y = y;
        control.radius = radius;
    }
    laid
}

/// Whether two controls are the same one, wherever they are.
fn same(a: &KeyControl, b: &KeyControl) -> bool {
    a.kind == b.kind && a.keys == b.keys && a.mouse_button == b.mouse_button
}

/// What the editor `made` from `laid` (the map as the design laid it out) keeps of `raw` (the
/// map as stored): a control still where the design put it keeps its own place, so another
/// design shows it there again; a control the user moved, sized or added is placed.
pub fn settled(made: &KeyMap, laid: &KeyMap, raw: &KeyMap) -> KeyMap {
    let mut kept = made.clone();
    for control in kept.controls.iter_mut() {
        if control.placed {
            continue;
        }
        let shown = laid.controls.iter().find(|was| same(was, control));
        let stored = raw.controls.iter().find(|was| same(was, control));
        match (shown, stored) {
            (Some(shown), Some(stored))
                if (shown.x, shown.y, shown.radius) == (control.x, control.y, control.radius) =>
            {
                control.x = stored.x;
                control.y = stored.y;
                control.radius = stored.radius;
            }
            _ => control.placed = true,
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_map_hud::Prim;

    #[test]
    fn fr44_there_are_six_designs_and_each_has_its_tokens() {
        let keys: Vec<&str> = ThemeId::ALL.iter().map(|id| id.key()).collect();
        assert_eq!(
            keys,
            ["sf", "tactical", "fantasy", "neon", "casual", "arcade"]
        );
        for id in ThemeId::ALL {
            let theme = id.theme();
            assert_eq!(theme.id, id);
            assert_eq!(ThemeId::from_key(id.key()), Some(id));
            assert!(!theme.press.is_empty(), "{id:?} shows something on a press");
            assert!(theme.round(ControlKind::Joystick));
        }
        // The default design is SF, and its earlier name still reads as it.
        assert_eq!(ThemeId::default(), ThemeId::Sf);
        assert_eq!(ThemeId::from_key("basic"), Some(ThemeId::Sf));
        assert_eq!(SF.palette.accent, rgb(0x7ea6ff, 1.0));
        assert_eq!(SF.palette.accent_light, rgb(0xa9c2ff, 1.0));
        assert_eq!(SF.palette.field, rgb(0x0b0e15, 1.0));
    }

    #[test]
    fn fr44_tactical_is_sf_in_amber() {
        let (sf, tactical) = (ThemeId::Sf.theme(), ThemeId::Tactical.theme());
        assert_eq!(sf.body, tactical.body);
        assert_eq!(sf.frame, tactical.frame);
        assert_eq!(sf.radii, tactical.radii);
        assert_eq!(tactical.palette.accent, rgb(0xf5b82e, 1.0));
        assert!(tactical.press.contains(&Effect::Scan));
    }

    #[test]
    fn fr44_an_apps_own_design_wins_over_the_default() {
        assert_eq!(resolve("neon", ThemeId::Casual), ThemeId::Neon);
        assert_eq!(resolve("", ThemeId::Casual), ThemeId::Casual);
        // A name this DSA does not know follows the default.
        assert_eq!(resolve("hologram", ThemeId::Arcade), ThemeId::Arcade);
    }

    #[test]
    fn fr44_each_design_shows_its_own_press_effect_and_then_nothing() {
        let rect = [100.0, 100.0, 160.0, 160.0];
        for id in ThemeId::ALL {
            let theme = id.theme();
            let early = press_look(theme, rect, false, Duration::from_millis(60), 7, 1.0, false);
            let moved = early.scale != (1.0, 1.0);
            assert!(
                early.flash || moved || early.glow > 0.0 || !early.prims.is_empty(),
                "{id:?} shows its press"
            );
            let done = press_look(
                theme,
                rect,
                false,
                press_length(theme, false) + Duration::from_millis(1),
                7,
                1.0,
                false,
            );
            assert_eq!(
                done,
                PressLook {
                    scale: (1.0, 1.0),
                    ..PressLook::default()
                }
            );
        }
        // Casual throws its confetti, nine pieces.
        let casual = press_look(
            ThemeId::Casual.theme(),
            rect,
            false,
            Duration::from_millis(200),
            3,
            1.0,
            false,
        );
        let pieces = casual
            .prims
            .iter()
            .filter(|prim| matches!(prim, Prim::Polygon { fill: Some(_), .. }))
            .count();
        assert_eq!(pieces, 9);
        assert_ne!(casual.scale, (1.0, 1.0), "and squishes");
    }

    #[test]
    fn fr44_less_motion_keeps_a_short_flash_and_moves_nothing() {
        for id in ThemeId::ALL {
            let look = press_look(
                id.theme(),
                [0.0, 0.0, 40.0, 40.0],
                false,
                Duration::from_millis(20),
                1,
                1.0,
                true,
            );
            assert!(look.flash);
            assert_eq!(look.scale, (1.0, 1.0));
            assert!(look.prims.is_empty());
        }
        assert_eq!(press_length(ThemeId::Casual.theme(), true), REDUCED_PRESS);
    }

    #[test]
    fn fr44_the_knob_springs_to_where_the_keys_push_it_and_stops() {
        let joy = &ThemeId::Arcade.theme().joy;
        let goal = KnobSpring::goal((1.0, 0.0), joy);
        let mut knob = KnobSpring::default();
        let mut overshot = false;
        let mut steps = 0;
        while knob.moving(goal) && steps < 1000 {
            knob.step(goal, joy, 1.0 / 60.0);
            overshot |= knob.at.0 > goal.0 + 0.01;
            steps += 1;
        }
        assert!(steps < 1000, "the knob settles");
        assert_eq!(knob.at, goal);
        assert!(overshot, "arcade's soft spring overshoots and comes back");
        // SF's stiff spring barely travels.
        assert!(KnobSpring::goal((1.0, 0.0), &ThemeId::Sf.theme().joy).0 < goal.0);
    }

    #[test]
    fn fr44_the_title_bar_accent_has_three_to_one_contrast() {
        let bar = rgb(0x202020, 1.0);
        let system = rgb(0x4cc2ff, 1.0);
        // A dark green app color is lightened until it reads on the dark bar.
        let green = title_accent(Some(rgb(0x1f8a3b, 1.0)), system, bar);
        assert!(contrast(green, bar) >= 3.0);
        assert_ne!(green, system);
        // No app color: the system's accent.
        assert_eq!(title_accent(None, system, bar), system);
    }

    #[test]
    fn fr44_each_platform_names_its_own_system_icons() {
        assert_eq!(TitleIcon::Help.fluent_glyph(), '\u{E9CE}');
        assert_eq!(TitleIcon::Eye.fluent_glyph(), '\u{E7B3}');
        assert_eq!(TitleIcon::Pen.fluent_glyph(), '\u{E70F}');
        assert_eq!(TitleIcon::Help.sf_symbol(), "questionmark.circle");
        assert_eq!(TitleIcon::Eye.sf_symbol(), "eye");
        assert_eq!(TitleIcon::Pen.sf_symbol(), "pencil");
        assert_eq!(TitleIcon::Help.symbolic_name(), "dialog-question-symbolic");
        assert_eq!(TitleIcon::Eye.symbolic_name(), "view-reveal-symbolic");
        assert_eq!(TitleIcon::Pen.symbolic_name(), "document-edit-symbolic");
    }

    #[test]
    fn fr44_the_round_face_and_segoe_are_centred_by_their_ink() {
        assert!(Face::Round.ink_shift() > 0.0);
        assert!(Face::Text.ink_shift() < 0.0);
        assert_eq!(Face::Mono.ink_shift(), 0.0);
    }

    #[test]
    fn fr44_shapes_close_around_their_rectangle() {
        let rect = [0.0, 0.0, 100.0, 50.0];
        for points in [
            shape::rounded(rect, 10.0),
            shape::hexagon(rect),
            shape::skewed(shape::rounded(rect, 3.0), rect, -8.0),
        ] {
            assert!(points.len() >= 4);
            for (x, y) in points {
                assert!((-10.0..=110.0).contains(&x) && (-0.5..=50.5).contains(&y));
            }
        }
    }

    #[test]
    fn fr44_fantasy_packs_the_unplaced_action_controls_in_its_honeycomb() {
        let mut map = KeyMap::empty("com.example.game");
        map.controls = vec![
            KeyControl::new(ControlKind::Joystick, 0.2, 0.7),
            KeyControl::new(ControlKind::Tap, 0.5, 0.5),
            KeyControl {
                placed: true,
                ..KeyControl::new(ControlKind::Hold, 0.3, 0.3)
            },
            KeyControl::new(ControlKind::Repeat, 0.6, 0.4),
        ];
        // Other designs leave every control where it is.
        assert_eq!(laid_out(&map, ThemeId::Sf), map);
        let laid = laid_out(&map, ThemeId::Fantasy);
        let slots = layout(ThemeId::Fantasy);
        assert_eq!((laid.controls[0].x, laid.controls[0].y), (0.2, 0.7));
        assert_eq!(
            (
                laid.controls[1].x,
                laid.controls[1].y,
                laid.controls[1].radius
            ),
            slots[0]
        );
        // The user's own place wins.
        assert_eq!((laid.controls[2].x, laid.controls[2].y), (0.3, 0.3));
        assert_eq!(
            (
                laid.controls[3].x,
                laid.controls[3].y,
                laid.controls[3].radius
            ),
            slots[1]
        );
        // Moving one in the editor places it; the rest keep their stored places.
        let mut made = laid.clone();
        made.controls[3].x = 0.7;
        let kept = settled(&made, &laid, &map);
        assert_eq!((kept.controls[1].x, kept.controls[1].y), (0.5, 0.5));
        assert!(!kept.controls[1].placed);
        assert!(kept.controls[3].placed);
        assert_eq!(kept.controls[3].x, 0.7);
    }
}
