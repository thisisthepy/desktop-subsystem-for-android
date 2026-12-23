//! The host's configuration file: where Android's files are and how the service runs it.
//!
//! JSON, read by `dsa-hostd`. Unknown keys are an error, so a misspelt setting is reported
//! rather than silently ignored.
//!
//! ```json
//! {
//!   "kernel": "C:\\Program Files\\DSA\\kernel\\vmlinux",
//!   "kernel_process": { "program": "C:\\Program Files\\DSA\\dsa-kernel.exe" },
//!   "system_image": "C:\\Program Files\\DSA\\images\\16.0.2\\system.vhdx"
//! }
//! ```
//!
//! Android's kernel is a program of this host (`kernel_process`): each user's Android runs as
//! `dsa-kernel.exe` and its processes, which take the computer's memory and processors only as
//! Android uses them. A configuration without `kernel_process` starts the service, which says
//! for each user that Android cannot start until DSA is installed again.
//!
//! Each user's Android keeps its disk in the user's own profile, below
//! `%LOCALAPPDATA%\DSA`. `data_dir` keeps every user's disk in one protected folder instead,
//! below `<data_dir>\<SID>`, for tests and development: an installation names none.
//!
//! With `images_dir`, the Android image comes from the update store there instead of
//! `system_image`: `first_image` names the image the installer put in it, and `update`
//! says where the signed release list is and which keys may sign it.
//!
//! `update.program_list_url` and `update.program_dir` let the service update DSA itself
//! from the signed program list, downloading setup files into that folder;
//! `"program": false` turns that off. `update.program_list_url` is the stable channel's list
//! and `update.prerelease_program_list_url` the pre-release channel's; `update.channel` is the
//! channel the installer was published on, which a computer starts on.
//!
//! `settings_dir` is where the service keeps the settings users change from the settings
//! app (`%ProgramData%\DSA\settings` when absent). The settings can turn either kind of
//! update off; they cannot turn on what this file leaves out.
//!
//! A configuration an earlier release wrote by hand may still carry keys of Android in a VM
//! ([`VM_KEYS`]): they are read and left unused, and the service's log says so.
//!
//! The defaults, the update settings and the rules every host shares are in
//! `dsa_host_core::host_config`; this module adds the keys only Windows has and resolves
//! the user's profile from the registry.

use std::path::PathBuf;
use std::time::Duration;

use dsa_host_core::image_files::{GuestArch, ImageFiles, ImageRulesOwned};
use serde::Deserialize;

use dsa_host_core::host_config::{
    check_image_sources, default_connect_timeout_secs, default_data_disk_size_gb,
    default_doze_delay_secs, default_ready_timeout_secs, default_stop_timeout_secs, default_true,
    default_vm_name, HostConfigFile,
};
pub use dsa_host_core::host_config::{expand_locations, HostConfigError, UpdateSettings};
use dsa_host_core::update::policy::InstalledImage;
use dsa_host_core::update::program_service::ProgramSettings;

use crate::paths::is_sid;

/// `<dir>\<sid>\data.vhdx`. Built as text so it is a Windows path on every platform the
/// tests run on.
fn user_data_disk(dir: &std::path::Path, sid: &str) -> PathBuf {
    let dir = dir.to_string_lossy();
    PathBuf::from(format!("{}\\{sid}\\data.vhdx", dir.trim_end_matches('\\')))
}

/// One user's Android: the name the log goes by, where its disks are and how large a new disk
/// is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserGuest {
    /// `<vm_name>-<SID>`.
    pub name: String,
    /// The disk Android ran from in a VM before, `android.vhdx` in the user's DSA folder (or
    /// `data.vhdx` below `data_dir`): its data is carried to the kernel's disk once, and the
    /// kernel's disk is in a folder beside it (`crate::hosted_disks::user_disk_folder`).
    pub android_disk: PathBuf,
    /// The disk of the add-ons the user installed (Google Play, an ARM translator, Widevine).
    pub addon_disk: PathBuf,
    /// The size a new data disk of the user's may grow to, in GiB.
    pub data_disk_size_gb: u32,
    /// The disk is in the user's own profile, which already admits only them, SYSTEM and
    /// administrators. A disk under `data_dir` is in a folder the service protects itself.
    pub disk_in_profile: bool,
    /// Where the console of the user's kernel is kept, `android-<SID>.log`.
    pub console_log: PathBuf,
}

