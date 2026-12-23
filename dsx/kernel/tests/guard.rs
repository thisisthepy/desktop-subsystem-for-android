//! The guest kept from the host's own services by the kernel's process, over the host's real
//! sockets.
#![cfg(unix)]

use dsx_kernel::datagrams::{Wanted, AGAIN};
use dsx_kernel::guard::{Guard, Own, REFUSED};
use dsx_kernel::links::{Links, BYTES, ENDED, MADE};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SOON: Duration = Duration::from_secs(10);

/// A host with no address but its loopback's, which needs no list.
fn none() -> std::io::Result<Vec<IpAddr>> {
    Ok(Vec::new())
}

fn guest() -> (Links, Receiver<()>) {
    let (raise, raised) = channel();
    let raise = Mutex::new(raise);
    let links = Links::new(&[], move || {
        let _ = raise.lock().unwrap().send(());
    })
    .with_guard(Guard::new(Arc::new(Own::new(none))));
    (links, raised)
}

/// A socket as a guest process makes one.
fn socket(kind: libc::c_int) -> usize {
    // SAFETY: plain values.
    let socket = unsafe { libc::socket(libc::AF_INET, kind, 0) };
    assert!(socket >= 0);
    socket as usize
}

fn is_open(socket: usize) -> bool {
    // SAFETY: asks of a number only.
    unsafe { libc::fcntl(socket as libc::c_int, libc::F_GETFD) != -1 }
}

#[test]
fn fr28_the_guest_is_refused_a_connection_to_a_service_of_the_hosts() {
    let (links, raised) = guest();
    let service = TcpListener::bind("127.0.0.1:0").unwrap();
    service.set_nonblocking(true).unwrap();
    let to = service.local_addr().unwrap();
    // A number far above the others, so that no other test's socket takes it meanwhile.
    let given = {
        let made = socket(libc::SOCK_STREAM);
        // SAFETY: the socket is this test's.
        let high = unsafe { libc::fcntl(made as libc::c_int, libc::F_DUPFD, 200) };
        assert!(high >= 200);
        // SAFETY: as above.
        unsafe { libc::close(made as libc::c_int) };
        high as usize
    };
    assert_eq!(links.connect(given, None, to), Err(REFUSED));
    assert!(!is_open(given), "the refused socket is left open");
    assert_eq!(service.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

    // The host's program connects to the guest's listener all the same.
    let anywhere = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let place = links
        .bind(socket(libc::SOCK_STREAM), anywhere, false)
        .unwrap();
    let next = || {
        links
            .takes_sockets_for_listens()
            .then(|| socket(libc::SOCK_STREAM))
    };
    links.listen(place, next(), 4).unwrap();
    let there = links.here(place).unwrap();
    let _host = std::net::TcpStream::connect(there).unwrap();
    while links.state(place) & (BYTES | ENDED) == 0 {
        raised.recv_timeout(SOON).expect("nobody came");
        while links.news(&mut [0; 4]) > 0 {}
    }
    let (link, _) = links.accept(place, next()).unwrap();
    assert_eq!(links.state(link) & MADE, MADE);
    links.close(link);
    links.close(place);
}

#[test]
fn fr28_a_guests_socket_answers_the_host_program_it_heard_from_and_no_other() {
    let (links, raised) = guest();
    let anywhere = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let open = || {
        links
            .datagrams(socket(libc::SOCK_DGRAM), anywhere, Wanted::default())
            .unwrap()
    };
    let (asked, silent) = (open(), open());
    let host = || {
        let it = UdpSocket::bind("127.0.0.1:0").unwrap();
        it.set_read_timeout(Some(SOON)).unwrap();
        it
    };
    let (program, other) = (host(), host());
    let (at, elsewhere) = (program.local_addr().unwrap(), other.local_addr().unwrap());
    assert_eq!(links.send(asked, Some(at), b"first"), Err(REFUSED));
    assert_eq!(links.peer(asked, Some(at)), Err(REFUSED));

    program
        .send_to(b"question", links.here(asked).unwrap())
        .unwrap();
    let mut bytes = [0; 64];
    let from = loop {
        match links.receive(asked, &mut bytes) {
            Ok((length, from)) => {
                assert_eq!(&bytes[..length], b"question");
                break from;
            }
            Err(error) => assert_eq!(error, AGAIN),
        }
        raised.recv_timeout(SOON).expect("nothing came");
        while links.news(&mut [0; 4]) > 0 {}
    };
    assert_eq!(from, at);
    links.send(asked, Some(at), b"answer").unwrap();
    let (length, _) = program.recv_from(&mut bytes).unwrap();
    // Nothing of what was refused came before it.
    assert_eq!(&bytes[..length], b"answer");
    // Not another program, nor another socket of the guest's.
    assert_eq!(links.send(asked, Some(elsewhere), b"x"), Err(REFUSED));
    assert_eq!(links.send(silent, Some(at), b"x"), Err(REFUSED));
    links.peer(asked, Some(at)).unwrap();
    links.close(asked);
    links.close(silent);
}

#[test]
fn fr28_a_guests_datagram_to_a_group_is_not_given_to_the_hosts_programs() {
    let (links, _raised) = guest();
    let made = socket(libc::SOCK_DGRAM);
    // Another number of the same socket, to ask the host what became of it.
    // SAFETY: the socket is this test's.
    let same = unsafe { libc::dup(made as libc::c_int) };
    let anywhere = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
    let link = links.datagrams(made, anywhere, Wanted::default()).unwrap();
    let loops = || {
        let mut on: libc::c_int = -1;
        let mut length = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: room of the size given.
        let asked = unsafe {
            libc::getsockopt(
                same,
                libc::IPPROTO_IP,
                libc::IP_MULTICAST_LOOP,
                std::ptr::from_mut(&mut on).cast(),
                &mut length,
            )
        };
        assert_eq!(asked, 0);
        // The host may answer in one byte, the lowest here.
        on & 0xff
    };
    assert_eq!(loops(), 0, "before the program says anything");
    links.set(
        link,
        dsx_kernel::links::Setting::Group(dsx_kernel::links::Group {
            ipv6: false,
            network: 0,
            hops: 4,
            here: true,
        }),
    );
    assert_eq!(loops(), 0, "when the program asks for them");
    links.close(link);
    // SAFETY: this test's own.
    unsafe { libc::close(same) };
}
