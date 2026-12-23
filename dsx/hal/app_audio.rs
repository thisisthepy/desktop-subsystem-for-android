//! Each app's sound under its own name and volume on the host, and the host as the one place
//! the volume is set.
//!
//! The guest has a media volume of its own, and a host has its own volume too. When both turn
//! the sound down it is turned down twice: at a guest's media volume of 10 out of 15 the sound
//! left the guest some 15 dB down, and the host's volume had to stand three times higher than
//! for its own programs. So the guest's audio module sends every output at full scale, and the
//! volume lives on the host alone.
//!
//! The audio module gives each app with a window an output of its own (`app 0`, `app 1`, ...),
//! and plays every other sound on the shared output ([`PRIMARY_STREAM`]). The agent says which
//! app each output plays and the volume the guest gives that app ([`checked_streams`]). The
//! session keeps that list for the local API ([`AppAudioHub`]), and the platform that plays the
//! sound follows it into an [`AppVolumes`]: each output plays as its app, under the
//! app's name and icon, at the app's volume. When the user changes an app's volume or mute in
//! the host's own mixer, the platform tells [`AppVolumes::host_changed`], and the change goes
//! back to the agent ([`VolumeChange`]), which makes it the volume the guest's apps read. Which names are app names is the
//! subsystem's to say (`valid_app`), and so is the name the shared output plays under.
//!
//! Nothing here names a host operating system API, and nothing the guest sends can take the
//! host down: a list past the limits is cut, a name that is not one is dropped, and a volume
//! out of range is brought into it.

// A host with one volume for every program (the Mac): that volume, followed and set for the
// guest's apps.
#[cfg(target_os = "macos")]
#[path = "app_audio.macos.rs"]
pub mod host;

use std::collections::BTreeMap;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use dsx_protocol::control;
use dsx_protocol::host_api::types;
use dsx_protocol::queue;
use dsx_transport::Connection;
use sha2::{Digest, Sha256};

/// The output every sound of an app without one of its own plays on.
pub const PRIMARY_STREAM: &str = "primary";

/// The most outputs the host keeps. The guest has a handful; past this they are dropped.
pub const MAX_STREAMS: usize = 32;

/// The longest output name the host takes, in bytes.
pub const MAX_STREAM_NAME_BYTES: usize = 64;

/// The longest app name the host keeps, in characters. A volume mixer shows one line of it.
pub const MAX_LABEL_CHARS: usize = 256;

/// How far apart two volumes must be to count as different: half a percent. A volume goes
/// through the guest's steps (15 by default) and the host's mixer's own rounding on its way
/// round, and a change smaller than this is that rounding, not the user.
pub const VOLUME_TOLERANCE: f32 = 0.005;

/// What one output of the guest plays.
#[derive(Debug, Clone, PartialEq)]
pub struct AppStream {
    /// The output, as the audio port names it.
    pub stream: String,
    /// Empty for the shared output.
    pub package_name: String,
    /// Empty for the shared output.
    pub app_label: String,
    /// From 0 (silent) to 1 (full).
    pub volume: f32,
    pub muted: bool,
}

impl AppStream {
    /// What `stream` plays while the guest has said nothing of it: the shared output's sound,
    /// at full volume, as the guest's own mixer would leave it.
    pub fn unknown(stream: &str) -> AppStream {
        AppStream {
            stream: stream.to_string(),
            package_name: String::new(),
            app_label: String::new(),
            volume: 1.0,
            muted: false,
        }
    }

    /// Whether it is the shared output rather than one app's.
    pub fn is_shared(&self) -> bool {
        self.package_name.is_empty()
    }

    /// The name the host's mixer shows for it. `shared_label` is the name the shared output
    /// plays under: the subsystem's own.
    pub fn name_shown<'a>(&'a self, shared_label: &'a str) -> &'a str {
        if self.is_shared() || self.app_label.is_empty() {
            if self.is_shared() {
                shared_label
            } else {
                &self.package_name
            }
        } else {
            &self.app_label
        }
    }

    /// Whether `other` is the same app on the same output, whatever its volume.
    pub fn same_app(&self, other: &AppStream) -> bool {
        self.stream == other.stream
            && self.package_name == other.package_name
            && self.app_label == other.app_label
    }

    /// Whether `other` has the same volume and mute, within [`VOLUME_TOLERANCE`].
    pub fn same_volume(&self, other: &AppStream) -> bool {
        same_volume(self.volume, other.volume) && self.muted == other.muted
    }

