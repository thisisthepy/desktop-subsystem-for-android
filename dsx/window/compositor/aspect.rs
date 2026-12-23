//! The shape a task window keeps while its app cannot be resized, with no window system in it.
//!
//! An app may declare that it cannot be resized, or that its screen keeps an aspect ratio
//! within limits. The guest then shows it at the shape it started with, and any other shape of
//! the window would only leave empty bands around the app. So such a window changes size only
//! from its four corners, keeping the ratio of its client area (the app's area: the title bar
//! band lies over the app and is not counted apart), and its menu offers to turn it between
//! portrait and landscape, which turns the ratio too. Maximised or snapped, it takes the
//! largest size of its ratio inside the area the desktop gives it, in that area's middle.
//!
//! Every host calls these rules and maps them onto its own window system: the hit test and the
//! size loop on Windows, the content aspect ratio on macOS, the sizes proposed to a Wayland or
//! X11 window. None of them keeps a copy.

/// The ratio a window's client area keeps, width by height, in lowest terms. Never 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Aspect {
    pub width: u32,
    pub height: u32,
}

/// Where the user grabs a window to resize it: whether the grab moves its left or right edge
/// (`horizontal`), and its top or bottom edge (`vertical`). A corner moves both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Grab {
    pub horizontal: bool,
    pub vertical: bool,
}

