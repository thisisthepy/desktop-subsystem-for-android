//! A connection over a socket of Windows, which a guest process made.

use super::host::Busy;
use super::{Carrier, Link, Setting};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::{Arc, OnceLock};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{self as win32, HANDLE};
use windows_sys::Win32::Networking::WinSock::{
    self as winsock, bind, closesocket, getpeername, getsockname, ioctlsocket, recv, setsockopt,
    shutdown, WSAGetLastError, WSAIoctl, WSARecv, WSAStartup, AF_INET, AF_INET6, FIONBIO, IN6_ADDR,
    IN6_ADDR_0, IN_ADDR, IN_ADDR_0, IPPROTO_TCP, LINGER, LPFN_CONNECTEX, SD_SEND,
    SIO_GET_EXTENSION_FUNCTION_POINTER, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_IN6_0,
    SOCKADDR_STORAGE, SOCKET, SOCKET_ERROR, SOL_SOCKET, SO_KEEPALIVE, SO_LINGER,
    SO_UPDATE_CONNECT_CONTEXT, TCP_KEEPCNT, TCP_KEEPIDLE, TCP_KEEPINTVL, TCP_NODELAY, WSABUF,
    WSADATA, WSAEACCES, WSAID_CONNECTEX,
};

/// The version of the host's sockets this asks for: 2.2.
const VERSION: u16 = 0x0202;

/// The kernel's error number for what the host says went wrong. The host says the same in two
/// ways: a call of its sockets in their own numbers, and something under way in the system's.
pub(crate) fn error_number(error: u32) -> i32 {
    match error {
        win32::ERROR_CONNECTION_REFUSED => 111,
        win32::ERROR_SEM_TIMEOUT | win32::WAIT_TIMEOUT => 110,
        win32::ERROR_HOST_UNREACHABLE | win32::ERROR_PORT_UNREACHABLE => 113,
        win32::ERROR_NETWORK_UNREACHABLE => 101,
        win32::ERROR_NETNAME_DELETED | win32::ERROR_CONNECTION_ABORTED => 104,
        win32::ERROR_ACCESS_DENIED => 13,
        win32::ERROR_OPERATION_ABORTED => 103,
        error => match error as i32 {
            winsock::WSAECONNREFUSED => 111,
            winsock::WSAETIMEDOUT => 110,
            winsock::WSAEHOSTUNREACH => 113,
            winsock::WSAENETUNREACH => 101,
            winsock::WSAENETDOWN => 100,
            winsock::WSAECONNRESET | winsock::WSAENETRESET => 104,
            winsock::WSAECONNABORTED => 103,
            winsock::WSAEACCES => 13,
            winsock::WSAEADDRINUSE => 98,
            winsock::WSAEADDRNOTAVAIL => 99,
            winsock::WSAEAFNOSUPPORT => 97,
            winsock::WSAENOBUFS => 105,
            winsock::WSAEMSGSIZE => 90,
            winsock::WSAEINVAL => 22,
            // EIO: the host has a reason that the guest has no word for.
            _ => 5,
        },
    }
}

pub(crate) fn number_of(error: io::Error) -> i32 {
    error_number(error.raw_os_error().unwrap_or(0) as u32)
}

pub(crate) fn last() -> i32 {
    number_of(io::Error::last_os_error())
}

pub(crate) fn last_error() -> i32 {
    // SAFETY: the call only answers.
    unsafe { WSAGetLastError() }
}

/// Has the host ready for calls about sockets.
pub(crate) fn ready() {
    static STARTED: OnceLock<i32> = OnceLock::new();
    // SAFETY: zeros are a fresh one, which the call writes.
    STARTED.get_or_init(|| unsafe {
        let mut about: WSADATA = std::mem::zeroed();
        WSAStartup(VERSION, &mut about)
    });
}

/// An address as the host's calls take it.
pub(crate) enum Address {
    V4(SOCKADDR_IN),
    V6(SOCKADDR_IN6),
}

