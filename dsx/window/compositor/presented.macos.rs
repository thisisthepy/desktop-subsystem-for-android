//! Where the display is in its refresh under a task window, read when a frame of it was put
//! on the screen, for the guest's vsync.
//!
//! A window's layer takes its frames as `contents`, which says nothing of when they are
//! shown. The window's view gives a display link (`-[NSView displayLinkWithTarget:selector:]`,
//! macOS 14 and later) on the display it is on, which calls back at that display's refreshes
//! with the time of the last one and of the next. The link stays paused: each frame shown
//! wakes it for one callback, which pauses it again. Without the method the guest keeps its
//! own clock.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::sel;

use super::host_vsync::{Phase, PhaseWatch};
use crate::objc::{class, ns_string};
use crate::program_names::names;

extern "C" {
    /// Core Animation's clock: the system's uptime, the one a display link's times are on.
    fn CACurrentMediaTime() -> f64;
}

/// Where a window's refresh is reported: the task, how long ago the display refreshed, and
/// the time between two refreshes.
pub type PresentedReport = Box<dyn Fn(i32, Duration, Option<Duration>)>;

thread_local! {
    /// Each link's task and the phase it reported last, by the target's address.
    static LINKS: RefCell<HashMap<usize, (i32, PhaseWatch)>> = RefCell::new(HashMap::new());
    static REPORT: RefCell<Option<PresentedReport>> = const { RefCell::new(None) };
}

/// Says where each window's refresh goes. On the main thread, before a window shows a frame.
pub fn set_report(report: PresentedReport) {
    REPORT.with(|held| *held.borrow_mut() = Some(report));
}

/// One window's display link, paused between the frames it shows.
pub struct PresentedLink {
    link: Retained<AnyObject>,
    target: Retained<AnyObject>,
}

impl PresentedLink {
    /// A display link on `view`, for task `task_id`. `None` before macOS 14, where a view has
    /// none. On the main thread.
    pub fn new(view: &AnyObject, task_id: i32) -> Option<PresentedLink> {
        unsafe {
            let responds: Bool =
                msg_send![view, respondsToSelector: sel!(displayLinkWithTarget:selector:)];
            if !responds.as_bool() {
                return None;
            }
            let target: Option<Retained<AnyObject>> = msg_send![target_class().ok()?, new];
            let target = target?;
            let link: Option<Retained<AnyObject>> = msg_send![
                view,
                displayLinkWithTarget: &*target,
                selector: sel!(refreshed:)
            ];
            let link = link?;
            let _: () = msg_send![&*link, setPaused: true];
            let run_loop: *mut AnyObject = msg_send![class(c"NSRunLoop").ok()?, mainRunLoop];
            let mode = ns_string("kCFRunLoopCommonModes");
            let _: () = msg_send![&*link, addToRunLoop: run_loop, forMode: &*mode];
            LINKS.with(|links| {
                links.borrow_mut().insert(
                    Retained::as_ptr(&target) as usize,
                    (task_id, PhaseWatch::new()),
                )
            });
            Some(PresentedLink { link, target })
        }
    }

    /// A frame was put on the screen: the next refresh says where the display is.
    pub fn frame_shown(&self) {
        unsafe {
            let _: () = msg_send![&*self.link, setPaused: false];
        }
    }
}

impl Drop for PresentedLink {
    fn drop(&mut self) {
        LINKS.with(|links| {
            links
                .borrow_mut()
                .remove(&(Retained::as_ptr(&self.target) as usize))
        });
        unsafe {
            let _: () = msg_send![&*self.link, invalidate];
        }
    }
}

fn target_class() -> Result<&'static AnyClass, String> {
    static CLASS: OnceLock<Result<&'static AnyClass, String>> = OnceLock::new();
    CLASS
        .get_or_init(|| unsafe {
            let mut builder =
                ClassBuilder::new(&names().class("PresentedTarget"), class(c"NSObject")?)
                    .ok_or("the display link's target class is already defined")?;
            builder.add_method(
                sel!(refreshed:),
                refreshed as unsafe extern "C-unwind" fn(_, _, _),
            );
            Ok(builder.register())
        })
        .clone()
}

/// The display link's callback: the display refreshed at `timestamp`, and refreshes next at
/// `targetTimestamp`. One callback is enough; the link waits for the next frame.
unsafe extern "C-unwind" fn refreshed(this: &AnyObject, _: Sel, link: *mut AnyObject) {
    if link.is_null() {
        return;
    }
    let _: () = msg_send![link, setPaused: true];
    let timestamp: f64 = msg_send![link, timestamp];
    let target: f64 = msg_send![link, targetTimestamp];
    let now = CACurrentMediaTime();
    let since = Duration::from_secs_f64((now - timestamp).max(0.0));
    let period = (target > timestamp).then(|| Duration::from_secs_f64(target - timestamp));
    let at = Instant::now();
    let key = this as *const AnyObject as usize;
    let told = LINKS.with(|links| {
        let mut links = links.borrow_mut();
        let (task_id, watch) = links.get_mut(&key)?;
        let phase = watch.shown(Phase::reported(at, since, period))?;
        Some((*task_id, phase))
    });
    let Some((task_id, phase)) = told else {
        return;
    };
    REPORT.with(|report| {
        if let Some(report) = &*report.borrow() {
            report(task_id, phase.since_vblank(Instant::now()), phase.period);
        }
    });
}
