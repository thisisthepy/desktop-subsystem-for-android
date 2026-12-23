//! What macOS says of its networks: its addresses (`getifaddrs`), its ways to everywhere else
//! (the routing table, by `sysctl`), and news of every change over a routing socket, which the
//! loop says came. Nothing looks on a timer.

use super::{Kind, Network};
use crate::links::host::{checked, Busy, Watch as Watched};
use std::collections::HashMap;
use std::ffi::CStr;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;

type Changed = Box<dyn Fn() + Send + Sync>;

/// macOS's numbers for what its headers name (`<net/route.h>`, `<net/if_media.h>`,
/// `<netinet6/in6_var.h>`, `<sys/sockio.h>`).
const NET_RT_FLAGS: libc::c_int = 2;
const RTF_GATEWAY: libc::c_int = 0x2;
const RTF_IFSCOPE: libc::c_int = 0x0100_0000;
const RTA_DST: libc::c_int = 0x1;
const RTA_GATEWAY: libc::c_int = 0x2;
const RTA_NETMASK: libc::c_int = 0x4;
const RTAX_MAX: usize = 8;
/// How long the header of a message of the routing table is, before its addresses.
const RT_MSGHDR: usize = 92;
/// Asks a network what it is carried over (`ifmediareq`), and an address of IPv6 what the host
/// says of it (`in6_ifreq`).
const SIOCGIFMEDIA: libc::c_ulong = 0xc030_6938;
const SIOCGIFAFLAG_IN6: libc::c_ulong = 0xc120_6949;
const IFM_NMASK: libc::c_int = 0xe0;
const IFM_IEEE80211: libc::c_int = 0x80;
const IN6_IFF_TENTATIVE: u32 = 0x02;
const IN6_IFF_DUPLICATED: u32 = 0x04;
const IN6_IFF_DEPRECATED: u32 = 0x10;
const IN6_IFF_TEMPORARY: u32 = 0x80;
const IFT_PPP: u8 = 0x17;
const IFT_CELLULAR: u8 = 0xff;

/// Has the host call when an address, a route or a network changes.
pub(super) struct Watch(Busy);

impl Watch {
    pub(super) fn new(changed: Changed) -> io::Result<Self> {
        let socket = crate::poll::socket(libc::PF_ROUTE, libc::SOCK_RAW, 0, true)?;
        let busy = Busy::new(socket)?;
        heard(&busy.watch(), Arc::new(changed))?;
        Ok(Self(busy))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // What waits ends as given up, and nobody is called any more.
        self.0.close();
    }
}

/// Has the loop call `changed` once news came, and then wait again.
fn heard(watch: &Arc<Watched>, changed: Arc<Changed>) -> io::Result<()> {
    let again = watch.clone();
    watch.when(
        false,
        Box::new(move |ready| {
            if !ready {
                return;
            }
            // What came is all news of a change, whatever it says; it is taken so that the next
            // is heard.
            let mut room = [0u8; 8192];
            while let Some(Ok(_)) = again.with(|fd| {
                // SAFETY: room of the size given.
                checked(unsafe {
                    libc::recv(fd, room.as_mut_ptr().cast(), room.len(), libc::MSG_DONTWAIT)
                })
            }) {}
            changed();
            let _ = heard(&again, changed);
        }),
    )
}

/// The address in a `sockaddr` the host wrote, of IPv4 or IPv6.
///
/// # Safety
///
/// `at` is null or points at a whole address of the family it says.
unsafe fn ip_of(at: *const libc::sockaddr) -> Option<IpAddr> {
    // SAFETY: the caller's contract.
    let family = i32::from(unsafe { at.as_ref()?.sa_family });
    // SAFETY: as above, of the family said.
    unsafe {
        match family {
            libc::AF_INET => {
                let it = &*at.cast::<libc::sockaddr_in>();
                Some(Ipv4Addr::from(it.sin_addr.s_addr.to_ne_bytes()).into())
            }
            libc::AF_INET6 => {
                let it = &*at.cast::<libc::sockaddr_in6>();
                Some(Ipv6Addr::from(it.sin6_addr.s6_addr).into())
            }
            _ => None,
        }
    }
}

