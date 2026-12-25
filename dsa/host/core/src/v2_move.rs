//! The move of this computer from this version to 2.0, once the user chose it.
//!
//! 2.0 replaces this version, takes each user's data in a new shape ([`crate::v2_carry`]) and
//! knows nothing of the VM's disk. So everything about that disk is done here, by this version:
//! before 2.0 is installed by the service, and from then on by the *helper*, a copy of this
//! version's program outside the installation, which stays until 2.0 has shown that it reads the
//! data.
//!
//! ```text
//! preparing   the service   the setup files are downloaded, each user's data is carried into
//!                           2.0's shape beside their VM disk, and what a return needs is copied
//! switching   the helper    each VM disk is put where 2.0 does not reach it, and 2.0 is installed
//! waiting     the helper    2.0 starts each user's Android and says how it went; a user's VM
//!                           disk is removed once 2.0 opened that user's data
//! returning   the helper    2.0 is removed, and the VM disks are put back
//! returned    the helper    this version is installed again, and tells the user
//! ```
//!
//! The stage is in one file, [`JOURNAL`] in the move's folder, written whole before the stage's
//! first change. A service or helper that starts finds it and goes on from there, and every step
//! may be done twice, so a power cut, a full disk or a killed process at any point costs time and
//! nothing else. At every moment each user has their whole VM disk, or 2.0 has said it opened
//! their data:
//!
//! - until the stage is *switching*, the VM's files are only read, and whatever ends the move
//!   there throws the copies away;
//! - the VM's files are renamed on their own volume, never copied, and a rename never replaces
//!   anything;
//! - a user's VM disk is removed only after the journal says 2.0 opened that user's data.
//!
//! # What 2.0 reports
//!
//! 2.0 says how a user's first start went in one small file in the folder it keeps the user's
//! disk in, [`REPORT_FILE`]:
//!
//! ```json
//! {"format": 1, "attempts": 1, "outcome": "opened", "detail": "", "file_system": "9d1f0c6e5a7b2384"}
//! ```
//!
//! `attempts` counts the starts begun with this data, written before each. `outcome` is `opened`
//! once Android has booted, its storage is unlocked and an app's files were read, `failed` when a
//! start ended with an error, which `detail` gives, and absent until one of them is known. It says
//! nothing of where the data came from: 2.0 writes it for any data it has not opened before.
//!
//! `file_system` is the ID of the file system Android had the data on. The carry says which one
//! it made ([`crate::v2_carry::Carried::file_system`]), and only data opened on that one is the
//! user's: an Android that made an empty file system in place of one it could not mount opens
//! that as well.
//!
//! When 2.0 opened one user's data and cannot open another's on the same computer, 2.0 stays for
//! the first, whose VM disk is gone, and the other's VM disk is kept where the helper put it,
//! with a note beside it ([`KEPT_NOTE`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::data_backup::UserFiles;
use crate::durable_files::DurableFiles;
use crate::host_api::ProgramPhase;
use crate::update::next_version::NextManifest;
use crate::update::program::{SetupFile, Version};
use crate::v2_carry::{kernel_disk_folder, DATA_FILE};

/// The file that says where the move stands.
pub const JOURNAL: &str = "move.json";
/// 2.0's setup file, in the move's folder.
pub const NEXT_SETUP: &str = "next-setup.exe";
/// The setup file of the version to go back to.
pub const BACK_SETUP: &str = "back-setup.exe";
/// The folder the machine's settings are kept in for a return.
pub const SETTINGS: &str = "settings";
/// The service's configuration, kept for a return.
pub const CONFIGURATION: &str = "configuration.json";
/// What 2.0 says about a user's first start, in the folder of their disk.
pub const REPORT_FILE: &str = "first-boot.json";
/// The note beside a VM disk that is kept because 2.0 did not open its data.
pub const KEPT_NOTE: &str = "README.txt";
/// How many starts of 2.0 may end without a word before its first start counts as failed. The
/// one after them has begun by then.
pub const MAX_SILENT_ATTEMPTS: u32 = 3;

