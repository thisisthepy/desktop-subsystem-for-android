//! A connection over a socket of a host with POSIX calls (Linux, macOS), which a guest process
//! made.
//!
//! What the host says goes to the guest as the guest kernel numbers it (`poll::guest`): Linux
//! numbers its errors as the guest's kernel does, and macOS's are told as Linux numbers them.

use super::host::{checked, Busy, Watch, ABORTED};
use super::{Carrier, Link, Setting};
use crate::poll::{self, errno};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

/// How long a connection is quiet before the host asks whether the other side is there.
#[cfg(target_os = "linux")]
const KEEP_QUIET: libc::c_int = libc::TCP_KEEPIDLE;
#[cfg(target_os = "macos")]
const KEEP_QUIET: libc::c_int = libc::TCP_KEEPALIVE;

/// The kernel's error number for what the host has no word for (`EIO`).
const NO_WORD: i32 = 5;

pub(crate) fn number_of(error: io::Error) -> i32 {
    error.raw_os_error().map_or(NO_WORD, poll::guest)
}

pub(crate) fn last() -> i32 {
    number_of(io::Error::last_os_error())
}

/// An address as Linux's calls take it.
pub(crate) struct Address {
    place: libc::sockaddr_storage,
    length: libc::socklen_t,
}

impl Address {
    pub(crate) fn of(address: SocketAddr) -> Self {
        // SAFETY: zeros are no address, which this fills.
        let mut place: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        let length = match address {
            SocketAddr::V4(it) => {
                // SAFETY: zeros are no address, which this fills; a host whose addresses say their
                // own length (macOS) is told it.
                let mut v4: libc::sockaddr_in = unsafe { std::mem::zeroed() };
                #[cfg(target_os = "macos")]
                {
                    v4.sin_len = size_of::<libc::sockaddr_in>() as u8;
                }
                v4.sin_family = libc::AF_INET as libc::sa_family_t;
                v4.sin_port = it.port().to_be();
                v4.sin_addr = libc::in_addr {
                    s_addr: u32::from_ne_bytes(it.ip().octets()),
                };
                // SAFETY: the room holds any address.
                unsafe {
                    std::ptr::from_mut(&mut place)
                        .cast::<libc::sockaddr_in>()
                        .write(v4)
                };
                size_of::<libc::sockaddr_in>()
            }
            SocketAddr::V6(it) => {
                // SAFETY: as above.
                let mut v6: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
                #[cfg(target_os = "macos")]
                {
                    v6.sin6_len = size_of::<libc::sockaddr_in6>() as u8;
                }
                v6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
                v6.sin6_port = it.port().to_be();
                v6.sin6_addr = libc::in6_addr {
                    s6_addr: it.ip().octets(),
                };
                v6.sin6_scope_id = it.scope_id();
                // SAFETY: as above.
                unsafe {
                    std::ptr::from_mut(&mut place)
                        .cast::<libc::sockaddr_in6>()
                        .write(v6)
                };
                size_of::<libc::sockaddr_in6>()
            }
        };
        Self {
            place,
            length: length as libc::socklen_t,
        }
    }

    pub(crate) fn at(&self) -> (*const libc::sockaddr, libc::socklen_t) {
        (std::ptr::from_ref(&self.place).cast(), self.length)
    }
}

/// The address Linux wrote to `place`.
pub(crate) fn address(place: &libc::sockaddr_storage) -> Option<SocketAddr> {
    // SAFETY: Linux wrote an address of the family it says, and the room holds either.
    unsafe {
        match i32::from(place.ss_family) {
            libc::AF_INET => {
                let it = &*std::ptr::from_ref(place).cast::<libc::sockaddr_in>();
                let ip = Ipv4Addr::from(it.sin_addr.s_addr.to_ne_bytes());
                Some(SocketAddrV4::new(ip, u16::from_be(it.sin_port)).into())
            }
            libc::AF_INET6 => {
                let it = &*std::ptr::from_ref(place).cast::<libc::sockaddr_in6>();
                let ip = Ipv6Addr::from(it.sin6_addr.s6_addr);
                let port = u16::from_be(it.sin6_port);
                Some(SocketAddrV6::new(ip, port, 0, it.sin6_scope_id).into())
            }
            _ => None,
        }
    }
}

