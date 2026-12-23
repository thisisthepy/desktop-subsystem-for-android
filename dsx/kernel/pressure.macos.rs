//! What macOS says of its memory: its figures from the Mach host's statistics, and its pressure
//! from its memory pressure dispatch source, which says when the pressure becomes normal, a
//! warning or critical, for `/proc/pressure/memory` and the watches of the guest's programs.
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
    fn mach_host_self() -> libc::mach_port_t;
    fn host_statistics64(
        host: libc::mach_port_t,
        flavor: libc::c_int,
        info: *mut libc::integer_t,
        count: *mut libc::mach_msg_type_number_t,
    ) -> libc::kern_return_t;
}

/// The Mach host's statistics of its memory (`HOST_VM_INFO64`).
const HOST_VM_INFO64: libc::c_int = 4;

/// What the Mach host says of its pages, and how many bytes all of the memory is.
fn statistics() -> Option<(libc::vm_statistics64, u64, u64)> {
    let mut total = 0u64;
    let mut length = size_of::<u64>();
    // SAFETY: a name that ends in zero, and a number of the length given that the call fills.
    let asked = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            std::ptr::from_mut(&mut total).cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if asked != 0 {
        return None;
    }
    // SAFETY: zeros are statistics of nothing, which the call fills.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = (size_of::<libc::vm_statistics64>() / size_of::<libc::integer_t>())
        as libc::mach_msg_type_number_t;
    // SAFETY: room of as many words as said.
    let done = unsafe {
        host_statistics64(
            mach_host_self(),
            HOST_VM_INFO64,
            std::ptr::from_mut(&mut stats).cast(),
            &mut count,
        )
    };
    if done != 0 {
        return None;
    }
    // SAFETY: no argument.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    Some((stats, total, page))
}

/// The figures from the host's statistics: what nothing uses, and what a program could have
/// without the host compressing or swapping (the free pages, and the cache it gives back first:
/// the inactive, speculative and purgeable pages of files). No group of programs is counted, as on
/// a Linux host without one.
fn figures_of(stats: &libc::vm_statistics64, total: u64, page: u64) -> Figures {
    let free = u64::from(stats.free_count).saturating_sub(u64::from(stats.speculative_count));
    let cache = u64::from(stats.external_page_count).min(
        u64::from(stats.inactive_count)
            + u64::from(stats.speculative_count)
            + u64::from(stats.purgeable_count),
    );
    Figures {
        total,
        free: free * page,
        available: ((free + cache) * page).min(total),
        used: 0,
    }
}

pub(super) fn figures() -> Option<Figures> {
    let (stats, total, page) = statistics()?;
    Some(figures_of(&stats, total, page))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr49_the_macos_host_says_its_memory_figures() {
        let figures = figures().unwrap();
        assert!(figures.total > 0);
        assert!(figures.free <= figures.available, "{figures:?}");
        assert!(figures.available <= figures.total, "{figures:?}");
    }

    #[test]
    fn fr49_the_cache_a_program_could_have_counts_only_pages_of_files() {
        // SAFETY: zeros are statistics of nothing.
        let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        stats.free_count = 100;
        stats.speculative_count = 10;
        stats.inactive_count = 300;
        stats.purgeable_count = 5;
        stats.external_page_count = 200;
        let figures = figures_of(&stats, 1 << 30, 16384);
        assert_eq!(figures.free, 90 * 16384);
        assert_eq!(figures.available, (90 + 200) * 16384);
    }
}
