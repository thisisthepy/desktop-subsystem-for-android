//! The key map editor's line icons (undo, redo, save, import, export, reset, the screen and
//! controller tabs, help, folding and closing), drawn as lines so every host paints them the
//! same with no icon font. Each is laid out on a 24 unit grid with round 1.7 unit strokes, as
//! the approved design draws them.

use crate::key_map_hud::{Color, Prim};

/// An icon of the editor's header and panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HudIcon {
    Undo,
    Redo,
    Check,
    Import,
    Export,
    Reset,
    Keyboard,
    Gamepad,
    Help,
    Up,
    Down,
    Close,
}

/// Points along the arc of the circle at `centre` with `radius`, from angle `from` to angle
/// `to` (radians, clockwise on screen from the right), `steps` segments long.
fn arc(centre: (f32, f32), radius: f32, from: f32, to: f32, steps: usize) -> Vec<(f32, f32)> {
    (0..=steps)
        .map(|i| {
            let a = from + (to - from) * i as f32 / steps as f32;
            (centre.0 + radius * a.cos(), centre.1 + radius * a.sin())
        })
        .collect()
}

/// The icon's strokes, each a run of points on the 24 unit grid.
fn strokes(icon: HudIcon) -> Vec<Vec<(f32, f32)>> {
    use std::f32::consts::{FRAC_PI_2, PI};
    match icon {
        HudIcon::Undo => {
            let mut back = vec![(4.0, 9.0), (14.0, 9.0)];
            back.extend(arc((14.0, 15.0), 6.0, -FRAC_PI_2, FRAC_PI_2, 12));
            back.push((11.0, 21.0));
            vec![vec![(9.0, 14.0), (4.0, 9.0), (9.0, 4.0)], back]
        }
        HudIcon::Redo => strokes(HudIcon::Undo)
            .into_iter()
            .map(|run| run.into_iter().map(|(x, y)| (24.0 - x, y)).collect())
            .collect(),
        HudIcon::Check => vec![vec![(5.0, 12.5), (9.5, 17.0), (19.0, 7.5)]],
        HudIcon::Import => vec![
            vec![(12.0, 3.0), (12.0, 15.0)],
            vec![(7.0, 10.0), (12.0, 15.0), (17.0, 10.0)],
            vec![(4.0, 20.0), (20.0, 20.0)],
        ],
        HudIcon::Export => vec![
            vec![(12.0, 15.0), (12.0, 3.0)],
            vec![(7.0, 8.0), (12.0, 3.0), (17.0, 8.0)],
            vec![(4.0, 20.0), (20.0, 20.0)],
        ],
        HudIcon::Reset => {
            // Most of a circle from its left, the long way round to its top left.
            let end = (-6.7f32).atan2(-6.0);
            let mut round = arc((12.0, 12.0), 9.0, PI, end, 32);
            round.push((3.0, 8.0));
            vec![round, vec![(3.0, 3.0), (3.0, 8.0), (8.0, 8.0)]]
        }
        HudIcon::Keyboard => {
            let r = 2.0;
            let (l, t, rt, b) = (2.5, 6.0, 21.5, 18.0);
            let mut frame = Vec::new();
            frame.extend(arc((rt - r, t + r), r, -FRAC_PI_2, 0.0, 4));
            frame.extend(arc((rt - r, b - r), r, 0.0, FRAC_PI_2, 4));
            frame.extend(arc((l + r, b - r), r, FRAC_PI_2, PI, 4));
            frame.extend(arc((l + r, t + r), r, PI, PI + FRAC_PI_2, 4));
            frame.push(frame[0]);
            vec![frame, vec![(7.0, 14.0), (17.0, 14.0)]]
        }
        HudIcon::Gamepad => {
            let mut body = vec![(7.0, 7.0), (17.0, 7.0)];
            body.extend(arc((17.0, 12.0), 5.0, -FRAC_PI_2, 0.3, 6));
            body.extend([
                (20.7, 17.2),
                (19.6, 18.3),
                (17.9, 18.4),
                (16.3, 17.9),
                (14.6, 15.0),
                (9.4, 15.0),
                (7.7, 17.9),
                (6.1, 18.4),
                (4.4, 18.3),
                (3.3, 17.2),
            ]);
            body.extend(arc((7.0, 12.0), 5.0, PI - 0.3, PI + FRAC_PI_2, 6));
            vec![body]
        }
        HudIcon::Help => {
            let mut circle = arc((12.0, 12.0), 9.0, 0.0, 2.0 * PI, 36);
            circle.push(circle[0]);
            let mut mark = arc((12.0, 9.5), 2.5, PI, PI + 4.3, 12);
            mark.extend([(12.4, 12.4), (12.0, 13.4), (12.0, 14.0)]);
            vec![circle, mark]
        }
        HudIcon::Up => vec![vec![(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]],
        HudIcon::Down => vec![vec![(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]],
        HudIcon::Close => vec![
            vec![(6.0, 6.0), (18.0, 18.0)],
            vec![(18.0, 6.0), (6.0, 18.0)],
        ],
    }
}

/// `icon` drawn in `color` to fill the square `rect`.
pub fn icon_prims(icon: HudIcon, rect: [f32; 4], color: Color) -> Vec<Prim> {
    let side = (rect[2] - rect[0]).min(rect[3] - rect[1]);
    let unit = side / 24.0;
    let left = (rect[0] + rect[2] - side) / 2.0;
    let top = (rect[1] + rect[3] - side) / 2.0;
    let at = |(x, y): (f32, f32)| (left + x * unit, top + y * unit);
    let width = (1.7 * unit).max(1.0);
    let mut out = Vec::new();
    for run in strokes(icon) {
        for pair in run.windows(2) {
            out.push(Prim::Line {
                from: at(pair[0]),
                to: at(pair[1]),
                color,
                width,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr44_every_editor_icon_stays_inside_its_square() {
        for icon in [
            HudIcon::Undo,
            HudIcon::Redo,
            HudIcon::Check,
            HudIcon::Import,
            HudIcon::Export,
            HudIcon::Reset,
            HudIcon::Keyboard,
            HudIcon::Gamepad,
            HudIcon::Help,
            HudIcon::Up,
            HudIcon::Down,
            HudIcon::Close,
        ] {
            let drawn = icon_prims(icon, [10.0, 20.0, 34.0, 44.0], (1.0, 1.0, 1.0, 1.0));
            assert!(!drawn.is_empty(), "{icon:?}");
            for prim in drawn {
                let Prim::Line { from, to, .. } = prim else {
                    panic!("{icon:?} is drawn in lines");
                };
                for (x, y) in [from, to] {
                    assert!(
                        (9.5..=34.5).contains(&x) && (19.5..=44.5).contains(&y),
                        "{icon:?}"
                    );
                }
            }
        }
    }
}
