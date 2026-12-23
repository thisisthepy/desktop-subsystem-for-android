//! The networks the host is on, as the guest's programs are told of them.
//!
//! The guest has no network device: its programs reach the network with sockets of the host's. One
//! that asks for this computer's addresses is to hear the host's, under the names such networks
//! have on the guest's system.
//!
//! How the host is asked is its own (`networks.mingw.rs`).

use crate::guard::Own;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};

#[cfg(windows)]
#[path = "networks.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "networks.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "networks.macos.rs"]
mod host;
#[cfg(target_os = "macos")]
pub use host::own_addresses;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod host {
    //! No guest process runs on these hosts yet, so nobody asks.
    use super::Network;
    use std::io;

    pub(super) struct Watch;

    impl Watch {
        pub(super) fn new(_: Box<dyn Fn() + Send + Sync>) -> io::Result<Self> {
            Ok(Self)
        }
    }

    pub(super) fn now() -> io::Result<Vec<Network>> {
        Ok(Vec::new())
    }
}

/// What carries a network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Wired,
    Wifi,
    Cellular,
}

impl Kind {
    /// What the names of such networks begin with in the guest.
    fn name(self) -> &'static str {
        match self {
            Self::Wired => "eth",
            Self::Wifi => "wlan",
            Self::Cellular => "rmnet",
        }
    }
}

/// An address of the host's on one of its networks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub address: IpAddr,
    /// How many of the address's bits its neighbours share.
    pub prefix: u8,
    /// The host's number for what the network is reached by, which an address that only means
    /// something there is given with.
    pub index: u32,
    /// The longest packet, in bytes.
    pub mtu: u32,
    pub kind: Kind,
    /// What the network's way to everywhere else begins with, when it has one.
    pub gateway: Option<IpAddr>,
    /// The host made the address up for a while, so that nobody knows it again by it.
    pub temporary: bool,
    /// No new connection is to be made from it.
    pub deprecated: bool,
}

/// What each network is called. One keeps its name for as long as the guest runs, also while it
/// is away.
#[derive(Default)]
struct Names(BTreeMap<(Kind, u32), usize>);

impl Names {
    fn name(&mut self, kind: Kind, index: u32) -> String {
        let known = self.0.keys().filter(|it| it.0 == kind).count();
        let number = self.0.entry((kind, index)).or_insert(known);
        format!("{}{number}", kind.name())
    }
}

/// What was heard of the host last.
#[derive(Default)]
struct Known {
    names: Names,
    networks: Vec<(Network, String)>,
}

/// Asks the host again. Whether it says something else than before.
fn follow(known: &Mutex<Known>) -> bool {
    // Held while the host is asked, so that whoever asked last is heard last.
    let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
    let Ok(found) = host::now() else {
        return false;
    };
    if found.iter().eq(known.networks.iter().map(|it| &it.0)) {
        return false;
    }
    known.networks = found
        .into_iter()
        .map(|it| {
            let name = known.names.name(it.kind, it.index);
            (it, name)
        })
        .collect();
    true
}

/// The host's networks as it says them now, those it would rather reach the internet by first.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn host_now() -> std::io::Result<Vec<Network>> {
    host::now()
}

/// The host's networks, followed for one guest.
pub struct Networks {
    known: Arc<Mutex<Known>>,
    /// `None` when the host tells of no change.
    _watch: Option<host::Watch>,
}

impl Networks {
    /// `changed` is called, on a thread of the host's, when [`Networks::now`] says something else
    /// than before, until this is dropped.
    pub fn new(changed: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with_own(changed, None)
    }

    /// [`Networks::new`], which has `own` follow the host's addresses by the same news of the
    /// host's.
    pub fn with_own(changed: impl Fn() + Send + Sync + 'static, own: Option<Arc<Own>>) -> Self {
        let known = Arc::<Mutex<Known>>::default();
        let watch = host::Watch::new({
            let (known, own) = (known.clone(), own.clone());
            Box::new(move || {
                if let Some(own) = &own {
                    own.refresh();
                }
                if follow(&known) {
                    changed();
                }
            })
        });
        // After that, so that no change is missed.
        follow(&known);
        // Where the host tells of no change, it is asked each time instead.
        if let (Some(own), Ok(_)) = (&own, &watch) {
            own.follow();
        }
        Self {
            known,
            _watch: watch.ok(),
        }
    }

    /// The host's addresses, each with its network's name in the guest. Those the host would
    /// rather reach the internet by come first. Nothing waits for the host here.
    pub fn now(&self) -> Vec<(Network, String)> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.networks.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr28_a_network_keeps_its_name_while_others_come_and_go() {
        let mut names = Names::default();
        assert_eq!(names.name(Kind::Wired, 12), "eth0");
        assert_eq!(names.name(Kind::Wifi, 7), "wlan0");
        assert_eq!(names.name(Kind::Wired, 3), "eth1");
        assert_eq!(names.name(Kind::Cellular, 9), "rmnet0");
        assert_eq!(names.name(Kind::Wired, 12), "eth0");
        assert_eq!(names.name(Kind::Wifi, 7), "wlan0");
    }
}
