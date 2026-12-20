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
//! A Linux host counts the stall itself (its own `/proc/pressure/memory`). Windows and macOS do
//! not, but each says by an event when its memory starts to run short and when it is plentiful
//! again (Windows' memory resource notifications, macOS's memory pressure source). The time
//! between those two events is the time the guest's programs stall for memory, so the stall is
//! counted from the events' times ([`Tracker`]): `/proc/pressure/memory` reads the share of the
//! last 10, 60 and 300 seconds spent so and the total, and a watch fires at the moment its stall
//! within its window reaches what it asked for. That moment follows from the event that began
//! the stall, so it is computed once and the host wakes the watch then with a one-shot timer,
//! armed only while memory is short; no figure is read again to find it.
//!
//! How the host is asked is its own (`pressure.linux.rs`, `pressure.mingw.rs`,
//! `pressure.macos.rs`).

use std::collections::VecDeque;
use std::io;
use std::sync::Mutex;
use std::time::{Duration, Instant};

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
#[cfg(target_os = "macos")]
#[path = "pressure.macos.rs"]
mod host;
#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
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

/// How short of memory the host says it is, as its last event said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) enum Level {
    /// Memory is plentiful: nothing stalls.
    Plenty,
    /// Memory runs short: some programs stall. Windows says no such middle level.
    #[cfg_attr(windows, allow(dead_code))]
    Some,
    /// Memory is critically short: every program that runs stalls.
    Full,
}

/// The longest average `/proc/pressure/memory` reads, and so the history kept for it.
const LONGEST_AVERAGE: Duration = Duration::from_secs(300);
/// The longest window Linux lets a trigger have, kept beside the averages' history.
const LONGEST_WINDOW: Duration = Duration::from_secs(10);

/// The stretches of time programs stalled, from the events that began and ended each.
#[derive(Debug)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
struct StallClock {
    /// Ended stretches, oldest first, as far back as the averages and windows look.
    done: VecDeque<(Instant, Instant)>,
    /// The stretch going on now.
    open: Option<Instant>,
    /// All ended stretches together, those left out of `done` included.
    total: Duration,
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
impl StallClock {
    const fn new() -> Self {
        Self {
            done: VecDeque::new(),
            open: None,
            total: Duration::ZERO,
        }
    }

    fn begin(&mut self, now: Instant) {
        self.open.get_or_insert(now);
    }

    fn end(&mut self, now: Instant) {
        if let Some(start) = self.open.take() {
            let end = now.max(start);
            self.done.push_back((start, end));
            self.total += end - start;
        }
        while let Some(&(_, end)) = self.done.front() {
            match now.checked_sub(LONGEST_AVERAGE + LONGEST_WINDOW) {
                Some(oldest) if end < oldest => self.done.pop_front(),
                _ => break,
            };
        }
    }

    /// How long programs stalled between `from` and `to`.
    fn stalled(&self, from: Instant, to: Instant) -> Duration {
        let open = self.open.map(|start| (start, to.max(start)));
        self.done
            .iter()
            .chain(open.iter())
            .map(|&(start, end)| end.min(to).saturating_duration_since(start.max(from)))
            .sum()
    }

    /// How long programs stalled in the `window` up to `at`, counting nothing before `floor`.
    fn in_window(&self, floor: Instant, window: Duration, at: Instant) -> Duration {
        let low = at.checked_sub(window).map_or(floor, |low| low.max(floor));
        self.stalled(low, at)
    }

    /// The first moment from `earliest` at which programs have stalled for `need` within the
    /// `window` before it, counting nothing before `floor`. None while nothing stalls: then the
    /// stall in a window can only shrink.
    ///
    /// While a stretch goes on, the stall in the window grows with time, less what leaves the
    /// window's far end; that changes only where the far end passes the start or the end of a
    /// stretch, or `floor`. So it is a line between those points, and the moment is found on the
    /// first line that reaches `need`.
    fn reaches(
        &self,
        floor: Instant,
        window: Duration,
        need: Duration,
        earliest: Instant,
    ) -> Option<Instant> {
        let start = self.open?;
        let mut at = earliest;
        let mut had = self.in_window(floor, window, at);
        if had >= need {
            return Some(at);
        }
        // Past the last of these, the window lies inside the stretch going on and holds a whole
        // window of stall, which is at least `need`.
        let last = start.max(floor).max(at) + window;
        // The window's near end passing a stretch's start or end, and its far end passing them.
        let mut points: Vec<Instant> = (self.done.iter())
            .flat_map(|&(begin, end)| [begin, end])
            .chain([start, floor])
            .flat_map(|point| [point, point + window])
            .filter(|point| *point > at && *point < last)
            .chain([last])
            .collect();
        points.sort();
        points.dedup();
        for point in points {
            let has = self.in_window(floor, window, point);
            if has >= need {
                let rise = (has - had).as_nanos().max(1);
                let span = (point - at).as_nanos();
                let more = (need - had).as_nanos() * span / rise;
                return Some(at + Duration::from_nanos(more.min(u128::from(u64::MAX)) as u64));
            }
            at = point;
            had = has;
        }
        Some(last)
    }

