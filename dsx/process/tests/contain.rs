//! A guest's processes inside the host's container: they make compartments and run code
//! there, and the host refuses them the user's files and settings.
//!
//! This needs the computer's hypervisor. Where it is off, the test says so and passes without
//! running.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_memory::{Access, Change, Pool, PAGE};
use dsx_process::contain::Container;
use dsx_process::kernel::Guest;
use dsx_syscall::x86_64::{FRAME_RFLAGS, FRAME_RIP};
use dsx_syscall::{Compartment, Frame, Reply, Request};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY_CURRENT_USER, KEY_SET_VALUE,
};

const HOST: &str = env!("CARGO_BIN_EXE_dsx-process-host");
const TEST: &str = "fr52_a_guest_process_in_the_container_runs_code_and_is_refused_the_users_files";
/// Set for the run of this test that is inside the container.
const INSIDE: &str = "DSX_TEST_INSIDE_THE_CONTAINER";
/// The folder that the run inside may write in.
const SHARED: &str = "DSX_TEST_SHARED_FOLDER";
const CODE_AT: u64 = 0x40_0000;
const GETPID: u64 = 39;

#[test]
fn fr52_a_guest_process_in_the_container_runs_code_and_is_refused_the_users_files() {
    if std::env::var_os(INSIDE).is_some() {
        return inside();
    }
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // What is refused inside is the user's own to do outside, or the refusals say nothing.
    assert_eq!(write_to_the_users_registry(), 0);
    let name = format!("dsx.test.contain.{}", std::process::id());
    // The test program and the guest process's program are both below this folder.
    let programs = Path::new(HOST).parent().unwrap();
    let container = Container::open(&name).unwrap();
    let shared = std::env::temp_dir().join(&name);
    std::fs::create_dir_all(&shared).unwrap();
    // The user may change this folder and what is below it, and has no right beyond that, as on
    // a disk other than the host's own.
    let user = std::env::var("USERNAME").unwrap();
    let limited = std::process::Command::new("icacls")
        .arg(&shared)
        .args(["/inheritance:r", "/grant", &format!("{user}:(OI)(CI)M")])
        .output()
        .unwrap();
    assert!(limited.status.success(), "{limited:?}");
    std::fs::create_dir_all(shared.join("inner")).unwrap();
    std::fs::write(shared.join("inner/old"), "old").unwrap();
    let admitted = container
        .admit(programs)
        .and_then(|()| container.admit_writing(&shared));
    // The only test of this program, so nothing else reads the environment meanwhile.
    std::env::set_var(INSIDE, "1");
    std::env::set_var(SHARED, &shared);
    let ended = admitted.and_then(|()| {
        container
            .start(&std::env::current_exe().unwrap(), &["--exact", TEST])?
            .wait()
    });
    let dismissed = container
        .dismiss(programs)
        .and_then(|()| container.dismiss(&shared));
    let written = std::fs::read(shared.join("moved"));
    let gone = !shared.join("inner").exists();
    std::fs::remove_dir_all(&shared).unwrap();
    let removed = Container::remove(&name);
    assert_eq!(ended.unwrap(), 0, "the run inside the container failed");
    dismissed.unwrap();
    removed.unwrap();
    assert_eq!(written.unwrap(), b"new", "what was written inside");
    assert!(gone, "what was removed inside");
}

/// Opens the user's software settings to write and says how that went.
fn write_to_the_users_registry() -> u32 {
    let name: Vec<u16> = "Software\0".encode_utf16().collect();
    let mut key = std::ptr::null_mut();
    // SAFETY: the name ends with a zero, and the key is written to a place of this function's.
    let opened =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, KEY_SET_VALUE, &mut key) };
    if opened == 0 {
        // SAFETY: the key was opened above.
        unsafe { RegCloseKey(key) };
    }
    opened
}

