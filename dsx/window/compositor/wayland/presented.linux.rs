//! When a window's frame reached the screen, from the desktop's presentation-time protocol
//! (`wp_presentation`): where the display is in its refresh under the window, which the
//! guest's vsync follows.
//!
//! Each commit of a frame asks for one feedback; the desktop answers it once, with the time
//! the frame was shown (on the clock it named) and the output's refresh period. Nothing is
//! asked while no frame comes.

use std::time::{Duration, Instant};

use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};

use super::State;
use crate::compositor::host_vsync::Phase;
use crate::compositor::window_hosts::FromHost;

impl State {
    /// Asks the desktop to say when the window's next commit reaches the screen. Called before
    /// a frame is committed.
    pub(crate) fn ask_presented(&self, task_id: i32) {
        let (Some(presentation), Some(window)) = (&self.presentation, self.windows.get(&task_id))
        else {
            return;
        };
        let _ = presentation.feedback(window.target(), &self.qh, task_id);
    }
}

/// The time now on the clock `clock_id` names, the one the desktop gives its times on.
fn clock_now(clock_id: u32) -> Option<Duration> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes one local timespec.
    if unsafe { libc::clock_gettime(clock_id as libc::clockid_t, &mut now) } != 0 {
        return None;
    }
    Some(Duration::new(now.tv_sec as u64, now.tv_nsec as u32))
}

impl Dispatch<WpPresentation, ()> for State {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.presentation_clock = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, i32> for State {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        task_id: &i32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // A frame replaced before it was shown (`Discarded`) says nothing of the refresh.
        let wp_presentation_feedback::Event::Presented {
            tv_sec_hi,
            tv_sec_lo,
            tv_nsec,
            refresh,
            ..
        } = event
        else {
            return;
        };
        let Some(clock) = state.presentation_clock else {
            return;
        };
        let Some(now) = clock_now(clock) else {
            return;
        };
        let shown = Duration::new((u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo), tv_nsec);
        let since = now.saturating_sub(shown);
        // An output that refreshes when it is given a frame has no period (`refresh` 0).
        let period = (refresh > 0).then(|| Duration::from_nanos(u64::from(refresh)));
        let at = Instant::now();
        let Some(window) = state.windows.get_mut(task_id) else {
            return;
        };
        let Some(phase) = window.vsync.shown(Phase::reported(at, since, period)) else {
            return;
        };
        state.report(FromHost::Presented {
            task_id: *task_id,
            since_vblank: phase.since_vblank(Instant::now()),
            period: phase.period,
        });
    }
}