    /// The output as the local API carries it.
    pub fn to_host_api(&self) -> types::AppAudioStream {
        types::AppAudioStream {
            stream: self.stream.clone(),
            package_name: self.package_name.clone(),
            app_label: self.app_label.clone(),
            volume: self.volume,
            muted: self.muted,
        }
    }
}

/// Whether two volumes are the same within [`VOLUME_TOLERANCE`].
pub fn same_volume(a: f32, b: f32) -> bool {
    (a - b).abs() < VOLUME_TOLERANCE
}

/// `volume` brought into 0 to 1. A value that is not a number is full volume, which is what
/// the app itself plays at.
pub fn clamp_volume(volume: f32) -> f32 {
    if volume.is_nan() {
        1.0
    } else {
        volume.clamp(0.0, 1.0)
    }
}

/// Whether `name` could be an output's name: 1 to [`MAX_STREAM_NAME_BYTES`] bytes of letters,
/// digits, spaces, `_` and `-`.
pub fn valid_stream_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_STREAM_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'_' || b == b'-')
}

fn cut(text: String, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text;
    }
    text.chars().take(chars).collect()
}

fn checked_one(
    valid_app: fn(&str) -> bool,
    stream: String,
    package_name: String,
    app_label: String,
    volume: f32,
    muted: bool,
) -> Result<AppStream, String> {
    if !valid_stream_name(&stream) {
        return Err(format!(
            "an output whose name is not one ({} bytes)",
            stream.len()
        ));
    }
    if !package_name.is_empty() && !valid_app(&package_name) {
        return Err(format!(
            "output {stream} names a package that is not one ({} bytes)",
            package_name.len()
        ));
    }
    let app_label = if package_name.is_empty() {
        String::new()
    } else {
        cut(app_label, MAX_LABEL_CHARS)
    };
    Ok(AppStream {
        stream,
        package_name,
        app_label,
        volume: clamp_volume(volume),
        muted,
    })
}

/// Keeps the first of each output, at most [`MAX_STREAMS`].
fn bounded(streams: impl IntoIterator<Item = Result<AppStream, String>>) -> Vec<AppStream> {
    let mut kept: Vec<AppStream> = Vec::new();
    for stream in streams {
        match stream {
            Ok(stream) if kept.iter().any(|known| known.stream == stream.stream) => {
                eprintln!("app audio: output {} was listed twice", stream.stream)
            }
            Ok(_) if kept.len() >= MAX_STREAMS => {
                eprintln!("app audio: dropped an output; the host keeps at most {MAX_STREAMS}");
            }
            Ok(stream) => kept.push(stream),
            Err(why) => eprintln!("app audio: dropped {why}"),
        }
    }
    kept
}

/// The outputs the agent listed, checked: a bad entry is dropped, a label is cut, a volume is
/// brought into range, and the list is cut to [`MAX_STREAMS`]. `valid_app` says which names
/// are app names.
pub fn checked_streams(message: control::AppAudio, valid_app: fn(&str) -> bool) -> Vec<AppStream> {
    bounded(message.streams.into_iter().map(|s| {
        checked_one(
            valid_app,
            s.stream,
            s.package_name,
            s.app_label,
            s.volume,
            s.muted,
        )
    }))
}

/// The outputs the local API carried, checked as the agent's are.
pub fn streams_from_host_api(
    message: types::AppAudio,
    valid_app: fn(&str) -> bool,
) -> Vec<AppStream> {
    bounded(message.streams.into_iter().map(|s| {
        checked_one(
            valid_app,
            s.stream,
            s.package_name,
            s.app_label,
            s.volume,
            s.muted,
        )
    }))
}

/// The outputs as the local API carries them.
pub fn streams_to_host_api(streams: &[AppStream]) -> types::AppAudio {
    types::AppAudio {
        streams: streams.iter().map(AppStream::to_host_api).collect(),
    }
}

/// A volume or a mute the user set on the host, for an app (or, with no package, the shared
/// output).
#[derive(Debug, Clone, PartialEq)]
pub struct VolumeChange {
    pub package_name: String,
    pub volume: f32,
    pub muted: bool,
}

