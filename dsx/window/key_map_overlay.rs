//! A painter for the key map's HUD ([`crate::key_map_hud`]) on the CPU, for the hosts that show
//! the overlay as pixels: they paint the HUD's primitives with [`paint_prims`] into
//! premultiplied BGRA pixels, with the text drawn by the host's own text engine in a
//! monospace face ([`TextImage`]), and show those pixels over the window.
//!
//! A host with a graphics system draws the same primitives with it. The look itself is the
//! HUD's, so neither painter decides a color or a size.
//!
//! Nothing here names a host operating system API.

use crate::key_map_hud::{Align, Color, Prim};
use crate::key_map_theme::TitleIcon;

/// Text as one coverage byte (0 to 255) a pixel, rows from the top, as the host's text engine
/// draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextImage {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
}

/// Draws text for [`paint_prims`]: `text` at `px` pixels in a monospace face, bold or not,
/// wrapped onto lines at most `max_width` pixels wide. `None` when it cannot.
pub type DrawText<'a> = &'a mut dyn FnMut(&str, f32, bool, u32) -> Option<TextImage>;

/// Draws a title bar icon for [`paint_prims_with_icons`]: the host's own system icon for it,
/// as coverage, `px` pixels square. `None` when it cannot.
pub type DrawIcon<'a> = &'a mut dyn FnMut(TitleIcon, u32) -> Option<TextImage>;

/// How many rows a pixel row of a polygon is sampled at, for its edges' coverage.
const POLYGON_ROWS: usize = 4;

