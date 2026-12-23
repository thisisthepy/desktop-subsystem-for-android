//! A tie on macOS. The host has no job that ends a process with another, so each side does its
//! part: the kernel's process ends the guest process when it lets go of it, and the guest process
//! ends itself when the host tells it that the kernel's process, its parent, exited
//! (`EVFILT_PROC` with `NOTE_EXIT`), however that happened.

use std::io::{Error, Result};
use std::process::Child;

pub(crate) struct Tie(libc::pid_t);

impl Tie {
    pub(crate) fn of(child: &Child) -> Result<Self> {
        Ok(Self(child.id() as libc::pid_t))
    }
}

impl Drop for Tie {
    fn drop(&mut self) {
        // SAFETY: plain values. The process is the kernel's child and not waited for while the
        // tie lives, so its id is no other process's.
        unsafe { libc::kill(self.0, libc::SIGKILL) };
    }
}

/// Ends this process when its parent exits, from a thread that only waits for the host's word.
pub(crate) fn follow_parent() -> Result<()> {
    // SAFETY: plain calls; the queue is this function's thread's alone.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: a plain query.
    let parent = unsafe { libc::getppid() };
    // SAFETY: zeros are an empty event, filled below.
    let mut watch: libc::kevent = unsafe { std::mem::zeroed() };
    watch.ident = parent as usize;
    watch.filter = libc::EVFILT_PROC;
    watch.flags = libc::EV_ADD | libc::EV_ONESHOT;
    watch.fflags = libc::NOTE_EXIT;
    // SAFETY: one event in, none out.
    let added =
        unsafe { libc::kevent(queue, &watch, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    // The parent may have exited already: then the host knows no such process, or it is the
    // host's first process that this one belongs to now.
    // SAFETY: a plain query.
    if added < 0 || unsafe { libc::getppid() } != parent {
        std::process::exit(crate::guest::FAILED);
    }
    std::thread::Builder::new()
        .name("kernel watch".into())
        .stack_size(64 << 10)
        .spawn(move || loop {
            // SAFETY: zeros are an empty event, which the call fills.
            let mut came: libc::kevent = unsafe { std::mem::zeroed() };
            // SAFETY: room for one event, and no time limit.
            let got =
                unsafe { libc::kevent(queue, std::ptr::null(), 0, &mut came, 1, std::ptr::null()) };
            if got > 0 {
                std::process::exit(crate::guest::FAILED);
            }
        })?;
    Ok(())
}
