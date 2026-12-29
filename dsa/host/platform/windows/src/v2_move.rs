//! The move to 2.0 on Windows: what [`dsa_host_core::v2_move`] leaves to the platform.
//!
//! - The move's folder is `DSA.v1-move` in `%ProgramFiles%`, outside every folder that DSA's
//!   setup, 2.0's or its uninstaller removes. Only administrators may make anything there, so
//!   what the service finds in it was put there by the service: the journal in it has SYSTEM run
//!   programs.
//! - The helper is a copy of this program in that folder, run as a service of its own
//!   ([`HELPER_SERVICE`]) that Windows starts with the computer. It sleeps until a user's
//!   `kernel-disk` folder changes, DSA's registry key changes (an uninstallation) or it is
//!   stopped; it never looks on a timer.
//! - 2.0's setup, and this version's for the way back, are bundles that install and uninstall
//!   quietly, as DSA's own updates run them.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dsa_host_core::addon_disk::{Addon, AddonDisk, Format};
use dsa_host_core::durable_files::DurableFiles;
use dsa_host_core::settings::FileSettings;
use dsa_host_core::update::program::SetupFile;
use dsa_host_core::update::store::download_setup;
use dsa_host_core::v2_carry::{kernel_disk_folder, Carry};
use dsa_host_core::v2_move::{
    AddonPlaces, ChangeWatch, HelperEnd, Installed, Move, MoveHost, MovingUser,
};
use dsa_transport::Stop;
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INSTALL_ALREADY_RUNNING, HANDLE, INVALID_HANDLE_VALUE,
    STATUS_PENDING, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, MoveFileExW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, MOVEFILE_DELAY_UNTIL_REBOOT, OPEN_EXISTING,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_NOTIFY,
    KEY_WOW64_64KEY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
};
use windows_sys::Win32::System::Threading::{
    OpenMutexW, ReleaseMutex, ResetEvent, WaitForMultipleObjects, INFINITE,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::durable_files::{flush_folders, WindowsFiles};
use crate::https::UrlFetch;
use crate::paths::MachineRoot;
use crate::pipe::OwnedHandle;
use crate::setup::{file_version, quote_argument, setup_outcome, spawn_detached};
use crate::stop_event::StopEvent;

/// The helper's service.
pub const HELPER_SERVICE: &str = "DsaMove";
const HELPER_NAME: &str = "Desktop Subsystem for Android update";
/// The helper's program, in the move's folder.
const HELPER_PROGRAM: &str = "dsa-move.exe";
/// The mode of dsa-hostd that is the helper.
pub const HELPER_MODE: &str = "v2-move";
/// The helper's log, among DSA's own.
pub const HELPER_LOG: &str = "v2-move.log";
/// Only SYSTEM and administrators, inherited by everything in it.
const MOVE_FOLDER_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
/// How long a service may take to start.
const SERVICE_START: Duration = Duration::from_secs(300);
/// How long this version's service may take to stop, every Android with it.
const SERVICE_STOP: Duration = Duration::from_secs(300);

/// Where the move keeps its files.
pub fn move_folder() -> PathBuf {
    let programs = ["ProgramW6432", "ProgramFiles"]
        .iter()
        .find_map(std::env::var_os)
        .map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from);
    programs.join("DSA.v1-move")
}

/// [`MoveHost`] on Windows.
pub struct WindowsMove {
    folder: PathBuf,
    machine: MachineRoot,
    files: WindowsFiles,
    /// The helper's own stop, which ends its wait. The service does not wait.
    stop: Stop,
    log: Box<dyn Fn(&str) + Send + Sync>,
}

impl WindowsMove {
    /// The move of the installation whose files are in `machine`.
    pub fn new(
        machine: MachineRoot,
        stop: Stop,
        log: impl Fn(&str) + Send + Sync + 'static,
    ) -> WindowsMove {
        WindowsMove {
            folder: move_folder(),
            machine,
            files: WindowsFiles,
            stop,
            log: Box::new(log),
        }
    }

