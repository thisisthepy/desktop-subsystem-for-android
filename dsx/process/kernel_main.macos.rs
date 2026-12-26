//! What the kernel's process does macOS's way: the devices' names, the container it was started
//! in, and the signal that asks for the guest's memory.
//!
//! `--guest-name` is what the log calls the guest, `--product-name` the name the camera's and the
//! microphone's prompts show, and `--app-audio` the Unix socket of the host's service that says
//! which app each output of the guest's sound plays. `--listening-ports` is the Unix socket of the
//! service that is told where the guest's programs listen for connections.
//!
//! Whoever measures the guest's memory sends this process `SIGUSR1`.

use crate::contain::Container;
use crate::devices::Names;
use std::ffi::OsString;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::path::Path;

/// The options that name what the devices show.
pub const NAME_OPTIONS: &[&str] = &[
    "--guest-name",
    "--product-name",
    "--app-audio",
    "--listening-ports",
    "--kernel-memory",
];

/// How the usage line writes them.
pub const NAME_USAGE: &str = "[--guest-name <name>] [--product-name <name>] \
                              [--app-audio <socket>] [--listening-ports <socket>] \
                              [--kernel-memory <socket>]";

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
        std::process::exit(crate::exit_code::NOT_RUN.into());
    }
}

/// What connects to the host's service at a place, in the protocol's frames.
pub fn service_connector(_names: &Names) -> crate::devices::ConnectService {
    std::sync::Arc::new(crate::devices::connect_service)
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
        "--listening-ports" => names.listening_ports = Some(value),
        "--kernel-memory" => names.kernel_memory = Some(value),
        _ => names.app_audio = Some(value),
    }
    Some(())
}

/// What the kernel's process is told of the ends of guest processes from outside: nothing.
pub fn hear_of_ends(
    _by: Option<&str>,
    _guests: &'static crate::guests::Guests,
) -> Result<(), String> {
    Err("this host tells nobody before a program ends another".into())
}

/// Nothing says of them, and nothing has to be found out.
pub fn find_whether_ends_are_told(_names: &mut Names, _program: &Path) {}

/// It cannot.
pub fn hears_ends(_names: &Names) -> bool {
    false
}

/// Nobody says of them.
pub fn told_of_ends(_names: &Names) -> Option<String> {
    None
}

/// Nobody says which programs the guest's processes run from: all run from the one.
pub fn guest_programs(_names: &Names) -> Option<&str> {
    None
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
    if let Some(place) = &names.listening_ports {
        given.extend(["--listening-ports".to_owned(), place.clone()]);
    }
    if let Some(place) = &names.kernel_memory {
        given.extend(["--kernel-memory".to_owned(), place.clone()]);
    }
    given
}

/// Whether programs in the container see files of its own: they see the host's, and are kept from
/// the user's.
pub const OWN_FILES: bool = false;

/// The container has no folder of its own for the kernel's memory.
pub const KERNEL_MEMORY: Option<&str> = None;

/// Nothing the devices read is outside the container.
pub fn read_by_devices(_names: &Names) -> Option<&Path> {
    None
}

/// Runs `run`: nothing outside the container answers for it.
pub fn while_inside(
    _container: &Container,
    _localhost: bool,
    _ends: Option<&Path>,
    run: impl FnOnce() -> std::io::Result<u32>,
) -> std::io::Result<u32> {
    run()
}

/// Lets the container's programs connect to the host's programs at `places`.
pub fn let_connect(container: &Container, places: &[&str]) -> std::io::Result<()> {
    (places.iter()).try_for_each(|place| container.admit_connecting(Path::new(place)))
}

/// This process keeps the guest from the host's own services while it runs in a container: the host's
/// sandbox cannot name its addresses.
pub fn keeps() -> Option<dsx_kernel::guard::Keeps> {
    crate::contain::contained().then_some(dsx_kernel::guard::Keeps::Everything(
        dsx_kernel::networks::own_addresses,
    ))
}

/// This process makes the listeners at localhost: the host has its programs reach the container's.
pub fn opens() -> std::sync::Arc<dyn dsx_kernel::localhost::Opens> {
    std::sync::Arc::new(dsx_kernel::localhost::Own)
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
