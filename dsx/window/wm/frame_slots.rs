//! The pacing of one task's frames between the renderer and the app's window host.
//!
//! Each task has three shared frame surfaces. The window host shows a surface as it is (its
//! layer's contents are the surface itself), so the surface it showed last stays on the screen
//! until a later frame replaces it, and the one it was last told of is read until it answers
//! that the frame is on screen. The renderer writes neither: it writes the third.
//! A frame that is ready while the window host still reads waits, and a newer frame written
//! over it replaces it, so the window always catches up to the newest frame and the guest
//! never waits for a window. A window host that does not answer in time is not waited for any
//! longer.

use std::time::Instant;

/// How many surfaces each task has: the one on the screen, the one the window host was last
/// told of, and the one the renderer writes.
pub const SLOTS: usize = 3;

/// How long a window host may take to show a frame before the next one goes without its
/// answer: the same on every host.
pub use crate::compositor::window_sizing::PRESENT_WAIT;

/// A frame to announce to the window host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Announce {
    /// The surface the frame is in.
    pub slot: usize,
    pub sequence: u64,
    /// The region from the surface's top left that the frame fills.
    pub content: (u32, u32),
}

/// One task's frames on their way to its window host.
#[derive(Debug)]
pub struct FrameSlots {
    /// The surface the window host reads, the frame's sequence, and since when.
    in_flight: Option<(usize, u64, Instant)>,
    /// The surface the window host showed last, which stays on the screen until another
    /// replaces it.
    on_screen: Option<usize>,
    /// The surface the renderer writes now.
    writing: Option<usize>,
    /// A frame that is written and waits for the window host.
    ready: Option<(usize, (u32, u32))>,
    next_sequence: u64,
}

impl Default for FrameSlots {
    fn default() -> FrameSlots {
        FrameSlots::new()
    }
}

impl FrameSlots {
    pub fn new() -> FrameSlots {
        FrameSlots {
            in_flight: None,
            on_screen: None,
            writing: None,
            ready: None,
            next_sequence: 1,
        }
    }

    /// The renderer has a new frame: the surface to write it into, never the one the window
    /// host reads nor the one on the screen. A frame that waits is replaced by this one, in
    /// its own surface.
    pub fn begin(&mut self) -> usize {
        let busy = |slot: usize| {
            self.in_flight
                .is_some_and(|(reading, _, _)| reading == slot)
                || self.on_screen == Some(slot)
        };
        let slot = self
            .ready
            .map(|(ready, _)| ready)
            .filter(|ready| !busy(*ready))
            .or_else(|| (0..SLOTS).find(|slot| !busy(*slot)))
            .unwrap_or(0);
        if self.ready.is_some_and(|(ready, _)| ready == slot) {
            self.ready = None;
        }
        self.writing = Some(slot);
        slot
    }

    /// The renderer could not write the frame it began.
    pub fn abandon(&mut self) {
        self.writing = None;
    }

    /// The frame is in `slot`, filling `content` from its top left: what to announce now,
    /// if the window host is not reading another frame.
    pub fn written(&mut self, slot: usize, content: (u32, u32), now: Instant) -> Option<Announce> {
        if self.writing == Some(slot) {
            self.writing = None;
        }
        self.ready = Some((slot, content));
        self.send_ready(now)
    }

    /// The window host showed frame `sequence`: the frame that waited, if any, goes next. An
    /// answer for any other frame (one from before the window host reconnected) is ignored.
    pub fn presented(&mut self, sequence: u64, now: Instant) -> Option<Announce> {
        match self.in_flight {
            Some((_, in_flight, _)) if in_flight == sequence => {}
            _ => return None,
        }
        // It stays on the screen until a later frame replaces it.
        self.on_screen = self.in_flight.map(|(slot, _, _)| slot);
        self.in_flight = None;
        self.send_ready(now)
    }

    /// The window host has not answered within [`PRESENT_WAIT`]: the waiting frame goes
    /// without its answer.
    pub fn overdue(&mut self, now: Instant) -> Option<Announce> {
        match self.in_flight {
            Some((_, _, since)) if now.saturating_duration_since(since) >= PRESENT_WAIT => {}
            _ => return None,
        }
        self.ready?;
        // The window host may still show it: it counts as on the screen.
        self.on_screen = self.in_flight.map(|(slot, _, _)| slot);
        self.in_flight = None;
        self.send_ready(now)
    }

    /// When a frame that waits for the window host's answer goes without it ([`overdue`]):
    /// [`PRESENT_WAIT`] after the frame in flight was announced. `None` while no frame waits, so
    /// nothing is due and nothing needs to wake for it.
    ///
    /// [`overdue`]: FrameSlots::overdue
    pub fn due(&self) -> Option<Instant> {
        match (self.in_flight, self.ready) {
            (Some((_, _, since)), Some(_)) => Some(since + PRESENT_WAIT),
            _ => None,
        }
    }

    /// The surfaces were made again or the window host went away: nothing is in flight and
    /// nothing waits.
    pub fn reset(&mut self) {
        self.in_flight = None;
        self.on_screen = None;
        self.ready = None;
        self.writing = None;
    }

