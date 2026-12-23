//! Android with its kernel as a program of this Mac: the session's guest launcher where there is
//! no VM.
//!
//! A start puts `dsx-process-kernel` in the Mac's sandbox (`dsx_process::contain`) with the
//! kernel, the boot's first files and the folders of Android's disks
//! (`dsa_host_core::kernel_boot`), and names one Unix socket for each program of the Mac that
//! Android's services reach ([`dsa_host_unix::kernel_link`]): the agent's own (Android's control
//! channel, its log, KeyMint's root key, adb, the sound of each app) in the user's `kernel`
//! folder, and the window manager's (the graphics streams) where the window manager already
//! listens for the guest. The sandbox is let into those folders and nothing else. What the
//! kernel prints goes to the console log.
//!
//! Android's sound, microphone, video codecs, cameras and sensors have no socket: the kernel's
//! process uses those devices itself, as the user's own program, so macOS's privacy prompts and
//! its in-use indicators apply to it.
//!
//! The agent runs as the user whose Android it is, and so does the kernel. The disk Android's
//! data is on is encrypted by the kernel with a key made from the KeyMint root key
//! ([`dsa_host_core::data_disk`]), which the agent writes at the start of the kernel's input, the
//! only way into that process no other program has.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

use dsa_host_core::boot_initrd::{write_boot_initrd, TransientFile};
use dsa_host_core::console_record::ConsoleLog;
use dsa_host_core::host_keys::Secret;
use dsa_host_core::kernel_launch::{KernelEnd, KernelFolder, KernelLink, KernelStart};
use dsa_host_core::session::{GuestExit, GuestLauncher};
use dsa_host_core::start_failure::FailureSide;
use dsa_host_core::vsock_ports::device;
use dsa_host_unix::kernel_link::{place, KernelProcess};
use dsa_host_unix::log_reader::{kernel_guest, LOG_READER, LOG_READER_PATH};
use dsa_protocol::auth::BootSecret;
use dsx_process::contain::{Contained, Container};

/// The name of the sandbox the kernel runs in.
pub const KERNEL_CONTAINER: &str = "dsa-kernel";

/// What the agent itself serves, each as a device of the guest, and in which form.
pub const AGENT_DEVICES: [(&str, dsa_host_unix::kernel_link::Form); 5] = {
    use dsa_host_unix::kernel_link::Form::{Bytes, Messages};
    [
        (device::CONTROL, Messages),
        (device::LOG, Messages),
        (device::KEYMINT, Messages),
        (device::ADB, Bytes),
        (APP_AUDIO, Messages),
    ]
};

/// The agent's channel to the kernel's process that says which app each output of Android's
/// sound plays, and takes the volumes the user sets.
pub const APP_AUDIO: &str = "app-audio";

/// The window manager's devices of the guest, with the vsock port it listens for each on.
pub const WINDOW_MANAGER_DEVICES: [(&str, u32); 2] = [
    (
        device::GRAPHICS,
        dsa_host_core::compositor::GRAPHICS_COMMAND_PORT,
    ),
    (
        device::GRAPHICS_PROCESS,
        dsa_host_core::compositor::GRAPHICS_PROCESS_PIPE_PORT,
    ),
];

/// What one start boots.
pub struct KernelBoot {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    pub cmdline: String,
    pub version: String,
    pub memory_mb: u32,
    pub processors: u32,
    pub folders: Vec<KernelFolder>,
    /// What the bootconfig says of how the image was checked, and the rest of its lines.
    pub bootconfig: String,
    /// Android's ramdisk property file, when the start sets any.
    pub properties: Option<String>,
}

/// Where each start's [`KernelBoot`] comes from.
pub type KernelBootSource = Box<dyn FnMut() -> Result<KernelBoot, String> + Send>;

/// The key of the disk Android's data is on, or why there is none, asked at each start that
/// names that disk.
pub type DataDiskKey = Box<dyn FnMut() -> Result<Secret, String> + Send>;

/// What Android cannot run without, which the session asks for: the user's window manager.
pub type Prerequisite = Box<dyn FnMut() -> Option<String> + Send>;

/// How long the last of the console may take to come once the kernel has ended.
const CONSOLE_DRAIN: Duration = Duration::from_secs(2);

/// Where the programs of the Mac serve the guest.
#[derive(Clone)]
pub struct KernelPlaces {
    /// The folder of the agent's sockets.
    pub agent: PathBuf,
    /// The window manager's socket for each port it listens on.
    pub window_manager: fn(u32) -> PathBuf,
}

/// Starts and stops Android's kernel process.
pub struct KernelLauncher {
    /// The user's name for it, which the log goes by.
    id: String,
    boot: KernelBootSource,
    prerequisite: Option<Prerequisite>,
    data_disk_key: Option<DataDiskKey>,
    /// `dsx-process-kernel`, beside the program of the guest's processes.
    program: PathBuf,
    console_log: PathBuf,
    boot_dir: PathBuf,
    places: KernelPlaces,
    relay_dir: PathBuf,
    kernel: KernelProcess,
    running: Option<Running>,
    /// What the last finished boot's console says, for a start that failed.
    report: Option<String>,
    started: bool,
}