    pub fn as_move(&self) -> Move<'_> {
        Move::new(self, self.folder.clone())
    }

    fn program(&self) -> PathBuf {
        self.folder.join(HELPER_PROGRAM)
    }

    fn wait_for_installer(&self) -> Result<(), String> {
        wait_for_installer(&self.stop)
    }
}

/// Waits until no installation of Windows Installer runs, on the mutex it holds meanwhile, or
/// until `stop`.
fn wait_for_installer(stop: &Stop) -> Result<(), String> {
    /// `SYNCHRONIZE`: the right to wait on it.
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let name: Vec<u16> = "Global\\_MSIExecute"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: a NUL-terminated name; null means there is no such mutex.
    let mutex = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if mutex.is_null() {
        return Ok(());
    }
    let mutex = OwnedHandle(mutex);
    let stopped = StopEvent::new().map_err(|e| format!("a stop event: {e}"))?;
    let _closing = stop.close_on_stop(stopped.closer());
    let handles = [mutex.0, stopped.handle()];
    // SAFETY: two valid handles.
    let woke = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
    if woke == WAIT_OBJECT_0 || woke == WAIT_ABANDONED {
        // SAFETY: the wait gave this thread the mutex.
        unsafe { ReleaseMutex(mutex.0) };
        return Ok(());
    }
    Err("the helper was stopped while an installation ran".into())
}

impl DurableFiles for WindowsMove {
    fn exists(&self, path: &Path) -> bool {
        self.files.exists(path)
    }
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        self.files.read(path)
    }
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        self.files.write(path, bytes)
    }
    fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.files.rename(from, to)
    }
    fn create_folder(&self, path: &Path) -> Result<(), String> {
        self.files.create_folder(path)?;
        if path == self.folder {
            // The settings kept in it are the users' own.
            crate::user_disk::protect_folder_as(path, MOVE_FOLDER_SDDL)?;
        }
        Ok(())
    }
    fn remove_file(&self, path: &Path) -> Result<(), String> {
        self.files.remove_file(path)
    }
    fn remove_folder(&self, path: &Path) -> Result<(), String> {
        self.files.remove_folder(path)
    }
}

impl MoveHost for WindowsMove {
    fn download(&self, setup: &SetupFile, path: &Path) -> Result<(), String> {
        download_setup(setup, path, &UrlFetch::default())
    }

    fn carry(&self, user: &MovingUser, android_major: u32) -> Result<String, String> {
        let carried =
            crate::v2_carry::carry_vm_data_for_v2(&user.disk, &user.id, Some(android_major))?;
        match carried {
            Carry::Carried(done) => {
                self.log(&format!(
                    "{}: Android's data is in the shape of the next version: {} files in {:.0} s",
                    user.id,
                    done.files,
                    done.took.as_secs_f64()
                ));
                // Every file is on the disk by now, and so are the names of what is made here.
                let folder = kernel_disk_folder(&user.disk);
                flush_folders(&folder)?;
                crate::safe_fs::flush_folder(folder.parent().unwrap_or(&folder))?;
                Ok(format!("{:016x}", done.file_system))
            }
            Carry::NotCarried(why) => Err(why),
            Carry::NotNeeded => Err(format!("{} is not there any more", user.disk.display())),
        }
    }

    fn seal_keys(&self, user: &MovingUser, folder: &Path) -> Result<(), String> {
        crate::next_keys::seal(&user.id, &user.files().keys(), folder)
    }

    fn addon_places(&self, user: &MovingUser) -> AddonPlaces {
        addon_places(&self.machine, &user.id)
    }

    fn addons_in_use(&self, user: &MovingUser) -> Result<Vec<Addon>, String> {
        dsa_host_core::bootconfig::addons_in_use(
            &FileSettings::new(self.machine.settings()),
            &user.id,
        )
    }

