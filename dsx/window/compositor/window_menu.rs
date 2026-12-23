//! The items the subsystem adds to a task window's menu, whichever desktop shows the menu.
//!
//! Every host offers the same guest items in the same order, after the items the desktop
//! names itself: Full screen (where the desktop has no full screen of its own to offer), New
//! window (only for an app that supports several windows, since its second task would only
//! bring the first to the front), Screenshot, Aspect ratio, Open by default and App info.
//! Which of them the window manager carries out, and which the window host takes itself, is
//! decided here too. How a desktop draws them (an access key in the label, an ellipsis, a
//! command ID) stays with its host.

use crate::compositor::aspect::Aspect;
use crate::compositor::window_hosts::MenuAction;
use dsx_base::ui_text::window_menu::MenuText;

/// An item the subsystem adds to a task window's menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuestItem {
    /// Fills the monitor, or leaves full screen, as F11 does.
    FullScreen,
    NewWindow,
    Screenshot,
    AspectRatio,
    OpenByDefault,
    AppInfo,
}

impl GuestItem {
    /// What the window manager does for the item; `None` for Full screen and Screenshot,
    /// which the window host takes itself, since it has the window and its frames.
    pub fn action(self) -> Option<MenuAction> {
        match self {
            GuestItem::NewWindow => Some(MenuAction::NewWindow),
            GuestItem::AspectRatio => Some(MenuAction::AspectRatio),
            GuestItem::OpenByDefault => Some(MenuAction::OpenByDefault),
            GuestItem::AppInfo => Some(MenuAction::AppInfo),
            GuestItem::FullScreen | GuestItem::Screenshot => None,
        }
    }

    /// The item's words as written, before a desktop's own marks.
    pub fn label(self, text: &MenuText) -> &'static str {
        match self {
            GuestItem::FullScreen => text.full_screen,
            GuestItem::NewWindow => text.new_window,
            GuestItem::Screenshot => text.screenshot,
            GuestItem::AspectRatio => text.aspect_ratio,
            GuestItem::OpenByDefault => text.open_by_default,
            GuestItem::AppInfo => text.app_info,
        }
    }
}

/// The item that turns a window between portrait and landscape, offered while its app cannot be
/// resized ([`super::aspect`]). Each host puts it after the guest items, and its choice goes to
/// the window manager as [`MenuAction::Turn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TurnItem {
    /// The window is portrait and turns to landscape.
    ToLandscape,
    /// The window is landscape and turns to portrait.
    ToPortrait,
}

impl TurnItem {
    /// What the window manager does for the item.
    pub fn action(self) -> MenuAction {
        MenuAction::Turn
    }

    /// The item's words as written, before a desktop's own marks.
    pub fn label(self, text: &MenuText) -> &'static str {
        match self {
            TurnItem::ToLandscape => text.turn_landscape,
            TurnItem::ToPortrait => text.turn_portrait,
        }
    }
}

/// The turn item a window that keeps `aspect` offers; `None` for a window of any shape, which
/// the user resizes freely, and for a square one, which a turn would not change.
pub fn turn_item(aspect: Option<Aspect>) -> Option<TurnItem> {
    let aspect = aspect?;
    if aspect.width > aspect.height {
        Some(TurnItem::ToPortrait)
    } else if aspect.height > aspect.width {
        Some(TurnItem::ToLandscape)
    } else {
        None
    }
}

/// The guest items in order: Full screen when the desktop has none of its own (`full_screen`),
/// New window when the app supports several windows (`new_window`), then Screenshot, Aspect
/// ratio, Open by default and App info.
pub fn guest_items(full_screen: bool, new_window: bool) -> Vec<GuestItem> {
    let mut items = Vec::with_capacity(6);
    if full_screen {
        items.push(GuestItem::FullScreen);
    }
    if new_window {
        items.push(GuestItem::NewWindow);
    }
    items.extend([
        GuestItem::Screenshot,
        GuestItem::AspectRatio,
        GuestItem::OpenByDefault,
        GuestItem::AppInfo,
    ]);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr22_the_guest_items_come_in_the_same_order_on_every_desktop() {
        use GuestItem::*;
        assert_eq!(
            guest_items(true, true),
            [
                FullScreen,
                NewWindow,
                Screenshot,
                AspectRatio,
                OpenByDefault,
                AppInfo
            ]
        );
        assert_eq!(
            guest_items(true, false),
            [FullScreen, Screenshot, AspectRatio, OpenByDefault, AppInfo]
        );
        assert_eq!(
            guest_items(false, true),
            [NewWindow, Screenshot, AspectRatio, OpenByDefault, AppInfo]
        );
    }

    #[test]
    fn fr57_only_a_window_that_keeps_its_shape_offers_to_turn() {
        assert_eq!(turn_item(None), None);
        let portrait = Aspect::of((720, 1280));
        assert_eq!(turn_item(portrait), Some(TurnItem::ToLandscape));
        assert_eq!(
            turn_item(portrait.map(Aspect::turned)),
            Some(TurnItem::ToPortrait)
        );
        assert_eq!(turn_item(Aspect::of((800, 800))), None);
        assert_eq!(TurnItem::ToLandscape.action(), MenuAction::Turn);
    }

    #[test]
    fn fr22_the_window_host_takes_full_screen_and_screenshot_itself() {
        assert_eq!(GuestItem::FullScreen.action(), None);
        assert_eq!(GuestItem::Screenshot.action(), None);
        assert_eq!(GuestItem::NewWindow.action(), Some(MenuAction::NewWindow));
        assert_eq!(
            GuestItem::AspectRatio.action(),
            Some(MenuAction::AspectRatio)
        );
        assert_eq!(
            GuestItem::OpenByDefault.action(),
            Some(MenuAction::OpenByDefault)
        );
        assert_eq!(GuestItem::AppInfo.action(), Some(MenuAction::AppInfo));
    }
}
