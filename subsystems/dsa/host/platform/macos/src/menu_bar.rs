//! The menu bar extra's image for each state badge.
//!
//! The image is a filled glyph in the manner of SF Symbols' ".fill" variants, black on a
//! clear background so that the item marks it as a template image and the system colours it
//! for the menu bar. A state badge is part of the image: a solid disc at the bottom right with
//! its mark knocked out. Which badge shows is [`dsa_host_core::stack_tray::badge`]'s choice.
//! `subsystems/dsa/host/brand/generate.py` renders the images at 18 points, @1x and @2x.

use dsa_host_core::stack_tray::TrayBadge;

/// The name of the image in the bundle's resources (`<name>.png` and `<name>@2x.png`).
pub fn image_name(badge: TrayBadge) -> &'static str {
    match badge {
        TrayBadge::None => "MenuBarTemplate",
        TrayBadge::Stopped => "MenuBarTemplate-stopped",
        TrayBadge::Attention => "MenuBarTemplate-attention",
    }
}
