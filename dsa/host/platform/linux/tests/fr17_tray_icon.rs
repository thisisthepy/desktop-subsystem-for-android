//! The panel indicator's icons: symbolic status icons, one for each state badge, that the
//! packages install.
#![cfg(target_os = "linux")]

use dsa_host_core::stack_tray::TrayBadge;
use dsa_host_linux::shell::status_item::{tray_icon_name, tray_icon_path};

#[test]
fn fr17_the_panel_icon_is_a_symbolic_status_icon_that_is_installed() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for badge in TrayBadge::ALL {
        let name = tray_icon_name(badge);
        assert!(name.ends_with("-symbolic"), "{name}");
        assert_eq!(
            name,
            format!("io.github.thisisthepy.DSA.Tray{}-symbolic", badge.suffix())
        );
        let path = tray_icon_path(badge);
        assert_eq!(path, format!("icons/hicolor/scalable/status/{name}.svg"));
        let svg = std::fs::read_to_string(here.join("settings/data").join(&path))
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(svg.contains("<svg") && svg.contains("viewBox=\"0 0 16 16\""));
        // The panel recolours a symbolic icon by its fill: one fill colour, no strokes.
        assert!(svg.contains("fill=\"#bebebe\"") && !svg.contains("stroke"));
    }
    let packaging = std::fs::read_to_string(here.join("packaging/build-packages.sh")).unwrap();
    assert!(
        packaging.contains("data/icons/hicolor/scalable/status/\"*.svg")
            && packaging.contains("/usr/share/icons/hicolor/scalable/status/\""),
        "the packages do not install the panel icons"
    );
}

#[test]
fn fr2_the_panel_icon_names_the_badge_of_the_state() {
    assert_ne!(
        tray_icon_name(TrayBadge::None),
        tray_icon_name(TrayBadge::Stopped)
    );
    assert_ne!(
        tray_icon_name(TrayBadge::None),
        tray_icon_name(TrayBadge::Attention)
    );
    assert_ne!(
        tray_icon_name(TrayBadge::Stopped),
        tray_icon_name(TrayBadge::Attention)
    );
}
