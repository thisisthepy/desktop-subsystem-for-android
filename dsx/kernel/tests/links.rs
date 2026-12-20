//! A program of the host that the guest reaches by name.
#![cfg(windows)]

use dsx_kernel::links::{Keeper, Links, Program, Reach, BROKEN, BYTES, ENDED, MADE, ROOM, SPACE};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};

const SOON: Duration = Duration::from_secs(10);

/// The kernel's side, with the host's word that there is something to look at.
struct Guest {
    links: Links,
    raised: Receiver<()>,
}

impl Guest {
    fn new(name: &str, place: &str) -> Self {
        Self::of(name, place, Keeper::User)
    }

    fn of(name: &str, place: &str, keeper: Keeper) -> Self {
        let (raise, raised) = channel();
        let raise = std::sync::Mutex::new(raise);
        let program = Program {
            name: name.to_owned(),
            place: place.to_owned(),
            keeper,
            memory: None,
        };
        let links = Links::new(&[program], move || {
            let _ = raise.lock().unwrap().send(());
        });
        Self { links, raised }
    }

    /// Sleeps, as a thread of the guest does, until the connection is in one of `states`.
    fn wait(&self, link: u64, states: u64) -> u64 {
        loop {
            let state = self.links.state(link);
            if state & states != 0 {
                return state;
            }
            self.raised.recv_timeout(SOON).expect("nobody was told");
            let mut news = [0; 4];
            while self.links.news(&mut news) > 0 {}
        }
    }

    fn send(&self, link: u64, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            assert_eq!(self.wait(link, SPACE | BROKEN) & BROKEN, 0);
            let (to, room) = self.links.space(link);
            let count = room.min(bytes.len());
            // SAFETY: the room is this side's until it says `sent`.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, count) };
            self.links.sent(link, count);
            bytes = &bytes[count..];
        }
    }

    fn receive(&self, link: u64, length: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        while bytes.len() < length && self.wait(link, BYTES | ENDED) & BYTES != 0 {
            let (from, count) = self.links.waiting(link);
            // SAFETY: the bytes stay until this side says `taken`.
            bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(from, count) });
            self.links.taken(link, count);
        }
        bytes
    }
}

fn place(name: &str) -> String {
    format!(r"\\.\pipe\dsx-links-{name}-{}", std::process::id())
}

/// One pipe at `place`. The program behind it answers when it is called.
fn pipe(place: &str) -> impl FnOnce() -> File {
    let name: Vec<u16> = place.encode_utf16().chain([0]).collect();
    // SAFETY: the name ends with a zero.
    let pipe = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            4,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(pipe, INVALID_HANDLE_VALUE);
    // SAFETY: the handle is open and this file's alone.
    let file = unsafe { File::from_raw_handle(pipe) };
    move || {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the file's handle.
        let connected = unsafe { ConnectNamedPipe(file.as_raw_handle(), std::ptr::null_mut()) };
        // SAFETY: nothing was called since.
        assert!(connected != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED);
        file
    }
}

fn pattern(length: usize) -> Vec<u8> {
    (0..length)
        .map(|at| (at % 251) as u8 ^ (at >> 12) as u8)
        .collect()
}

#[test]
fn pr1_a_program_of_the_guest_and_one_of_the_host_hear_each_other() {
    let place = place("both");
    let answer = pipe(&place);
    let guest = Guest::new("echo", &place);
    let length = 5 * ROOM + 123;
    let host = std::thread::spawn(move || {
        let mut pipe = answer();
        let mut bytes = vec![0; length];
        pipe.read_exact(&mut bytes).unwrap();
        pipe.write_all(&bytes).unwrap();
        // The guest's end comes after all it sent.
        assert!(pipe.read(&mut [0]).map_or(true, |count| count == 0));
    });
    assert_eq!(guest.links.name(0), Some("echo"));
    assert_eq!(guest.links.name(1), None);
    let link = guest.links.open(b"echo").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    let sent = pattern(length);
    guest.send(link, &sent);
    assert!(guest.receive(link, length) == sent);
    guest.links.close(link);
    host.join().unwrap();
}

