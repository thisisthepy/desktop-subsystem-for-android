//! The DSA service: the local API on a named pipe, and one Android per user behind it, each
//! with its kernel as a program of this host (`crate::kernel_process`).
//!
//! `dsa-hostd` runs this in the foreground (`serve`) or as a Windows service (`service`).
//! Each caller's SID, as Windows reports it for the pipe connection, picks the Android: the
//! first request of a user creates their session, and every later one reaches the same session.
//!
//! With `images_dir`, every Android boots the image the update store calls current, and with
//! `update` a background thread checks the signed release list and downloads new images.
//! The next start of a user's Android boots a new image on trial and goes back to the
//! previous one when it does not finish booting; users are told through the local API.
//!
//! With `update.program_list_url`, another thread checks the signed program list and
//! downloads a newer setup file, and runs it once no user's Android is running, or at
//! once on `dsa update`. Setup stops this service and starts the new one, which tells the
//! users how the update went.
//!
//! Android cannot boot without the renderer in the user's window manager, so with
//! `keep_window_manager` each user's Android waits for it: the service starts it in the user's
//! session when their Android starts, and again if it dies (`window_manager`).
//!
//! The settings users change from the settings app live in the service's own folder
//! (`settings_dir`). Turning either kind of update off there stops the checks while the
//! service runs; the render GPU is for each user's window manager, which asks for it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::android_api::AndroidService;
use dsa_host_core::android_settings::AndroidOptionsOf;
use dsa_host_core::device_identity::{BootIdentity, FileDeviceIdentities, ImageBuild};
use dsa_host_core::diagnostics::HostFile;
use dsa_host_core::direct_mapped_disk::DirectMappedImages;
use dsa_host_core::guest_display::{display_or_smallest, with_display_density, with_display_size};
use dsa_host_core::handshake::ControlHandshake;
use dsa_host_core::host_api::{PerUser, ServiceFacts, UserAndroid, UserGuests};
use dsa_host_core::host_config::{updates_config, HostConfigFile};
use dsa_host_core::input_trace::guest_traces_input;
use dsa_host_core::memory::{log_memory, HostMemory};
use dsa_host_core::power::PowerHub;
use dsa_host_core::session::Session;
use dsa_host_core::settings::SettingsStore;
use dsa_host_core::update::current::current_image;
use dsa_host_core::update::program_service::{
    ProgramStatus, ProgramUpdates, Timing, WithProgramStatus,
};
pub use dsa_host_core::update::service::Updates;
use dsa_host_core::update::service::{
    follow_waiting_image, open_updates_or_disable, run_update_checks, StoreVersions, UpdateCheck,
    UpdatingAndroid, WAITING_IMAGE_CHECK,
};
use dsa_host_core::update::store::ImageStore;
use dsa_host_core::vsock_ports::device;
use dsa_host_core::window_manager::WindowManagerKeeper;
use dsa_transport::Stop;
use dsx_files::guest_view::Guests as GuestFiles;

use crate::compositor::log::PerformanceCounterClock;
use crate::guest_address;
use crate::guest_listener::GuestBoundListener;
use crate::host_config::{local_app_data, HostConfig};
use crate::host_memory::WindowsHostMemory;
use crate::https::{UrlFetch, WinHttpFetch};
use crate::kernel_process::KernelGuest;
use crate::monitors::{recorded_density, recorded_display};
use crate::pipe::{NamedPipeListener, DEFAULT_PIPE_SDDL};
use crate::render_gpu::previous_render_gpu;
use crate::setup::SetupInstaller;
use crate::window_manager::UserWindowManager;
use dsa_host_core::clock_trace::ClockTrace;

/// Gives back the service's free heap memory and empties its working set once each time the
/// user's Android settles stopped (as [`Presence`] says), until the session is gone. What the
/// service needs again faults back in; nothing a running Android uses is touched, since none
/// runs.
///
/// The thread sleeps until the session changes state, which the session rings where it
/// changes it, or until the stop settles; the session rings once more as it goes away.
///
/// [`Presence`]: dsa_host_core::android_presence::Presence
fn trim_while_stopped(session: std::sync::Weak<Session>) {
    let changed = dsa_host_core::queue::Bell::new();
    match session.upgrade() {
        Some(session) => session.ring_on_change(&changed),
        None => return,
    }
    let mut seen = 0;
    let mut presence = dsa_host_core::android_presence::Presence::new();
    loop {
        let Some(session) = session.upgrade() else {
            return;
        };
        presence.observe(Some(session.state()), Instant::now());
        drop(session);
        if presence.release_due(Instant::now()) {
            crate::compositor::trim::give_back_minimized();
        }
        changed.wait_until(&mut seen, presence.release_at());
    }
}

/// Sizes the guest's display for the monitors the user's session recorded, and gives it the
/// main monitor's density, which every app starts at. This process runs in session 0 and
/// cannot see them itself. Without a record the display is the smallest square, so a window
/// can still be taller than the image's default display, at the density of a 100% monitor.
fn follow_monitors(guest: &mut KernelGuest, sid: &str) {
    let dir = crate::paths::user_root_of(sid)
        .ok()
        .map(|root| root.dir().to_path_buf());
    let display = dir.as_deref().and_then(recorded_display);
    let size = display.unwrap_or_else(|| display_or_smallest(None));
    guest.kernel_cmdline = with_display_size(&guest.kernel_cmdline, size);
    let density = match dir.as_deref() {
        Some(dir) => recorded_density(dir),
        None => dsa_host_core::guest_display::boot_density(None),
    };
    guest.kernel_cmdline = with_display_density(&guest.kernel_cmdline, density);
}

/// The host's logs that go in `sid`'s diagnostics: the service's own (without the lines about
/// other users), the console of that user's Android, and the logs of the processes in their
/// session. Never another user's.
pub fn host_logs_of(config: &HostConfig, sid: &str) -> Vec<HostFile> {
    let mut files = Vec::new();
    // Each host log with the older copy it moved aside to when it grew too large
    // (dsa_host_core::log_file).
    let with_old_copy = |name: &str, path: PathBuf| {
        [
            (name.to_string(), path.clone()),
            (
                dsa_host_core::log_file::old_copy_name(name),
                dsa_host_core::console_log::old_copy_path(&path),
            ),
        ]
    };
    if let Some(log) = &config.log_file {
        for (name, path) in with_old_copy("host/dsa-hostd.log", log.clone()) {
            files.push(HostFile {
                name,
                path,
                only_user: Some(sid.to_string()),
            });
        }
    }
    let user_root = crate::paths::user_root_of(sid).ok();
    // A log in the user's own folder is checked as the user (and never through a link or a
    // hard link), so the service does not open what the user pointed a link at.
    let plain_in_user_root = |path: &Path| -> bool {
        let Some(root) = user_root
            .as_ref()
            .filter(|root| crate::safe_fs::is_below(path, root.dir()))
        else {
            return true;
        };
        if std::fs::symlink_metadata(root.dir()).is_err() {
            return true;
        }
        let check = || -> bool {
            if crate::safe_fs::guard_below(root.dir(), root.dir()).is_err() {
                return false;
            }
            if let Some(folder) = path.parent() {
                if std::fs::symlink_metadata(folder).is_err() {
                    return true;
                }
            }
            crate::safe_fs::guard_files(root.dir(), &[path]).is_ok()
        };
        crate::safe_fs::as_user(sid, check).unwrap_or_else(|_| check())
    };
    if let Ok(user) = config.user_guest(sid) {
        for (name, path) in dsa_host_core::console_log::diagnostic_files(&user.console_log) {
            if plain_in_user_root(&path) {
                files.push(HostFile {
                    name: name.into(),
                    path,
                    only_user: None,
                });
            }
        }
    }
    if let Some(root) = &user_root {
        let logs = with_old_copy("host/dsa-wm.log", root.window_manager_log())
            .into_iter()
            .chain(with_old_copy(
                "host/dsa-app-window.log",
                root.app_window_log(),
            ))
            .chain([(
                "host/renderer-color-buffers.txt".to_string(),
                root.renderer_color_buffers(),
            )]);
        for (name, path) in logs {
            if plain_in_user_root(&path) {
                files.push(HostFile {
                    name,
                    path,
                    only_user: None,
                });
            }
        }
    }
    files
}

