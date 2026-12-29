//! The move against a computer whose power goes out at any step. What the computer is (which DSA
//! is installed, whether the helper is registered) is kept in files, as a real one keeps it, so
//! it outlives a cut.

use std::cell::{Cell, RefCell};
use std::fs;
use std::sync::OnceLock;

use super::*;
use crate::addon_disk::Format;
use crate::data_backup::DISK;
use crate::durable_files::faulty::FaultyFiles;
use crate::update::next_version::{NextManifest, ReturnTo};

const FROM: &str = "1.2.6";
const NEXT: &str = "2.0.0";
/// The file system the test's data is carried on.
const FILE_SYSTEM: &str = "9d1f0c6e5a7b2384";

/// What 2.0 does once it is installed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Next {
    /// Its setup fails.
    SetupFails,
    /// Its setup ends well, but its service does not start.
    ServiceFails,
    /// It opens the data of every user.
    Opens,
    /// It says it cannot open the data of this user; opens the others'.
    OpensAllBut(&'static str),
    /// It fails for everyone.
    Fails,
    /// It opens the data, but its Android started once without the add-ons.
    LosesAddons,
    /// It cannot mount the data, makes a new file system in its place, and opens that.
    MakesNewData,
    /// The user uninstalls it before it says anything.
    IsUninstalled,
}

/// The user who has Google's apps, and what is on their add-on disk: the disk and its digests.
const WITH_ADDONS: &str = "user1";
/// Where the user had the installer put DSA.
const FOLDER: (&str, &str) = ("InstallFolder", r"E:\DSA");

/// A whole add-on disk with Google's apps, and its digests.
fn addon_disk() -> &'static [Vec<u8>; 2] {
    static DISK: OnceLock<[Vec<u8>; 2]> = OnceLock::new();
    DISK.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("dsa-move-addons-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut tree = crate::erofs::Builder::new();
        tree.file("a.apk", 0o644, b"google".to_vec()).unwrap();
        let mut image = Vec::new();
        tree.write(&mut image).unwrap();
        let disk = AddonDisk::new(dir.join("addons.vhd"), Format::Vhd);
        disk.install(Addon::Gapps, image.len() as u64, None, &mut &image[..])
            .unwrap();
        assert_eq!(disk.prepare_for_boot(), [Addon::Gapps]);
        let [digests, path, ..] = disk.files();
        let whole = [fs::read(path).unwrap(), fs::read(digests).unwrap()];
        fs::remove_dir_all(&dir).unwrap();
        whole
    })
}

struct Computer {
    dir: PathBuf,
    files: FaultyFiles,
    next: Cell<Next>,
    log: RefCell<Vec<String>>,
}

