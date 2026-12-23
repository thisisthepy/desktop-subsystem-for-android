//! The words DSA shows or says in its own interface that every host shares, one table for
//! each part, in each of the languages the interface is shown in ([`crate::ui_language`]).
//!
//! A host keeps only the words its operating system owns (a menu item the desktop names
//! itself, a shortcut key written the way that system writes it) and takes the rest from
//! here, so a translation is corrected in one place.
//!
//! The tables here do not know which guest runs. Words that only one guest's features use (the
//! root approval and the install policy of Android, for example) are that guest's module's own
//! table, built on [`fill`] and the same languages, so this module calls nothing of theirs.

pub mod bluetooth_pairing;
pub mod caption;
// The key map's words and the shortcut question's are the shared core's as they are.
pub use dsx_base::ui_text::pin_shortcut;
pub use dsx_window::ui_text::{key_map, key_map_kinds, key_map_theme};
pub mod stack_tray;
/// The words of the items DSA adds to a task window's menu (the shared core's), under the
/// names DSA's hosts use.
pub mod window_menu {
    pub use dsx_base::ui_text::window_menu::*;
    pub use dsx_base::ui_text::window_menu::{menu_text as dsa_menu_text, MenuText as DsaMenuText};
}

pub use dsx_base::ui_text::fill;