    /// The share of the `span` before `now` that programs stalled, in hundredths of a percent.
    fn share(&self, now: Instant, span: Duration) -> u64 {
        // Shortly after the host started, `now` less `span` may be no instant: all then counts.
        let oldest = (self.done.front().map(|&(start, _)| start))
            .or(self.open)
            .unwrap_or(now);
        let from = now.checked_sub(span).unwrap_or(oldest).min(now);
        let stalled = self.stalled(from, now).as_micros();
        (stalled * 10_000 / span.as_micros().max(1)) as u64
    }

    /// The line of `/proc/pressure/memory` for this clock, as Linux writes it.
    fn line(&self, kind: &str, now: Instant) -> String {
        let percent = |hundredths: u64| format!("{}.{:02}", hundredths / 100, hundredths % 100);
        let total = self.total
            + self
                .open
                .map_or(Duration::ZERO, |start| now - start.min(now));
        format!(
            "{kind} avg10={} avg60={} avg300={} total={}\n",
            percent(self.share(now, Duration::from_secs(10))),
            percent(self.share(now, Duration::from_secs(60))),
            percent(self.share(now, LONGEST_AVERAGE)),
            total.as_micros()
        )
    }
}

/// A watch of a guest's program, as the tracker keeps it.
#[derive(Debug)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
struct Watched {
    id: u64,
    stall: Stall,
    /// Stall before the watch was made does not count, as in Linux.
    since: Instant,
    /// When it last fired: it fires at most once a window, and counts only stall after that.
    fired: Option<Instant>,
}

/// The stall a host without stall figures of its own has, counted from its events, and the
/// watches on it. The host's adapter tells it each event ([`Tracker::level`]), asks which
/// watches are due whenever it wakes ([`Tracker::due`]), and arms a one-shot timer for
/// [`Tracker::next`].
#[derive(Debug)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) struct Tracker {
    some: StallClock,
    full: StallClock,
    watches: Vec<Watched>,
    /// Whether an event has been heard: until then the host's figures are unknown.
    heard: bool,
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
impl Tracker {
    pub(crate) const fn new() -> Self {
        Self {
            some: StallClock::new(),
            full: StallClock::new(),
            watches: Vec::new(),
            heard: false,
        }
    }

    /// The host said its memory is at `level` from `now` on.
    pub(crate) fn level(&mut self, level: Level, now: Instant) {
        self.heard = true;
        match level {
            Level::Plenty => {
                self.some.end(now);
                self.full.end(now);
            }
            Level::Some => {
                self.some.begin(now);
                self.full.end(now);
            }
            Level::Full => {
                self.some.begin(now);
                self.full.begin(now);
            }
        }
    }

    /// The adapter listens to the host's events from `now` on, which start as plentiful.
    pub(crate) fn listening(&mut self, now: Instant) {
        if !self.heard {
            self.level(Level::Plenty, now);
        }
    }

    pub(crate) fn add(&mut self, id: u64, stall: Stall, now: Instant) {
        self.watches.push(Watched {
            id,
            stall,
            since: now,
            fired: None,
        });
    }

    pub(crate) fn remove(&mut self, id: u64) {
        self.watches.retain(|watched| watched.id != id);
    }

    /// When `watched` fires next, if stall goes on as it does now.
    fn when(&self, watched: &Watched) -> Option<Instant> {
        let clock = if watched.stall.full {
            &self.full
        } else {
            &self.some
        };
        let window = Duration::from_micros(watched.stall.window);
        let need = Duration::from_micros(watched.stall.stall);
        let floor = watched.fired.unwrap_or(watched.since).max(watched.since);
        let earliest = watched.fired.map_or(floor, |fired| fired + window);
        clock.reaches(floor, window, need, earliest)
    }