/// The address `ask` writes of `socket`.
fn asked(
    socket: RawFd,
    ask: unsafe extern "C" fn(
        libc::c_int,
        *mut libc::sockaddr,
        *mut libc::socklen_t,
    ) -> libc::c_int,
) -> Option<SocketAddr> {
    // SAFETY: zeros are no address.
    let mut place: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut length = size_of_val(&place) as libc::socklen_t;
    // SAFETY: room of the size given.
    if unsafe { ask(socket, std::ptr::from_mut(&mut place).cast(), &mut length) } != 0 {
        return None;
    }
    address(&place)
}

/// The socket's own address.
pub(crate) fn here(socket: RawFd) -> Option<SocketAddr> {
    asked(socket, libc::getsockname)
}

/// The address of the socket's other side.
fn peer(socket: RawFd) -> Option<SocketAddr> {
    asked(socket, libc::getpeername)
}

pub(crate) fn set<T>(socket: RawFd, level: i32, which: i32, value: &T) -> bool {
    // SAFETY: the value is as long as is said.
    unsafe {
        libc::setsockopt(
            socket,
            level,
            which,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as libc::socklen_t,
        ) == 0
    }
}

/// Has `socket` have the address `at`.
pub(crate) fn have(socket: RawFd, at: SocketAddr) -> Result<(), i32> {
    let address = Address::of(at);
    let (at, length) = address.at();
    // SAFETY: an address as long as is said.
    match unsafe { libc::bind(socket, at, length) } {
        0 => Ok(()),
        _ => Err(last()),
    }
}

/// Linux's number for an error a socket has, and clears it.
fn pending_error(socket: RawFd) -> i32 {
    let mut error: libc::c_int = 0;
    let mut length = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: room of the size given.
    let asked = unsafe {
        libc::getsockopt(
            socket,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            std::ptr::from_mut(&mut error).cast(),
            &mut length,
        )
    };
    if asked == 0 {
        poll::guest(error)
    } else {
        last()
    }
}

struct Stream(Busy);

/// Has `link` hear when something came, which Linux keeps until it is taken.
fn stir_when(watch: &Arc<Watch>, link: Arc<Link>) -> io::Result<()> {
    watch.when(
        false,
        Box::new(move |ready| match ready {
            true => link.stirred(),
            false => link.failed(true, ABORTED),
        }),
    )
}

fn write_when(watch: &Arc<Watch>, link: Arc<Link>, from: usize, length: usize) -> io::Result<()> {
    let again = watch.clone();
    watch.when(
        true,
        Box::new(move |ready| {
            let put = ready
                .then(|| again.with(|fd| super::host::put(fd, from as *const u8, length)))
                .flatten();
            match put {
                Some(Ok(count)) => link.went(count),
                Some(Err(errno::EAGAIN | errno::EINTR)) => {
                    if let Err(error) = write_when(&again, link.clone(), from, length) {
                        link.failed(false, number_of(error));
                    }
                }
                Some(Err(error)) => link.failed(false, error),
                None => link.failed(false, ABORTED),
            }
        }),
    )
}

impl Carrier for Stream {
    /// Linux keeps what comes until it is asked for, and this is told of it without a place for
    /// it.
    fn read(&self, link: &Arc<Link>, _: *mut u8, _: usize) -> Result<(), i32> {
        stir_when(&self.0.watch(), link.clone()).map_err(number_of)
    }

    fn watches(&self) -> bool {
        true
    }

