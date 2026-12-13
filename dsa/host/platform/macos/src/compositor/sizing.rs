//! Sizes on macOS: windows are measured in points, the guest in pixels, and a display's
//! backing scale (2 on a Retina display) is between them.

use dsa_host_core::compositor::caption::BandSample;
use dsa_host_core::compositor::frame_buffers::content_region;
use dsa_host_core::compositor::splash;
use dsa_host_core::compositor::window_sizing::{
    min_client_size, size_is_held, uncovered_fill, FramePlacement, SizeProposal,
};

/// The smallest a task window's content may be, in points, so its title bar buttons and a
/// usable part of the app always fit.
pub const MIN_CONTENT_POINTS: (f64, f64) = (240.0, 160.0);

/// The task's size in guest pixels for a window content of `points` on a display of backing
/// scale `scale`. Never 0 in either direction.
pub fn task_pixels(points: (f64, f64), scale: f64) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let axis = |points: f64| -> u32 {
        let pixels = (points.max(0.0) * scale).round();
        if pixels >= f64::from(u32::MAX) {
            u32::MAX
        } else {
            (pixels as u32).max(1)
        }
    };
    (axis(points.0), axis(points.1))
}

/// The window content in points that shows a task of `pixels` one to one at `scale`.
pub fn window_points(pixels: (u32, u32), scale: f64) -> (f64, f64) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (f64::from(pixels.0) / scale, f64::from(pixels.1) / scale)
}

/// How one frame is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// The layer's drawable size: the frame's content, in pixels.
    pub drawable: (u32, u32),
    /// The region of the frame's buffer copied, from its top left.
    pub copy: (u32, u32),
}

/// Where a frame whose buffer is `buffer` pixels and whose content is `content` pixels goes.
/// Only the content is shown, and the drawable takes exactly its size: the layer pins the
/// drawable to the window's top left without scaling it, so a frame smaller than the window
/// leaves a margin for a moment and a larger one is cut, but neither is ever stretched.
pub fn place(content: (u32, u32), buffer: (u32, u32)) -> Option<Placement> {
    let region = content_region(content, buffer);
    if region.0 == 0 || region.1 == 0 {
        return None;
    }
    Some(Placement {
        drawable: region,
        copy: region,
    })
}

/// Whether a window keeps the size AppKit gives it whatever size the guest gives its task
/// ([`size_is_held`]): while it is zoomed or in full screen. The user's drag of an edge
/// (`live_resize`) is the user choosing a size, never held.
pub fn holds_size(zoomed: bool, full_screen: bool, live_resize: bool) -> bool {
    size_is_held(SizeProposal {
        maximized: zoomed && !live_resize,
        fills_monitor: full_screen,
        user_sizing: live_resize,
        host_sizing: false,
        off_normal_size: false,
    })
}

/// The monitor dpi the window manager is told for a display of backing scale `scale`: 96 a
/// point, as a monitor at 100% has on every host.
pub fn dpi_of(scale: f64) -> u32 {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (scale * 96.0).round() as u32
}

/// The smallest client area of the window in pixels on a display of backing scale `scale`,
/// as core decides it for every host ([`min_client_size`]).
pub fn min_content_pixels(
    scale: f64,
    max: Option<(u32, u32)>,
    task: Option<(u32, u32)>,
) -> (u32, u32) {
    min_client_size(dpi_of(scale), max, task)
}

/// The smallest the window's content may be, in points, on a display of backing scale
/// `scale`: the core's smallest client area for the task (at least `task`, the smallest the
/// guest gives it, within `max`), and never less than the title bar's buttons need.
pub fn min_content_points(
    scale: f64,
    max: Option<(u32, u32)>,
    task: Option<(u32, u32)>,
) -> (f64, f64) {
    let points = window_points(min_content_pixels(scale, max, task), scale);
    (
        points.0.max(MIN_CONTENT_POINTS.0),
        points.1.max(MIN_CONTENT_POINTS.1),
    )
}

/// A rectangle in points: origin at the bottom left, as AppKit measures a screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The gap between a picture-in-picture window and the screen's edges, in points.
pub const PIP_MARGIN: f64 = 16.0;

/// Where a task of `task` pixels goes in picture in picture on a screen whose usable area
/// (without the menu bar and the Dock) is `visible`: in the bottom right corner, a third of
/// the screen's width (or of its height for a tall task), keeping the task's shape.
pub fn picture_in_picture(visible: Rect, task: (u32, u32)) -> Rect {
    let (task_w, task_h) = (f64::from(task.0.max(1)), f64::from(task.1.max(1)));
    let aspect = task_w / task_h;
    let (mut width, mut height) = if aspect >= 1.0 {
        let width = visible.width / 3.0;
        (width, width / aspect)
    } else {
        let height = visible.height / 3.0;
        (height * aspect, height)
    };
    let room = (
        (visible.width - 2.0 * PIP_MARGIN).max(1.0),
        (visible.height - 2.0 * PIP_MARGIN).max(1.0),
    );
    let shrink = (room.0 / width).min(room.1 / height).min(1.0);
    width *= shrink;
    height *= shrink;
    Rect {
        x: visible.x + visible.width - PIP_MARGIN - width,
        y: visible.y + PIP_MARGIN,
        width,
        height,
    }
}