impl Address {
    pub(crate) fn of(address: SocketAddr) -> Self {
        match address {
            SocketAddr::V4(it) => Self::V4(SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: it.port().to_be(),
                sin_addr: IN_ADDR {
                    S_un: IN_ADDR_0 {
                        S_addr: u32::from_ne_bytes(it.ip().octets()),
                    },
                },
                sin_zero: [0; 8],
            }),
            SocketAddr::V6(it) => Self::V6(SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: it.port().to_be(),
                sin6_flowinfo: 0,
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 {
                        Byte: it.ip().octets(),
                    },
                },
                Anonymous: SOCKADDR_IN6_0 {
                    sin6_scope_id: it.scope_id(),
                },
            }),
        }
    }

    pub(crate) fn at(&self) -> (*const SOCKADDR, i32) {
        match self {
            Self::V4(it) => (std::ptr::from_ref(it).cast(), size_of_val(it) as i32),
            Self::V6(it) => (std::ptr::from_ref(it).cast(), size_of_val(it) as i32),
        }
    }
}

/// The socket's own address.
pub(crate) fn here(socket: SOCKET) -> Option<SocketAddr> {
    // SAFETY: zeros are no address.
    let mut place: SOCKADDR_STORAGE = unsafe { std::mem::zeroed() };
    let mut length = size_of_val(&place) as i32;
    // SAFETY: room of the size given.
    if unsafe { getsockname(socket, (&raw mut place).cast(), &mut length) } != 0 {
        return None;
    }
    address(&place)
}

/// The address the host wrote to `place`.
pub(crate) fn address(place: &SOCKADDR_STORAGE) -> Option<SocketAddr> {
    // SAFETY: the host wrote an address of the family it says, and the room holds either.
    unsafe {
        match place.ss_family {
            AF_INET => {
                let it = &*(std::ptr::from_ref(place)).cast::<SOCKADDR_IN>();
                let ip = Ipv4Addr::from(it.sin_addr.S_un.S_addr.to_ne_bytes());
                Some(SocketAddrV4::new(ip, u16::from_be(it.sin_port)).into())
            }
            AF_INET6 => {
                let it = &*(std::ptr::from_ref(place)).cast::<SOCKADDR_IN6>();
                let ip = Ipv6Addr::from(it.sin6_addr.u.Byte);
                let scope = it.Anonymous.sin6_scope_id;
                Some(SocketAddrV6::new(ip, u16::from_be(it.sin6_port), 0, scope).into())
            }
            _ => None,
        }
    }
}

pub(crate) fn set<T>(socket: SOCKET, level: i32, which: i32, value: &T) -> bool {
    // SAFETY: the value is as long as is said.
    unsafe {
        setsockopt(
            socket,
            level,
            which,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as i32,
        ) == 0
    }
}

/// The host's call that begins a connection without waiting for it, which has to be asked for.
/// It is the same for every socket of the host's own.
fn connect_ex(socket: SOCKET) -> Option<LPFN_CONNECTEX> {
    static FOUND: OnceLock<LPFN_CONNECTEX> = OnceLock::new();
    if let Some(found) = FOUND.get() {
        return Some(*found);
    }
    let which: GUID = WSAID_CONNECTEX;
    let mut found: LPFN_CONNECTEX = None;
    let mut length = 0;
    // SAFETY: the host writes one address of a function to room for one.
    let error = unsafe {
        WSAIoctl(
            socket,
            SIO_GET_EXTENSION_FUNCTION_POINTER,
            (&raw const which).cast(),
            size_of::<GUID>() as u32,
            (&raw mut found).cast(),
            size_of::<LPFN_CONNECTEX>() as u32,
            &mut length,
            std::ptr::null_mut(),
            None,
        )
    };
    (error == 0 && found.is_some()).then(|| *FOUND.get_or_init(|| found))
}

pub(crate) unsafe fn close_socket(socket: HANDLE) {
    // SAFETY: the caller's contract.
    unsafe { closesocket(socket as SOCKET) };
}

