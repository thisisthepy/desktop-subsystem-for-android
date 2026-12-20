//! What Windows says of its memory: its figures (`GlobalMemoryStatusEx`) and when it runs low
//! (a memory resource notification), for the watches of the guest's programs.
//!
//! Windows counts no stall time, so it has no figures for `/proc/pressure/memory` to read, and a
//! watch cannot wait for so much stall within a window. What it does tell, by an event, is that
//! its memory has run low: the notification object is signalled from then on, until memory is
//! plentiful again, which a second object says. A watch fires when memory runs low, once for
//! each time it does: the waiter then waits for memory to be plentiful, and only after that for
//! it to run low again, so nothing fires over and over while it stays low. The low memory killer
//! that wakes reads the memory figures itself while it acts, as it does after any trigger.
//!
//! One wait of Windows' thread pool is registered at a time, and only while a program watches.

use super::{Figures, Stall};
use std::ffi::c_void;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateMemoryResourceNotification, HighMemoryResourceNotification, LowMemoryResourceNotification,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE, WT_EXECUTEONLYONCE,
};

pub(super) fn figures() -> Option<Figures> {
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        // SAFETY: a plain structure, all of whose fields may be zero.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: room of the size its first field says.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    // Windows counts what is free and what its standby cache could give back as one figure: both
    // are what a program could have at once.
    Some(Figures {
        total: status.ullTotalPhys,
        free: status.ullAvailPhys,
        available: status.ullAvailPhys,
        // Windows counts the guest's processes as no group of their own: what the host uses.
        used: status.ullTotalPhys.saturating_sub(status.ullAvailPhys),
    })
}

pub(super) fn stalls() -> Option<String> {
    None
}

/// A handle of Windows that this module alone owns.
struct Owned(HANDLE);

// SAFETY: a handle of the process, which any thread may use.
unsafe impl Send for Owned {}
// SAFETY: as above; Windows' calls on it are its own to order.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: opened by this module, and closed once here.
        unsafe { CloseHandle(self.0) };
    }
}

/// The notification objects: memory has run low, and memory is plentiful.
struct Notifications {
    low: Owned,
    high: Owned,
}

impl Notifications {
    fn new() -> io::Result<Self> {
        let made = |kind| {
            // SAFETY: a plain value.
            let handle = unsafe { CreateMemoryResourceNotification(kind) };
            if handle.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(Owned(handle))
            }
        };
        Ok(Self {
            low: made(LowMemoryResourceNotification)?,
            high: made(HighMemoryResourceNotification)?,
        })
    }
}

struct State {
    watches: Vec<u64>,
    /// The wait registered now, if any.
    wait: Option<Owned>,
    notifications: Option<Arc<Notifications>>,
}

struct Shared {
    fired: Box<dyn Fn(u64) + Send + Sync>,
    state: Mutex<State>,
}

/// Which object a registered wait is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum For {
    Low,
    High,
}

pub(super) struct Watches(Arc<Shared>);

impl Watches {
    pub(super) fn new(fired: Box<dyn Fn(u64) + Send + Sync>) -> Self {
        Self(Arc::new(Shared {
            fired,
            state: Mutex::new(State {
                watches: Vec::new(),
                wait: None,
                notifications: None,
            }),
        }))
    }

    pub(super) fn add(&self, watch: u64, _: Stall) -> io::Result<()> {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.notifications.is_none() {
            state.notifications = Some(Arc::new(Notifications::new()?));
        }
        if state.wait.is_none() {
            state.wait = Some(register(Arc::as_ptr(&self.0), &state, For::Low)?);
        }
        state.watches.push(watch);
        Ok(())
    }

    pub(super) fn remove(&self, watch: u64) {
        let wait = {
            let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.watches.retain(|each| *each != watch);
            if !state.watches.is_empty() {
                return;
            }
            state.wait.take()
        };
        // Outside the lock: a callback under way takes it, and is waited for here.
        if let Some(wait) = wait {
            unregister(wait, true);
        }
    }
}

impl Drop for Watches {
    fn drop(&mut self) {
        let wait = (self.0.state.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .wait
            .take();
        // Waits for a callback under way, which uses `Shared` through its raw pointer.
        if let Some(wait) = wait {
            unregister(wait, true);
        }
    }
}

/// Registers a wait for the object `what` stands for, of `state`'s notifications, with
/// `shared` as the callback's context.
fn register(shared: *const Shared, state: &State, what: For) -> io::Result<Owned> {
    let notifications = state
        .notifications
        .as_ref()
        .ok_or(io::ErrorKind::NotFound)?;
    let (object, callback): (HANDLE, unsafe extern "system" fn(*mut c_void, bool)) = match what {
        For::Low => (notifications.low.0, ran_low),
        For::High => (notifications.high.0, plentiful),
    };
    let mut wait: HANDLE = std::ptr::null_mut();
    // SAFETY: an object of this module's, an out pointer, and a context that stays until the
    // wait is unregistered: `Watches` does that, waiting for its callback, before `Shared` goes,
    // and a callback registers the next wait only while `Watches` holds the lock's state.
    let registered = unsafe {
        RegisterWaitForSingleObject(
            &mut wait,
            object,
            Some(callback),
            shared.cast(),
            INFINITE,
            WT_EXECUTEONLYONCE,
        )
    };
    if registered == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Owned(wait))
}

/// Unregisters `wait`; with `finish`, after its callback under way has returned. Without, from
/// that callback itself.
fn unregister(wait: Owned, finish: bool) {
    let completion = if finish {
        INVALID_HANDLE_VALUE
    } else {
        std::ptr::null_mut()
    };
    // SAFETY: a wait this module registered, unregistered once; the handle is no object to close.
    unsafe { UnregisterWaitEx(wait.0, completion) };
    std::mem::forget(wait);
}

/// The callback of a wait for `what`: the wait that ran is replaced by the next one, while
/// anyone watches.
///
/// # Safety
/// `context` is the `Shared` of the `Watches` that registered the wait.
unsafe fn next(context: *mut c_void, what: For) {
    // SAFETY: as the caller promises; `Watches` keeps it until this has returned.
    let shared = unsafe { &*(context as *const Shared) };
    let (ran, watches) = {
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.watches.is_empty() {
            // Unregistered meanwhile, by `remove`, which waits for this.
            return;
        }
        let following = match what {
            For::Low => For::High,
            For::High => For::Low,
        };
        let made = register(std::ptr::from_ref(shared), &state, following);
        let ran = match made {
            Ok(wait) => state.wait.replace(wait),
            Err(error) => {
                eprintln!(
                    "the guest's low memory killer is not told of the host's memory any more: \
                     {error}"
                );
                state.wait.take()
            }
        };
        let watches = if what == For::Low {
            state.watches.clone()
        } else {
            Vec::new()
        };
        (ran, watches)
    };
    if let Some(ran) = ran {
        unregister(ran, false);
    }
    for watch in watches {
        (shared.fired)(watch);
    }
}

unsafe extern "system" fn ran_low(context: *mut c_void, _: bool) {
    // SAFETY: registered with this context by `register`.
    unsafe { next(context, For::Low) }
}

unsafe extern "system" fn plentiful(context: *mut c_void, _: bool) {
    // SAFETY: registered with this context by `register`.
    unsafe { next(context, For::High) }
}