/// Where the window of a dialog of the system about one task (an app not responding) goes:
/// its frame's origin, in AppKit's points from the bottom left, for a dialog of `size` points
/// over the task's window, whose frame is `owner`, on a screen whose usable area is `visible`.
/// The rule is the core's ([`owned_dialog_place`]): centred on the owner and kept on the usable
/// area, counted in pixels from that area's top left at `backing` pixels per point.
pub fn owned_dialog_origin(
    owner: Rect,
    size: (f64, f64),
    visible: Rect,
    backing: f64,
) -> (f64, f64) {
    use dsa_host_core::compositor::overlay_windows::owned_dialog_place;
    let backing = if backing > 0.0 { backing } else { 1.0 };
    let pixels = |points: f64| (points * backing).round() as i32;
    // From the usable area's top left, y down.
    let top = visible.y + visible.height;
    let owner_area = (
        pixels(owner.x - visible.x),
        pixels(top - (owner.y + owner.height)),
        pixels(owner.x + owner.width - visible.x),
        pixels(top - owner.y),
    );
    let work = (0, 0, pixels(visible.width), pixels(visible.height));
    let at = owned_dialog_place(
        owner_area,
        (pixels(size.0).max(1) as u32, pixels(size.1).max(1) as u32),
        work,
    );
    (
        visible.x + f64::from(at.0) / backing,
        top - f64::from(at.1) / backing - size.1,
    )
}

/// Where the frame's layer goes in the window's content, in points from its top left (x, y,
/// width, height), for the placement core gives the frame (`placement`, in client pixels) on
/// a display of backing scale `backing`. The layer shows its drawable over exactly that
/// rectangle, so the frame is scaled only when core scales it.
pub fn layer_frame(placement: FramePlacement, backing: f64) -> (f64, f64, f64, f64) {
    let backing = if backing.is_finite() && backing > 0.0 {
        backing
    } else {
        1.0
    };
    (
        f64::from(placement.origin.0) / backing,
        f64::from(placement.origin.1) / backing,
        f64::from(placement.size.0) / backing,
        f64::from(placement.size.1) / backing,
    )
}