/// The system services the host gives the user's Android: the backup of its apps' data in
/// `<profile>\DSA Backup`, passkeys (checked here, made and used by Windows Hello in the user's
/// desktop session, which watches for them) and the root key of its KeyMint on its own port.
/// The backup key and the KeyMint root key are sealed in the user's DSA folder
/// (`%LOCALAPPDATA%\DSA\keys`), never on the guest's disk; the KeyMint root key by the
/// computer's TPM first. Backup is off until the user turns it on, which the service keeps in
/// its own settings folder (`settings_dir`); until then neither the backup folder nor its key
/// is made. A part that cannot be set up is logged and left unavailable, which Android reports
/// as such; the rest goes on.
fn serve_host_services(
    session: &Session,
    sid: &str,
    build: &str,
    keymint: GuestBoundListener,
    settings_dir: &Path,
) {
    use dsa_host_core::backup::{BackupService, BackupSwitch, FileSwitch, MemorySwitch};
    use dsa_host_core::host_keys::{HostKeyStore, NoKeyStore};
    use dsa_host_core::passkeys::PasskeyService;

    let keys: Arc<dyn HostKeyStore> = match crate::paths::user_root_of(sid) {
        Ok(root) => Arc::new(crate::credential_store::for_user(sid, &root.keys())),
        Err(why) => {
            eprintln!(
                "{sid}: keys: the user's DSA folder cannot be found, so no key is kept: {why}"
            );
            Arc::new(NoKeyStore(format!(
                "the folder this user's keys are kept in cannot be found ({why})"
            )))
        }
    };
    session.set_keymint_keys(Arc::clone(&keys));
    // A portable folder carries Android's data between computers: its key, sealed by the
    // last one, must be restored before Android starts here.
    session.require_keymint_key(crate::paths::portable_folder().is_some());
    // The account's sign-in is Android's lock; its credential is kept with the other keys.
    session.serve_host_lock(Arc::new(dsa_host_core::host_lock::HostLock::new(
        Arc::new(crate::host_lock::WindowsSignIn::new(sid)),
        Arc::clone(&keys),
    )));
    session.serve_keymint_port(Box::new(keymint), build);
    match crate::profile::profile_folder(sid) {
        Ok(home) => {
            let folder = dsa_host_core::backup::folder_in(&home);
            let switch: Arc<dyn BackupSwitch> = match FileSwitch::for_user(settings_dir, sid) {
                Ok(switch) => Arc::new(switch),
                Err(why) => {
                    eprintln!("{sid}: backup: the choice cannot be kept, so it is off: {why}");
                    Arc::new(MemorySwitch::default())
                }
            };
            // Made at the first backup, never before the user turns backup on, and used
            // with the user's own rights.
            let owner = sid.to_string();
            let prepare = Arc::new(move |folder: &Path| {
                crate::folder_access::prepare_backup_folder(folder, &owner)
            });
            let access_owner = sid.to_string();
            let access: dsa_host_core::backup::FileAccess =
                Arc::new(move |work: &mut dyn FnMut()| {
                    crate::safe_fs::as_user(&access_owner, work)
                });
            let made_on = crate::computer_identity::computer_name();
            session.serve_backup(Arc::new(
                BackupService::new(folder, keys, &made_on)
                    .with_switch(switch)
                    .with_prepare(prepare)
                    .with_file_access(access),
            ));
        }
        Err(why) => eprintln!("{sid}: backup: the user's backups cannot be kept: {why}"),
    }
    // The root certificates added to the computer's and the user's trust stores.
    session.serve_host_certificates(Arc::new(
        crate::host_certificates::WindowsRootStore::for_user(sid),
    ));
    session.serve_passkeys(Arc::new(PasskeyService::new(Arc::new(
        crate::https::WinHttpsGet::default(),
    ))));
}