impl Computer {
    fn new(name: &str, next: Next, users: &[&str]) -> Computer {
        let dir = std::env::temp_dir().join(format!("dsa-move-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let computer = Computer {
            dir,
            files: FaultyFiles::sound(),
            next: Cell::new(next),
            log: RefCell::default(),
        };
        fs::create_dir_all(computer.settings().join("users")).unwrap();
        fs::write(computer.folders_file(), FOLDER.1).unwrap();
        fs::write(computer.settings().join("machine.json"), "settings of v1").unwrap();
        fs::write(computer.configuration(), "configuration of v1").unwrap();
        fs::write(computer.dir.join("installed"), FROM).unwrap();
        for user in users {
            let files = computer.user(user).files();
            fs::create_dir_all(files.keys()).unwrap();
            for (name, path) in files.disk_and_records() {
                fs::write(path, format!("{user}'s {name}")).unwrap();
            }
            fs::write(files.keymint_root_key(), format!("{user}'s key")).unwrap();
            fs::write(computer.settings_of(user), format!("{user}'s settings")).unwrap();
        }
        let places = computer.places(WITH_ADDONS);
        let [digests, disk, ..] = places.now.files();
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(disk, &addon_disk()[0]).unwrap();
        fs::write(digests, &addon_disk()[1]).unwrap();
        computer
    }

    /// The same computer, switched on again.
    fn restarted(self, files: FaultyFiles) -> Computer {
        Computer {
            files,
            next: Cell::new(self.next.get()),
            log: RefCell::default(),
            dir: self.dir.clone(),
        }
    }

    fn user(&self, name: &str) -> MovingUser {
        MovingUser::new(name, self.dir.join(name).join("DSA").join("android.vhdx"))
    }

    fn settings_of(&self, name: &str) -> PathBuf {
        self.settings().join("users").join(format!("{name}.json"))
    }

    /// Where the installer of the version that is installed was told to put it.
    fn folders_file(&self) -> PathBuf {
        self.dir.join("folders")
    }

    fn places(&self, name: &str) -> AddonPlaces {
        let folder = self.dir.join("addons").join(name);
        AddonPlaces {
            now: AddonDisk::new(folder.join("addons.vhd"), Format::Vhd),
            next: AddonDisk::new(folder.join("addons").join("addons.vhd"), Format::Vhd),
        }
    }

    /// Whether the add-on disk and its digests are whole in `folder`.
    fn addons_are_in(&self, folder: &Path) -> bool {
        ["addons.vhd", "addons.vhd.sha256"]
            .iter()
            .zip(addon_disk())
            .all(|(name, whole)| fs::read(folder.join(name)).is_ok_and(|found| &found == whole))
    }

    fn mover(&self) -> Move<'_> {
        Move::new(self, self.dir.join("move"))
    }

    fn prepare(&self, users: &[&str]) -> Result<(), String> {
        self.mover().prepare(
            FROM,
            &manifest(),
            users.iter().map(|user| self.user(user)).collect(),
            &|_| {},
        )
    }

    fn version(&self) -> Option<String> {
        fs::read_to_string(self.dir.join("installed")).ok()
    }

    /// Whether the helper is registered.
    fn has_helper(&self) -> bool {
        self.dir.join("helper").exists()
    }

    /// Whether the VM's files of `name` are all there and whole in `folder`.
    fn whole_in(&self, name: &str, held: bool) -> bool {
        let user = self.user(name);
        user.files().disk_and_records().iter().all(|(part, path)| {
            let path = if held {
                user.held_path(path)
            } else {
                path.clone()
            };
            fs::read_to_string(path).is_ok_and(|text| text == format!("{name}'s {part}"))
        })
    }

    fn key_is_there(&self, name: &str) -> bool {
        fs::read_to_string(self.user(name).files().keymint_root_key())
            .is_ok_and(|text| text == format!("{name}'s key"))
    }

    /// 2.0 has said it opened `name`'s data, and has it.
    fn opened(&self, name: &str) -> bool {
        let user = self.user(name);
        let addons = match name {
            WITH_ADDONS => vec!["gapps.img".to_string()],
            _ => Vec::new(),
        };
        read_report(
            fs::read(user.report()).ok().as_deref(),
            FILE_SYSTEM,
            &addons,
        ) == FirstBoot::Opened
            && fs::read_to_string(kernel_disk_folder(&user.disk).join("data.img"))
                .is_ok_and(|text| text == format!("{name}'s {DISK} carried"))
    }

    /// The user's data exists: whole in the VM's shape, in one of the two places or midway
    /// between them, or opened by 2.0.
    fn data_is_safe(&self, name: &str) -> bool {
        let user = self.user(name);
        self.opened(name)
            || user.files().disk_and_records().iter().all(|(part, path)| {
                [path.clone(), user.held_path(path)].iter().any(|path| {
                    fs::read_to_string(path).is_ok_and(|text| text == format!("{name}'s {part}"))
                })
            })
    }

