//! The kernel's word that an app's process started or exited.
//!
//! Android puts every process zygote starts in a cgroup v2 group of its own,
//! `uid_<uid>/pid_<pid>`, under `/sys/fs/cgroup` (or under `/sys/fs/cgroup/apps` and
//! `/sys/fs/cgroup/system` where it keeps apps and the system's own users apart). The group's
//! folder is made when the process starts and removed once it has exited, and the kernel marks
//! inotify tells the daemon of each, so it learns of a process starting or ending without
//! listing `/proc`, and sleeps while none does.
//!
//! The names are read and tested on any platform; [`system`] watches the folders on Linux and
//! Android.

/// The first app ID; below it are the system's own users.
const FIRST_APPLICATION_UID: u32 = 10_000;

/// Android gives each user's apps a range of this many UIDs: a UID's app ID is its remainder.
const PER_USER_RANGE: u32 = 100_000;

/// The folders that hold the `uid_<uid>` groups, in the layouts Android uses: all of them in
/// the root, or apps in `apps` and the system's users in `system`.
pub const PARENTS: [&str; 3] = [
    "/sys/fs/cgroup",
    "/sys/fs/cgroup/apps",
    "/sys/fs/cgroup/system",
];

/// The UID of a `uid_<uid>` folder.
pub fn uid_dir(name: &str) -> Option<u32> {
    name.strip_prefix("uid_")?.parse().ok()
}

/// The process ID of a `pid_<pid>` folder.
pub fn pid_dir(name: &str) -> Option<i32> {
    name.strip_prefix("pid_")?.parse().ok()
}

/// Whether the processes of `uid` are any of the daemon's concern: an app's (its app ID at
/// least 10000, any user).
pub fn watched_uid(uid: u32) -> bool {
    uid % PER_USER_RANGE >= FIRST_APPLICATION_UID
}

/// What the kernel said since the last read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Change {
    /// App processes that started (their group appeared).
    pub started: usize,
    /// App processes whose group was removed: they have exited.
    pub exited: usize,
    /// The kernel dropped events (its queue overflowed): anything may have happened.
    pub overflowed: bool,
}

impl Change {
    /// Whether anything happened.
    pub fn any(&self) -> bool {
        self.started > 0 || self.exited > 0 || self.overflowed
    }
}