/// The user's Android and its session, created on their first request. With `power`, the
/// session hears the computer's power from it. `images` makes the copies of the image's system
/// disk the kernel boots from. With `guest_files`, Android serves its whole file tree to the
/// file view at `\\dsx\Android`.
///
/// A configuration without a kernel process makes no Android: the reason says to install DSA
/// again ([`HostConfig::kernel_process`]).
pub fn create_user_android(
    config: &HostConfig,
    build: &str,
    sid: &str,
    updates: Option<&Updates>,
    power: Option<&PowerHub>,
    images: Option<&Arc<DirectMappedImages>>,
    guest_files: Option<&Arc<GuestFiles>>,
) -> Result<Arc<dyn UserAndroid>, String> {
    let process = config.kernel_process()?;
    let images = images
        .cloned()
        .ok_or("the service makes no copies of the system disk to boot from")?;
    let host = Host {
        config,
        build,
        sid,
        updates,
        power,
        guest_files,
    };
    let user = config.user_guest(sid).map_err(|e| e.to_string())?;
    let owner = sid.to_string();
    // Set each time a start's command line is made, which says whether the guest traces input.
    let trace_on = Arc::new(AtomicBool::new(false));
    let traced = Arc::clone(&trace_on);
    let next_boot = HostedBoot(dsa_host_core::kernel_boot::HostedBoot {
        id: user.name.clone(),
        store: host.updates.map(|updates| Arc::clone(&updates.store)),
        configured: config.configured_image_dir(),
        rules: config.image_rules(),
        images,
        // The hashes of the image's files are kept in the user's folder of the machine root,
        // which only SYSTEM and Administrators write, so each is made once per file.
        verifier: dsa_host_core::verified_boot::Verifier::built_in(Some(
            config
                .machine_root()
                .user_dir(sid)
                .join("verified-boot.json"),
        )),
        user_disks: crate::hosted_disks::user_disk_folder(&user.android_disk),
        data_disk_size_gb: user.data_disk_size_gb,
        make_sparse: crate::sparse_file::make_sparse,
        volume_bytes: crate::sparse_file::volume_bytes,
    });
    eprintln!("{}", next_boot.0.verifier.describe_key());
    let (store, key_owner) = (settings_store(config), sid.to_string());
    let keys_owner = sid.to_string();
    let data_disk_key = Box::new(move || user_data_disk_key(&keys_owner));
    // What this PC says it is, with what the user chose, read at each start: Android reads it
    // once while it boots.
    let identity = BootIdentity::new(
        Arc::new(FileDeviceIdentities::new(config.settings_dir())),
        sid,
        Arc::new(crate::computer_identity::read),
    );
    let boot_identity = Arc::clone(&identity);
    let launcher = crate::kernel_process::KernelLauncher::new(
        &user.name,
        sid,
        process,
        user.console_log,
        config.machine_root().tmp(),
        Box::new(move || {
            let mut boot = next_boot.boot()?;
            follow_monitors(&mut boot.guest, &owner);
            traced.store(
                guest_traces_input(&boot.guest.kernel_cmdline),
                Ordering::Relaxed,
            );
            boot.properties =
                Some(boot_identity.boot_properties_of_initrd(boot.guest.initrd.as_deref()));
            Ok(boot)
        }),
        Box::new(move |guest: &KernelGuest| {
            dsa_host_core::bootconfig::for_boot(
                &*store,
                &key_owner,
                guest.initrd.as_deref().and_then(std::path::Path::parent),
                &[],
                &crate::power::ComputerFacts,
                Some(u64::from(guest.memory_mb)),
            ) + &dsa_host_core::adb_keys::bootconfig(&crate::profile::adb_key_files(&key_owner))
                + dsa_host_core::adb_links::BOOTCONFIG
        }),
    )
    .with_data_disk_key(data_disk_key)
    .with_shares(crate::kernel_process::KernelShares::new(sid));
    let launcher = if config.keep_window_manager {
        let mut keeper =
            WindowManagerKeeper::new(UserWindowManager::new(sid), dsa_host_core::IDENTITY);
        launcher.with_prerequisite(Box::new(move || keeper.check(Instant::now())))
    } else {
        launcher
    };
    let guest = launcher.vm_id_slot();
    serve_android(host, launcher, guest, identity, trace_on)
}

/// What [`serve_android`] serves a user's Android with.
struct Host<'a> {
    config: &'a HostConfig,
    build: &'a str,
    sid: &'a str,
    updates: Option<&'a Updates>,
    power: Option<&'a PowerHub>,
    guest_files: Option<&'a Arc<GuestFiles>>,
}

/// The key of the disk the Android data of the user `sid` is on, when the kernel is a program
/// of this host. It comes from the KeyMint root key the user's credential store keeps, which the
/// computer's hardware seals, and is made for each use: nothing keeps it between uses.
fn user_data_disk_key(sid: &str) -> Result<dsa_host_core::host_keys::Secret, String> {
    let root = crate::paths::user_root_of(sid)
        .map_err(|why| format!("the user's DSA folder cannot be found ({why})"))?;
    let keys: Arc<dyn dsa_host_core::host_keys::HostKeyStore> =
        Arc::new(crate::credential_store::for_user(sid, &root.keys()));
    let root = dsa_host_core::keymint_root::root_key(&keys)?;
    Ok(dsa_host_core::data_disk::data_disk_key(&root))
}

/// What each start of a user's Android boots ([`dsa_host_core::kernel_boot`]), with the whole of
/// this computer's memory and processors, which the kernel takes from Windows only as Android
/// uses them.
struct HostedBoot(dsa_host_core::kernel_boot::HostedBoot);

impl HostedBoot {
    fn boot(&self) -> Result<crate::kernel_process::KernelBoot, String> {
        let image = self.0.boot()?;
        // The guest sees this computer's memory and processors as its own. The kernel's memory
        // is an address range it gives pages to only as they are used, so all of it is offered.
        let memory_kb =
            dsx_memory::host_facts::HostFacts::physical_memory_kb(&crate::power::ComputerFacts)
                .ok_or("Windows does not say how much memory this computer has")?;
        let guest = KernelGuest {
            kernel: image.kernel,
            initrd: image.initrd,
            kernel_cmdline: image.cmdline,
            memory_mb: u32::try_from(memory_kb / 1024).unwrap_or(u32::MAX),
            // Every processor of every group, as the kernel's process starts them.
            processors: u32::try_from(dsx_kernel::processors::count()).unwrap_or(u32::MAX),
            image_version: Some(image.version),
        };
        Ok(crate::kernel_process::KernelBoot {
            guest,
            folders: image.folders,
            bootconfig: image.bootconfig,
            // The device identity, which the start fills in for its user.
            properties: None,
        })
    }
}