struct Stream(Arc<Busy>);

impl Stream {
    /// Calls `what` with the socket, while it is open.
    fn with(&self, what: impl FnOnce(SOCKET)) {
        if let Some(socket) = self.0.handle() {
            what(socket as SOCKET);
        }
    }
}

fn stirred(link: &Arc<Link>, result: u32, _: usize) {
    match result {
        0 => link.stirred(),
        error => link.failed(true, error_number(error)),
    }
}

fn went(link: &Arc<Link>, result: u32, count: usize) {
    match result {
        0 => link.went(count),
        error => link.failed(false, error_number(error)),
    }
}

/// The other side answered, or did not.
fn reached(link: &Arc<Link>, result: u32, _: usize) {
    if result != 0 {
        return link.unreached(error_number(result));
    }
    let Some(socket) = link.carrier.get().and_then(|carrier| carrier.socket()) else {
        return link.unreached(error_number(win32::ERROR_OPERATION_ABORTED));
    };
    // Without it the host does not know the socket as one that is connected.
    // SAFETY: the call takes no value.
    unsafe {
        setsockopt(
            socket,
            SOL_SOCKET,
            SO_UPDATE_CONNECT_CONTEXT,
            std::ptr::null(),
            0,
        )
    };
    link.reached(here(socket));
}

impl Carrier for Stream {
    /// The host keeps what comes until it is asked for, and this is told of it without a place
    /// for it.
    fn read(&self, link: &Arc<Link>, _: *mut u8, _: usize) -> Result<(), i32> {
        self.0
            .start(link, stirred, |socket, under| {
                let nowhere = WSABUF {
                    len: 0,
                    buf: std::ptr::null_mut(),
                };
                let mut flags = 0;
                // SAFETY: the list is read during the call, and what is under way is the pool's.
                let error = unsafe {
                    WSARecv(
                        socket as SOCKET,
                        &nowhere,
                        1,
                        std::ptr::null_mut(),
                        &mut flags,
                        under,
                        None,
                    )
                };
                i32::from(error == 0)
            })
            .map_err(number_of)
    }

    fn watches(&self) -> bool {
        true
    }

    fn take(&self, to: *mut u8, room: usize) -> Result<Option<usize>, i32> {
        let socket = self.0.handle().ok_or(0)? as SOCKET;
        // SAFETY: the memory is the link's, as large as is said.
        match unsafe { recv(socket, to, room as i32, 0) } {
            SOCKET_ERROR => match last_error() {
                winsock::WSAEWOULDBLOCK => Ok(None),
                error => Err(error_number(error as u32)),
            },
            count => Ok(Some(count as usize)),
        }
    }

    fn write(&self, link: &Arc<Link>, from: *const u8, length: usize) -> Result<(), i32> {
        self.0.write(link, went, from, length).map_err(number_of)
    }

    fn cancel(&self) {
        self.0.cancel();
    }

    fn one_way(&self) -> bool {
        true
    }

    fn finish(&self) {
        // SAFETY: the socket is open.
        self.with(|socket| unsafe {
            shutdown(socket, SD_SEND);
        });
    }

    fn set(&self, setting: Setting) {
        self.with(|socket| {
            match setting {
                Setting::NoDelay(on) => {
                    set(socket, IPPROTO_TCP, TCP_NODELAY, &u32::from(on));
                }
                Setting::Reset => {
                    let at_once = LINGER {
                        l_onoff: 1,
                        l_linger: 0,
                    };
                    set(socket, SOL_SOCKET, SO_LINGER, &at_once);
                }
                Setting::Whole(_) | Setting::Broadcast(_) | Setting::Group(_) => {}
                Setting::KeepAlive(asks) => {
                    if let Some(asks) = asks {
                        set(socket, IPPROTO_TCP, TCP_KEEPIDLE, &asks.quiet);
                        set(socket, IPPROTO_TCP, TCP_KEEPINTVL, &asks.again);
                        set(socket, IPPROTO_TCP, TCP_KEEPCNT, &asks.questions);
                    }
                    set(socket, SOL_SOCKET, SO_KEEPALIVE, &u32::from(asks.is_some()));
                }
            };
        });
    }