    /// 2.0's service has started: it does what [`Next`] says for each user.
    fn next_runs(&self) {
        for entry in fs::read_dir(&self.dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let user = self.user(&name);
            if !name.starts_with("user") || !kernel_disk_folder(&user.disk).exists() {
                continue;
            }
            if user.report().exists() {
                continue;
            }
            assert!(!user.next_keys().exists(), "the keys are in their place");
            // It opens what was sealed for it alone.
            let has_key = fs::read_to_string(user.files().keymint_root_key())
                .is_ok_and(|text| text == format!("{name}'s key for 2.0"));
            // A data reset in 2.0, or its uninstallation, takes the key.
            let _ = fs::remove_file(user.files().keymint_root_key());
            let outcome = match self.next.get() {
                Next::Fails => "failed",
                Next::OpensAllBut(user) if name == user => "failed",
                Next::IsUninstalled => continue,
                // Who has no add-ons has not signed in to 2.0 yet: once it opened their data, this
                // version could not come back.
                Next::LosesAddons if name != WITH_ADDONS => continue,
                _ if !has_key => "failed",
                _ => "opened",
            };
            let places = self.places(&name);
            assert!(!places.now.path().exists(), "2.0 finds one add-on disk");
            let addons = match self.next.get() {
                Next::LosesAddons => Vec::new(),
                _ => places.next.prepare_for_boot(),
            };
            let addons: Vec<_> = addons.into_iter().map(Addon::file_name).collect();
            fs::write(
                user.report(),
                format!(
                    r#"{{"format":1,"attempts":1,"outcome":"{outcome}","detail":"no key","file_system":"{}","addons":{}}}"#,
                    if self.next.get() == Next::MakesNewData {
                        "00000000000000ff"
                    } else {
                        FILE_SYSTEM
                    },
                    serde_json::to_string(&addons).unwrap()
                ),
            )
            .unwrap();
        }
    }
}

impl DurableFiles for Computer {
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
        self.files.create_folder(path)
    }
    fn remove_file(&self, path: &Path) -> Result<(), String> {
        self.files.remove_file(path)
    }
    fn remove_folder(&self, path: &Path) -> Result<(), String> {
        self.files.remove_folder(path)
    }
}

