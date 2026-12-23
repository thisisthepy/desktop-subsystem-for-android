//! How a host's windows keep up with the user's key maps: they watch them on the subsystem's
//! service ([`KeyMapService`]), so a change made in the settings app, from the command line or
//! by another window reaches every open window at once, and they keep the maps the user makes
//! on the game ([`KeyMapSaver`]).
//!
//! One thread waits on the watch and does nothing else. Saving runs on a thread of its own only
//! while a map waits to be kept, and ends with the last one, or when the service cannot be
//! reached; the next watch that begins starts it again. Nothing waits on a timer.
//!
//! Nothing here names a host operating system API.

use std::sync::{Arc, Mutex};

use dsx_process::follower::{Reconnect, ServiceStarts};
use dsx_transport::{Connector, Stop};

use crate::key_map::KeyMap;
use crate::key_map_theme::KeyMapLook;

/// Why the service did not keep a map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    /// The service read the map and turned it down, with why: trying it again changes nothing.
    Refused(String),
    /// The map did not reach the service, with why: it is tried again once the service is there.
    Unreached(String),
}

/// A watch of the user's key maps on the service.
pub trait KeyMapChanges {
    /// Waits for the next change and returns every map then, with how the maps are drawn; an
    /// error, in words for the log, when the watch ended.
    fn changed(&mut self) -> Result<(Vec<KeyMap>, KeyMapLook), String>;
}

/// The service that keeps the user's key maps, as the subsystem reaches it.
pub trait KeyMapService: Send + Sync + 'static {
    /// The watch [`KeyMapService::watch`] begins.
    type Changes: KeyMapChanges;
    /// The name of the thread that keeps the maps the user makes.
    const SAVE_THREAD: &'static str;
    /// Connects through `connector` and begins a watch of the maps: every map now with how they
    /// are drawn, and the watch of their changes. An error, in words for the log, when the
    /// service cannot be reached.
    fn watch(&self, connector: &mut dyn Connector) -> Result<(Watched, Self::Changes), String>;
    /// Connects through `connector` and keeps `map` in the service.
    fn save(&self, connector: &mut dyn Connector, map: &KeyMap) -> Result<(), SaveError>;
}

/// Every map the service has now, with how they are drawn.
pub type Watched = (Vec<KeyMap>, KeyMapLook);

/// Makes a connection to the service's local API.
pub type Connect = Arc<dyn Fn() -> Box<dyn Connector> + Send + Sync>;

/// Writes a line to the host's log.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// Watches the user's key maps on `service` on a thread named `thread`: `on_maps` gets every
/// map, with how the maps are drawn, once the watch begins (and again after the service comes
/// back) and each time one changes. The watch is made again as [`Reconnect`] says: at once after
/// a watch that ended, and after a try that could not reach the service only once `starts` says
/// the service listens, so a service that is away wakes nothing. Each watch that begins, and
/// each change it brings, tells `saver` the service is there, so a map it could not keep is kept
/// then. The thread lives as long as the process.
pub fn follow<S: KeyMapService>(
    connect: Connect,
    mut starts: Box<dyn ServiceStarts>,
    service: S,
    thread: &str,
    on_maps: Box<dyn Fn(Vec<KeyMap>, KeyMapLook) + Send>,
    saver: KeyMapSaver<S>,
    log: Log,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(thread.into())
        .spawn(move || {
            // The watch follows the maps for as long as the process runs.
            let never = Stop::new();
            let mut reach = Reconnect::new(&mut *starts);
            let mut warned = false;
            while reach.next(&never) {
                let mut connector = connect();
                let watch = service.watch(&mut *connector);
                let ((maps, look), mut changes) = match watch {
                    Ok(watch) => watch,
                    Err(why) => {
                        if !warned {
                            log(&format!("key map: cannot reach the service: {why}"));
                            warned = true;
                        }
                        continue;
                    }
                };
                warned = false;
                on_maps(maps, look);
                saver.resume();
                loop {
                    match changes.changed() {
                        Ok((maps, look)) => {
                            on_maps(maps, look);
                            saver.resume();
                        }
                        Err(why) => {
                            log(&format!("key map: the watch of the maps ended: {why}"));
                            break;
                        }
                    }
                }
                reach.ended();
            }
        })
        .map(|_| ())
}

struct Saving {
    /// The latest map of each app waiting to be kept.
    waiting: Vec<KeyMap>,
    /// Whether a thread is keeping them.
    running: bool,
}

/// Keeps the maps the user makes on the game in the service, in order, the latest of each app
/// winning; a thread runs only while one waits.
pub struct KeyMapSaver<S> {
    connect: Connect,
    service: Arc<S>,
    log: Log,
    saving: Arc<Mutex<Saving>>,
}

