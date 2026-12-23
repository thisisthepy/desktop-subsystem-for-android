//! The key map's cells in a task window's title bar: DSA's key map lays them out, and the
//! shared core's title bar takes them as buttons.

use dsa_host_core::compositor::caption::{CaptionCells, CaptionKind, CaptionLayout};
use dsa_host_core::key_map_hud::{CaptionKeyMap, KeyMapCell, KeyMapCells, TitleStyle};

#[test]
fn fr44_the_key_map_cells_are_title_bar_buttons_between_the_icon_and_minimize() {
    let layout = CaptionLayout::new(1200, 32, 96, 4);
    let state = CaptionKeyMap {
        on: true,
        hints: false,
        editing: false,
        help: false,
        profile: "Default".into(),
        labels: Default::default(),
        chips: Default::default(),
        label_ems: Default::default(),
        chip_ems: Default::default(),
        app_color: 0,
    };
    let map = KeyMapCells::of(&layout, 96, &state, &TitleStyle::WINDOWS);
    assert_eq!(map.cells.len(), 4, "a wide band has room for the cells");
    let cells = CaptionCells::of(&layout, false, false, true, false).with_key_map(&map);
    assert_eq!(
        cells.kinds(),
        vec![
            CaptionKind::SystemMenu,
            CaptionKind::KeyMapSwitch,
            CaptionKind::KeyMapHints,
            CaptionKind::KeyMapEdit,
            CaptionKind::KeyMapHelp,
            CaptionKind::Minimize,
            CaptionKind::Maximize,
            CaptionKind::Close,
        ]
    );
    for (cell, rect) in &map.cells {
        let kind = CaptionKind::of_key_map(*cell);
        assert_eq!(kind.key_map_cell(), Some(*cell));
        assert_eq!(cells.cell(kind), Some(*rect));
        assert!(cells.enabled(kind));
        let (x, y) = (rect.0 as f64 + 1.0, rect.1 as f64 + 1.0);
        assert_eq!(cells.at(x, y), Some(kind));
    }
    // An app with no key map, or a band too narrow for the cells, has none of them.
    let none = cells.with_key_map(&KeyMapCells::default());
    assert!(none
        .kinds()
        .iter()
        .all(|kind| kind.key_map_cell().is_none()));
    for cell in KeyMapCell::ALL {
        assert_eq!(KeyMapCell::from_index(cell.index()), Some(cell));
    }
}