impl MoveHost for Computer {
    fn download(&self, setup: &SetupFile, path: &Path) -> Result<(), String> {
        self.files.write(path, setup.url.as_bytes())
    }
    fn carry(&self, user: &MovingUser, android_major: u32) -> Result<String, String> {
        assert_eq!(android_major, 17);
        let folder = kernel_disk_folder(&user.disk);
        self.files.create_folder(&folder)?;
        let bytes = fs::read(&user.disk).map_err(|e| e.to_string())?;
        self.files.write(&folder.join("data.img"), &bytes)?;
        self.files.write(
            &folder.join("data.img"),
            &[&bytes[..], b" carried"].concat(),
        )?;
        Ok(FILE_SYSTEM.to_string())
    }
    fn seal_keys(&self, user: &MovingUser, folder: &Path) -> Result<(), String> {
        let key = user.files().keymint_root_key();
        let own = fs::read_to_string(&key).map_err(|e| e.to_string())?;
        self.files.create_folder(folder)?;
        self.files.write(
            &folder.join(key.file_name().unwrap()),
            format!("{own} for 2.0").as_bytes(),
        )
    }
    fn addon_places(&self, user: &MovingUser) -> AddonPlaces {
        self.places(&user.id)
    }
    fn addons_in_use(&self, user: &MovingUser) -> Result<Vec<Addon>, String> {
        Ok(match user.id.as_str() {
            WITH_ADDONS => vec![Addon::Gapps],
            _ => Vec::new(),
        })
    }
    /// Cut in the middle, it leaves half a file.
    fn copy(&self, from: &Path, to: &Path) -> Result<(), String> {
        let bytes = fs::read(from).map_err(|e| e.to_string())?;
        assert!(!to.exists(), "{} is there already", to.display());
        self.files.write(to, &bytes[..bytes.len() / 2])?;
        self.files.write(to, &bytes)
    }
    fn flush(&self, _: &Path) -> Result<(), String> {
        self.files.step()
    }
    fn folders_in(&self, path: &Path) -> Result<Vec<PathBuf>, String> {
        let Ok(entries) = fs::read_dir(path) else {
            return Ok(Vec::new());
        };
        Ok(entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect())
    }
    fn chosen_folders(&self) -> BTreeMap<String, String> {
        [(FOLDER.0.to_string(), FOLDER.1.to_string())].into()
    }
    fn files_in(&self, path: &Path) -> Result<Vec<PathBuf>, String> {
        let Ok(entries) = fs::read_dir(path) else {
            return Ok(Vec::new());
        };
        Ok(entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .collect())
    }
    fn settings(&self) -> PathBuf {
        self.dir.join("machine")
    }
    fn configuration(&self) -> PathBuf {
        self.dir.join("configuration")
    }
    fn start_helper(&self) -> Result<(), String> {
        self.files.write(&self.dir.join("helper"), b"registered")
    }
    fn remove_helper(&self, folder: &Path) -> Result<(), String> {
        self.files.remove_folder(folder)?;
        self.files.remove_file(&self.dir.join("helper"))
    }
    fn installed(&self) -> Installed {
        self.version()
            .map_or(Installed::Nothing, Installed::Version)
    }
    fn run_setup(
        &self,
        setup: &Path,
        remove: bool,
        folders: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let installed = self.dir.join("installed");
        let is_next = fs::read_to_string(setup).unwrap().contains(NEXT);
        // No VM disk may be where 2.0 or its uninstaller reaches it.
        if is_next {
            for entry in fs::read_dir(&self.dir).unwrap().flatten() {
                let disk = entry.path().join("DSA").join("android.vhdx");
                assert!(!disk.exists(), "{} is in 2.0's reach", disk.display());
            }
        }
        self.files.step()?;
        match (is_next, remove) {
            (true, false) if self.next.get() == Next::SetupFails => {
                return Err("setup ended with exit code 1603".into())
            }
            (true, false) => {
                fs::write(&installed, NEXT).unwrap();
                fs::write(self.settings().join("machine.json"), "settings of v2").unwrap();
                fs::write(self.configuration(), "configuration of v2").unwrap();
            }
            (true, true) => {
                fs::remove_file(&installed).unwrap();
                fs::remove_dir_all(self.settings()).unwrap();
                fs::create_dir_all(self.settings()).unwrap();
                fs::remove_file(self.folders_file()).unwrap();
            }
            (false, false) => {
                assert_eq!(self.version(), None, "v1 does not install over 2.0");
                fs::write(self.folders_file(), &folders[FOLDER.0]).unwrap();
                fs::write(&installed, FROM).unwrap();
            }
            (false, true) => panic!("v1 is never uninstalled by the move"),
        }
        // Setup did its work; the power may go before the helper hears of it.
        self.files.step()
    }
    fn start_service(&self, _again: bool) -> Result<(), String> {
        self.files.step()?;
        if self.version().as_deref() == Some(NEXT) {
            if self.next.get() == Next::ServiceFails {
                return Err("the service did not start".into());
            }
            self.next_runs();
        }
        Ok(())
    }
    fn watch(&self, _: &[MovingUser]) -> Result<Box<dyn ChangeWatch + '_>, String> {
        Ok(Box::new(Watch(self)))
    }
    fn log(&self, line: &str) {
        self.log.borrow_mut().push(line.into());
    }
}

struct Watch<'a>(&'a Computer);

