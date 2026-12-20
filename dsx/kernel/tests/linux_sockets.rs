//! The guest's connections on a Linux host: to a program of the host over a Unix socket, and
//! those that leave the computer over sockets that a guest process made.
#![cfg(target_os = "linux")]

use dsx_kernel::datagrams::{Wanted, AGAIN as NO_DATAGRAM};
use dsx_kernel::links::{
    listening_again, Keeper, Links, Listening, Program, Reach, BROKEN, BYTES, ENDED, MADE, SPACE,
};
use dsx_kernel::listens::AGAIN as NOBODY;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

const SOON: Duration = Duration::from_secs(10);

/// The kernel's side, with the host's word that there is something to look at.
struct Guest {
    links: Links,
    raised: Receiver<()>,
}

impl Guest {
    fn new(programs: &[Program]) -> Self {
        let (raise, raised) = channel();
        let raise = std::sync::Mutex::new(raise);
        let links = Links::new(programs, move || {
            let _ = raise.lock().unwrap().send(());
        });
        Self { links, raised }
    }

    /// Sleeps, as a thread of the guest does, until `ready` holds.
    fn until(&self, mut ready: impl FnMut() -> bool) {
        while !ready() {
            self.raised.recv_timeout(SOON).expect("nobody was told");
            let mut news = [0; 4];
            while self.links.news(&mut news) > 0 {}
        }
    }

