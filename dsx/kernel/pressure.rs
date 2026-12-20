//! The host's memory, as the guest's memory figures and its memory pressure.
//!
//! Every guest process is a host process, and its memory is the host's own: the guest's kernel
//! holds none of it. What the guest's programs are told of memory (`/proc/meminfo`, `sysinfo`,
//! `/proc/pressure/memory`, which the guest's low memory killer reads and waits on) is therefore
//! what the host says of the memory the kernel's process and the guest processes use together:
//! how much there is, how much is free and how much a program could have, and how long programs
//! stall for want of it. Nothing is reserved or limited for the guest by this: the figures are
//! the host's, and a limit in them is one the host's user set.
//!
//! The host tells of pressure by an event: a watch asks to be told when programs stalled for so
//! long within a window, and the host wakes its waiter then. Nothing is read on a timer.
//!
//! How the host is asked is its own (`pressure.linux.rs`, `pressure.mingw.rs`).

use std::io;
use std::sync::Mutex;

/// The environment variable that gives the kernel's process the descriptor of a socket over
/// which the program that started its container opens pressure files for it, where it did. A
/// file opened there may be given a window of any length; one the kernel's process opens itself
/// only a window of whole seconds by two, as Linux lets a program without privilege.
pub const OPENER: &str = "DSX_PRESSURE_OPENER";
/// What the opener is asked for, as one byte: the pressure file of the container's own group.
pub const OPEN_GROUP: u8 = 0;
/// The host's pressure file of all its programs.
pub const OPEN_HOST: u8 = 1;
/// Not a file: whether the other end of the connected Unix socket that comes with the byte is
/// the host's own service (root). The opener is outside the container's user namespace, where
/// Linux shows every user as who it is; inside, root and every other user the namespace does
/// not map show as one. It answers 0 for the service, and an error number for anyone else.
pub const CHECK_SERVICE: u8 = 2;

#[cfg(target_os = "linux")]
#[path = "pressure.linux.rs"]
mod host;
#[cfg(target_os = "linux")]
pub(crate) use host::service_at;
#[cfg(windows)]
#[path = "pressure.mingw.rs"]
mod host;
#[cfg(not(any(target_os = "linux", windows)))]
mod host {
    //! This host tells no figures of its own yet: the kernel's own stand.
    use super::{Figures, Stall};
    use std::io;

    pub(super) fn figures() -> Option<Figures> {
        None
    }

    pub(super) fn stalls() -> Option<String> {
        None
    }

    pub(super) struct Watches;

    impl Watches {
        pub(super) fn new(_: Box<dyn Fn(u64) + Send + Sync>) -> Self {
            Self
        }

        pub(super) fn add(&self, _: u64, _: Stall) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }

        pub(super) fn remove(&self, _: u64) {}
    }
}

/// The memory, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Figures {
    /// All there is: the host's, or less where the host's user set a limit.
    pub total: u64,
    /// What nothing uses.
    pub free: u64,
    /// What a program could have without the host swapping, the host's cache given back
    /// included.
    pub available: u64,
    /// What the kernel's process and the guest processes use together.
    pub used: u64,
}

/// What a watch waits for: programs stalled for `stall` microseconds of every `window`, some of
/// them (`full` false) or all at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stall {
    pub full: bool,
    pub stall: u64,
    pub window: u64,
}

impl Stall {
    /// A trigger as `/proc/pressure/memory` takes it: `some 150000 1000000`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut words = text.trim_end_matches(['\0', '\n']).split_ascii_whitespace();
        let full = match words.next()? {
            "some" => false,
            "full" => true,
            _ => return None,
        };
        let stall = words.next()?.parse().ok()?;
        let window = words.next()?.parse().ok()?;
        if words.next().is_some() || stall == 0 || stall > window {
            return None;
        }
        Some(Self {
            full,
            stall,
            window,
        })
    }

    /// The trigger as the host's pressure file takes it, ending in the zero byte it reads up to.
    pub fn text(self) -> String {
        let kind = if self.full { "full" } else { "some" };
        format!("{kind} {} {}\0", self.stall, self.window)
    }

    /// The same share of the window over the shortest window at least as long that a program
    /// without privilege may watch: Linux lets such a program watch only whole multiples of two
    /// seconds.
    pub fn unprivileged(self) -> Self {
        const STEP: u64 = 2_000_000;
        let window = self.window.div_ceil(STEP).max(1) * STEP;
        let stall = (u128::from(self.stall) * u128::from(window) / u128::from(self.window)) as u64;
        Self {
            stall: stall.clamp(1, window),
            window,
            ..self
        }
    }
}

