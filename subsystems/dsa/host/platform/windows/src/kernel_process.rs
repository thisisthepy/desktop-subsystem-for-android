//! Android with its kernel as a program of this host: the session's guest launcher where there
//! is no VM.
//!
//! A start puts `dsa-kernel` in the host's container with the kernel, the boot's first files and
//! the folders of Android's disks (`dsa_host_core::hosted_boot`), and gives it one named pipe for
//! each program of the host that Android's services reach. The kernel starts `dsa-process`, which
//! is beside it, for each of Android's processes. The container is let into the folders of both
//! programs, those folders and pipes, and nothing else. What the kernel prints goes to the console
//! log.
//!
//! The container starts the kernel in a job of this process's that ends it when the job's last
//! handle closes, and every Android process the kernel starts is in that job too: when the
//! service ends, however it ends, no process of Android's is left.
//!
//! Android's sound, microphone, video codecs, cameras and sensors have no pipe: the kernel's
//! process uses those devices itself, as the user's own program, so Windows' privacy settings
//! and its in-use indicator apply to it. It is only told what the user sees them called.
//!
//! The kernel runs as the user whose Android it is, so it reaches no more than that user may. The
//! service, which is not that user, starts it with their rights. What only the service may serve
//! (Android's control channel, its log, KeyMint's root key) it serves on pipes of its own, which
//! the kernel checks, and lets in the kernel's process alone.
//!
//! The user's shared folders are the kernel's own too ([`KernelShares`]): it is given each of
//! them by name at every start, and Windows lets its container into one only while the user
//! shares it, so it reads and writes the user's files with Windows' own file calls and no file
//! server is in between.
//!
//! The disk Android's data is on is encrypted by the kernel with a key made from the KeyMint
//! root key ([`dsa_host_core::data_disk`]). The service writes it at the start of the kernel's
//! input, the only way into that process no other program has.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

use dsa_host_core::host_keys::Secret;
use dsa_host_core::kernel_launch::{KernelEnd, KernelLink, KernelStart};
use dsa_host_core::session::{GuestExit, GuestLauncher};
use dsa_host_core::start_failure::FailureSide;
use dsa_host_core::vsock_ports::device;
use dsa_protocol::auth::BootSecret;
use dsx_process::contain::{Contained, Container, Reachable};
use dsx_process::sign::Signing;
use windows_sys::Win32::System::Pipes::CreatePipe;

use crate::console_log::{boot_header, ConsoleLog};
use crate::guest_address::{
    pipe_name, GuestAddress, KERNEL_CONTAINER, LOG_READER, LOG_READER_PATH,
};
use crate::guest_listener::GuestSlot;
use crate::guid::Guid;
use crate::host_config::KernelProcess;
use dsa_host_core::boot_initrd::{write_boot_initrd, TransientFile};

/// What the service itself serves, each as a device of the guest.
const SERVICE_DEVICES: [&str; 5] = [
    device::CONTROL,
    device::LOG,
    device::KEYMINT,
    device::ADB,
    device::FILES,
];

/// What the user's window manager and renderer serve, each as a device of the guest.
const USER_DEVICES: [&str; 4] = [
    device::GRAPHICS,
    device::GRAPHICS_PROCESS,
    device::GRAPHICS_MEMORY,
    device::PRINT,
];

/// The programs of the host that take the memory a connection of the guest's makes, and what
/// they may do with it: the renderer writes the graphics memory's grants and reads and writes
/// what apps map, and the window manager only reads the documents apps print.
const LINK_MEMORY: [(&str, &str); 2] =
    [(device::GRAPHICS_MEMORY, "write"), (device::PRINT, "read")];

/// The service's channel to the kernel's process that says which app each output of Android's
/// sound plays, so each plays as that app in Windows' volume mixer, and takes the volumes the
/// user sets there.
pub const APP_AUDIO: &str = "app-audio";

