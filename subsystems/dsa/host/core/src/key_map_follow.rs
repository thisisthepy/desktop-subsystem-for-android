//! How DSA's windows keep up with the user's key maps (the shared core's), through the
//! service's local API ([`HostApiClient::watch_key_maps`]), so a change made on the Games page,
//! from `dsa keymap` or by another window reaches every open window at once.

use std::time::Duration;

use dsa_transport::Connector;

use crate::follower::ServiceStarts;
use crate::host_api::{ClientError, HostApiClient};
use crate::key_map::KeyMap;
use crate::key_map_theme::KeyMapLook;

pub use dsx_window::key_map_follow::*;

/// The user's key maps on DSA's service, reached through its local API as `build`.
#[derive(Debug, Clone, Copy)]
pub struct ServiceKeyMaps {
    pub build: &'static str,
}

impl From<&'static str> for ServiceKeyMaps {
    fn from(build: &'static str) -> ServiceKeyMaps {
        ServiceKeyMaps { build }
    }
}

impl KeyMapChanges for crate::host_api::KeyMapStream {
    fn changed(&mut self) -> Result<(Vec<KeyMap>, KeyMapLook), String> {
        crate::host_api::KeyMapStream::changed_with_look(self).map_err(|why| why.to_string())
    }
}

impl KeyMapService for ServiceKeyMaps {
    type Changes = crate::host_api::KeyMapStream;
    const SAVE_THREAD: &'static str = "dsa-key-map-save";

    fn watch(
        &self,
        connector: &mut dyn Connector,
    ) -> Result<((Vec<KeyMap>, KeyMapLook), Self::Changes), String> {
        HostApiClient::connect(connector, self.build, API_TIMEOUT)
            .and_then(|client| client.watch_key_maps_and_look())
            .map_err(|why| why.to_string())
    }

    fn save(&self, connector: &mut dyn Connector, map: &KeyMap) -> Result<(), SaveError> {
        match HostApiClient::connect(connector, self.build, API_TIMEOUT)
            .and_then(|mut client| client.set_key_map(map))
        {
            Ok(_) => Ok(()),
            Err(ClientError::Service { detail, .. }) => Err(SaveError::Refused(detail)),
            Err(why) => Err(SaveError::Unreached(why.to_string())),
        }
    }
}

/// The saver that keeps the maps the user makes in DSA's service.
pub type KeyMapSaver = dsx_window::key_map_follow::KeyMapSaver<ServiceKeyMaps>;

/// How long reading or saving the maps waits for the service.
const API_TIMEOUT: Duration = Duration::from_secs(5);

/// Watches the user's key maps on a thread named `thread`, as `build`: `on_maps` gets every map,
/// with how the maps are drawn, once the watch begins (and again after the service comes back) and each time one changes.
/// The watch is made again as [`dsx_process::follower::Reconnect`] says: at once after a watch that ended, and after
/// a try that could not reach the service only once `starts` says the service listens, so a
/// service that is away wakes nothing. Each watch that begins, and each change it brings,
/// tells `saver` the service is there, so a map it could not keep is kept then. The thread
/// lives as long as the process.
pub fn follow(
    connect: Connect,
    starts: Box<dyn ServiceStarts>,
    build: &'static str,
    thread: &str,
    on_maps: Box<dyn Fn(Vec<KeyMap>, KeyMapLook) + Send>,
    saver: KeyMapSaver,
    log: Log,
) -> std::io::Result<()> {
    dsx_window::key_map_follow::follow(
        connect,
        starts,
        ServiceKeyMaps { build },
        thread,
        on_maps,
        saver,
        log,
    )
}