/// `name` in the folder that holds `path`, a Windows path. Split as text, so it is a
/// Windows path on every platform the tests run on.
fn beside(path: &std::path::Path, name: &str) -> Option<PathBuf> {
    let text = path.to_string_lossy();
    let end = text.rfind(['\\', '/'])?;
    Some(PathBuf::from(format!("{}{name}", &text[..=end])))
}

/// Finds a user's local application data folder from their SID.
pub type LocalAppData<'a> = &'a dyn Fn(&str) -> Result<PathBuf, String>;

/// Finds a user's DSA folder from their SID.
pub type FindUserRoot<'a> = &'a dyn Fn(&str) -> Result<crate::paths::UserRoot, String>;

/// The local application data folder of the user with SID `sid`, from the registry.
pub fn local_app_data(sid: &str) -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        crate::profile::local_app_data(sid)
    }
    #[cfg(not(windows))]
    {
        Err(format!(
            "{sid}'s profile can only be found on Windows; set data_dir"
        ))
    }
}

/// Where a user's Android disk is kept in their profile, below their local application data.
pub fn profile_disk(local_app_data: &std::path::Path) -> PathBuf {
    crate::paths::UserRoot::in_local_app_data(local_app_data).android_disk()
}

/// The keys of a configuration for Android in a VM, which Android on the kernel process does
/// not use: its memory and processors (the kernel takes the computer's as Android uses them),
/// its ports and sockets, the memory it shared with the window manager and the renderer, its
/// GPU, and running one VM by hand. A file that has them still starts the service.
pub const VM_KEYS: [&str; 13] = [
    "memory_mb",
    "processors",
    "page_reporting_order",
    "control_port",
    "log_port",
    "user_sid",
    "data_disk",
    "direct_mapped_images",
    "video_shared_memory_mb",
    "print_shared_memory_mb",
    "graphics_shared_memory_mb",
    "gpu_paravirtualization",
    "initrd",
];

/// The local API's named pipe when the configuration names none. The compositor and the
/// CLI connect to it too.
pub const DEFAULT_PIPE_NAME: &str = "dsa-host";

fn default_pipe_name() -> String {
    DEFAULT_PIPE_NAME.into()
}

/// The host's settings, as written in the configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    /// The name each user's Android goes by, before the user's SID, in the log and the name of
    /// its console log.
    #[serde(default = "default_vm_name")]
    pub vm_name: String,
    /// The kernel `kernel_process` runs.
    pub kernel: PathBuf,
    /// Extra kernel command line for the Android image.
    #[serde(default)]
    pub kernel_cmdline: String,
    /// The Android system image, when updates are not used.
    #[serde(default)]
    pub system_image: Option<PathBuf>,
    /// The update store: `<images_dir>\images\<version>\system.vhdx`.
    #[serde(default)]
    pub images_dir: Option<PathBuf>,
    /// The image the installer put in `images_dir`.
    #[serde(default)]
    pub first_image: Option<InstalledImage>,
    /// Set by a package built only to test the installer: its kernel and graphics library
    /// are empty stand-ins and its image cannot boot, so the service says so when it starts.
    #[serde(default)]
    pub test_package: bool,
    /// Where to look for new images.
    #[serde(default)]
    pub update: Option<UpdateSettings>,
    /// One folder for every user's disks, below `<data_dir>\<SID>`. Without it each user's
    /// disks are in their own profile.
    #[serde(default)]
    pub data_dir: Option<PathBuf>,
    /// The size a new user's data disk may grow to. It starts empty and grows as used.
    #[serde(default = "default_data_disk_size_gb")]
    pub data_disk_size_gb: u32,
    /// The local API's named pipe, `\\.\pipe\<pipe_name>`.
    #[serde(default = "default_pipe_name")]
    pub pipe_name: String,
    /// Who may open the pipe, as SDDL. When absent, SYSTEM and interactively signed-in
    /// users. The service acts on each caller's own Android either way.
    #[serde(default)]
    pub pipe_sddl: Option<String>,
    /// Where the service writes its log. A service has no console, so without this its
    /// messages are lost.
    #[serde(default)]
    pub log_file: Option<PathBuf>,
    /// Where the service keeps the settings users change from the settings app.
    #[serde(default)]
    pub settings_dir: Option<PathBuf>,
    #[serde(default = "default_connect_timeout_secs")]
    pub connect_timeout_secs: u64,
    #[serde(default = "default_stop_timeout_secs")]
    pub stop_timeout_secs: u64,
    /// How long Android may take to finish booting before it is reported as stalled. It keeps
    /// trying after that; this only decides when the user is told.
    #[serde(default = "default_ready_timeout_secs")]
    pub ready_timeout_secs: u64,
    /// Whether the service starts each user's window manager in their session when their
    /// Android starts, and again if it dies, since Android cannot boot without its renderer.
    /// Off only for running without windows, as the tests do.
    #[serde(default = "default_true")]
    pub keep_window_manager: bool,
    /// How long no Android window may be shown before Android's screen goes off and it goes
    /// into Doze.
    #[serde(default = "default_doze_delay_secs")]
    pub doze_delay_secs: u64,
    /// How long Android stays in Doze before it is frozen, for a user who turned freezing on
    /// in their settings (30 minutes when absent). The service freezes only such a user's
    /// Android: a frozen Android gets no notifications, alarms or widget updates.
    #[serde(default)]
    pub freeze_after_minutes: Option<u64>,
    /// The programs that run Android with its kernel as a program of this host. `kernel` is
    /// that kernel's image, and each start boots the current image of the update store (or the
    /// one `system_image` is in) from the host's uncompressed copy of its system disk, with the
    /// user's disk in their own folder (`dsa_host_core::hosted_boot`). Without it Android
    /// does not start ([`HostConfig::kernel_process`]).
    #[serde(default)]
    pub kernel_process: Option<KernelProcess>,
    /// The machine's DSA folder: the folder the configuration file is in, which `dsa-hostd`
    /// fills in when it reads the file. Not a key of the file.
    #[serde(skip)]
    pub machine_root: Option<PathBuf>,
    /// The image the package installed last put in `images_dir`, from
    /// [`INSTALLED_PACKAGE_FILE`]. Not a key of the file.
    #[serde(skip)]
    pub bundled_image: Option<InstalledImage>,
    /// What [`HostConfig::parse`] and [`HostConfig::apply_package`] changed or found, for the
    /// service's log. Not a key of the file.
    #[serde(skip)]
    pub package_notes: Vec<String>,
}