impl VolumeChange {
    /// The change as the local API carries it.
    pub fn to_host_api(&self) -> types::SetAppVolume {
        types::SetAppVolume {
            package_name: self.package_name.clone(),
            volume: self.volume,
            muted: self.muted,
        }
    }

    /// The change the local API carried, checked; `valid_app` says which names are app names.
    pub fn from_host_api(
        message: types::SetAppVolume,
        valid_app: fn(&str) -> bool,
    ) -> Result<VolumeChange, String> {
        if !message.package_name.is_empty() && !valid_app(&message.package_name) {
            return Err("an app volume for a package name that is not one".into());
        }
        Ok(VolumeChange {
            package_name: message.package_name,
            volume: clamp_volume(message.volume),
            muted: message.muted,
        })
    }

    /// The change as the agent takes it.
    pub fn to_control(&self) -> control::SetAppVolume {
        control::SetAppVolume {
            package_name: self.package_name.clone(),
            volume: self.volume,
            muted: self.muted,
        }
    }
}

/// How long either end of the outputs' channel waits for the other's handshake.
const PLAYER_HANDSHAKE: std::time::Duration = std::time::Duration::from_secs(10);

/// Serves the process that plays the guest's sound where that is not the service: the guest's
/// kernel's own process, which plays it as each app. That process has no use of the local API
/// and needs nothing of it beyond this, so the service gives it a channel of its own: after the
/// local API's handshake it sends the outputs now and every list after them as `AppAudio`, and
/// takes each `SetAppVolume` request the player sends when the user changes an app's volume in
/// the host's mixer, which it hands to `set`. Ends when either side closes, or when `watch`
/// ends with the guest's session. `valid_app` says which names are app names.
pub fn serve_player(
    mut connection: Box<dyn Connection>,
    build: &str,
    watch: AppAudioWatch,
    valid_app: fn(&str) -> bool,
    set: &(dyn Fn(&VolumeChange) + Sync),
    log: &(dyn Fn(&str) + Sync),
) {
    use dsx_protocol::host_api::{decode, local_hello, service_accept};
    use types::{envelope::Body, request, Role};
    let local = local_hello(Role::Service, build);
    if let Err(why) = service_accept(&mut *connection, &local, PLAYER_HANDSHAKE) {
        log(&format!(
            "app audio: the sound's player was turned away: {why}"
        ));
        return;
    }
    let (Some(mut sender), Ok(closer)) = (connection.try_clone_sender(), connection.closer())
    else {
        log("app audio: the sound's player cannot be sent to while it is heard");
        connection.close();
        return;
    };
    let bell = queue::Bell::new();
    watch.events.ring(&bell);
    let events = watch.events;
    let first = Body::AppAudio(streams_to_host_api(&watch.streams));
    std::thread::scope(|scope| {
        let ringing = bell.clone();
        let spawned = std::thread::Builder::new()
            .name("app audio to the player".into())
            .spawn_scoped(scope, move || {
                let mut out = |body| {
                    let envelope = types::Envelope { body: Some(body) };
                    sender
                        .send(&dsx_protocol::host_api::encode(&envelope))
                        .is_ok()
                };
                let mut seen = 0;
                let mut going = out(first);
                while going && ringing.wait(&mut seen) {
                    // Only the newest list matters: every list is whole.
                    let mut newest = None;
                    loop {
                        match events.try_recv() {
                            Ok(streams) => newest = Some(streams),
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            // The guest's session is over, and so is the channel.
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                going = false;
                                break;
                            }
                        }
                    }
                    if let Some(streams) = newest {
                        going &= out(Body::AppAudio(streams_to_host_api(&streams)));
                    }
                }
                closer.close();
            });
        if let Err(why) = spawned {
            log(&format!(
                "app audio: no thread to send the player the outputs: {why}"
            ));
            return;
        }
        loop {
            let frame = match connection.recv(None) {
                Ok(frame) => frame,
                Err(dsx_transport::TransportError::Timeout) => continue,
                Err(_) => break,
            };
            match decode(&frame).map(|envelope| envelope.body) {
                Ok(Some(Body::Request(types::Request {
                    body: Some(request::Body::SetAppVolume(change)),
                    ..
                }))) => match VolumeChange::from_host_api(change, valid_app) {
                    Ok(change) => set(&change),
                    Err(why) => log(&format!("app audio: the player sent {why}")),
                },
                Ok(_) => log("app audio: the player sent something other than a volume"),
                Err(why) => log(&format!(
                    "app audio: the player sent an unreadable frame: {why}"
                )),
            }
        }
        bell.close();
    });
    connection.close();
}

