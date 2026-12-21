//! `dsa-channeld`: the guest's control channel daemon, as init starts it.
//!
//!     dsa-channeld [--port <port>] [--log-port <port>] [--bootconfig <path>] [--cid <cid>]
//!     dsa-channeld --keymint-key
//!     dsa-channeld --cacerts-setup
//!     dsa-channeld --dns-redirect
//!     dsa-channeld --memory-report
//!     dsa-channeld --page-cache-files
//!     dsa-channeld --data-itable
//!     dsa-channeld --data-template <host numbers>
//!     dsa-channeld --data-space <host numbers>
//!     dsa-channeld --data-fill <host numbers>
//!
//! It reads the boot's secret from the kernel's bootconfig, connects to the host over
//! vsock, and keeps the connection, connecting again whenever it is lost. While the host
//! asks for Android's log, it reads logd and sends the records on the log port, a vsock port
//! of its own. It exits only
//! when it cannot work at all: no secret, or a host that refuses this guest for good.
//! With `--keymint-key` it only fetches KeyMint's root key from the host and exits. With
//! `--cacerts-setup` it only copies Android's system certificates into the folders init binds
//! over them, so the host's roots can be added beside them later, and exits. With
//! `--dns-redirect` (as root) it only makes the packet filter rules that send the guest's DNS
//! queries to its DNS stub match `vendor.dsa.dns`, and exits.
//! With `--memory-report` it only writes what the guest kernel's memory is made of (as root,
//! when the shell asks) and exits. With `--page-cache-files`, which the memory report runs, it
//! only writes to standard output what the page cache holds of each file and loop device, and
//! exits. With `--data-itable` (as root, before `/data` is mounted) it only gives back the
//! zeroed, unused part of `/data`'s inode tables (`ext4_groups`) and exits. With
//! `--data-template` (as root, before `/data` is mounted) it only lays the small ext4 the image
//! carries on a wiped `/data` partition, when the host gave its numbers for `/data`
//! (`data_template`), and exits. With `--data-space` (at `post-fs-data`) it only hands the
//! host's numbers for `/data` to its ext4 (`data_disk::data_space`) and exits.
//! With `--data-fill` (as root, after `/data` is mounted) it only grows `/data`'s file system to
//! its partition when the host gave no numbers for `/data` (`data_fill`), and exits.
//! Messages go to standard error, which init sends to the kernel log.