/// How many bits of a netmask are set.
fn prefix_of(mask: Option<IpAddr>) -> u8 {
    match mask {
        Some(IpAddr::V4(mask)) => u32::from(mask).count_ones() as u8,
        Some(IpAddr::V6(mask)) => u128::from(mask).count_ones() as u8,
        None => 0,
    }
}

/// A network as macOS says it.
#[derive(Clone, Copy)]
struct Link {
    mtu: u32,
    reached_by: u8,
}

/// Asks what network `name` is carried over: Wi-Fi is, as wired networks are, a network of
/// Ethernet to macOS, and only its media say it is of IEEE 802.11.
fn kind_of(socket: &OwnedFd, name: &CStr, reached_by: u8) -> Kind {
    if matches!(reached_by, IFT_PPP | IFT_CELLULAR) || name.to_bytes().starts_with(b"pdp_ip") {
        return Kind::Cellular;
    }
    // `struct ifmediareq`: the name, five words, and a pointer to a list it is not asked for.
    #[repr(C)]
    struct Media {
        name: [libc::c_char; 16],
        current: libc::c_int,
        mask: libc::c_int,
        status: libc::c_int,
        active: libc::c_int,
        count: libc::c_int,
        list: *mut libc::c_int,
    }
    // SAFETY: zeros are a request that asks for no list.
    let mut media: Media = unsafe { std::mem::zeroed() };
    for (to, from) in media.name.iter_mut().zip(name.to_bytes().iter().take(15)) {
        *to = *from as libc::c_char;
    }
    // SAFETY: a request of the size the call's number says, which it fills.
    let asked = unsafe { libc::ioctl(socket.as_raw_fd(), SIOCGIFMEDIA, &mut media) };
    if asked == 0 && media.active & IFM_NMASK == IFM_IEEE80211 {
        return Kind::Wifi;
    }
    Kind::Wired
}

/// What the host says of an address of IPv6 on network `name`: whether it is still being
/// checked, made up for a while, or no more for new connections.
fn ipv6_flags(socket: &OwnedFd, name: &CStr, at: *const libc::sockaddr) -> u32 {
    // `struct in6_ifreq`: the name, and room for the largest of what it asks, which begins with
    // the address and ends with the answer's word.
    let mut request = [0u8; 288];
    for (to, from) in request.iter_mut().zip(name.to_bytes().iter().take(15)) {
        *to = *from;
    }
    // SAFETY: the address is a whole `sockaddr_in6`, which fits the room after the name.
    unsafe {
        std::ptr::copy_nonoverlapping(
            at.cast::<u8>(),
            request.as_mut_ptr().add(16),
            size_of::<libc::sockaddr_in6>(),
        )
    };
    // SAFETY: a request of the size the call's number says, which it fills.
    if unsafe { libc::ioctl(socket.as_raw_fd(), SIOCGIFAFLAG_IN6, request.as_mut_ptr()) } != 0 {
        return 0;
    }
    u32::from_ne_bytes(request[16..20].try_into().unwrap_or_default())
}