    fn wait(&self, link: u64, states: u64) -> u64 {
        let mut state = 0;
        self.until(|| {
            state = self.links.state(link);
            state & states != 0
        });
        state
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

/// A socket as a guest process makes one.
fn socket(datagrams: bool) -> usize {
    let kind = if datagrams {
        libc::SOCK_DGRAM
    } else {
        libc::SOCK_STREAM
    };
    // SAFETY: plain values.
    let socket = unsafe { libc::socket(libc::AF_INET, kind | libc::SOCK_CLOEXEC, 0) };
    assert_ne!(socket, -1);
    socket as usize
}

/// A place for a Unix socket of a test. A Unix socket's address holds at most 107 bytes, so it is
/// in the host's folder for temporary files, under a short name, and not in the build's folder,
/// whose path is longer than that on a runner.
fn place(name: &str) -> PathBuf {
    let place = std::env::temp_dir().join(format!("dsx-{name}-{}", std::process::id()));
    let _ = std::fs::remove_file(&place);
    place
}

#[test]
fn fr49_a_guest_reaches_a_program_of_the_host_over_a_unix_socket() {
    let at = place("reach");
    let listener = UnixListener::bind(&at).unwrap();
    let program = Program {
        name: "camera".into(),
        place: at.to_str().unwrap().into(),
        keeper: Keeper::User,
        memory: None,
    };
    let guest = Guest::new(&[program]);
    let link = guest.links.open(b"camera").unwrap();
    assert_ne!(guest.wait(link, MADE | ENDED) & MADE, 0);
    let (mut there, _) = listener.accept().unwrap();
    guest.send(link, b"from the guest");
    let mut came = [0; 14];
    there.read_exact(&mut came).unwrap();
    assert_eq!(&came, b"from the guest");
    there.write_all(b"from the host").unwrap();
    assert_eq!(guest.receive(link, 13), b"from the host");
    drop(there);
    assert_ne!(guest.wait(link, ENDED) & ENDED, 0);
    guest.links.close(link);
    let _ = std::fs::remove_file(&at);
}

#[test]
fn fr49_a_program_that_is_not_there_takes_no_connection() {
    let program = Program {
        name: "nobody".into(),
        place: place("nobody").to_str().unwrap().into(),
        keeper: Keeper::User,
        memory: None,
    };
    let guest = Guest::new(&[program]);
    let link = guest.links.open(b"nobody").unwrap();
    let state = guest.wait(link, ENDED);
    assert_eq!(state & MADE, 0);
    assert_ne!(state & BROKEN, 0);
}

#[test]
fn fr49_a_program_of_another_keeper_takes_no_connection() {
    // This test's own user is not the host's service.
    // SAFETY: the call only answers.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let at = place("keeper");
    let _listener = UnixListener::bind(&at).unwrap();
    let program = Program {
        name: "service".into(),
        place: at.to_str().unwrap().into(),
        keeper: Keeper::Service,
        memory: None,
    };
    let guest = Guest::new(&[program]);
    let link = guest.links.open(b"service").unwrap();
    assert_eq!(guest.wait(link, ENDED) & MADE, 0);
    let _ = std::fs::remove_file(&at);
}

#[test]
fn fr49_a_program_that_listens_again_is_there_again() {
    let at = place("again");
    let program = Program {
        name: "again".into(),
        place: at.to_str().unwrap().into(),
        keeper: Keeper::User,
        memory: None,
    };
    let guest = Guest::new(&[program]);
    // It went away: its connection was not taken.
    let link = guest.links.open(b"again").unwrap();
    guest.wait(link, ENDED);
    assert_eq!(guest.links.presence(0) & 1, 0);
    guest.links.close(link);
    let _listener = UnixListener::bind(&at).unwrap();
    dsx_kernel::links::listening_again(at.to_str().unwrap()).unwrap();
    guest.until(|| guest.links.presence(0) & 1 != 0);
    let _ = std::fs::remove_file(&at);
}

/// A program of the host at `at`, kept by this test's user.
fn program(name: &str, at: &Path) -> Program {
    Program {
        name: name.into(),
        place: at.to_str().unwrap().into(),
        keeper: Keeper::User,
        memory: None,
    }
}

/// A program of the host at `at` whose queue of connections holds one at most, and holds one.
fn full(at: &Path) -> (UnixListener, UnixStream) {
    let listener = UnixListener::bind(at).unwrap();
    // SAFETY: the listener is open; Linux takes the new length of its queue.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    let first = UnixStream::connect(at).unwrap();
    (listener, first)
}

/// The program says it listens, and the guest hears it: it had the program as there, so the
/// program it had went away once.
fn says_it_listens(guest: &Guest, at: &Path) -> Listening {
    let line = listening_again(at.to_str().unwrap()).unwrap();
    guest.until(|| guest.links.presence(0) == (1 << 1 | 1));
    line
}

#[test]
fn fr49_a_connection_to_a_program_whose_queue_is_full_waits_until_it_has_room() {
    let at = place("full");
    let guest = Guest::new(&[program("full", &at)]);
    let (listener, _first) = full(&at);
    let line = says_it_listens(&guest, &at);
    let link = guest.links.open(b"full").unwrap();
    // Neither taken nor refused: it waits.
    assert_eq!(guest.links.state(link) & (MADE | ENDED), 0);
    let (_taken, _) = listener.accept().unwrap();
    assert!(line.has_room().unwrap(), "nobody asked the program");
    assert_ne!(guest.wait(link, MADE | ENDED) & MADE, 0);
    let (mut there, _) = listener.accept().unwrap();
    guest.send(link, b"after the wait");
    let mut came = [0; 14];
    there.read_exact(&mut came).unwrap();
    assert_eq!(&came, b"after the wait");
    guest.links.close(link);
    let _ = std::fs::remove_file(&at);
}

#[test]
fn fr49_a_connection_given_up_while_it_waits_for_room_is_refused() {
    let at = place("giveup");
    let guest = Guest::new(&[program("giveup", &at)]);
    let (listener, _first) = full(&at);
    let line = says_it_listens(&guest, &at);
    let link = guest.links.open(b"giveup").unwrap();
    assert_eq!(guest.links.state(link) & (MADE | ENDED), 0);
    guest.links.end(link);
    let state = guest.wait(link, ENDED);
    assert_eq!(state & MADE, 0);
    assert_ne!(state & BROKEN, 0);
    assert_eq!(guest.links.error(link), 0);
    // The guest gave up, not the program: it is still there.
    assert_eq!(guest.links.presence(0) & 1, 1);
    guest.links.close(link);
    // Once the program has room, only the connection asked for after it comes.
    let (_taken, _) = listener.accept().unwrap();
    assert!(line.has_room().unwrap(), "nobody asked the program");
    let next = guest.links.open(b"giveup").unwrap();
    assert_ne!(guest.wait(next, MADE | ENDED) & MADE, 0);
    let _ = listener.accept().unwrap();
    listener.set_nonblocking(true).unwrap();
    let nobody = listener.accept().unwrap_err();
    assert_eq!(nobody.kind(), std::io::ErrorKind::WouldBlock);
    guest.links.close(next);
    let _ = std::fs::remove_file(&at);
}

#[test]
fn fr49_a_full_program_that_never_says_when_it_has_room_refuses_at_once() {
    let at = place("silent");
    let guest = Guest::new(&[program("silent", &at)]);
    let (_listener, _first) = full(&at);
    let link = guest.links.open(b"silent").unwrap();
    let state = guest.wait(link, ENDED);
    assert_eq!(state & MADE, 0);
    assert_ne!(state & BROKEN, 0);
    let _ = std::fs::remove_file(&at);
}

#[test]
fn fr49_a_connection_waiting_for_room_is_refused_when_the_program_ends() {
    let at = place("ends");
    let guest = Guest::new(&[program("ends", &at)]);
    let (listener, first) = full(&at);
    let line = says_it_listens(&guest, &at);
    let link = guest.links.open(b"ends").unwrap();
    assert_eq!(guest.links.state(link) & (MADE | ENDED), 0);
    // As when its process ends: its sockets close, and so does what it said it listens over.
    drop((listener, first, line));
    let state = guest.wait(link, ENDED);
    assert_eq!(state & MADE, 0);
    let _ = std::fs::remove_file(&at);
}

#[test]
fn fr49_a_guest_connects_to_another_computer_with_its_own_socket() {
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let to = other.local_addr().unwrap();
    let guest = Guest::new(&[]);
    let link = guest.links.connect(socket(false), None, to).unwrap();
    assert_ne!(guest.wait(link, MADE | ENDED) & MADE, 0);
    let here = guest.links.here(link).unwrap();
    let (mut there, from) = other.accept().unwrap();
    assert_eq!(from, here);
    guest.send(link, b"hello");
    let mut came = [0; 5];
    there.read_exact(&mut came).unwrap();
    assert_eq!(&came, b"hello");
    there.write_all(b"back").unwrap();
    assert_eq!(guest.receive(link, 4), b"back");
    // The guest's side sends nothing more, and the other side sees the end.
    guest.links.finish(link);
    let mut rest = Vec::new();
    there.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty());
    guest.links.close(link);
}

#[test]
fn fr49_a_connection_nobody_answers_says_why() {
    let gone = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let to = gone.local_addr().unwrap();
    drop(gone);
    let guest = Guest::new(&[]);
    let link = guest.links.connect(socket(false), None, to).unwrap();
    let state = guest.wait(link, ENDED);
    assert_eq!(state & MADE, 0);
    assert_eq!(guest.links.error(link), libc::ECONNREFUSED);
}

#[test]
fn fr49_others_connect_to_a_place_where_the_guest_listens() {
    let guest = Guest::new(&[]);
    assert!(!guest.links.takes_sockets_for_listens());
    let place = guest
        .links
        .bind(socket(false), (Ipv4Addr::LOCALHOST, 0).into(), false)
        .unwrap();
    let at = guest.links.here(place).unwrap();
    guest.links.listen(place, None, 8).unwrap();
    assert_eq!(guest.links.accept(place, None), Err(NOBODY));
    let mut other = TcpStream::connect(at).unwrap();
    let mut accepted = None;
    guest.until(|| {
        accepted = guest.links.accept(place, None).ok();
        accepted.is_some()
    });
    let (link, whose) = accepted.unwrap();
    assert_eq!(whose, other.local_addr().unwrap());
    other.write_all(b"knock").unwrap();
    assert_eq!(guest.receive(link, 5), b"knock");
    guest.links.close(link);
    guest.links.close(place);
}

#[test]
fn fr49_datagrams_go_and_come_through_a_socket_of_the_guest_process() {
    let guest = Guest::new(&[]);
    let link = guest
        .links
        .datagrams(
            socket(true),
            (Ipv4Addr::LOCALHOST, 0).into(),
            Wanted::default(),
        )
        .unwrap();
    let here = guest.links.here(link).unwrap();
    let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let there = other.local_addr().unwrap();
    guest.links.send(link, Some(there), b"ping").unwrap();
    let mut came = [0; 16];
    let (length, from) = other.recv_from(&mut came).unwrap();
    assert_eq!((&came[..length], from), (&b"ping"[..], here));
    let mut room = [0; 16];
    assert_eq!(guest.links.receive(link, &mut room), Err(NO_DATAGRAM));
    other.send_to(b"pong", here).unwrap();
    let mut taken = None;
    guest.until(|| {
        taken = guest.links.receive(link, &mut room).ok();
        taken.is_some()
    });
    let (length, whose): (usize, SocketAddr) = taken.unwrap();
    assert_eq!((&room[..length], whose), (&b"pong"[..], there));
    guest.links.close(link);
}

#[test]
fn fr49_the_host_networks_are_read_without_waiting() {
    // What the host has is its own; reading it neither fails nor waits for a change.
    let networks = dsx_kernel::networks::Networks::new(|| {});
    for (network, name) in networks.now() {
        assert!(!network.address.is_loopback(), "{name}");
    }
}

#[test]
fn fr21_a_program_of_the_host_reaches_a_socket_of_the_guest_through_the_kernel() {
    let at = place("reach");
    let guest = Guest::new(&[]);
    let guest = Guest {
        links: guest.links.with_reaches(&[Reach {
            place: at.to_str().unwrap().to_owned(),
            path: "/dev/socket/logdr".to_owned(),
            drops: false,
            keeper: Keeper::User,
        }]),
        raised: guest.raised,
    };
    assert_eq!(guest.links.reach_path(0), Some("/dev/socket/logdr"));
    // Only this process's user (and the host's service) may connect.
    let mode = std::fs::metadata(&at).unwrap();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode.permissions()) & 0o777,
        0o600
    );
    let mut host = UnixStream::connect(&at).unwrap();
    host.write_all(b"stream lids=0").unwrap();
    let (mut links, mut places) = ([0; 4], [0; 4]);
    guest.until(|| guest.links.reached(&mut links, &mut places) > 0);
    let link = links[0];
    assert_eq!(places[0], 0);
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    assert_eq!(guest.receive(link, 13), b"stream lids=0");
    guest.send(link, b"entries");
    let mut bytes = [0; 7];
    host.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"entries");
    // The program's end is the connection's.
    drop(host);
    assert_ne!(guest.wait(link, ENDED) & ENDED, 0);
    guest.links.close(link);
    // The place goes with the kernel.
    drop(guest);
    assert!(!at.exists());
}

#[test]
fn pr1_a_user_process_cannot_open_the_logs_pipe() {
    // Root is the host's service here; this test speaks for any other program.
    // SAFETY: the call only answers.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let at = place("reach-service");
    let guest = Guest::new(&[]);
    let guest = Guest {
        links: guest.links.with_reaches(&[Reach {
            place: at.to_str().unwrap().to_owned(),
            path: "/dev/socket/logdr".to_owned(),
            drops: false,
            keeper: Keeper::Service,
        }]),
        raised: guest.raised,
    };
    // The socket's file lets this process's user connect, and the kernel's process ends the
    // connection at once: nothing the user sends reaches the guest, and nothing comes back.
    let mut host = UnixStream::connect(&at).unwrap();
    let _ = host.write_all(b"stream lids=0");
    let mut byte = [0; 1];
    assert_eq!(host.read(&mut byte).unwrap_or(0), 0);
    let (mut links, mut places) = ([0; 4], [0; 4]);
    assert_eq!(guest.links.reached(&mut links, &mut places), 0);
}