    fn socket(&self) -> Option<usize> {
        self.0.handle().map(|socket| socket as usize)
    }

    fn close(&self) {
        self.0.close();
    }
}

/// The kernel's error number for an address another has (`EADDRINUSE`).
const IN_USE: i32 = 98;

/// Has `socket` have the address `at`.
pub(crate) fn have(socket: usize, at: SocketAddr) -> Result<(), i32> {
    let address = Address::of(at);
    let (at, length) = address.at();
    // SAFETY: an address as long as is said.
    if unsafe { bind(socket, at, length) } == 0 {
        return Ok(());
    }
    // The host says the second of a port it keeps for itself, and of one that another has and
    // does not share. The kernel means a right of the program's by that, which it looked at.
    match last_error() {
        WSAEACCES => Err(IN_USE),
        error => Err(error_number(error as u32)),
    }
}

/// Has `link` be the connection that `socket` is already, and returns whose it is.
pub(super) fn accepted(link: &Arc<Link>, socket: usize) -> Result<SocketAddr, i32> {
    // SAFETY: the caller gives the socket away.
    let busy = unsafe { Busy::new(socket as HANDLE, close_socket) };
    let busy = busy.map_err(number_of)?;
    let mut at_once = 1;
    // SAFETY: a word of this function's.
    if unsafe { ioctlsocket(socket, FIONBIO, &mut at_once) } != 0 {
        return Err(last());
    }
    // SAFETY: zeros are no address.
    let mut place: SOCKADDR_STORAGE = unsafe { std::mem::zeroed() };
    let mut length = size_of_val(&place) as i32;
    // SAFETY: room of the size given.
    if unsafe { getpeername(socket, (&raw mut place).cast(), &mut length) } != 0 {
        return Err(last());
    }
    let peer = address(&place).ok_or(0)?;
    let _ = link.carrier.set(Box::new(Stream(Arc::new(busy))));
    link.reached(here(socket));
    Ok(peer)
}

/// Closes `socket`, which the caller gives away and nothing is done with.
pub(super) fn close(socket: usize) {
    // SAFETY: the caller gives the socket away.
    unsafe { close_socket(socket as HANDLE) };
}

/// Has `link` be the connection to `to`.
pub(super) fn connect(
    link: &Arc<Link>,
    socket: usize,
    from: Option<SocketAddr>,
    to: SocketAddr,
) -> Result<(), i32> {
    ready();
    // SAFETY: the caller gives the socket away.
    let busy = unsafe { Busy::new(socket as HANDLE, close_socket) };
    let busy = busy.map_err(number_of)?;
    // The host's call wants a socket that has an address already.
    let anywhere = || match to {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    };
    let from = Address::of(from.unwrap_or_else(anywhere));
    let (at, length) = from.at();
    // SAFETY: an address as long as is said.
    if unsafe { bind(socket, at, length) } != 0 {
        return Err(last());
    }
    let mut at_once = 1;
    // SAFETY: a word of this function's. What is under way on the socket is not changed by it.
    if unsafe { ioctlsocket(socket, FIONBIO, &mut at_once) } != 0 {
        return Err(last());
    }
    let begin = connect_ex(socket).flatten().ok_or_else(last)?;
    let to = Address::of(to);
    let (at, length) = to.at();
    // To wait for the answer counts as writing: the socket is not closed meanwhile.
    link.state().writing = true;
    let busy = Arc::new(busy);
    let _ = link.carrier.set(Box::new(Stream(busy.clone())));
    // SAFETY: the address is read during the call, and what is under way is the pool's.
    busy.start(link, reached, |socket, under| unsafe {
        begin(
            socket as SOCKET,
            at,
            length,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            under,
        )
    })
    .map_err(number_of)
}