/// What the test checks from inside the container.
fn inside() {
    let home = std::env::var_os("USERPROFILE").expect("the user's folder is named");
    let refused = std::fs::read_dir(&home).map(|_| ()).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
    // Nor does it write there, or where its own programs are, which it only reads.
    for folder in [Path::new(&home), Path::new(HOST).parent().unwrap()] {
        let refused = std::fs::write(folder.join("dsx.test.contain"), "x").unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::PermissionDenied, "{folder:?}");
    }
    // In the folder it was let write in, it makes, writes, moves and removes files.
    let shared = std::path::PathBuf::from(std::env::var_os(SHARED).unwrap());
    std::fs::write(shared.join("inner/made"), "made").unwrap();
    std::fs::write(shared.join("inner/old"), "new").unwrap();
    std::fs::rename(shared.join("inner/old"), shared.join("moved")).unwrap();
    std::fs::remove_file(shared.join("inner/made")).unwrap();
    assert!(std::fs::rename(&shared, shared.with_extension("gone")).is_err());
    std::fs::remove_dir(shared.join("inner")).unwrap();
    assert_eq!(write_to_the_users_registry(), ERROR_ACCESS_DENIED);
    assert!(
        Compartment::available(),
        "the hypervisor cannot be reached from inside the container"
    );

    // mov eax, 39; syscall
    let code = [0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05];
    let text = 2 * PAGE;
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: text,
        access: Access::READ_EXECUTE,
    }));
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    frame[FRAME_RIP] = CODE_AT;
    frame[FRAME_RFLAGS] = 0x2;
    channel.reply(Reply::SetFrame(frame));
    match channel.next() {
        Some(Request::Syscall(call)) => assert_eq!(call.number, GETPID),
        other => panic!("the code's system call was expected, not {other:?}"),
    }
}

/// Kernels that start and end at the same time change who may use the folder of their programs
/// at the same time, and none of them undoes what another did.
#[test]
fn fr52_containers_are_let_into_one_folder_at_the_same_time() {
    const CONTAINERS: usize = 8;
    let folder = std::env::temp_dir().join(format!("dsx-rights-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let rights = || {
        let told = std::process::Command::new("icacls").arg(&folder).output();
        told.unwrap().stdout.iter().filter(|&&b| b == b'\n').count()
    };
    let before = rights();
    // One entry, for the folder and what is below it: file rights on an inheritable entry are
    // kept as given, where generic rights were split into two.
    const EACH: usize = 1;
    let names: Vec<String> = (0..CONTAINERS)
        .map(|number| format!("dsx.test.rights{number}"))
        .collect();
    let containers: Vec<Container> = names
        .iter()
        .map(|name| Container::open(name).unwrap())
        .collect();
    let mut seen = Vec::new();
    for _ in 0..20 {
        for let_in in [true, false] {
            std::thread::scope(|threads| {
                for container in &containers {
                    threads.spawn(|| match let_in {
                        true => container.admit(&folder).unwrap(),
                        false => container.dismiss(&folder).unwrap(),
                    });
                }
            });
            seen.push((rights() - before) / EACH);
        }
    }
    for name in &names {
        Container::remove(name).unwrap();
    }
    std::fs::remove_dir(&folder).unwrap();
    assert_eq!(seen, [CONTAINERS, 0].repeat(20));
}

/// When the folder's access list was last written, as the host keeps it.
fn changed(folder: &Path) -> i64 {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    };
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .unwrap();
    // SAFETY: plain data, which the call fills.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle, and room of the size given.
    let read = unsafe {
        GetFileInformationByHandleEx(
            opened.as_raw_handle(),
            FileBasicInfo,
            (&mut info as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    assert_ne!(read, 0, "{}", std::io::Error::last_os_error());
    info.ChangeTime
}

/// A user's shared folder is let in each time Android starts. Writing its access list again
/// passes it down to every file below, so a folder that already lets the container in is not
/// written again.
#[test]
fn fr29_a_folder_that_lets_the_container_in_already_is_not_written_again() {
    let folder = std::env::temp_dir().join(format!("dsx-again-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let name = "dsx.test.again";
    let container = Container::open(name).unwrap();
    // A tick of the host's clock apart, so a write shows in the folder's times.
    let tick = || std::thread::sleep(std::time::Duration::from_millis(50));
    container.admit_writing(&folder).unwrap();
    tick();
    let admitted = changed(&folder);
    container.admit_writing(&folder).unwrap();
    tick();
    let again = changed(&folder);
    container.dismiss(&folder).unwrap();
    let dismissed = changed(&folder);
    Container::remove(name).unwrap();
    std::fs::remove_dir(&folder).unwrap();
    assert_eq!(again, admitted, "the same access list was written again");
    // The folder's times do show a write of its list.
    assert_ne!(dismissed, again);
}
