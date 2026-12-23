//! How the kernel's process starts a guest process and reaches it.
//!
//! What is the same on every host is here: the process's control channel ([`Control`]), and how
//! a thread is asked for a socket ([`ask_socket`]). How a host starts the
//! process and hands it what it shares with the kernel's process is in that host's file: on
//! Windows, `kernel.mingw.rs`, with `Guest`; on Linux, `kernel.linux.rs`.
//!
//! This file names no host's interface and is built wherever a guest thread's channel is; the
//! host's files where guest processes run now: in compartments on Windows, on x86_64 and ARM64,
//! and as the host processes themselves on Linux, on x86_64.

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "kernel.mingw.rs"]
mod host;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "kernel.linux.rs"]
mod host;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "kernel.macos.rs"]
mod host;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub use host::*;

use dsx_syscall::channel::Socket;
use dsx_syscall::{Channel, Reply, Request};
use std::io::Result;
use std::sync::{Arc, Mutex, MutexGuard};

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(|held| held.into_inner())
}

/// A guest process's control channel: one thread of the process waits on it, apart from the
/// guest's threads. It starts a thread, applies the queued changes, or starts what answers
/// names, when the kernel's side asks. One caller at a time.
///
/// The process is asked here and not on a channel of one of its threads: those belong to
/// whoever runs that thread, and with more than one processor another one may be running it
/// right now. The control's thread says [`Request::Spawned`] whenever it waits.
pub struct Control(Mutex<Arc<Channel>>);

impl Control {
    /// The control on `channel`.
    pub fn new(channel: Arc<Channel>) -> Self {
        Self(Mutex::new(channel))
    }

    /// Waits for the control's thread to say it waits, and gives it `reply`. `false` when the
    /// process is gone.
    pub fn ask(&self, reply: Reply) -> bool {
        let control = locked(&self.0);
        if control.next() != Some(Request::Spawned) {
            return false;
        }
        control.reply(reply);
        true
    }

    /// Has the process apply what is queued for it and returns when it did: the changes then
    /// hold for all its threads, also for those whose code runs, which go on running. `false`
    /// when the process is gone, and with it whatever its threads had.
    pub fn settle(&self) -> bool {
        let control = locked(&self.0);
        if control.next() != Some(Request::Spawned) {
            return false;
        }
        control.reply(Reply::Apply);
        if control.next() != Some(Request::Applied) {
            return false;
        }
        control.reply(Reply::Resume);
        true
    }

    /// [`Control::settle`] that calls `note` with where the control's thread is, each time a
    /// step of it waits longer than `long`.
    #[cfg(feature = "settle-dump")]
    pub fn settle_noting(&self, long: std::time::Duration, note: &dyn Fn(&str)) -> bool {
        let control = locked(&self.0);
        let late = |step: &'static str| {
            let control = &control;
            move || {
                note(&format!(
                    "{step}; the control channel is {}",
                    control.stage()
                ))
            }
        };
        let waits = late("waiting for the control thread to wait");
        if control.next_or_after(long, &waits) != Some(Request::Spawned) {
            return false;
        }
        control.reply(Reply::Apply);
        let applies = late("asked it to apply");
        if control.next_or_after(long, &applies) != Some(Request::Applied) {
            return false;
        }
        control.reply(Reply::Resume);
        true
    }

    /// Has the process let go of the pages of the host's at `at`, of a thread that ended, and
    /// returns once its host thread is gone from them ([`Reply::Release`]). `false` when the
    /// process is gone, and with it the thread.
    pub fn release(&self, at: u64) -> bool {
        let control = locked(&self.0);
        if control.next() != Some(Request::Spawned) {
            return false;
        }
        control.reply(Reply::Release(at));
        if control.next() != Some(Request::Applied) {
            return false;
        }
        control.reply(Reply::Resume);
        true
    }
}

/// Asks for a socket of the process's on `channel`, whose thread waits for the kernel's answer,
/// and returns the process's own handle of it, which it closes when it has its next reply. The
/// thread waits again then.
pub fn ask_socket(channel: &Channel, kind: Socket) -> Result<usize> {
    channel.reply(Reply::Socket(kind));
    match channel.next() {
        Some(Request::Socket(Ok(socket))) => Ok(socket),
        Some(Request::Socket(Err(error))) => Err(std::io::Error::from_raw_os_error(error)),
        _ => Err(std::io::ErrorKind::BrokenPipe.into()),
    }
}
