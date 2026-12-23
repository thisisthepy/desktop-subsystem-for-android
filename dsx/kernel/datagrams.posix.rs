//! A socket for datagrams of a host with POSIX calls (Linux, macOS), which a guest process made.

use super::{reaching, take_address, Place, Setting, Wanted, ROOM};
use crate::links::host::{checked, Busy, Watch};
use crate::links::sockets::{self, last, number_of, Address};
use crate::links::Group;
use crate::poll::{self, errno};
use std::net::{IpAddr, SocketAddr};
use std::os::fd::RawFd;
use std::sync::Arc;

/// Has an IPv4 datagram go whole or not at all, or in pieces: Linux's `IP_MTU_DISCOVER` with its
/// `IP_PMTUDISC_*`, and macOS's `IP_DONTFRAG`, on or off.
/// Joining and leaving an IPv6 group, as each host names them.
#[cfg(target_os = "linux")]
const IPV6_JOIN: libc::c_int = libc::IPV6_ADD_MEMBERSHIP;
#[cfg(target_os = "linux")]
const IPV6_LEAVE: libc::c_int = libc::IPV6_DROP_MEMBERSHIP;
#[cfg(target_os = "macos")]
const IPV6_JOIN: libc::c_int = libc::IPV6_JOIN_GROUP;
#[cfg(target_os = "macos")]
const IPV6_LEAVE: libc::c_int = libc::IPV6_LEAVE_GROUP;

#[cfg(target_os = "linux")]
fn whole_ipv4(socket: RawFd, whole: bool) {
    let how: libc::c_int = if whole { 2 } else { 0 };
    sockets::set(socket, libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, &how);
}

#[cfg(target_os = "macos")]
fn whole_ipv4(socket: RawFd, whole: bool) {
    let whole = libc::c_int::from(whole);
    sockets::set(socket, libc::IPPROTO_IP, libc::IP_DONTFRAG, &whole);
}

pub(super) struct Socket {
    busy: Busy,
    ipv6: bool,
}

fn ipv4(octets: [u8; 4]) -> libc::in_addr {
    libc::in_addr {
        s_addr: u32::from_ne_bytes(octets),
    }
}

impl Socket {
    pub(super) fn new(
        socket: usize,
        at: SocketAddr,
        wanted: Wanted,
    ) -> Result<(Self, SocketAddr), i32> {
        let ipv6 = at.is_ipv6();
        // SAFETY: the caller gives the socket away.
        let busy = unsafe { Busy::of(socket) }.map_err(number_of)?;
        let here = busy
            .with(|socket| {
                if ipv6 {
                    let alone = libc::c_int::from(wanted.ipv6_alone);
                    sockets::set(socket, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, &alone);
                }
                sockets::set(
                    socket,
                    libc::SOL_SOCKET,
                    libc::SO_RCVBUF,
                    &(ROOM as libc::c_int),
                );
                if wanted.shared {
                    let on: libc::c_int = 1;
                    sockets::set(socket, libc::SOL_SOCKET, libc::SO_REUSEADDR, &on);
                }
                take_address(at, wanted, |at| sockets::have(socket, at))?;
                sockets::here(socket).ok_or_else(last)
            })
            .ok_or(super::GONE)??;
        Ok((Self { busy, ipv6 }, here))
    }

    /// Calls `what` with the socket while it is open, and says why not when it is not.
    fn with<T>(&self, what: impl FnOnce(RawFd) -> Result<T, i32>) -> Result<T, i32> {
        self.busy.with(what).ok_or(super::GONE)?
    }

    /// The one other side the socket is for, or none again. This side's address then.
    pub(super) fn peer(&self, to: Option<SocketAddr>) -> Result<SocketAddr, i32> {
        self.with(|socket| {
            let made = match to {
                Some(to) => {
                    let address = Address::of(reaching(self.ipv6, to));
                    let (at, length) = address.at();
                    // SAFETY: an address as long as is said.
                    unsafe { libc::connect(socket, at, length) }
                }
                None => {
                    // An address of no family takes the other side away.
                    // SAFETY: zeros are an address of no family, `AF_UNSPEC`.
                    let nobody: libc::sockaddr = unsafe { std::mem::zeroed() };
                    let length = size_of::<libc::sockaddr>() as libc::socklen_t;
                    // SAFETY: as above.
                    unsafe { libc::connect(socket, &nobody, length) }
                }
            };
            if made != 0 && to.is_some() {
                return Err(last());
            }
            sockets::here(socket).ok_or_else(last)
        })
    }

