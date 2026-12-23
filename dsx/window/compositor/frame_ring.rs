//! Which of a window's frame textures the renderer writes the next frame into.
//!
//! Where the host's compositor shows a window's texture itself (no copy into a swapchain of the
//! window's own), the texture on the screen must not be written until the compositor lets it
//! go. A window then keeps a few textures and the renderer writes the next frame into one the
//! compositor no longer holds. Where the window manager copies each frame out of the texture
//! into the window's swapchain instead, the texture is free again as soon as the copy is done,
//! so one texture is all a window ever has.
//!
//! The host says whether each texture is free; this module decides what to do with that.

/// The most textures a window keeps for its frames: one on the screen, one the compositor may
/// still be letting go of, and one being written.
pub const RING_MAX: usize = 3;

/// One of a window's textures, as the choice sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingSlot {
    /// The texture's size in pixels.
    pub size: (u32, u32),
    /// The generation of the devices it was made on.
    pub generation: u64,
    /// Whether nothing holds it: neither the host's compositor nor a frame kept for the window
    /// to take.
    pub free: bool,
}

/// What the renderer's next frame goes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingChoice {
    /// The texture at this index.
    Use(usize),
    /// A new texture, added to the ones the window has.
    Make,
    /// None of the textures fits the frame or the devices any more: they all go, and a new one
    /// is made.
    Replace,
    /// Every texture is held and the window has as many as it keeps: the frame waits until
    /// the compositor lets one go.
    Wait,
}

/// Chooses the texture for a frame of `wanted` pixels on devices of `generation`, among
/// `slots`. `fits` says whether a texture of one size takes a frame of the other.
///
/// A texture that no longer fits means the guest's buffers changed size, so every texture of
/// the window is of the old size and all of them go at once.
pub fn choose(
    slots: &[RingSlot],
    wanted: (u32, u32),
    generation: u64,
    fits: fn((u32, u32), (u32, u32)) -> bool,
) -> RingChoice {
    if slots.is_empty() {
        return RingChoice::Make;
    }
    if slots
        .iter()
        .any(|slot| slot.generation != generation || !fits(slot.size, wanted))
    {
        return RingChoice::Replace;
    }
    if let Some(index) = slots.iter().position(|slot| slot.free) {
        return RingChoice::Use(index);
    }
    if slots.len() < RING_MAX {
        RingChoice::Make
    } else {
        RingChoice::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(current: (u32, u32), wanted: (u32, u32)) -> bool {
        current == wanted
    }

    fn slot(free: bool) -> RingSlot {
        RingSlot {
            size: (800, 600),
            generation: 1,
            free,
        }
    }

    #[test]
    fn fr58_a_window_without_textures_makes_one() {
        assert_eq!(choose(&[], (800, 600), 1, exact), RingChoice::Make);
    }

    #[test]
    fn fr58_a_free_texture_is_written_again() {
        // The copy path: the one texture is free once the copy is done, so no second is made.
        assert_eq!(
            choose(&[slot(true)], (800, 600), 1, exact),
            RingChoice::Use(0)
        );
        assert_eq!(
            choose(&[slot(false), slot(true)], (800, 600), 1, exact),
            RingChoice::Use(1)
        );
    }

    #[test]
    fn fr58_the_texture_on_the_screen_is_never_written() {
        assert_eq!(
            choose(&[slot(false)], (800, 600), 1, exact),
            RingChoice::Make
        );
        assert_eq!(
            choose(&[slot(false), slot(false)], (800, 600), 1, exact),
            RingChoice::Make
        );
    }

    #[test]
    fn fr58_a_window_keeps_at_most_three_and_then_waits() {
        let held = [slot(false), slot(false), slot(false)];
        assert_eq!(held.len(), RING_MAX);
        assert_eq!(choose(&held, (800, 600), 1, exact), RingChoice::Wait);
    }

    #[test]
    fn fr58_a_new_size_or_a_gpu_reset_replaces_every_texture() {
        let slots = [slot(true), slot(false)];
        assert_eq!(choose(&slots, (1024, 768), 1, exact), RingChoice::Replace);
        assert_eq!(choose(&slots, (800, 600), 2, exact), RingChoice::Replace);
    }
}