/// Follows the guest's outputs into `volumes` from the service ([`serve_player`]) over
/// `connection` until either side closes it, and sends the service each volume the user sets
/// on the host. While it waits nothing wakes: the lists come as the guest changes them, and
/// the volumes as the user sets them. Every output plays as the shared one again once the
/// channel ends.
pub fn follow_service(
    connection: Box<dyn Connection>,
    build: &str,
    volumes: &Arc<AppVolumes>,
    valid_app: fn(&str) -> bool,
    log: &(dyn Fn(&str) + Sync),
) {
    follow_service_telling(connection, build, volumes, valid_app, log, &|_| {});
}

/// [`follow_service`], telling `changed` of the outputs whose volume the guest changed, on a
/// host that has one volume for every program and gives it the guest's ([`OneVolume`]).
pub fn follow_service_telling(
    mut connection: Box<dyn Connection>,
    build: &str,
    volumes: &Arc<AppVolumes>,
    valid_app: fn(&str) -> bool,
    log: &(dyn Fn(&str) + Sync),
    changed: &(dyn Fn(&[AppStream]) + Sync),
) {
    use dsx_protocol::host_api::{client_connect, decode, encode, local_hello};
    use types::{envelope::Body, request, Role};
    let local = local_hello(Role::Client, build);
    if let Err(why) = client_connect(&mut *connection, &local, PLAYER_HANDSHAKE) {
        log(&format!(
            "app audio: the service did not take the sound's player: {why}"
        ));
        return;
    }
    let (Some(mut sender), Ok(closer)) = (connection.try_clone_sender(), connection.closer())
    else {
        log("app audio: the service cannot be sent to while it is heard");
        connection.close();
        return;
    };
    let changes = volumes.changes();
    let bell = queue::Bell::new();
    changes.ring(&bell);
    std::thread::scope(|scope| {
        let ringing = bell.clone();
        let spawned = std::thread::Builder::new()
            .name("app volumes to the service".into())
            .spawn_scoped(scope, move || {
                let mut seen = 0;
                let mut id = 0;
                while ringing.wait(&mut seen) {
                    // Only the newest change of each app goes: a slider being dragged makes
                    // many.
                    let mut latest: Vec<VolumeChange> = Vec::new();
                    for change in changes.try_iter() {
                        latest.retain(|known| known.package_name != change.package_name);
                        latest.push(change);
                    }
                    for change in latest {
                        id += 1;
                        let asked = Body::Request(types::Request {
                            id,
                            body: Some(request::Body::SetAppVolume(change.to_host_api())),
                        });
                        if sender
                            .send(&encode(&types::Envelope { body: Some(asked) }))
                            .is_err()
                        {
                            closer.close();
                            return;
                        }
                    }
                }
            });
        if let Err(why) = spawned {
            log(&format!(
                "app audio: no thread to send the service the volumes: {why}"
            ));
            return;
        }
        loop {
            let frame = match connection.recv(None) {
                Ok(frame) => frame,
                Err(dsx_transport::TransportError::Timeout) => continue,
                Err(_) => break,
            };
            match decode(&frame).map(|envelope| envelope.body) {
                Ok(Some(Body::AppAudio(list))) => {
                    let moved = volumes.update(streams_from_host_api(list, valid_app));
                    if !moved.is_empty() {
                        changed(&moved);
                    }
                }
                Ok(_) => log("app audio: the service sent something other than the outputs"),
                Err(why) => log(&format!(
                    "app audio: the service sent an unreadable frame: {why}"
                )),
            }
        }
        bell.close();
    });
    connection.close();
    volumes.forget();
}

/// The outputs now, and every list after them.
pub struct AppAudioWatch {
    pub streams: Vec<AppStream>,
    pub events: queue::Receiver<Vec<AppStream>>,
}

/// The session's copy of the agent's list, with who watches it.
#[derive(Default)]
pub struct AppAudioHub {
    streams: Vec<AppStream>,
    watchers: Vec<queue::Sender<Vec<AppStream>>>,
}

impl AppAudioHub {
    /// Takes the agent's new list and hands it to the watchers, unless nothing changed.
    pub fn apply(&mut self, streams: Vec<AppStream>) {
        if streams == self.streams {
            return;
        }
        self.streams = streams;
        let list = self.streams.clone();
        self.watchers
            .retain(|watcher| watcher.send(list.clone()).is_ok());
    }

