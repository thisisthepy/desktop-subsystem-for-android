use std::fs;
use std::io::Cursor;

use super::*;
use crate::durable_files::faulty::{FaultyFiles, CUT};

struct User {
    dir: PathBuf,
    files: UserFiles,
}

impl User {
    /// A user whose files hold `mark` in their bytes; `records` says whether the optional
    /// records are there.
    fn new(name: &str, mark: u8, records: bool) -> User {
        let dir = std::env::temp_dir().join(format!("dsa-backup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("DSA/keys")).unwrap();
        let user = User {
            files: UserFiles::of_disk(&dir.join("DSA/android.vhdx")),
            dir,
        };
        user.fill(mark, records);
        user
    }

    fn fill(&self, mark: u8, records: bool) {
        for (i, (name, path)) in self.files.all().iter().enumerate() {
            let _ = fs::remove_file(path);
            if records || matches!(*name, DISK | KEYMINT_ROOT_KEY) {
                // The disk is longer than one chunk and not a whole number of them.
                let len = if *name == DISK { CHUNK + 4321 } else { 40 + i };
                let bytes: Vec<u8> = (0..len).map(|n| (n % 251) as u8 ^ mark).collect();
                fs::write(path, bytes).unwrap();
            }
        }
    }

    fn state(&self) -> Vec<Option<Vec<u8>>> {
        self.files
            .all()
            .iter()
            .map(|(_, path)| fs::read(path).ok())
            .collect()
    }

    fn backup(&self) -> Vec<u8> {
        let path = self.dir.join("picked.dsabackup");
        let mut out = File::create(&path).unwrap();
        write_backup(self.sources(), &mut out, &mut header(), &|_| {}).unwrap();
        fs::read(path).unwrap()
    }

    fn sources(&self) -> Vec<Source> {
        self.files
            .all()
            .into_iter()
            .filter_map(|(name, path)| {
                let file = File::open(path).ok()?;
                let size = file.metadata().unwrap().len();
                Some(Source { name, file, size })
            })
            .collect()
    }

    /// Restores `backup` as the service does.
    fn restore(&self, backup: &[u8], disk: &FaultyFiles) -> Result<(), String> {
        let restore = Restore::new(self.files.clone(), disk);
        let create = |path: &Path| {
            disk.step()?;
            File::create(path).map_err(|e| e.to_string())
        };
        let header = restore.unpack(&mut Cursor::new(backup), &create, &|_| {})?;
        restore.apply(&header)
    }

    /// Whether nothing but the user's own files is in the folder.
    fn tidy(&self) -> bool {
        !self.files.root.join(STAGE_FOLDER).exists()
            && !self.files.root.join(REPLACED_FOLDER).exists()
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn header() -> Header {
    Header {
        format: FORMAT,
        made_at: 1_800_000_000,
        dsa_version: "1.2.6".into(),
        image_version: Some("17.0.0-1".into()),
        parts: Vec::new(),
    }
}

#[test]
fn fr56_a_backup_restored_is_the_same_bytes() {
    let user = User::new("same", 0x11, true);
    let before = user.state();
    let backup = user.backup();
    user.fill(0x77, true);
    assert_ne!(user.state(), before);
    user.restore(&backup, &FaultyFiles::sound()).unwrap();
    assert_eq!(user.state(), before);
    assert!(user.tidy());
}

#[test]
fn fr56_a_record_the_backup_does_not_have_goes() {
    // The record that the data was booted unverified decides which keys open: one of the newer
    // data must not stay beside the older disk.
    let user = User::new("records", 0x11, false);
    let before = user.state();
    let backup = user.backup();
    user.fill(0x77, true);
    user.restore(&backup, &FaultyFiles::sound()).unwrap();
    assert_eq!(user.state(), before);
}

#[test]
fn fr56_a_restore_cut_at_any_step_leaves_the_old_data_or_the_backup() {
    let user = User::new("cut", 0x11, true);
    let new = user.state();
    let backup = user.backup();
    let (mut kept_old, mut became_new) = (0, 0);
    for records in [true, false] {
        for steps in 0.. {
            user.fill(0x77, records);
            let old = user.state();
            let disk = FaultyFiles::cut_after(steps);
            let done = user.restore(&backup, &disk);
            if done.is_ok() {
                assert_eq!(user.state(), new);
                break;
            }
            // The next start may be cut short too, any number of times.
            for again in 0..4 {
                let _ = finish_restore(&user.files, &FaultyFiles::cut_after(again));
            }
            finish_restore(&user.files, &FaultyFiles::sound()).unwrap();
            let after = user.state();
            assert!(after == old || after == new, "cut after {steps} steps");
            if after == old {
                kept_old += 1;
            } else {
                became_new += 1;
            }
            assert!(user.tidy(), "cut after {steps} steps");
        }
    }
    assert!(kept_old > 2 && became_new > 2, "{kept_old} {became_new}");
}

#[test]
fn fr56_a_damaged_backup_replaces_nothing() {
    let user = User::new("damaged", 0x11, true);
    let backup = user.backup();
    user.fill(0x77, true);
    let old = user.state();
    let mut cases = vec![
        ("cut short", backup[..backup.len() - 1].to_vec()),
        ("cut short", backup[..CHUNK].to_vec()),
        ("not a DSA backup", b"PK\x03\x04 something else".to_vec()),
        ("cut short", Vec::new()),
    ];
    for at in [backup.len() / 2, backup.len() - 1] {
        let mut flipped = backup.clone();
        flipped[at] ^= 1;
        cases.push(("checksum", flipped));
    }
    let mut longer = backup.clone();
    longer.push(0);
    cases.push(("follows its end", longer));
    for (says, bytes) in cases {
        let why = verify_backup(&mut Cursor::new(&bytes), &|_| {}).unwrap_err();
        assert!(why.contains(says), "{why}");
        let why = user.restore(&bytes, &FaultyFiles::sound()).unwrap_err();
        assert!(why.contains(says), "{why}");
        assert_eq!(user.state(), old);
        assert!(user.tidy());
    }
}

#[test]
fn fr56_a_part_with_an_unknown_name_is_never_written() {
    let user = User::new("names", 0x11, true);
    let mut head = header();
    head.parts = vec![Part {
        name: "..\\..\\evil".into(),
        size: 1,
    }];
    let text = serde_json::to_vec(&head).unwrap();
    let mut bytes = MAGIC.to_vec();
    bytes.extend((text.len() as u32).to_le_bytes());
    bytes.extend(&text);
    bytes.push(7);
    let hash = Sha256::digest(&bytes);
    bytes.extend(hash);
    let why = user.restore(&bytes, &FaultyFiles::sound()).unwrap_err();
    assert!(why.contains("does not know"), "{why}");
    assert!(user.tidy());
}

#[test]
fn fr56_a_disk_that_was_never_made_is_not_backed_up() {
    let user = User::new("none", 0x11, false);
    fs::remove_file(&user.files.disk).unwrap();
    let mut out = File::create(user.dir.join("picked")).unwrap();
    let why = write_backup(user.sources(), &mut out, &mut header(), &|_| {}).unwrap_err();
    assert!(why.contains("never been started"), "{why}");
}

#[test]
fn fr56_the_cut_the_tests_make_stops_every_change() {
    let user = User::new("tool", 0x11, true);
    let disk = FaultyFiles::cut_after(0);
    assert!(disk.is_cut());
    assert_eq!(disk.remove_file(&user.files.disk).unwrap_err(), CUT);
    assert!(user.files.disk.exists());
}

#[test]
fn fr56_a_file_that_is_no_backup_is_told_apart() {
    let user = User::new("magic", 1, false);
    let backup = user.backup();
    assert!(is_backup(&mut Cursor::new(&backup)));
    // A cut backup still says what it is, so its fault is named as damage.
    assert!(is_backup(&mut Cursor::new(&backup[..20])));
    for other in [&b""[..], &backup[..4], &b"vhdxfile and more"[..]] {
        assert!(!is_backup(&mut Cursor::new(other)));
    }
}

#[test]
fn fr56_a_backup_of_a_newer_android_is_refused() {
    let held = header();
    assert_eq!(fits_android(&held, Some(17)), Ok(()));
    assert_eq!(fits_android(&held, Some(18)), Ok(()));
    let refused = fits_android(&held, Some(16)).unwrap_err();
    assert!(refused.contains("Android 17"), "{refused}");
    // Nothing is refused on a guess.
    assert_eq!(fits_android(&held, None), Ok(()));
    let unknown = Header {
        image_version: None,
        ..header()
    };
    assert_eq!(fits_android(&unknown, Some(16)), Ok(()));
}