const FORMAT: u32 = 1;

/// A user whose data moves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MovingUser {
    /// The platform's name of the user.
    pub id: String,
    /// Their VM disk.
    pub disk: PathBuf,
    /// The ID of the file system their data was carried on; empty until it was.
    #[serde(default)]
    pub file_system: String,
}

impl MovingUser {
    pub fn new(id: &str, disk: PathBuf) -> MovingUser {
        MovingUser {
            id: id.to_string(),
            disk,
            file_system: String::new(),
        }
    }

    pub fn files(&self) -> UserFiles {
        UserFiles::of_disk(&self.disk)
    }

    /// Where the VM's files are kept while 2.0 is on trial: beside the user's folder, on the same
    /// volume, since 2.0 and its uninstaller do what they like in the folder itself.
    pub fn held(&self) -> PathBuf {
        let root = self.files().root;
        let mut name = root.file_name().unwrap_or_default().to_os_string();
        name.push(".v1");
        root.with_file_name(name)
    }

    /// 2.0's report of this user's first start.
    pub fn report(&self) -> PathBuf {
        kernel_disk_folder(&self.disk).join(REPORT_FILE)
    }

    fn held_path(&self, path: &Path) -> PathBuf {
        self.held().join(path.file_name().unwrap_or_default())
    }
}

/// How the move of one user stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum UserStage {
    /// 2.0 has not said yet.
    Moving,
    /// 2.0 opened the data: the VM's files are not needed any more.
    Opened,
    /// 2.0 did not open the data, and stays for a user whose data it did.
    Kept,
}

/// Where the move stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Preparing,
    Switching,
    Waiting,
    Returning,
    Returned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    format: u32,
    stage: Stage,
    /// The version moved from.
    from: String,
    /// The version moved to.
    next: String,
    users: Vec<MovingUser>,
    stages: BTreeMap<String, UserStage>,
    /// Why the move is undone.
    #[serde(default)]
    why: String,
    /// Whether it is undone because the user uninstalled 2.0.
    #[serde(default)]
    uninstalled: bool,
}

impl Journal {
    fn stage_of(&self, user: &MovingUser) -> UserStage {
        self.stages
            .get(&user.id)
            .copied()
            .unwrap_or(UserStage::Moving)
    }

    fn any(&self, stage: UserStage) -> bool {
        self.users.iter().any(|user| self.stage_of(user) == stage)
    }
}

/// How 2.0's first start of a user's Android went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirstBoot {
    /// Nothing to go by yet.
    Unknown,
    Opened,
    Failed(String),
}

/// Reads 2.0's report of the data that was carried on the file system `carried`. A file that
/// cannot be read says nothing: 2.0 writes it again.
pub fn read_report(bytes: Option<&[u8]>, carried: &str) -> FirstBoot {
    #[derive(Deserialize)]
    struct Report {
        format: u32,
        #[serde(default)]
        attempts: u32,
        #[serde(default)]
        outcome: Option<String>,
        #[serde(default)]
        detail: String,
        #[serde(default)]
        file_system: String,
    }
    let Some(report) = bytes
        .and_then(|bytes| serde_json::from_slice::<Report>(bytes).ok())
        .filter(|report| report.format == FORMAT)
    else {
        return FirstBoot::Unknown;
    };
    match report.outcome.as_deref() {
        Some("opened") if !carried.is_empty() && report.file_system == carried => FirstBoot::Opened,
        Some("opened") => FirstBoot::Failed(
            "Android started with new, empty data instead of the data that was moved".to_string(),
        ),
        Some("failed") => FirstBoot::Failed(report.detail),
        _ if report.attempts > MAX_SILENT_ATTEMPTS => FirstBoot::Failed(format!(
            "{MAX_SILENT_ATTEMPTS} starts of Android ended without opening the data"
        )),
        _ => FirstBoot::Unknown,
    }
}

