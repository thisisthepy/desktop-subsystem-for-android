//! The move against a computer whose power goes out at any step. What the computer is (which DSA
//! is installed, whether the helper is registered) is kept in files, as a real one keeps it, so
//! it outlives a cut.

use std::cell::{Cell, RefCell};
use std::fs;

use super::*;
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
    /// It says it cannot open the data of the users whose name ends in "2"; opens the others'.
    OpensFirstOnly,
    /// It fails for everyone.
    Fails,
    /// It cannot mount the data, makes a new file system in its place, and opens that.
    MakesNewData,
    /// The user uninstalls it before it says anything.
    IsUninstalled,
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
        fs::create_dir_all(computer.settings()).unwrap();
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
        }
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
        read_report(fs::read(user.report()).ok().as_deref(), FILE_SYSTEM) == FirstBoot::Opened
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
            // A data reset in 2.0, or its uninstallation, takes the key.
            let _ = fs::remove_file(user.files().keymint_root_key());
            let outcome = match self.next.get() {
                Next::Fails => "failed",
                Next::OpensFirstOnly if name.ends_with('2') => "failed",
                Next::Opens | Next::OpensFirstOnly | Next::MakesNewData => "opened",
                _ => continue,
            };
            fs::write(
                user.report(),
                format!(
                    r#"{{"format":1,"attempts":1,"outcome":"{outcome}","detail":"no key","file_system":"{}"}}"#,
                    if self.next.get() == Next::MakesNewData {
                        "00000000000000ff"
                    } else {
                        FILE_SYSTEM
                    }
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
    fn run_setup(&self, setup: &Path, remove: bool) -> Result<(), String> {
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
            }
            (false, false) => {
                assert_eq!(self.version(), None, "v1 does not install over 2.0");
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
    for user in USERS {
        assert!(computer.whole_in(user, false), "{case}: {user}'s files");
        assert!(computer.key_is_there(user), "{case}: {user}'s key");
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
        }
    });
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
    });
}

#[test]
fn fr56_a_user_2_0_did_not_open_keeps_their_vm_disk_beside_one_it_did() {
    let (computer, _, _) = run("both", Next::OpensFirstOnly, 1000, None);
    assert_eq!(computer.version().as_deref(), Some(NEXT));
    assert!(computer.opened("user1"));
    assert!(!computer.user("user1").held().exists());
    assert!(computer.whole_in("user2", true));
    let note = fs::read_to_string(computer.user("user2").held().join(KEPT_NOTE)).unwrap();
    assert!(note.contains("no key") && note.contains(FROM), "{note}");
    // Another move does not mix with it.
    fs::write(computer.dir.join("installed"), FROM).unwrap();
    let why = computer.prepare(&["user2"]).unwrap_err();
    assert!(why.contains("kept from an earlier update"), "{why}");
    let _ = fs::remove_dir_all(&computer.dir);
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
    let read = |text: &str| read_report(Some(text.as_bytes()), FILE_SYSTEM);
    assert_eq!(read_report(None, FILE_SYSTEM), FirstBoot::Unknown);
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
        read_report(Some(br#"{"format":1,"outcome":"opened"}"#), ""),
        FirstBoot::Failed(_)
    ));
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
