//! Echo requests through an ICMP datagram socket of macOS, which the program's own guest process
//! made.
//!
//! macOS gives a program without privileges a socket for ICMP (`SOCK_DGRAM` with `IPPROTO_ICMP`
//! or `IPPROTO_ICMPV6`). As on Linux it can be handed to another process: the guest process makes
//! it ([`serve`]), and the kernel's process sends with its own descriptor of it and takes what
//! comes back ([`asker`]).
//!
//! Unlike Linux's ping socket, macOS's fills in nothing of a request of IPv4 and gives the socket
//! every message of ICMP that comes, with the header of IPv4 before it: replies to every
//! program's requests, and the errors that other computers told of, which carry the start of the
//! request they are about. So each socket's requests carry an identifier of its own, an IPv4
//! request carries its checksum, and what came is matched by both the identifier and the
//! request's number. Of IPv6, macOS computes the checksum and gives no header, and says the hops
//! an answer had left beside it. The loop says when something came: nothing waits or looks again
//! here.

use super::{Answer, Asker, Came, Request, What, GONE, OPTIONS};
use crate::links::host::{checked, Busy, Watch};
use crate::links::sockets::{self, number_of, Address};
use crate::poll;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// The kernel's error number for a request of the other kind of address (`EINVAL`).
const INVALID: i32 = 22;
/// How long an echo request's header is.
const HEADER: usize = 8;
/// How long a header of IPv6 is.
const IPV6_HEADER: usize = 40;
/// The most bytes a datagram of ICMP carries.
const LONGEST: usize = 65536;
/// macOS's number for the hops an answer of IPv6 had left (`<netinet6/in6.h>`).
const IPV6_HOPLIMIT: libc::c_int = 47;
/// macOS's number for the options of IPv4 a socket sends with (`<netinet/in.h>`).
const IP_OPTIONS: libc::c_int = 1;
/// The kinds of ICMP and ICMPv6 messages that tell of an error with a request.
const ERRORS_V4: [u8; 4] = [3, 4, 11, 12];
const ERRORS_V6: [u8; 4] = [1, 2, 3, 4];

/// The requests that wait for what comes back, by their numbers, with where each went. `None`
/// once the socket is closed.
type Waiting = Option<HashMap<u16, VecDeque<(Answer, SocketAddr)>>>;

struct Ping {
    busy: Busy,
    ipv6: bool,
    /// The identifier this socket's requests carry, which tells their answers from others'.
    identifier: u16,
    waiting: Mutex<Waiting>,
}

impl Ping {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The request numbered `sequence` that waited longest, with where it went.
    fn answered(&self, sequence: u16) -> Option<(Answer, SocketAddr)> {
        let mut waiting = self.waiting();
        let all = waiting.as_mut()?;
        let found = all.get_mut(&sequence)?.pop_front();
        if all.get(&sequence).is_some_and(VecDeque::is_empty) {
            all.remove(&sequence);
        }
        found
    }

    /// Takes everything that came.
    fn drain(&self, buffer: &mut [u8]) {
        loop {
            let got = self.busy.with(|socket| receive(socket, buffer));
            let Some(Some((length, from, hops))) = got else {
                break;
            };
            let read = match self.ipv6 {
                false => read_ipv4(&buffer[..length], self.identifier),
                true => read_ipv6(&buffer[..length], self.identifier, hops),
            };
            let Some((sequence, mut came)) = read else {
                continue;
            };
            if came.from.ip().is_unspecified() {
                let Some(from) = from else { continue };
                came.from = SocketAddr::new(from.ip(), 0);
            }
            if let Some((answer, to)) = self.answered(sequence) {
                answer.give(Some(Came { to, ..came }));
            }
        }
    }

    fn close(&self) {
        self.busy.close();
        // Dropped unanswered: nothing came, and their room is given back.
        let waiting = self.waiting().take();
        drop(waiting);
    }
}

