//! Where a task's frames changed, from the guest to the desktop's compositor.
//!
//! The guest says where each frame differs from the frame before it. Nothing is copied for it:
//! the region only tells the desktop's compositor what to compose again (DXGI `Present1`'s
//! dirty rectangle, Wayland's `damage_buffer`). A region describes the change from the last
//! frame shown, so a frame that is never shown leaves its region to the next one, and a frame
//! whose region is not known makes the whole frame count as changed until one is shown.

/// A rectangle of a frame's pixels: left, top, right, bottom from its top left, the right
/// and bottom edges excluded.
pub type DamageRect = [i32; 4];

fn is_empty(rect: &DamageRect) -> bool {
    rect[2] <= rect[0] || rect[3] <= rect[1]
}

/// What changed since the last frame shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameDamage {
    /// `None` while the whole frame may have changed.
    region: Option<DamageRect>,
}

impl Default for FrameDamage {
    fn default() -> FrameDamage {
        FrameDamage::new()
    }
}

impl FrameDamage {
    /// Nothing shown yet: the first frame changes it all.
    pub const fn new() -> FrameDamage {
        FrameDamage { region: None }
    }

    /// A frame came that changed `damage` (`None`: anywhere) since the frame before it.
    pub fn add(&mut self, damage: Option<DamageRect>) {
        let (Some(now), Some(damage)) = (self.region, damage) else {
            self.region = None;
            return;
        };
        self.region = Some(if is_empty(&damage) {
            now
        } else if is_empty(&now) {
            damage
        } else {
            [
                now[0].min(damage[0]),
                now[1].min(damage[1]),
                now[2].max(damage[2]),
                now[3].max(damage[3]),
            ]
        });
    }

    /// The region to show the newest frame with, cut to its `size`: `None` for the whole frame,
    /// an empty rectangle when nothing changed. The next frame is compared with this one.
    pub fn take(&mut self, size: (u32, u32)) -> Option<DamageRect> {
        let region = self.region.take().map(|r| {
            [
                r[0].clamp(0, size.0 as i32),
                r[1].clamp(0, size.1 as i32),
                r[2].clamp(0, size.0 as i32),
                r[3].clamp(0, size.1 as i32),
            ]
        });
        self.region = Some([0, 0, 0, 0]);
        region
    }

    /// The frame was shown whole for another reason (a redraw, a new size): the next frame is
    /// compared with it.
    pub fn shown_whole(&mut self) {
        self.region = Some([0, 0, 0, 0]);
    }

    /// What is shown is no longer known (a new surface, a lost connection).
    pub fn forget(&mut self) {
        self.region = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr59_the_first_frame_and_a_frame_of_unknown_change_are_whole() {
        let mut damage = FrameDamage::new();
        damage.add(Some([0, 10, 100, 20]));
        assert_eq!(damage.take((100, 100)), None);
        damage.add(None);
        assert_eq!(damage.take((100, 100)), None);
    }

    #[test]
    fn fr59_frames_not_shown_leave_their_change_to_the_next() {
        let mut damage = FrameDamage::new();
        damage.shown_whole();
        damage.add(Some([0, 10, 100, 20]));
        damage.add(Some([0, 50, 100, 60]));
        assert_eq!(damage.take((100, 100)), Some([0, 10, 100, 60]));
        // Nothing since: an empty region.
        assert_eq!(damage.take((100, 100)), Some([0, 0, 0, 0]));
    }

    #[test]
    fn fr59_a_region_is_cut_to_the_frame() {
        let mut damage = FrameDamage::new();
        damage.shown_whole();
        damage.add(Some([-5, 90, 200, 300]));
        assert_eq!(damage.take((100, 100)), Some([0, 90, 100, 100]));
    }

    #[test]
    fn fr59_a_forgotten_surface_takes_the_whole_frame() {
        let mut damage = FrameDamage::new();
        damage.shown_whole();
        damage.add(Some([0, 0, 1, 1]));
        damage.forget();
        assert_eq!(damage.take((100, 100)), None);
    }
}