/// The colour under the window's frame, from core ([`uncovered_fill`]): the app's colours
/// read from its frame (`sample`), its splash background, else the theme's, `dark` asked only
/// when needed. A `see_through` window gets none.
pub fn fill_colour(
    see_through: bool,
    sample: BandSample,
    splash_background: Option<u32>,
    dark: impl FnOnce() -> bool,
) -> Option<u32> {
    uncovered_fill(
        see_through,
        sample.band,
        sample.fill,
        splash_background,
        || splash::background(dark()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::compositor::window_sizing::vectors;

    #[test]
    fn fr41_a_system_anr_dialog_opens_a_host_window_over_its_apps_window() {
        // A screen 1440 by 875 points of usable area above a 25 point Dock, at 2 pixels a point.
        let visible = Rect {
            x: 0.0,
            y: 25.0,
            width: 1440.0,
            height: 875.0,
        };
        // Firefox's window 600 by 400 points, 200 points from the left and 100 from the top.
        let owner = Rect {
            x: 200.0,
            y: 25.0 + 875.0 - 100.0 - 400.0,
            width: 600.0,
            height: 400.0,
        };
        // Its ANR dialog, 370 by 41 points, opens centred on it.
        let (x, y) = owned_dialog_origin(owner, (370.0, 41.0), visible, 2.0);
        assert_eq!(x, 200.0 + (600.0 - 370.0) / 2.0);
        assert_eq!(y + 41.0 / 2.0, owner.y + 400.0 / 2.0);
        // A window partly off the screen keeps the dialog on the usable area.
        let off = Rect {
            x: -500.0,
            y: 700.0,
            width: 600.0,
            height: 400.0,
        };
        let (x, y) = owned_dialog_origin(off, (370.0, 41.0), visible, 2.0);
        assert_eq!(x, 0.0);
        assert_eq!(y + 41.0, 25.0 + 875.0);
    }

    #[test]
    fn nfr8_macos_places_each_frame_as_the_shared_vectors_say() {
        use dsa_host_core::compositor::window_sizing::frame_placement;
        for case in vectors::PLACEMENTS {
            let placement = frame_placement(case.frame, case.view, case.scale, case.held);
            let expected = case.expected;
            // On a Retina display, in points.
            assert_eq!(
                layer_frame(placement, 2.0),
                (
                    f64::from(expected.origin.0) / 2.0,
                    f64::from(expected.origin.1) / 2.0,
                    f64::from(expected.size.0) / 2.0,
                    f64::from(expected.size.1) / 2.0,
                ),
                "{case:?}"
            );
        }
    }

    #[test]
    fn nfr8_macos_fills_beside_the_frame_as_the_shared_vectors_say() {
        for case in vectors::fills() {
            let sample = BandSample {
                band: case.band,
                fill: case.fill,
                ..BandSample::default()
            };
            assert_eq!(
                fill_colour(case.see_through, sample, case.splash, || case.dark),
                case.expected,
                "{case:?}"
            );
        }
    }

    #[test]
    fn nfr8_macos_holds_a_windows_size_as_the_shared_vectors_say() {
        for case in vectors::HELD {
            let p = case.proposal;
            assert_eq!(
                holds_size(p.maximized, p.fills_monitor, p.user_sizing),
                case.expected,
                "{case:?}"
            );
        }
    }

    #[test]
    fn nfr8_macos_keeps_the_smallest_client_area_the_shared_vectors_say() {
        for case in vectors::MIN_CLIENT {
            let scale = f64::from(case.dpi) / 96.0;
            assert_eq!(dpi_of(scale), case.dpi);
            assert_eq!(
                min_content_pixels(scale, case.max, case.task),
                case.expected,
                "{case:?}"
            );
        }
    }

    #[test]
    fn fr4_a_retina_window_asks_the_guest_for_twice_its_points() {
        assert_eq!(task_pixels((640.0, 400.0), 2.0), (1280, 800));
        assert_eq!(window_points((1280, 800), 2.0), (640.0, 400.0));
    }

    #[test]
    fn fr4_a_size_rounds_to_whole_pixels_and_never_to_zero() {
        assert_eq!(task_pixels((100.3, 0.0), 1.5), (150, 1));
        assert_eq!(task_pixels((10.0, 10.0), f64::NAN), (10, 10));
    }

    #[test]
    fn nfr8_a_zoomed_or_full_screen_window_holds_its_size_and_a_drag_never_does() {
        assert!(holds_size(true, false, false));
        assert!(holds_size(false, true, false));
        assert!(!holds_size(false, false, false));
        assert!(!holds_size(true, false, true));
        assert!(holds_size(false, true, true));
    }

    #[test]
    fn nfr8_a_windows_smallest_content_is_the_cores_smallest_client_area() {
        // 220 dp at the density a Retina display (192 dpi) draws at: 360 pixels, 180 points.
        assert_eq!(min_content_points(2.0, None, None), (240.0, 180.0));
        // A task the guest keeps larger raises it; the most the guest can draw caps it.
        assert_eq!(
            min_content_points(2.0, None, Some((1000, 800))),
            (500.0, 400.0)
        );
        assert_eq!(
            min_content_points(2.0, Some((300, 300)), None),
            (240.0, 160.0)
        );
        assert_eq!(dpi_of(2.0), 192);
        assert_eq!(dpi_of(f64::NAN), 96);
    }

    #[test]
    fn fr4_a_frame_is_shown_at_its_content_size_and_never_stretched() {
        let placed = place((800, 600), (1024, 768)).unwrap();
        assert_eq!(placed.drawable, (800, 600));
        assert_eq!(placed.copy, (800, 600));
        // A sender that does not give its content size fills the whole buffer.
        assert_eq!(place((0, 0), (64, 32)).unwrap().drawable, (64, 32));
        // Content larger than its buffer is clipped to the buffer.
        assert_eq!(place((2000, 10), (64, 32)).unwrap().copy, (64, 10));
        assert_eq!(place((0, 0), (0, 0)), None);
    }

    #[test]
    fn fr3_picture_in_picture_sits_in_the_bottom_right_keeping_the_tasks_shape() {
        let screen = Rect {
            x: 0.0,
            y: 80.0,
            width: 1440.0,
            height: 820.0,
        };
        let wide = picture_in_picture(screen, (1920, 1080));
        assert!((wide.width - 480.0).abs() < 1e-9);
        assert!((wide.width / wide.height - 1920.0 / 1080.0).abs() < 1e-9);
        assert!((wide.x + wide.width - (1440.0 - PIP_MARGIN)).abs() < 1e-9);
        assert!((wide.y - (80.0 + PIP_MARGIN)).abs() < 1e-9);

        let tall = picture_in_picture(screen, (1080, 1920));
        assert!((tall.height - 820.0 / 3.0).abs() < 1e-9);
        assert!(tall.width < tall.height);
    }
}
