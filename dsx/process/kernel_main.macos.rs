//! What the kernel's process does macOS's way: the devices' names, the container it was started
//! in, and the signal that asks for the guest's memory.
//!
//! `--guest-name` is what the log calls the guest, `--product-name` the name the camera's and the
//! microphone's prompts show, and `--app-audio` the Unix socket of the host's service that says
//! which app each output of the guest's sound plays.
//!
//! Whoever measures the guest's memory sends this process `SIGUSR1`.

use crate::contain::Container;
use crate::devices::Names;
use dsx_kernel::links::Program;
use std::ffi::OsString;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::path::Path;

/// The options that name what the devices show.
pub const NAME_OPTIONS: &[&str] = &["--guest-name", "--product-name", "--app-audio"];

/// How the usage line writes them.
pub const NAME_USAGE: &str = "[--guest-name <name>] [--product-name <name>] [--app-audio <socket>]";

/// The signal that asks for the guest's memory.
const ASKED: libc::c_int = libc::SIGUSR1;

/// No child of this program answers anything.
pub fn child_answer(_given: &[OsString]) -> Option<String> {
    None
}

/// Has the signal that asks for the memory do nothing of itself: it is heard from a queue
/// ([`tell_memory_when_asked`]). A run started in a container ends with the run that started it.
pub fn prepare() {
    // SAFETY: a plain change of what the signal does, before any thread.
    unsafe { libc::signal(ASKED, libc::SIG_IGN) };
    if let Err(why) = crate::contain::follow_starter() {
        eprintln!("this run does not end with the one that started it: {why}");
        std::process::exit(2);
    }
}

/// The names before any option.
pub fn names() -> Names {
    Names::default()
}

/// Takes `value` for the name `option` sets. `None` when it is no such value.
pub fn name_option(names: &mut Names, option: &str, value: OsString) -> Option<()> {
    let value = value.into_string().ok().filter(|value| !value.is_empty())?;
    match option {
        "--guest-name" => names.guest = value,
        "--product-name" => names.product = value,
        _ => names.app_audio = Some(value),
    }
    Some(())
}

/// The options that give the same names to the run in the container.
pub fn name_arguments(names: &Names) -> Vec<String> {
    let mut given = vec![
        "--guest-name".to_owned(),
        names.guest.clone(),
        "--product-name".to_owned(),
        names.product.clone(),
    ];
    if let Some(place) = &names.app_audio {
        given.extend(["--app-audio".to_owned(), place.clone()]);
    }
    given
}

/// Nothing the devices read is outside the container.
pub fn read_by_devices(_names: &Names) -> Option<&Path> {
    None
}

/// Runs `run`: nothing outside the container answers for it.
pub fn while_inside(
    _container: &Container,
    run: impl FnOnce() -> std::io::Result<u32>,
) -> std::io::Result<u32> {
    run()
}

/// On macOS the service counts each process by its physical footprint and asks no one where
/// shared memory is shown, so there is no place to answer.
pub fn memory_views_place(_names: &Names) -> Option<String> {
    None
}

/// Nothing to answer, as [`memory_views_place`] says.
pub fn answer_memory_views(
    _place: Option<String>,
    _build: String,
    _views: Box<dyn Fn() -> dsx_protocol::host_api::types::MemoryViews + Send>,
) {
}

/// Lets the container's programs connect to the host's programs at `links`, and to the one that
/// says which app each output plays.
pub fn let_connect(
    container: &Container,
    links: &[Program],
    app_audio: Option<&str>,
) -> std::io::Result<()> {
    (links.iter().map(|link| link.place.as_str()))
        .chain(app_audio)
        .try_for_each(|place| container.admit_connecting(Path::new(place)))
}

/// How the host is asked for its own addresses, whose services this process keeps the guest from
/// while it runs in a container: the host's sandbox cannot name them.
pub fn own_addresses() -> Option<dsx_kernel::guard::Ask> {
    crate::contain::contained().then_some(dsx_kernel::networks::own_addresses)
}

/// Calls `tell` whenever this process is sent `SIGUSR1`. The signal is heard on a queue of its
/// own (`EVFILT_SIGNAL`), which the loop that carries the guest's connections waits on with the
/// rest: no thread waits for it alone.
pub fn tell_memory_when_asked(tell: Box<dyn Fn() + Send>) {
    // SAFETY: plain calls; the queue is this function's own.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        eprintln!(
            "the memory of the guest cannot be asked for: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    // SAFETY: made just now, and this function's own.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    // SAFETY: zeros are an empty event, filled below.
    let mut watch: libc::kevent = unsafe { std::mem::zeroed() };
    watch.ident = ASKED as usize;
    watch.filter = libc::EVFILT_SIGNAL;
    watch.flags = libc::EV_ADD;
    // SAFETY: one event in, none out.
    let added = unsafe {
        libc::kevent(
            std::os::fd::AsRawFd::as_raw_fd(&queue),
            &watch,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if added < 0 {
        eprintln!(
            "the memory of the guest cannot be asked for: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let heard = dsx_kernel::links::hear(queue, move |queue: RawFd| {
        let now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        loop {
            // SAFETY: zeros are an empty event, which the call fills.
            let mut came: libc::kevent = unsafe { std::mem::zeroed() };
            // SAFETY: room for one event; the queue is read without waiting.
            if unsafe { libc::kevent(queue, std::ptr::null(), 0, &mut came, 1, &now) } != 1 {
                break;
            }
            tell();
        }
        true
    });
    match heard {
        // It is heard for as long as the process lasts.
        Ok(hearing) => std::mem::forget(hearing),
        Err(why) => eprintln!("the memory of the guest cannot be asked for: {why}"),
    }
}