/// Runs a user's Android, which `launcher` starts and which is at `guest` while it runs, with
/// everything the service does for it.
fn serve_android(
    host: Host<'_>,
    launcher: impl dsa_host_core::session::GuestLauncher,
    guest: crate::guest_listener::GuestSlot,
    boot_identity: Arc<BootIdentity>,
    trace_on: Arc<AtomicBool>,
) -> Result<Arc<dyn UserAndroid>, String> {
    let Host {
        config,
        build,
        sid,
        updates,
        power,
        guest_files,
    } = host;
    // What the guest asks the service itself for, each as a device of its kernel: in the
    // protocol's messages, or as plain bytes.
    let served_as = |device: &'static str, form: guest_address::Form| {
        let (slot, user) = (guest.clone(), sid.to_owned());
        GuestBoundListener::new(
            guest.clone(),
            Box::new(move |guest| {
                guest_address::listen_as_service(&slot, &user, guest, device, form)
            }),
        )
    };
    let served = |device| served_as(device, guest_address::Form::Messages);
    let listener = served(device::CONTROL);
    let log_listener = served(device::LOG);
    // Where the guest's control daemon asks for KeyMint's root key, each boot.
    let keymint_listener = served(device::KEYMINT);
    let session_config = config.session_config();
    let handshake = ControlHandshake::new(build, session_config.connect_timeout);
    let session = Session::new(launcher, Box::new(listener), handshake, session_config);
    // The PC's name becomes the guest's device name.
    session.set_device_name_source(Arc::new(move || boot_identity.device_name()));
    // The host cannot open a socket of the guest: what the host reaches in it, the guest
    // connects to through its kernel.
    let links = dsa_host_core::adb_links::AdbLinks::start(Box::new(served_as(
        device::ADB,
        guest_address::Form::Bytes,
    )))
    .map_err(|why| format!("adb's connections cannot be taken: {why}"))?;
    session.set_adb_connect(Arc::new(move |_| links.take(Duration::from_secs(5))));
    // Its whole file tree, which the file view at \\dsx\Android shows.
    if let Some(files) = guest_files {
        session.set_android_files_location(dsx_files::guest_view::host::LOCATION);
        let listener = served_as(device::FILES, guest_address::Form::Bytes);
        if let Err(why) = files.take_from(sid, Box::new(listener)) {
            eprintln!("{sid}: Android's files cannot be shown at \\\\dsx\\Android: {why}");
        }
    }
    // The user's folders are the kernel's own, used with the user's rights while they share
    // them: no file server is in between.
    let shares = crate::kernel_process::KernelShares::new(sid);
    session.share_through_the_kernel(
        dsa_host_core::file_share::LOCATION.to_owned(),
        Arc::new(move |sharing| shares.follow(sharing)),
    );
    // Its apps' connections are this computer's own, so Android shows them the same one.
    if let Err(why) = session.follow_host_connection(sid) {
        eprintln!("{sid}: Android cannot show this computer's connection: {why}");
    }
    session.names_are_the_processes();
    // The kernel's process plays each app's sound as that app in the volume mixer, and hears
    // from here which app each output plays.
    let player = served_as(
        crate::kernel_process::APP_AUDIO,
        guest_address::Form::Messages,
    );
    session.serve_app_audio_player(Box::new(player), build);
    // The kernel's process says, when the user's memory is counted, where it and the guest's
    // processes show memory they share, so each such page is counted once.
    let views = served_as(
        crate::kernel_process::MEMORY_VIEWS,
        guest_address::Form::Messages,
    );
    let user = sid.to_owned();
    session.serve_memory_views(
        Box::new(views),
        build,
        Arc::new(move |connection| crate::host_memory::ANSWERERS.add(&user, connection)),
    );
    // Developer mode's port is attached to the user's own adb server, and advertised over
    // mDNS on the loopback address, so adb finds it without `adb connect`.
    session.set_adb_server(crate::adb_discovery::adb_server_of(sid));
    session.set_adb_server_starts(crate::adb_discovery::adb_server_starts_of(sid));
    session.set_adb_advertise(crate::adb_discovery::advertiser());
    session.serve_log_port(Box::new(log_listener), build);
    // The clock lines go to the service's log, beside the guest's console log.
    let user_name = sid.to_string();
    session.set_clock_trace(Some(ClockTrace::new(
        trace_on,
        Arc::new(PerformanceCounterClock),
        Arc::new(move |line: &str| eprintln!("{user_name}: {line}")),
    )));
    // An app's su call is decided by the user's settings, and asked of the computer's
    // administrator through UAC under the app's own name and icon; each decision goes to this
    // log. While a screen reader runs in the user's session the prompt has longer, as hearing
    // it read out takes longer than reading it; that is asked as each prompt opens.
    // The owner check runs in the user's session, so the service takes it only as proof it
    // verifies itself: a Windows Hello signature of its challenge, checked against the
    // account's public key kept in the service's settings, or the account's credentials,
    // checked with Windows' logon.
    let reader_sid = sid.to_string();
    let root_store = settings_store(config);
    session.set_root_approval(Arc::new(
        dsa_host_core::root_approval::RootApproval::new(
            sid,
            Arc::clone(&root_store),
            Arc::new(crate::root_approval::UacPrompt::new(sid)),
            dsa_host_core::root_approval::service_log(),
        )
        .with_owner_keys(Arc::new(crate::root_approval::WindowsOwnerKeys), root_store)
        .with_screen_reader(Arc::new(move || {
            crate::root_approval::screen_reader_running(&reader_sid)
        })),
    ));
    serve_host_services(
        &session,
        sid,
        build,
        keymint_listener,
        &config.settings_dir(),
    );
    // A computer that runs no hypervisor cannot start Android at all: the status says so, and
    // how to turn virtualization on, before the user's first start is refused for it. Once the
    // service has read what keeps the hypervisor off, it names only that.
    if hypervisor_present() == Some(false) {
        let why = dsa_host_core::start_failure::HYPERVISOR_NOT_RUNNING;
        session.report_host_unready(&match crate::host_virtualization::reading_at_start() {
            Some(reading) => dsa_host_core::host_virtualization::with_reading(why, &reading),
            None => why.to_string(),
        });
    }
    let session = Arc::new(session);
    if let Some(power) = power {
        power.attach(&session);
    }
    // Once this user's Android has stopped, the buffers the service filled for it (its
    // console, its streams, its files) are free but stay committed in the heap and resident in
    // the working set: they go back, once for each stop.
    {
        let (watched, user_name) = (Arc::downgrade(&session), sid.to_string());
        if let Err(error) = std::thread::Builder::new()
            .name("dsa-idle-trim".into())
            .spawn(move || trim_while_stopped(watched))
        {
            eprintln!(
                "{user_name}: memory: cannot give back memory while Android is stopped: {error}"
            );
        }
    }
    // The guest's display refreshes as fast as the user's fastest monitor, which their session
    // records; energy saver, which comes with the power, caps it at 60 Hz.
    let (watched, owner) = (Arc::downgrade(&session), sid.to_string());
    if let Err(error) = std::thread::Builder::new()
        .name("dsa-monitor-refresh".into())
        .spawn(move || {
            dsa_host_core::guest_refresh::follow_monitors(
                watched,
                || {
                    crate::paths::user_root_of(&owner)
                        .map(|root| root.dir().to_path_buf())
                        .ok()
                        .and_then(|dir| crate::monitors::recorded_refresh(&dir))
                },
                dsa_host_core::guest_refresh::MONITOR_POLL,
            )
        })
    {
        eprintln!("{sid}: display: cannot follow the monitors' refresh rate: {error}");
    }
    // Each time a task's window opens, the session reads the monitors the user's session
    // recorded, and the guest's display grows when they need more of it.
    let owner = sid.to_string();
    session.set_monitor_source(Arc::new(move || {
        crate::paths::user_root_of(&owner)
            .map(|root| root.dir().to_path_buf())
            .ok()
            .and_then(|dir| crate::monitors::recorded_monitors(&dir))
    }));
    Ok(match updates {
        None => session as Arc<dyn UserAndroid>,
        Some(updates) => {
            let android = Arc::new(UpdatingAndroid {
                session,
                store: Arc::clone(&updates.store),
                notices: Arc::clone(&updates.notices),
                boot_timeout: updates.boot_timeout,
                trial_running: Arc::clone(&updates.trial_running),
                rollback: Default::default(),
                image_restart: Default::default(),
                check_now: Arc::clone(&updates.check_now),
            });
            // An image downloaded while the user's Android runs is applied by restarting it.
            follow_waiting_image(&android, WAITING_IMAGE_CHECK);
            android as Arc<dyn UserAndroid>
        }
    })
}

/// Starts the maker of the system disks the kernel boots from: it keeps the uncompressed copy of
/// the current image's system disk in the machine's `kernel-disks` folder, made in the
/// background after the image was installed or downloaded and checked.
fn start_kernel_disks(
    config: &HostConfig,
    updates: Option<&Updates>,
    build: &str,
) -> Arc<DirectMappedImages> {
    let log_build = build.to_string();
    crate::hosted_disks::start(
        &config.machine_root().kernel_disks(),
        dsa_host_core::direct_mapped_disk::worker::current_image(
            updates.map(|u| Arc::clone(&u.store)),
            config.system_image.clone(),
        ),
        Arc::new(move |line: &str| eprintln!("{log_build}: {line}")),
    )
}

