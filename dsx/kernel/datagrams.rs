//! The datagrams a guest exchanges with other computers.
//!
//! A socket of the guest's for datagrams has one of the host's beside it from when it takes an
//! address for others to send to, or from the first time it reaches out. The two have the same
//! port. What comes is taken
//! by the guest's kernel itself, straight from the host, when it has been told that there is
//! something: nothing is kept here.

use crate::guard::{Guard, Peers};
use crate::links::{Setting, Shared, BROKEN, ENDED, MADE, SPACE};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

#[cfg(windows)]
#[path = "datagrams.mingw.rs"]
mod host;
#[cfg(unix)]
#[path = "datagrams.posix.rs"]
mod host;
#[cfg(not(any(windows, unix)))]
mod host {
    //! No guest process runs on these hosts yet, so there is no socket of one.
    use super::{IpAddr, Place, Setting, SocketAddr};
    use std::sync::Arc;

    pub(super) enum Socket {}

    impl Socket {
        pub(super) fn new(
            _: usize,
            _: SocketAddr,
            _: super::Wanted,
        ) -> Result<(Self, SocketAddr), i32> {
            Err(super::UNREACHABLE)
        }
        pub(super) fn peer(&self, _: Option<SocketAddr>) -> Result<SocketAddr, i32> {
            match *self {}
        }
        pub(super) fn send(
            &self,
            _: &Arc<Place>,
            _: Option<SocketAddr>,
            _: &[u8],
        ) -> Result<bool, i32> {
            match *self {}
        }
        pub(super) fn receive(&self, _: &mut [u8]) -> Result<Option<(usize, SocketAddr)>, i32> {
            match *self {}
        }
        pub(super) fn watch(&self, _: &Arc<Place>) -> Result<(), i32> {
            match *self {}
        }
        pub(super) fn set(&self, _: Setting) {
            match *self {}
        }
        pub(super) fn group(&self, _: IpAddr, _: u32, _: bool) -> Result<(), i32> {
            match *self {}
        }
        pub(super) fn abandon(&self) {
            match *self {}
        }
        pub(super) fn close(&self) {
            match *self {}
        }
    }
}

/// How a socket for datagrams is to have its address.
#[derive(Clone, Copy, Default)]
pub struct Wanted {
    /// With that port, and no other when the host has given it away.
    pub exact: bool,
    /// Others may have the same one when they want it so too, as a program says of a port at
    /// which many listen.
    pub shared: bool,
    /// One for IPv6 is not for IPv4 as well.
    pub ipv6_alone: bool,
}

/// How many bytes the host keeps for a socket until the guest's kernel takes them. The kernel
/// counts what it keeps for the program by itself.
#[cfg_attr(
    not(any(windows, unix)),
    expect(dead_code, reason = "only a host with sockets keeps bytes")
)]
const ROOM: u32 = 1 << 20;

/// The address of anyone, of IPv6 or of IPv4, at `port`.
#[cfg_attr(
    not(any(windows, unix, test)),
    expect(dead_code, reason = "only a host with sockets has addresses")
)]
fn anyone(ipv6: bool, port: u16) -> SocketAddr {
    match ipv6 {
        true => (std::net::Ipv6Addr::UNSPECIFIED, port).into(),
        false => (std::net::Ipv4Addr::UNSPECIFIED, port).into(),
    }
}

/// Where a datagram for `to` goes from a socket for IPv6 (`ipv6`) or for IPv4: a socket for
/// IPv6 reaches IPv4 too, by addresses that say so.
#[cfg_attr(
    not(any(windows, unix, test)),
    expect(dead_code, reason = "only a host with sockets sends")
)]
fn reaching(ipv6: bool, to: SocketAddr) -> SocketAddr {
    match to {
        SocketAddr::V4(to) if ipv6 => (to.ip().to_ipv6_mapped(), to.port()).into(),
        to => to,
    }
}