pub use dsa_host_core::kernel_launch::KernelFolder;

/// The service's channel to the kernel's process that asks, when the user's memory is counted,
/// where the kernel's process and the guest's processes show memory they share, so that each
/// such page is counted once.
pub const MEMORY_VIEWS: &str = "memory-views";

/// The guest one start boots: its kernel and command line, and the memory and processors it
/// sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelGuest {
    /// The kernel `dsa-kernel.exe` runs.
    pub kernel: PathBuf,
    /// The image's initial ramdisk, which each start writes again with its own secrets.
    pub initrd: Option<PathBuf>,
    pub kernel_cmdline: String,
    /// The memory the guest sees, in MiB: this computer's, which the kernel takes from Windows
    /// only as Android uses it.
    pub memory_mb: u32,
    /// The processors the guest sees: this computer's.
    pub processors: u32,
    /// The version of the image this start boots.
    pub image_version: Option<String>,
}

/// Supplies more bootconfig lines (`key = "value"`) for each start of the guest.
pub type BootconfigSource = Box<dyn FnMut(&KernelGuest) -> String + Send>;

/// Checked before each start: the reason the guest cannot start yet, or `None`.
pub type Prerequisite = Box<dyn FnMut() -> Option<String> + Send>;

/// What one start boots: the guest, the folders of its disks, and what the bootconfig says of
/// how the image was checked.
pub struct KernelBoot {
    pub guest: KernelGuest,
    pub folders: Vec<KernelFolder>,
    pub bootconfig: String,
    /// Android's ramdisk property file (the user's device identity), when the start sets any.
    pub properties: Option<String>,
}

/// Where each start's [`KernelBoot`] comes from.
pub type KernelConfigSource = Box<dyn FnMut() -> Result<KernelBoot, String> + Send>;

/// The key of the disk Android's data is on, or why there is none, asked at each start that
/// names that disk.
pub type DataDiskKey = Box<dyn FnMut() -> Result<Secret, String> + Send>;

/// The user's folders that their Android may show, as the kernel's own folders: the kernel is
/// given every one of them at each start ([`KernelShares::folders`]), and its container is let
/// into one while the user shares it ([`KernelShares::follow`]). What is let in stays so between
/// starts, as the setting does, so a start writes no folder's access list.
pub struct KernelShares {
    /// The SID of the user whose folders they are.
    user: String,
}

impl KernelShares {
    pub fn new(user: &str) -> KernelShares {
        KernelShares {
            user: user.to_owned(),
        }
    }

    /// Each of the user's folders that their Android may show and that they have, by the name
    /// the kernel gives it.
    pub fn folders(&self) -> Vec<(String, PathBuf)> {
        let host = crate::file_share::UserFolders::new(&self.user);
        dsa_host_core::file_share::FOLDERS
            .iter()
            .filter_map(|name| {
                use dsa_host_core::file_share::ShareHost;
                let path = host.folder(name)?;
                Some((dsa_host_core::hosted_boot::shared_folder(name), path))
            })
            .collect()
    }

    /// Lets the kernel's container into each folder `sharing` shares, and out of the others.
    pub fn follow(&self, sharing: &dsa_host_core::file_share::Sharing) {
        self.set(|name| sharing.shares(name));
    }

    /// Lets the container out of every one of the user's folders, as uninstalling does.
    pub fn let_go(&self) {
        self.set(|_| false);
    }

    fn set(&self, shares: impl Fn(&str) -> bool) {
        let host = crate::file_share::UserFolders::new(&self.user);
        let container = match Container::named(KERNEL_CONTAINER) {
            Ok(container) => container,
            Err(why) => {
                eprintln!(
                    "{}: Android cannot be let into the shared folders: {why}",
                    self.user
                );
                return;
            }
        };
        for name in dsa_host_core::file_share::FOLDERS {
            use dsa_host_core::file_share::ShareHost;
            let Some(path) = host.folder(name) else {
                continue;
            };
            let (done, what) = match shares(name) {
                true => (container.admit_writing(&path), "let into"),
                false => (container.dismiss(&path), "let out of"),
            };
            if let Err(why) = done {
                eprintln!(
                    "{}: Android could not be {what} {}: {why}",
                    self.user,
                    path.display()
                );
            }
        }
    }
}