impl ChangeWatch for Watch<'_> {
    fn wait(&mut self) -> Result<bool, String> {
        let computer = self.0;
        if computer.next.get() == Next::IsUninstalled && computer.version().is_some() {
            // The user uninstalls 2.0: its folder of the user goes with it.
            fs::remove_file(computer.dir.join("installed")).unwrap();
            for entry in fs::read_dir(&computer.dir).unwrap().flatten() {
                let _ = fs::remove_dir_all(entry.path().join("DSA").join("kernel-disk"));
            }
            return Ok(true);
        }
        // After a cut, 2.0 starts with the computer and says it again.
        computer.next_runs();
        Ok(computer.next.get() != Next::IsUninstalled)
    }
}

fn manifest() -> NextManifest {
    let setup = |version: &str| SetupFile {
        url: format!("mem://setup-{version}.exe"),
        size: 1,
        sha256: "ab".repeat(32),
    };
    NextManifest {
        format: 1,
        version: NEXT.into(),
        android_major: 17,
        setup: setup(NEXT),
        return_to: ReturnTo {
            version: FROM.into(),
            setup: setup(FROM),
        },
    }
}

/// Switches the computer on: the installed service starts, then the helper when it is
/// registered. Returns what a service of v1 found.
fn switch_on(computer: &Computer) -> Result<Option<AtStart>, String> {
    let mut found = None;
    if computer.version().as_deref() == Some(FROM) {
        found = Some(computer.mover().at_service_start()?);
    }
    if computer.has_helper() {
        computer.mover().run_helper()?;
        // A service that was started again by the helper reads the journal.
        if computer.version().as_deref() == Some(FROM) {
            found = Some(computer.mover().at_service_start()?);
        }
    }
    if let Some(AtStart::Returned { .. }) = &found {
        computer.mover().returned_is_told()?;
    }
    Ok(found)
}

const USERS: [&str; 2] = ["user1", "user2"];

/// The whole move, its power cut after `steps` changes and again after `again` in the next run,
/// then left to finish.
fn run(name: &str, next: Next, steps: u32, again: Option<u32>) -> (Computer, bool, AtStart) {
    let mut computer = Computer::new(name, next, &USERS);
    computer.files = FaultyFiles::cut_after(steps);
    let mut result = computer.prepare(&USERS);
    if result.is_ok() {
        result = switch_on(&computer).map(|_| ());
    }
    let cut = computer.files.is_cut();
    assert!(cut || result.is_ok(), "{next:?}: {result:?}");
    for files in [again.map(FaultyFiles::cut_after), None, None] {
        for user in USERS {
            assert!(
                computer.data_is_safe(user),
                "{next:?}: {user}'s data after a cut at {steps}, {again:?}"
            );
        }
        computer = computer.restarted(files.unwrap_or_else(FaultyFiles::sound));
        let _ = switch_on(&computer);
    }
    let end = if computer.version().as_deref() == Some(FROM) {
        computer.mover().at_service_start().unwrap()
    } else {
        AtStart::Free(None)
    };
    (computer, cut, end)
}

/// Runs the move with every cut, and every second cut a few steps after the first.
fn every_cut(name: &str, next: Next, check: impl Fn(&Computer, &str)) {
    let mut steps = 0;
    loop {
        let mut cut = false;
        for again in [None, Some(0), Some(1), Some(3), Some(7), Some(20)] {
            let case = format!("{next:?}, cut after {steps} and {again:?}");
            let (computer, was_cut, end) = run(name, next, steps, again);
            cut = was_cut;
            assert_eq!(end, AtStart::Free(None), "{case}");
            assert!(!computer.has_helper(), "{case}: the helper stays");
            assert!(!computer.dir.join("move").exists(), "{case}: files stay");
            check(&computer, &case);
        }
        if !cut {
            break;
        }
        steps += 1;
        assert!(steps < 500, "the move never ends");
    }
    assert!(steps > 20, "{steps} steps");
    let _ = fs::remove_dir_all(
        std::env::temp_dir().join(format!("dsa-move-{name}-{}", std::process::id())),
    );
}