/// Has the loop say when something came, as long as the socket is open.
fn listen(ping: &Arc<Ping>, watch: &Arc<Watch>) {
    let again = ping.clone();
    let watched = watch.clone();
    let _ = watch.when(
        false,
        Box::new(move |ready| {
            if ready {
                let mut buffer = vec![0; LONGEST];
                again.drain(&mut buffer);
                listen(&again, &watched);
            }
        }),
    );
}

/// What one call of `recvmsg` said: how many bytes, from whom, and the hops an answer of IPv6 had
/// left, when the host said.
fn receive(socket: RawFd, buffer: &mut [u8]) -> Option<(usize, Option<SocketAddr>, u8)> {
    // SAFETY: zeros are no address.
    let mut from: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut control = [0u64; 16];
    let mut io = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    // SAFETY: a zeroed msghdr is valid; the fields set below point at this frame's own room.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_name = std::ptr::from_mut(&mut from).cast();
    message.msg_namelen = size_of_val(&from) as libc::socklen_t;
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&control) as _;
    // SAFETY: the message's room lives for the call.
    let length =
        checked(unsafe { libc::recvmsg(socket, &mut message, libc::MSG_DONTWAIT) }).ok()?;
    let mut hops = 0;
    let room = control.as_ptr().cast::<u8>();
    let control_length = (message.msg_controllen as usize).min(size_of_val(&control));
    let header = size_of::<libc::cmsghdr>();
    let mut at = 0;
    while at + header <= control_length {
        // SAFETY: a header the host wrote inside the room; it may lie at any four bytes.
        let said = unsafe { room.add(at).cast::<libc::cmsghdr>().read_unaligned() };
        let whole = said.cmsg_len as usize;
        if whole < header || at + whole > control_length {
            break;
        }
        if (said.cmsg_level, said.cmsg_type) == (libc::IPPROTO_IPV6, IPV6_HOPLIMIT)
            && whole >= header + 4
        {
            // SAFETY: the word lies inside the room, as the header says.
            hops = unsafe { room.add(at + header).cast::<i32>().read_unaligned() } as u8;
        }
        at += whole.next_multiple_of(4);
    }
    Some((length.min(buffer.len()), sockets::address(&from), hops))
}

/// The identifier and the number of an echo request, at the start of `request`, if it is one of
/// kind `kind`.
fn echo(request: &[u8], kind: u8) -> Option<(u16, u16)> {
    if request.first() != Some(&kind) {
        return None;
    }
    let identifier = u16::from_be_bytes(request.get(4..6)?.try_into().ok()?);
    let sequence = u16::from_be_bytes(request.get(6..8)?.try_into().ok()?);
    Some((identifier, sequence))
}

/// What came over IPv4, with its header: an answer to a request with `identifier`, or an error
/// about one. The request's number and what came, without where the request went.
fn read_ipv4(packet: &[u8], identifier: u16) -> Option<(u16, Came)> {
    let length = usize::from(packet.first()? & 0xf) * 4;
    let hops = *packet.get(8)?;
    let from = IpAddr::V4(Ipv4Addr::from(
        <[u8; 4]>::try_from(packet.get(12..16)?).ok()?,
    ));
    let options = packet.get(20..length)?;
    let message = packet.get(length..)?;
    let (kind, code) = (*message.first()?, *message.get(1)?);
    let (sequence, what, bytes) = if kind == What::reply_kind(false) {
        let (theirs, sequence) = echo(message, kind)?;
        let bytes = message.get(HEADER..).unwrap_or_default().to_vec();
        (theirs == identifier).then_some((sequence, What::Reply, bytes))?
    } else if ERRORS_V4.contains(&kind) {
        // The request's own header of IPv4 and its start follow the error's header.
        let inner = message.get(HEADER..)?;
        let inner_length = usize::from(inner.first()? & 0xf) * 4;
        if *inner.get(9)? != libc::IPPROTO_ICMP as u8 {
            return None;
        }
        let (theirs, sequence) = echo(inner.get(inner_length..)?, 8)?;
        // The size that fits, which a "too long" says in the last half of its word.
        let info = match (kind, code) {
            (3, 4) => u32::from(u16::from_be_bytes(message.get(6..8)?.try_into().ok()?)),
            _ => 0,
        };
        let what = What::Error { kind, code, info };
        (theirs == identifier).then_some((sequence, what, Vec::new()))?
    } else {
        return None;
    };
    let from = SocketAddr::new(from, 0);
    Some((
        sequence,
        Came {
            from,
            to: from,
            sequence,
            hops,
            what,
            options: options[..options.len().min(OPTIONS)].to_vec(),
            bytes,
        },
    ))
}