/// How long the last of the console may take to come once the kernel has ended.
const CONSOLE_DRAIN: Duration = Duration::from_secs(2);

/// Starts and stops Android's kernel process.
pub struct KernelLauncher {
    /// The user's name for it, which the log goes by.
    id: String,
    /// The SID of the user whose Android it is.
    user: String,
    config: KernelConfigSource,
    bootconfig: BootconfigSource,
    /// What Android cannot run without, which the session asks for: the user's window manager.
    prerequisite: Option<Prerequisite>,
    /// Where the data disk's key comes from: none, and a start whose image names that disk
    /// fails.
    data_disk_key: Option<DataDiskKey>,
    /// The user's folders their Android may show: none, and it shows none.
    shares: Option<KernelShares>,
    /// `dsa-kernel.exe`.
    program: PathBuf,
    /// `dsa-process.exe`, the program of each of Android's processes.
    guest_program: PathBuf,
    console_log: PathBuf,
    boot_dir: PathBuf,
    slot: GuestSlot,
    running: Option<Running>,
    /// What the last finished boot's console says, for a start that failed.
    report: Option<String>,
    /// Whether the last start got as far as running the kernel.
    started: bool,
}

struct Running {
    /// What the kernel reads: its end is the machine's power button.
    power_button: Option<File>,
    kernel: Arc<Contained>,
    watch: Arc<KernelEnd>,
    console: Arc<Mutex<ConsoleLog>>,
    /// What makes the user's sign-in for a proxy that asks for it, as long as the kernel runs.
    _signing: Signing,
    /// What lets programs of this computer connect to what Android's apps listen on over its own
    /// addresses, as other computers do, taken back when this goes.
    _reachable: Reachable,
    /// What lets the container into the folders it needs, taken back when this goes.
    _admitted: Admitted,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The folders a container was let into, which are closed to it again when this is dropped.
struct Admitted {
    container: Container,
    folders: Vec<PathBuf>,
}

impl Admitted {
    fn open(name: &str, user: &str) -> Result<Admitted, String> {
        Ok(Admitted {
            container: Container::open_for(name, user)
                .map_err(|why| format!("the container for Android could not be made: {why}"))?,
            folders: Vec::new(),
        })
    }

    fn admit(&mut self, folder: &Path, writing: bool) -> Result<(), String> {
        match writing {
            true => self.container.admit_writing(folder),
            false => self.container.admit(folder),
        }
        .map_err(|why| format!("Android could not be let into {}: {why}", folder.display()))?;
        self.folders.push(folder.to_path_buf());
        Ok(())
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        for folder in &self.folders {
            match self.container.dismiss(folder) {
                // The boot's own folder goes as soon as the kernel has read it.
                Err(why) if why.kind() == io::ErrorKind::NotFound => {}
                Err(why) => eprintln!("{} stays open to Android: {why}", folder.display()),
                Ok(()) => {}
            }
        }
    }
}

/// One boot's first files, in a folder of their own: they hold the boot's secret, and the
/// container is let into the whole folder.
struct BootFolder {
    files: Option<TransientFile>,
    folder: PathBuf,
}

impl Drop for BootFolder {
    fn drop(&mut self) {
        self.files = None;
        let _ = std::fs::remove_dir(&self.folder);
    }
}

/// The two ends of a pipe, to read from and to write to.
fn pipe() -> io::Result<(File, File)> {
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: places of this function's for two handles, which no child inherits.
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 64 * 1024) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both handles were just made and nothing else holds them.
    Ok(unsafe {
        (
            File::from_raw_handle(read.cast()),
            File::from_raw_handle(write.cast()),
        )
    })
}

