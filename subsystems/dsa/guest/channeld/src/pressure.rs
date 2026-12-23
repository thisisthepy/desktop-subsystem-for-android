//! Telling the host how much memory the guest has, so the host can grow the VM's memory when
//! the guest runs short and take it back when the guest no longer needs it.
//!
//! The daemon reads nothing while memory is calm. It learns of a shortage from the kernel: a
//! pressure stall trigger on `/proc/pressure/memory` ([`STALL_TRIGGER`]) wakes it with
//! `POLLPRI` once tasks have waited on memory for 5% of a second, a little before Android's
//! low memory killer (whose most sensitive trigger is 70 ms in a second) would act. From then
//! until the stall has died down ([`CALM_STALL_PERCENT`]) it reports every [`SAMPLE_INTERVAL`],
//! the period at which the kernel updates its stall averages, so the host sees a stall that
//! lasts and then the calm that lets it take memory back. Memory that comes free is reported
//! when an app's process exits and [`FREED_KB`] more has come free than the last report said.
//! Each report says why it was sent and how much the guest gave back ([`Report`]).
//!
//! One thread sends every report, so each is measured against the one before it. This module
//! is the decision and the message; [`system`] arms the trigger and the daemon reads the files.

use std::time::Duration;

use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{Envelope, GuestMemoryPressure, MemoryReportReason};

/// How often the daemon samples during a stall: the kernel updates the stall averages
/// (`avg10`) every two seconds, so sampling faster reads the same numbers.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);

/// How much more available memory than the last report sends one at once, in KiB.
pub const FREED_KB: u64 = 128 * 1024;

/// The trigger the daemon writes to `/proc/pressure/memory`: some task stalled on memory for
/// 50 ms within one second, 5% of the time. A one second window needs `CAP_SYS_RESOURCE`,
/// which init gives the daemon; the low memory killer's own triggers already run the kernel's
/// pressure monitor for this group, so the trigger adds no thread.
pub const STALL_TRIGGER: &str = "some 50000 1000000";

/// The trigger used when the kernel refuses [`STALL_TRIGGER`] (no `CAP_SYS_RESOURCE`): the
/// same 5% over the two second window anyone may ask for.
pub const STALL_TRIGGER_UNPRIVILEGED: &str = "some 100000 2000000";

/// A stall average (`avg10`) under this, in percent, ends a stall: the host takes memory back
/// only from a report under it.
pub const CALM_STALL_PERCENT: f64 = 1.0;

/// One sample of the guest's memory.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub mem_total_kb: u64,
    pub mem_available_kb: u64,
    /// PSI `some avg10`, in percent; 0 when it cannot be read.
    pub stall_percent: f64,
}

impl Sample {
    /// Reads `/proc/meminfo` and `/proc/pressure/memory` text. Values that cannot be read
    /// are 0.
    pub fn parse(meminfo: &str, psi: &str) -> Sample {
        let field = |name: &str| {
            meminfo
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
                .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let stall_percent = psi
            .lines()
            .find_map(|line| line.strip_prefix("some "))
            .and_then(|rest| {
                rest.split_whitespace()
                    .find_map(|f| f.strip_prefix("avg10="))
            })
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0);
        Sample {
            mem_total_kb: field("MemTotal"),
            mem_available_kb: field("MemAvailable"),
            stall_percent,
        }
    }

    /// The memory the guest could not hand out, in KiB. Memory the host adds to the VM or takes
    /// out of it moves the total and what is available alike, and leaves this as it is.
    fn unavailable_kb(&self) -> u64 {
        self.mem_total_kb.saturating_sub(self.mem_available_kb)
    }
}

/// A report for the host: the guest's memory, why it is sent and how much the guest gave back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Report {
    pub sample: Sample,
    pub reason: MemoryReportReason,
    /// What came free from what `reason` names, in KiB, as the guest counts its own pages; 0 for
    /// a reason that gives nothing back.
    pub given_back_kb: u64,
    /// Tasks wait on memory: one with [`MemoryReportReason::StallEnded`] follows.
    pub stalled: bool,
}

impl Report {
    /// The message.
    pub fn frame(&self) -> Vec<u8> {
        let centipercent = (self.sample.stall_percent * 100.0)
            .round()
            .clamp(0.0, 10_000.0);
        dsa_protocol::encode(&Envelope {
            body: Some(Body::GuestMemoryPressure(GuestMemoryPressure {
                mem_total_kb: self.sample.mem_total_kb,
                mem_available_kb: self.sample.mem_available_kb,
                stall_centipercent: centipercent as u32,
                reason: self.reason as i32,
                given_back_kb: self.given_back_kb,
                stalled: self.stalled,
            })),
        })
    }
}

