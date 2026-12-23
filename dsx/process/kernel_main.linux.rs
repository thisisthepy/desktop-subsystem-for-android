//! What the kernel's process does Linux's way: the devices' names, and the signal that asks for
//! the guest's memory.
//!
//! `--guest-name` is what the log and the camera's prompts call the guest, `--product-name` the
//! name the camera portal shows, `--sound-name` the name the guest's sound has in the desktop's
//! mixer, and `--sound-identity` the desktop entry id the mixer and the portals know this program
//! by. Each app's sound plays as that app there, under the desktop entry `--app-prefix` and its
//! package name: `--app-audio` is the Unix socket of the host's service that says which app each
//! output plays and takes the volumes the user sets, and `--app-programs` the icon theme folder
//! the apps' icons are in. `--sensor-buffers` is the Unix socket of the host's service that lends
//! the sensors' IIO buffers.
//!
//! Whoever measures the guest's memory sends this process `SIGUSR1`.

use crate::contain::Container;
use crate::devices::Names;
use dsx_kernel::links::Program;
use std::ffi::OsString;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::path::Path;

/// The options that name what the devices show.
pub const NAME_OPTIONS: &[&str] = &[
    "--guest-name",
    "--product-name",
    "--sound-name",
    "--sound-identity",
    "--app-prefix",
    "--app-audio",
    "--app-programs",
    "--sensor-buffers",
];

/// How the usage line writes them.
pub const NAME_USAGE: &str = "[--guest-name <name>] [--product-name <name>] \
                              [--sound-name <name>] [--sound-identity <id>] \
                              [--app-prefix <id>] [--app-audio <socket>] \
                              [--app-programs <folder>] [--sensor-buffers <socket>]";

/// The signal that asks for the guest's memory.
const ASKED: libc::c_int = libc::SIGUSR1;

/// No child of this program answers anything.
pub fn child_answer(_given: &[OsString]) -> Option<String> {
    None
}

/// Keeps the signal that asks for the memory from every thread: it is read from a descriptor
/// ([`tell_memory_when_asked`]), and each thread made after this keeps it blocked too.
pub fn prepare() {
    // SAFETY: the set is this frame's, and only this thread's mask changes.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, ASKED);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}

/// The names before any option.
pub fn names() -> Names {
    Names::default()
}

/// Takes `value` for the name `option` sets. `None` when it is no such value.
pub fn name_option(names: &mut Names, option: &str, value: OsString) -> Option<()> {
    match option {
        "--app-programs" => {
            names.app_programs = Some(std::path::absolute(value).ok()?);
            return Some(());
        }
        "--sensor-buffers" => {
            names.sensor_buffers = Some(std::path::absolute(value).ok()?);
            return Some(());
        }
        _ => {}
    }
    let value = value.into_string().ok().filter(|value| !value.is_empty())?;
    match option {
        "--guest-name" => names.guest = value,
        "--product-name" => names.product = value,
        "--sound-name" => names.sound = value,
        "--sound-identity" => names.sound_identity = value,
        "--app-prefix" => names.app_prefix = value,
        _ => names.app_audio = Some(value),
    }
    Some(())
}

/// The options that give the same names to the run in the container.
pub fn name_arguments(names: &Names) -> Vec<String> {
    let mut given = Vec::new();
    for (option, name) in [
        ("--guest-name", &names.guest),
        ("--product-name", &names.product),
        ("--sound-name", &names.sound),
        ("--sound-identity", &names.sound_identity),
        ("--app-prefix", &names.app_prefix),
    ] {
        given.extend([option.to_owned(), name.clone()]);
    }
    if let Some(place) = &names.app_audio {
        given.extend(["--app-audio".to_owned(), place.clone()]);
    }
    for (option, path) in [
        ("--app-programs", &names.app_programs),
        ("--sensor-buffers", &names.sensor_buffers),
    ] {
        if let Some(path) = path {
            given.extend([option.to_owned(), path.to_string_lossy().into_owned()]);
        }
    }
    given
}

/// The folder the devices read in the container: the apps' icons. The services' sockets are
/// the container's own to show ([`Container`]).
pub fn read_by_devices(names: &Names) -> Option<&Path> {
    names.app_programs.as_deref()
}

/// Runs `run`: nothing outside the container answers for it.
pub fn while_inside(
    _container: &Container,
    run: impl FnOnce() -> std::io::Result<u32>,
) -> std::io::Result<u32> {
    run()
}

/// Linux counts each page that processes share once itself (a process's proportional set
/// size), so no one asks where shared memory is shown, and there is no place to answer.
pub fn memory_views_place(_names: &Names) -> Option<String> {
    None
}

/// As on Windows: nothing to answer, as [`memory_views_place`] says.
pub fn answer_memory_views(
    _place: Option<String>,
    _build: String,
    _views: Box<dyn Fn() -> dsx_protocol::host_api::types::MemoryViews + Send>,
) {
}

/// The container needs no word of the host's programs its own connect to.
pub fn let_connect(
    _container: &Container,
    _links: &[Program],
    _app_audio: Option<&str>,
) -> std::io::Result<()> {
    Ok(())
}

/// The container has the host itself keep the guest from the host's own services.
pub fn own_addresses() -> Option<dsx_kernel::guard::Ask> {
    None
}

/// Calls `tell` whenever this process is sent `SIGUSR1`. The signal is read from a descriptor by
/// the loop that carries the guest's connections: no thread waits for it alone.
pub fn tell_memory_when_asked(tell: Box<dyn Fn() + Send>) {
    // SAFETY: the set is this frame's; the call makes a descriptor of this process's, or fails.
    let fd = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, ASKED);
        libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK)
    };
    if fd < 0 {
        eprintln!(
            "the memory of the guest cannot be asked for: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    // SAFETY: made just now, and this function's own.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let heard = dsx_kernel::links::hear(fd, move |fd: RawFd| {
        // SAFETY: a zeroed record is valid, and the read writes no more than its size.
        let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info);
        // SAFETY: as above; the descriptor waits for nothing.
        while unsafe { libc::read(fd, std::ptr::from_mut(&mut info).cast(), size) } == size as isize
        {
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