    /// Empties the list, as when the guest stops.
    pub fn clear(&mut self) {
        self.apply(Vec::new());
    }

    /// The outputs now.
    pub fn streams(&self) -> Vec<AppStream> {
        self.streams.clone()
    }

    /// The outputs now, and a receiver of every list after them.
    pub fn watch(&mut self) -> AppAudioWatch {
        let (tx, events) = queue::channel();
        self.watchers.push(tx);
        AppAudioWatch {
            streams: self.streams(),
            events,
        }
    }
}

/// One output as the platform that plays it knows it, and the revision it was last changed
/// at.
struct Known {
    app: AppStream,
    revision: u64,
}

#[derive(Default)]
struct VolumesState {
    streams: BTreeMap<String, Known>,
    revision: u64,
    /// Whether the guest's list has arrived since the watch started.
    listed: bool,
}

/// The platform's view of what each output plays and how loud: the guest's latest list, and
/// the volumes the user set on the host since. The platform's player hears of each change
/// ([`AppVolumes::listen`]), reads it for its output then ([`AppVolumes::app_of`]), and opens
/// its session as the app, or sets the session's volume, when the revision changed. Nothing
/// reads it on a timer.
pub struct AppVolumes {
    state: Mutex<VolumesState>,
    changes: Mutex<Option<queue::Sender<VolumeChange>>>,
    listeners: Mutex<Vec<(u64, Listener)>>,
    next_listener: AtomicU64,
}

/// What a player gives [`AppVolumes::listen`].
type Listener = Arc<dyn Fn() + Send + Sync>;

/// A player's hearing of the changes of an [`AppVolumes`]; dropping it ends it.
pub struct VolumesListener {
    volumes: Arc<AppVolumes>,
    id: u64,
}