/// The add-on disk is where this version reads it, whole.
fn has_its_addons(computer: &Computer, case: &str) {
    let places = computer.places(WITH_ADDONS);
    let folder = places.now.path().parent().unwrap();
    assert!(
        computer.addons_are_in(folder),
        "{case}: the add-ons are gone"
    );
}

/// This version is back as it was: the VM's files, the key and the settings, and nothing else.
fn is_as_before(computer: &Computer, case: &str) {
    assert_eq!(computer.version().as_deref(), Some(FROM), "{case}");
    assert_eq!(
        fs::read_to_string(computer.settings().join("machine.json")).unwrap(),
        "settings of v1",
        "{case}"
    );
    assert_eq!(
        fs::read_to_string(computer.configuration()).unwrap(),
        "configuration of v1",
        "{case}"
    );
    assert_eq!(
        fs::read_to_string(computer.folders_file()).unwrap(),
        FOLDER.1,
        "{case}"
    );
    has_its_addons(computer, case);
    for user in USERS {
        assert!(computer.whole_in(user, false), "{case}: {user}'s files");
        assert!(computer.key_is_there(user), "{case}: {user}'s key");
        assert_eq!(
            fs::read_to_string(computer.settings_of(user)).unwrap(),
            format!("{user}'s settings"),
            "{case}"
        );
        let places = computer.places(user);
        assert!(!places.held().exists(), "{case}");
        assert!(!places.next_folder().exists(), "{case}");
        assert!(!computer.user(user).next_keys().exists(), "{case}");
        let moving = computer.user(user);
        assert!(!moving.held().exists(), "{case}");
        assert!(!kernel_disk_folder(&moving.disk).exists(), "{case}");
    }
}

#[test]
fn fr56_the_vm_disks_go_only_after_2_0_opened_the_data() {
    every_cut("opens", Next::Opens, |computer, case| {
        // Cut before the switch, the move is undone and the user may choose again.
        if computer.version().as_deref() == Some(FROM) {
            return is_as_before(computer, case);
        }
        for user in USERS {
            assert!(computer.opened(user), "{case}");
            assert!(!computer.user(user).held().exists(), "{case}");
            assert!(!computer.places(user).held().exists(), "{case}");
        }
        let places = computer.places(WITH_ADDONS);
        assert!(computer.addons_are_in(&places.next_folder()), "{case}");
    });
}

#[test]
fn fr56_a_2_0_that_started_without_the_users_add_ons_gives_way_to_this_version() {
    every_cut("loses-addons", Next::LosesAddons, is_as_before);
}

#[test]
fn fr56_add_ons_that_are_gone_before_the_switch_stop_the_move() {
    let computer = Computer::new("addons-gone", Next::Opens, &USERS);
    computer.prepare(&USERS).unwrap();
    fs::remove_dir_all(computer.places(WITH_ADDONS).next_folder()).unwrap();
    let found = switch_on(&computer).unwrap();
    assert!(
        matches!(&found, Some(AtStart::Returned { why, .. }) if why.contains("addons.vhd is not there")),
        "{found:?}"
    );
    is_as_before(&computer, "add-ons gone");
    let _ = fs::remove_dir_all(&computer.dir);
}

#[test]
fn fr56_an_add_on_waiting_for_the_next_start_is_there_at_2_0s_first() {
    let computer = Computer::new("addons-pending", Next::Opens, &USERS);
    let places = computer.places(WITH_ADDONS);
    let [digests, disk, new_digests, pending] = places.now.files();
    fs::rename(&disk, &pending).unwrap();
    fs::rename(&digests, &new_digests).unwrap();
    // An earlier try of 2.0 left one of its own.
    fs::create_dir_all(places.next_folder()).unwrap();
    fs::write(places.next.path(), "another").unwrap();
    computer.prepare(&USERS).unwrap();
    assert!(
        pending.exists() && !disk.exists(),
        "this version's is only read"
    );
    assert!(computer.addons_are_in(&places.next_folder()));
    switch_on(&computer).unwrap();
    assert!(computer.opened(WITH_ADDONS));
    let _ = fs::remove_dir_all(&computer.dir);
}