    /// The watches whose stall has reached what they asked for by `now`: each is marked as
    /// fired, and the caller tells their waiters.
    pub(crate) fn due(&mut self, now: Instant) -> Vec<u64> {
        let due: Vec<usize> = (0..self.watches.len())
            .filter(|&index| self.when(&self.watches[index]).is_some_and(|at| at <= now))
            .collect();
        due.into_iter()
            .map(|index| {
                self.watches[index].fired = Some(now);
                self.watches[index].id
            })
            .collect()
    }

    /// The moment the next watch fires, if stall goes on: the adapter's one-shot timer goes off
    /// then. None while nothing stalls or nobody watches.
    pub(crate) fn next(&self) -> Option<Instant> {
        self.watches
            .iter()
            .filter_map(|watched| self.when(watched))
            .min()
    }

    /// What `/proc/pressure/memory` reads at `now`, or none before the host said anything.
    pub(crate) fn text(&self, now: Instant) -> Option<String> {
        self.heard
            .then(|| self.some.line("some", now) + &self.full.line("full", now))
    }
}

/// The tracker of the host this process runs on, where the host counts no stall itself.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) static TRACKER: Mutex<Tracker> = Mutex::new(Tracker::new());

/// The host's tracker, held.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn tracker() -> std::sync::MutexGuard<'static, Tracker> {
    TRACKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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

    fn at(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    #[test]
    fn fr49_proc_pressure_memory_reads_the_stall_the_host_events_bound() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        assert_eq!(tracker.text(base), None);
        tracker.listening(base);
        tracker.level(Level::Some, at(base, 1_000));
        tracker.level(Level::Full, at(base, 2_000));
        tracker.level(Level::Plenty, at(base, 4_000));
        let text = tracker.text(at(base, 10_000)).unwrap();
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some("some avg10=30.00 avg60=5.00 avg300=1.00 total=3000000")
        );
        assert_eq!(
            lines.next(),
            Some("full avg10=20.00 avg60=3.33 avg300=0.66 total=2000000")
        );
        // A stretch going on counts up to the moment of reading.
        tracker.level(Level::Some, at(base, 10_000));
        assert!(tracker
            .text(at(base, 10_500))
            .unwrap()
            .starts_with("some avg10=35.00"));
    }

    #[test]
    fn fr49_a_watch_fires_when_its_stall_within_its_window_reaches_what_it_asked() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        tracker.listening(base);
        // lmkd's two triggers.
        tracker.add(1, Stall::parse("some 70000 1000000").unwrap(), base);
        tracker.add(2, Stall::parse("full 700000 1000000").unwrap(), base);
        assert_eq!(tracker.next(), None, "nothing stalls, so no timer");
        tracker.level(Level::Some, at(base, 5_000));
        assert_eq!(tracker.next(), Some(at(base, 5_070)));
        assert_eq!(tracker.due(at(base, 5_069)), Vec::<u64>::new());
        assert_eq!(tracker.due(at(base, 5_070)), vec![1]);
        // Once a window at most, counting only stall after it fired.
        assert_eq!(tracker.next(), Some(at(base, 6_070)));
        tracker.level(Level::Full, at(base, 5_500));
        assert_eq!(
            tracker.next(),
            Some(at(base, 6_070)).min(Some(at(base, 6_200)))
        );
        assert_eq!(tracker.due(at(base, 6_070)), vec![1]);
        assert_eq!(tracker.due(at(base, 6_200)), vec![2]);
        tracker.level(Level::Plenty, at(base, 6_300));
        assert_eq!(tracker.next(), None, "the timer goes with the stall");
    }

    #[test]
    fn fr49_stall_that_left_the_window_no_longer_counts() {
        let base = Instant::now();
        let mut tracker = Tracker::new();
        tracker.listening(base);
        tracker.add(1, Stall::parse("some 500000 1000000").unwrap(), base);
        tracker.level(Level::Some, at(base, 1_000));
        tracker.level(Level::Plenty, at(base, 1_400));
        tracker.level(Level::Some, at(base, 1_800));
        // 400 ms in the window from 1 800 on: 100 ms more are needed, while the first stretch
        // leaves the window's far end at the same pace from 2 000 on.
        assert_eq!(tracker.next(), Some(at(base, 1_900)));
        tracker.level(Level::Plenty, at(base, 1_850));
        tracker.level(Level::Some, at(base, 2_300));
        // The window up to 2 300 holds 1 300..1 400 and 1 800..1 850: 150 ms, and it stays so
        // while 1 300..1 400 leaves it. From 2 400 it grows at full pace with nothing leaving,
        // so it holds 500 ms at 2 750.
        assert_eq!(tracker.next(), Some(at(base, 2_750)));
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