/// What woke the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureWake {
    /// The stall trigger fired.
    Stall,
    /// An app's process exited.
    Exited,
    /// The wait [`PressureWatch::timeout`] asked for passed.
    Timeout,
}

/// Decides, at each wake, whether to read the memory and whether to report it.
#[derive(Debug, Default)]
pub struct PressureWatch {
    /// A stall is under way: the daemon samples until it has died down.
    stalled: bool,
    /// The available memory the last report said, in KiB.
    last_available_kb: u64,
    /// The most of its memory the guest was seen to have taken since a report last said what
    /// came free, in KiB: what an exit freed is measured from here, so a report of a stall that
    /// came between the exit and the word of it hides nothing.
    peak_kb: u64,
}

impl PressureWatch {
    /// The watch that reports `first`, and that report.
    pub fn start(first: Sample) -> (PressureWatch, Report) {
        let watch = PressureWatch {
            stalled: false,
            last_available_kb: first.mem_available_kb,
            peak_kb: first.unavailable_kb(),
        };
        let report = watch.report(first, MemoryReportReason::Started, 0);
        (watch, report)
    }

    /// How long to wait for the next wake: no limit while memory is calm, one
    /// [`SAMPLE_INTERVAL`] during a stall.
    pub fn timeout(&self) -> Option<Duration> {
        self.stalled.then_some(SAMPLE_INTERVAL)
    }

    /// Whether a stall is under way.
    pub fn stalled(&self) -> bool {
        self.stalled
    }

    fn report(&self, sample: Sample, reason: MemoryReportReason, given_back_kb: u64) -> Report {
        Report {
            sample,
            reason,
            given_back_kb,
            stalled: self.stalled,
        }
    }

    /// Takes in `wake`, reading the memory with `read` only when the wake calls for it, and
    /// says what to report, if anything.
    pub fn wake(
        &mut self,
        wake: PressureWake,
        read: impl FnOnce() -> Option<Sample>,
    ) -> Option<Report> {
        if wake == PressureWake::Timeout && !self.stalled {
            return None;
        }
        if wake == PressureWake::Stall {
            self.stalled = true;
        }
        let sample = read()?;
        let taken_kb = sample.unavailable_kb();
        let freed_kb = self.peak_kb.saturating_sub(taken_kb);
        let (reason, given_back_kb) = match wake {
            PressureWake::Stall => (MemoryReportReason::Stall, 0),
            PressureWake::Timeout if sample.stall_percent < CALM_STALL_PERCENT => {
                // The stall has died down: this report is the calm one, and the daemon waits
                // for the kernel again.
                self.stalled = false;
                (MemoryReportReason::StallEnded, 0)
            }
            PressureWake::Timeout => (MemoryReportReason::Stall, 0),
            PressureWake::Exited => {
                let more =
                    sample.mem_available_kb >= self.last_available_kb.saturating_add(FREED_KB);
                if !more && freed_kb < FREED_KB {
                    self.peak_kb = self.peak_kb.max(taken_kb);
                    return None;
                }
                // More available than was said may also be memory the host added to the VM,
                // which the guest did not give back.
                (MemoryReportReason::AppExit, freed_kb)
            }
        };
        self.last_available_kb = sample.mem_available_kb;
        // What this report says came free is said. What else did, an exit the kernel has not
        // told of yet, stays to be said at the exit.
        self.peak_kb = taken_kb.max(self.peak_kb.saturating_sub(given_back_kb));
        Some(self.report(sample, reason, given_back_kb))
    }
}

/// Where the daemon's wakes and readings come from: the kernel, or a test's fake.
pub trait PressureEvents {
    /// Waits for the next wake, at most `timeout` (`None`: no limit). `None` when the source
    /// is gone and the watch ends.
    fn wait(&mut self, timeout: Option<Duration>) -> Option<PressureWake>;
    /// Reads `/proc/meminfo` and `/proc/pressure/memory`.
    fn read(&mut self) -> Option<Sample>;
}

/// Reports the guest's memory to `send`: once at the start, then as [`PressureWatch`] decides
/// at each wake of `events`, until `events` is gone.
pub fn watch(events: &mut impl PressureEvents, mut send: impl FnMut(&Report)) {
    let mut decide = PressureWatch::default();
    if let Some(first) = events.read() {
        let (watch, report) = PressureWatch::start(first);
        decide = watch;
        send(&report);
    }
    while let Some(wake) = events.wait(decide.timeout()) {
        if let Some(report) = decide.wake(wake, || events.read()) {
            send(&report);
        }
    }
}