#[test]
fn pr1_what_either_sent_before_it_ended_arrives() {
    let place = place("end");
    let answer = pipe(&place);
    let guest = Guest::new("word", &place);
    let host = std::thread::spawn(move || {
        let mut pipe = answer();
        pipe.write_all(b"from the host").unwrap();
        let mut bytes = [0; 14];
        pipe.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"from the guest");
    });
    let link = guest.links.open(b"word").unwrap();
    guest.send(link, b"from the guest");
    host.join().unwrap();
    assert_eq!(guest.receive(link, usize::MAX), b"from the host");
    assert_eq!(guest.wait(link, BROKEN) & (ENDED | BROKEN), ENDED | BROKEN);
    guest.links.close(link);
    // A number that means nothing any more is an ended connection, not a fault.
    assert_eq!(guest.links.state(link), ENDED | BROKEN);
    assert_eq!(guest.links.space(link).1, 0);
}

/// The guest's program ends while the host's takes nothing: what was sent waits for it.
#[test]
fn pr1_the_guest_may_go_before_the_host_takes_what_it_sent() {
    let place = place("late");
    let answer = pipe(&place);
    let guest = Guest::new("late", &place);
    let link = guest.links.open(b"late").unwrap();
    let mut pipe = answer();
    let sent = pattern(ROOM);
    guest.send(link, &sent);
    guest.links.close(link);
    let mut bytes = vec![0; ROOM];
    pipe.read_exact(&mut bytes).unwrap();
    assert!(bytes == sent);
}

#[test]
fn nfr5_a_program_that_is_not_there_refuses() {
    let guest = Guest::new("nobody", &place("nobody"));
    let link = guest.links.open(b"nobody").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), ENDED);
    guest.links.close(link);
    assert!(guest.links.open(b"unknown").is_err());
}

#[test]
fn pr1_a_program_that_took_the_services_place_has_no_connection() {
    let place = place("service");
    let _answer = pipe(&place);
    let guest = Guest::of("service", &place, Keeper::Service);
    let link = guest.links.open(b"service").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), ENDED);
}

#[test]
fn nfr5_the_kernel_may_go_while_connections_are_open() {
    let place = place("gone");
    let answer = pipe(&place);
    let guest = Guest::new("gone", &place);
    let link = guest.links.open(b"gone").unwrap();
    let mut pipe = answer();
    guest.wait(link, MADE);
    drop(guest);
    assert!(pipe.read(&mut [0]).map_or(true, |count| count == 0));
}

/// What the kernel's process says of a program's presence ([`Links::presence`]): how often the
/// program went away, in the bits above bit 0, and in bit 0 whether it is there now.
fn presence(gone: u64, here: bool) -> u64 {
    gone << 1 | u64::from(here)
}

/// Takes every word that there is news, and what the programs' news is.
fn presence_news(guest: &Guest) -> u64 {
    while guest.raised.try_recv().is_ok() {}
    guest.links.presence_news()
}

/// Sleeps until the kernel is told that the program's presence changed. The word that there is
/// news may be for a connection too, which is not this.
fn presence_changed(guest: &Guest) {
    while guest.links.presence_news() & 1 == 0 {
        guest
            .raised
            .recv_timeout(SOON)
            .expect("the guest was not woken");
    }
}

/// A program of the host whose connection broke is gone for the guest until it says it listens
/// again, which it does by opening the kernel's pipe for that once: the guest is woken then.
#[test]
fn nfr5_a_program_that_listens_again_wakes_the_guest() {
    use dsx_kernel::links::listening_again;

    let place = place("again");
    let answer = pipe(&place);
    let guest = Guest::new("again", &place);
    assert_eq!(
        guest.links.presence(0),
        presence(0, true),
        "a program is taken as there at first"
    );
    let link = guest.links.open(b"again").unwrap();
    // The program takes the connection and goes away.
    drop(answer());
    assert_ne!(guest.wait(link, ENDED) & ENDED, 0);
    assert_eq!(
        guest.links.presence(0),
        presence(1, false),
        "the program ended the connection: it went away once"
    );
    assert_eq!(presence_news(&guest) & 1, 1);
    guest.links.close(link);

    listening_again(&place, None).expect("the kernel's pipe takes the word");
    presence_changed(&guest);
    assert_eq!(
        guest.links.presence(0),
        presence(1, true),
        "it said it listens again: there, and it went away once"
    );

    // A program that starts again while the guest had it as there went away all the same.
    listening_again(&place, None).unwrap();
    presence_changed(&guest);
    assert_eq!(
        guest.links.presence(0),
        presence(2, true),
        "it started again while it was there: the one before went away"
    );
}