    fn take(&self, to: *mut u8, room: usize) -> Result<Option<usize>, i32> {
        let taken = self.0.with(|socket| {
            // SAFETY: the memory is the link's, as large as is said.
            checked(unsafe { libc::recv(socket, to.cast(), room, libc::MSG_DONTWAIT) })
        });
        match taken.ok_or(0)? {
            Ok(count) => Ok(Some(count)),
            Err(errno::EAGAIN | errno::EINTR) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn write(&self, link: &Arc<Link>, from: *const u8, length: usize) -> Result<(), i32> {
        write_when(&self.0.watch(), link.clone(), from as usize, length).map_err(number_of)
    }

    fn cancel(&self) {
        self.0.cancel();
    }

    fn one_way(&self) -> bool {
        true
    }

    fn finish(&self) {
        self.0.with(|socket| {
            // SAFETY: the socket is open.
            unsafe { libc::shutdown(socket, libc::SHUT_WR) }
        });
    }

    fn set(&self, setting: Setting) {
        self.0.with(|socket| {
            let int = |on: bool| libc::c_int::from(on);
            match setting {
                Setting::NoDelay(on) => {
                    set(socket, libc::IPPROTO_TCP, libc::TCP_NODELAY, &int(on));
                }
                Setting::Reset => {
                    let at_once = libc::linger {
                        l_onoff: 1,
                        l_linger: 0,
                    };
                    set(socket, libc::SOL_SOCKET, libc::SO_LINGER, &at_once);
                }
                Setting::Whole(_) | Setting::Broadcast(_) | Setting::Group(_) => {}
                Setting::KeepAlive(asks) => {
                    if let Some(asks) = asks {
                        let tcp = libc::IPPROTO_TCP;
                        set(socket, tcp, KEEP_QUIET, &(asks.quiet as libc::c_int));
                        set(
                            socket,
                            tcp,
                            libc::TCP_KEEPINTVL,
                            &(asks.again as libc::c_int),
                        );
                        set(
                            socket,
                            tcp,
                            libc::TCP_KEEPCNT,
                            &(asks.questions as libc::c_int),
                        );
                    }
                    let on = int(asks.is_some());
                    set(socket, libc::SOL_SOCKET, libc::SO_KEEPALIVE, &on);
                }
            }
        });
    }

    fn close(&self) {
        self.0.close();
    }
}

/// Has `link` be the connection that `socket` is already, and returns whose it is.
pub(super) fn accepted(link: &Arc<Link>, socket: usize) -> Result<SocketAddr, i32> {
    // SAFETY: the caller gives the socket away.
    let busy = unsafe { Busy::of(socket) }.map_err(number_of)?;
    let (whose, mine) = busy
        .with(|socket| (peer(socket), here(socket)))
        .ok_or(NO_WORD)?;
    let whose = whose.ok_or_else(last)?;
    let _ = link.carrier.set(Box::new(Stream(busy)));
    link.reached(mine);
    Ok(whose)
}

/// The other side answered, or did not.
fn reached_when(watch: &Arc<Watch>, link: Arc<Link>) -> io::Result<()> {
    let again = watch.clone();
    watch.when(
        true,
        Box::new(move |ready| {
            let answered = ready
                .then(|| again.with(|socket| (pending_error(socket), here(socket))))
                .flatten();
            match answered {
                Some((0, here)) => link.reached(here),
                Some((error, _)) => link.unreached(error),
                None => link.unreached(ABORTED),
            }
        }),
    )
}

/// Closes `socket`, which the caller gives away and nothing is done with.
pub(super) fn close(socket: usize) {
    // SAFETY: the caller gives the socket away.
    drop(unsafe { OwnedFd::from_raw_fd(socket as RawFd) });
}

/// Has `link` be the connection to `to`.
pub(super) fn connect(
    link: &Arc<Link>,
    socket: usize,
    from: Option<SocketAddr>,
    to: SocketAddr,
) -> Result<(), i32> {
    // SAFETY: the caller gives the socket away.
    let busy = unsafe { Busy::of(socket) }.map_err(number_of)?;
    let begun = busy
        .with(|socket| {
            if let Some(from) = from {
                have(socket, from)?;
            }
            let to = Address::of(to);
            let (at, length) = to.at();
            // SAFETY: an address as long as is said. The socket does not wait in calls.
            match unsafe { libc::connect(socket, at, length) } {
                0 => Ok(()),
                _ => match last() {
                    errno::EINPROGRESS => Ok(()),
                    error => Err(error),
                },
            }
        })
        .ok_or(NO_WORD)?;
    begun?;
    // To wait for the answer counts as writing: the socket is not closed meanwhile.
    link.state().writing = true;
    let watch = busy.watch();
    let _ = link.carrier.set(Box::new(Stream(busy)));
    // Linux says the socket can be written once the other side answered, or did not.
    reached_when(&watch, link.clone()).map_err(number_of)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr49_an_address_crosses_to_linux_and_back_as_it_was() {
        let addresses: [SocketAddr; 3] = [
            "10.0.0.2:443".parse().unwrap(),
            "[2001:db8::7]:53".parse().unwrap(),
            SocketAddrV6::new("fe80::1".parse().unwrap(), 9, 0, 3).into(),
        ];
        for it in addresses {
            assert_eq!(address(&Address::of(it).place), Some(it));
        }
    }
}