/// Clears what earlier runs left in the machine's `tmp` folder and makes sure only SYSTEM and
/// Administrators can write there. Problems are logged; Android then fails to start with the
/// reason, rather than the service.
fn prepare_machine_tmp(config: &HostConfig, build: &str) {
    let tmp = config.machine_root().tmp();
    for why in crate::paths::clear_tmp(&tmp) {
        eprintln!("{build}: {why}");
    }
    if let Err(why) = std::fs::create_dir_all(&tmp) {
        eprintln!("{build}: creating {}: {why}", tmp.display());
        return;
    }
    if let Err(why) = crate::folder_access::protect_folder_as(&tmp, crate::paths::MACHINE_TMP_SDDL)
    {
        eprintln!("{build}: {why}");
    }
}

/// Removes what releases that ran Android in a VM left and nothing uses now: in the machine's
/// folder, and beside each disk kept in a folder only the service writes (a configured
/// `data_dir`). See [`crate::vm_leftovers`].
fn remove_vm_leftovers(config: &HostConfig, build: &str) {
    for note in crate::vm_leftovers::remove_machine_leftovers(&config.machine_root()) {
        eprintln!("{build}: {note}");
    }
    for (sid, _) in crate::profile::profiles() {
        let Ok(user) = config.user_guest(&sid) else {
            continue;
        };
        if user.disk_in_profile {
            continue;
        }
        for file in crate::vm_leftovers::leftovers_beside(&user.android_disk) {
            match std::fs::remove_file(&file) {
                Ok(()) => eprintln!(
                    "{build}: removed {}, which only Android's VM used",
                    file.display()
                ),
                Err(why) if why.kind() == std::io::ErrorKind::NotFound => {}
                Err(why) => eprintln!(
                    "{build}: {}, which only Android's VM used, stays: {why}",
                    file.display()
                ),
            }
        }
    }
}

/// Earlier releases turned the traces on with empty files named `input-trace` and
/// `resize-trace` in the machine's DSA folder and in each user's. A file that is there turns
/// its trace setting on, and goes once the setting is saved; if it cannot be saved the files
/// stay, to be taken over at the next start.
fn take_old_trace_markers(config: &HostConfig, store: &dyn SettingsStore, build: &str) {
    use crate::paths::{default_local_app_data, old_trace_markers, UserRoot};
    let mut markers = config.machine_root().old_trace_markers().to_vec();
    for (sid, profile) in crate::profile::profiles() {
        let local = local_app_data(&sid).unwrap_or_else(|_| default_local_app_data(&profile));
        markers.extend(UserRoot::in_local_app_data(&local).old_trace_markers());
    }
    let old = old_trace_markers(&markers);
    if old.found.is_empty() {
        return;
    }
    let mut machine = store.machine();
    machine.input_trace |= old.input_trace;
    machine.resize_trace |= old.resize_trace;
    if let Err(why) = store.set_machine(machine) {
        eprintln!("{build}: the trace switch files stay, the settings could not be saved: {why}");
        return;
    }
    for marker in &old.found {
        // A marker in a user's folder is removed as itself, never through a link.
        match crate::safe_fs::remove_plain_file(marker) {
            Ok(_) => eprintln!(
                "{build}: {} is now the trace setting, and the file is removed",
                marker.display()
            ),
            Err(why) => eprintln!("{build}: removing {}: {why}", marker.display()),
        }
    }
}

