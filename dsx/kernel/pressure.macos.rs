//! What macOS says of its memory pressure: its memory pressure dispatch source, which says when
//! the pressure becomes normal, a warning or critical, for `/proc/pressure/memory` and the watches
//! of the guest's programs.
//!
//! macOS counts no stall time a program can read. The source's events bound each stretch in which
//! the guest's programs stall for memory, and the stall is counted from their times
//! ([`super::Tracker`]): a warning is `some` (macOS compresses and pages out some memory), and
//! critical is `full` (every program that runs waits for its pages). A watch is woken by a
//! dispatch timer, set once to the moment its stall reaches what it asked for, and only while the
//! pressure is not normal.

use super::{Figures, Level, Stall};
use std::ffi::c_void;
use std::io;
use std::time::Instant;

pub(super) fn figures() -> Option<Figures> {
    None
}

pub(super) fn stalls() -> Option<String> {
    super::tracker().text(Instant::now())
}

#[allow(non_camel_case_types)]
type dispatch_object_t = *mut c_void;

#[repr(C)]
struct DispatchSourceType {
    _private: [u8; 0],
}

const DISPATCH_MEMORYPRESSURE_NORMAL: usize = 0x01;
const DISPATCH_MEMORYPRESSURE_WARN: usize = 0x02;
const DISPATCH_MEMORYPRESSURE_CRITICAL: usize = 0x04;
const DISPATCH_TIME_NOW: u64 = 0;
const DISPATCH_TIME_FOREVER: u64 = !0;
const DISPATCH_QUEUE_PRIORITY_DEFAULT: isize = 0;

extern "C" {
    static _dispatch_source_type_memorypressure: DispatchSourceType;
    static _dispatch_source_type_timer: DispatchSourceType;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> dispatch_object_t;
    fn dispatch_source_create(
        kind: *const DispatchSourceType,
        handle: usize,
        mask: usize,
        queue: dispatch_object_t,
    ) -> dispatch_object_t;
    fn dispatch_set_context(object: dispatch_object_t, context: *mut c_void);
    fn dispatch_source_set_event_handler_f(
        source: dispatch_object_t,
        handler: extern "C" fn(*mut c_void),
    );
    fn dispatch_source_get_data(source: dispatch_object_t) -> usize;
    fn dispatch_source_set_timer(source: dispatch_object_t, start: u64, interval: u64, leeway: u64);
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_resume(object: dispatch_object_t);
    fn dispatch_source_cancel(source: dispatch_object_t);
    fn dispatch_release(object: dispatch_object_t);
}

struct Shared {
    fired: Box<dyn Fn(u64) + Send + Sync>,
    pressure: dispatch_object_t,
    timer: dispatch_object_t,
}

// SAFETY: dispatch objects may be used from any thread.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

impl Shared {
    /// Tells the waiters of the watches due at `now`, and sets the timer for the next one.
    fn wake(&self, now: Instant) {
        let (due, next) = {
            let mut tracker = super::tracker();
            (tracker.due(now), tracker.next())
        };
        let start = match next {
            Some(at) => {
                let wait = at.saturating_duration_since(Instant::now()).as_nanos();
                // SAFETY: a plain value.
                unsafe { dispatch_time(DISPATCH_TIME_NOW, i64::try_from(wait).unwrap_or(i64::MAX)) }
            }
            None => DISPATCH_TIME_FOREVER,
        };
        // SAFETY: the timer source of this module's; it goes off once at `start`, or never.
        unsafe { dispatch_source_set_timer(self.timer, start, DISPATCH_TIME_FOREVER, 0) };
        for watch in due {
            (self.fired)(watch);
        }
    }
}

pub(super) struct Watches(Box<Shared>);

impl Watches {
    pub(super) fn new(fired: Box<dyn Fn(u64) + Send + Sync>) -> Self {
        // SAFETY: the global queue and two sources of the kinds libdispatch exports.
        let (pressure, timer) = unsafe {
            let queue = dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT, 0);
            (
                dispatch_source_create(
                    &_dispatch_source_type_memorypressure,
                    0,
                    DISPATCH_MEMORYPRESSURE_NORMAL
                        | DISPATCH_MEMORYPRESSURE_WARN
                        | DISPATCH_MEMORYPRESSURE_CRITICAL,
                    queue,
                ),
                dispatch_source_create(&_dispatch_source_type_timer, 0, 0, queue),
            )
        };
        let shared = Box::new(Shared {
            fired,
            pressure,
            timer,
        });
        if pressure.is_null() || timer.is_null() {
            eprintln!("the guest is not told when the host's memory runs short");
            return Self(shared);
        }
        super::tracker().listening(Instant::now());
        let context = std::ptr::from_ref::<Shared>(&shared).cast_mut().cast();
        // SAFETY: the sources of this module's, with the boxed `Shared` as their context, which
        // `Drop` keeps until both are cancelled.
        unsafe {
            dispatch_set_context(pressure, context);
            dispatch_source_set_event_handler_f(pressure, pressure_changed);
            dispatch_set_context(timer, context);
            dispatch_source_set_event_handler_f(timer, deadline);
            dispatch_source_set_timer(timer, DISPATCH_TIME_FOREVER, DISPATCH_TIME_FOREVER, 0);
            dispatch_resume(pressure);
            dispatch_resume(timer);
        }
        Self(shared)
    }

    pub(super) fn add(&self, watch: u64, stall: Stall) -> io::Result<()> {
        if self.0.pressure.is_null() || self.0.timer.is_null() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let now = Instant::now();
        super::tracker().add(watch, stall, now);
        self.0.wake(now);
        Ok(())
    }

    pub(super) fn remove(&self, watch: u64) {
        super::tracker().remove(watch);
        if !self.0.timer.is_null() {
            self.0.wake(Instant::now());
        }
    }
}

impl Drop for Watches {
    fn drop(&mut self) {
        for source in [self.0.pressure, self.0.timer] {
            if !source.is_null() {
                // SAFETY: a source of this module's, cancelled and released once.
                unsafe {
                    dispatch_source_cancel(source);
                    dispatch_release(source);
                }
            }
        }
    }
}

extern "C" fn pressure_changed(context: *mut c_void) {
    // SAFETY: the context is the `Shared` the source was made with, which outlives it.
    let shared = unsafe { &*(context as *const Shared) };
    let now = Instant::now();
    // SAFETY: the source this handler belongs to.
    let data = unsafe { dispatch_source_get_data(shared.pressure) };
    let level = if data & DISPATCH_MEMORYPRESSURE_CRITICAL != 0 {
        Level::Full
    } else if data & DISPATCH_MEMORYPRESSURE_WARN != 0 {
        Level::Some
    } else {
        Level::Plenty
    };
    super::tracker().level(level, now);
    shared.wake(now);
}

extern "C" fn deadline(context: *mut c_void) {
    // SAFETY: as above.
    let shared = unsafe { &*(context as *const Shared) };
    shared.wake(Instant::now());
}
