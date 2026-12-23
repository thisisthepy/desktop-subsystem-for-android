//! What of the host itself the guest's programs may reach over the network: the one rule of
//! every host, whoever carries it out.
//!
//! The guest reaches other computers with the host's own sockets, and none of the host's own
//! services: a connection or a datagram to the host is refused at once with `EPERM`. The host is
//! 127.0.0.0/8, `::1`, the unspecified address (which means this computer) and every address
//! the host has, in IPv4, IPv6 and IPv4 within IPv6.
//!
//! - The host's resolver ([`RESOLVER`]) stays reachable.
//! - The host's programs reach the guest's as other computers do. A socket for datagrams may
//!   answer the last few of them it heard from ([`Peers`]), and no other port of the host's.
//! - A datagram to a group is not given to the host's own members ([`Guard::group`]).
//!
//! On Windows the app container has the host refuse these, and on Linux programs in the host's
//! kernel do, which `dsx-process` attaches to the container. The sandbox of macOS cannot name
//! the host's addresses, so there the kernel's process, which makes every connection of the
//! guest's and sends every datagram, asks this before each.

use crate::links::Group;
use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

/// The port of the host's resolver, the one service of the host's the guest reaches.
pub const RESOLVER: u16 = 53;
/// How many of the host's addresses and ports a socket keeps that it heard from: the newest,
/// each in place of the oldest.
pub const PEERS: usize = 4;
/// The kernel's error number for what is refused (`EPERM`).
pub const REFUSED: i32 = 1;

/// Asks the host for every address it has.
pub type Ask = fn() -> io::Result<Vec<IpAddr>>;

/// `address` as it is compared: an IPv4 address within IPv6 is that IPv4 address, and one that
/// only means something on a network has no number of the network in it, which macOS writes
/// into its third and fourth bytes.
fn plain(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(it) => match it.to_ipv4_mapped() {
            Some(it) => it.into(),
            None if it.is_unicast_link_local() => {
                let mut bytes = it.octets();
                bytes[2..4].fill(0);
                Ipv6Addr::from(bytes).into()
            }
            None => it.into(),
        },
        it => it,
    }
}

#[derive(Default)]
struct Known {
    /// `None` until the host said.
    addresses: Option<BTreeSet<IpAddr>>,
    /// The host tells of each change, and [`Own::refresh`] is called then.
    followed: bool,
}

/// The host's own addresses.
pub struct Own {
    ask: Ask,
    known: Mutex<Known>,
}

impl Own {
    /// The addresses `ask` gives, asked each time until somebody [follows](Own::follow) them.
    pub fn new(ask: Ask) -> Self {
        Self {
            ask,
            known: Mutex::default(),
        }
    }

    /// From here on [`Own::refresh`] is called for each change the host tells of, so the host is
    /// not asked again for each connection.
    pub(crate) fn follow(&self) {
        self.known().followed = true;
        self.refresh();
    }

    /// The host's addresses may have changed.
    pub(crate) fn refresh(&self) {
        Self::look(self.ask, &mut self.known());
    }

    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Held while the host is asked, so that whoever asked last is heard last. What is known
    /// stays when the host does not say.
    fn look(ask: Ask, known: &mut Known) {
        if let Ok(found) = ask() {
            known.addresses = Some(found.into_iter().map(plain).collect());
        }
    }

    /// Whether the host has `address`, which is [`plain`]. A host that never said has them all:
    /// nothing is let through for want of an answer.
    fn has(&self, address: IpAddr) -> bool {
        let mut known = self.known();
        if !known.followed || known.addresses.is_none() {
            Self::look(self.ask, &mut known);
        }
        (known.addresses.as_ref()).is_none_or(|all| all.contains(&address))
    }
}

/// The addresses and ports of the host's that a socket for datagrams heard from.
#[derive(Debug, Default)]
pub struct Peers {
    places: [Option<(IpAddr, u16)>; PEERS],
    next: usize,
}

impl Peers {
    fn has(&self, peer: (IpAddr, u16)) -> bool {
        // A port of zero is nobody's.
        peer.1 != 0 && self.places.contains(&Some(peer))
    }

    fn keep(&mut self, peer: (IpAddr, u16)) {
        if !self.places.contains(&Some(peer)) {
            self.places[self.next] = Some(peer);
            self.next = (self.next + 1) % PEERS;
        }
    }
}

/// Keeps the guest from the host's own services.
#[derive(Clone)]
pub struct Guard(Arc<Own>);

impl Guard {
    pub fn new(own: Arc<Own>) -> Self {
        Self(own)
    }

    /// Whether `address`, which is [`plain`], is the host itself.
    fn is_host(&self, address: IpAddr) -> bool {
        address.is_loopback() || address.is_unspecified() || self.0.has(address)
    }

    /// Whether a socket that heard from `peers` may connect or send to `to`. If not, the
    /// kernel's error number for it.
    pub fn check(&self, to: SocketAddr, peers: &Peers) -> Result<(), i32> {
        let address = plain(to.ip());
        if to.port() == RESOLVER || peers.has((address, to.port())) || !self.is_host(address) {
            Ok(())
        } else {
            Err(REFUSED)
        }
    }

    /// Keeps `from`, which a socket had a datagram from, where it is a program of the host's.
    pub fn heard(&self, from: SocketAddr, peers: &mut Peers) {
        let address = plain(from.ip());
        if self.is_host(address) {
            peers.keep((address, from.port()));
        }
    }