/// Moves the add-on disk of every user whose Android disk is in their profile out of their folder
/// into the machine's, and removes the pstore disk of their VM (see [`crate::machine_user_folder`]), then checks the
/// images on each add-on disk at low priority, so their first start need not.
fn move_user_disks(config: &HostConfig, build: &str) {
    let users: Vec<String> = crate::profile::profiles()
        .into_iter()
        .map(|(sid, _)| sid)
        .filter(|sid| crate::paths::is_sid(sid))
        .filter(|sid| {
            config
                .user_guest(sid)
                .is_ok_and(|user| user.disk_in_profile)
        })
        .collect();
    let machine = config.machine_root();
    for sid in &users {
        move_disks_of(&machine, sid, build);
    }
    let config = config.clone();
    let worker_build = build.to_string();
    let spawned = thread::Builder::new()
        .name("dsa-addon-check".into())
        .spawn(move || {
            let _ = crate::background_thread::lower_this_thread();
            for sid in users {
                if let Ok(user) = config.user_guest(&sid) {
                    let disk = dsa_host_core::addon_disk::AddonDisk::new(
                        user.addon_disk,
                        dsa_host_core::addon_disk::Format::Vhd,
                    );
                    if disk.path().exists() {
                        let intact = disk.verify();
                        eprintln!(
                            "{worker_build}: {sid}: the add-on disk is checked; {} intact images",
                            intact.len()
                        );
                    }
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("{build}: the add-on disks are checked at each start instead: {error}");
    }
}

/// Moves every user's DSA folder to the location the installer recorded, when it differs from
/// the one last applied. It runs as the service starts, before any user's Android does: an
/// installation that changes the location stops the service, and so Android, first. While
/// it moves, the service tells the service manager its start goes on after every file and every
/// 64 MiB copied, so a move across drives never runs past the start's wait hint.
fn move_user_data_folders(config: &HostConfig, build: &str) {
    let current = match crate::paths::UserDataLocation::recorded() {
        Ok(location) => location,
        Err(why) => {
            eprintln!("{build}: the users' DSA folders stay where they are: {why}");
            return;
        }
    };
    let users: Vec<String> = crate::profile::profiles()
        .into_iter()
        .map(|(sid, _)| sid)
        .filter(|sid| crate::paths::is_sid(sid))
        .collect();
    for note in crate::user_data_folder::apply_change(
        &config.machine_root(),
        &current,
        &users,
        &crate::paths::user_folder_of,
    ) {
        eprintln!("{build}: {note}");
    }
}

/// Moves one user's add-on disk out of their folder, as [`move_user_disks`] does.
fn move_disks_of(machine: &crate::paths::MachineRoot, sid: &str, build: &str) {
    let Ok(root) = crate::paths::user_root_of(sid) else {
        return;
    };
    for note in crate::machine_user_folder::migrate_disks(machine, &root, sid) {
        eprintln!("{build}: {sid}: {note}");
    }
}

/// The folder of the image a user's Android starts from next, which holds its `image.json`.
fn current_image_dir(
    config: &HostConfig,
    images: Option<&ImageStore>,
) -> Option<std::path::PathBuf> {
    // Without an update store the image is the one the configuration names.
    let configured = config.configured_image_dir();
    Some(current_image(images, configured.as_deref()).ok()?.dir)
}

/// The build of the image a user's Android starts from next, from its `image.json`.
fn current_image_build(config: &HostConfig, images: Option<&ImageStore>) -> Option<ImageBuild> {
    ImageBuild::from_image_dir(&current_image_dir(config, images)?)
}

/// The render GPU a user chose in their own `compositor.json` before they first saved
/// settings, found by their SID.
fn previous_gpu_of_sid() -> dsa_host_core::settings::PreviousRenderGpu {
    Box::new(|sid: &str| {
        crate::profile::local_app_data(sid)
            .ok()
            .and_then(|dir| previous_render_gpu(&dir))
    })
}

/// The settings in the service's own folder. A user who has never saved settings starts
/// from the render GPU in their own `compositor.json`, if they chose one there. A computer
/// whose settings record no release channel yet is on the channel of the installer that put
/// DSA here.
fn settings_store(config: &HostConfig) -> Arc<dyn SettingsStore> {
    dsa_host_core::host_config::settings_store(
        config.settings_dir(),
        Some(config.installer_channel(crate::VERSION)),
        Some(previous_gpu_of_sid()),
    )
}

/// [`settings_store`], with the release channel recorded first when the settings record none
/// yet: the installer's, so that every later upgrade keeps it.
fn service_settings_store(config: &HostConfig, build: &str) -> Arc<dyn SettingsStore> {
    dsa_host_core::host_config::service_settings_store(
        config.settings_dir(),
        config.installer_channel(crate::VERSION),
        Some(previous_gpu_of_sid()),
        build,
    )
}

/// Whether a hypervisor runs on this computer, as the processor tells Windows: once Hyper-V is
/// up, Windows itself runs on it, and CPUID leaf 1 sets bit 31 of ECX (what
/// `Win32_ComputerSystem.HypervisorPresent` reports too). It reads no service and takes no
/// time, so the service asks it at its start and for each user's Android. `None` where the
/// processor has no such bit to read (ARM64); the kernel's own answer at the first start says it
/// there.
pub fn hypervisor_present() -> Option<bool> {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: every x86_64 processor has CPUID leaf 1. Newer toolchains take the call as
        // safe, hence the allowance.
        #[allow(unused_unsafe)]
        let leaf = unsafe { std::arch::x86_64::__cpuid(1) };
        Some(leaf.ecx & (1 << 31) != 0)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        None
    }
}

/// Whether this host runs by hand beside an installation rather than as the installed service.
/// The installed service runs as SYSTEM (`S-1-5-18`), whatever its configuration says: an
/// installation on the kernel process names a kernel process just as a host run by hand does.
/// An account that cannot be read counts as beside, so the users' folders and disks are left
/// to the installed service.
pub fn runs_beside_installation(account_sid: Option<&str>) -> bool {
    account_sid != Some("S-1-5-18")
}

/// Serves the local API until `stop` is set, then stops every user's Android.
pub fn serve(config: HostConfig, build: &str, stop: Stop) -> Result<(), String> {
    // A service, yet every pointer event passes through this process.
    if let Err(why) = crate::scheduling::raise_this_process() {
        eprintln!("{why}");
    }
    serve_local_api(config, build, stop)
}

/// [`serve`] once the process is set up.
fn serve_local_api(config: HostConfig, build: &str, stop_signal: Stop) -> Result<(), String> {
    // The workers below read the flag between pieces of work; the local API's accept is
    // ended by `stop_signal` itself, at once.
    let stop = stop_signal.shared_flag();
    let sddl = config.pipe_sddl.as_deref().unwrap_or(DEFAULT_PIPE_SDDL);
    let listener = NamedPipeListener::bind(&config.pipe_name, sddl)
        .map_err(|e| format!("opening the pipe {:?}: {e}", config.pipe_name))?;
    eprintln!(
        "{build}: serving the local API on \\\\.\\pipe\\{}",
        config.pipe_name
    );
    // The pipe is there now: a client waiting for the service to start learns of it, and its
    // connection is answered once the service is ready.
    crate::scm::report_listening();
    // Every user's Android shuts down at once, and the service's own end comes after it.
    let grace = Duration::from_secs(config.stop_timeout_secs + 15);
    crate::scm::allow_shutdown_time(grace + Duration::from_secs(30));
    if config.test_package {
        eprintln!(
            "{build}: this is a TEST PACKAGE made to check the installer: its kernel and \
             graphics library are empty stand-ins and Android cannot run from it. Install \
             the real package instead"
        );
    }
    for note in &config.package_notes {
        eprintln!("{build}: {note}");
    }
    if config.kernel_process.is_none() {
        eprintln!("{build}: {}", crate::host_config::NO_KERNEL_PROCESS);
    }
    // Run by hand beside an installation, as a user and not as SYSTEM: the users' folders and
    // disks are the installation's, and the folder for a start's files is this user's to write.
    let beside_installation =
        runs_beside_installation(crate::account::current_user_sid().ok().as_deref());
    if beside_installation {
        for why in crate::paths::clear_tmp(&config.machine_root().tmp()) {
            eprintln!("{build}: {why}");
        }
    } else {
        move_user_data_folders(&config, build);
        prepare_machine_tmp(&config, build);
        remove_vm_leftovers(&config, build);
    }
    let store = service_settings_store(&config, build);
    // Group Policy wins over what users choose, and is followed without a restart.
    let org_policy = dsa_host_core::org_policy::OrganizationPolicy::follow(
        &dsa_host_core::android_policy::ENTRIES,
        Arc::new(crate::org_policy::GroupPolicy),
    );
    let store: Arc<dyn SettingsStore> = Arc::new(dsa_host_core::org_policy::ManagedSettings::new(
        store,
        Arc::clone(&org_policy),
    ));
    // A store that cannot be opened turns image updates off; Android still starts from the
    // image it has, and the reason is shown with the Android version.
    let preset_dir = installer_preset_dir();
    let (updates, updates_disabled) = match open_updates_or_disable(
        dsa_host_core::update::service::UpdatesConfig {
            preset_dir: preset_dir.as_deref(),
            ..updates_config(&config)
        },
        build,
    ) {
        Ok(updates) => (updates, None),
        Err(disabled) => (None, Some(disabled)),
    };
    // Whether this computer can run Android's processes at all, read once: a hypervisor does not come or go
    // without a restart of the computer.
    let hypervisor = hypervisor_present();
    if hypervisor == Some(false) {
        eprintln!(
            "{build}: {}; Android cannot start until virtualization is turned on in the \
             computer's firmware, the Windows feature Windows Hypervisor Platform is on, and the \
             boot configuration does not turn the hypervisor off (hypervisorlaunchtype); \
             reading which of them it is",
            dsa_host_core::start_failure::HYPERVISOR_NOT_RUNNING
        );
        // Without waiting: WMI can take seconds, and the service answers meanwhile.
        crate::host_virtualization::read_in_background();
    }
    // Images an older build blamed for this computer's fault are tried again once it runs a
    // hypervisor.
    if let Some(line) = updates.as_ref().and_then(|updates| {
        dsa_host_core::update::service::retry_host_failures(
            &updates.store,
            hypervisor != Some(false),
        )
    }) {
        eprintln!("{build}: {line}");
    }
    let image_updates_available = updates.is_some() && config.image_updates_available();
    let kernel_disks = start_kernel_disks(&config, updates.as_ref(), build);
    if let (Some(updates), Some(settings)) = (&updates, config.update.clone()) {
        let check = UpdateCheck {
            settings,
            updates: updates.clone(),
            store: Arc::clone(&store),
            build: build.to_string(),
            // A new image was downloaded and checked: the system disk the kernel boots from is
            // made now, in the background, before the next start of Android needs it.
            on_new_image: Some({
                let images = Arc::clone(&kernel_disks);
                Box::new(move || images.kick()) as Box<dyn Fn() + Send>
            }),
        };
        let stop = Arc::clone(&stop);
        if let Err(error) = thread::Builder::new()
            .name("dsa-updates".into())
            .spawn(move || run_update_checks(check, &WinHttpFetch::default(), stop))
        {
            eprintln!("{build}: starting the update check failed: {error}");
        }
    }
    let program = match config.program_settings(crate::VERSION) {
        Ok(program) => program,
        Err(error) => {
            eprintln!("{build}: program updates disabled: {error}");
            None
        }
    };
    let facts = ServiceFacts {
        version: crate::VERSION.into(),
        log_dir: config
            .log_dir()
            .map(|dir| dir.to_string_lossy().into_owned()),
        program_updates_available: program.is_some() && config.program_updates_available(),
        update_channel_available: program.is_some() && config.program_updates_available(),
        image_updates_available,
        guest_version: config
            .bundled_image
            .as_ref()
            .or(config.first_image.as_ref())
            .map(|image| image.version.clone()),
    };
    // With an update store the image the next start boots is the store's current one, which
    // an update changes while the service runs.
    let android_version: Option<dsa_host_core::host_api::AndroidVersionSource> =
        updates.as_ref().map(|updates| {
            let store = Arc::clone(&updates.store);
            Arc::new(move || store.installed_version())
                as dsa_host_core::host_api::AndroidVersionSource
        });
    let program_status = Arc::new(ProgramStatus::default());
    // Every user's Android follows the computer's power.
    let power = Arc::new(PowerHub::new(dsa_host_core::IDENTITY.guest));
    // The memory log writes a line for each report of a guest's memory, and none while
    // nothing is reported.
    let memory_reports = dsa_host_core::queue::Bell::new();
    power.ring_on_memory_moments(dsa_host_core::memory::LOG_MOMENTS, memory_reports.clone());
    {
        let (power, stop) = (Arc::clone(&power), stop_signal.clone());
        if let Err(error) = thread::Builder::new()
            .name("dsa-power".into())
            .spawn(move || crate::power::follow(power, stop))
        {
            eprintln!("{build}: following the computer's power failed: {error}");
        }
    }
    // And its sleep: kept for as long as the service runs.
    let _sleep_watch = match crate::power::watch_sleep(Arc::clone(&power)) {
        Ok(watch) => Some(watch),
        Err(why) => {
            eprintln!("{build}: Android will not hear when the computer sleeps: {why}");
            None
        }
    };
    // And each setting of its clock while it is awake, which the SCM tells the service.
    {
        let power = Arc::clone(&power);
        crate::scm::on_clock_set(move |before, after| {
            power.host_clock_changed(before, after);
        });
    }
    let identity_images = updates.as_ref().map(|updates| Arc::clone(&updates.store));
    let translator_images = updates.as_ref().map(|updates| Arc::clone(&updates.store));
    let factory_config = config.clone();
    let factory_build = build.to_string();
    let factory_status = program.as_ref().map(|_| Arc::clone(&program_status));
    let factory_store = Arc::clone(&store);
    let version_store = updates.as_ref().map(|updates| StoreVersions {
        store: Arc::clone(&updates.store),
        notices: Arc::clone(&updates.notices),
        check_now: Arc::clone(&updates.check_now),
        shared_by_users: true,
    });
    // Every user's Android's whole file tree, at \\dsx\Android for every program of theirs.
    // Whether a user's Android runs is asked of the users' Androids, which are made next and see
    // these files.
    let running_androids = Arc::new(std::sync::OnceLock::<
        std::sync::Weak<dyn UserGuests<dyn UserAndroid>>,
    >::new());
    let guest_files = {
        let androids = Arc::clone(&running_androids);
        GuestFiles::new(
            Box::new(move |sid: &str| {
                androids
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .and_then(|androids| androids.guest(sid).ok())
                    .is_some_and(|android| android.state().running())
            }),
            dsx_files::guest_view::START_WAIT,
        )
    };
    let factory_guest_files = Arc::clone(&guest_files);
    let androids = Arc::new(PerUser::new(move |sid: &str| {
        let android = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            create_user_android(
                &factory_config,
                &factory_build,
                sid,
                updates.as_ref(),
                Some(power.as_ref()),
                Some(&kernel_disks),
                Some(&factory_guest_files),
            )
        })) {
            Ok(res) => res,
            Err(payload) => {
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic".to_string()
                };
                Err(format!("setting up Android for {sid} panicked: {msg}"))
            }
        };
        match &android {
            // Freezing is the user's choice, kept with their settings; off unless they chose it.
            // So is clipboard sharing, kept with them too; on unless they turned it off.
            // Opening web links in Android rather than the browser is theirs too; off unless they
            // chose it.
            Ok(android) => {
                let settings = factory_store.get(sid).ok();
                android.freeze_when_idle(settings.as_ref().is_some_and(|s| s.freeze));
                android.share_clipboard(settings.as_ref().is_none_or(|s| s.clipboard));
                dsa_host_core::android_api::session_part(android.as_ref()).links_in_android(
                    settings
                        .as_ref()
                        .is_some_and(|s| s.android().links_in_android),
                );
                // So is restarting into a downloaded Android image by itself; on unless they
                // turned it off.
                android.image_auto_restart(settings.as_ref().is_none_or(|s| s.image_auto_restart));
                // So is trusting the root certificates added to the computer; on unless they
                // turned it off.
                android
                    .trust_host_certificates(settings.as_ref().is_none_or(|s| s.host_certificates));
                // So is file sharing, on with every folder unless they chose otherwise.
                android.share_folders(
                    settings.as_ref().is_none_or(|s| s.file_sharing),
                    settings
                        .as_ref()
                        .map_or_else(dsa_host_core::file_share::all_folders, |s| {
                            s.shared_folders.clone()
                        }),
                );
                // So is attaching developer mode's port to their adb server, on unless they
                // turned it off.
                dsa_host_core::android_api::session_part(android.as_ref()).adb_auto_connect(
                    settings
                        .as_ref()
                        .is_none_or(|s| s.android().adb_auto_connect),
                );
                // So is developer mode, off unless they turned it on, and its adb port.
                if let Some(settings) = settings.as_ref().filter(|s| s.android().developer_mode) {
                    if let Err(why) = dsa_host_core::android_api::session_part(android.as_ref())
                        .developer_mode(true, settings.android().adb_port)
                    {
                        eprintln!("{factory_build}: developer mode for {sid}: {why}");
                    }
                }
                // Root elevation: the computer's switch, and the level of each of their apps.
                dsa_host_core::root_elevation::apply(
                    dsa_host_core::android_api::session_part(android.as_ref()),
                    factory_store.as_ref(),
                    sid,
                );
                // The install policy the guest's verifier is answered by.
                dsa_host_core::install_policy::apply(
                    dsa_host_core::android_api::session_part(android.as_ref()),
                    factory_store.as_ref(),
                );
            }
            Err(why) => eprintln!("{factory_build}: no Android for {sid}: {why}"),
        }
        // Tells about updates of DSA itself, and holds starts back while setup runs.
        match &factory_status {
            Some(status) => android.map(|android| {
                Arc::new(WithProgramStatus {
                    android,
                    status: Arc::clone(status),
                }) as Arc<dyn UserAndroid>
            }),
            None => android,
        }
    }));
    let users_androids: Arc<dyn UserGuests<dyn UserAndroid>> = androids.clone();
    let _ = running_androids.set(Arc::downgrade(&users_androids));
    // The file view stays for as long as the service runs, whether or not anyone's Android does.
    // Without WinFsp it is shown once WinFsp is installed, which the settings app offers.
    let _guest_drive = {
        let build = build.to_owned();
        dsx_files::guest_view::host::ShownDrive::start(
            guest_files,
            Arc::new(move |line: &str| eprintln!("{build}: {line}")),
        )
    };
    if !beside_installation {
        take_old_trace_markers(&config, &*store, build);
        move_user_disks(&config, build);
    }
    let host_memory: Arc<dyn HostMemory> = Arc::new(WindowsHostMemory);
    let mut service = dsa_host_core::android_api::service(androids.clone(), build)
        .with_data_reset(Arc::new(crate::data_reset::windows_data_reset(
            config.clone(),
        )))
        .with_settings(Arc::clone(&store), facts)
        .with_organization_policy(Arc::clone(&org_policy))
        .with_host_memory(Arc::clone(&host_memory))
        .with_widget_placements(Arc::new(dsa_host_core::widgets::FileWidgetPlacements::new(
            config.settings_dir(),
        )))
        .with_host_logs({
            let config = config.clone();
            Arc::new(move |sid: &str| host_logs_of(&config, sid))
        })
        // `dsa logcat` reads logd through Android's kernel: the service opens that connection,
        // which no user's program may, and gives it to the caller.
        .with_log_readers(Arc::new(|address, user, process| {
            guest_address::give_log_reader(address, user, process)
                .map(|handle| handle.map(dsa_host_core::host_api::LogReader::Put))
        }))
        .with_device_identities(
            Arc::new(FileDeviceIdentities::new(config.settings_dir())),
            {
                let config = config.clone();
                Arc::new(move |_: &str| current_image_build(&config, identity_images.as_deref()))
            },
        )
        // The defaults the settings show are what this PC says it is now.
        .with_computer_identity(Arc::new(crate::computer_identity::read))
        // The default ARM translator of the image the next start boots: only an x86_64 image
        // has one.
        .with_default_arm_translation({
            let config = config.clone();
            Arc::new(move |_: &str| {
                current_image_dir(&config, translator_images.as_deref())
                    .and_then(|dir| dsa_host_core::arm_translation::default_package(&dir))
            })
        });
    {
        let androids = androids.clone();
        let (worker_build, stop) = (build.to_string(), stop_signal.clone());
        let reports = memory_reports;
        if let Err(error) = thread::Builder::new()
            .name("dsa-memory-log".into())
            .spawn(move || log_memory(&*androids, &*host_memory, &worker_build, &stop, &reports))
        {
            eprintln!("{build}: starting the memory log failed: {error}");
        }
    }
    if let Some(source) = android_version {
        service = service.with_guest_version(source);
    }
    // Google Play, for a user who asks: downloaded from LiteGapps and made ready in the
    // service's own temporary folder, where nothing stays once the image is made. A DSA from
    // before kept the downloaded packages in the machine's DSA folder; what it kept there goes
    // as the service starts.
    service = service.with_gapps(
        dsa_host_core::gapps::Source::new(
            Arc::new(UrlFetch::default()),
            config.machine_root().tmp().join("gapps"),
        )
        .with_old_package_dir(config.machine_root().gapps()),
    );
    // Each user's add-ons, on their add-on disk: in the machine's folder for them when their
    // Android disk is in their profile, else beside it.
    service = service.with_addon_disks({
        let config = config.clone();
        Arc::new(move |sid: &str| {
            let user = config.user_guest(sid).map_err(|e| e.to_string())?;
            if user.disk_in_profile {
                crate::machine_user_folder::prepare(&config.machine_root(), sid)?;
            }
            Ok(dsa_host_core::addon_disk::AddonDisk::new(
                user.addon_disk,
                dsa_host_core::addon_disk::Format::Vhd,
            ))
        })
    });
    if let Some(versions) = version_store {
        service = service.with_android_versions(Arc::new(versions));
    } else if let Some(disabled) = updates_disabled {
        service = service.with_android_versions(Arc::new(disabled));
    }
    if let Some(settings) = program {
        let check_interval = config
            .update
            .as_ref()
            .map(|update| update.check_interval_hours.max(1))
            .unwrap_or(24);
        // Setup replaces this program's file; the service reads its version from there and
        // restarts into it when it is newer than this process.
        let installer = match std::env::current_exe() {
            Ok(program) => SetupInstaller::for_service(program, stop_signal.clone()),
            Err(error) => {
                eprintln!("{build}: this service cannot find its own program file: {error}");
                SetupInstaller::default()
            }
        };
        let updates = ProgramUpdates::new(
            settings,
            Box::new(UrlFetch::default()),
            Box::new(installer),
            androids.clone(),
            program_status,
            build,
        );
        let switch = Arc::clone(&store);
        updates.follow_switch(Box::new(move || switch.machine().program_updates));
        let channel = Arc::clone(&store);
        updates.follow_channel(Box::new(move || channel.machine().release_channel()));
        service = service.with_program_updates(updates.clone());
        let stop = Arc::clone(&stop);
        if let Err(error) = thread::Builder::new()
            .name("dsa-program-updates".into())
            .spawn(move || {
                updates.run(
                    &stop,
                    Timing {
                        first_check: Duration::from_secs(60),
                        check_interval: Duration::from_secs(check_interval * 3600),
                        retry: Duration::from_secs(60),
                    },
                )
            })
        {
            eprintln!("{build}: starting the program update check failed: {error}");
        }
    }
    let service = Arc::new(service);
    let served = service.serve(Box::new(listener), stop_signal);
    eprintln!("{build}: stopping every user's Android");
    let not_stopped = androids.stop_all(grace);
    served
        .map_err(|error| format!("the local API could not take connections any more: {error}"))?;
    if not_stopped.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "these users' Android did not stop: {}",
            not_stopped
                .iter()
                .map(|(user, state)| format!("{user} ({state})"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Where this installation's preset file would be. A preset installer (such as a16) leaves installer-preset.json beside the program.
fn installer_preset_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
}