/// An ID no other start has.
fn new_id() -> Result<Guid, String> {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|why| format!("no random numbers: {why}"))?;
    let number = u128::from_ne_bytes(bytes);
    Ok(Guid::new(
        number as u32,
        (number >> 32) as u16,
        (number >> 48) as u16,
        ((number >> 64) as u64).to_ne_bytes(),
    ))
}

/// The programs of the host the guest connects to, each with the pipe it listens on and what it
/// may do with the memory its connections make.
fn links(id: Guid, by_service: bool) -> Vec<KernelLink> {
    (SERVICE_DEVICES.map(|device| (device, by_service)))
        .into_iter()
        .chain(USER_DEVICES.map(|device| (device, false)))
        .map(|(device, by_service)| KernelLink {
            device,
            place: crate::pipe::pipe_path(&pipe_name(id, device)),
            by_service,
            memory: LINK_MEMORY
                .iter()
                .find(|(takes, _)| *takes == device)
                .map(|(_, access)| *access),
        })
        .collect()
}

/// The guest's socket that the host's log readers reach through the kernel's process: logd's
/// reader socket, as `--reach` gives it. A reader that falls behind loses the oldest records and
/// is told how many, rather than hold logd back. Only the service connects, and hands the
/// connection to the user's own `dsa logcat`, so no other program of the user reads the log.
fn log_reader(id: Guid) -> String {
    dsx_kernel::links::Reach {
        place: pipe_name(id, LOG_READER),
        path: LOG_READER_PATH.to_owned(),
        drops: true,
        keeper: dsx_kernel::links::Keeper::Service,
    }
    .argument()
}

/// The kernel program's arguments for one start.
#[allow(clippy::too_many_arguments)]
fn arguments(
    guest_program: &Path,
    vm: &KernelGuest,
    id: Guid,
    first_files: &Path,
    folders: &[KernelFolder],
    shared: &[(String, PathBuf)],
    by_service: bool,
    apps: Option<&Path>,
    data_disk: bool,
) -> Vec<String> {
    // The devices the kernel's process uses itself, under the names the user knows.
    let identity = dsa_host_core::IDENTITY;
    let mut names = vec![
        ("--guest-name", identity.guest.to_owned()),
        (
            "--sound-name",
            dsa_host_core::app_audio::SHARED_LABEL.to_owned(),
        ),
        ("--sound-identity", identity.desktop_id.to_owned()),
        // Each app's sound plays as that app, with the icon of its own window program.
        (
            "--app-audio",
            crate::pipe::pipe_path(&pipe_name(id, APP_AUDIO)),
        ),
        // Where the memory the guest's processes share is shown, asked when memory is counted.
        (
            "--memory-views",
            crate::pipe::pipe_path(&pipe_name(id, MEMORY_VIEWS)),
        ),
    ];
    if let Some(apps) = apps {
        names.push(("--app-programs", apps.display().to_string()));
    }
    names.push(("--icon-group", dsa_exe_resources::ICON_GROUP_ID.to_string()));
    dsa_host_core::kernel_launch::arguments(&KernelStart {
        // Each of Android's processes is DSA's own program, not the core's.
        guest_program: Some(guest_program),
        memory_mb: vm.memory_mb,
        processors: vm.processors,
        kernel: &vm.kernel,
        cmdline: &vm.kernel_cmdline,
        first_files,
        folders,
        shared,
        links: &links(id, by_service),
        // Who reads Android's log reads it from logd through the kernel, with nothing between.
        reaches: &[log_reader(id)],
        names: &names,
        data_disk,
    })
}