struct Running {
    /// The address of this start's Android.
    address: String,
    /// What the kernel reads: its end is the machine's power button.
    power_button: Option<File>,
    kernel: Arc<Contained>,
    watch: Arc<KernelEnd>,
    console: Arc<Mutex<ConsoleLog>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// One boot's first files, in a folder of their own: they hold the boot's secret, and the
/// sandbox is let into the whole folder.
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

/// The two ends of a pipe, to read from and to write to, which no program started later has.
fn pipe() -> io::Result<(File, File)> {
    let mut ends = [0; 2];
    // SAFETY: room for the two descriptors.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both were just made and nothing else holds them.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    for end in [&read, &write] {
        use std::os::fd::AsRawFd;
        // SAFETY: a descriptor of this process's.
        unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((File::from(read), File::from(write)))
}

/// An ID no other start has, for the folder of its first files.
fn new_id() -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).map_err(|why| format!("no random numbers: {why}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The links the kernel is given: the agent's sockets and the window manager's.
pub fn links(places: &KernelPlaces) -> Vec<KernelLink> {
    let agent = AGENT_DEVICES
        .iter()
        .filter(|(device, _)| *device != APP_AUDIO)
        .map(|(device, _)| (*device, place(&places.agent, device)));
    let window_manager = WINDOW_MANAGER_DEVICES
        .iter()
        .map(|(device, port)| (*device, (places.window_manager)(*port)));
    agent
        .chain(window_manager)
        .map(|(device, path)| KernelLink {
            device,
            place: path.display().to_string(),
            // The agent is the user's own program, as the kernel is: no service of the Mac's.
            by_service: false,
            // This host's kernel lends no memory of a connection yet: the renderer's messages
            // carry it.
            memory: None,
        })
        .collect()
}

/// The guest's socket that the host's log readers reach through the kernel's process: logd's
/// reader socket, as `--reach` gives it. A reader that falls behind loses the oldest records and
/// is told how many, rather than hold logd back. Only the agent, which starts the kernel,
/// connects, and passes the connection to the user's own `dsa logcat`.
fn log_reader(places: &KernelPlaces) -> String {
    dsx_kernel::links::Reach {
        place: places.agent.join(LOG_READER).display().to_string(),
        path: LOG_READER_PATH.to_owned(),
        drops: true,
        keeper: dsx_kernel::links::Keeper::Service,
    }
    .argument()
}

impl KernelLauncher {
    /// Starts the user's Android with `program`, reading the rest from `boot` at each start.
    pub fn new(
        id: &str,
        program: PathBuf,
        console_log: PathBuf,
        boot_dir: PathBuf,
        places: KernelPlaces,
        relay_dir: PathBuf,
        boot: KernelBootSource,
    ) -> KernelLauncher {
        KernelLauncher {
            id: id.to_owned(),
            boot,
            prerequisite: None,
            data_disk_key: None,
            program,
            console_log,
            boot_dir,
            places,
            relay_dir,
            kernel: KernelProcess::default(),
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

    /// Has the session ask `prerequisite` for what Android cannot run without.
    pub fn with_prerequisite(mut self, prerequisite: Prerequisite) -> KernelLauncher {
        self.prerequisite = Some(prerequisite);
        self
    }

    /// Which process is the kernel, for the agent's listeners.
    pub fn kernel_process(&self) -> KernelProcess {
        self.kernel.clone()
    }

    fn run(&mut self, secret: &BootSecret) -> Result<Running, String> {
        let boot = (self.boot)()?;
        // Android's data is never on the Mac's disk unencrypted: no key, no start.
        let data_disk_key = match dsa_host_core::data_disk::names_data_disk(&boot.cmdline) {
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
        let start = new_id()?;
        let mut first = BootFolder {
            files: None,
            folder: self.boot_dir.join(&start),
        };
        let first_files = first.folder.join("first-files");
        first.files = Some(write_boot_initrd(
            &boot.initrd,
            boot.properties.as_deref(),
            secret,
            &boot.bootconfig,
            &first_files,
        )?);
        let names = [
            ("--guest-name", dsa_host_core::IDENTITY.guest.to_owned()),
            ("--product-name", dsa_host_core::IDENTITY.product.to_owned()),
            (
                "--app-audio",
                place(&self.places.agent, APP_AUDIO).display().to_string(),
            ),
        ];
        let links = links(&self.places);
        let arguments = dsa_host_core::kernel_launch::arguments(&KernelStart {
            // The one beside the kernel program.
            guest_program: None,
            memory_mb: boot.memory_mb,
            processors: boot.processors,
            kernel: &boot.kernel,
            cmdline: &boot.cmdline,
            first_files: &first_files,
            folders: &boot.folders,
            // Android shows none of the user's folders on this kernel yet.
            shared: &[],
            links: &links,
            // Who reads Android's log reads it from logd through the kernel, with nothing between.
            reaches: &[log_reader(&self.places)],
            names: &names,
            data_disk: data_disk_key.is_some(),
        });

        let container = Container::open_for(KERNEL_CONTAINER, &crate::service::local_user())
            .map_err(|why| format!("the sandbox for Android could not be made: {why}"))?;
        let admit = |folder: &Path, writing: bool| {
            match writing {
                true => container.admit_writing(folder),
                false => container.admit(folder),
            }
            .map_err(|why| format!("Android could not be let into {}: {why}", folder.display()))
        };
        for folder in [self.program.parent(), boot.kernel.parent()]
            .into_iter()
            .flatten()
        {
            admit(folder, false)?;
        }
        admit(&first.folder, false)?;
        for folder in &boot.folders {
            admit(&folder.path, folder.writable)?;
        }
        // The kernel makes its `.listens` sockets beside the programs' own.
        for folder in [&self.places.agent, &self.relay_dir] {
            std::fs::create_dir_all(folder)
                .map_err(|why| format!("creating {}: {why}", folder.display()))?;
            admit(folder, true)?;
            // The host's programs the guest reaches answer in these alone.
            container.admit_connecting(folder).map_err(|why| {
                format!(
                    "Android could not be let connect to {}: {why}",
                    folder.display()
                )
            })?;
        }

        let header = crate::kernel_process::boot_header(
            SystemTime::now(),
            Some(&boot.version),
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
        self.kernel.starting();
        let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let kernel = match container.start_into(&self.program, &words, &input, &output) {
            Ok(kernel) => kernel,
            Err(why) => {
                self.kernel.ended();
                return Err(format!(
                    "{} could not be started: {why}",
                    self.program.display()
                ));
            }
        };
        self.kernel.started(kernel.id());
        // The kernel's end is the only one left to write with, so reading ends when it does.
        drop((input, output));
        let kernel = Arc::new(kernel);
        let watch = Arc::new(KernelEnd::default());
        let reader = {
            let (kernel, watch, console, process) = (
                Arc::clone(&kernel),
                Arc::clone(&watch),
                Arc::clone(&console),
                self.kernel.clone(),
            );
            let mut first = Some(first);
            move || {
                let mut bytes = vec![0; 16 * 1024];
                while let Ok(read @ 1..) = printed.read(&mut bytes) {
                    // It prints once it has read its first files, and needs them no more.
                    first = None;
                    lock(&console).record(&bytes[..read]);
                }
                let code = kernel.wait().map_err(|why| why.to_string());
                drop(first);
                process.ended();
                watch.ended(code);
            }
        };
        thread::Builder::new()
            .name("dsa-kernel".into())
            .spawn(reader)
            .map_err(|why| format!("nothing could read the kernel's console: {why}"))?;
        Ok(Running {
            address: kernel_guest(&start, &self.places.agent),
            power_button: Some(power_button),
            kernel,
            watch,
            console,
        })
    }
}

/// The line that opens a boot in the console log.
pub fn boot_header(time: SystemTime, image_version: Option<&str>, cmdline: &str) -> String {
    dsa_host_core::console_log::boot_header(env!("CARGO_PKG_VERSION"), time, image_version, cmdline)
}

impl GuestLauncher for KernelLauncher {
    fn start(&mut self, secret: &BootSecret) -> Result<(), String> {
        if self.running.is_some() {
            return Err("Android's kernel is already running".into());
        }
        (self.report, self.started) = (None, false);
        let running = self.run(secret)?;
        self.running = Some(running);
        self.started = true;
        Ok(())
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
        self.running = None;
        Ok(())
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
        Some(self.running.as_ref()?.address.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window_manager(port: u32) -> PathBuf {
        PathBuf::from(format!("/u/vsock/{port}.sock"))
    }

    #[test]
    fn fr48_the_kernel_reaches_the_agent_and_the_window_manager_where_they_listen() {
        let links = links(&KernelPlaces {
            agent: PathBuf::from("/u/kernel"),
            window_manager,
        });
        let control = links.iter().find(|link| link.device == device::CONTROL);
        assert_eq!(control.unwrap().place, "/u/kernel/control.sock");
        let graphics = links.iter().find(|link| link.device == device::GRAPHICS);
        assert_eq!(
            graphics.unwrap().place,
            format!(
                "/u/vsock/{}.sock",
                dsa_host_core::compositor::GRAPHICS_COMMAND_PORT
            )
        );
        // The sound of each app is a name the kernel is given, not a device of the guest.
        assert!(links.iter().all(|link| link.device != APP_AUDIO));
        assert!(links.iter().all(|link| !link.by_service));
    }

    #[test]
    fn fr21_log_readers_reach_logd_through_the_kernel() {
        let places = KernelPlaces {
            agent: PathBuf::from("/u/kernel"),
            window_manager,
        };
        assert_eq!(
            log_reader(&places),
            "/u/kernel/logdr=/dev/socket/logdr,drops,service"
        );
    }
}