/// A volume the move needs room on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    /// The volume as the user knows it, such as `C:\`.
    pub volume: String,
    pub needed: u64,
    pub free: u64,
}

impl Need {
    /// What is missing.
    pub fn short(&self) -> u64 {
        crate::v2_carry::bytes_short(self.needed, self.free)
    }
}

/// Adds up what is needed on each volume: `(volume, bytes free on it, bytes needed)`.
pub fn needs(parts: impl IntoIterator<Item = (String, u64, u64)>) -> Vec<Need> {
    let mut volumes: BTreeMap<String, Need> = BTreeMap::new();
    for (volume, free, needed) in parts {
        let need = volumes.entry(volume.clone()).or_insert(Need {
            volume,
            needed: 0,
            free,
        });
        need.needed = need.needed.saturating_add(needed);
        need.free = need.free.min(free);
    }
    volumes.into_values().collect()
}

/// Words for the volumes that have too little room; `None` when all have enough.
pub fn shortage(needs: &[Need]) -> Option<String> {
    let mib = |bytes: u64| bytes.div_ceil(1 << 20);
    let short: Vec<String> = needs
        .iter()
        .filter(|need| need.short() > 0)
        .map(|need| {
            format!(
                "{} needs {} MiB more ({} MiB needed, {} MiB free)",
                need.volume,
                mib(need.short()),
                mib(need.needed),
                need.free >> 20
            )
        })
        .collect();
    (!short.is_empty()).then(|| {
        format!(
            "there is not enough free space, so nothing was changed: {}",
            short.join("; ")
        )
    })
}

/// Which program of DSA is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    Nothing,
    Version(String),
}

/// What the platform does for the move. [`DurableFiles`] are the changes of files; the rest is
/// what only the platform can do.
pub trait MoveHost: DurableFiles {
    /// Downloads `setup` to `path` and checks its size and hash. On the disk when it returns.
    fn download(&self, setup: &SetupFile, path: &Path) -> Result<(), String>;
    /// Carries `user`'s data into 2.0's shape, beside their VM disk, which is only read. On the
    /// disk when it returns. The ID of the file system it is on, as [`MovingUser::file_system`]
    /// has it.
    fn carry(&self, user: &MovingUser, android_major: u32) -> Result<String, String>;
    /// The files directly in the folder `path`; none when there is no such folder.
    fn files_in(&self, path: &Path) -> Result<Vec<PathBuf>, String>;
    /// The folder of the machine's settings.
    fn settings(&self) -> PathBuf;
    /// The service's configuration file, which the user may have changed.
    fn configuration(&self) -> PathBuf;
    /// Copies this program into the move's folder and has the system start it now, and each time
    /// the computer starts, until [`MoveHost::remove_helper`]. Does nothing when it runs.
    fn start_helper(&self) -> Result<(), String>;
    /// Has the system start the helper no more, without stopping one that runs, and removes the
    /// move's folder `folder` as far as the programs that run from it let it; the rest goes when
    /// the computer starts next. Done twice, it does what is left.
    fn remove_helper(&self, folder: &Path) -> Result<(), String>;
    /// Which DSA is installed, once no installation is running.
    fn installed(&self) -> Installed;
    /// Runs the setup file `setup` until it ended: installs, or with `remove` uninstalls, what it
    /// carries. The text says what went wrong.
    fn run_setup(&self, setup: &Path, remove: bool) -> Result<(), String>;
    /// Starts the installed service, or starts it again with `again`, and waits until it runs.
    fn start_service(&self, again: bool) -> Result<(), String>;
    /// Starts to watch 2.0's reports of `users`, and the installation: what changes after this
    /// returns ends the watch's next wait.
    fn watch(&self, users: &[MovingUser]) -> Result<Box<dyn ChangeWatch + '_>, String>;
    fn log(&self, line: &str);
}

/// Waits for a change to what [`MoveHost::watch`] watches.
pub trait ChangeWatch {
    /// Returns once something changed, or false when the helper is to stop. An error says that no
    /// change can be waited for any more.
    fn wait(&mut self) -> Result<bool, String>;
}