impl KernelLauncher {
    /// Starts the Android of the user `user` (a SID) as `process` says,
    /// reading the rest from `config` at each start.
    pub fn new(
        id: &str,
        user: &str,
        process: &KernelProcess,
        console_log: PathBuf,
        boot_dir: PathBuf,
        config: KernelConfigSource,
        bootconfig: BootconfigSource,
    ) -> KernelLauncher {
        KernelLauncher {
            id: id.to_owned(),
            user: user.to_owned(),
            config,
            bootconfig,
            prerequisite: None,
            data_disk_key: None,
            shares: None,
            program: process.program.clone(),
            guest_program: process.guest_program(),
            console_log,
            boot_dir,
            slot: GuestSlot::default(),
            running: None,
            report: None,
            started: false,
        }
    }

    /// Has the data disk's key come from `key` at each start that names that disk.
    pub fn with_data_disk_key(mut self, key: DataDiskKey) -> KernelLauncher {
        self.data_disk_key = Some(key);
        self
    }

    /// Gives the kernel the user's folders `shares` names at each start, for their Android to
    /// show while they share them.
    pub fn with_shares(mut self, shares: KernelShares) -> KernelLauncher {
        self.shares = Some(shares);
        self
    }

    /// Has the session ask `prerequisite` for what Android cannot run without: it tries to
    /// provide that, and says what is missing, if anything. Android does not start without it.
    pub fn with_prerequisite(mut self, prerequisite: Prerequisite) -> KernelLauncher {
        self.prerequisite = Some(prerequisite);
        self
    }

    /// Where the running guest is, for whoever listens for it.
    pub fn vm_id_slot(&self) -> GuestSlot {
        self.slot.clone()
    }