    fn copy(&self, from: &Path, to: &Path) -> Result<(), String> {
        let mut source = crate::safe_fs::hold_to_read(from)?
            .ok_or_else(|| format!("{} is not there any more", from.display()))?;
        let failed = |e: io::Error| format!("copying {} to {}: {e}", from.display(), to.display());
        let folder = to
            .parent()
            .ok_or_else(|| format!("{} has no folder", to.display()))?;
        let _guard = crate::safe_fs::GuardedDir::open(folder)?;
        // Never through something that is there already.
        let mut copy = File::options()
            .write(true)
            .create_new(true)
            .open(to)
            .map_err(failed)?;
        io::copy(&mut source, &mut copy)
            .and_then(|_| copy.sync_all())
            .map_err(failed)?;
        crate::safe_fs::flush_folder(folder)
    }

    fn flush(&self, folder: &Path) -> Result<(), String> {
        flush_folders(folder)
    }

    fn files_in(&self, path: &Path) -> Result<Vec<PathBuf>, String> {
        entries_in(path, |kind| kind.is_file())
    }

    fn folders_in(&self, path: &Path) -> Result<Vec<PathBuf>, String> {
        entries_in(path, |kind| kind.is_dir())
    }

    fn chosen_folders(&self) -> BTreeMap<String, String> {
        INSTALLER_FOLDERS
            .iter()
            .filter_map(|name| {
                let folder = crate::paths::read_dsa_value(name)?;
                let folder = folder.trim_end_matches('\\');
                (!folder.is_empty()).then(|| (name.to_string(), folder.to_string()))
            })
            .collect()
    }

    fn settings(&self) -> PathBuf {
        self.machine.settings()
    }

    fn configuration(&self) -> PathBuf {
        self.machine.config_file()
    }

    fn start_helper(&self) -> Result<(), String> {
        if crate::scm::is_running(HELPER_SERVICE).unwrap_or(false) {
            return Ok(());
        }
        let program = self.program();
        if !program.exists() {
            let own = std::env::current_exe()
                .map_err(|e| format!("finding this program's own file: {e}"))?;
            let new = program.with_extension("new");
            fs::copy(&own, &new)
                .and_then(|_| File::options().write(true).open(&new)?.sync_all())
                .map_err(|e| format!("copying {} to {}: {e}", own.display(), new.display()))?;
            self.files.rename(&new, &program)?;
        }
        let line = format!(
            "\"{}\" {HELPER_MODE} {}",
            program.display(),
            quote_argument(&self.machine.dir().to_string_lossy())
        );
        crate::scm::register_or_update_service(
            HELPER_SERVICE,
            HELPER_NAME,
            &line,
            crate::scm::StartType::Automatic,
        )?;
        crate::scm::restart_on_failure(HELPER_SERVICE)?;
        crate::scm::WindowsServiceStarter::new(HELPER_SERVICE, SERVICE_START).start()
    }

    fn remove_helper(&self, folder: &Path) -> Result<(), String> {
        // Its own program may run, and so may a setup that is ending: those go when the
        // computer starts next. The registration goes last, so a helper that was cut off here
        // comes back and finishes.
        if self.files.exists(folder) && fs::remove_dir_all(folder).is_err() {
            remove_at_restart(folder)?;
        }
        crate::scm::mark_for_deletion(HELPER_SERVICE)
    }

    fn installed(&self) -> Installed {
        if self.wait_for_installer().is_err() {
            // Stopping: what is installed cannot be told, and the caller's next step fails too.
            self.log("an installation was still running when the helper was stopped");
        }
        crate::paths::read_dsa_value("InstallFolder")
            .and_then(|folder| file_version(&Path::new(&folder).join("dsa-hostd.exe")))
            .map_or(Installed::Nothing, Installed::Version)
    }

    fn run_setup(
        &self,
        setup: &Path,
        remove: bool,
        folders: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let log = self
            .folder
            .join(if remove { "uninstall.log" } else { "setup.log" });
        let line = setup_line(setup, remove, &log, folders);
        loop {
            self.wait_for_installer()?;
            let code = spawn_detached(setup, &line)?.wait()?;
            // Another installation began between the wait and this one.
            if code == ERROR_INSTALL_ALREADY_RUNNING && !self.stop.is_stopped() {
                continue;
            }
            return match setup_outcome(code) {
                dsa_host_core::update::program_service::SetupOutcome::Failed => Err(format!(
                    "setup ended with exit code {code}; see {}",
                    log.display()
                )),
                _ => Ok(()),
            };
        }
    }

