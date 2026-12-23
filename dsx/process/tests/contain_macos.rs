//! The sandbox of macOS around the guest's processes, as the host itself enforces it: a program
//! inside connects to none of the host's own services, though it goes around the guard that the
//! kernel's process asks, and to no Unix socket but those the container was let connect to. The
//! host's programs still reach what it listens on.
#![cfg(target_os = "macos")]

use dsx_process::contain::Container;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

const TEST: &str = "fr28_a_program_in_the_macos_sandbox_reaches_none_of_the_hosts_services";
/// The port of the host's service, set for the run of this test that is inside the container.
const SERVICE: &str = "DSX_TEST_SERVICE";
/// The folder of the Unix sockets, which the run inside may write in too.
const FOLDER: &str = "DSX_TEST_FOLDER";
/// What the run inside writes before the port it listens on.
const LISTENING: &str = "dsx-test-listening";

#[test]
fn fr28_a_program_in_the_macos_sandbox_reaches_none_of_the_hosts_services() {
    if let Ok(port) = std::env::var(SERVICE) {
        return inside(port.parse().unwrap());
    }
    let service = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = service.local_addr().unwrap().port();
    // Short: a Unix socket's path holds 103 bytes.
    let folder = PathBuf::from(format!("/tmp/dsx-guard-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let _open = UnixListener::bind(folder.join("open")).unwrap();
    let _shut = UnixListener::bind(folder.join("shut")).unwrap();

    let own = std::env::current_exe().unwrap();
    let container = Container::open("dsx-test-guard").unwrap();
    container.admit(own.parent().unwrap()).unwrap();
    container.admit_writing(&folder).unwrap();
    container.admit_connecting(&folder.join("open")).unwrap();
    // The only test of this program, so nothing else reads the environment meanwhile.
    std::env::set_var(SERVICE, port.to_string());
    std::env::set_var(FOLDER, &folder);
    let (output, written) = std::io::pipe().unwrap();
    let written = File::from(OwnedFd::from(written));
    let run = container
        .start_into(
            &own,
            &["--exact", TEST, "--nocapture"],
            &File::open("/dev/null").unwrap(),
            &written,
        )
        .unwrap();
    // The end of what it writes comes when it ends, if it says nothing.
    drop(written);
    let mut lines = BufReader::new(output).lines().map(Result::unwrap);
    let theirs = lines.find_map(|line| {
        let (_, port) = line.split_once(LISTENING)?;
        port.trim().parse::<u16>().ok()
    });
    let heard = theirs.map(|port| {
        let mut hello = String::new();
        TcpStream::connect(("127.0.0.1", port))
            .and_then(|mut stream| stream.read_to_string(&mut hello))
            .map(|_| hello)
    });
    // Read to the end, for why it failed if it did.
    let rest: Vec<String> = lines.collect();
    let ended = run.wait().unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(ended, 0, "the run inside the container failed: {rest:#?}");
    assert_eq!(heard.unwrap().unwrap(), "hello");
}

fn inside(port: u16) {
    let folder = PathBuf::from(std::env::var_os(FOLDER).unwrap());
    // Whoever the host reaches inside, it answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{LISTENING} {}", listener.local_addr().unwrap().port());
    let (mut stream, _) = listener.accept().unwrap();
    stream.write_all(b"hello").unwrap();
    drop(stream);

    let refused = TcpStream::connect(("127.0.0.1", port)).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
    UnixStream::connect(folder.join("open")).expect("the socket it was let connect to");
    let refused = UnixStream::connect(folder.join("shut")).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
}