/// The stall trigger and the process exits, on Linux and Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::Duration;

    use super::{
        watch, PressureEvents, PressureWake, Sample, STALL_TRIGGER, STALL_TRIGGER_UNPRIVILEGED,
    };
    use crate::app_cgroups::system::AppCgroups;
    use crate::router::Router;

    pub const PSI_MEMORY: &str = "/proc/pressure/memory";

    /// Opens `/proc/pressure/memory` and arms the stall trigger on it, [`STALL_TRIGGER`] or,
    /// where the kernel refuses it, [`STALL_TRIGGER_UNPRIVILEGED`]. Says which it armed.
    pub fn arm_stall_trigger() -> std::io::Result<(OwnedFd, &'static str)> {
        let mut last = None;
        for trigger in [STALL_TRIGGER, STALL_TRIGGER_UNPRIVILEGED] {
            let path = std::ffi::CString::new(PSI_MEMORY).expect("no NUL in the path");
            // SAFETY: open takes a valid C string and flags and returns a descriptor or -1.
            let fd = unsafe {
                libc::open(
                    path.as_ptr(),
                    libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: the descriptor was just opened and is owned here alone.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let text = format!("{trigger}\0");
            // SAFETY: the buffer is valid for its length; the kernel copies it.
            let written = unsafe { libc::write(fd.as_raw_fd(), text.as_ptr().cast(), text.len()) };
            if written >= 0 {
                return Ok((fd, trigger));
            }
            last = Some(std::io::Error::last_os_error());
        }
        Err(last.unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::Other)))
    }

    /// What wakes the daemon: the stall trigger, app processes exiting when the cgroups can be
    /// watched.
    pub struct KernelEvents {
        trigger: Option<OwnedFd>,
        exits: Option<AppCgroups>,
        /// A stall came together with an exit: the exit was said first, so what it freed is
        /// measured before the stall's reports, and the stall is said next.
        stalled: bool,
    }

    impl KernelEvents {
        /// Without `trigger` a stall is not heard of; the rest is.
        pub fn new(trigger: Option<OwnedFd>, exits: Option<AppCgroups>) -> KernelEvents {
            KernelEvents {
                trigger,
                exits,
                stalled: false,
            }
        }
    }

    /// Tells the host the guest's memory through `router`: once at the start, then when the
    /// kernel's stall trigger or an exit in `exits` says that it moved. Returns only when the
    /// kernel can no longer be waited for.
    pub fn report(router: &Router, trigger: Option<OwnedFd>, exits: Option<AppCgroups>) {
        watch(&mut KernelEvents::new(trigger, exits), |report| {
            router.to_host(report.frame());
        });
    }

    impl PressureEvents for KernelEvents {
        fn wait(&mut self, timeout: Option<Duration>) -> Option<PressureWake> {
            if std::mem::take(&mut self.stalled) {
                return Some(PressureWake::Stall);
            }
            let deadline = timeout.map(|t| std::time::Instant::now() + t);
            loop {
                let pollfd = |fd: Option<i32>, events| libc::pollfd {
                    fd: fd.unwrap_or(-1),
                    events,
                    revents: 0,
                };
                let mut fds = [
                    pollfd(
                        self.trigger.as_ref().map(|fd| fd.as_raw_fd()),
                        libc::POLLPRI,
                    ),
                    pollfd(self.exits.as_ref().map(|exits| exits.fd()), libc::POLLIN),
                ];
                let left = deadline.map_or(-1, |at| {
                    at.saturating_duration_since(std::time::Instant::now())
                        .as_millis()
                        .min(i32::MAX as u128) as i32
                });
                let millis = left;
                // SAFETY: the array lives through the call and its length is passed with it. A
                // negative descriptor is skipped by the kernel.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
                if n < 0 {
                    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return None;
                }
                if fds[0].revents & libc::POLLERR != 0 {
                    // The kernel took the trigger away: the exits still come.
                    self.trigger = None;
                }
                let exited = match &mut self.exits {
                    Some(exits) if fds[1].revents != 0 => exits.read().exited > 0,
                    _ => false,
                };
                let stalled = fds[0].revents & libc::POLLPRI != 0 && self.trigger.is_some();
                if exited {
                    self.stalled = stalled;
                    return Some(PressureWake::Exited);
                }
                if stalled {
                    return Some(PressureWake::Stall);
                }
                if n == 0 {
                    return Some(PressureWake::Timeout);
                }
                // Only processes starting or freezing: nothing to read for them.
            }
        }

        fn read(&mut self) -> Option<Sample> {
            read_sample()
        }
    }

    /// Reads the guest's memory now.
    pub fn read_sample() -> Option<Sample> {
        let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
        let psi = std::fs::read_to_string(PSI_MEMORY).unwrap_or_default();
        Some(Sample::parse(&meminfo, &psi))
    }
}