    fn start_service(&self, again: bool) -> Result<(), String> {
        if again {
            crate::scm::stop_and_wait(crate::scm::SERVICE_NAME, SERVICE_STOP)?;
        }
        crate::scm::WindowsServiceStarter::new(crate::scm::SERVICE_NAME, SERVICE_START).start()
    }

    fn watch(&self, users: &[MovingUser]) -> Result<Box<dyn ChangeWatch + '_>, String> {
        Ok(Box::new(Watch::start(users, &self.stop)?))
    }

    fn log(&self, line: &str) {
        (self.log)(line);
    }
}

/// What the installer records of where it was told to put things, each under the name its command
/// line takes.
const INSTALLER_FOLDERS: [&str; 6] = [
    "InstallFolder",
    "DataFolder",
    "UserDataFolder",
    "PortableFolder",
    "AppShortcutsFolder",
    "ImagesFolder",
];

/// Where the add-on disk of the user `sid` is, in the machine's folder `machine`. 2.0 reads it in
/// a folder of its own, which only the service may write.
pub fn addon_places(machine: &MachineRoot, sid: &str) -> AddonPlaces {
    AddonPlaces {
        now: AddonDisk::new(machine.user_addon_disk(sid), Format::Vhd),
        next: AddonDisk::new(
            machine.user_dir(sid).join("addons").join("addons.vhd"),
            Format::Vhd,
        ),
    }
}

/// The command line that runs `setup` quietly.
fn setup_line(
    setup: &Path,
    remove: bool,
    log: &Path,
    folders: &BTreeMap<String, String>,
) -> String {
    let mut line = format!(
        "\"{}\" {}/quiet /norestart /log {}",
        setup.display(),
        if remove { "/uninstall " } else { "" },
        quote_argument(&log.to_string_lossy())
    );
    for (name, folder) in folders {
        line.push(' ');
        line.push_str(&quote_argument(&format!("{name}={folder}")));
    }
    line
}