/// What came over IPv6, without a header: an answer to a request with `identifier`, or an error
/// about one. Who sent it is the address `recvmsg` said, which the caller fills in.
fn read_ipv6(message: &[u8], identifier: u16, hops: u8) -> Option<(u16, Came)> {
    let (kind, code) = (*message.first()?, *message.get(1)?);
    let (sequence, what, bytes) = if kind == What::reply_kind(true) {
        let (theirs, sequence) = echo(message, kind)?;
        let bytes = message.get(HEADER..).unwrap_or_default().to_vec();
        (theirs == identifier).then_some((sequence, What::Reply, bytes))?
    } else if ERRORS_V6.contains(&kind) {
        let inner = message.get(HEADER..)?;
        if *inner.get(6)? != libc::IPPROTO_ICMPV6 as u8 {
            return None;
        }
        let (theirs, sequence) = echo(inner.get(IPV6_HEADER..)?, 128)?;
        let info = u32::from_be_bytes(message.get(4..8)?.try_into().ok()?);
        let what = What::Error { kind, code, info };
        (theirs == identifier).then_some((sequence, what, Vec::new()))?
    } else {
        return None;
    };
    let from = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0);
    Some((
        sequence,
        Came {
            from,
            to: from,
            sequence,
            hops,
            what,
            options: Vec::new(),
            bytes,
        },
    ))
}

/// The checksum of ICMP over `bytes`: the ones' complement of their ones' complement sum.
fn checksum(bytes: &[u8]) -> u16 {
    let mut sum: u32 = bytes
        .chunks(2)
        .map(|pair| u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)])))
        .sum();
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// The kernel's process's side of the echo requests sent with the ICMP socket `socket`, of IPv6
/// or of IPv4, which it takes over.
pub(super) fn asker(socket: usize, ipv6: bool) -> Result<Box<dyn Asker>, i32> {
    // SAFETY: the caller gives the socket away.
    let busy = unsafe { Busy::of(socket) }.map_err(number_of)?;
    let identifier = busy
        .with(|socket| {
            if ipv6 {
                let on: libc::c_int = 1;
                sockets::set(socket, libc::IPPROTO_IPV6, libc::IPV6_RECVHOPLIMIT, &on);
            }
            identifier_for(socket)
        })
        .ok_or(GONE)?;
    let watch = busy.watch();
    let ping = Arc::new(Ping {
        busy,
        ipv6,
        identifier,
        waiting: Mutex::new(Some(HashMap::new())),
    });
    listen(&ping, &watch);
    Ok(Box::new(Asking(ping)))
}

/// An identifier for the requests of `socket`, which no other socket of this process has while
/// both live: the process's own number and a count, as `ping` takes its process's number.
fn identifier_for(_socket: RawFd) -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let count = NEXT.fetch_add(1, Ordering::Relaxed);
    (std::process::id() as u16).wrapping_add(count.wrapping_mul(0x9e37))
}

/// The kernel's process's side of one ICMP socket.
struct Asking(Arc<Ping>);

