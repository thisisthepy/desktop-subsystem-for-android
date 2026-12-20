//! logd's reader connection, passed to `dsa logcat` over the local API's Unix socket.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_host_core::android_api::conformance::{FakeAndroids, RunningService};
use dsa_host_core::android_api::AndroidService;
use dsa_host_core::host_api::{GivenLogReader, HostApiClient, LogReader, LogReaders};
use dsa_host_unix::log_reader::{pass_log_reader, KERNEL_GUEST, LOG_READER};
use dsa_host_unix::socket::{UnixLocalConnector, UnixLocalListener};
use dsa_transport::Passed;

const WAIT: Duration = Duration::from_secs(10);

/// A fresh folder under the build's temporary directory, given relative to the working
/// directory: a socket's path has at most about 100 bytes, which a CI runner's checkout exceeds.
fn fresh_folder() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "r{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    relative_to_cwd(&dir)
}

fn relative_to_cwd(target: &Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let target = target.canonicalize().unwrap();
    let common = cwd
        .components()
        .zip(target.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut relative: PathBuf = cwd.components().skip(common).map(|_| "..").collect();
    relative.extend(target.components().skip(common));
    relative
}

/// The descriptor that came, as a socket.
fn passed_socket(given: Option<GivenLogReader>) -> UnixStream {
    match given {
        Some(GivenLogReader::Passed(passed)) => {
            UnixStream::from(passed.take::<OwnedFd>().expect("a descriptor came"))
        }
        Some(GivenLogReader::Handle(handle)) => {
            panic!("expected a descriptor, got handle {handle}")
        }
        None => panic!("expected a descriptor, and the log was to come through the service"),
    }
}

#[test]
fn pr1_the_local_api_passes_logds_reader_over_a_unix_socket() {
    let path = fresh_folder().join("api.sock");
    let listener = UnixLocalListener::bind(&path, 0o600).unwrap();
    // Stands in for the kernel's place: the service's end of a connection whose other end is
    // logd's, which the test keeps.
    let (service_end, logd_end) = UnixStream::pair().unwrap();
    let service_end = Arc::new(Mutex::new(Some(service_end)));
    let readers: LogReaders = Arc::new(move |_: &str, _: &str, _: Option<u32>| {
        let end = service_end.lock().unwrap().take().ok_or("asked twice")?;
        Ok(Some(LogReader::Passed(Passed::new(OwnedFd::from(end)))))
    });
    let androids = Arc::new(FakeAndroids::default());
    let service =
        dsa_host_core::android_api::service(androids, "test service").with_log_readers(readers);
    let _service = RunningService::start_service(Box::new(listener), service);

    let mut client =
        HostApiClient::connect(&mut UnixLocalConnector { path }, "test", WAIT).unwrap();
    client.start().unwrap();
    let mut reader = passed_socket(client.open_log_reader().unwrap());
    drop(client);

    // What goes in at one end comes out at the other, both ways, and the service holds
    // nothing of it: its end went with the answer.
    let mut logd = logd_end;
    reader.write_all(b"stream lids=0").unwrap();
    let mut asked = [0; 13];
    logd.read_exact(&mut asked).unwrap();
    assert_eq!(&asked, b"stream lids=0");
    logd.write_all(b"entries").unwrap();
    let mut entries = [0; 7];
    reader.read_exact(&mut entries).unwrap();
    assert_eq!(&entries, b"entries");
    drop(reader);
    let mut rest = Vec::new();
    logd.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty(), "the reader's end was the only one left");
}

#[test]
fn pr1_the_service_reaches_logd_at_the_kernels_place_and_passes_that_connection() {
    let folder = fresh_folder();
    let kernel = UnixListener::bind(folder.join(LOG_READER)).unwrap();
    let address = format!("{KERNEL_GUEST}{}", folder.display());
    let passed = pass_log_reader(&address, "uid:1000", None).unwrap();
    let Some(LogReader::Passed(passed)) = passed else {
        panic!("expected a connection to pass, got {passed:?}");
    };
    let mut reader = UnixStream::from(passed.take::<OwnedFd>().unwrap());
    let (mut taken, _) = kernel.accept().unwrap();
    reader.write_all(b"?").unwrap();
    let mut byte = [0; 1];
    taken.read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"?");
    // An Android in a VM has no such place: its log comes through the service.
    assert!(pass_log_reader("fake-vm-id-1234", "uid:1000", None)
        .unwrap()
        .is_none());
    // A kernel's place nobody listens at says so.
    let gone = format!("{KERNEL_GUEST}{}", fresh_folder().display());
    assert!(pass_log_reader(&gone, "uid:1000", None).is_err());
}