    fn send_ready(&mut self, now: Instant) -> Option<Announce> {
        if self.in_flight.is_some() {
            return None;
        }
        let (slot, content) = self.ready.take()?;
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        self.in_flight = Some((slot, sequence, now));
        Some(Announce {
            slot,
            sequence,
            content,
        })
    }
}

/// Whether a frame's deadline `due` is earlier than the one the window manager's loop knows of
/// (`told`, which it then is): the loop sleeps until the deadline it read, so only an earlier
/// one, or one while it knows of none, wakes it.
pub fn earlier_due(told: &mut Option<Instant>, due: Option<Instant>) -> bool {
    match due {
        Some(due) if told.is_none_or(|told| due < told) => {
            *told = Some(due);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announce(slot: usize, sequence: u64) -> Option<Announce> {
        Some(Announce {
            slot,
            sequence,
            content: (10, 10),
        })
    }

    #[test]
    fn pr3_a_frame_goes_at_once_when_the_window_host_is_ready() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let slot = slots.begin();
        assert_eq!(slots.written(slot, (10, 10), now), announce(0, 1));
    }

    #[test]
    fn pr3_the_renderer_never_writes_the_surface_the_window_host_reads() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        for _ in 0..3 {
            let next = slots.begin();
            assert_ne!(next, first);
            assert_eq!(slots.written(next, (10, 10), now), None);
        }
    }

    #[test]
    fn pr3_only_the_newest_waiting_frame_is_shown_next() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        let second = slots.begin();
        slots.written(second, (20, 20), now);
        let third = slots.begin();
        slots.written(third, (30, 30), now);
        let next = slots.presented(1, now).unwrap();
        assert_eq!((next.slot, next.sequence, next.content), (1, 2, (30, 30)));
        assert_eq!(slots.presented(2, now), None);
    }

    #[test]
    fn pr3_a_frame_being_written_is_not_announced_until_it_is_written() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        let second = slots.begin();
        assert_eq!(slots.presented(1, now), None);
        assert_eq!(slots.written(second, (10, 10), now), announce(1, 2));
    }

    #[test]
    fn nfr5_an_answer_for_another_frame_is_ignored() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        let second = slots.begin();
        slots.written(second, (10, 10), now);
        assert_eq!(slots.presented(7, now), None);
        assert_eq!(slots.presented(1, now), announce(1, 2));
    }

    #[test]
    fn nfr5_a_window_host_that_does_not_answer_is_not_waited_for() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        let second = slots.begin();
        slots.written(second, (10, 10), now);
        assert_eq!(slots.overdue(now), None);
        let later = now + PRESENT_WAIT;
        assert_eq!(slots.overdue(later), announce(1, 2));
    }

    #[test]
    fn nfr3_only_a_frame_that_waits_for_the_window_host_has_a_deadline() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        assert_eq!(slots.due(), None);
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        // The window host reads a frame, and nothing waits: nothing is due.
        assert_eq!(slots.due(), None);
        let second = slots.begin();
        slots.written(second, (10, 10), now);
        assert_eq!(slots.due(), Some(now + PRESENT_WAIT));
        // It is due exactly when the waiting frame goes without the answer.
        let at = slots.due().unwrap();
        assert_eq!(
            slots.overdue(at - std::time::Duration::from_millis(1)),
            None
        );
        assert_eq!(slots.overdue(at), announce(1, 2));
        // The frame that went is in flight now, and nothing waits again.
        assert_eq!(slots.due(), None);
    }

    #[test]
    fn nfr3_only_an_earlier_deadline_wakes_the_loop() {
        let now = Instant::now();
        let mut told = None;
        assert!(!earlier_due(&mut told, None));
        assert!(earlier_due(&mut told, Some(now + PRESENT_WAIT)));
        assert_eq!(told, Some(now + PRESENT_WAIT));
        // The same or a later one: the loop wakes for it anyway.
        assert!(!earlier_due(&mut told, Some(now + PRESENT_WAIT)));
        assert!(!earlier_due(&mut told, Some(now + PRESENT_WAIT * 2)));
        assert!(earlier_due(&mut told, Some(now)));
        assert_eq!(told, Some(now));
    }

    #[test]
    fn nfr3_an_answer_in_time_takes_the_deadline_away() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        let second = slots.begin();
        slots.written(second, (10, 10), now);
        assert!(slots.due().is_some());
        slots.presented(1, now);
        assert_eq!(slots.due(), None);
    }

    #[test]
    fn fr58_the_surface_on_the_screen_is_never_written() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        slots.presented(1, now);
        // The first frame's surface stays on the screen; the next frame goes elsewhere.
        let second = slots.begin();
        assert_ne!(second, first);
        assert_eq!(slots.written(second, (10, 10), now), announce(second, 2));
        // One surface on the screen, one the window host reads: the renderer takes the third.
        let third = slots.begin();
        assert_ne!(third, first);
        assert_ne!(third, second);
        assert!(third < SLOTS);
    }

    #[test]
    fn pr3_after_a_reset_the_next_frame_goes_at_once() {
        let now = Instant::now();
        let mut slots = FrameSlots::new();
        let first = slots.begin();
        slots.written(first, (10, 10), now);
        slots.reset();
        let next = slots.begin();
        assert_eq!(slots.written(next, (10, 10), now), announce(0, 2));
    }
}