impl Drop for Asking {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Has the socket send the next request as `request` says.
fn prepare(socket: RawFd, request: &Request) {
    let int = |value: u8| libc::c_int::from(value);
    // Hops of 0 are the socket's own.
    let hops = if request.hops == 0 {
        64
    } else {
        int(request.hops)
    };
    match request.to {
        SocketAddr::V4(_) => {
            sockets::set(socket, libc::IPPROTO_IP, libc::IP_TTL, &hops);
            sockets::set(socket, libc::IPPROTO_IP, libc::IP_TOS, &int(request.tos));
            let whole = libc::c_int::from(request.whole);
            sockets::set(socket, libc::IPPROTO_IP, libc::IP_DONTFRAG, &whole);
            let options = &request.options[..request.options_length.min(OPTIONS)];
            // SAFETY: the options are as long as is said.
            unsafe {
                libc::setsockopt(
                    socket,
                    libc::IPPROTO_IP,
                    IP_OPTIONS,
                    options.as_ptr().cast(),
                    options.len() as libc::socklen_t,
                )
            };
        }
        SocketAddr::V6(_) => {
            let hops = if request.hops == 0 { -1 } else { hops };
            sockets::set(socket, libc::IPPROTO_IPV6, libc::IPV6_UNICAST_HOPS, &hops);
            sockets::set(
                socket,
                libc::IPPROTO_IPV6,
                libc::IPV6_TCLASS,
                &int(request.tos),
            );
            let whole = libc::c_int::from(request.whole);
            sockets::set(socket, libc::IPPROTO_IPV6, libc::IPV6_DONTFRAG, &whole);
        }
    }
}

impl Asker for Asking {
    /// What the kernel's process keeps for a request while it waits: where its answer goes. The
    /// host keeps nothing of a request once it went.
    fn room(&self, _: usize) -> usize {
        size_of::<(Answer, SocketAddr)>()
    }

    fn ended(&self) -> bool {
        self.0.busy.with(|_| ()).is_none()
    }

    /// Sends the request, and returns once the host found a way for it, or did not.
    fn send(&self, request: &Request, bytes: &[u8], answer: Answer) -> Result<(), i32> {
        let ping = &self.0;
        if request.to.is_ipv6() != ping.ipv6 {
            return Err(INVALID);
        }
        let kind = if ping.ipv6 { 128 } else { 8 };
        let mut packet = Vec::with_capacity(HEADER + bytes.len());
        packet.extend_from_slice(&[kind, 0, 0, 0]);
        packet.extend_from_slice(&ping.identifier.to_be_bytes());
        packet.extend_from_slice(&request.sequence.to_be_bytes());
        packet.extend_from_slice(bytes);
        // The host computes the checksum of ICMPv6, and leaves that of ICMP to the program.
        if !ping.ipv6 {
            let sum = checksum(&packet);
            packet[2..4].copy_from_slice(&sum.to_be_bytes());
        }
        let to = SocketAddr::new(request.to.ip(), 0);
        let to = match (request.to, to) {
            (SocketAddr::V6(asked), SocketAddr::V6(mut to)) => {
                to.set_scope_id(asked.scope_id());
                SocketAddr::V6(to)
            }
            (_, to) => to,
        };
        // It waits before it goes, so an answer that comes at once finds it.
        ping.waiting()
            .as_mut()
            .ok_or(GONE)?
            .entry(request.sequence)
            .or_default()
            .push_back((answer, request.to));
        let address = Address::of(to);
        let sent = ping.busy.with(|socket| {
            prepare(socket, request);
            let (at, length) = address.at();
            // SAFETY: the packet and the address are read during the call.
            checked(unsafe {
                libc::sendto(
                    socket,
                    packet.as_ptr().cast(),
                    packet.len(),
                    poll::SEND,
                    at,
                    length,
                )
            })
        });
        let error = match sent {
            Some(Ok(_)) => return Ok(()),
            Some(Err(error)) => error,
            None => GONE,
        };
        // Nothing comes back for it, and its room is given back.
        let given_up = {
            let mut waiting = ping.waiting();
            let queue = waiting
                .as_mut()
                .and_then(|all| all.get_mut(&request.sequence));
            queue.and_then(VecDeque::pop_back)
        };
        // A request too long for this computer's own network: the host says so when it is sent,
        // where another computer tells it as an error that comes back. It comes back here as
        // that error, as the guest's program expects it.
        if error == poll::errno::EMSGSIZE && request.whole {
            if let Some((answer, to)) = given_up {
                let (kind, code) = if ping.ipv6 { (2, 0) } else { (3, 4) };
                let from = SocketAddr::new(
                    match to.ip() {
                        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                    },
                    0,
                );
                answer.give(Some(Came {
                    from,
                    to,
                    sequence: request.sequence,
                    hops: 0,
                    what: What::Error {
                        kind,
                        code,
                        info: mtu_toward(to.ip()),
                    },
                    options: Vec::new(),
                    bytes: Vec::new(),
                }));
                return Ok(());
            }
        }
        drop(given_up);
        Err(error)
    }

