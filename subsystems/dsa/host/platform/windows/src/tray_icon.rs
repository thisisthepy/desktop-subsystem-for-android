//! DSA's own notification area icon: which drawing goes on the taskbar, and at which size.
//!
//! The icon is a one colour line glyph with a state badge or none (which badge is
//! [`dsa_host_core::stack_tray::badge`]'s choice), like the system's own tray glyphs, drawn twice: near
//! black for a light taskbar and white for a dark one. Which taskbar the user has is the
//! `SystemUsesLightTheme` value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\
//! Personalize`; the icon's window reads it again when Windows sends `WM_SETTINGCHANGE` with
//! `ImmersiveColorSet`, so the icon changes with the theme without being polled.
//!
//! The `.ico` files are rendered by `subsystems/dsa/host/brand/generate.py` from the glyph's SVG masters, one
//! image per small icon size from 100 % to 300 % scale, so no size is scaled from another.

use dsa_host_core::stack_tray::TrayBadge;

/// The icons for a light taskbar: plain, with the stop badge and with the "!" badge.
pub const FOR_LIGHT_TASKBAR: [&[u8]; 3] = [
    include_bytes!("../resources/icons/tray-light.ico"),
    include_bytes!("../resources/icons/tray-light-stopped.ico"),
    include_bytes!("../resources/icons/tray-light-attention.ico"),
];
/// The icons for a dark taskbar, in the same order.
pub const FOR_DARK_TASKBAR: [&[u8]; 3] = [
    include_bytes!("../resources/icons/tray-dark.ico"),
    include_bytes!("../resources/icons/tray-dark-stopped.ico"),
    include_bytes!("../resources/icons/tray-dark-attention.ico"),
];

/// The sizes each icon holds: the small icon size at 100, 125, 150, 175, 200, 225, 250 and
/// 300 % scale, and the 64 and 256 px images every DSA icon holds.
pub const SIZES: [u32; 10] = [16, 20, 24, 28, 32, 36, 40, 48, 64, 256];

/// The colour of the taskbar the icon sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarTheme {
    Light,
    Dark,
}

impl TaskbarTheme {
    /// The theme from the `SystemUsesLightTheme` value: 1 is a light taskbar. A value that is
    /// missing or anything else is the dark taskbar, Windows 11's default.
    pub fn from_system_uses_light_theme(value: Option<u32>) -> TaskbarTheme {
        match value {
            Some(1) => TaskbarTheme::Light,
            _ => TaskbarTheme::Dark,
        }
    }

    /// The `.ico` drawn for this taskbar with `badge`, a small filled disc at the bottom
    /// right with its mark knocked out, as the system's own tray badges are.
    pub fn icon_file(self, badge: TrayBadge) -> &'static [u8] {
        let index = match badge {
            TrayBadge::None => 0,
            TrayBadge::Stopped => 1,
            TrayBadge::Attention => 2,
        };
        match self {
            TaskbarTheme::Light => FOR_LIGHT_TASKBAR[index],
            TaskbarTheme::Dark => FOR_DARK_TASKBAR[index],
        }
    }
}

/// The PNG image of the icon for `theme` and `badge` that the notification area shows at
/// `size` pixels:
/// the image of that size, else the smallest larger one, else the largest. `None` when the
/// file cannot be read.
pub fn png_for(theme: TaskbarTheme, badge: TrayBadge, size: u32) -> Option<Vec<u8>> {
    let images = dsa_exe_resources::parse_ico(theme.icon_file(badge)).ok()?;
    let side = |image: &dsa_exe_resources::IconImage| match image.width {
        0 => 256,
        width => u32::from(width),
    };
    images
        .iter()
        .filter(|image| side(image) >= size)
        .min_by_key(|image| side(image))
        .or_else(|| images.iter().max_by_key(|image| side(image)))
        .map(|image| image.data.clone())
}