    /// Whether it went at once. If not, [`Place::went`] is called once it has.
    pub(super) fn send(
        &self,
        place: &Arc<Place>,
        to: Option<SocketAddr>,
        bytes: &[u8],
    ) -> Result<bool, i32> {
        let to = to.map(|to| Address::of(reaching(self.ipv6, to)));
        match self.with(|socket| send_to(socket, bytes, to.as_ref())) {
            Ok(()) => Ok(true),
            Err(errno::EAGAIN) => {
                let late = Late {
                    place: place.clone(),
                    bytes: bytes.to_vec(),
                    to,
                };
                late.when(&self.busy.watch()).map_err(number_of)?;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn receive(&self, to: &mut [u8]) -> Result<Option<(usize, SocketAddr)>, i32> {
        self.with(|socket| {
            // SAFETY: zeros are no address.
            let mut from: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
            let mut length = size_of_val(&from) as libc::socklen_t;
            // SAFETY: both are as large as is said.
            let count = checked(unsafe {
                libc::recvfrom(
                    socket,
                    to.as_mut_ptr().cast(),
                    to.len(),
                    libc::MSG_DONTWAIT,
                    std::ptr::from_mut(&mut from).cast(),
                    &mut length,
                )
            });
            match count {
                Ok(count) => {
                    let from = sockets::address(&from).ok_or(super::GONE)?;
                    Ok(Some((count, from)))
                }
                Err(errno::EAGAIN | errno::EINTR) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    /// Has [`Place::stirred`] called once something is there, which stays there.
    pub(super) fn watch(&self, place: &Arc<Place>) -> Result<(), i32> {
        let place = place.clone();
        self.busy
            .when(false, Box::new(move |_| place.stirred()))
            .map_err(number_of)
    }

    pub(super) fn set(&self, setting: Setting) {
        self.busy.with(|socket| match setting {
            Setting::Whole(whole) => {
                whole_ipv4(socket, whole);
                if self.ipv6 {
                    let whole = libc::c_int::from(whole);
                    sockets::set(socket, libc::IPPROTO_IPV6, libc::IPV6_DONTFRAG, &whole);
                }
            }
            Setting::Broadcast(may) => {
                let may = libc::c_int::from(may);
                sockets::set(socket, libc::SOL_SOCKET, libc::SO_BROADCAST, &may);
            }
            Setting::Group(to) => send_to_groups(socket, to),
            Setting::NoDelay(_) | Setting::KeepAlive(_) | Setting::Reset => {}
        });
    }

    pub(super) fn group(&self, group: IpAddr, network: u32, join: bool) -> Result<(), i32> {
        self.with(|socket| {
            let done = match group {
                IpAddr::V4(group) => {
                    let about = libc::ip_mreqn {
                        imr_multiaddr: ipv4(group.octets()),
                        imr_address: ipv4([0; 4]),
                        imr_ifindex: network as libc::c_int,
                    };
                    let which = if join {
                        libc::IP_ADD_MEMBERSHIP
                    } else {
                        libc::IP_DROP_MEMBERSHIP
                    };
                    sockets::set(socket, libc::IPPROTO_IP, which, &about)
                }
                IpAddr::V6(group) => {
                    let about = libc::ipv6_mreq {
                        ipv6mr_multiaddr: libc::in6_addr {
                            s6_addr: group.octets(),
                        },
                        ipv6mr_interface: network as _,
                    };
                    let which = if join { IPV6_JOIN } else { IPV6_LEAVE };
                    sockets::set(socket, libc::IPPROTO_IPV6, which, &about)
                }
            };
            if done {
                Ok(())
            } else {
                Err(last())
            }
        })
    }

    /// The port is free from here on.
    pub(super) fn abandon(&self) {
        self.busy.abandon();
    }

    pub(super) fn close(&self) {
        self.busy.close();
    }
}

fn send_to(socket: RawFd, bytes: &[u8], to: Option<&Address>) -> Result<(), i32> {
    let (at, length) = to.map_or((std::ptr::null(), 0), Address::at);
    // SAFETY: the bytes and the address are read during the call.
    let sent = unsafe {
        libc::sendto(
            socket,
            bytes.as_ptr().cast(),
            bytes.len(),
            poll::SEND,
            at,
            length,
        )
    };
    checked(sent).map(drop)
}

fn send_to_groups(socket: RawFd, to: Group) {
    let (hops, here) = (libc::c_int::from(to.hops), libc::c_int::from(to.here));
    if to.ipv6 {
        let network = to.network as libc::c_int;
        sockets::set(
            socket,
            libc::IPPROTO_IPV6,
            libc::IPV6_MULTICAST_IF,
            &network,
        );
        sockets::set(socket, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_HOPS, &hops);
        sockets::set(socket, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_LOOP, &here);
    } else {
        let network = libc::ip_mreqn {
            imr_multiaddr: ipv4([0; 4]),
            imr_address: ipv4([0; 4]),
            imr_ifindex: to.network as libc::c_int,
        };
        sockets::set(socket, libc::IPPROTO_IP, libc::IP_MULTICAST_IF, &network);
        sockets::set(socket, libc::IPPROTO_IP, libc::IP_MULTICAST_TTL, &hops);
        sockets::set(socket, libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP, &here);
    }
}

/// A datagram the host had no room for when it was sent. It goes once the socket has room.
struct Late {
    place: Arc<Place>,
    bytes: Vec<u8>,
    to: Option<Address>,
}

impl Late {
    fn when(self, watch: &Arc<Watch>) -> std::io::Result<()> {
        let again = watch.clone();
        watch.when(
            true,
            Box::new(move |ready| {
                let sent = ready
                    .then(|| again.with(|socket| send_to(socket, &self.bytes, self.to.as_ref())))
                    .flatten();
                if let Some(Err(errno::EAGAIN | errno::EINTR)) = sent {
                    let place = self.place.clone();
                    if self.when(&again).is_ok() {
                        return;
                    }
                    return place.went();
                }
                // Gone, or what the host said of it: the guest's program hears of its socket's
                // errors as the host keeps them, with the next datagram it takes.
                self.place.went();
            }),
        )
    }
}