/// What a service of this version that starts finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtStart {
    /// No move is under way. The text says what was cleaned up, if anything was.
    Free(Option<String>),
    /// The helper is moving to this version, and no Android may start here.
    Held(String),
    /// 2.0 did not work out and this version is back: the version, and why.
    Returned { next: String, why: String },
}

/// How the helper's work ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperEnd {
    /// The move is over, one way or the other, and the helper is not needed any more.
    Done,
    /// The system stopped the helper; it goes on at its next start.
    Stopped,
}

/// The move, whose files are in `folder`.
pub struct Move<'a> {
    host: &'a dyn MoveHost,
    folder: PathBuf,
}

impl<'a> Move<'a> {
    pub fn new(host: &'a dyn MoveHost, folder: PathBuf) -> Move<'a> {
        Move { host, folder }
    }

    fn journal_path(&self) -> PathBuf {
        self.folder.join(JOURNAL)
    }

    fn journal(&self) -> Result<Option<Journal>, String> {
        let path = self.journal_path();
        let Some(bytes) = self.host.read(&path)? else {
            return Ok(None);
        };
        let journal: Journal = serde_json::from_slice(&bytes)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        if journal.format != FORMAT {
            return Err(format!(
                "{} has format {}, which this DSA does not know",
                path.display(),
                journal.format
            ));
        }
        Ok(Some(journal))
    }

    fn write(&self, journal: &Journal) -> Result<(), String> {
        let text = serde_json::to_vec_pretty(journal).expect("the journal serialises");
        self.host.write(&self.journal_path(), &text)
    }

    // ---- The service, before 2.0 is installed ----

    /// Prepares the move of `users` from this version, `from`, to `next`, and hands it to the
    /// helper. Every Android is stopped and none may start until this fails or 2.0 is there. On
    /// an error everything made for the move is gone and the data in use was never changed.
    pub fn prepare(
        &self,
        from: &str,
        next: &NextManifest,
        users: Vec<MovingUser>,
        phase: &dyn Fn(ProgramPhase),
    ) -> Result<(), String> {
        if let Some(journal) = self.journal()? {
            return Err(format!("the move to DSA {} is under way", journal.next));
        }
        let mut journal = Journal {
            format: FORMAT,
            stage: Stage::Preparing,
            from: from.to_string(),
            next: next.version.clone(),
            stages: users
                .iter()
                .map(|user| (user.id.clone(), UserStage::Moving))
                .collect(),
            users,
            why: String::new(),
            uninstalled: false,
        };
        // A VM disk kept from an earlier move is somebody's data: never mixed with this one's.
        for user in &journal.users {
            let kept = user.held_path(&user.disk);
            if self.host.exists(&kept) {
                return Err(format!(
                    "{} is kept from an earlier update; move it elsewhere first",
                    kept.display()
                ));
            }
        }
        self.host.create_folder(&self.folder)?;
        self.write(&journal)?;
        let prepared = (|| {
            phase(ProgramPhase::Downloading);
            self.host
                .download(&next.setup, &self.folder.join(NEXT_SETUP))?;
            self.host
                .download(&next.return_to.setup, &self.folder.join(BACK_SETUP))?;
            phase(ProgramPhase::MovingData);
            self.copy_files(&self.host.settings(), &self.folder.join(SETTINGS))?;
            self.copy_file(&self.host.configuration(), &self.folder.join(CONFIGURATION))?;
            for user in &mut journal.users {
                user.file_system = self.host.carry(user, next.android_major)?;
                self.host.create_folder(&user.held())?;
                self.copy_files(&user.files().keys(), &user.held().join("keys"))?;
            }
            journal.stage = Stage::Switching;
            self.write(&journal)
        })();
        if let Err(why) = prepared {
            // The last write may have reached the disk all the same. The carried data only goes
            // while the journal says it is not in use: one that said to switch would have 2.0
            // begin with nothing.
            if journal.stage == Stage::Switching {
                journal.stage = Stage::Preparing;
                self.write(&journal).map_err(|also| {
                    format!("{why}; what was made stays until DSA starts again: {also}")
                })?;
            }
            // The next start of the service does what this cannot.
            if let Err(also) = self.undo_prepare(&journal) {
                self.host.log(&format!(
                    "what was made for the move to DSA {} stays for now: {also}",
                    journal.next
                ));
            }
            return Err(why);
        }
        phase(ProgramPhase::Installing);
        // From here on the move is the helper's. One that cannot start is started by the next
        // start of the service, which finds the journal.
        self.host.start_helper()
    }

    /// Copies the file `from`, if there is one, to `to`.
    fn copy_file(&self, from: &Path, to: &Path) -> Result<(), String> {
        match self.host.read(from)? {
            Some(bytes) => self.host.write(to, &bytes),
            None => Ok(()),
        }
    }

    /// Copies the files directly in `from` to the folder `to`.
    fn copy_files(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.host.create_folder(to)?;
        for file in self.host.files_in(from)? {
            if let Some(name) = file.file_name() {
                self.copy_file(&file, &to.join(name))?;
            }
        }
        Ok(())
    }

    /// Throws away what was made while the VM's files were only read. The journal goes last.
    fn undo_prepare(&self, journal: &Journal) -> Result<(), String> {
        for user in &journal.users {
            self.host.remove_folder(&kernel_disk_folder(&user.disk))?;
            self.host.remove_folder(&user.held())?;
        }
        self.forget()?;
        self.host.remove_folder(&self.folder)
    }

    /// Removes the move's own files, the journal after the others.
    fn forget(&self) -> Result<(), String> {
        self.host.remove_folder(&self.folder.join(SETTINGS))?;
        for name in [NEXT_SETUP, BACK_SETUP, CONFIGURATION, JOURNAL] {
            self.host.remove_file(&self.folder.join(name))?;
        }
        Ok(())
    }

    /// What a service of this version does as it starts, before any Android may start.
    pub fn at_service_start(&self) -> Result<AtStart, String> {
        let Some(journal) = self.journal()? else {
            if self.host.exists(&self.folder) {
                // The last of a move that is over.
                self.host.remove_helper(&self.folder)?;
            }
            return Ok(AtStart::Free(None));
        };
        match journal.stage {
            Stage::Preparing => {
                self.undo_prepare(&journal)?;
                Ok(AtStart::Free(Some(format!(
                    "preparing the update to DSA {} was cut short; nothing was changed, and it \
                     can be started again",
                    journal.next
                ))))
            }
            Stage::Switching | Stage::Waiting | Stage::Returning => {
                self.host.start_helper()?;
                Ok(AtStart::Held(journal.next))
            }
            Stage::Returned => Ok(AtStart::Returned {
                next: journal.next,
                why: journal.why,
            }),
        }
    }

    /// The user was told that this version is back: the last of the move goes. The journal is
    /// first, so nobody is told twice; the setup file may still be running, and what it keeps
    /// goes at a later start.
    pub fn returned_is_told(&self) -> Result<(), String> {
        self.host.remove_file(&self.journal_path())?;
        self.host.remove_helper(&self.folder)
    }

    // ---- The helper ----

    /// Goes on with the move from where the journal says it stands, until it is over or the
    /// system stops the helper. An error leaves everything as it is for the next start.
    pub fn run_helper(&self) -> Result<HelperEnd, String> {
        loop {
            let Some(journal) = self.journal()? else {
                self.host.remove_helper(&self.folder)?;
                return Ok(HelperEnd::Done);
            };
            match journal.stage {
                // The service is still at it, or its next start undoes it.
                Stage::Preparing => return Ok(HelperEnd::Stopped),
                Stage::Switching => self.switch(journal)?,
                Stage::Waiting => {
                    if let Some(end) = self.wait_for_reports(journal)? {
                        return Ok(end);
                    }
                }
                Stage::Returning => self.put_v1_back(journal)?,
                Stage::Returned => {
                    self.install_v1()?;
                    // The service tells the user and has the rest removed.
                    return Ok(HelperEnd::Done);
                }
            }
        }
    }

    fn is_next(journal: &Journal, installed: &Installed) -> bool {
        let major = |text: &str| Version::parse(text).ok().map(|v| v.major());
        match installed {
            Installed::Version(version) => major(version)
                .zip(major(&journal.next))
                .is_some_and(|(installed, next)| installed >= next),
            Installed::Nothing => false,
        }
    }

    fn switch(&self, mut journal: Journal) -> Result<(), String> {
        let switched = (|| {
            for user in &journal.users {
                // 2.0 would begin with nothing, and say it opened that.
                let data = kernel_disk_folder(&user.disk).join(DATA_FILE);
                if !self.host.exists(&data) {
                    return Err(format!("{} is not there any more", data.display()));
                }
                self.hold(user)?;
            }
            if !Self::is_next(&journal, &self.host.installed()) {
                self.host.run_setup(&self.folder.join(NEXT_SETUP), false)?;
            }
            if !Self::is_next(&journal, &self.host.installed()) {
                return Err("setup ended, and the version before is still installed".into());
            }
            self.host.start_service(false)
        })();
        match switched {
            Ok(()) => {
                self.host.log(&format!("DSA {} is installed", journal.next));
                journal.stage = Stage::Waiting;
            }
            Err(why) => {
                self.host
                    .log(&format!("installing DSA {}: {why}", journal.next));
                journal.stage = Stage::Returning;
                journal.why = why;
            }
        }
        self.write(&journal)
    }

    /// Puts the VM's files of `user` out of 2.0's reach.
    fn hold(&self, user: &MovingUser) -> Result<(), String> {
        self.host.create_folder(&user.held())?;
        for (_, path) in user.files().disk_and_records() {
            if self.host.exists(&path) {
                self.host.rename(&path, &user.held_path(&path))?;
            }
        }
        Ok(())
    }

    /// Follows 2.0's reports. `None` when the stage changed.
    fn wait_for_reports(&self, mut journal: Journal) -> Result<Option<HelperEnd>, String> {
        // The watch starts before the first look, so a report between the two is not missed.
        let mut watch = self.host.watch(&journal.users)?;
        loop {
            // Whatever the journal says is not needed goes, also what a cut left.
            for user in &journal.users {
                match journal.stage_of(user) {
                    UserStage::Opened => self.host.remove_folder(&user.held())?,
                    UserStage::Kept => self
                        .host
                        .write(&user.held().join(KEPT_NOTE), kept_note(&journal).as_bytes())?,
                    UserStage::Moving => {}
                }
            }
            if !journal.any(UserStage::Moving) {
                self.forget()?;
                self.host.remove_helper(&self.folder)?;
                return Ok(Some(HelperEnd::Done));
            }
            let before = journal.clone();
            for user in &before.users {
                if journal.stage_of(user) != UserStage::Moving {
                    continue;
                }
                let report = self.host.read(&user.report())?;
                match read_report(report.as_deref(), &user.file_system) {
                    FirstBoot::Unknown => {}
                    FirstBoot::Opened => {
                        self.host.log(&format!(
                            "DSA {} opened the data of {}; their VM disk is removed",
                            journal.next, user.id
                        ));
                        journal.stages.insert(user.id.clone(), UserStage::Opened);
                    }
                    FirstBoot::Failed(why) => {
                        self.host.log(&format!(
                            "DSA {} did not open the data of {}: {why}",
                            journal.next, user.id
                        ));
                        journal.stages.insert(user.id.clone(), UserStage::Kept);
                        journal.why = why;
                    }
                }
            }
            if journal != before {
                if journal.any(UserStage::Kept) && !journal.any(UserStage::Opened) {
                    // Nobody's data is in 2.0 only, so the whole computer goes back.
                    journal.stage = Stage::Returning;
                    self.write(&journal)?;
                    return Ok(None);
                }
                self.write(&journal)?;
                continue;
            }
            if !Self::is_next(&journal, &self.host.installed()) {
                self.host.log(&format!(
                    "DSA {} was uninstalled before it opened the data; the VM disks are put back",
                    journal.next
                ));
                journal.stage = Stage::Returning;
                journal.uninstalled = true;
                self.write(&journal)?;
                return Ok(None);
            }
            if !watch.wait()? {
                return Ok(Some(HelperEnd::Stopped));
            }
        }
    }

    /// Removes 2.0 and puts each VM disk back, except those of users whose data 2.0 opened.
    fn put_v1_back(&self, mut journal: Journal) -> Result<(), String> {
        if Self::is_next(&journal, &self.host.installed()) {
            self.host.run_setup(&self.folder.join(NEXT_SETUP), true)?;
            if Self::is_next(&journal, &self.host.installed()) {
                return Err(format!(
                    "DSA {} is still installed after its uninstallation ended",
                    journal.next
                ));
            }
        }
        for user in &journal.users {
            if journal.stage_of(user) != UserStage::Opened {
                self.put_back(user)?;
            }
        }
        if journal.uninstalled {
            // The user removed DSA, so it does not come back by itself; their data is where this
            // version looks for it. One they installed meanwhile holds back every Android because
            // of the move, and reads that it is over as it starts.
            self.forget()?;
            if self.host.installed() != Installed::Nothing {
                self.host.start_service(true)?;
            }
            return Ok(());
        }
        self.copy_files(&self.folder.join(SETTINGS), &self.host.settings())?;
        self.copy_file(&self.folder.join(CONFIGURATION), &self.host.configuration())?;
        journal.stage = Stage::Returned;
        self.write(&journal)
    }

    /// Puts the VM's files of `user` back where this version reads them.
    fn put_back(&self, user: &MovingUser) -> Result<(), String> {
        let files = user.files();
        let held = user.held();
        self.host.create_folder(&files.root)?;
        for (_, path) in files.disk_and_records() {
            let kept = user.held_path(&path);
            if !self.host.exists(&kept) {
                continue;
            }
            // Nothing of this version ran meanwhile; what is there is not the user's data, but
            // nothing here removes a disk it does not know.
            if self.host.exists(&path) {
                let aside = (1..)
                    .map(|n| {
                        let mut name = path.as_os_str().to_os_string();
                        name.push(format!(".found-{n}"));
                        PathBuf::from(name)
                    })
                    .find(|aside| !self.host.exists(aside))
                    .expect("a name that is free");
                self.host.rename(&path, &aside)?;
            }
            self.host.rename(&kept, &path)?;
        }
        // The keys the data opens with, as they were: 2.0 may have made new ones.
        self.copy_files(&held.join("keys"), &files.keys())?;
        self.host.remove_folder(&kernel_disk_folder(&user.disk))?;
        self.host.remove_folder(&held)
    }

    /// Installs this version again unless it is there, and has its service start.
    fn install_v1(&self) -> Result<(), String> {
        if self.host.installed() == Installed::Nothing {
            self.host.run_setup(&self.folder.join(BACK_SETUP), false)?;
            return self.host.start_service(false);
        }
        // It was never replaced. The service that runs holds back every Android because of the
        // move, and reads that it is over as it starts.
        self.host.start_service(true)
    }
}

/// What a user finds beside a VM disk that 2.0 did not open.
fn kept_note(journal: &Journal) -> String {
    format!(
        "This folder holds the Android data of DSA {}. DSA {} could not open its copy of it ({}), \
         and stays installed because it opened another account's data on this computer.\r\n\r\n\
         Nothing here is used or removed by DSA. To use this data again, uninstall DSA {}, move \
         the files in this folder into the DSA folder beside it, and install DSA {}.\r\n",
        journal.from, journal.next, journal.why, journal.next, journal.from
    )
}

#[cfg(test)]
mod tests;