/// Only who keeps the program may say it listens again: the host's service here, which this
/// test is not.
#[test]
fn pr1_a_program_that_is_not_the_keeper_cannot_say_it_listens_again() {
    use dsx_kernel::links::listening_again;

    let place = place("keeper");
    let guest = Guest::of("keeper", &place, Keeper::Service);
    let refused = listening_again(&place, None).expect_err("another user's word was taken");
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(
        guest.links.presence(0),
        presence(0, true),
        "nothing changed"
    );
    assert_eq!(presence_news(&guest), 0);
}

/// The kernel's side of the guest's sockets that programs of the host reach at `places`, which
/// this process's user may connect to.
fn reaching(places: &[&str]) -> Guest {
    reaching_as(places, Keeper::User)
}

/// The kernel's side of the guest's sockets that programs of the host reach at `places`, which
/// those `keeper` lets in may connect to.
fn reaching_as(places: &[&str], keeper: Keeper) -> Guest {
    let (raise, raised) = channel();
    let raise = std::sync::Mutex::new(raise);
    let reaches: Vec<Reach> = (places.iter().enumerate())
        .map(|(index, place)| Reach {
            place: (*place).to_owned(),
            path: format!("/dev/socket/test{index}"),
            drops: false,
            keeper,
        })
        .collect();
    let links = Links::new(&[], move || {
        let _ = raise.lock().unwrap().send(());
    })
    .with_reaches(&reaches);
    Guest { links, raised }
}

/// Waits for the next connection that came to the guest's sockets: its number and the socket's
/// place.
fn came(guest: &Guest) -> (u64, u64) {
    loop {
        let (mut links, mut places) = ([0; 4], [0; 4]);
        if guest.links.reached(&mut links, &mut places) > 0 {
            return (links[0], places[0]);
        }
        guest.raised.recv_timeout(SOON).expect("nobody was told");
    }
}

/// Opens the pipe this process made at `place`, as a program of the host outside it does.
fn reach(place: &str) -> File {
    dsx_kernel::links::reach(place, None).expect("the guest's socket is reached")
}

#[test]
fn fr21_a_program_of_the_host_reaches_a_socket_of_the_guest_through_the_kernel() {
    let place = format!("dsx-reach-{}", std::process::id());
    let guest = reaching(&[&place]);
    assert_eq!(guest.links.reach_path(0), Some("/dev/socket/test0"));
    assert_eq!(guest.links.reach_path(1), None);
    let mut host = reach(&place);
    host.write_all(b"stream lids=0").unwrap();
    let (link, at) = came(&guest);
    assert_eq!(at, 0);
    // The host made it: the kernel only connects it to the guest's socket.
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    assert_eq!(guest.receive(link, 13), b"stream lids=0");
    let length = 3 * ROOM + 45;
    let host = std::thread::spawn(move || {
        let mut bytes = vec![0; length];
        host.read_exact(&mut bytes).unwrap();
        // The guest's end comes after all it sent.
        assert!(host.read(&mut [0]).map_or(true, |count| count == 0));
        bytes
    });
    let sent = pattern(length);
    guest.send(link, &sent);
    guest.links.close(link);
    assert!(host.join().unwrap() == sent);
}