impl Grab {
    /// Whether the grab is one of the four corners.
    pub fn is_corner(self) -> bool {
        self.horizontal && self.vertical
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

impl Aspect {
    /// The ratio of a client area of `size`, in lowest terms; `None` for an empty one.
    pub fn of(size: (u32, u32)) -> Option<Aspect> {
        let (width, height) = size;
        if width == 0 || height == 0 {
            return None;
        }
        let d = gcd(width, height);
        Some(Aspect {
            width: width / d,
            height: height / d,
        })
    }

    /// The ratio as the wire carries it: 0 by 0 for none.
    pub fn to_wire(aspect: Option<Aspect>) -> (u32, u32) {
        aspect.map_or((0, 0), |aspect| (aspect.width, aspect.height))
    }

    /// The ratio the wire carries; `None` when either side is 0.
    pub fn from_wire(width: u32, height: u32) -> Option<Aspect> {
        Aspect::of((width, height))
    }

    /// The ratio on its side: portrait becomes landscape and back.
    pub fn turned(self) -> Aspect {
        Aspect {
            width: self.height,
            height: self.width,
        }
    }

    /// Whether the ratio is wider than high.
    pub fn is_landscape(self) -> bool {
        self.width > self.height
    }

    /// The ratio with the orientation of a client area of `size`: turned when `size` is wider
    /// than high and the ratio is not, or the other way round. A square `size`, or a square
    /// ratio, keeps it as it is.
    pub fn oriented_as(self, size: (u32, u32)) -> Aspect {
        let wide = size.0 > size.1;
        let tall = size.1 > size.0;
        if (wide && self.height > self.width) || (tall && self.width > self.height) {
            self.turned()
        } else {
            self
        }
    }

    /// The height of the ratio's client area `width` wide, rounded to the nearest pixel.
    fn height_for(self, width: u32) -> u32 {
        let wide = u64::from(width) * u64::from(self.height);
        ((wide + u64::from(self.width) / 2) / u64::from(self.width)).max(1) as u32
    }

    /// The width of the ratio's client area `height` high, rounded to the nearest pixel.
    fn width_for(self, height: u32) -> u32 {
        let high = u64::from(height) * u64::from(self.width);
        ((high + u64::from(self.height) / 2) / u64::from(self.height)).max(1) as u32
    }

    /// The largest client area of the ratio inside `area`.
    pub fn fit_inside(self, area: (u32, u32)) -> (u32, u32) {
        let (width, height) = (area.0.max(1), area.1.max(1));
        let by_width = self.height_for(width);
        if by_width <= height {
            (width, by_width)
        } else {
            (self.width_for(height).min(width), height)
        }
    }

    /// The smallest client area of the ratio that holds `area`.
    pub fn cover(self, area: (u32, u32)) -> (u32, u32) {
        let (width, height) = (area.0.max(1), area.1.max(1));
        let by_width = self.height_for(width);
        if by_width >= height {
            (width, by_width)
        } else {
            (self.width_for(height).max(width), height)
        }
    }

    /// The client area a corner drag that proposes `proposed` gives the window: the ratio's area
    /// that follows whichever side the pointer took further, never smaller than `min` (the
    /// smallest area the guest gives the task) and, when `max` is known, never larger than it
    /// (the largest it can draw). The caller keeps the corner opposite the one dragged where it
    /// was ([`corner_rect`]).
    pub fn corner_drag(
        self,
        proposed: (u32, u32),
        min: (u32, u32),
        max: Option<(u32, u32)>,
    ) -> (u32, u32) {
        let (width, height) = (proposed.0.max(1), proposed.1.max(1));
        // The larger of the two areas the proposal's sides give: the window follows the side
        // the pointer leads with, so it never lags behind the pointer on both.
        let size = self.cover((width, height));
        let size = if min.0 > 0 || min.1 > 0 {
            let least = self.cover((min.0.max(1), min.1.max(1)));
            if size.0 < least.0 || size.1 < least.1 {
                least
            } else {
                size
            }
        } else {
            size
        };
        match max {
            Some(max) if size.0 > max.0 || size.1 > max.1 => self.fit_inside(max),
            _ => size,
        }
    }
}

/// Whether the user may resize a window from `grab`: every edge and corner of a window of any
/// shape (`aspect` `None`), only the corners of one that keeps a ratio.
pub fn grab_resizes(aspect: Option<Aspect>, grab: Grab) -> bool {
    aspect.is_none() || grab.is_corner()
}

/// The grab a resize that starts at `point` takes on a window whose frame is `frame`
/// (`left`, `bottom`, `width`, `height`, in any one unit): a side it starts within `reach` of
/// moves. Hosts whose window system does not say which edge a drag holds (AppKit) ask this
/// when the drag begins, so only the corners of a window that keeps a ratio resize there too.
pub fn grab_at(point: (f64, f64), frame: (f64, f64, f64, f64), reach: f64) -> Grab {
    let (left, bottom, width, height) = frame;
    let (x, y) = point;
    let near =
        |value: f64, low: f64, size: f64| value - low <= reach || low + size - value <= reach;
    Grab {
        horizontal: near(x, left, width),
        vertical: near(y, bottom, height),
    }
}

/// The rectangle `(left, top, width, height)` a corner drag gives a window that was at `start`
/// and now takes `size`: the corner opposite the one dragged stays where it was. `grab_left`
/// and `grab_top` say which corner is dragged (the left one, the top one).
pub fn corner_rect(
    start: (i32, i32, u32, u32),
    size: (u32, u32),
    grab_left: bool,
    grab_top: bool,
) -> (i32, i32, u32, u32) {
    let (left, top, width, height) = start;
    let right = left + width as i32;
    let bottom = top + height as i32;
    let x = if grab_left {
        right - size.0 as i32
    } else {
        left
    };
    let y = if grab_top {
        bottom - size.1 as i32
    } else {
        top
    };
    (x, y, size.0, size.1)
}

/// Where a window of `size` goes in `area` `(left, top, width, height)` when it is maximised or
/// snapped: the largest client area of its ratio inside the area's client area, at the area's
/// middle. `frame` is how much the window's frame adds to its client area, width by height.
/// Returns the window's rectangle `(left, top, width, height)`.
pub fn fit_in_area(
    aspect: Aspect,
    area: (i32, i32, u32, u32),
    frame: (u32, u32),
) -> (i32, i32, u32, u32) {
    let (left, top, width, height) = area;
    let client = (
        width.saturating_sub(frame.0).max(1),
        height.saturating_sub(frame.1).max(1),
    );
    let fitted = aspect.fit_inside(client);
    let outer = (fitted.0 + frame.0, fitted.1 + frame.1);
    let x = left + (width as i32 - outer.0 as i32) / 2;
    let y = top + (height as i32 - outer.1 as i32) / 2;
    (x, y, outer.0, outer.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTRAIT: Aspect = Aspect {
        width: 9,
        height: 16,
    };

    #[test]
    fn fr57_a_non_resizeable_task_resizes_only_from_its_corners_keeping_its_ratio() {
        let aspect = Aspect::of((720, 1280));
        assert_eq!(aspect, Some(PORTRAIT));
        let edges = [
            Grab {
                horizontal: true,
                vertical: false,
            },
            Grab {
                horizontal: false,
                vertical: true,
            },
        ];
        for grab in edges {
            assert!(!grab_resizes(aspect, grab), "{grab:?}");
        }
        let corner = Grab {
            horizontal: true,
            vertical: true,
        };
        assert!(grab_resizes(aspect, corner));
        // The window follows the side the pointer leads with, at the ratio.
        assert_eq!(PORTRAIT.corner_drag((900, 1300), (0, 0), None), (900, 1600));
        assert_eq!(PORTRAIT.corner_drag((500, 1600), (0, 0), None), (900, 1600));
        // Never smaller than the guest gives the task, nor larger than it can draw.
        assert_eq!(
            PORTRAIT.corner_drag((90, 160), (360, 400), None),
            (360, 640)
        );
        assert_eq!(
            PORTRAIT.corner_drag((1800, 3200), (0, 0), Some((1920, 1080))),
            (608, 1080)
        );
        // The corner opposite the one dragged stays where it was.
        assert_eq!(
            corner_rect((100, 50, 720, 1280), (900, 1600), true, true),
            (-80, -270, 900, 1600)
        );
        assert_eq!(
            corner_rect((100, 50, 720, 1280), (900, 1600), false, false),
            (100, 50, 900, 1600)
        );
    }

    #[test]
    fn fr57_a_resizeable_task_keeps_every_edge() {
        for (horizontal, vertical) in [(true, false), (false, true), (true, true)] {
            assert!(grab_resizes(
                None,
                Grab {
                    horizontal,
                    vertical
                }
            ));
        }
        assert_eq!(Aspect::to_wire(None), (0, 0));
        assert_eq!(Aspect::from_wire(0, 0), None);
    }

    #[test]
    fn fr57_a_drag_that_starts_on_an_edge_is_not_a_corner() {
        let frame = (100.0, 200.0, 400.0, 300.0);
        assert!(grab_at((100.0, 200.0), frame, 16.0).is_corner());
        assert!(grab_at((495.0, 490.0), frame, 16.0).is_corner());
        let edge = grab_at((300.0, 499.0), frame, 16.0);
        assert!(!edge.is_corner());
        assert!(!grab_resizes(Aspect::of((4, 3)), edge));
        assert!(grab_resizes(None, edge));
        assert!(!grab_at((101.0, 350.0), frame, 16.0).is_corner());
    }

    #[test]
    fn fr57_turning_the_window_turns_its_ratio() {
        assert_eq!(
            PORTRAIT.turned(),
            Aspect {
                width: 16,
                height: 9
            }
        );
        assert!(PORTRAIT.turned().is_landscape());
        // The ratio takes the orientation the window turned to, and keeps it after.
        assert_eq!(PORTRAIT.oriented_as((1280, 720)), PORTRAIT.turned());
        assert_eq!(PORTRAIT.oriented_as((720, 1280)), PORTRAIT);
        assert_eq!(PORTRAIT.oriented_as((800, 800)), PORTRAIT);
    }

    #[test]
    fn fr57_a_maximised_window_fits_its_ratio_in_the_work_area() {
        // A portrait app on a 1920 x 1040 work area, with a frame of 16 x 8 around it.
        let (x, y, width, height) = fit_in_area(PORTRAIT, (0, 0, 1920, 1040), (16, 8));
        assert_eq!((width - 16, height - 8), PORTRAIT.fit_inside((1904, 1032)));
        assert_eq!(height, 1040);
        assert_eq!(x, (1920 - width as i32) / 2);
        assert_eq!(y, 0);
        // A landscape app in a left snap half of 960 x 1040 fills its width, in its middle.
        let (x, y, width, height) = fit_in_area(PORTRAIT.turned(), (0, 0, 960, 1040), (0, 0));
        assert_eq!((x, width, height), (0, 960, 540));
        assert_eq!(y, (1040 - 540) / 2);
    }
}