impl<S> Clone for KeyMapSaver<S> {
    fn clone(&self) -> Self {
        KeyMapSaver {
            connect: Arc::clone(&self.connect),
            service: Arc::clone(&self.service),
            log: Arc::clone(&self.log),
            saving: Arc::clone(&self.saving),
        }
    }
}

impl<S: KeyMapService> KeyMapSaver<S> {
    /// A saver that keeps maps on `service`, connecting through `connect`.
    pub fn new(connect: Connect, service: impl Into<S>, log: Log) -> KeyMapSaver<S> {
        KeyMapSaver {
            connect,
            service: Arc::new(service.into()),
            log,
            saving: Arc::new(Mutex::new(Saving {
                waiting: Vec::new(),
                running: false,
            })),
        }
    }

    /// Keeps `map` in the service, after any map handed in before it.
    pub fn save(&self, map: KeyMap) {
        let mut saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        saving
            .waiting
            .retain(|known| known.package_name != map.package_name);
        saving.waiting.push(map);
        self.start(saving);
    }

    /// The service is there (a watch of the maps began, or brought a change): keeps the maps
    /// that could not be kept while it was away.
    pub fn resume(&self) {
        let saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        if !saving.waiting.is_empty() {
            self.start(saving);
        }
    }

    /// Starts the thread that keeps the waiting maps, unless it runs already.
    fn start(&self, mut saving: std::sync::MutexGuard<'_, Saving>) {
        if saving.running {
            return;
        }
        saving.running = true;
        drop(saving);
        let saver = self.clone();
        let started = std::thread::Builder::new()
            .name(S::SAVE_THREAD.into())
            .spawn(move || saver.run());
        if let Err(why) = started {
            (self.log)(&format!("key map: could not start keeping the map: {why}"));
            self.saving
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .running = false;
        }
    }

    /// Whether maps wait to be kept, for a test.
    pub fn waiting(&self) -> usize {
        self.saving
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiting
            .len()
    }

    fn run(&self) {
        loop {
            let next = {
                let mut saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
                if saving.waiting.is_empty() {
                    saving.running = false;
                    return;
                }
                saving.waiting.remove(0)
            };
            let mut connector = (self.connect)();
            let saved = self.service.save(&mut *connector, &next);
            match saved {
                Ok(()) => {}
                // The service read the map and turned it down: trying it again changes nothing.
                Err(SaveError::Refused(detail)) => (self.log)(&format!(
                    "key map: the service did not keep the map: {detail}"
                )),
                Err(SaveError::Unreached(why)) => {
                    (self.log)(&format!("key map: the map was not kept yet: {why}"));
                    // Kept for when the watch of the maps says the service is there again,
                    // unless a newer map of the app came meanwhile; the thread ends until then.
                    let mut saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
                    if !saving
                        .waiting
                        .iter()
                        .any(|known| known.package_name == next.package_name)
                    {
                        saving.waiting.insert(0, next);
                    }
                    saving.running = false;
                    return;
                }
            }
        }
    }
}

/// How a window program follows the user's key maps, and keeps the ones the user makes.
pub trait KeyMapFeed: Send {
    /// Starts following the maps on a thread named `thread`: `on_maps` gets every map, with how
    /// the maps are drawn, once the watch begins and each time one changes. Returns what keeps a
    /// map the user made.
    fn follow(
        self: Box<Self>,
        thread: &str,
        on_maps: Box<dyn Fn(Vec<KeyMap>, KeyMapLook) + Send>,
        log: Log,
    ) -> std::io::Result<Box<dyn Fn(KeyMap)>>;
}

/// The key maps of a subsystem's service, reached through `connect` and watched again as
/// `starts` says ([`follow`]), with a [`KeyMapSaver`] that keeps what the user makes.
pub struct ServiceFeed<S> {
    pub connect: Connect,
    pub service: S,
    pub starts: Box<dyn ServiceStarts>,
}

impl<S: KeyMapService + Clone> KeyMapFeed for ServiceFeed<S> {
    fn follow(
        self: Box<Self>,
        thread: &str,
        on_maps: Box<dyn Fn(Vec<KeyMap>, KeyMapLook) + Send>,
        log: Log,
    ) -> std::io::Result<Box<dyn Fn(KeyMap)>> {
        let saver = KeyMapSaver::new(self.connect.clone(), self.service.clone(), log.clone());
        follow(
            self.connect,
            self.starts,
            self.service,
            thread,
            on_maps,
            saver.clone(),
            log,
        )?;
        Ok(Box::new(move |map| saver.save(map)))
    }
}
