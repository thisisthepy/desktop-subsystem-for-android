//! The guest's devices that the kernel's process uses itself, through the host's own interfaces:
//! its sound and microphone, its video codecs, its cameras and its sensors.
//!
//! Each is a program of the host in this process ([`dsx_kernel::links::served`]): the guest's
//! HAL opens `/dev/host-<name>` and has a connection to it, which no pipe and no other program
//! carries. The program uses the device only while a connection wants it, as the host's other
//! programs do, so the host's privacy settings decide what the guest may use and the host shows
//! that this program uses it. Large data (sound, pictures) goes through memory the HAL maps with
//! its connection.
//!
//! What every host shares is here: the names the guest gives its devices, one thread for each
//! device that waits for the guest's connections, and the sound's listener that starts
//! following which app each output plays when the guest first opens its sound. Each host's file
//! says which of its devices serves each name (`devices.mingw.rs`, `devices.linux.rs`,
//! `devices.macos.rs`).

#[cfg_attr(windows, path = "devices.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "devices.linux.rs")]
#[cfg_attr(target_os = "macos", path = "devices.macos.rs")]
mod host;

pub use host::*;

use dsx_kernel::links::served::{served, Served, ServedListener};
use dsx_transport::{AcceptAgain, Closer, Connection, Listener, Stop, TransportError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// What the guest calls its sound.
pub const AUDIO: &str = "audio";
/// What the guest calls its video codecs.
pub const VIDEO: &str = "video";
/// What the guest calls its cameras.
pub const CAMERA: &str = "camera";
/// What the guest calls its sensors.
pub const SENSORS: &str = "sensors";

/// Where the devices write what the user should know.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The devices, before the kernel starts: give [`Devices::served`] to it, then [`Devices::serve`].
pub struct Devices {
    served: Vec<Served>,
    listeners: Vec<(&'static str, ServedListener)>,
}

impl Default for Devices {
    fn default() -> Self {
        Self::new()
    }
}

impl Devices {
    pub fn new() -> Devices {
        let (served, listeners) = [AUDIO, VIDEO, CAMERA, SENSORS]
            .into_iter()
            .map(|name| {
                let (program, listener) = served(name);
                (program, (name, listener))
            })
            .unzip();
        Devices { served, listeners }
    }

    /// The programs the kernel hands the guest's connections to.
    pub fn served(&self) -> Vec<Served> {
        self.served.clone()
    }

    /// Serves each device on a thread of its own, which waits for the guest's connections and
    /// lasts as long as the process. `build` names this program in each handshake.
    pub fn serve(self, build: &str, names: Names) {
        let log: Log = Arc::new(|line: &str| eprintln!("{line}"));
        // The process lasts no longer than the kernel, so nothing ends the devices before it.
        let stop = Stop::new();
        for (name, listener) in self.listeners {
            let (build, stop, log) = (build.to_owned(), stop.clone(), Arc::clone(&log));
            let names = names.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("{name} device"))
                .spawn(move || host::serve(name, listener, build, stop, log, names));
            if let Err(why) = spawned {
                eprintln!("the guest has no {name}: no thread for it: {why}");
            }
        }
    }
}

/// Whether `name` is a name the guest gives an app: letters, digits, `_` and `.`, which names
/// a file or folder of the apps' own and nothing outside it.
pub fn app_name(name: &str) -> bool {
    (1..=255).contains(&name.len())
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.')
}

/// How the sound reaches the host's service that says which app each output plays: the
/// connection to the place it was given, made the host's way.
pub type ConnectService = fn(&str) -> std::io::Result<Box<dyn Connection>>;

/// What hears of the outputs whose volume the guest changed, on a host with one volume for every
/// program.
pub type GuestChanged = Arc<dyn Fn(&[dsx_hal::app_audio::AppStream]) + Send + Sync>;

/// The sound's listener, which starts following the apps' outputs from the service when the
/// guest opens its sound and nothing follows them.
pub struct FollowingApps {
    listener: ServedListener,
    place: Option<String>,
    following: Arc<AtomicBool>,
    volumes: Arc<dsx_hal::app_audio::AppVolumes>,
    build: String,
    log: Log,
    connect: ConnectService,
    changed: Option<GuestChanged>,
}

impl FollowingApps {
    /// Tells `changed` of the outputs whose volume the guest changed.
    pub fn telling(mut self, changed: GuestChanged) -> Self {
        self.changed = Some(changed);
        self
    }

    /// The listener of the sound, which follows the service at `place` through `connect`, with
    /// the volumes the guest's outputs play at. Without a place every app plays as one.
    pub fn new(
        listener: ServedListener,
        place: Option<String>,
        volumes: Arc<dsx_hal::app_audio::AppVolumes>,
        build: String,
        log: Log,
        connect: ConnectService,
    ) -> Self {
        FollowingApps {
            listener,
            place,
            following: Arc::new(AtomicBool::new(false)),
            volumes,
            build,
            log,
            connect,
            changed: None,
        }
    }

    fn follow(&self) {
        let Some(place) = self.place.clone() else {
            return;
        };
        if self.following.swap(true, Ordering::SeqCst) {
            return;
        }
        let following = Arc::clone(&self.following);
        let (volumes, build, log, connect) = (
            Arc::clone(&self.volumes),
            self.build.clone(),
            Arc::clone(&self.log),
            self.connect,
        );
        let changed = self.changed.clone();
        let spawned = std::thread::Builder::new()
            .name("app audio".into())
            .spawn(move || {
                match connect(&place) {
                    Ok(connection) => dsx_hal::app_audio::follow_service_telling(
                        connection,
                        &build,
                        &volumes,
                        app_name,
                        &*log,
                        &|moved: &[dsx_hal::app_audio::AppStream]| {
                            if let Some(changed) = &changed {
                                changed(moved);
                            }
                        },
                    ),
                    Err(why) => log(&format!(
                        "app audio: every app plays as one: the service's channel did not open: \
                         {why}"
                    )),
                }
                // The next sound the guest opens tries again.
                following.store(false, Ordering::SeqCst);
            });
        if let Err(why) = spawned {
            self.following.store(false, Ordering::SeqCst);
            (self.log)(&format!(
                "app audio: every app plays as one: no thread to follow them: {why}"
            ));
        }
    }
}

impl Listener for FollowingApps {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let connection = self.listener.accept(timeout)?;
        self.follow();
        Ok(connection)
    }

    fn closer(&self) -> Closer {
        self.listener.closer()
    }

    fn watch_accept_again(&mut self, again: Closer) -> AcceptAgain {
        self.listener.watch_accept_again(again)
    }
}

#[cfg(test)]
mod tests {
    use super::{app_name, Devices, AUDIO, CAMERA, SENSORS, VIDEO};

    #[test]
    fn fr49_the_kernels_process_serves_the_same_devices_on_every_host() {
        let devices = Devices::new();
        let names: Vec<String> = devices
            .served()
            .iter()
            .map(|served| format!("{served:?}"))
            .collect();
        for name in [AUDIO, VIDEO, CAMERA, SENSORS] {
            assert!(
                names
                    .iter()
                    .any(|served| served.contains(&format!("\"{name}\""))),
                "{name} is served: {names:?}"
            );
        }
        assert_eq!(names.len(), 4);
    }

    #[test]
    fn fr49_an_apps_name_reaches_nothing_outside_the_apps_own() {
        assert!(app_name("com.example.player"));
        assert!(app_name("org.example_app"));
        assert!(!app_name(""));
        assert!(!app_name(".hidden"));
        assert!(!app_name("com..up"));
        assert!(!app_name("../etc"));
        assert!(!app_name("a/b"));
        assert!(!app_name(&"a".repeat(256)));
    }
}