/// Has a socket take the address `at` with `have`, or, when the host has given that port away
/// and the socket is not `wanted` with that one alone, one whose port the host chooses.
#[cfg_attr(
    not(any(windows, unix, test)),
    expect(dead_code, reason = "only a host with sockets has addresses")
)]
fn take_address(
    at: SocketAddr,
    wanted: Wanted,
    have: impl Fn(SocketAddr) -> Result<(), i32>,
) -> Result<(), i32> {
    match have(at) {
        Err(_) if !wanted.exact && at.port() != 0 => have(anyone(at.is_ipv6(), 0)),
        had => had,
    }
}

/// The kernel's error number for a network that cannot be reached (`ENETUNREACH`).
#[cfg_attr(
    any(windows, unix),
    expect(dead_code, reason = "the host says why itself")
)]
const UNREACHABLE: i32 = 101;
/// The kernel's error number for what cannot be done without waiting (`EAGAIN`).
pub const AGAIN: i32 = 11;
/// The kernel's error number for a socket that is not there (`EBADF`).
const GONE: i32 = 9;

struct State {
    /// The host tells of the next datagram that comes.
    watching: bool,
    /// The host has yet to take the last datagram.
    sending: bool,
    here: SocketAddr,
    /// The host's programs it heard from, which it may answer.
    heard: Peers,
    over: bool,
    closed: bool,
}

/// One socket.
struct Place {
    number: u64,
    links: Weak<Shared>,
    socket: host::Socket,
    state: Mutex<State>,
}

#[cfg_attr(
    not(any(windows, unix)),
    expect(dead_code, reason = "only a host with sockets says how it went")
)]
impl Place {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Something came, or the host watches no more.
    fn stirred(&self) {
        let mut state = self.state();
        state.watching = false;
        self.settle(state);
    }

    /// The host took the datagram that it had no room for at first.
    fn went(&self) {
        let mut state = self.state();
        state.sending = false;
        self.settle(state);
    }

    fn settle(&self, mut state: MutexGuard<'_, State>) {
        if !state.over {
            drop(state);
            if let Some(links) = self.links.upgrade() {
                links.tell(self.number);
            }
        } else if !state.watching && !state.sending && !state.closed {
            state.closed = true;
            self.socket.close();
        }
    }

    fn end(&self) {
        let mut state = self.state();
        state.over = true;
        self.socket.abandon();
        self.settle(state);
    }
}

/// The sockets of one kernel.
#[derive(Default)]
pub(crate) struct Datagrams {
    places: Mutex<BTreeMap<u64, Arc<Place>>>,
    /// Keeps the guest from the host's own services, where this process does.
    pub(crate) guard: Option<Guard>,
}

impl Datagrams {
    fn places(&self) -> MutexGuard<'_, BTreeMap<u64, Arc<Place>>> {
        self.places.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn place(&self, number: u64) -> Option<Arc<Place>> {
        self.places().get(&number).cloned()
    }

    pub(crate) fn open(
        &self,
        links: &Arc<Shared>,
        socket: usize,
        at: SocketAddr,
        wanted: Wanted,
    ) -> Result<u64, i32> {
        let (socket, here) = host::Socket::new(socket, at, wanted)?;
        if let Some(guard) = &self.guard {
            socket.set(Setting::Group(guard.first_group(at.is_ipv6())));
        }
        let place = Arc::new(Place {
            number: links.number(),
            links: Arc::downgrade(links),
            socket,
            state: Mutex::new(State {
                watching: false,
                sending: false,
                here,
                heard: Peers::default(),
                over: false,
                closed: false,
            }),
        });
        self.places().insert(place.number, place.clone());
        Ok(place.number)
    }

    /// Whether a socket in `state` may send to `to`.
    fn check(&self, to: Option<SocketAddr>, state: &State) -> Result<(), i32> {
        match (&self.guard, to) {
            (Some(guard), Some(to)) => guard.check(to, &state.heard),
            _ => Ok(()),
        }
    }