/// Why Android cannot start under a configuration without a kernel process.
pub const NO_KERNEL_PROCESS: &str = "the configuration names no kernel process \
     (kernel_process), so Android cannot start: install DSA again, which writes it";

/// The file, beside the configuration, in which every installation records what its package
/// carries. The configuration itself is kept across upgrades, since a user may have edited
/// it, so it goes on naming the first installation's image and update lists; this file is
/// replaced by every installation.
pub const INSTALLED_PACKAGE_FILE: &str = "installed-package.json";

/// The programs of an Android whose kernel is a program of this host.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelProcess {
    /// `dsa-kernel.exe` ([`KERNEL_PROGRAM`]), with `dsa-process.exe` ([`GUEST_PROGRAM`]), the
    /// program of Android's processes, beside it.
    pub program: PathBuf,
}

/// The kernel's program as installed.
pub const KERNEL_PROGRAM: &str = "dsa-kernel.exe";

/// The program of each of Android's processes as installed, beside the kernel's.
pub const GUEST_PROGRAM: &str = "dsa-process.exe";

impl KernelProcess {
    /// The program the kernel starts for each of Android's processes: `dsa-process.exe` beside
    /// the kernel's program.
    pub fn guest_program(&self) -> PathBuf {
        self.program.with_file_name(GUEST_PROGRAM)
    }
}

/// What [`INSTALLED_PACKAGE_FILE`] says about the package installed last.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledPackage {
    /// The image the package put in the image store (`"none"` when it bundled none).
    pub first_image: InstalledImage,
    /// Whether the package was built only to test the installer.
    #[serde(default)]
    pub test_package: bool,
    /// The release lists the package was built to use.
    #[serde(default)]
    pub update: Option<UpdateSettings>,
    /// The kernel process the package installed: a configuration an older installation wrote
    /// runs Android on it from now on ([`HostConfig::apply_package`]).
    #[serde(default)]
    pub kernel_process: Option<InstalledKernel>,
}

/// The kernel process a package installs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledKernel {
    /// `dsa-kernel.exe`, with `dsa-process.exe` beside it.
    pub program: PathBuf,
    /// The kernel it runs.
    pub kernel: PathBuf,
}