/// The inotify watch on the groups, on Linux and Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use super::{pid_dir, uid_dir, watched_uid, Change, PARENTS};

    /// `CAP_DAC_OVERRIDE`: reaching a file whose mode does not let the caller reach it. The watch
    /// on a group made a moment ago ([`AppCgroups`]) uses it.
    pub const CAP_DAC_OVERRIDE: u32 = 1;
    /// `CAP_SYS_ADMIN`: the kernel asks it of `FITRIM`, which the disk trim makes once for
    /// each build (`crate::data_disk`). It is in effect only around that call
    /// ([`with_capability`]).
    pub const CAP_SYS_ADMIN: u32 = 21;

    const CAPABILITY_VERSION_3: u32 = 0x2008_0522;

    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: libc::c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }

    /// The calling thread's capability sets. Capabilities belong to each thread: `pid` 0 is the
    /// thread itself.
    fn capabilities() -> std::io::Result<[CapData; 2]> {
        let mut header = CapHeader {
            version: CAPABILITY_VERSION_3,
            pid: 0,
        };
        let mut data = [CapData::default(); 2];
        // SAFETY: the header and the two data words live through the call, as version 3 asks.
        let done = unsafe {
            libc::syscall(
                libc::SYS_capget,
                &mut header as *mut CapHeader,
                data.as_mut_ptr(),
            )
        };
        if done < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(data)
    }

    fn set_capabilities(data: &[CapData; 2]) -> std::io::Result<()> {
        let mut header = CapHeader {
            version: CAPABILITY_VERSION_3,
            pid: 0,
        };
        // SAFETY: the header and the two data words live through the call, as version 3 asks.
        let done = unsafe {
            libc::syscall(
                libc::SYS_capset,
                &mut header as *mut CapHeader,
                data.as_ptr(),
            )
        };
        if done < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn set_effective(data: &mut [CapData; 2], cap: u32, on: bool) {
        let (word, bit) = ((cap / 32) as usize, 1u32 << (cap % 32));
        if on && data[word].permitted & bit != 0 {
            data[word].effective |= bit;
        } else {
            data[word].effective &= !bit;
        }
    }

    /// Takes `cap` out of the calling thread's effective set. It stays permitted, so a thread
    /// can put it in effect again for one call; threads started from this one afterwards start
    /// without it in effect too.
    pub fn lower_capability(cap: u32) -> std::io::Result<()> {
        let mut data = capabilities()?;
        set_effective(&mut data, cap, false);
        set_capabilities(&data)
    }

    /// Runs `call` with `cap` in the calling thread's effective set, and takes it out again at
    /// once. `cap` must be permitted; one that is not stays out of effect, and the call then
    /// fails as the kernel refuses it.
    pub fn with_capability<T>(cap: u32, call: impl FnOnce() -> T) -> std::io::Result<T> {
        let saved = capabilities()?;
        let mut raised = saved;
        set_effective(&mut raised, cap, true);
        set_capabilities(&raised)?;
        // A call that fails reads its error inside `call`, before this changes it.
        let result = call();
        set_capabilities(&saved)?;
        Ok(result)
    }

    enum Watch {
        /// A folder that holds `uid_<uid>` groups.
        Parent(PathBuf),
        /// A `uid_<uid>` group, which holds `pid_<pid>` groups.
        Uid(PathBuf),
    }

    /// The watch: one inotify descriptor, which the caller polls for `POLLIN`.
    pub struct AppCgroups {
        fd: OwnedFd,
        watches: HashMap<i32, Watch>,
        /// Folders or files that could not be watched, for the log; a process there is not
        /// heard of.
        failures: Vec<String>,
    }

    impl AppCgroups {
        /// Watches every app's group in the folders of [`PARENTS`] that exist. Fails when
        /// inotify cannot be had or none of the folders can be watched.
        pub fn open() -> std::io::Result<AppCgroups> {
            Self::open_in(&PARENTS.map(Path::new))
        }

        /// [`AppCgroups::open`] for the groups in `parents`.
        pub fn open_in(parents: &[&Path]) -> std::io::Result<AppCgroups> {
            // SAFETY: inotify_init1 takes flags and returns a new descriptor or -1.
            let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: the descriptor was just made and is owned here alone.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let mut cgroups = AppCgroups {
                fd,
                watches: HashMap::new(),
                failures: Vec::new(),
            };
            let mut watched = 0;
            let mut last_error = None;
            for path in parents.iter().copied() {
                if !path.is_dir() {
                    continue;
                }
                match cgroups.add(path, libc::IN_CREATE | libc::IN_DELETE | libc::IN_ONLYDIR) {
                    Ok(wd) => {
                        cgroups
                            .watches
                            .insert(wd, Watch::Parent(path.to_path_buf()));
                        watched += 1;
                        let mut ignored = Change::default();
                        cgroups.scan_parent(path, &mut ignored);
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            if watched == 0 {
                return Err(last_error.unwrap_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "no cgroup v2 folder holds the apps' groups",
                    )
                }));
            }
            Ok(cgroups)
        }

        /// The descriptor to poll for `POLLIN`.
        pub fn fd(&self) -> RawFd {
            self.fd.as_raw_fd()
        }

        /// What could not be watched since the last call, for the log.
        pub fn take_failures(&mut self) -> Vec<String> {
            std::mem::take(&mut self.failures)
        }

        /// Adds a watch on `path` with `CAP_DAC_OVERRIDE` in effect for that one call.
        ///
        /// libprocessgroup makes each `uid_<uid>` and `pid_<pid>` group with mkdir in the app's
        /// process while it is still root, and only then gives the folder and its files the
        /// owner and mode of the folder above it (`MkdirAndChown`). The kernel reports the
        /// folder at mkdir, so the watch that follows can land before the chown and the chmod,
        /// while the folder is root's and closed to everyone else. The daemon runs as the
        /// system user, and without the capability the kernel refused that watch ("Permission
        /// denied"), on the folder or on the `cgroup.events` inside it, and the process was
        /// never heard of. The kernel checks only for read and search here.
        fn add(&self, path: &Path, mask: u32) -> std::io::Result<i32> {
            let name = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            with_capability(CAP_DAC_OVERRIDE, || {
                // SAFETY: the descriptor is this watch's own and the name a valid C string.
                let wd =
                    unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), name.as_ptr(), mask) };
                if wd < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(wd)
                }
            })
            .and_then(|added| added)
        }

        /// Lists a `uid_<uid>` group, which may still be root's alone for the same reason as in
        /// [`AppCgroups::add`]. Only the open needs the capability; reading the entries of an
        /// open folder is not checked again.
        fn list(group: &Path) -> Option<std::fs::ReadDir> {
            with_capability(CAP_DAC_OVERRIDE, || std::fs::read_dir(group))
                .ok()?
                .ok()
        }

        fn note(&mut self, path: &Path, error: std::io::Error) {
            // A group removed before its watch was added is a process that came and went.
            if error.kind() != std::io::ErrorKind::NotFound {
                self.failures
                    .push(format!("cannot watch {}: {error}", path.display()));
            }
        }

        /// Watches the `uid_<uid>` groups in `parent` that are not watched yet.
        fn scan_parent(&mut self, parent: &Path, change: &mut Change) {
            let Ok(entries) = std::fs::read_dir(parent) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(uid) = name.to_str().and_then(uid_dir) {
                    self.watch_uid(&entry.path(), uid, change);
                }
            }
        }

        fn watch_uid(&mut self, path: &Path, uid: u32, change: &mut Change) {
            if !watched_uid(uid) {
                return;
            }
            if self
                .watches
                .values()
                .any(|w| matches!(w, Watch::Uid(p) if p == path))
            {
                return;
            }
            match self.add(path, libc::IN_CREATE | libc::IN_DELETE | libc::IN_ONLYDIR) {
                Ok(wd) => {
                    self.watches.insert(wd, Watch::Uid(path.to_path_buf()));
                    // Processes that started before the watch: each counts as started.
                    if let Some(entries) = Self::list(path) {
                        change.started += entries
                            .flatten()
                            .filter(|entry| entry.file_name().to_str().and_then(pid_dir).is_some())
                            .count();
                    }
                }
                Err(error) => self.note(path, error),
            }
        }

        /// Reads every event the kernel has queued, without waiting, and watches the groups
        /// that appeared.
        pub fn read(&mut self) -> Change {
            let mut change = Change::default();
            // Room for many events; each is 16 bytes and the name.
            let mut buffer = [0u8; 4096];
            loop {
                // SAFETY: the buffer is valid for its length and the descriptor is owned here.
                let n = unsafe {
                    libc::read(
                        self.fd.as_raw_fd(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                    )
                };
                if n <= 0 {
                    break;
                }
                let n = n as usize;
                let mut at = 0;
                while at + 16 <= n {
                    let word = |i: usize| {
                        u32::from_ne_bytes([
                            buffer[at + i],
                            buffer[at + i + 1],
                            buffer[at + i + 2],
                            buffer[at + i + 3],
                        ])
                    };
                    let wd = word(0) as i32;
                    let mask = word(4);
                    let len = word(12) as usize;
                    let name_bytes = &buffer[(at + 16).min(n)..(at + 16 + len).min(n)];
                    let name_end = name_bytes
                        .iter()
                        .position(|b| *b == 0)
                        .unwrap_or(name_bytes.len());
                    let name = String::from_utf8_lossy(&name_bytes[..name_end]).into_owned();
                    at += 16 + len;
                    self.take(wd, mask, &name, &mut change);
                }
            }
            change
        }

        fn take(&mut self, wd: i32, mask: u32, name: &str, change: &mut Change) {
            if mask & libc::IN_Q_OVERFLOW != 0 {
                change.overflowed = true;
                // Groups made while the queue was full are watched now.
                let parents: Vec<PathBuf> = self
                    .watches
                    .values()
                    .filter_map(|w| match w {
                        Watch::Parent(p) => Some(p.clone()),
                        _ => None,
                    })
                    .collect();
                for parent in parents {
                    self.scan_parent(&parent, change);
                }
                return;
            }
            if mask & libc::IN_IGNORED != 0 {
                // The kernel removed the watch: its folder or file is gone.
                self.watches.remove(&wd);
                return;
            }
            let path = match self.watches.get(&wd) {
                Some(Watch::Parent(p)) => Watch::Parent(p.clone()),
                Some(Watch::Uid(p)) => Watch::Uid(p.clone()),
                None => return,
            };
            match path {
                Watch::Parent(parent) => {
                    if mask & libc::IN_CREATE != 0 {
                        if let Some(uid) = uid_dir(name) {
                            self.watch_uid(&parent.join(name), uid, change);
                        }
                    }
                }
                Watch::Uid(_) => {
                    if pid_dir(name).is_none() {
                        return;
                    }
                    if mask & libc::IN_CREATE != 0 {
                        change.started += 1;
                    } else if mask & libc::IN_DELETE != 0 {
                        change.exited += 1;
                    }
                }
            }
        }
    }
}