    /// How datagrams to a group go: the host does not give them to its own members, which are
    /// the host's programs.
    pub fn group(&self, to: Group) -> Group {
        Group { here: false, ..to }
    }

    /// How datagrams to a group go from a socket whose program has said nothing of it, for one
    /// for IPv6 or for IPv4: over one network at most.
    pub(crate) fn first_group(&self, ipv6: bool) -> Group {
        self.group(Group {
            ipv6,
            network: 0,
            hops: 1,
            here: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn own() -> io::Result<Vec<IpAddr>> {
        Ok(vec![
            "192.168.1.20".parse().unwrap(),
            "2001:db8::20".parse().unwrap(),
            // As macOS lists it: network 4's number is in it.
            "fe80:4::20".parse().unwrap(),
        ])
    }

    fn guard() -> Guard {
        Guard::new(Arc::new(Own::new(own)))
    }

    fn at(address: &str, port: u16) -> SocketAddr {
        (address.parse::<IpAddr>().unwrap(), port).into()
    }

    #[test]
    fn fr28_the_guest_is_refused_the_hosts_own_services_by_any_address() {
        let (guard, nobody) = (guard(), Peers::default());
        for host in [
            "127.0.0.1",
            "127.1.2.3",
            "0.0.0.0",
            "::1",
            "::",
            "192.168.1.20",
            "2001:db8::20",
            "fe80::20",
            "::ffff:127.0.0.1",
            "::ffff:0.0.0.0",
            "::ffff:192.168.1.20",
        ] {
            for port in [0, 22, 631, 5353, 8080] {
                assert_eq!(guard.check(at(host, port), &nobody), Err(REFUSED), "{host}");
            }
            assert_eq!(guard.check(at(host, RESOLVER), &nobody), Ok(()), "{host}");
        }
    }

    #[test]
    fn fr28_the_guest_reaches_other_computers_whatever_the_port() {
        let (guard, nobody) = (guard(), Peers::default());
        for other in [
            "192.168.1.30",
            "140.82.112.3",
            "::ffff:192.168.1.30",
            "2001:db8::30",
            "fe80::30",
            "224.0.0.251",
            "255.255.255.255",
            "ff02::fb",
        ] {
            assert_eq!(guard.check(at(other, 22), &nobody), Ok(()), "{other}");
        }
    }

    #[test]
    fn fr28_a_socket_answers_only_the_host_programs_it_heard_from() {
        let (guard, mut peers) = (guard(), Peers::default());
        // Another computer is not kept: it takes no place of one of the host's.
        guard.heard(at("140.82.112.3", 443), &mut peers);
        assert_eq!(peers.places, [None; PEERS]);
        let first = at("127.0.0.1", 40001);
        assert_eq!(guard.check(first, &peers), Err(REFUSED));
        guard.heard(first, &mut peers);
        guard.heard(at("::ffff:127.0.0.1", 40001), &mut peers);
        assert_eq!(guard.check(first, &peers), Ok(()));
        assert_eq!(guard.check(at("::ffff:127.0.0.1", 40001), &peers), Ok(()));
        // Neither another port there nor the same port elsewhere on the host.
        assert_eq!(guard.check(at("127.0.0.1", 40002), &peers), Err(REFUSED));
        assert_eq!(guard.check(at("192.168.1.20", 40001), &peers), Err(REFUSED));
        // The newest are kept.
        for port in 0..PEERS as u16 {
            guard.heard(at("192.168.1.20", 50001 + port), &mut peers);
        }
        assert_eq!(guard.check(first, &peers), Err(REFUSED));
        for port in 0..PEERS as u16 {
            assert_eq!(
                guard.check(at("192.168.1.20", 50001 + port), &peers),
                Ok(())
            );
        }
    }

    #[test]
    fn fr28_the_hosts_addresses_are_asked_for_again_only_when_they_change() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        fn moving() -> io::Result<Vec<IpAddr>> {
            let times = ASKED.fetch_add(1, Ordering::Relaxed) as u8;
            Ok(vec![Ipv4Addr::new(10, 0, 0, times).into()])
        }
        let own = Arc::new(Own::new(moving));
        let (guard, nobody) = (Guard::new(own.clone()), Peers::default());
        own.follow();
        for _ in 0..3 {
            assert_eq!(guard.check(at("10.0.0.0", 80), &nobody), Err(REFUSED));
        }
        assert_eq!(ASKED.load(Ordering::Relaxed), 1);
        // The address moved: the old one is another computer's, and the new one the host's.
        own.refresh();
        assert_eq!(guard.check(at("10.0.0.0", 80), &nobody), Ok(()));
        assert_eq!(guard.check(at("10.0.0.1", 80), &nobody), Err(REFUSED));
        assert_eq!(ASKED.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn fr28_nothing_is_let_through_where_the_host_does_not_say_its_addresses() {
        let guard = Guard::new(Arc::new(Own::new(
            || Err(io::ErrorKind::Unsupported.into()),
        )));
        let to = at("140.82.112.3", 443);
        assert_eq!(guard.check(to, &Peers::default()), Err(REFUSED));
    }

    #[test]
    fn fr28_no_multicast_loops_back_to_the_hosts_programs() {
        let asked = Group {
            ipv6: true,
            network: 3,
            hops: 9,
            here: true,
        };
        let goes = guard().group(asked);
        assert!(!goes.here && goes.ipv6);
        assert_eq!((goes.network, goes.hops), (3, 9));
        assert!(!guard().first_group(false).here);
    }
}