/// The host's ways to everywhere else: each its network and its gateway, and whether it is the
/// host's own choice (one bound to a network is not).
fn default_routes() -> io::Result<Vec<(u32, IpAddr, u32)>> {
    let mut name = [
        libc::CTL_NET,
        libc::PF_ROUTE,
        0,
        0,
        NET_RT_FLAGS,
        RTF_GATEWAY,
    ];
    let mut length = 0usize;
    // SAFETY: asks only how long the answer is.
    if unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name.len() as u32,
            std::ptr::null_mut(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut table = vec![0u8; length];
    // SAFETY: room of the length given, which the call fills and says how much of.
    if unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name.len() as u32,
            table.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    table.truncate(length);
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(head) = table.get(at..at + RT_MSGHDR) {
        let whole = usize::from(u16::from_ne_bytes([head[0], head[1]]));
        if whole < RT_MSGHDR {
            break;
        }
        let index = u32::from(u16::from_ne_bytes([head[4], head[5]]));
        let flags = i32::from_ne_bytes(head[8..12].try_into().unwrap_or_default());
        let addresses = i32::from_ne_bytes(head[12..16].try_into().unwrap_or_default());
        let mut said: [Option<&[u8]>; RTAX_MAX] = [None; RTAX_MAX];
        let mut place = at + RT_MSGHDR;
        for (bit, slot) in said.iter_mut().enumerate() {
            if addresses & (1 << bit) == 0 {
                continue;
            }
            let Some(&size) = table.get(place) else { break };
            let size = usize::from(size);
            *slot = table.get(place..place + size.max(1));
            place += if size == 0 {
                4
            } else {
                size.next_multiple_of(4)
            };
        }
        let ip = |bytes: Option<&[u8]>| -> Option<IpAddr> {
            let bytes = bytes?;
            match i32::from(*bytes.get(1)?) {
                libc::AF_INET => {
                    Some(Ipv4Addr::from(<[u8; 4]>::try_from(bytes.get(4..8)?).ok()?).into())
                }
                libc::AF_INET6 => {
                    Some(Ipv6Addr::from(<[u8; 16]>::try_from(bytes.get(8..24)?).ok()?).into())
                }
                _ => None,
            }
        };
        let destination = ip(said[RTA_DST.trailing_zeros() as usize]);
        let gateway = ip(said[RTA_GATEWAY.trailing_zeros() as usize]);
        // A mask that is there and not empty makes the way one to some networks only.
        let mask = said[RTA_NETMASK.trailing_zeros() as usize];
        let everywhere = mask.is_none_or(|mask| mask.iter().skip(2).all(|byte| *byte == 0));
        if let (Some(destination), Some(gateway), true) = (destination, gateway, everywhere) {
            if destination.is_unspecified() && flags & RTF_GATEWAY != 0 {
                let cost = u32::from(flags & RTF_IFSCOPE != 0);
                found.push((index, gateway, cost));
            }
        }
        at += whole;
    }
    Ok(found)
}

/// Every address the host has, on any network and whatever its state, its loopback's too: what
/// goes to one of them goes to the host itself.
pub fn own_addresses() -> io::Result<Vec<IpAddr>> {
    let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: the call makes the list, which is freed below.
    if unsafe { libc::getifaddrs(&mut first) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut found = Vec::new();
    let mut each = first;
    // SAFETY: each entry of the list lives until it is freed.
    while let Some(entry) = unsafe { each.as_ref() } {
        // SAFETY: the host wrote whole addresses of the families they say.
        found.extend(unsafe { ip_of(entry.ifa_addr) });
        each = entry.ifa_next;
    }
    // SAFETY: the list made above, used no more.
    unsafe { libc::freeifaddrs(first) };
    Ok(found)
}

pub(super) fn now() -> io::Result<Vec<Network>> {
    let routes = default_routes()?;
    let socket = crate::poll::socket(libc::AF_INET6, libc::SOCK_DGRAM, 0, false)?;
    let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: the call makes the list, which is freed below.
    if unsafe { libc::getifaddrs(&mut first) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut links: HashMap<Vec<u8>, Link> = HashMap::new();
    let mut each = first;
    // SAFETY: each entry of the list lives until it is freed.
    while let Some(entry) = unsafe { each.as_ref() } {
        // SAFETY: the address is the host's, of the family it says.
        let link = unsafe { entry.ifa_addr.as_ref() }
            .is_some_and(|at| i32::from(at.sa_family) == libc::AF_LINK);
        if link && !entry.ifa_data.is_null() {
            // SAFETY: a network's entry carries what macOS says of it.
            let data = unsafe { &*entry.ifa_data.cast::<libc::if_data>() };
            // SAFETY: the name ends in zero.
            let name = unsafe { CStr::from_ptr(entry.ifa_name) }
                .to_bytes()
                .to_vec();
            links.insert(
                name,
                Link {
                    mtu: data.ifi_mtu,
                    reached_by: data.ifi_type,
                },
            );
        }
        each = entry.ifa_next;
    }
    let mut found = Vec::new();
    let mut each = first;
    // SAFETY: as above.
    while let Some(entry) = unsafe { each.as_ref() } {
        each = entry.ifa_next;
        let flags = entry.ifa_flags as libc::c_int;
        let up = flags & libc::IFF_UP != 0
            && flags & libc::IFF_RUNNING != 0
            && flags & libc::IFF_LOOPBACK == 0;
        // SAFETY: the host wrote whole addresses of the families they say.
        let Some(address) = (unsafe { ip_of(entry.ifa_addr) }).filter(|_| up) else {
            continue;
        };
        // SAFETY: as above.
        let prefix = prefix_of(unsafe { ip_of(entry.ifa_netmask) });
        // SAFETY: the name ends in zero.
        let name = unsafe { CStr::from_ptr(entry.ifa_name) };
        let Some(link) = links.get(name.to_bytes()).copied() else {
            continue;
        };
        // SAFETY: the name ends in zero.
        let index = unsafe { libc::if_nametoindex(entry.ifa_name) };
        let said = match address {
            IpAddr::V6(_) => ipv6_flags(&socket, name, entry.ifa_addr),
            IpAddr::V4(_) => 0,
        };
        if said & (IN6_IFF_TENTATIVE | IN6_IFF_DUPLICATED) != 0 {
            continue;
        }
        let ways = routes.iter().filter(|route| route.0 == index);
        let gateway = (ways.clone())
            .map(|route| route.1)
            .find(|gateway| gateway.is_ipv4() == address.is_ipv4());
        // The internet is behind a gateway, and the host takes the way it chose itself first.
        let order = (
            gateway.is_none(),
            ways.map(|route| route.2).min().unwrap_or(u32::MAX),
            index,
        );
        found.push((
            order,
            Network {
                address,
                prefix,
                index,
                mtu: link.mtu,
                kind: kind_of(&socket, name, link.reached_by),
                gateway,
                temporary: said & IN6_IFF_TEMPORARY != 0,
                deprecated: said & IN6_IFF_DEPRECATED != 0,
            },
        ));
    }
    // SAFETY: the list made above, used no more.
    unsafe { libc::freeifaddrs(first) };
    found.sort_by_key(|it| it.0);
    Ok(found.into_iter().map(|it| it.1).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr28_a_netmask_says_how_long_the_prefix_is() {
        assert_eq!(prefix_of(Some(IpAddr::from([255, 255, 255, 0]))), 24);
        let v6: Ipv6Addr = "ffff:ffff:ffff:ffff::".parse().unwrap();
        assert_eq!(prefix_of(Some(v6.into())), 64);
        assert_eq!(prefix_of(None), 0);
    }

    #[test]
    fn fr28_every_address_of_a_network_is_the_hosts_own() {
        let own = own_addresses().unwrap();
        assert!(own.contains(&Ipv4Addr::LOCALHOST.into()), "{own:?}");
        for network in now().unwrap() {
            assert!(own.contains(&network.address), "{network:?}");
        }
    }

    #[test]
    fn fr28_the_host_says_its_networks() {
        // Every Mac that runs the tests has a network it reaches the others by, or none at all;
        // either way the host answers.
        let networks = now().unwrap();
        for network in &networks {
            assert!(network.mtu > 0, "{network:?}");
            assert!(!network.address.is_loopback(), "{network:?}");
        }
    }
}
