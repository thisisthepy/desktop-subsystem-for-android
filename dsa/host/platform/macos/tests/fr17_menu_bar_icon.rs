//! The menu bar item's icon: an 18 point template image that the system colours.

use std::path::Path;

use dsa_host_core::stack_tray::TrayBadge;
use dsa_host_macos::menu_bar::image_name;

fn png(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("packaging/icon")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn png_size(data: &[u8]) -> (u32, u32) {
    assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n", "not a PNG image");
    (
        u32::from_be_bytes(data[16..20].try_into().unwrap()),
        u32::from_be_bytes(data[20..24].try_into().unwrap()),
    )
}

#[test]
fn fr17_the_menu_bar_icon_is_an_18_point_template_image() {
    // 18 points at @1x and @2x, with an alpha channel (8-bit RGBA).
    for badge in TrayBadge::ALL {
        let base = image_name(badge);
        assert_eq!(base, format!("MenuBarTemplate{}", badge.suffix()));
        for (scale, pixels) in [("", 18), ("@2x", 36)] {
            let name = format!("{base}{scale}.png");
            let data = png(&name);
            assert_eq!(png_size(&data), (pixels, pixels), "{name}");
            assert_eq!(&data[24..26], b"\x08\x06", "{name} has no alpha channel");
            // The helper that shows the item carries every image.
            let build = std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/build-app.sh"),
            )
            .unwrap();
            assert!(build.contains(&format!("\"$here/icon/{name}\"")), "{name}");
        }
    }
    // The item marks the image as a template, so the system colours it for the menu bar.
    let tray =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bin/dsa-tray.rs"))
            .unwrap();
    let named = tray
        .find("imageNamed: &*ns_string(\"MenuBarTemplate\")")
        .expect("the menu bar item loads MenuBarTemplate");
    let marked = tray[named..]
        .find("setTemplate: true")
        .expect("the menu bar image is marked as a template");
    let shown = tray[named..]
        .find("setImage: image")
        .expect("the menu bar item shows the image");
    assert!(
        marked < shown,
        "the image is shown before it is marked as a template"
    );
    // The app bundle and the menu bar helper both carry both images.
    let build = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging/build-app.sh"),
    )
    .unwrap();
    assert!(
        build
            .matches("\"$here/icon/MenuBarTemplate.png\" \"$here/icon/MenuBarTemplate@2x.png\"")
            .count()
            >= 2
    );
}

#[test]
fn fr2_each_menu_bar_badge_has_its_own_image() {
    let plain = png("MenuBarTemplate@2x.png");
    for badge in [TrayBadge::Stopped, TrayBadge::Attention] {
        assert_ne!(
            png(&format!("{}@2x.png", image_name(badge))),
            plain,
            "{badge:?}"
        );
    }
}