#[cfg(any(target_os = "linux", target_os = "android"))]
fn main() {
    std::process::exit(daemon::run());
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn main() {
    eprintln!("dsa-channeld runs only in the Linux guest");
    std::process::exit(2);
}

/// Writes one message line to standard error in a single write. The kernel log makes a
/// record of every write, so a line written in pieces arrives cut into pieces.
#[cfg(any(target_os = "linux", target_os = "android"))]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write;
        let line = format!("dsa-channeld: {}\n", format_args!($($arg)*));
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }};
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod daemon {
    #[cfg(target_os = "android")]
    use std::os::android::net::SocketAddrExt;
    #[cfg(target_os = "linux")]
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixStream};
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;

    use dsa_guest_channeld::adb_link::{self, AdbLink};
    use dsa_guest_channeld::arm_translation::{self, ArmTranslation, BootFacts};
    use dsa_guest_channeld::data_disk::DataDisk;
    use dsa_guest_channeld::gamepad::{uinput::Uinput, GamepadDevices};
    use dsa_guest_channeld::gapps::{self, Gapps, GuestFacts};
    use dsa_guest_channeld::key_map_touch::KeyMapTouchscreen;
    use dsa_guest_channeld::logbridge::{
        files_in, DiagnosticFiles, LogBridge, LogPackets, LogSource, PortConnector,
    };
    use dsa_guest_channeld::logd::{LogdSocket, LOGDR_SOCKET};
    use dsa_guest_channeld::router::{Peer, Router};
    use dsa_guest_channeld::su_relay::{ConfigApplier, SuRelay};
    use dsa_guest_channeld::{ChannelEvent, Credentials, RetryPolicy};
    use dsa_guest_transport::host::HostConnector;
    use dsa_guest_transport::vsock::VMADDR_CID_HOST;
    use dsa_protocol::auth::{secret_from_bootconfig, BOOTCONFIG_KEY};
    #[cfg(target_os = "android")]
    use dsa_protocol::control::MemoryReportReason;
    use dsa_protocol::control::Role;
    use dsa_protocol::handshake::{guest_connect, local_hello};
    use dsa_transport::Connector;

    /// The host's control channel port unless the command line names another. The host's
    /// configuration has the same default.
    const DEFAULT_PORT: u32 = 5000;
    /// The host's log port unless the command line names another; the host's configuration
    /// has the same default.
    const DEFAULT_LOG_PORT: u32 = 5001;
    const DEFAULT_BOOTCONFIG: &str = "/proc/bootconfig";

    /// logd's reader socket.
    struct Logd;

    struct LogdPackets(LogdSocket);

    impl LogPackets for LogdPackets {
        fn next(&mut self, timeout: std::time::Duration) -> Result<Option<Vec<u8>>, String> {
            let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
            self.0.next(millis).map_err(|e| e.to_string())
        }
    }

    impl LogSource for Logd {
        fn open(&self, request: &str) -> Result<Box<dyn LogPackets>, String> {
            LogdSocket::open(LOGDR_SOCKET, request)
                .map(|socket| Box::new(LogdPackets(socket)) as Box<dyn LogPackets>)
                .map_err(|e| format!("{LOGDR_SOCKET}: {e}"))
        }
    }

    /// What the kernel kept of the boot before, in pstore: the last kernel log of a guest that
    /// crashed, and Android's last log lines.
    struct Pstore;

    const PSTORE: &str = "/sys/fs/pstore";

    impl DiagnosticFiles for Pstore {
        /// With pstore, the guest's `/proc/meminfo` as the archive is made, so the memory
        /// snapshot has the kernel's own counts of the same moment, and `/proc/vmstat` twice,
        /// ten seconds apart, so the page cache's churn between them can be read.
        fn files(&self) -> Vec<(String, Result<Vec<u8>, String>)> {
            use dsa_guest_channeld::memory_report::vmstat_files;
            let mut files = files_in(std::path::Path::new(PSTORE), "android/pstore");
            files.push((
                "android/proc-meminfo.txt".to_string(),
                std::fs::read("/proc/meminfo").map_err(|e| format!("/proc/meminfo: {e}")),
            ));
            files.extend(vmstat_files(
                &|| std::fs::read("/proc/vmstat").map_err(|e| format!("/proc/vmstat: {e}")),
                &thread::sleep,
            ));
            files
        }

        /// Asks init for the kernel memory report (slab, vmalloc by caller, threads, page
        /// tables, what the processes read and wrote), which root writes to the kernel's log.
        /// Developer mode is not needed for this one: only this daemon may set the property.
        fn prepare(&self) -> bool {
            use dsa_guest_channeld::memory_report::SNAPSHOT_PROPERTY;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            match set_property(SNAPSHOT_PROPERTY, &now.to_string()) {
                Ok(()) => true,
                Err(why) => {
                    say!("could not ask for the kernel memory report: {why}");
                    false
                }
            }
        }

        /// The last whole kernel memory report in the kernel's log.
        fn kernel_log_files(&self, log: &[String]) -> Vec<(String, Result<Vec<u8>, String>)> {
            use dsa_guest_channeld::memory_report::{last_report, REPORT_FILE};
            let report = last_report(log).map(String::into_bytes).ok_or_else(|| {
                "no whole report in the kernel's log (init did not run it, or the log does \
                 not keep the kernel's messages)"
                    .to_string()
            });
            vec![(REPORT_FILE.to_string(), report)]
        }

        /// Unlinking a pstore file erases its record from the pstore disk. Android's init
        /// leaves the folder to system, this daemon's user, without write access (0550), so
        /// the daemon gives itself that first.
        fn delivered(&self, names: &[String]) {
            use std::os::unix::fs::PermissionsExt;
            if names.is_empty() {
                return;
            }
            let dir = std::path::Path::new(PSTORE);
            let writable = std::fs::Permissions::from_mode(0o750);
            if let Err(why) = std::fs::set_permissions(dir, writable) {
                eprintln!("dsa-channeld: {PSTORE} cannot be cleared: {why}");
                return;
            }
            for name in names {
                let Some(file) = name.strip_prefix("android/pstore/") else {
                    continue;
                };
                let path = std::path::Path::new(PSTORE).join(file);
                if let Err(why) = std::fs::remove_file(&path) {
                    eprintln!("dsa-channeld: {} was not cleared: {why}", path.display());
                }
            }
        }
    }

    struct Options {
        port: u32,
        log_port: u32,
        bootconfig: String,
        /// The host's vsock address; another only for a test over vsock loopback.
        cid: u32,
    }

    fn options() -> Result<Options, String> {
        let mut options = Options {
            port: DEFAULT_PORT,
            log_port: DEFAULT_LOG_PORT,
            bootconfig: DEFAULT_BOOTCONFIG.into(),
            cid: VMADDR_CID_HOST,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or(format!("{arg} needs a value"));
            match arg.as_str() {
                "--port" => {
                    let text = value()?;
                    options.port = text
                        .parse()
                        .map_err(|_| format!("--port {text} is not a port number"))?;
                }
                "--log-port" => {
                    let text = value()?;
                    options.log_port = text
                        .parse()
                        .map_err(|_| format!("--log-port {text} is not a port number"))?;
                }
                "--bootconfig" => options.bootconfig = value()?,
                "--cid" => {
                    let text = value()?;
                    options.cid = text
                        .parse()
                        .map_err(|_| format!("--cid {text} is not a vsock address"))?;
                }
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(options)
    }

    /// Registers the binder service the guest's clients call. Without it the daemon still
    /// holds the connection, so the host sees the guest, but no app task gets a window.
    #[cfg(target_os = "android")]
    fn serve_clients(router: &Arc<Router>) {
        match dsa_guest_channeld::binder::serve(Arc::clone(router)) {
            Ok(()) => say!(
                "serving {} to the guest's clients",
                dsa_guest_channeld::aidl::INSTANCE
            ),
            Err(why) => say!("the guest's clients cannot reach the daemon: {why}"),
        }
    }

    /// A Linux system other than Android has no servicemanager to register with.
    #[cfg(target_os = "android")]
    fn check_agent(peer: Peer) -> Result<(), String> {
        dsa_guest_channeld::binder::check_agent(peer)
    }

    /// A Linux system other than Android has no agent.
    #[cfg(not(target_os = "android"))]
    fn check_agent(_peer: Peer) -> Result<(), String> {
        Err("this system has no agent".to_string())
    }

    #[cfg(target_os = "android")]
    fn check_bluetooth_hal(peer: Peer) -> Result<(), String> {
        dsa_guest_channeld::binder::check_bluetooth_hal(peer)
    }

    /// A Linux system other than Android has no Bluetooth HAL.
    #[cfg(not(target_os = "android"))]
    fn check_bluetooth_hal(_peer: Peer) -> Result<(), String> {
        Err("this system has no Bluetooth HAL".to_string())
    }

    #[cfg(not(target_os = "android"))]
    fn serve_clients(_router: &Arc<Router>) {
        say!("no binder service off Android; only the connection runs");
    }

    /// Sets a system property through bionic, which hands it to init.
    #[cfg(target_os = "android")]
    fn set_property(name: &str, value: &str) -> Result<(), String> {
        use std::ffi::{c_char, c_int, CString};
        extern "C" {
            fn __system_property_set(name: *const c_char, value: *const c_char) -> c_int;
        }
        let (c_name, c_value) = (
            CString::new(name).map_err(|e| e.to_string())?,
            CString::new(value).map_err(|e| e.to_string())?,
        );
        // SAFETY: both are valid NUL-terminated strings that outlive the call.
        match unsafe { __system_property_set(c_name.as_ptr(), c_value.as_ptr()) } {
            0 => Ok(()),
            code => Err(format!("init refused {name}={value} ({code})")),
        }
    }

    /// Off Android there are no properties to set.
    #[cfg(not(target_os = "android"))]
    fn set_property(name: &str, _value: &str) -> Result<(), String> {
        Err(format!("there is no property {name} off Android"))
    }

    /// The daemon's side of the Google device ID exchange: the property the root helper
    /// answers through (`dsa-channeld.rc` runs it when the daemon sets the request).
    fn google_device_id_source() -> dsa_guest_channeld::google_device_id::DeviceIdSource {
        use dsa_guest_channeld::google_device_id::{DeviceIdSource, PROPERTY};
        DeviceIdSource::new(
            || read_property(PROPERTY),
            |value| {
                if let Err(why) = set_property(PROPERTY, value) {
                    say!("could not ask for the Google device ID: {why}");
                }
            },
        )
    }

    /// `--google-device-id`: says the Google Services Framework Android ID, which init runs as
    /// root in a domain of its own because the services' files are no one else's to read.
    fn google_device_id() -> i32 {
        dsa_guest_channeld::google_id_reader::run(
            std::path::Path::new(dsa_guest_channeld::google_id_reader::CHECKIN_PREFERENCES),
            &set_property,
        )
    }

    /// Tells the router once Android has finished booting. Init sets the property the daemon
    /// may read when `sys.boot_completed` is set (`dsa-channeld.rc`). The property lasts for
    /// the boot, and the daemon restarts within it, so a late look still sees it.
    #[cfg(target_os = "android")]
    fn watch_boot(router: Arc<Router>) {
        wait_for_property(c"vendor.dsa.boot_completed", |value| value == "1");
        say!("Android has finished booting");
        router.boot_completed();
    }

    /// Returns once `done` holds for the value of the property `name`, waking only when the
    /// property changes (or, while it does not exist yet, when any property changes), never on
    /// a timer.
    #[cfg(target_os = "android")]
    fn wait_for_property(name: &std::ffi::CStr, done: impl Fn(&str) -> bool) {
        wait_for_property_until(name, done, None);
    }

    /// As [`wait_for_property`], but gives up once `limit` has passed: `true` when `done`
    /// held, `false` when the time ran out first. A change of the property ends the wait at
    /// once; nothing wakes it in between.
    #[cfg(target_os = "android")]
    fn wait_for_property_until(
        name: &std::ffi::CStr,
        done: impl Fn(&str) -> bool,
        limit: Option<std::time::Duration>,
    ) -> bool {
        use std::ffi::{c_char, c_void};
        extern "C" {
            fn __system_property_find(name: *const c_char) -> *const c_void;
            fn __system_property_serial(info: *const c_void) -> u32;
            fn __system_property_area_serial() -> u32;
            fn __system_property_wait(
                info: *const c_void,
                old_serial: u32,
                new_serial: *mut u32,
                timeout: *const c_void,
            ) -> bool;
        }
        let text = name.to_string_lossy();
        let deadline = limit.map(|limit| std::time::Instant::now() + limit);
        loop {
            // The serial is taken before the value is read, so a change in between still ends
            // the wait at once. While the property does not exist, its creation changes the
            // serial of the whole area, which is taken before looking for it.
            // SAFETY: bionic's property calls, with a NUL-terminated name.
            let area = unsafe { __system_property_area_serial() };
            let info = unsafe { __system_property_find(name.as_ptr()) };
            let serial = if info.is_null() {
                area
            } else {
                // SAFETY: `info` came from bionic and lives as long as the process.
                unsafe { __system_property_serial(info) }
            };
            if done(&read_property(&text)) {
                return true;
            }
            let left = match deadline {
                None => None,
                Some(at) => match at.checked_duration_since(std::time::Instant::now()) {
                    Some(left) if !left.is_zero() => Some(libc::timespec {
                        tv_sec: left.as_secs() as libc::time_t,
                        tv_nsec: left.subsec_nanos() as libc::c_long,
                    }),
                    _ => return false,
                },
            };
            let timeout = left.as_ref().map_or(std::ptr::null(), |left| {
                left as *const libc::timespec as *const c_void
            });
            let mut changed = 0u32;
            // SAFETY: a null `info` waits on the area's serial; a null timeout waits until a
            // change, and otherwise `timeout` points at a timespec that outlives the call.
            unsafe { __system_property_wait(info, serial, &mut changed, timeout) };
        }
    }

    /// Counts a device port the host has just started listening on, where the guest's HALs
    /// wait for it (`dsa_guest_channeld::device_ports`).
    #[cfg(target_os = "android")]
    fn count_device_port(port: u32) {
        use dsa_guest_channeld::device_ports::{next_count, PROPERTY};
        let value = next_count(&read_property(PROPERTY));
        match set_property(PROPERTY, &value) {
            Ok(()) => {
                say!("the host listens on device port {port}; the HALs may connect ({value})")
            }
            Err(why) => say!("could not tell the HALs the host listens on port {port}: {why}"),
        }
    }

    /// Gives the count of the host's device ports a value when it has none, so the HALs that
    /// started before the daemon wait on it rather than on every property.
    #[cfg(target_os = "android")]
    fn start_device_port_count() {
        use dsa_guest_channeld::device_ports::{first_value, PROPERTY};
        if let Some(value) = first_value(&read_property(PROPERTY)) {
            if let Err(why) = set_property(PROPERTY, value) {
                say!("could not start the count of the host's device ports: {why}");
            }
        }
    }

    /// Off Android there is no HAL to tell.
    #[cfg(not(target_os = "android"))]
    fn count_device_port(_port: u32) {}

    #[cfg(not(target_os = "android"))]
    fn start_device_port_count() {}

    /// A Linux system other than Android has no such property.
    #[cfg(not(target_os = "android"))]
    fn watch_boot(_router: Arc<Router>) {}

    /// Tells the agent each value the property `name` takes (`agent_properties`), waking only
    /// when it changes.
    #[cfg(target_os = "android")]
    fn watch_agent_property(router: Arc<Router>, name: &'static str) {
        let Ok(c_name) = std::ffi::CString::new(name) else {
            return;
        };
        let mut last = read_property(name);
        router.agent_property(name, &last);
        loop {
            let seen = std::cell::RefCell::new(String::new());
            wait_for_property(&c_name, |value| {
                let changed = value != last;
                if changed {
                    *seen.borrow_mut() = value.to_string();
                }
                changed
            });
            last = seen.into_inner();
            router.agent_property(name, &last);
        }
    }

    /// A Linux system other than Android has no such properties.
    #[cfg(not(target_os = "android"))]
    fn watch_agent_property(_router: Arc<Router>, _name: &'static str) {}

    /// Has init start adbd (developer mode on) or stop it (`dsa-channeld.rc`). Only init may
    /// start a service; the daemon sets the property it watches.
    /// Where the kernel is a program of the host, the way from the host's adb to adbd follows.
    #[cfg(target_os = "android")]
    fn switch_adb(link: &AdbLink, on: bool) {
        link.switch(on);
        let value = if on { "1" } else { "0" };
        match set_property("vendor.dsa.adb", value) {
            Ok(()) => say!(
                "developer mode is {}",
                if on { "on: adbd starts" } else { "off" }
            ),
            Err(why) => say!("could not switch adbd for developer mode: {why}"),
        }
    }

    /// Has init shut Android down: it ends every process, unmounts /data and powers the VM
    /// off. Asked while it already does, init goes on as it was.
    #[cfg(target_os = "android")]
    fn power_off() {
        match set_property("sys.powerctl", "shutdown") {
            Ok(()) => say!("the host stops Android: init powers the VM off"),
            Err(why) => say!("could not have init power the VM off: {why}"),
        }
    }

    /// Off Android there is no init to ask, and the host's own request ends the VM.
    #[cfg(not(target_os = "android"))]
    fn power_off() {}

    /// Reads a system property through bionic; empty when it is unset.
    #[cfg(target_os = "android")]
    fn read_property(name: &str) -> String {
        use std::ffi::{c_char, c_int, CStr, CString};
        extern "C" {
            fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
        }
        /// bionic's `PROP_VALUE_MAX`.
        const VALUE_MAX: usize = 92;
        let Ok(name) = CString::new(name) else {
            return String::new();
        };
        let mut value = [0 as c_char; VALUE_MAX];
        // SAFETY: a NUL-terminated name and a buffer of the size bionic writes at most.
        unsafe { __system_property_get(name.as_ptr(), value.as_mut_ptr()) };
        // SAFETY: bionic leaves a NUL-terminated string there, empty if the property is unset.
        unsafe { CStr::from_ptr(value.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    /// A Linux system other than Android has no system properties.
    #[cfg(not(target_os = "android"))]
    fn read_property(_name: &str) -> String {
        String::new()
    }

    /// Off Android there is no adbd to switch.
    #[cfg(not(target_os = "android"))]
    fn switch_adb(_link: &AdbLink, _on: bool) {}

    /// The way from the host's adb to adbd.
    fn adb_link() -> AdbLink {
        AdbLink::new(
            Box::new(|| Ok(dsa_guest_transport::host::link("adb")?.map(UnixStream::from))),
            Box::new(|| {
                UnixStream::connect_addr(&SocketAddr::from_abstract_name(adb_link::ADBD_SOCKET)?)
            }),
        )
    }

    #[cfg(target_os = "android")]
    fn switch_su_helper(on: bool) -> Result<(), String> {
        set_property("vendor.dsa.root_elevation", if on { "1" } else { "0" })
    }

    #[cfg(not(target_os = "android"))]
    fn switch_su_helper(_on: bool) -> Result<(), String> {
        Err("Android init is not available".into())
    }

    /// Has init mount the host's folders the host shares and take the others away
    /// (`dsa-channeld.rc` runs `dsa-channeld --share-mount` as root when the property changes).
    #[cfg(target_os = "android")]
    fn switch_shares(sharing: &dsa_protocol::control::FileSharing) {
        use dsa_guest_channeld::share_mount::{property_value, PROPERTY};
        let value = property_value(sharing);
        match set_property(PROPERTY, &value) {
            Ok(()) => say!("the host's shared folders: {value}"),
            Err(why) => say!("could not have the host's folders mounted: {why}"),
        }
    }

    #[cfg(not(target_os = "android"))]
    fn switch_shares(_sharing: &dsa_protocol::control::FileSharing) {}

    /// Makes Android's system certificates hold the root certificates the host added, and no
    /// other of the host's: in the tmpfs folders `dsa-cacerts.rc` binds over Android's, so
    /// every app sees the change at once.
    #[cfg(target_os = "android")]
    fn install_host_certificates(certificates: &dsa_protocol::control::HostCertificates) {
        use dsa_guest_channeld::cacerts::Installer;
        let wanted = if certificates.enabled {
            certificates.certificates.clone()
        } else {
            Vec::new()
        };
        let report = Installer::of_system().install(&wanted);
        say!(
            "the host's root certificates: {} added, {} kept, {} taken away, {} already trusted",
            report.added.len(),
            report.kept.len(),
            report.removed.len(),
            report.already_trusted
        );
        for problem in &report.problems {
            say!("the host's root certificates: {problem}");
        }
    }

    /// Off Android there are no system certificate folders to add to.
    #[cfg(not(target_os = "android"))]
    fn install_host_certificates(_certificates: &dsa_protocol::control::HostCertificates) {}

    /// Has init hand the kernel where the memory the host shares for decoded video pictures is
    /// (`dsa-memory.rc`): only init may write the driver's parameter.
    #[cfg(target_os = "android")]
    fn map_shared_memory(region: &dsa_protocol::control::GuestSharedMemory) {
        use dsa_guest_channeld::shared_memory::{
            print_property_value, property_value, GraphicsRegions, GRAPHICS_PROPERTY,
            PRINT_PROPERTY, PROPERTY,
        };
        // The graphics memory comes as two regions, which the kernel takes in one value.
        if GraphicsRegions::is_graphics(region) {
            static GRAPHICS: std::sync::Mutex<Option<GraphicsRegions>> =
                std::sync::Mutex::new(None);
            let value = GRAPHICS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(GraphicsRegions::default)
                .take(region);
            if let Some(value) = value {
                match set_property(GRAPHICS_PROPERTY, &value) {
                    Ok(()) => say!("the host shares graphics memory: {value}"),
                    Err(why) => {
                        say!(
                            "host-visible graphics memory comes through the graphics stream: {why}"
                        )
                    }
                }
            }
            return;
        }
        if let Some(value) = print_property_value(region) {
            match set_property(PRINT_PROPERTY, &value) {
                Ok(()) => say!(
                    "the host shares {} MiB for print documents at {:#x}",
                    region.length >> 20,
                    region.guest_physical_address
                ),
                Err(why) => say!("print documents come through the control channel: {why}"),
            }
            return;
        }
        let Some(value) = property_value(region) else {
            say!(
                "the host shares memory named {:?}, which this guest does not use",
                region.name
            );
            return;
        };
        match set_property(PROPERTY, &value) {
            Ok(()) => say!(
                "the host shares {} MiB for decoded video pictures at {:#x}",
                region.length >> 20,
                region.guest_physical_address
            ),
            Err(why) => say!("decoded video pictures come through the video port: {why}"),
        }
    }

    #[cfg(not(target_os = "android"))]
    fn map_shared_memory(_region: &dsa_protocol::control::GuestSharedMemory) {}

    /// Names, from the package manager's list, the apps that see the computer's memory as the
    /// device's (the Play Store and Google Play services) in `vendor.dsa.host_memory.uids`, and
    /// the apps that see the VM's own size (DSA's agent) in `vendor.dsa.host_memory.real_uids`,
    /// again whenever one is installed or removed. Every other app sees the memory the VM may
    /// grow to. init hands the lists to the kernel (`dsa-memory.rc`), and the framework reads
    /// the kernel's parameters itself.
    ///
    /// The list is read again only when it changes: an inotify watch on it wakes the thread
    /// when the package manager writes a new one. A first boot writes the list while it boots,
    /// so a list that is not there yet is looked for again once Android has booted. Only when
    /// it cannot be watched is it read every [`POLL`](dsa_guest_channeld::host_memory::POLL).
    #[cfg(target_os = "android")]
    fn name_host_memory_apps() {
        use dsa_guest_channeld::host_memory::{
            HostMemoryApps, ListWatch, APPS, POLL, PROPERTY, REAL_SIZE_APPS, REAL_SIZE_PROPERTY,
        };
        use dsa_guest_channeld::su_relay::PACKAGES_LIST;
        let mut lists = [
            (
                HostMemoryApps::for_apps(&APPS),
                PROPERTY,
                "apps that see the computer's memory",
                "Google Play sees the memory the VM may grow to",
            ),
            (
                HostMemoryApps::for_apps(&REAL_SIZE_APPS),
                REAL_SIZE_PROPERTY,
                "apps that see the VM's own memory",
                "the agent reports the memory the VM may grow to as the guest's",
            ),
        ];
        let path = std::path::Path::new(PACKAGES_LIST);
        let mut watch: Option<ListWatch> = None;
        // Whether the list was looked for after the boot, and whether the clock was said.
        let (mut booted, mut told) = (false, false);
        loop {
            // The watch goes on before the list is read, so a change in between wakes it.
            if watch.is_none() {
                match ListWatch::new(path) {
                    Ok(made) => watch = Some(made),
                    Err(why) if why.kind() == std::io::ErrorKind::NotFound && !booted => {
                        wait_for_property(c"vendor.dsa.boot_completed", |value| value == "1");
                        booted = true;
                        continue;
                    }
                    Err(why) if !told => {
                        say!(
                            "cannot watch {PACKAGES_LIST} ({why}); it is read every {} seconds \
                             instead",
                            POLL.as_secs()
                        );
                        told = true;
                    }
                    Err(_) => {}
                }
            }
            let text = std::fs::read_to_string(PACKAGES_LIST).ok();
            for (apps, property, what, otherwise) in &mut lists {
                if let Some(value) = apps.look(text.as_deref()) {
                    match set_property(property, &value) {
                        Ok(()) => {
                            say!("{what} (uids): {value}");
                            apps.set(value);
                        }
                        Err(why) => say!("could not name the {what}, so {otherwise}: {why}"),
                    }
                }
            }
            match watch.as_mut().map(|watch| watch.wait(None)) {
                Some(Ok(_)) => {}
                // Watched again from the top; one that cannot be made falls back to the clock.
                Some(Err(why)) => {
                    say!("the watch on {PACKAGES_LIST} ended ({why}); watching it again");
                    watch = None;
                }
                None => thread::sleep(POLL),
            }
        }
    }

    /// A Linux system other than Android has no package list.
    #[cfg(not(target_os = "android"))]
    fn name_host_memory_apps() {}

    /// Waits on /data's free space watch, which the disk thread arms a step below the room
    /// /data has after each of the host's messages, and tells the host how /data stands each time
    /// the kernel says Android's writes went below it. The thread sleeps in poll until then:
    /// while Android writes nothing, Doze included, it never wakes.
    fn watch_data_free_space(router: Arc<Router>) {
        use dsa_guest_channeld::data_disk::system::{free_watch_path, FreeWatch};
        use dsa_guest_channeld::data_disk::DIR;
        let watch = match free_watch_path(std::path::Path::new(DIR))
            .and_then(|path| FreeWatch::open(&path))
        {
            Ok(watch) => watch,
            Err(why) => {
                say!(
                    "disk: cannot wait on /data's free space watch ({why}); the host is asked \
                     only at its own events"
                );
                return;
            }
        };
        loop {
            if let Err(why) = watch.wait() {
                say!("disk: the wait on /data's free space watch ended: {why}");
                return;
            }
            router.disk_free_space_taken();
        }
    }

    /// What the daemon's threads gave back, for the thread that reports the guest's memory.
    static MEMORY_REPORTS: dsa_guest_channeld::pressure::ReportRequests =
        dsa_guest_channeld::pressure::ReportRequests::new();

    /// Tells the host how much memory the guest has, so it can add memory before the guest
    /// runs out and take it back once the guest no longer needs it (see `pressure`): woken by
    /// the kernel's stall trigger, by app processes exiting and by the threads that give memory
    /// back (`MEMORY_REPORTS`), and otherwise asleep. While the guest dozes with no app window
    /// open, the host also takes a report of memory given back as the guest having settled, and
    /// empties the VM's working set of what it touched meanwhile.
    fn report_memory_pressure(router: Arc<Router>) {
        use dsa_guest_channeld::app_cgroups::system::AppCgroups;
        use dsa_guest_channeld::pressure::system::{arm_stall_trigger, KernelEvents};
        use dsa_guest_channeld::pressure::watch;
        let trigger = match arm_stall_trigger() {
            Ok((trigger, armed)) => {
                say!("memory pressure: the kernel wakes the daemon on a stall ({armed} on /proc/pressure/memory)");
                Some(trigger)
            }
            // DSA's kernel has them, so this is an image built wrong.
            Err(error) => {
                say!(
                    "WARNING: memory pressure: cannot arm a stall trigger on \
                     /proc/pressure/memory ({error}): the host does not hear that the guest is \
                     short of memory, only what it gave back"
                );
                None
            }
        };
        let exits = match AppCgroups::open() {
            Ok(mut cgroups) => {
                for why in cgroups.take_failures() {
                    say!("{why}: memory freed when that app's processes exit is reported at the next stall");
                }
                Some(cgroups)
            }
            Err(error) => {
                say!(
                    "cannot watch the apps' cgroups ({error}): memory freed when an app's \
                     processes exit is reported at the next stall"
                );
                None
            }
        };
        let mut events = match KernelEvents::new(trigger, exits, &MEMORY_REPORTS) {
            Ok(events) => events,
            Err(error) => {
                say!("WARNING: memory pressure: cannot wait for the guest's memory to change ({error}): it is not reported to the host");
                return;
            }
        };
        watch(&mut events, |report| {
            router.to_host(report.frame());
        });
        say!("WARNING: memory pressure: the wait for the guest's memory to change failed: it is no longer reported to the host");
    }

    /// This process's user, groups and SELinux context, as the kernel reports them, for a
    /// message about a file it could not read.
    fn who_am_i() -> String {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let field = |name: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_else(|| "unknown".into())
        };
        let context = std::fs::read_to_string("/proc/self/attr/current")
            .map(|text| text.trim_end_matches(['\0', '\n']).to_string())
            .unwrap_or_else(|_| "unknown".into());
        format!(
            "uid {}, gid {}, groups {}, context {context}",
            field("Uid:"),
            field("Gid:"),
            field("Groups:")
        )
    }

    /// `--keymint-key`: KeyMint's root key from the host, into the tmpfs file only KeyMint
    /// reads. init runs it once, early in boot, as KeyMint's user (`dsa-channeld.rc`).
    fn keymint_key() -> i32 {
        use dsa_guest_channeld::keymint_key::{self, Retry};
        let bootconfig = match std::fs::read_to_string(DEFAULT_BOOTCONFIG) {
            Ok(text) => Some(text),
            Err(error) => {
                say!(
                    "KeyMint's key helper cannot read {DEFAULT_BOOTCONFIG}: {error} ({})",
                    who_am_i()
                );
                None
            }
        };
        let secret = bootconfig.as_deref().and_then(secret_from_bootconfig);
        if let (Some(text), None) = (bootconfig.as_deref(), secret.as_ref()) {
            say!(
                "KeyMint's key helper read {} bytes of {DEFAULT_BOOTCONFIG}, without {BOOTCONFIG_KEY} ({})",
                text.len(),
                who_am_i()
            );
        }
        // Before the key file, which KeyMint waits for, so KeyMint finds it when it applies.
        let upgrade = bootconfig
            .as_deref()
            .is_some_and(keymint_key::unlocked_boot_keys_from_bootconfig);
        let dir = std::path::Path::new(keymint_key::DIR);
        if let Err(error) = keymint_key::store_unlocked_boot_keys(dir, upgrade) {
            say!(
                "KeyMint is not told whether it may upgrade the keys made before the images \
                 were signed ({error}); it upgrades none"
            );
        } else if upgrade {
            say!("KeyMint may upgrade the keys made before the images were signed");
        }
        let hello = local_hello(
            Role::Guest,
            concat!("dsa-channeld ", env!("CARGO_PKG_VERSION"), " (keymint)"),
        );
        let mut connector = HostConnector {
            name: "keymint",
            cid: VMADDR_CID_HOST,
            port: keymint_key::PORT,
        };
        keymint_key::run(
            &mut connector,
            &hello,
            secret.as_ref(),
            dir,
            &Retry::default(),
            &|line: &str| say!("{line}"),
        )
    }

    /// Switches the packet filter rules that send the guest's DNS queries to the stub: init
    /// runs `dsa-channeld --dns-redirect` when the property changes (`dsa-channeld.rc`).
    #[cfg(target_os = "android")]
    fn switch_dns(on: bool) {
        use dsa_guest_channeld::dns_stub::PROPERTY;
        if let Err(why) = set_property(PROPERTY, if on { "on" } else { "off" }) {
            say!("could not switch the guest's DNS to the host's resolver: {why}");
        }
    }

    /// Off Android there is no init to set the packet filter.
    #[cfg(not(target_os = "android"))]
    fn switch_dns(_on: bool) {}

    /// The guest's DNS, answered by the host's resolver: the stub on the loopback addresses,
    /// and the connection to the host's DNS port it hands each query to, past the same
    /// handshake as the control channel. The redirect to the stub is on only while the host
    /// answers, so the guest keeps its network's DNS servers otherwise.
    fn serve_dns(credentials: &Credentials, cid: u32) {
        use dsa_guest_channeld::dns_stub::{self, Stub, Tunnel};
        // Its kernel hands each program's queries to the host itself, as that program's.
        if dsa_guest_transport::host::runs_this_kernel() {
            return;
        }
        let stub = match Stub::bind(dns_stub::STUB_PORT) {
            Ok(stub) => stub,
            Err(why) => {
                say!(
                    "the DNS stub cannot listen ({why}); the guest asks its network's DNS \
                     servers"
                );
                switch_dns(false);
                return;
            }
        };
        let credentials = credentials.clone();
        let connect: Box<dns_stub::DnsConnector> = Box::new(move || {
            let mut connection = HostConnector {
                name: "dns",
                cid,
                port: dns_stub::PORT,
            }
            .connect(std::time::Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
            guest_connect(
                connection.as_mut(),
                &credentials.hello,
                &credentials.secret,
                std::time::Duration::from_secs(10),
            )
            .map_err(|e| e.to_string())?;
            Ok(connection)
        });
        let tunnel = Arc::new(Tunnel::new(connect, Box::new(switch_dns)));
        stub.serve(Arc::clone(&tunnel), Arc::new(|line: &str| say!("{line}")));
        let spawned = thread::Builder::new()
            .name("dsa-dns-host".into())
            .spawn(move || {
                let stop = AtomicBool::new(false);
                tunnel.run(&stop, &|line| say!("{line}"));
            });
        if let Err(why) = spawned {
            say!(
                "the guest's DNS cannot reach the host ({why}); it asks its network's DNS servers"
            );
            switch_dns(false);
        }
    }

    /// `--dns-redirect`: makes the packet filter send the guest's DNS queries to the stub, or
    /// stop sending them, as `vendor.dsa.dns` says. init runs it as root.
    fn dns_redirect() -> i32 {
        let run = |program: &str, args: &[String]| -> Result<(), String> {
            let output = std::process::Command::new(program)
                .args(args)
                .output()
                .map_err(|e| e.to_string())?;
            if output.status.success() {
                return Ok(());
            }
            let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if said.is_empty() {
                format!("it ended with {}", output.status)
            } else {
                said
            })
        };
        dsa_guest_channeld::dns_redirect::run(&read_property, &run, &|line| say!("{line}"))
    }

    pub fn run() -> i32 {
        // The two jobs init runs this program for besides the daemon: mounting the host's
        // folders (as root), and serving the shared storage to the host (as media_rw).
        let say_line = |line: &str| say!("{line}");
        if std::env::args().nth(1).as_deref() == Some("--su-relay") {
            return match dsa_guest_channeld::su_helper::run() {
                Ok(()) => 0,
                Err(error) => {
                    say!("su helper failed: {error}");
                    1
                }
            };
        }
        if std::env::args().nth(1).as_deref() == Some("--share-mount") {
            return dsa_guest_channeld::share_mount::run(&read_property, &say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--share-unmount") {
            return dsa_guest_channeld::share_mount::run_unmount(&say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--guest-files") {
            return dsa_guest_channeld::guest_files::run(&say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--keymint-key") {
            return keymint_key();
        }
        if std::env::args().nth(1).as_deref() == Some("--google-device-id") {
            return google_device_id();
        }
        if std::env::args().nth(1).as_deref() == Some("--dns-redirect") {
            return dns_redirect();
        }
        if std::env::args().nth(1).as_deref() == Some("--cacerts-setup") {
            use dsa_guest_channeld::cacerts::{setup, FOLDERS, ROOT};
            let problems = setup(std::path::Path::new(ROOT), &FOLDERS);
            for problem in &problems {
                say!("Android's system certificates: {problem}");
            }
            // A folder that could not be copied is not there, so init's bind of it fails and
            // Android's own folder stays in use.
            return 0;
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::ext4_groups::MODE) {
            use dsa_guest_channeld::ext4_groups::{self, system::Device};
            // Runs before /data is mounted (dsa-channeld.rc); the open fails while it is.
            return match Device::open_unmounted(ext4_groups::system::USERDATA) {
                Ok(mut device) => ext4_groups::run(Ok(&mut device), &say_line),
                Err(e) => ext4_groups::run(Err(e), &say_line),
            };
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::data_template::MODE) {
            use dsa_guest_channeld::data_template;
            use dsa_guest_channeld::ext4_groups::system::{Device, USERDATA};
            // Runs before /data is mounted (dsa-channeld.rc); the open fails while it is.
            let numbers = std::env::args().nth(2).unwrap_or_default();
            return data_template::run(
                &numbers,
                || std::fs::File::open(data_template::TEMPLATE),
                || Device::open_unmounted(USERDATA),
                &say_line,
            );
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::data_fill::MODE) {
            use dsa_guest_channeld::data_fill::{self, system::SystemData};
            // Runs after /data is mounted (dsa-channeld.rc).
            let numbers = std::env::args().nth(2).unwrap_or_default();
            return data_fill::run(&numbers, &mut SystemData, &say_line);
        }
        if std::env::args().nth(1).as_deref()
            == Some(dsa_guest_channeld::data_disk::DATA_SPACE_MODE)
        {
            use dsa_guest_channeld::data_disk::{self, system::SystemVolume};
            let numbers = std::env::args().nth(2).unwrap_or_default();
            return data_disk::data_space(&mut SystemVolume::of_system(), &numbers, &say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--memory-report") {
            return dsa_guest_channeld::memory_report::run(&say_line);
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::page_cache_files::MODE) {
            return dsa_guest_channeld::page_cache_files::run();
        }
        let options = match options() {
            Ok(options) => options,
            Err(why) => {
                say!("{why}");
                return 2;
            }
        };
        // init gives the daemon CAP_DAC_OVERRIDE for the apps' cgroups alone: the cgroup watches
        // reach a group libprocessgroup has made but not yet handed to its owner. It is taken out
        // of effect here, before any thread starts, so no thread reaches past a file's mode;
        // those calls put it in effect only around each one.
        if let Err(error) = dsa_guest_channeld::app_cgroups::system::lower_capability(
            dsa_guest_channeld::app_cgroups::system::CAP_DAC_OVERRIDE,
        ) {
            say!("cannot take CAP_DAC_OVERRIDE out of effect: {error}");
        }
        // CAP_SYS_ADMIN likewise, for one call alone: the disk trim's FITRIM, once for each
        // build, on the data disk thread.
        if let Err(error) = dsa_guest_channeld::app_cgroups::system::lower_capability(
            dsa_guest_channeld::app_cgroups::system::CAP_SYS_ADMIN,
        ) {
            say!("cannot take CAP_SYS_ADMIN out of effect: {error}");
        }
        let secret = match std::fs::read_to_string(&options.bootconfig) {
            Ok(text) => match secret_from_bootconfig(&text) {
                Some(secret) => secret,
                None => {
                    say!(
                        "{} has no {BOOTCONFIG_KEY}; the host did not start this \
                         boot, so there is nothing to connect to",
                        options.bootconfig
                    );
                    return 1;
                }
            },
            Err(error) => {
                say!("could not read {}: {error}", options.bootconfig);
                return 1;
            }
        };
        let credentials = Credentials {
            hello: local_hello(
                Role::Guest,
                concat!("dsa-channeld ", env!("CARGO_PKG_VERSION")),
            ),
            secret,
        };
        let mut connector = HostConnector {
            name: "control",
            cid: options.cid,
            port: options.port,
        };

        // The guest's clients (the agent and the hwcomposer) reach the daemon over binder.
        // Frames they send go to the host through `to_host`; the host's frames go to them.
        let (to_host, from_guest) = dsa_guest_channeld::to_host::channel();
        // The host's game controllers become uinput gamepads, whose rumble goes to the host.
        let gamepads = Arc::new(GamepadDevices::new(Box::new(Uinput), to_host.clone()));
        // Root elevation: the host's config drives the kernel's su guard, on connect and on
        // every change, and the host's decisions answer the su calls the relay holds.
        let su_relay = Arc::new(SuRelay::new());
        let su_config = ConfigApplier::of_system_with_host(
            Arc::clone(&su_relay),
            to_host.clone(),
            Box::new(switch_su_helper),
            |line| say!("{line}"),
        );
        // Until the host says otherwise, su exists for no app, whatever the image holds.
        su_config.hide_all();
        let data_disk_to_host = to_host.clone();
        // The host's key map touches on a touchscreen of their own, made now, before Android's
        // framework starts: one that came later would change every app's configuration.
        let key_map_touches = match dsa_guest_channeld::key_map_touch::uinput::make() {
            Ok(device) => Some(Arc::new(KeyMapTouchscreen::new(device))),
            Err(why) => {
                say!("could not make the key map's touchscreen ({why}); the key map touches as fingers");
                None
            }
        };
        // The mouse the host's mouse moves, made now for the same reason. Without it the
        // agent is refused, and the mouse does nothing in the guest.
        let guest_mouse = match dsa_guest_channeld::guest_mouse::uinput::make() {
            Ok(device) => Some(Arc::new(dsa_guest_channeld::guest_mouse::GuestMouse::new(
                device,
            ))),
            Err(why) => {
                say!("could not make the guest's mouse ({why}); the host's mouse does not reach Android");
                None
            }
        };
        // The keyboard the host's keys come from, made now for the same reason, and kept until
        // the daemon ends. Without it the keys still reach the apps, from the virtual keyboard.
        let _guest_keyboard = match dsa_guest_channeld::guest_keyboard::uinput::make() {
            Ok(keyboard) => Some(keyboard),
            Err(why) => {
                say!("could not make the guest's keyboard ({why}); keys come from the virtual keyboard");
                None
            }
        };
        let adb = adb_link();
        let router = Arc::new(
            Router::new(to_host, check_agent)
                .bluetooth_hal_check(check_bluetooth_hal)
                .on_developer_mode(move |on| switch_adb(&adb, on))
                .on_device_port(count_device_port)
                .on_power_off(power_off)
                .on_file_sharing(switch_shares)
                .on_host_certificates(install_host_certificates)
                .on_shared_memory(map_shared_memory)
                .on_arm_translation(Arc::new(ArmTranslation::new(
                    arm_translation::DIR,
                    BootFacts::of_system(|| read_property("ro.product.cpu.abilist")),
                )))
                .on_gapps(Arc::new(Gapps::new(
                    gapps::DIR,
                    GuestFacts::of_system(read_property),
                )))
                .on_google_device_id({
                    let source = google_device_id_source();
                    move || source.read()
                })
                // The mounts are read each time: an image mounted in place later (the Google
                // apps' or the ARM translator's) counts too.
                .on_dax_share(|pid| {
                    let pid = u32::try_from(pid).ok()?;
                    let mappings = dsa_guest_channeld::smaps::read_mappings(pid)?;
                    let mounts = dsa_guest_channeld::smaps::read_mounts();
                    Some(dsa_guest_channeld::smaps::process_shares(&mappings, &mounts).dax_kib)
                })
                .on_gamepads(gamepads)
                .on_key_map_touches(key_map_touches)
                .on_guest_mouse(guest_mouse)
                // /data as large as the host's volume, its free space the volume's.
                // Its boot trims the disk once for each build, which the build's time and
                // number name (a fingerprint can be longer than a property read returns).
                .on_data_disk(Arc::new(DataDisk::new(
                    Box::new(dsa_guest_channeld::data_disk::system::SystemVolume::of_system()),
                    dsa_guest_channeld::data_disk::build_name(
                        &read_property("ro.build.version.incremental"),
                        &read_property("ro.build.date.utc"),
                    ),
                    data_disk_to_host,
                    |line| say!("{line}"),
                )))
                .on_root_elevation(Arc::clone(&su_relay), move |config| {
                    su_config.apply(config);
                }),
        );
        let (to_guest, from_host) = mpsc::channel::<Vec<u8>>();
        // The guest's log goes on a port of its own, past the same handshake as the control
        // channel, and only while the host asks for it.
        let connect_log: Arc<PortConnector> = {
            let (credentials, cid, port) = (credentials.clone(), options.cid, options.log_port);
            Arc::new(move || {
                let mut connection = HostConnector {
                    name: "log",
                    cid,
                    port,
                }
                .connect(std::time::Duration::from_secs(10))
                .map_err(|e| e.to_string())?;
                guest_connect(
                    connection.as_mut(),
                    &credentials.hello,
                    &credentials.secret,
                    std::time::Duration::from_secs(10),
                )
                .map_err(|e| e.to_string())?;
                Ok(connection)
            })
        };
        let bridge = {
            let router = Arc::clone(&router);
            Arc::new(LogBridge::new(
                Arc::new(Logd),
                Arc::new(Pstore),
                connect_log,
                Arc::new(move || router.agent_connected()),
            ))
        };
        router.divert_diagnostics(bridge.agent_frames());
        {
            let (router, bridge) = (Arc::clone(&router), Arc::clone(&bridge));
            thread::spawn(move || {
                for frame in from_host {
                    if !bridge.from_host(&frame) {
                        router.from_host(&frame);
                    }
                }
            });
        }
        serve_clients(&router);
        serve_dns(&credentials, options.cid);
        {
            let router = Arc::clone(&router);
            thread::spawn(move || report_memory_pressure(router));
        }
        {
            let router = Arc::clone(&router);
            thread::spawn(move || watch_data_free_space(router));
        }
        {
            let router = Arc::clone(&router);
            thread::spawn(move || watch_boot(router));
        }
        for name in dsa_guest_channeld::agent_properties::WATCHED {
            let router = Arc::clone(&router);
            thread::spawn(move || watch_agent_property(router, name));
        }
        start_device_port_count();
        thread::spawn(name_host_memory_apps);
        let (events, event_rx) = mpsc::channel();
        thread::spawn(move || {
            for event in event_rx {
                match event {
                    ChannelEvent::Connected { host_build } => {
                        say!("connected to the host ({host_build})");
                        // A host that connects again, or a new host, learns the tasks the
                        // guest already has; the clients report a task only when it changes.
                        router.host_connected();
                    }
                    ChannelEvent::Lost(why) => {
                        // Nobody reads the log until a host asks again.
                        bridge.host_lost();
                        // No window of that host lifts a key map touch any more.
                        router.host_lost();
                        say!("lost the host ({why}); connecting again")
                    }
                }
            }
        });

        say!("connecting to the host on vsock port {}", options.port);
        let stop = dsa_transport::Stop::new();
        let ended = dsa_guest_channeld::run(
            &mut connector,
            &credentials,
            RetryPolicy::default(),
            &to_guest,
            &from_guest,
            &events,
            &stop,
        );
        say!("{ended}");
        1
    }
}