/// The memory figures, or none where the host does not tell them.
pub fn figures() -> Option<Figures> {
    host::figures()
}

/// How long programs stalled for memory, as `/proc/pressure/memory` says it.
pub fn stalls() -> Option<String> {
    host::stalls()
}

/// The watches of the guest's programs, and which of them fired since the kernel last asked.
pub struct Pressure {
    watches: host::Watches,
    fired: std::sync::Arc<Mutex<Vec<u64>>>,
    next: Mutex<u64>,
}

impl Pressure {
    /// The watches; `fired` is called, from the host's waiter, when one fires.
    pub fn new(fired: impl Fn() + Send + Sync + 'static) -> Self {
        let list = std::sync::Arc::new(Mutex::new(Vec::new()));
        let watches = host::Watches::new({
            let list = std::sync::Arc::clone(&list);
            Box::new(move |watch| {
                let mut list = list.lock().unwrap_or_else(|held| held.into_inner());
                let first = list.is_empty();
                if !list.contains(&watch) {
                    list.push(watch);
                }
                drop(list);
                if first {
                    fired();
                }
            })
        });
        Self {
            watches,
            fired: list,
            next: Mutex::new(1),
        }
    }

    /// A new watch for `stall`, by its number.
    pub fn watch(&self, stall: Stall) -> io::Result<u64> {
        let watch = {
            let mut next = self.next.lock().unwrap_or_else(|held| held.into_inner());
            let watch = *next;
            *next += 1;
            watch
        };
        self.watches.add(watch, stall)?;
        Ok(watch)
    }

    /// The watch `watch` is no longer wanted.
    pub fn unwatch(&self, watch: u64) {
        self.watches.remove(watch);
        self.fired
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .retain(|fired| *fired != watch);
    }

    /// Writes the watches that fired since the last call into `into`, oldest first. How many;
    /// as many as fit leave the list, the rest stay for the next call.
    pub fn news(&self, into: &mut [u64]) -> usize {
        let mut fired = self.fired.lock().unwrap_or_else(|held| held.into_inner());
        let count = fired.len().min(into.len());
        for (place, watch) in into.iter_mut().zip(fired.drain(..count)) {
            *place = watch;
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr49_a_trigger_of_the_low_memory_killer_is_read_as_proc_pressure_takes_it() {
        assert_eq!(
            Stall::parse("some 70000 1000000\0"),
            Some(Stall {
                full: false,
                stall: 70_000,
                window: 1_000_000
            })
        );
        assert_eq!(
            Stall::parse("full 700000 1000000\n").map(|s| s.full),
            Some(true)
        );
        for wrong in [
            "",
            "some",
            "some 1",
            "half 1 2",
            "some 3 2",
            "some 0 2",
            "some 1 2 3",
        ] {
            assert_eq!(Stall::parse(wrong), None, "{wrong}");
        }
        assert_eq!(
            Stall::parse("some 70000 1000000").unwrap().text(),
            "some 70000 1000000\0"
        );
    }

    #[test]
    fn fr49_a_trigger_keeps_its_share_where_the_host_wants_longer_windows() {
        let asked = Stall::parse("some 70000 1000000").unwrap();
        let given = asked.unprivileged();
        assert_eq!(given.window, 2_000_000);
        assert_eq!(given.stall, 140_000);
        let long = Stall::parse("full 500000 3000000").unwrap().unprivileged();
        assert_eq!((long.stall, long.window), (666_666, 4_000_000));
    }

    #[test]
    fn fr49_each_fired_watch_is_told_once() {
        let pressure = Pressure::new(|| {});
        pressure.fired.lock().unwrap().extend([3, 4, 5]);
        let mut into = [0; 2];
        assert_eq!(pressure.news(&mut into), 2);
        assert_eq!(into, [3, 4]);
        pressure.unwatch(5);
        assert_eq!(pressure.news(&mut into), 0);
    }
}