    fn run(&mut self, secret: &BootSecret) -> Result<Running, String> {
        let KernelBoot {
            guest: vm,
            folders,
            bootconfig: checked,
            properties,
        } = (self.config)()?;
        let id = new_id()?;
        let initrd = vm
            .initrd
            .clone()
            .ok_or_else(dsa_host_core::start_failure::no_initrd)?;
        // Android's data is never on the host's disk unencrypted: no key, no start.
        let data_disk_key = match dsa_host_core::data_disk::names_data_disk(&vm.kernel_cmdline) {
            true => Some(
                match &mut self.data_disk_key {
                    Some(key) => key(),
                    None => Err("this host keeps no such key".to_owned()),
                }
                .map_err(|why| {
                    format!("the key of the disk Android's data is on cannot be had: {why}")
                })?,
            ),
            false => None,
        };
        let own = crate::pipe::current_user_sid().map_err(|why| why.to_string())?;
        let by_service = own != self.user;
        let mut boot = BootFolder {
            files: None,
            folder: self.boot_dir.join(id.to_string()),
        };
        let first_files = boot.folder.join("first-files");
        if by_service {
            // The kernel reads it as the user, whom the service's own folder lets into nothing.
            std::fs::create_dir_all(&boot.folder)
                .map_err(|why| format!("creating {}: {why}", boot.folder.display()))?;
            crate::folder_access::protect_folder_as(
                &boot.folder,
                &crate::machine_user_folder::folder_sddl(&self.user),
            )?;
        }
        let more = checked + &(self.bootconfig)(&vm);
        boot.files = Some(write_boot_initrd(
            &initrd,
            properties.as_deref(),
            secret,
            &more,
            &first_files,
        )?);
        // The apps' window programs, whose icons their lines in the volume mixer show. Made
        // here when no app has one yet, so the kernel may read it once one does.
        let apps = crate::paths::user_root_of(&self.user)
            .map(|root| root.apps())
            .and_then(|apps| {
                std::fs::create_dir_all(&apps)
                    .map(|()| apps.clone())
                    .map_err(|why| format!("{}: {why}", apps.display()))
            });
        let apps = match apps {
            Ok(apps) => Some(apps),
            Err(why) => {
                eprintln!(
                    "{}: the apps' lines in the volume mixer show no icons: {why}",
                    self.id
                );
                None
            }
        };
        let shared = (self.shares.as_ref()).map_or_else(Vec::new, KernelShares::folders);
        let arguments = arguments(
            &self.guest_program,
            &vm,
            id,
            &first_files,
            &folders,
            &shared,
            by_service,
            apps.as_deref(),
            data_disk_key.is_some(),
        );

        let mut admitted = Admitted::open(KERNEL_CONTAINER, &self.user)?;
        // Each folder once: what is let in is taken back as often.
        let mut programs: Vec<&Path> = [
            self.program.parent(),
            self.guest_program.parent(),
            vm.kernel.parent(),
        ]
        .into_iter()
        .flatten()
        .collect();
        programs.sort();
        programs.dedup();
        for folder in programs {
            admitted.admit(folder, false)?;
        }
        admitted.admit(&boot.folder, false)?;
        for folder in &folders {
            admitted.admit(&folder.path, folder.writable)?;
        }
        if let Some(apps) = &apps {
            admitted.admit(apps, false)?;
        }
        // A proxy that asks who the user is hears it from here, with the user's rights: the
        // programs inside may not make it.
        let signing = Signing::start(&admitted.container)
            .map_err(|why| format!("the user's sign-in for proxies could not be offered: {why}"))?;
        // An app that listens is reached from this computer too (LocalSend, KDE Connect), not only
        // from other computers. Windows drops that otherwise, as it comes to a container.
        let reachable = admitted.container.reachable_from_host().map_err(|why| {
            format!("programs of this computer could not be let reach Android's apps: {why}")
        })?;

        let header = boot_header(
            SystemTime::now(),
            vm.image_version.as_deref(),
            arguments.last().map_or("", String::as_str),
        );
        let console = Arc::new(Mutex::new(ConsoleLog::begin_boot(
            &self.console_log,
            &header,
        )));
        let no_pipe = |why| format!("the kernel's console could not be made: {why}");
        let (mut printed, output) = pipe().map_err(no_pipe)?;
        let (input, mut power_button) = pipe().map_err(no_pipe)?;
        // The key is the first of the input, which the pipe holds until the kernel reads it.
        if let Some(key) = &data_disk_key {
            power_button
                .write_all(key.bytes())
                .map_err(|why| format!("the kernel's input could not be written: {why}"))?;
        }
        drop(data_disk_key);
        // The programs that listen for the guest do so before it looks for them. The kernel runs
        // in this process's session (`Container::start_into`), where they tell it they listen.
        self.slot.set(Some(GuestAddress::Kernel(
            id,
            crate::compositor::current_session(),
        )));
        let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let kernel = admitted
            .container
            .start_into(&self.program, &words, &input, &output)
            .map_err(|why| format!("{} could not be started: {why}", self.program.display()))?;
        self.slot.set_process(kernel.id());
        // The kernel's end is the only one left to write with, so reading ends when it does.
        drop((input, output));
        let kernel = Arc::new(kernel);
        let watch = Arc::new(KernelEnd::default());
        let reader = {
            let (kernel, watch, console) = (
                Arc::clone(&kernel),
                Arc::clone(&watch),
                Arc::clone(&console),
            );
            let mut boot = Some(boot);
            move || {
                let mut bytes = vec![0; 16 * 1024];
                while let Ok(read @ 1..) = printed.read(&mut bytes) {
                    // It prints once it has read its first files, and needs them no more.
                    boot = None;
                    lock(&console).record(&bytes[..read]);
                }
                let code = kernel.wait().map_err(|why| why.to_string());
                drop(boot);
                watch.ended(code);
            }
        };
        thread::Builder::new()
            .name("dsa-kernel".into())
            .spawn(reader)
            .map_err(|why| format!("nothing could read the kernel's console: {why}"))?;
        Ok(Running {
            power_button: Some(power_button),
            kernel,
            watch,
            console,
            _signing: signing,
            _reachable: reachable,
            _admitted: admitted,
        })
    }
}