#[test]
fn fr21_each_program_that_comes_has_a_connection_of_its_own() {
    let (one, two) = (
        format!("dsx-reach-one-{}", std::process::id()),
        format!("dsx-reach-two-{}", std::process::id()),
    );
    let guest = reaching(&[&one, &two]);
    let first = reach(&two);
    let (link, at) = came(&guest);
    assert_eq!(at, 1);
    // Another comes while the first is there, to the same socket.
    let mut second = reach(&two);
    let (other, at) = came(&guest);
    assert_eq!(at, 1);
    assert_ne!(link, other);
    // A program that leaves ends its connection alone.
    drop(first);
    assert_ne!(guest.wait(link, ENDED) & ENDED, 0);
    assert_eq!(guest.links.state(other) & ENDED, 0);
    second.write_all(b"x").unwrap();
    assert_eq!(guest.receive(other, 1), b"x");
    guest.links.close(link);
    guest.links.close(other);
}

#[test]
fn pr1_a_guests_socket_has_one_place_that_nobody_else_made() {
    let place = format!("dsx-reach-taken-{}", std::process::id());
    let first = reaching(&[&place]);
    // Another process's pipe of that name would be refused the same way: the place is this
    // process's alone, so nobody stands between the programs of the host and the guest.
    let second = reaching(&[&place]);
    let mut host = reach(&place);
    host.write_all(b"?").unwrap();
    let (link, _) = came(&first);
    assert_eq!(first.receive(link, 1), b"?");
    let (mut links, mut places) = ([0; 4], [0; 4]);
    assert_eq!(second.links.reached(&mut links, &mut places), 0);
    first.links.close(link);
}

/// Whether this process runs as the host's own service account (LocalSystem).
fn runs_as_the_service() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, IsWellKnownSid, TokenUser, WinLocalSystemSid, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: this process's own token, closed below.
    assert_ne!(
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) },
        0
    );
    let mut room = [0u64; 32];
    let mut size = 0;
    // SAFETY: room of the size given, aligned for TOKEN_USER.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            room.as_mut_ptr().cast(),
            std::mem::size_of_val(&room) as u32,
            &mut size,
        )
    };
    // SAFETY: opened above.
    unsafe { CloseHandle(token) };
    assert_ne!(read, 0);
    // SAFETY: GetTokenInformation wrote a TOKEN_USER at the start.
    let user = unsafe { &*room.as_ptr().cast::<TOKEN_USER>() };
    // SAFETY: the SID the token names, inside `room`.
    unsafe { IsWellKnownSid(user.User.Sid, WinLocalSystemSid) != 0 }
}

#[test]
fn pr1_a_user_process_cannot_open_the_logs_pipe() {
    // The service itself may; this test speaks for any other program.
    if runs_as_the_service() {
        return;
    }
    let place = format!("dsx-reach-service-{}", std::process::id());
    let guest = reaching_as(&[&place], Keeper::Service);
    let refused = dsx_kernel::links::reach(&place, None)
        .expect_err("a user's program opened a pipe only the service may open");
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    // Nor can the user, who owns the pipe, give themselves the right to open it.
    let path: Vec<u16> = format!(r"\\.\pipe\LOCAL\{place}")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: the name ends with a zero; the handle is closed when it was opened at all.
    let opened = unsafe {
        windows_sys::Win32::Storage::FileSystem::CreateFileW(
            path.as_ptr(),
            windows_sys::Win32::Foundation::GENERIC_READ
                | windows_sys::Win32::Storage::FileSystem::WRITE_DAC,
            0,
            std::ptr::null(),
            windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if opened != INVALID_HANDLE_VALUE {
        // SAFETY: opened just now.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(opened) };
        panic!("the pipe's owner could change who may open it");
    }
    // SAFETY: plain call.
    assert_eq!(
        unsafe { GetLastError() },
        windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED
    );
    // A pipe of the user's own keeps letting the user in beside it.
    let open = format!("dsx-reach-user-{}", std::process::id());
    let other = reaching(&[&open]);
    let mut host = reach(&open);
    host.write_all(b"?").unwrap();
    let (link, at) = came(&other);
    assert_eq!(at, 0);
    other.links.close(link);
    // Nothing came to the service's socket.
    let (mut links, mut places) = ([0; 4], [0; 4]);
    assert_eq!(guest.links.reached(&mut links, &mut places), 0);
}
