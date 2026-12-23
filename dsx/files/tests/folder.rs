//! A host folder as the guest's kernel reads it.
#![cfg(any(windows, target_os = "linux", target_os = "macos"))]

use dsx_files::file_share::ninep::errno;
use dsx_files::folder::{Folders, DIRECT, END, FILE, FOLDER, READ, WRITE};
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// A folder of the test's own, gone when it ends. It has a file, a folder with a file, and
/// beside it there is a file that is not in it.
struct Scratch(PathBuf, #[allow(dead_code)] Disk);

/// The tests' use of the disk: together, or alone for the one that fills it.
#[allow(dead_code)]
enum Disk {
    Shared(RwLockReadGuard<'static, ()>),
    Alone(RwLockWriteGuard<'static, ()>),
}

static DISK: RwLock<()> = RwLock::new(());

impl Scratch {
    fn new(name: &str) -> Self {
        let disk = DISK.read().unwrap_or_else(|held| held.into_inner());
        Self::with(name, Disk::Shared(disk))
    }

    /// With no other test beside it, which would find the disk full for a moment.
    fn alone(name: &str) -> Self {
        let disk = DISK.write().unwrap_or_else(|held| held.into_inner());
        Self::with(name, Disk::Alone(disk))
    }

    fn with(name: &str, disk: Disk) -> Self {
        let own = std::env::temp_dir().join(format!("dsx-folder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&own);
        std::fs::create_dir_all(own.join("shared/inner")).unwrap();
        std::fs::write(own.join("shared/word.txt"), b"from the host\n").unwrap();
        std::fs::write(own.join("shared/inner/deep.txt"), b"deep").unwrap();
        std::fs::write(own.join("secret.txt"), b"not shared").unwrap();
        Self(own, disk)
    }

    fn folders(&self) -> Folders {
        Folders::new(&[("docs".into(), self.0.join("shared"))]).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The names `list` gives with room for `room` bytes at a time, with their ids and kinds.
fn names(folders: &Folders, open: u64, room: usize) -> Vec<(String, u64, u32)> {
    let mut found = Vec::new();
    let mut buffer = vec![0u8; room];
    loop {
        let len = folders.list(open, found.len() as u64, &mut buffer).unwrap();
        if len == 0 {
            found.sort();
            return found;
        }
        let mut at = 0;
        while at < len {
            let word = |from: usize| u32::from_ne_bytes(buffer[from..from + 4].try_into().unwrap());
            let id = u64::from_ne_bytes(buffer[at..at + 8].try_into().unwrap());
            let end = at + 16 + word(at + 12) as usize;
            let name = std::str::from_utf8(&buffer[at + 16..end]).unwrap();
            found.push((name.to_owned(), id, word(at + 8)));
            at = end.next_multiple_of(8);
        }
    }
}

#[test]
fn fr29_a_file_is_read_as_the_host_has_it() {
    let scratch = Scratch::new("read");
    let folders = scratch.folders();
    let docs = folders.find("docs").unwrap();
    assert_eq!(folders.find("other"), Err(errno::ENOENT));

    let about = folders.look(docs, b"/word.txt").unwrap();
    assert_eq!((about.kind, about.size, about.links), (FILE, 14, 1));
    let (open, at_open) = folders.open(docs, b"/word.txt", READ).unwrap();
    assert_eq!(at_open, about);
    let mut bytes = [0u8; 32];
    assert_eq!(folders.read(open, 0, &mut bytes), Ok(14));
    assert_eq!(&bytes[..14], b"from the host\n");
    assert_eq!(folders.read(open, 9, &mut bytes[..2]), Ok(2));
    assert_eq!(&bytes[..2], b"ho");
    assert_eq!(folders.read(open, 14, &mut bytes), Ok(0));

    // What a program of the host writes is there at once, and so is the new size.
    std::fs::write(scratch.0.join("shared/word.txt"), b"longer than it was").unwrap();
    assert_eq!(folders.about(open).unwrap().size, 18);
    assert_eq!(folders.read(open, 12, &mut bytes), Ok(6));
    assert_eq!(&bytes[..6], b"it was");

    // The host may take the file away while the guest has it open.
    std::fs::remove_file(scratch.0.join("shared/word.txt")).unwrap();
    assert_eq!(folders.read(open, 0, &mut bytes), Ok(18));
    assert_eq!(folders.look(docs, b"/word.txt"), Err(errno::ENOENT));
    folders.close(open);
    assert_eq!(folders.read(open, 0, &mut bytes), Err(errno::EBADF));
}

/// The kernel is given every folder the user may share when it starts, and the host lets it into
/// one only while the user shares it: until then the folder is the guest's by name, and nothing
/// of it can be had.
#[test]
fn fr29_a_folder_the_host_lets_in_after_the_start_is_reached_from_then_on() {
    let scratch = Scratch::new("later");
    let later = scratch.0.join("later");
    let folders = Folders::new(&[("later".into(), later.clone())]).unwrap();
    let folder = folders.find("later").unwrap();
    assert_eq!(folders.look(folder, b"/"), Err(errno::ENOENT));

    std::fs::create_dir(&later).unwrap();
    std::fs::write(later.join("now.txt"), b"here").unwrap();
    assert_eq!(folders.look(folder, b"/").unwrap().kind, FOLDER);
    assert_eq!(folders.look(folder, b"/now.txt").unwrap().size, 4);
    // It stays one folder: a path still does not leave it.
    assert_ne!(folders.look(folder, b"/../secret.txt").map(|_| ()), Ok(()));
}

#[test]
fn fr29_a_folder_lists_its_names_with_what_they_are() {
    let scratch = Scratch::new("list");
    for number in 0..300 {
        std::fs::write(scratch.0.join(format!("shared/inner/{number}")), b"").unwrap();
    }
    let folders = scratch.folders();
    let (root, about) = folders.open(0, b"/", READ).unwrap();
    assert_eq!(about.kind, FOLDER);
    let inner = folders.look(0, b"/inner").unwrap();
    let word = folders.look(0, b"/word.txt").unwrap();
    assert_eq!(
        names(&folders, root, 4096),
        [
            ("inner".to_owned(), inner.id, FOLDER),
            ("word.txt".to_owned(), word.id, FILE)
        ]
    );
    let (open, _) = folders.open(0, b"/inner", READ).unwrap();
    let few = names(&folders, open, 64);
    assert_eq!(few.len(), 301);
    assert_eq!(few, names(&folders, open, 64 << 10));
    assert_eq!(folders.list(open, 0, &mut [0; 8]), Err(errno::EINVAL));

    // The names are asked for again from the first.
    std::fs::remove_file(scratch.0.join("shared/word.txt")).unwrap();
    assert_eq!(names(&folders, root, 4096).len(), 1);
}

#[test]
fn fr29_a_path_does_not_leave_the_folder() {
    let scratch = Scratch::new("inside");
    let folders = scratch.folders();
    for path in ["/../secret.txt", "/inner/../../secret.txt", "/./word.txt"] {
        assert_eq!(
            folders.look(0, path.as_bytes()),
            Err(errno::ENOENT),
            "{path}"
        );
    }
    assert_eq!(folders.look(0, b"/\xff"), Err(errno::ENOENT));
    assert_eq!(folders.look(0, b"/word.txt:stream"), Err(errno::ENOENT));
    assert_eq!(folders.look(0, b"/word.txt/more"), not_a_folder());
    assert_eq!(folders.look(0, b"/inner/deep.txt").unwrap().size, 4);

    // A link out of the folder is neither opened nor listed, and one that stays inside is.
    link(&scratch.0, &scratch.0.join("shared").join("out"));
    link(
        &scratch.0.join("shared/inner"),
        &scratch.0.join("shared").join("in"),
    );
    assert_eq!(folders.look(0, b"/out/secret.txt"), Err(errno::EACCES));
    assert_eq!(folders.look(0, b"/out"), Err(errno::EACCES));
    assert_eq!(folders.look(0, b"/in/deep.txt").unwrap().size, 4);
    let (root, _) = folders.open(0, b"/", READ).unwrap();
    let listed: Vec<_> = names(&folders, root, 4096)
        .into_iter()
        .map(|(name, ..)| name)
        .collect();
    assert_eq!(listed, ["in", "inner", "word.txt"]);
}

/// What the host says of a path that goes through a file.
fn not_a_folder() -> Result<dsx_files::folder::About, u32> {
    Err(if cfg!(windows) {
        errno::ENOENT
    } else {
        errno::ENOTDIR
    })
}

#[test]
fn fr29_a_new_file_of_the_same_name_is_another_file() {
    let scratch = Scratch::new("again");
    let folders = scratch.folders();
    let before = folders.look(0, b"/word.txt").unwrap();
    std::fs::write(scratch.0.join("shared/next"), b"new").unwrap();
    std::fs::rename(
        scratch.0.join("shared/next"),
        scratch.0.join("shared/word.txt"),
    )
    .unwrap();
    let after = folders.look(0, b"/word.txt").unwrap();
    assert_ne!((before.id, before.born), (after.id, after.born));
    let (total, free) = folders.space(0).unwrap();
    assert!(total > 0 && free <= total);
}

#[test]
fn fr29_what_the_guest_writes_is_the_hosts_file() {
    let scratch = Scratch::new("write");
    let folders = scratch.folders();
    let there = scratch.0.join("shared/new.txt");
    let made = folders.make(0, b"/new.txt", FILE).unwrap();
    assert_eq!((made.kind, made.size), (FILE, 0));
    assert_eq!(folders.make(0, b"/new.txt", FILE), Err(errno::EEXIST));
    let (open, about) = folders.open(0, b"/new.txt", WRITE).unwrap();
    assert_eq!((about.id, about.born), (made.id, made.born));
    assert_eq!(folders.write(open, 0, b"one two"), Ok(7));
    assert_eq!(std::fs::read(&there).unwrap(), b"one two");

    // At the end, also when a program of the host moved it.
    std::fs::write(&there, b"host").unwrap();
    assert_eq!(folders.write(open, END, b" and guest"), Ok(10));
    assert_eq!(folders.write(open, 0, b"H"), Ok(1));
    assert_eq!(std::fs::read(&there).unwrap(), b"Host and guest");

    // The name is another file's now: the bytes still go to the one that is open.
    folders.remove(0, b"/new.txt", FILE).unwrap();
    folders.make(0, b"/new.txt", FILE).unwrap();
    assert_eq!(folders.write(open, END, b"!"), Ok(1));
    assert_eq!(folders.about(open).unwrap().size, 15);
    assert_eq!(std::fs::read(&there).unwrap(), b"");
    folders.close(open);
    folders.remove(0, b"/new.txt", FILE).unwrap();
    std::fs::write(&there, b"Host and guest").unwrap();
    let (open, _) = folders.open(0, b"/new.txt", WRITE).unwrap();

    // Past the end: what is between reads as zeros.
    folders.resize(open, 4).unwrap();
    assert_eq!(folders.write(open, 6, b"!"), Ok(1));
    assert_eq!(std::fs::read(&there).unwrap(), b"Host\0\0!");
    folders.sync(open).unwrap();
    assert!(folders.read(open, 0, &mut [0; 4]).is_err());

    let (reader, _) = folders.open(0, b"/new.txt", READ).unwrap();
    assert!(folders.write(reader, 0, b"no").is_err());
    folders.sync(reader).unwrap();
    let (root, _) = folders.open(0, b"/", READ).unwrap();
    folders.sync(root).unwrap();
    let (both, _) = folders.open(0, b"/new.txt", READ | WRITE).unwrap();
    assert_eq!(folders.write(both, 0, b"h"), Ok(1));
    let mut bytes = [0; 4];
    assert_eq!(folders.read(both, 0, &mut bytes), Ok(4));
    assert_eq!(&bytes, b"host");
}

#[test]
fn fr29_names_are_made_moved_and_taken_away() {
    let scratch = Scratch::new("names");
    let folders = scratch.folders();
    let shared = scratch.0.join("shared");
    assert_eq!(folders.make(0, b"/box", FOLDER).unwrap().kind, FOLDER);
    assert_eq!(folders.make(0, b"/box", FOLDER), Err(errno::EEXIST));
    assert_eq!(folders.make(0, b"/none/x", FILE), Err(errno::ENOENT));
    assert_eq!(folders.make(0, b"/a:b", FILE), Err(errno::EINVAL));

    // A file takes another name and another folder, over what was there, and is the same file.
    let word = folders.look(0, b"/word.txt").unwrap();
    std::fs::write(shared.join("box/old"), b"old").unwrap();
    assert_eq!(
        folders.rename(0, b"/word.txt", b"/box/old", false),
        Err(errno::EEXIST)
    );
    let (old, _) = folders.open(0, b"/box/old", READ).unwrap();
    folders.rename(0, b"/word.txt", b"/box/old", true).unwrap();
    let moved = folders.look(0, b"/box/old").unwrap();
    assert_eq!((moved.id, moved.born), (word.id, word.born));
    assert_eq!(folders.look(0, b"/word.txt"), Err(errno::ENOENT));
    // What was there is gone by name, and whoever has it open keeps it.
    let mut bytes = [0; 3];
    assert_eq!(folders.read(old, 0, &mut bytes), Ok(3));
    assert_eq!(&bytes, b"old");

    // Only the spelling changes.
    folders.rename(0, b"/box/old", b"/box/OLD", true).unwrap();
    assert_eq!(folders.is_spelled(0, b"/box/OLD"), Ok(true));
    if cfg!(windows) {
        assert_eq!(folders.is_spelled(0, b"/box/old"), Ok(false));
    }

    // A folder goes where an empty one is, and not where one with names is.
    assert_eq!(folders.remove(0, b"/box", FOLDER), Err(errno::ENOTEMPTY));
    assert_eq!(
        folders.rename(0, b"/inner", b"/box", true),
        Err(errno::ENOTEMPTY)
    );
    folders.make(0, b"/empty", FOLDER).unwrap();
    folders.rename(0, b"/inner", b"/empty", true).unwrap();
    assert_eq!(folders.look(0, b"/empty/deep.txt").unwrap().size, 4);
    folders.rename(0, b"/empty", b"/Empty", true).unwrap();

    // A name goes at once, also while the file is open, and can be had again.
    let (open, _) = folders.open(0, b"/box/OLD", READ | WRITE).unwrap();
    folders
        .set_read_only(0, b"/box/OLD", word.id, true)
        .unwrap();
    folders.remove(0, b"/box/OLD", FILE).unwrap();
    assert_eq!(folders.look(0, b"/box/OLD"), Err(errno::ENOENT));
    folders.make(0, b"/box/OLD", FILE).unwrap();
    assert_eq!(folders.write(open, 0, b"still"), Ok(5));
    assert_eq!(folders.look(0, b"/box/OLD").unwrap().size, 0);
    folders.remove(0, b"/box/OLD", FILE).unwrap();
    folders.remove(0, b"/box", FOLDER).unwrap();
    assert!(!shared.join("box").exists());
}

#[test]
fn fr29_nothing_is_changed_outside_the_folder() {
    let scratch = Scratch::new("outside");
    let folders = scratch.folders();
    link(&scratch.0, &scratch.0.join("shared").join("out"));
    let refused = Err(errno::EACCES);
    assert_eq!(folders.make(0, b"/out/new", FILE), Err(errno::EACCES));
    assert_eq!(folders.make(0, b"/out/new", FOLDER), Err(errno::EACCES));
    assert_eq!(folders.remove(0, b"/out/secret.txt", FILE), refused);
    assert_eq!(
        folders.rename(0, b"/word.txt", b"/out/word.txt", true),
        refused
    );
    assert_eq!(
        folders.rename(0, b"/out/secret.txt", b"/secret.txt", true),
        refused
    );
    assert_eq!(
        folders.set_times(0, b"/out/secret.txt", 1, Some(0), Some(0)),
        refused
    );
    assert_eq!(
        folders.set_read_only(0, b"/out/secret.txt", 1, true),
        refused
    );
    assert_eq!(
        folders.open(0, b"/out/secret.txt", WRITE).err(),
        Some(errno::EACCES)
    );
    assert_eq!(folders.make(0, b"/../beside", FILE), Err(errno::ENOENT));
    assert_eq!(
        std::fs::read(scratch.0.join("secret.txt")).unwrap(),
        b"not shared"
    );
}

#[test]
fn fr29_the_guest_sets_a_files_times_and_whether_it_may_be_written() {
    const THEN: i64 = 1_000_000_000_123_456_700;
    const BEFORE: i64 = -1_000_000_000;
    let scratch = Scratch::new("times");
    let folders = scratch.folders();
    let word = folders.look(0, b"/word.txt").unwrap().id;
    let inner = folders.look(0, b"/inner").unwrap().id;
    let (open, _) = folders.open(0, b"/word.txt", WRITE).unwrap();
    folders.write(open, 0, b"F").unwrap();
    folders
        .set_times(0, b"/word.txt", word, Some(BEFORE), Some(THEN))
        .unwrap();
    // As `cp -p` does it: the file that was written is closed after its time was set.
    folders.close(open);
    let about = folders.look(0, b"/word.txt").unwrap();
    assert_eq!((about.read, about.changed), (BEFORE, THEN));

    // A write after that is noted as any other.
    let (open, _) = folders.open(0, b"/word.txt", WRITE).unwrap();
    folders
        .set_times(0, b"/word.txt", word, None, Some(THEN))
        .unwrap();
    folders.write(open, 0, b"f").unwrap();
    folders.close(open);
    assert!(folders.look(0, b"/word.txt").unwrap().changed > THEN);
    folders
        .set_times(0, b"/inner", inner, Some(THEN), Some(THEN))
        .unwrap();
    assert_eq!(folders.look(0, b"/inner").unwrap().changed, THEN);

    folders.set_read_only(0, b"/word.txt", word, true).unwrap();
    assert_eq!(folders.look(0, b"/word.txt").unwrap().read_only, 1);
    folders.set_read_only(0, b"/word.txt", word, false).unwrap();
    assert_eq!(folders.look(0, b"/word.txt").unwrap().read_only, 0);
    let (open, _) = folders.open(0, b"/word.txt", WRITE).unwrap();

    // Another file has the name now. It is left alone, and the one that is open is changed.
    folders.remove(0, b"/word.txt", FILE).unwrap();
    let next = folders.make(0, b"/word.txt", FILE).unwrap();
    folders
        .set_times(0, b"/word.txt", word, None, Some(THEN))
        .unwrap();
    folders.set_read_only(0, b"/word.txt", word, true).unwrap();
    let about = folders.about(open).unwrap();
    assert_eq!((about.changed, about.read_only), (THEN, 1));
    assert_eq!(folders.look(0, b"/word.txt").unwrap(), next);
    folders.close(open);
    let set = folders.set_times(0, b"/word.txt", word, None, Some(THEN));
    assert_eq!(set, Err(errno::ENOENT));
}

#[test]
fn fr29_room_is_kept_for_a_file() {
    let scratch = Scratch::alone("room");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    folders.reserve(open, 0, 5).unwrap();
    assert_eq!(folders.about(open).unwrap().size, 14, "it is not cut");
    folders.reserve(open, 10, 1 << 20).unwrap();
    assert_eq!(folders.about(open).unwrap().size, 10 + (1 << 20));
    let mut bytes = [1; 20];
    assert_eq!(folders.read(open, 0, &mut bytes), Ok(20));
    assert_eq!(&bytes, b"from the host\n\0\0\0\0\0\0");
    let (_, free) = folders.space(0).unwrap();
    assert_eq!(
        folders.reserve(open, 0, free + (1 << 40)),
        Err(errno::ENOSPC)
    );
    assert_eq!(folders.about(open).unwrap().size, 10 + (1 << 20));
    // Other programs use the disk meanwhile, so it is only told from one that was filled.
    assert!(folders.space(0).unwrap().1 > free / 2, "the room is back");
}

#[test]
fn nfr9_bytes_that_are_cleared_take_no_room_on_the_disk() {
    const LONG: u64 = 8 << 20;
    let scratch = Scratch::new("clear");
    let folders = scratch.folders();
    let (open, _) = folders.open(0, b"/word.txt", READ | WRITE).unwrap();
    let written = folders.write(open, 0, &vec![7; LONG as usize]);
    assert_eq!(written, Ok(LONG as usize));
    folders.sync(open).unwrap();
    let before = on_disk(&scratch.0.join("shared/word.txt"));
    assert!(before >= LONG, "{before} bytes of the disk");
    folders.clear(open, 100, LONG - 200).unwrap();
    assert_eq!(folders.about(open).unwrap().size, LONG, "it is as long");
    for (at, value) in [
        (99, 7),
        (100, 0),
        (LONG / 2, 0),
        (LONG - 101, 0),
        (LONG - 100, 7),
    ] {
        let mut byte = [1];
        assert_eq!(folders.read(open, at, &mut byte), Ok(1));
        assert_eq!(byte[0], value, "at {at}");
    }
    let after = on_disk(&scratch.0.join("shared/word.txt"));
    assert!(after <= 256 << 10, "{after} bytes of the disk");
    let (reader, _) = folders.open(0, b"/word.txt", READ).unwrap();
    assert!(folders.clear(reader, 0, 1).is_err(), "only to be read");
}

#[test]
fn fr51_a_file_opened_direct_goes_past_the_host_cache() {
    const PAGE: usize = 4096;
    let scratch = Scratch::new("direct");
    let folders = scratch.folders();
    folders.make(0, b"/contents", FILE).unwrap();
    let (open, _) = folders
        .open(0, b"/contents", READ | WRITE | DIRECT)
        .unwrap();

    // Room that begins at a multiple of a page, as the kernel's pages do.
    let mut room = vec![0u8; 3 * PAGE];
    let skip = room.as_ptr().align_offset(PAGE);
    let page = &mut room[skip..skip + 2 * PAGE];
    page.fill(0x5a);
    assert_eq!(folders.write(open, PAGE as u64, &page[..PAGE]), Ok(PAGE));
    folders.sync(open).unwrap();
    page.fill(0);
    assert_eq!(folders.read(open, PAGE as u64, &mut page[..PAGE]), Ok(PAGE));
    assert!(page[..PAGE].iter().all(|&byte| byte == 0x5a));
    let on_host = std::fs::read(scratch.0.join("shared/contents")).unwrap();
    assert_eq!(on_host.len(), 2 * PAGE);
    assert!(on_host[..PAGE].iter().all(|&byte| byte == 0));

    // The host's cache is not between: it takes only whole sectors at their places, which a
    // file read through the cache would take at any place. (Where in memory the bytes go is
    // not checked: Linux takes any place a disk's controller can reach, one byte apart on
    // some, and the kernel's pages begin at a page anyway.)
    assert!(
        folders.write(open, 1, &page[..PAGE]).is_err(),
        "a write at byte 1"
    );
    assert!(
        folders.write(open, 0, &page[..100]).is_err(),
        "a write of 100 bytes"
    );
}

/// How many bytes of the disk the file has.
#[cfg(windows)]
fn on_disk(path: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut high = 0;
    // SAFETY: a path with its zero, and a number the call fills.
    let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
    u64::from(high) << 32 | u64::from(low)
}

#[cfg(not(windows))]
fn on_disk(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    path.metadata().unwrap().blocks() * 512
}

/// A link to the folder `to`. On Windows a junction, which needs no right of its own.
fn link(to: &Path, at: &Path) {
    #[cfg(windows)]
    {
        // The command takes a `/` for the beginning of an option.
        let [at, to] = [at, to].map(|path| path.components().collect::<PathBuf>());
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([at, to])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(to, at).unwrap();
}
