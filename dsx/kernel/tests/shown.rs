//! Pages of host files among the kernel's own, and the files meanwhile.
#![cfg(any(windows, target_os = "linux", target_os = "macos"))]

use dsx_files::folder::{Folders, FILE, READ, WRITE};
use dsx_kernel::shown::Shown;
use dsx_kernel::spaces::NoSpaces;
use dsx_memory::{Pool, PAGE, VIEW};
use std::path::PathBuf;
use std::sync::Arc;

struct Case {
    path: PathBuf,
    folders: Folders,
    pool: Arc<Pool>,
    shown: Shown,
}

impl Case {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("dsx-shown-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        let pool = Arc::new(Pool::with_room(VIEW, 4 * VIEW).unwrap());
        Self {
            folders: Folders::new(&[("shared".into(), path.clone())]).unwrap(),
            path,
            shown: Shown::new(pool.clone()),
            pool,
        }
    }

    fn file(&self, name: &str, bytes: &[u8]) -> u64 {
        std::fs::write(self.path.join(&name[1..]), bytes).unwrap();
        let how = READ | WRITE;
        self.folders.open(0, name.as_bytes(), how).unwrap().0
    }

    fn show(&self, open: u64, from: u64, place: u64, write: bool) -> u64 {
        self.folders
            .with_file(open, |file| {
                self.shown.show(open, file, from, place * VIEW, write)
            })
            .unwrap()
    }

    fn hide(&self, place: u64) {
        self.shown.hide(place * VIEW, &NoSpaces).unwrap();
    }

    fn byte(&self, at: u64) -> u8 {
        // SAFETY: the tests look only where a file is shown.
        unsafe { self.pool.address(at).read_volatile() }
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn fr51_a_file_that_is_mapped_can_be_moved_replaced_and_removed() {
    let case = Case::new("names");
    let open = case.file("/a", b"first");
    let other = case.file("/b", b"second");
    case.show(open, 0, 1, true);
    case.show(other, 0, 2, true);
    case.folders.rename(0, b"/a", b"/b", true).unwrap();
    assert_eq!(std::fs::read(case.path.join("b")).unwrap(), b"first");
    case.folders.remove(0, b"/b", FILE).unwrap();
    assert!(!case.path.join("b").exists());
    assert_eq!((case.byte(VIEW), case.byte(2 * VIEW)), (b'f', b's'));
    // Whoever still has such a file may map it again.
    case.hide(1);
    assert_eq!(case.show(open, 0, 3, true), PAGE);
    assert_eq!(case.byte(3 * VIEW), b'f');
}

#[test]
fn fr51_a_file_that_grew_is_shown_to_its_new_end_and_shortened_when_nothing_is() {
    let case = Case::new("grew");
    let open = case.file("/a", &[7; PAGE as usize]);
    assert_eq!(case.show(open, 0, 1, false), PAGE);
    case.folders.resize(open, VIEW + 1).unwrap();
    case.folders.write(open, VIEW, b"x").unwrap();
    // The piece it grew into, and the first one again with what it has now.
    assert_eq!(case.show(open, VIEW, 2, true), PAGE);
    assert_eq!(case.byte(2 * VIEW), b'x');
    case.hide(1);
    assert_eq!(case.show(open, 0, 1, true), VIEW);
    assert_eq!((case.byte(VIEW), case.byte(2 * VIEW - 1)), (7, 0));
    case.hide(2);
    // Windows shortens no file while a piece of it is shown; Linux does.
    #[cfg(windows)]
    assert!(case.folders.resize(open, 1).is_err(), "a piece is shown");
    case.hide(1);
    case.folders.resize(open, 1).unwrap();
    assert!(case
        .folders
        .with_file(open, |file| case.shown.show(open, file, VIEW, VIEW, false))
        .is_err());
}