/// Pixels being painted: premultiplied BGRA, rows from the top.
struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    /// Lays `color` over the pixel at `(x, y)` with `coverage` from 0 to 1.
    fn blend(&mut self, x: usize, y: usize, color: Color, coverage: f32) {
        let alpha = (color.3 * coverage).clamp(0.0, 1.0);
        if alpha <= 0.0 || x >= self.width || y >= self.height {
            return;
        }
        let at = (y * self.width + x) * 4;
        let source = [color.2 * alpha, color.1 * alpha, color.0 * alpha, alpha];
        for (channel, value) in source.iter().enumerate() {
            let below = f32::from(self.pixels[at + channel]) / 255.0;
            let mixed = value + below * (1.0 - alpha);
            self.pixels[at + channel] = (mixed * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// Covers every pixel whose centre's coverage `shape` gives, inside `bounds` (left, top,
    /// right, bottom).
    fn shape(&mut self, bounds: [f32; 4], color: Color, shape: impl Fn(f32, f32) -> f32) {
        let x0 = bounds[0].floor().max(0.0) as usize;
        let y0 = bounds[1].floor().max(0.0) as usize;
        let x1 = (bounds[2].ceil().max(0.0) as usize).min(self.width);
        let y1 = (bounds[3].ceil().max(0.0) as usize).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                let coverage = shape(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                self.blend(x, y, color, coverage);
            }
        }
    }

    fn fill_circle(&mut self, (cx, cy): (f32, f32), radius: f32, color: Color) {
        let bounds = [
            cx - radius - 1.0,
            cy - radius - 1.0,
            cx + radius + 1.0,
            cy + radius + 1.0,
        ];
        self.shape(bounds, color, |x, y| {
            radius + 0.5 - ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()
        });
    }

    fn ring(&mut self, (cx, cy): (f32, f32), radius: f32, width: f32, color: Color, dashed: bool) {
        let reach = radius + width;
        let bounds = [
            cx - reach - 1.0,
            cy - reach - 1.0,
            cx + reach + 1.0,
            cy + reach + 1.0,
        ];
        let dash = (6.0 / radius.max(1.0)).max(0.05);
        self.shape(bounds, color, |x, y| {
            if dashed {
                let angle = (y - cy).atan2(x - cx) + std::f32::consts::PI;
                if ((angle / dash) as i64) % 2 == 1 {
                    return 0.0;
                }
            }
            let distance = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            width / 2.0 + 0.5 - (distance - radius).abs()
        });
    }

    fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: Color) {
        let reach = width + 1.0;
        let bounds = [
            from.0.min(to.0) - reach,
            from.1.min(to.1) - reach,
            from.0.max(to.0) + reach,
            from.1.max(to.1) + reach,
        ];
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx * dx + dy * dy;
        self.shape(bounds, color, |x, y| {
            let t = if length > 0.0 {
                (((x - from.0) * dx + (y - from.1) * dy) / length).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let (px, py) = (from.0 + t * dx, from.1 + t * dy);
            width / 2.0 + 0.5 - ((x - px).powi(2) + (y - py).powi(2)).sqrt()
        });
    }

    fn fill_rect(&mut self, rect: [f32; 4], color: Color) {
        self.shape(rect, color, |x, y| {
            (x - rect[0])
                .min(rect[2] - x)
                .min(y - rect[1])
                .min(rect[3] - y)
                + 0.5
        });
    }

    fn stroke_rect(&mut self, rect: [f32; 4], width: f32, color: Color, dashed: bool) {
        let corners = [
            (rect[0], rect[1]),
            (rect[2], rect[1]),
            (rect[2], rect[3]),
            (rect[0], rect[3]),
        ];
        for side in 0..4 {
            let (from, to) = (corners[side], corners[(side + 1) % 4]);
            if !dashed {
                self.line(from, to, width, color);
                continue;
            }
            let length = ((to.0 - from.0).powi(2) + (to.1 - from.1).powi(2)).sqrt();
            let dash = 4.0_f32;
            let mut at = 0.0;
            while at < length {
                let end = (at + dash).min(length);
                let point = |part: f32| {
                    (
                        from.0 + (to.0 - from.0) * part / length,
                        from.1 + (to.1 - from.1) * part / length,
                    )
                };
                self.line(point(at), point(end), width, color);
                at += dash * 2.0;
            }
        }
    }

    fn triangle(&mut self, points: [(f32, f32); 3], color: Color) {
        let xs = points.map(|p| p.0);
        let ys = points.map(|p| p.1);
        let bounds = [
            xs.iter().copied().fold(f32::MAX, f32::min) - 1.0,
            ys.iter().copied().fold(f32::MAX, f32::min) - 1.0,
            xs.iter().copied().fold(f32::MIN, f32::max) + 1.0,
            ys.iter().copied().fold(f32::MIN, f32::max) + 1.0,
        ];
        let edge = |a: (f32, f32), b: (f32, f32), x: f32, y: f32| {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let length = (dx * dx + dy * dy).sqrt().max(1e-6);
            ((x - a.0) * dy - (y - a.1) * dx) / length
        };
        let area = edge(points[0], points[1], points[2].0, points[2].1);
        let sign = if area < 0.0 { -1.0 } else { 1.0 };
        self.shape(bounds, color, |x, y| {
            let distances = [
                sign * edge(points[0], points[1], x, y),
                sign * edge(points[1], points[2], x, y),
                sign * edge(points[2], points[0], x, y),
            ];
            distances.iter().copied().fold(f32::MAX, f32::min) + 0.5
        });
    }

    fn wedge(
        &mut self,
        (cx, cy): (f32, f32),
        inner: f32,
        outer: f32,
        start: f32,
        sweep: f32,
        color: Color,
    ) {
        let bounds = [
            cx - outer - 1.0,
            cy - outer - 1.0,
            cx + outer + 1.0,
            cy + outer + 1.0,
        ];
        let tau = std::f32::consts::TAU;
        self.shape(bounds, color, |x, y| {
            let distance = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            let radial = (distance - inner + 0.5).min(outer + 0.5 - distance);
            let angle = (y - cy).atan2(x - cx);
            let from_start = (angle - start).rem_euclid(tau);
            if from_start > sweep {
                return 0.0;
            }
            radial
        });
    }

    /// `text` in `rect`, centred or from its left, cut at its edges.
    /// Fills the polygon through `points` (non-zero winding): each pixel row is sampled at
    /// [`POLYGON_ROWS`] heights, and each sample's spans cover the pixels they cross by how
    /// much of each they cover.
    fn polygon(&mut self, points: &[(f32, f32)], color: Color) {
        if points.len() < 3 {
            return;
        }
        let top = points.iter().map(|p| p.1).fold(f32::MAX, f32::min);
        let bottom = points.iter().map(|p| p.1).fold(f32::MIN, f32::max);
        let left = points.iter().map(|p| p.0).fold(f32::MAX, f32::min);
        let right = points.iter().map(|p| p.0).fold(f32::MIN, f32::max);
        let y0 = top.floor().max(0.0) as usize;
        let y1 = (bottom.ceil().max(0.0) as usize).min(self.height);
        let x0 = left.floor().max(0.0) as usize;
        let x1 = (right.ceil().max(0.0) as usize).min(self.width);
        if x1 <= x0 {
            return;
        }
        let mut row = vec![0.0f32; x1 - x0];
        let mut crossings: Vec<(f32, i32)> = Vec::new();
        for y in y0..y1 {
            row.iter_mut().for_each(|c| *c = 0.0);
            for sample in 0..POLYGON_ROWS {
                let sy = y as f32 + (sample as f32 + 0.5) / POLYGON_ROWS as f32;
                crossings.clear();
                for (i, a) in points.iter().enumerate() {
                    let b = points[(i + 1) % points.len()];
                    if (a.1 <= sy) != (b.1 <= sy) {
                        let t = (sy - a.1) / (b.1 - a.1);
                        crossings.push((a.0 + t * (b.0 - a.0), if b.1 > a.1 { 1 } else { -1 }));
                    }
                }
                crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut winding = 0;
                for pair in crossings.windows(2) {
                    winding += pair[0].1;
                    if winding == 0 {
                        continue;
                    }
                    let (from, to) = (pair[0].0.max(x0 as f32), pair[1].0.min(x1 as f32));
                    if to <= from {
                        continue;
                    }
                    let mut x = from;
                    while x < to {
                        let pixel = x.floor();
                        let end = (pixel + 1.0).min(to);
                        let at = pixel as usize - x0;
                        if at < row.len() {
                            row[at] += (end - x) / POLYGON_ROWS as f32;
                        }
                        x = end;
                    }
                }
            }
            for (i, coverage) in row.iter().enumerate() {
                if *coverage > 0.0 {
                    self.blend(x0 + i, y, color, coverage.min(1.0));
                }
            }
        }
    }

    /// Strokes the closed outline through `points`, `width` pixels wide.
    fn outline(&mut self, points: &[(f32, f32)], width: f32, color: Color) {
        for (i, a) in points.iter().enumerate() {
            let b = points[(i + 1) % points.len()];
            self.line(*a, b, width, color);
        }
    }

    fn text(&mut self, text: &TextImage, rect: [f32; 4], color: Color, align: Align) {
        let left = match align {
            Align::Center => ((rect[0] + rect[2]) / 2.0 - text.width as f32 / 2.0).round() as i64,
            Align::Left => rect[0].round() as i64,
        };
        let top = ((rect[1] + rect[3]) / 2.0 - text.height as f32 / 2.0).round() as i64;
        for row in 0..text.height as i64 {
            for column in 0..text.width as i64 {
                let (x, y) = (left + column, top + row);
                if x < 0 || y < 0 || (x as f32) < rect[0].floor() || (x as f32) >= rect[2].ceil() {
                    continue;
                }
                let coverage =
                    f32::from(text.alpha[(row * i64::from(text.width) + column) as usize]) / 255.0;
                self.blend(x as usize, y as usize, color, coverage);
            }
        }
    }
}

/// The HUD's `prims` painted over an overlay of `size` pixels, as premultiplied BGRA, rows from
/// the top, with its text drawn by `text`.
pub fn paint_prims(prims: &[Prim], size: (u32, u32), text: DrawText<'_>) -> Vec<u8> {
    paint_prims_with_icons(prims, size, text, &mut |_, _| None)
}

/// [`paint_prims`], with the title bar's icons drawn by `icon`.
pub fn paint_prims_with_icons(
    prims: &[Prim],
    size: (u32, u32),
    text: DrawText<'_>,
    icon: DrawIcon<'_>,
) -> Vec<u8> {
    let (width, height) = (size.0.max(1) as usize, size.1.max(1) as usize);
    let mut canvas = Canvas {
        width,
        height,
        pixels: vec![0; width * height * 4],
    };
    for prim in prims {
        match prim {
            Prim::Rect {
                rect,
                fill,
                stroke,
                dashed,
            } => {
                if let Some(fill) = fill {
                    canvas.fill_rect(*rect, *fill);
                }
                if let Some((color, line)) = stroke {
                    canvas.stroke_rect(*rect, *line, *color, *dashed);
                }
            }
            Prim::Circle {
                centre,
                radius,
                fill,
                stroke,
                dashed,
            } => {
                if let Some(fill) = fill {
                    canvas.fill_circle(*centre, *radius, *fill);
                }
                if let Some((color, line)) = stroke {
                    canvas.ring(*centre, *radius, *line, *color, *dashed);
                }
            }
            Prim::Line {
                from,
                to,
                color,
                width,
            } => canvas.line(*from, *to, *width, *color),
            Prim::Wedge {
                centre,
                inner,
                outer,
                start,
                sweep,
                color,
            } => canvas.wedge(*centre, *inner, *outer, *start, *sweep, *color),
            Prim::Triangle { points, color } => canvas.triangle(*points, *color),
            Prim::Text {
                rect,
                text: words,
                px,
                bold,
                color,
                align,
            } => {
                let max = (rect[2] - rect[0]).max(1.0) as u32;
                if let Some(image) = text(words, *px, *bold, max) {
                    canvas.text(&image, *rect, *color, *align);
                }
            }
            Prim::Polygon {
                points,
                fill,
                stroke,
            } => {
                if let Some(fill) = fill {
                    canvas.polygon(points, *fill);
                }
                if let Some((color, line)) = stroke {
                    canvas.outline(points, *line, *color);
                }
            }
            Prim::Icon {
                rect,
                icon: which,
                color,
            } => {
                let side = (rect[2] - rect[0]).min(rect[3] - rect[1]).max(1.0) as u32;
                if let Some(image) = icon(*which, side) {
                    canvas.text(&image, *rect, *color, Align::Center);
                }
            }
        }
    }
    canvas.pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_map_hud::colors;

    fn pixel(pixels: &[u8], width: u32, (x, y): (u32, u32)) -> [u8; 4] {
        let at = ((y * width + x) * 4) as usize;
        [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
    }

    #[test]
    fn fr44_the_cpu_painter_draws_each_primitive_and_leaves_the_rest_clear() {
        let prims = vec![
            Prim::Rect {
                rect: [10.0, 10.0, 40.0, 40.0],
                fill: Some(colors::CONTROL),
                stroke: Some((colors::ACCENT, 1.0)),
                dashed: false,
            },
            Prim::Wedge {
                centre: (100.0, 50.0),
                inner: 10.0,
                outer: 30.0,
                start: -std::f32::consts::FRAC_PI_4,
                sweep: std::f32::consts::FRAC_PI_2,
                color: colors::WEDGE,
            },
            Prim::Text {
                rect: [0.0, 60.0, 60.0, 90.0],
                text: "W".into(),
                px: 12.0,
                bold: true,
                color: colors::WHITE,
                align: Align::Center,
            },
        ];
        let mut asked = Vec::new();
        let pixels = paint_prims(&prims, (200, 100), &mut |words, px, bold, _| {
            asked.push((words.to_string(), px, bold));
            Some(TextImage {
                width: 2,
                height: 2,
                alpha: vec![255; 4],
            })
        });
        assert_eq!(asked, vec![("W".to_string(), 12.0, true)]);
        // Inside the rectangle, its fill; on its edge, the accent's blue over it.
        assert!(pixel(&pixels, 200, (25, 25))[3] > 0);
        assert!(pixel(&pixels, 200, (10, 25))[0] > pixel(&pixels, 200, (10, 25))[2]);
        // The wedge points right: right of its centre it is drawn, left of it not.
        assert!(pixel(&pixels, 200, (120, 50))[3] > 0);
        assert_eq!(pixel(&pixels, 200, (80, 50)), [0, 0, 0, 0]);
        // The text, centred in its rectangle.
        assert!(pixel(&pixels, 200, (30, 75))[3] > 200);
        assert_eq!(pixel(&pixels, 200, (190, 95)), [0, 0, 0, 0]);
    }

    #[test]
    fn fr44_a_design_shape_is_filled_inside_its_outline_only() {
        let prims = vec![Prim::Polygon {
            points: crate::key_map_theme::shape::hexagon([10.0, 10.0, 50.0, 50.0]),
            fill: Some(colors::ACCENT),
            stroke: None,
        }];
        let pixels = paint_prims(&prims, (64, 64), &mut |_, _, _, _| None);
        assert!(
            pixel(&pixels, 64, (30, 30))[3] > 250,
            "the middle is covered"
        );
        assert_eq!(pixel(&pixels, 64, (2, 2))[3], 0, "outside stays clear");
        assert_eq!(
            pixel(&pixels, 64, (11, 11))[3],
            0,
            "a hexagon's corner is cut"
        );
    }
}