#[test]
fn fr56_a_2_0_that_cannot_open_the_data_gives_way_to_this_version() {
    every_cut("fails", Next::Fails, is_as_before);
}

#[test]
fn fr56_a_2_0_that_opens_new_empty_data_gives_way_to_this_version() {
    every_cut("new-data", Next::MakesNewData, is_as_before);
}

#[test]
fn fr56_a_setup_that_fails_leaves_this_version_as_it_was() {
    every_cut("setup", Next::SetupFails, is_as_before);
    every_cut("service", Next::ServiceFails, is_as_before);
}

#[test]
fn fr56_a_2_0_uninstalled_before_it_opened_the_data_leaves_the_vm_disks() {
    every_cut("uninstalled", Next::IsUninstalled, |computer, case| {
        for user in USERS {
            assert!(computer.whole_in(user, false), "{case}: {user}'s files");
            assert!(computer.key_is_there(user), "{case}: {user}'s key");
        }
        has_its_addons(computer, case);
    });
}

#[test]
fn fr56_a_user_2_0_did_not_open_keeps_their_vm_disk_beside_one_it_did() {
    let (computer, _, _) = run("both", Next::OpensAllBut("user2"), 1000, None);
    assert_eq!(computer.version().as_deref(), Some(NEXT));
    assert!(computer.opened("user1"));
    assert!(!computer.user("user1").held().exists());
    assert!(computer.whole_in("user2", true));
    let note = fs::read_to_string(computer.user("user2").held().join(KEPT_NOTE)).unwrap();
    assert!(note.contains("no key") && note.contains(FROM), "{note}");
    let settings = computer.user("user2").held().join(SETTINGS);
    assert_eq!(
        fs::read_to_string(settings.join("user2.json")).unwrap(),
        "user2's settings"
    );
    assert!(!settings.join("user1.json").exists());
    // Another move does not mix with it.
    fs::write(computer.dir.join("installed"), FROM).unwrap();
    let why = computer.prepare(&["user2"]).unwrap_err();
    assert!(why.contains("kept from an earlier update"), "{why}");
    let _ = fs::remove_dir_all(&computer.dir);
}

#[test]
fn fr56_a_vm_disk_that_is_kept_has_its_add_ons_beside_it() {
    for steps in 0..200 {
        let (computer, cut, _) = run("both-addons", Next::OpensAllBut(WITH_ADDONS), steps, None);
        if computer.version().as_deref() == Some(NEXT) {
            let held = computer.user(WITH_ADDONS).held();
            assert!(computer.whole_in(WITH_ADDONS, true), "cut after {steps}");
            // This version takes them from there when the user moves the files back.
            assert!(computer.addons_are_in(&held), "cut after {steps}");
            assert!(held.join(SETTINGS).join("user1.json").exists());
            assert!(!computer.places(WITH_ADDONS).held().exists());
        }
        let _ = fs::remove_dir_all(&computer.dir);
        if !cut {
            return;
        }
    }
    panic!("the move never ends");
}

#[test]
fn fr56_the_user_is_told_that_this_version_is_back_and_why() {
    let computer = Computer::new("told", Next::Fails, &USERS);
    computer.prepare(&USERS).unwrap();
    // The service of v1 that starts meanwhile starts no Android.
    assert_eq!(
        computer.mover().at_service_start().unwrap(),
        AtStart::Held(NEXT.into())
    );
    assert_eq!(
        switch_on(&computer).unwrap(),
        Some(AtStart::Returned {
            next: NEXT.into(),
            why: "no key".into()
        })
    );
    // Once.
    assert_eq!(
        computer.mover().at_service_start().unwrap(),
        AtStart::Free(None)
    );
    let _ = fs::remove_dir_all(&computer.dir);
}