impl Drop for VolumesListener {
    fn drop(&mut self) {
        lock(&self.volumes.listeners).retain(|(id, _)| *id != self.id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Default for AppVolumes {
    fn default() -> Self {
        AppVolumes {
            state: Mutex::new(VolumesState::default()),
            changes: Mutex::new(None),
            listeners: Mutex::new(Vec::new()),
            next_listener: AtomicU64::new(0),
        }
    }
}

impl AppVolumes {
    pub fn new() -> Arc<AppVolumes> {
        Arc::new(AppVolumes::default())
    }

    fn state(&self) -> MutexGuard<'_, VolumesState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Calls `changed` after each change of what an output plays or how loud, until the
    /// returned listener is dropped. It is called on the thread that made the change, so it
    /// only wakes the player.
    pub fn listen(
        self: &Arc<AppVolumes>,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> VolumesListener {
        let id = self.next_listener.fetch_add(1, Ordering::Relaxed);
        lock(&self.listeners).push((id, Arc::new(changed)));
        VolumesListener {
            volumes: Arc::clone(self),
            id,
        }
    }

    /// Tells every listener that the revision moved.
    fn tell(&self) {
        let listeners: Vec<Listener> = lock(&self.listeners)
            .iter()
            .map(|(_, listener)| Arc::clone(listener))
            .collect();
        for listener in listeners {
            listener();
        }
    }

    /// Where the volumes the user sets on the host go from now on. Each one goes once.
    pub fn changes(&self) -> queue::Receiver<VolumeChange> {
        let (tx, rx) = queue::channel();
        *self.changes.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        rx
    }

    /// Takes the guest's whole list. Returns the outputs whose volume or mute the guest
    /// changed, on outputs that play the same app as before: those are the guest's own changes
    /// (an app set its volume, or a volume key was pressed). The first list after a watch
    /// starts changes nothing that way, since nothing came before it.
    pub fn update(&self, streams: Vec<AppStream>) -> Vec<AppStream> {
        let mut guard = self.state();
        let state = &mut *guard;
        let before = state.revision;
        let listed = state.listed;
        state.listed = true;
        let mut changed = Vec::new();
        let names: Vec<String> = streams.iter().map(|s| s.stream.clone()).collect();
        for app in streams {
            let revision = state.revision + 1;
            match state.streams.get_mut(&app.stream) {
                Some(known) if known.app == app => {}
                Some(known) => {
                    if listed && known.app.same_app(&app) && !known.app.same_volume(&app) {
                        changed.push(app.clone());
                    }
                    known.app = app;
                    known.revision = revision;
                    state.revision = revision;
                }
                None => {
                    state
                        .streams
                        .insert(app.stream.clone(), Known { app, revision });
                    state.revision = revision;
                }
            }
        }
        let gone: Vec<String> = state
            .streams
            .keys()
            .filter(|name| !names.contains(name))
            .cloned()
            .collect();
        for name in gone {
            state.streams.remove(&name);
            state.revision += 1;
        }
        let moved = state.revision != before;
        drop(guard);
        if moved {
            self.tell();
        }
        changed
    }

    /// Forgets the list, as when the watch of it ended. Each output plays as the shared one
    /// until the next list.
    pub fn forget(&self) {
        let mut state = self.state();
        let moved = !state.streams.is_empty();
        if moved {
            state.streams.clear();
            state.revision += 1;
        }
        state.listed = false;
        drop(state);
        if moved {
            self.tell();
        }
    }

    /// What `stream` plays and its volume, and the revision to compare with the next time. An
    /// output the guest has not listed plays as the shared one at full volume, under revision
    /// 0.
    pub fn app_of(&self, stream: &str) -> (AppStream, u64) {
        let state = self.state();
        match state.streams.get(stream) {
            Some(known) => (known.app.clone(), known.revision),
            None => (AppStream::unknown(stream), 0),
        }
    }

    /// Every output known now.
    pub fn streams(&self) -> Vec<AppStream> {
        self.state()
            .streams
            .values()
            .map(|known| known.app.clone())
            .collect()
    }

    /// The user set `stream`'s volume or mute in the host's own mixer. It is kept as that
    /// output's volume, and goes to the guest unless it is what the guest already has (a
    /// change the platform made itself, coming back). Returns whether it went.
    pub fn host_changed(&self, stream: &str, volume: f32, muted: bool) -> bool {
        let volume = clamp_volume(volume);
        let change = {
            let mut state = self.state();
            let Some(known) = state.streams.get_mut(stream) else {
                // The guest has not said what plays there; there is nobody to tell.
                return false;
            };
            if same_volume(known.app.volume, volume) && known.app.muted == muted {
                return false;
            }
            // Kept without a new revision: the platform's session already has it.
            known.app.volume = volume;
            known.app.muted = muted;
            VolumeChange {
                package_name: known.app.package_name.clone(),
                volume,
                muted,
            }
        };
        let changes = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        match changes.as_ref() {
            Some(tx) => tx.send(change).is_ok(),
            None => false,
        }
    }
}

/// A session identity for an app's sound that stays the same for the app across runs: the
/// first 16 bytes of SHA-256 over a prefix of the subsystem's (`subsystem`, its short
/// lower-case name) and the package name (none for the shared output). A host that remembers
/// a session's place in its mixer by an identity keeps it.
pub fn session_id(subsystem: &str, package_name: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(subsystem.as_bytes());
    hasher.update(b" app audio session\0");
    hasher.update(package_name.as_bytes());
    let digest = hasher.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    // An RFC 4122 identity of the name-based kind, so a host that checks the form takes it.
    id[6] = (id[6] & 0x0f) | 0x50;
    id[8] = (id[8] & 0x3f) | 0x80;
    id
}

/// The host's one volume and mute, for a host that has no volume of its own for each program,
/// as the host last saw or set them. The guest's sound then has the host's volume and nothing
/// else: a change the guest makes to an app's volume moves the host's volume
/// ([`OneVolume::guest_changed`]), and a change the user makes to the host's volume becomes
/// every app's volume ([`OneVolume::seen`]).
#[derive(Debug, Default)]
pub struct OneVolume {
    last: Option<(f32, bool)>,
}

fn same(a: (f32, bool), b: (f32, bool)) -> bool {
    same_volume(a.0, b.0) && a.1 == b.1
}

impl OneVolume {
    /// The guest changed the volume of the apps in `changed`: the volume and mute the host
    /// takes, the last of them, unless it has them already.
    pub fn guest_changed(&mut self, changed: &[AppStream]) -> Option<(f32, bool)> {
        let app = changed.last()?;
        let wanted = (app.volume, app.muted);
        if self.last.is_some_and(|last| same(last, wanted)) {
            return None;
        }
        self.last = Some(wanted);
        Some(wanted)
    }

    /// The host's volume and mute read now. True when the user changed them since the host
    /// last saw or set them; the first reading is where things stand, not a change.
    pub fn seen(&mut self, now: (f32, bool)) -> bool {
        match self.last {
            Some(last) if same(last, now) => false,
            Some(_) => {
                self.last = Some(now);
                true
            }
            None => {
                self.last = Some(now);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_volume_app(volume: f32, muted: bool) -> AppStream {
        AppStream {
            stream: "app 0".into(),
            package_name: "com.example.music".into(),
            app_label: "Music".into(),
            volume,
            muted,
        }
    }

    #[test]
    fn fr26_the_macs_volume_moves_only_when_android_changes_an_apps_volume() {
        let app = one_volume_app;
        let mut one = OneVolume::default();
        // Nothing the guest did yet: the first reading is where the host stands.
        assert!(!one.seen((0.3, false)));
        assert_eq!(one.guest_changed(&[]), None);
        // An app set its volume: the host takes it, once.
        assert_eq!(one.guest_changed(&[app(0.6, false)]), Some((0.6, false)));
        assert_eq!(one.guest_changed(&[app(0.6, false)]), None);
        // The host's own change, read back, is no change of the user's.
        assert!(!one.seen((0.6, false)));
        // The user turned the host down: every app in the guest takes it.
        assert!(one.seen((0.2, false)));
        assert!(!one.seen((0.2, false)));
        assert!(one.seen((0.2, true)));
    }

    /// An app name as a guest's might be: letters, digits, `_` and `.`.
    fn app_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 255
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
    }

    fn checked(message: control::AppAudio) -> Vec<AppStream> {
        checked_streams(message, app_name)
    }

    fn entry(stream: &str, package: &str, volume: f32) -> control::AppAudioStream {
        control::AppAudioStream {
            stream: stream.into(),
            package_name: package.into(),
            app_label: if package.is_empty() {
                String::new()
            } else {
                "Music".into()
            },
            volume,
            muted: false,
        }
    }

    #[test]
    fn fr26_a_bad_output_is_dropped_and_a_volume_is_brought_into_range() {
        let streams = checked(control::AppAudio {
            streams: vec![
                entry("app 0", "com.example.music", 1.5),
                entry("app 1", "bad name", 0.5),
                entry("../x", "com.example.other", 0.5),
                entry("app 0", "com.example.again", 0.5),
                entry(PRIMARY_STREAM, "", -1.0),
                entry("app 2", "com.example.nan", f32::NAN),
            ],
        });
        assert_eq!(streams.len(), 3);
        assert_eq!(streams[0].volume, 1.0);
        assert_eq!(streams[0].package_name, "com.example.music");
        assert_eq!(streams[1].volume, 0.0);
        assert!(streams[1].is_shared());
        assert_eq!(streams[1].name_shown("Subsystem"), "Subsystem");
        assert_eq!(streams[2].volume, 1.0);
    }

    #[test]
    fn fr26_the_list_is_cut_to_the_limit() {
        let streams = checked(control::AppAudio {
            streams: (0..MAX_STREAMS + 4)
                .map(|i| entry(&format!("app {i}"), "com.example.music", 1.0))
                .collect(),
        });
        assert_eq!(streams.len(), MAX_STREAMS);
    }

    #[test]
    fn fr26_a_player_hears_each_change_of_its_volumes_and_nothing_else() {
        use std::sync::atomic::AtomicUsize;
        let volumes = AppVolumes::new();
        let heard = Arc::new(AtomicUsize::new(0));
        let listener = {
            let heard = Arc::clone(&heard);
            volumes.listen(move || {
                heard.fetch_add(1, Ordering::SeqCst);
            })
        };
        let list = checked(control::AppAudio {
            streams: vec![entry("app 0", "com.example.music", 0.5)],
        });
        volumes.update(list.clone());
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        // The same list again changes nothing, so the player is not woken.
        volumes.update(list);
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        volumes.update(checked(control::AppAudio {
            streams: vec![entry("app 0", "com.example.music", 0.25)],
        }));
        assert_eq!(heard.load(Ordering::SeqCst), 2);
        volumes.forget();
        assert_eq!(heard.load(Ordering::SeqCst), 3);
        drop(listener);
        volumes.update(checked(control::AppAudio {
            streams: vec![entry("app 1", "com.example.video", 1.0)],
        }));
        assert_eq!(heard.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn fr26_the_hub_tells_watchers_of_changes_only() {
        let mut hub = AppAudioHub::default();
        let watch = hub.watch();
        assert!(watch.streams.is_empty());
        let list = checked(control::AppAudio {
            streams: vec![entry("app 0", "com.example.music", 0.5)],
        });
        hub.apply(list.clone());
        hub.apply(list.clone());
        assert_eq!(watch.events.try_recv().unwrap(), list);
        assert!(watch.events.try_recv().is_err());
        hub.clear();
        assert!(watch.events.try_recv().unwrap().is_empty());
    }

    #[test]
    fn fr26_an_unlisted_output_plays_as_the_shared_one_at_full_volume() {
        let volumes = AppVolumes::default();
        let (app, revision) = volumes.app_of("app 3");
        assert!(app.is_shared());
        assert_eq!(app.volume, 1.0);
        assert_eq!(revision, 0);
    }

    #[test]
    fn fr26_the_guests_change_of_volume_is_told_apart_from_a_new_app() {
        let volumes = AppVolumes::default();
        let list = |package: &str, volume: f32| {
            checked(control::AppAudio {
                streams: vec![entry("app 0", package, volume)],
            })
        };
        // The first list is where things stand, not a change.
        assert!(volumes.update(list("com.example.music", 0.5)).is_empty());
        let (_, first) = volumes.app_of("app 0");
        // The guest changed the app's volume.
        let changed = volumes.update(list("com.example.music", 0.25));
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].volume, 0.25);
        let (app, second) = volumes.app_of("app 0");
        assert!(second > first);
        assert_eq!(app.volume, 0.25);
        // Another app on the output is not a change of volume.
        assert!(volumes.update(list("com.example.video", 1.0)).is_empty());
        // The output gone: it plays as the shared one again.
        volumes.update(Vec::new());
        assert!(volumes.app_of("app 0").0.is_shared());
    }

    #[test]
    fn fr26_a_volume_set_on_the_host_goes_to_the_guest_once() {
        let volumes = AppVolumes::default();
        let changes = volumes.changes();
        volumes.update(checked(control::AppAudio {
            streams: vec![entry("app 0", "com.example.music", 0.5)],
        }));
        let (_, revision) = volumes.app_of("app 0");
        // What the guest already has is the platform's own change coming back.
        assert!(!volumes.host_changed("app 0", 0.502, false));
        assert!(volumes.host_changed("app 0", 0.8, false));
        assert_eq!(
            changes.try_recv().unwrap(),
            VolumeChange {
                package_name: "com.example.music".into(),
                volume: 0.8,
                muted: false,
            }
        );
        // Kept, without a revision the session would apply again.
        let (app, after) = volumes.app_of("app 0");
        assert_eq!(app.volume, 0.8);
        assert_eq!(after, revision);
        assert!(volumes.host_changed("app 0", 0.8, true));
        assert!(changes.try_recv().unwrap().muted);
        // An output the guest has not listed has nobody to tell.
        assert!(!volumes.host_changed("app 5", 0.3, false));
        // The guest's echo of the host's change is no change of its own.
        let echo = volumes.update(checked(control::AppAudio {
            streams: vec![control::AppAudioStream {
                muted: true,
                ..entry("app 0", "com.example.music", 0.8)
            }],
        }));
        assert!(echo.is_empty());
    }

    #[test]
    fn fr26_an_apps_session_identity_stays_the_same() {
        assert_eq!(
            session_id("subsystem", "com.example.music"),
            session_id("subsystem", "com.example.music")
        );
        assert_ne!(
            session_id("subsystem", "com.example.music"),
            session_id("subsystem", "")
        );
        assert_eq!(session_id("subsystem", "x")[6] >> 4, 5);
    }

    #[test]
    fn fr26_a_change_from_the_local_api_is_checked() {
        assert!(VolumeChange::from_host_api(
            types::SetAppVolume {
                package_name: "bad name".into(),
                volume: 0.5,
                muted: false,
            },
            app_name
        )
        .is_err());
        let change = VolumeChange::from_host_api(
            types::SetAppVolume {
                package_name: String::new(),
                volume: 7.0,
                muted: true,
            },
            app_name,
        )
        .unwrap();
        assert_eq!(change.volume, 1.0);
        assert_eq!(change.to_control().package_name, "");
    }
}
