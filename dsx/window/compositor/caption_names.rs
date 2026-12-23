//! The name a screen reader hears for each button of a task window's title bar, in each of the
//! languages the subsystem's own interface is shown in: the desktop's words for its caption
//! buttons ([`dsx_base::ui_text::caption`]) and the key map's for its cells
//! ([`crate::ui_text::key_map`]).

use dsx_base::ui_language::UiLanguage;
use dsx_base::ui_text::caption::caption_names;

use super::caption::CaptionKind;

/// A title bar button's name in `language`. The maximize button is named Restore while the
/// window is `maximized` (or fills its monitor), as the glyph it shows then says.
pub fn caption_name(kind: CaptionKind, maximized: bool, language: UiLanguage) -> &'static str {
    let [back, system_menu, minimize, maximize, restore, close] = caption_names(language);
    match kind {
        CaptionKind::Back => back,
        CaptionKind::SystemMenu => system_menu,
        CaptionKind::KeyMapSwitch => crate::ui_text::key_map::hud_text(language).switch_name,
        CaptionKind::KeyMapHints => crate::ui_text::key_map::hud_text(language).hints_name,
        CaptionKind::KeyMapEdit => crate::ui_text::key_map::hud_text(language).edit_name,
        CaptionKind::KeyMapHelp => crate::ui_text::key_map_theme::theme_text(language).help,
        CaptionKind::Minimize => minimize,
        CaptionKind::Maximize if maximized => restore,
        CaptionKind::Maximize => maximize,
        CaptionKind::Close => close,
    }
}

/// The back button's name in `language`.
pub fn back_name(language: UiLanguage) -> &'static str {
    caption_name(CaptionKind::Back, false, language)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [CaptionKind; 5] = [
        CaptionKind::Back,
        CaptionKind::SystemMenu,
        CaptionKind::Minimize,
        CaptionKind::Maximize,
        CaptionKind::Close,
    ];

    #[test]
    fn fr44_the_key_map_cells_are_named_as_the_hud_names_them() {
        for language in UiLanguage::ALL {
            let words = crate::ui_text::key_map::hud_text(language);
            for (kind, name) in [
                (CaptionKind::KeyMapSwitch, words.switch_name),
                (CaptionKind::KeyMapHints, words.hints_name),
                (CaptionKind::KeyMapEdit, words.edit_name),
                (
                    CaptionKind::KeyMapHelp,
                    crate::ui_text::key_map_theme::theme_text(language).help,
                ),
            ] {
                assert_eq!(caption_name(kind, false, language), name);
                assert_eq!(caption_name(kind, true, language), name);
                assert!(!name.trim().is_empty(), "{kind:?} in {language:?}");
            }
        }
    }

    #[test]
    fn fr18_every_button_has_its_name() {
        for language in UiLanguage::ALL {
            for kind in KINDS {
                assert!(
                    !caption_name(kind, false, language).trim().is_empty(),
                    "{kind:?} in {language:?}"
                );
            }
        }
    }

    #[test]
    fn fr18_maximize_is_named_restore_while_maximized() {
        for language in UiLanguage::ALL {
            let maximize = caption_name(CaptionKind::Maximize, false, language);
            let restore = caption_name(CaptionKind::Maximize, true, language);
            assert_ne!(maximize, restore, "{language:?}");
            // The other buttons keep their names.
            for kind in [CaptionKind::Minimize, CaptionKind::Close, CaptionKind::Back] {
                assert_eq!(
                    caption_name(kind, true, language),
                    caption_name(kind, false, language)
                );
            }
        }
        assert_eq!(
            caption_name(CaptionKind::Maximize, true, UiLanguage::English),
            "Restore"
        );
        assert_eq!(
            caption_name(CaptionKind::Maximize, false, UiLanguage::English),
            "Maximize"
        );
    }

    #[test]
    fn fr18_the_wording_of_the_buttons_is_unchanged() {
        assert_eq!(back_name(UiLanguage::Korean), "뒤로");
        assert_eq!(back_name(UiLanguage::English), "Back");
        assert_eq!(back_name(UiLanguage::Japanese), "戻る");
        assert_eq!(back_name(UiLanguage::German), "Zurück");
        assert_eq!(
            caption_name(CaptionKind::SystemMenu, false, UiLanguage::Korean),
            "시스템 메뉴"
        );
        assert_eq!(
            caption_name(CaptionKind::Maximize, true, UiLanguage::Korean),
            "이전 크기로"
        );
    }
}