#[test]
fn fr56_a_2_0_without_the_carried_data_is_never_started() {
    let computer = Computer::new("lost", Next::Opens, &USERS);
    computer.prepare(&USERS).unwrap();
    fs::remove_dir_all(kernel_disk_folder(&computer.user("user2").disk)).unwrap();
    let found = switch_on(&computer).unwrap();
    assert!(
        matches!(&found, Some(AtStart::Returned { why, .. }) if why.contains("not there any more")),
        "{found:?}"
    );
    is_as_before(&computer, "lost data");
    let _ = fs::remove_dir_all(&computer.dir);
}

#[test]
fn fr56_what_2_0_reports_is_read_as_it_means() {
    let read = |text: &str| read_report(Some(text.as_bytes()), FILE_SYSTEM, &[]);
    assert_eq!(read_report(None, FILE_SYSTEM, &[]), FirstBoot::Unknown);
    assert_eq!(read(""), FirstBoot::Unknown);
    assert_eq!(
        read(r#"{"format":2,"outcome":"opened"}"#),
        FirstBoot::Unknown
    );
    assert_eq!(read(r#"{"format":1,"attempts":1}"#), FirstBoot::Unknown);
    assert_eq!(read(r#"{"format":1,"attempts":3}"#), FirstBoot::Unknown);
    assert!(matches!(
        read(r#"{"format":1,"attempts":4}"#),
        FirstBoot::Failed(_)
    ));
    assert_eq!(
        read(
            r#"{"format":1,"attempts":9,"outcome":"opened","detail":"","file_system":"9d1f0c6e5a7b2384"}"#
        ),
        FirstBoot::Opened
    );
    // Opened, but not the data that was carried, or not saying so.
    for other in [
        r#"{"format":1,"attempts":1,"outcome":"opened","file_system":"9d1f0c6e5a7b2385"}"#,
        r#"{"format":1,"attempts":1,"outcome":"opened"}"#,
    ] {
        assert!(matches!(read(other), FirstBoot::Failed(_)), "{other}");
    }
    assert!(matches!(
        read_report(Some(br#"{"format":1,"outcome":"opened"}"#), "", &[]),
        FirstBoot::Failed(_)
    ));
    // Opened, and with or without the add-ons the user has.
    let with = |addons: &str| {
        let report = format!(
            r#"{{"format":1,"attempts":1,"outcome":"opened","file_system":"{FILE_SYSTEM}"{addons}}}"#
        );
        let has = ["gapps.img".to_string(), "widevine.img".to_string()];
        read_report(Some(report.as_bytes()), FILE_SYSTEM, &has)
    };
    assert_eq!(
        with(r#","addons":["arm-translation.img","widevine.img","gapps.img"]"#),
        FirstBoot::Opened
    );
    assert_eq!(
        with(r#","addons":["widevine.img"]"#),
        FirstBoot::Failed(
            "Android started without the Google apps image, and forgets its apps and their data \
             then"
                .into()
        )
    );
    assert!(matches!(with(""), FirstBoot::Failed(_)));
    assert_eq!(
        read(r#"{"format":1,"attempts":1,"outcome":"failed","detail":"why"}"#),
        FirstBoot::Failed("why".into())
    );
}

#[test]
fn fr56_too_little_room_names_the_volume_and_what_is_missing() {
    let gib = 1u64 << 30;
    // Two users on one volume add up.
    let found = needs([
        ("C:\\".to_string(), 10 * gib, 6 * gib),
        ("D:\\".to_string(), 10 * gib, 9 * gib),
        ("C:\\".to_string(), 10 * gib, 5 * gib),
    ]);
    assert_eq!(found.len(), 2);
    let text = shortage(&found).unwrap();
    assert!(text.contains("C:\\ needs 1024 MiB more"), "{text}");
    assert!(!text.contains("D:\\"), "{text}");
    assert_eq!(shortage(&found[1..]), None);
}