/// What is directly in the folder `path` and of a kind `wanted` takes.
fn entries_in(path: &Path, wanted: impl Fn(&fs::FileType) -> bool) -> Result<Vec<PathBuf>, String> {
    let read = |e: io::Error| format!("reading {}: {e}", path.display());
    let entries = match fs::read_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(read)?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(read)?;
        if wanted(&entry.file_type().map_err(read)?) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Has Windows remove `folder` and what is in it when the computer starts next.
fn remove_at_restart(folder: &Path) -> Result<(), String> {
    let mut left = Vec::new();
    collect(folder, &mut left);
    left.push(folder.to_path_buf());
    for path in left {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // SAFETY: a NUL-terminated path; no new name removes it at the next start.
        let done =
            unsafe { MoveFileExW(wide.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
        if done == 0 {
            return Err(format!(
                "having {} removed at the next start: {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

/// What is in `folder`, each folder after what it holds. No link is followed.
fn collect(folder: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect(&entry.path(), into);
        }
        into.push(entry.path());
    }
}

/// Runs the helper as the service Windows starts it as.
pub fn run_helper(machine: MachineRoot) -> Result<(), String> {
    crate::scm::run_as_service(Box::new(move |stop| {
        crate::scm::report_listening();
        let work = WindowsMove::new(machine, stop, |line| eprintln!("move: {line}"));
        match work.as_move().run_helper() {
            Ok(HelperEnd::Done) => eprintln!("move: done"),
            Ok(HelperEnd::Stopped) => eprintln!("move: stopped; it goes on at the next start"),
            // The service manager starts it again after this ([`crate::scm::restart_on_failure`]).
            Err(why) => return Err(why),
        }
        Ok(())
    }))
}

// ---- The wait for 2.0's word ----

/// A folder being watched. Its operation writes into both boxes until it completes, so they
/// stay where they are until it has.
struct Folder {
    path: PathBuf,
    open: Option<OpenFolder>,
}

struct OpenFolder {
    directory: File,
    overlapped: Box<OVERLAPPED>,
    /// What the records say is not read, only that there were some.
    buffer: Box<[u32; 256]>,
}

impl OpenFolder {
    fn open(path: &Path, changed: HANDLE) -> io::Result<OpenFolder> {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // Everything is shared, so the watch keeps nobody from removing the folder.
        // SAFETY: a NUL-terminated path; the handle is owned by the File below.
        let directory = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if directory == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut folder = OpenFolder {
            // SAFETY: a handle just opened, owned by nothing else.
            directory: unsafe { File::from_raw_handle(directory as _) },
            // SAFETY: OVERLAPPED is plain data; zero is its initial state.
            overlapped: Box::new(unsafe { std::mem::zeroed() }),
            buffer: Box::new([0; 256]),
        };
        folder.issue(changed)?;
        Ok(folder)
    }

    fn handle(&self) -> HANDLE {
        self.directory.as_raw_handle() as HANDLE
    }

    /// Asks for the next change: a file or folder made, renamed or removed directly in it, which
    /// is how a report replaces the one before.
    fn issue(&mut self, changed: HANDLE) -> io::Result<()> {
        // SAFETY: as in `open`; no operation is under way on it.
        *self.overlapped = unsafe { std::mem::zeroed() };
        self.overlapped.hEvent = changed;
        // SAFETY: an open folder, and a buffer and an OVERLAPPED that stay until the operation
        // has completed.
        let issued = unsafe {
            ReadDirectoryChangesW(
                self.handle(),
                self.buffer.as_mut_ptr().cast(),
                std::mem::size_of_val(&*self.buffer) as u32,
                0,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                std::ptr::null_mut(),
                &mut *self.overlapped,
                None,
            )
        };
        if issued == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn completed(&self) -> bool {
        // SAFETY: a field Windows writes when the operation completes.
        let status = unsafe { std::ptr::read_volatile(&self.overlapped.Internal) };
        status != STATUS_PENDING as usize
    }
}

impl Drop for OpenFolder {
    fn drop(&mut self) {
        let mut returned = 0u32;
        // SAFETY: the operation is cancelled and waited for before its boxes go; one that has
        // completed says so at once.
        unsafe {
            if !self.completed() {
                CancelIoEx(self.handle(), &*self.overlapped);
                while !self.completed() {
                    GetOverlappedResult(self.handle(), &*self.overlapped, &mut returned, 1);
                }
            }
        }
    }
}

/// A registry key, closed when dropped.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: an open key, closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

/// The wait for a change to any user's disk folder, or to what is installed.
struct Watch {
    folders: Vec<Folder>,
    /// Signalled when a folder's operation completes.
    changed: OwnedHandle,
    key: Key,
    /// Signalled when DSA's registry key changes.
    installation: OwnedHandle,
    stopped: Arc<StopEvent>,
    _closing: dsa_transport::StopRegistration,
}

impl Watch {
    fn start(users: &[MovingUser], stop: &Stop) -> Result<Watch, String> {
        let event = || crate::pipe::new_event().map_err(|e| format!("an event to wait with: {e}"));
        let stopped = StopEvent::new().map_err(|e| format!("a stop event: {e}"))?;
        let mut watch = Watch {
            // A disk folder that is removed and made again is seen from the folder above it.
            folders: users
                .iter()
                .flat_map(|user| [user.files().root, kernel_disk_folder(&user.disk)])
                .map(|path| Folder { path, open: None })
                .collect(),
            changed: event()?,
            key: open_company_key()?,
            installation: event()?,
            _closing: stop.close_on_stop(stopped.closer()),
            stopped,
        };
        watch.listen_to_registry()?;
        watch.listen_to_folders()?;
        Ok(watch)
    }

    fn listen_to_registry(&mut self) -> Result<(), String> {
        // SAFETY: an open key and an event that outlive the request; asked again after each.
        let code = unsafe {
            ResetEvent(self.installation.0);
            RegNotifyChangeKeyValue(
                self.key.0,
                1,
                REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                self.installation.0,
                1,
            )
        };
        if code != 0 {
            return Err(format!(
                "watching which DSA is installed: {}",
                io::Error::from_raw_os_error(code as i32)
            ));
        }
        Ok(())
    }

    /// Has every folder's next change asked for. Asking resets the event, so the folders are
    /// gone through until none has completed since: what completes after that signals it.
    fn listen_to_folders(&mut self) -> Result<(), String> {
        // SAFETY: an event this owns.
        unsafe { ResetEvent(self.changed.0) };
        loop {
            let mut asked = false;
            for folder in &mut self.folders {
                match &mut folder.open {
                    Some(open) if !open.completed() => continue,
                    Some(open) => {
                        // An error says the folder is gone, or its operation was: opened again.
                        if open.issue(self.changed.0).is_err() {
                            folder.open = None;
                        }
                        asked = true;
                    }
                    None => match OpenFolder::open(&folder.path, self.changed.0) {
                        Ok(open) => {
                            folder.open = Some(open);
                            asked = true;
                        }
                        // The folder above tells when it is there.
                        Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return Err(format!("watching {}: {e}", folder.path.display()));
                        }
                    },
                }
            }
            if !asked {
                return Ok(());
            }
        }
    }
}

impl ChangeWatch for Watch {
    fn wait(&mut self) -> Result<bool, String> {
        let handles = [self.stopped.handle(), self.changed.0, self.installation.0];
        // SAFETY: three valid handles.
        let woke = unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, INFINITE) };
        if self.stopped.is_set() {
            return Ok(false);
        }
        // The next changes are asked for before the caller looks, so none falls between.
        let listening = if woke == WAIT_OBJECT_0 + 2 {
            self.listen_to_registry()
        } else {
            self.listen_to_folders()
        };
        // Without it nothing would wake the helper any more.
        listening.map(|()| true)
    }
}

/// The key above DSA's own, which an uninstallation removes: watched with what is below it.
fn open_company_key() -> Result<Key, String> {
    let name: Vec<u16> = r"SOFTWARE\thisisthepy"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    for path in [name, "SOFTWARE\0".encode_utf16().collect()] {
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name and an out pointer.
        let code = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                path.as_ptr(),
                0,
                KEY_NOTIFY | KEY_WOW64_64KEY,
                &mut key,
            )
        };
        if code == 0 {
            return Ok(Key(key));
        }
    }
    Err("the registry key DSA is installed under cannot be watched".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr56_the_return_installs_this_version_where_it_was() {
        let folders = [
            ("DataFolder".to_string(), r"D:\My data\DSA".to_string()),
            (
                "UserDataFolder".to_string(),
                r"%LOCALAPPDATA%\DSA".to_string(),
            ),
        ];
        let line = setup_line(
            Path::new(r"C:\Program Files\DSA.v1-move\back-setup.exe"),
            false,
            Path::new(r"C:\setup.log"),
            &folders.into(),
        );
        assert_eq!(
            line,
            "\"C:\\Program Files\\DSA.v1-move\\back-setup.exe\" /quiet /norestart /log C:\\setup.log \
             \"DataFolder=D:\\My data\\DSA\" UserDataFolder=%LOCALAPPDATA%\\DSA"
        );
    }

    #[test]
    fn fr56_2_0_reads_the_add_ons_in_a_folder_of_their_own() {
        let machine = MachineRoot::at(r"C:\ProgramData\DSA");
        let places = addon_places(&machine, "S-1-5-21-1-2-3-1001");
        let folder = machine.user_dir("S-1-5-21-1-2-3-1001");
        assert_eq!(places.now.path(), folder.join("addons.vhd"));
        assert_eq!(places.next.path(), folder.join("addons").join("addons.vhd"));
        assert_eq!(places.held(), folder.join("addons.v1"));
    }
}