impl InstalledPackage {
    pub fn parse(json: &str) -> Result<InstalledPackage, HostConfigError> {
        serde_json::from_str(json).map_err(|e| HostConfigError(e.to_string()))
    }
}

/// Whether `location` is a web address rather than a file or a folder on some computer,
/// such as the `D:\a\...` mirror a test package is built with.
fn is_web_address(location: &str) -> bool {
    let lower = location.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

impl HostConfig {
    /// Parses the configuration file's contents. The keys of Android in a VM ([`VM_KEYS`]) are
    /// left out, each with a line in `package_notes`.
    pub fn parse(json: &str) -> Result<HostConfig, HostConfigError> {
        let mut value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| HostConfigError(e.to_string()))?;
        let mut notes = Vec::new();
        if let Some(keys) = value.as_object_mut() {
            for key in VM_KEYS {
                if keys.remove(key).is_some() {
                    notes.push(format!(
                        "the configuration's {key} is for Android in a VM; Android runs on the \
                         kernel process, which does not use it"
                    ));
                }
            }
        }
        let mut config: HostConfig =
            serde_json::from_value(value).map_err(|e| HostConfigError(e.to_string()))?;
        config.package_notes = notes;
        check_image_sources(
            config.system_image.as_deref(),
            config.images_dir.as_deref(),
            config.first_image.as_ref(),
            config.update.as_ref(),
        )?;
        Ok(config)
    }

    /// Brings in what the package installed last carries, which a configuration kept from an
    /// earlier installation does not know: the image it bundled (booted when newer than the
    /// store's current one), whether it is a test package, and its release lists when the
    /// configuration's are not web addresses (a test package's local mirror, left behind by
    /// an earlier installation), and its kernel process for a configuration that runs Android in
    /// a VM. The user's own choices in the configuration (how often to check, how long a first
    /// boot may take, updating DSA itself or not, a kernel process they named) stay. Returns what
    /// it changed or found, one line each, also kept in `package_notes`.
    pub fn apply_package(&mut self, package: &InstalledPackage) -> Vec<String> {
        let mut notes = Vec::new();
        if package.first_image.version != "none" {
            self.bundled_image = Some(package.first_image.clone());
        }
        if self.test_package != package.test_package {
            notes.push(if package.test_package {
                "the installed package is a test package; the configuration did not say so".into()
            } else {
                "the configuration was written by a test package; the installed package is a \
                 real one, so it is no longer treated as a test package"
                    .into()
            });
            self.test_package = package.test_package;
        }
        let has_store = self.images_dir.is_some();
        match (&mut self.update, &package.update) {
            (Some(ours), Some(theirs)) => {
                // A configuration from before the release channels names one program list
                // and no channel; the package's channel lists replace it, so the computer
                // reads the list of the channel it follows.
                if ours.prerelease_program_list_url.is_none()
                    && ours.channel.is_none()
                    && theirs.prerelease_program_list_url.is_some()
                {
                    notes.push(format!(
                        "the configuration names one program list {:?} from before release \
                         channels; using the installed package's stable list {:?} and \
                         pre-release list {:?}",
                        ours.program_list_url,
                        theirs.program_list_url,
                        theirs.prerelease_program_list_url
                    ));
                    ours.program_list_url = theirs.program_list_url.clone();
                    ours.prerelease_program_list_url = theirs.prerelease_program_list_url.clone();
                    if ours.program_dir.is_none() {
                        ours.program_dir = theirs.program_dir.clone();
                    }
                }
                // The channel of the installer used last, for a computer whose settings
                // record none yet.
                ours.channel = theirs.channel.or(ours.channel);
                let differs = ours.list_url != theirs.list_url
                    || ours.program_list_url != theirs.program_list_url
                    || ours.trusted_keys != theirs.trusted_keys;
                let stale = !is_web_address(&ours.list_url)
                    || ours
                        .program_list_url
                        .as_deref()
                        .is_some_and(|url| !is_web_address(url));
                if differs && stale && is_web_address(&theirs.list_url) {
                    notes.push(format!(
                        "the configuration names the release list {:?}, which is not a web \
                         address (left by an earlier test installation); using the installed \
                         package's {:?} instead",
                        ours.list_url, theirs.list_url
                    ));
                    ours.list_url = theirs.list_url.clone();
                    ours.trusted_keys = theirs.trusted_keys.clone();
                    ours.program_list_url = theirs.program_list_url.clone();
                    ours.prerelease_program_list_url = theirs.prerelease_program_list_url.clone();
                    ours.program_dir = theirs.program_dir.clone();
                } else if differs {
                    notes.push(format!(
                        "the configuration names the release list {:?}, not the installed \
                         package's {:?}; keeping the configuration's",
                        ours.list_url, theirs.list_url
                    ));
                }
            }
            (None, Some(theirs)) if has_store => {
                notes.push(format!(
                    "the configuration names no release list; using the installed package's {:?}",
                    theirs.list_url
                ));
                self.update = Some(theirs.clone());
            }
            _ => {}
        }
        if let Some(installed) = &package.kernel_process {
            match &self.kernel_process {
                // A configuration from before the kernel process ran Android in a VM, whose
                // kernel this package no longer has.
                None => {
                    notes.push(format!(
                        "the configuration runs Android in a VM with the kernel {:?}; running it \
                         on the installed kernel process {:?} with the kernel {:?} instead",
                        self.kernel, installed.program, installed.kernel
                    ));
                    self.kernel_process = Some(KernelProcess {
                        program: installed.program.clone(),
                    });
                    self.kernel = installed.kernel.clone();
                }
                Some(ours)
                    if ours.program != installed.program || self.kernel != installed.kernel =>
                {
                    notes.push(format!(
                        "the configuration names the kernel process {:?} with the kernel {:?}, not \
                         the installed {:?} with {:?}; keeping the configuration's",
                        ours.program, self.kernel, installed.program, installed.kernel
                    ));
                }
                Some(_) => {}
            }
        }
        self.package_notes.extend(notes.iter().cloned());
        notes
    }

    /// The machine's DSA folder: where the configuration file is, or `%ProgramData%\DSA` for
    /// a configuration that was not read from a file.
    pub fn machine_root(&self) -> crate::paths::MachineRoot {
        match &self.machine_root {
            Some(dir) => crate::paths::MachineRoot::at(dir.clone()),
            None => crate::paths::MachineRoot::default_location(),
        }
    }

    /// Where the service keeps the settings: `settings_dir`, or the machine root's `settings`.
    pub fn settings_dir(&self) -> PathBuf {
        self.settings_dir
            .clone()
            .unwrap_or_else(|| self.machine_root().settings())
    }

    /// How the service updates DSA itself, running version `running`. `None` when the
    /// file names no folder for setup files, so DSA does not update itself.
    pub fn program_settings(
        &self,
        running: &str,
    ) -> Result<Option<ProgramSettings>, HostConfigError> {
        let Some(update) = &self.update else {
            return Ok(None);
        };
        let Some(dir) = &update.program_dir else {
            return Ok(None);
        };
        let log_dir = self.log_dir().unwrap_or_else(|| dir.clone());
        Ok(Some(ProgramSettings {
            list_url: update.program_list_url.clone(),
            prerelease_list_url: update.prerelease_program_list_url.clone(),
            channel: update.installer_channel(running),
            enabled: update.program,
            keys: update.keys()?,
            dir: dir.clone(),
            log_dir,
            running: running.to_string(),
            stop_timeout: Duration::from_secs(self.stop_timeout_secs + 15),
            settle: Duration::from_secs(60),
        }))
    }

    /// Whether this installation updates DSA itself at all.
    pub fn program_updates_available(&self) -> bool {
        self.update.as_ref().is_some_and(|update| {
            update.program && update.has_program_list() && update.program_dir.is_some()
        })
    }

    /// The service's log folder: the folder of `log_file`, when there is one. Split as
    /// text, so it is a Windows path on every platform the tests run on.
    pub fn log_dir(&self) -> Option<PathBuf> {
        self.log_file.as_ref().and_then(|log| {
            let log = log.to_string_lossy();
            log.rfind(['\\', '/']).map(|end| PathBuf::from(&log[..end]))
        })
    }

    /// The kernel process Android runs on, or why there is none.
    pub fn kernel_process(&self) -> Result<&KernelProcess, String> {
        self.kernel_process
            .as_ref()
            .ok_or_else(|| NO_KERNEL_PROCESS.to_owned())
    }

    /// Where the console of `user`'s kernel is kept: `android-<user>.log` in the service's log
    /// folder, or beside the user's disk `disk` when the file names no log.
    pub fn console_log_path(&self, user: &str, disk: &std::path::Path) -> PathBuf {
        let name = format!("android-{user}.log");
        self.log_file
            .as_deref()
            .and_then(|log| beside(log, &name))
            .or_else(|| beside(disk, &name))
            .unwrap_or_else(|| PathBuf::from(name))
    }

    /// The Android of the user with SID `sid`, as the service runs it.
    pub fn user_guest(&self, sid: &str) -> Result<UserGuest, HostConfigError> {
        self.user_guest_in(sid, &crate::paths::user_root_of)
    }

    /// [`user_guest`](Self::user_guest), finding the user's profile with `local_app_data` and
    /// their folder at the default place in it.
    pub fn user_guest_with(
        &self,
        sid: &str,
        local_app_data: LocalAppData,
    ) -> Result<UserGuest, HostConfigError> {
        self.user_guest_in(sid, &|sid| {
            local_app_data(sid).map(|local| crate::paths::UserRoot::in_local_app_data(&local))
        })
    }

    /// [`user_guest`](Self::user_guest), finding the user's DSA folder with `user_root`.
    pub fn user_guest_in(
        &self,
        sid: &str,
        user_root: FindUserRoot,
    ) -> Result<UserGuest, HostConfigError> {
        // The SID becomes part of a path and a name, so only a well-formed one is used.
        if !is_sid(sid) {
            return Err(HostConfigError(format!(
                "{sid:?} is not a Windows SID, so no Android is made for it"
            )));
        }
        let (disk, disk_in_profile) = match &self.data_dir {
            Some(dir) => (user_data_disk(dir, sid), false),
            None => (
                user_root(sid).map_err(HostConfigError)?.android_disk(),
                true,
            ),
        };
        // The service writes the add-on disk as SYSTEM, so a user whose Android disk is in their
        // own profile, which they can change, has it in the machine's folder for them, which
        // only SYSTEM and Administrators write. A `data_dir` folder is the service's own, so it
        // stays beside the disk there.
        let addon_disk = match disk_in_profile {
            true => self.machine_root().user_addon_disk(sid),
            false => crate::paths::addon_disk_beside(&disk),
        };
        Ok(UserGuest {
            name: format!("{}-{sid}", self.vm_name),
            console_log: self.console_log_path(sid, &disk),
            android_disk: disk,
            addon_disk,
            data_disk_size_gb: self.data_disk_size_gb,
            disk_in_profile,
        })
    }

    /// The rules this host reads an image by: the one disk format it reads, the architecture
    /// it runs, and the kernel and command line its own configuration supplies. The kernel is
    /// always the configuration's: an image's own kernel is a VM's.
    pub fn image_rules(&self) -> ImageRulesOwned {
        ImageRulesOwned {
            kernel_names: Vec::new(),
            disk_extensions: vec!["vhdx".into()],
            arch: Some(GuestArch::HOST),
            fallback_kernel: Some(self.kernel.clone()),
            extra_cmdline: self.kernel_cmdline.clone(),
        }
    }

    /// The folder of the image the configuration names without an update store: the one
    /// `system_image` is in.
    pub fn configured_image_dir(&self) -> Option<PathBuf> {
        self.system_image
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf)
    }

    /// What to boot from `image_dir`, an image folder of the update store, by
    /// [`HostConfig::image_rules`].
    pub fn image_files(&self, image_dir: &std::path::Path) -> Result<ImageFiles, String> {
        self.image_rules().read(image_dir)
    }
}

impl HostConfigFile for HostConfig {
    fn images_dir(&self) -> Option<&std::path::Path> {
        self.images_dir.as_deref()
    }
    fn first_image(&self) -> Option<&InstalledImage> {
        self.first_image.as_ref()
    }
    fn bundled_image(&self) -> Option<&InstalledImage> {
        self.bundled_image.as_ref()
    }
    fn update(&self) -> Option<&UpdateSettings> {
        self.update.as_ref()
    }
    fn connect_timeout_secs(&self) -> u64 {
        self.connect_timeout_secs
    }
    fn ready_timeout_secs(&self) -> u64 {
        self.ready_timeout_secs
    }
    fn stop_timeout_secs(&self) -> u64 {
        self.stop_timeout_secs
    }
    fn doze_delay_secs(&self) -> u64 {
        self.doze_delay_secs
    }
    fn freeze_after_minutes(&self) -> Option<u64> {
        self.freeze_after_minutes
    }
}