impl GuestLauncher for KernelLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        if self.running.is_some() {
            return Err("Android's kernel is already running".into());
        }
        (self.report, self.started) = (None, false);
        match self.run(secret) {
            Ok(running) => {
                self.running = Some(running);
                self.started = true;
                Ok(())
            }
            Err(why) => {
                self.slot.set(None);
                Err(why)
            }
        }
    }

    fn stop(&mut self, timeout: Duration) -> Result<(), String> {
        let Some(running) = &self.running else {
            return Ok(());
        };
        running
            .kernel
            .end()
            .map_err(|why| format!("Android's kernel could not be ended: {why}"))?;
        if !running.watch.wait(timeout.max(CONSOLE_DRAIN)) {
            return Err("Android's kernel has not ended yet".into());
        }
        self.report = Some(lock(&running.console).failure_report());
        self.slot.set(None);
        self.running = None;
        Ok(())
    }

    /// The window manager takes each print document's memory on the `print` link
    /// (`LINK_MEMORY`), so nothing is shared for print documents before an app prints.
    fn prints_through_links(&self) -> bool {
        true
    }

    /// The user's window manager is the only prerequisite, and the session hears its comings
    /// and goings from the window manager itself.
    fn notify_prerequisite(&mut self, _change: dsa_host_core::session::PrerequisiteChange) -> bool {
        true
    }

    fn keeps_window_manager(&self) -> bool {
        self.prerequisite.is_some()
    }

    fn prerequisite(&mut self) -> Option<String> {
        self.prerequisite.as_mut().and_then(|check| check())
    }

    fn can_power_off(&self) -> bool {
        self.running.is_some()
    }

    /// The kernel has the image shut Android down, as a VM's shutdown driver does.
    fn ask_power_off(&mut self, _within: Duration) -> Result<(), String> {
        let running = self.running.as_mut().ok_or("no kernel runs")?;
        running.power_button = None;
        Ok(())
    }

    fn exited(&mut self) -> Option<String> {
        self.running.as_ref()?.watch.exited()
    }

    fn notify_exit(&mut self, exit: GuestExit) -> bool {
        let Some(running) = &self.running else {
            return false;
        };
        running.watch.tell(&self.id, exit);
        true
    }

    fn diagnostics(&mut self) -> Option<String> {
        self.report.clone().or_else(|| {
            let running = self.running.as_ref()?;
            Some(lock(&running.console).failure_report())
        })
    }

    fn failure_side(&mut self) -> FailureSide {
        match self.started {
            true => FailureSide::Guest,
            false => FailureSide::Host,
        }
    }

    fn vm_id(&self) -> Option<String> {
        self.slot.get().map(|address| address.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The renderer and the window manager are given the memory of the graphics memory's and
    /// the print documents' connections, so nothing of it is copied.
    #[test]
    fn pr7_the_renderer_and_the_window_manager_take_their_links_memory() {
        let id = new_id().unwrap();
        let links = links(id, true);
        for (device, access) in [(device::GRAPHICS_MEMORY, "write"), (device::PRINT, "read")] {
            let pipe = crate::pipe::pipe_path(&pipe_name(id, device));
            let link = links.iter().find(|link| link.device == device).unwrap();
            assert_eq!(link.place, pipe);
            assert!(
                !link.by_service,
                "{device} is served by the user's programs"
            );
            assert_eq!(link.memory, Some(access));
        }
        let lent = links.iter().filter(|link| link.memory.is_some());
        assert_eq!(lent.count(), 2, "no other program takes memory");
    }

    #[test]
    fn pr1_every_start_has_an_id_of_its_own() {
        assert_ne!(new_id().unwrap(), new_id().unwrap());
    }

    #[test]
    fn fr21_log_readers_reach_logd_through_the_kernel_of_this_start() {
        let id = new_id().unwrap();
        assert_eq!(
            log_reader(id),
            format!("dsa.{id}.logdr=/dev/socket/logdr,drops,service")
        );
    }
}