    pub(crate) fn peer(&self, number: u64, to: Option<SocketAddr>) -> Result<(), i32> {
        let place = self.place(number).ok_or(GONE)?;
        let mut state = place.state();
        self.check(to, &state)?;
        state.here = place.socket.peer(to)?;
        Ok(())
    }

    pub(crate) fn send(
        &self,
        number: u64,
        to: Option<SocketAddr>,
        bytes: &[u8],
    ) -> Result<(), i32> {
        let place = self.place(number).ok_or(GONE)?;
        let mut state = place.state();
        if state.sending {
            return Err(AGAIN);
        }
        self.check(to, &state)?;
        state.sending = !place.socket.send(&place, to, bytes)?;
        Ok(())
    }

    /// Takes the next datagram, and whose it is. [`AGAIN`] when none is there: the kernel is
    /// told of the next one then.
    pub(crate) fn receive(&self, number: u64, to: &mut [u8]) -> Result<(usize, SocketAddr), i32> {
        let place = self.place(number).ok_or(GONE)?;
        let mut state = place.state();
        if let Some(came) = place.socket.receive(to)? {
            if let Some(guard) = &self.guard {
                guard.heard(came.1, &mut state.heard);
            }
            return Ok(came);
        }
        if !state.watching && !state.over {
            place.socket.watch(&place)?;
            state.watching = true;
        }
        Err(AGAIN)
    }

    pub(crate) fn here(&self, number: u64) -> Option<SocketAddr> {
        Some(self.place(number)?.state().here)
    }

    pub(crate) fn state(&self, number: u64) -> u64 {
        match self.place(number) {
            None => ENDED | BROKEN,
            Some(place) if place.state().sending => MADE,
            Some(_) => MADE | SPACE,
        }
    }

    pub(crate) fn set(&self, number: u64, setting: Setting) {
        if let Some(place) = self.place(number) {
            place.socket.set(match (&self.guard, setting) {
                (Some(guard), Setting::Group(to)) => Setting::Group(guard.group(to)),
                (_, setting) => setting,
            });
        }
    }

    pub(crate) fn group(
        &self,
        number: u64,
        group: IpAddr,
        network: u32,
        join: bool,
    ) -> Result<(), i32> {
        self.place(number)
            .ok_or(GONE)?
            .socket
            .group(group, network, join)
    }

    pub(crate) fn close(&self, number: u64) {
        let place = self.places().remove(&number);
        if let Some(place) = place {
            place.end();
        }
    }
}

impl Drop for Datagrams {
    fn drop(&mut self) {
        let places = std::mem::take(&mut *self.places());
        for place in places.into_values() {
            place.end();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn fr49_a_socket_for_ipv6_reaches_ipv4_by_a_mapped_address() {
        let to = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 2), 53));
        let mapped = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 2).to_ipv6_mapped(), 53));
        assert_eq!(reaching(true, to), mapped);
        assert_eq!(reaching(false, to), to);
        let six = SocketAddr::from((Ipv6Addr::LOCALHOST, 53));
        assert_eq!(reaching(true, six), six);
    }

    #[test]
    fn fr49_a_port_given_away_is_chosen_anew_unless_it_is_wanted_alone() {
        let at = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 5353));
        let tried = Mutex::new(Vec::new());
        let have = |at: SocketAddr| {
            tried.lock().unwrap().push(at);
            if at.port() == 0 {
                Ok(())
            } else {
                Err(98)
            }
        };
        assert_eq!(take_address(at, Wanted::default(), have), Ok(()));
        assert_eq!(
            *tried.lock().unwrap(),
            [at, SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))]
        );
        tried.lock().unwrap().clear();
        let exact = Wanted {
            exact: true,
            ..Wanted::default()
        };
        assert_eq!(take_address(at, exact, have), Err(98));
        assert_eq!(*tried.lock().unwrap(), [at]);
    }
}