    fn close(&self) {
        self.0.close();
    }
}

/// The size that fits the network a request to `to` leaves by: the network's own, from the
/// host's list of networks. 0 when the host does not say.
fn mtu_toward(to: IpAddr) -> u32 {
    let Ok(networks) = crate::networks::host_now() else {
        return 0;
    };
    let fitting = networks
        .iter()
        .find(|network| network.address.is_ipv4() == to.is_ipv4());
    fitting.map_or(0, |network| network.mtu)
}

/// Makes an ICMP socket of this process's, for IPv6 or for IPv4, and returns it for the kernel's
/// process to take ([`asker`]). The caller closes it once the kernel's process has its own.
pub(super) fn serve(ipv6: bool) -> io::Result<usize> {
    let (family, protocol) = if ipv6 {
        (libc::AF_INET6, libc::IPPROTO_ICMPV6)
    } else {
        (libc::AF_INET, libc::IPPROTO_ICMP)
    };
    let socket = poll::socket(family, libc::SOCK_DGRAM, protocol, false)?;
    Ok(std::os::fd::IntoRawFd::into_raw_fd(socket) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr49_an_answer_of_a_macos_icmp_socket_reads_as_what_came_back() {
        let mut packet = vec![
            0x46, 0, 0, 0, 0, 0, 0, 0, 63, 1, 0, 0, 10, 0, 0, 2, 0, 0, 0, 0,
        ];
        packet.extend_from_slice(&[1, 2, 3, 4]);
        packet.extend_from_slice(&[0, 0, 0, 0, 0x12, 0x34, 0x02, 0x01]);
        packet.extend_from_slice(b"where");
        let (sequence, came) = read_ipv4(&packet, 0x1234).unwrap();
        assert_eq!(sequence, 0x0201);
        assert_eq!(came.what, What::Reply);
        assert_eq!(came.hops, 63);
        assert_eq!(came.options, [1, 2, 3, 4]);
        assert_eq!(came.bytes, b"where");
        assert_eq!(came.from, SocketAddr::from((Ipv4Addr::new(10, 0, 0, 2), 0)));
        // Another program's answer is not this socket's.
        assert!(read_ipv4(&packet, 0x4321).is_none());
    }

    #[test]
    fn fr49_an_error_about_a_request_reads_as_icmp_numbers_it() {
        let mut packet = vec![
            0x45, 0, 0, 0, 0, 0, 0, 0, 60, 1, 0, 0, 192, 0, 2, 1, 0, 0, 0, 0,
        ];
        packet.extend_from_slice(&[11, 0, 0, 0, 0, 0, 0, 0]);
        packet.extend_from_slice(&[
            0x45, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
        packet.extend_from_slice(&[8, 0, 0, 0, 0x12, 0x34, 0, 7]);
        let (sequence, came) = read_ipv4(&packet, 0x1234).unwrap();
        assert_eq!(sequence, 7);
        assert_eq!(
            came.what,
            What::Error {
                kind: 11,
                code: 0,
                info: 0
            }
        );
        assert_eq!(
            came.from,
            SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 0))
        );
    }

    #[test]
    fn fr49_a_request_carries_the_checksum_icmp_asks_for() {
        let packet = [8, 0, 0, 0, 0x12, 0x34, 0, 1, b'a', b'b'];
        let sum = checksum(&packet);
        let mut whole = packet;
        whole[2..4].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(checksum(&whole), 0);
    }
}
