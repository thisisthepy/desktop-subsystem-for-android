//! The guest's sound on the user's default output device, through WASAPI. The guest's
//! microphone, the default capture device, is in [`microphone`].
//!
//! The program that plays it runs in the user's session, so the sound plays where the user
//! hears it. Each stream of the audio port gets a shared-mode client of the default output
//! device in the stream's own format (48 kHz, 16-bit, the speakers the guest plays, stereo up
//! to 7.1); Windows converts to the device's mix format and mixes it with every other program.
//! A thread per stream fills the device's buffer each time the device asks, from the stream's
//! jitter buffer, and never waits on the guest. When the user picks another default device, or
//! the device goes away, Windows says so (`IMMNotificationClient`) and the stream moves to the
//! new default at once; with no device to play on, it waits for Windows to report one. Nothing
//! here wakes on a timer.
//!
//! The guest plays the speakers of the default device's mix format, up to 7.1. A watch of them
//! ([`AudioDevice::watch_output`]) reads them again each time Windows reports that the default
//! device changed or a device's format did (`PKEY_AudioEngine_DeviceFormat`).
//!
//! Windows' volume mixer is the only volume the guest's sound has: the guest sends every
//! output at full scale. Each output's client is in an audio session of the app it plays
//! ([`AppVolumes`]). The session's identity comes from the app's package, so the mixer keeps
//! one line for the app across runs, and the line has the app's name and the icon of the app's
//! own window program ([`MixerNames`]). The session plays at the volume the guest gives the
//! app, and takes a new one when the app sets its volume or a volume key is pressed in the
//! guest. A volume or a mute the user sets on the line is heard through the session's events
//! and goes back to the guest. A change of what an output plays, or of its volume, wakes its
//! thread ([`AppVolumes::listen`]).
//! The guest's shared output, which every sound of an app without an output of its own plays
//! on, is the subsystem's line.

// The guest's microphone: the default capture device.
#[path = "audio/microphone.mingw.rs"]
pub mod microphone;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::app_audio::{session_id, AppStream, AppVolumes};
use crate::audio::{
    AudioDevice, CaptureSink, DeviceFormat, OutputWatch, Playback, Recording, Renderer, SampleType,
    SharedBuffer, SpeakerLayout, SpeakerSink, CHANNELS, SAMPLE_RATE,
};
use windows::core::{implement, BOOL, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    eConsole, eRender, AudioSessionDisconnectReason, AudioSessionState, EDataFlow, ERole,
    IAudioClient, IAudioRenderClient, IAudioSessionControl, IAudioSessionEvents,
    IAudioSessionEvents_Impl, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, ISimpleAudioVolume, MMDeviceEnumerator,
    PKEY_AudioEngine_DeviceFormat, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};

/// The guest's microphone format.
pub(super) const FORMAT: DeviceFormat = DeviceFormat {
    sample_rate: SAMPLE_RATE,
    channels: CHANNELS,
    sample: SampleType::I16,
};

/// `WAVE_FORMAT_EXTENSIBLE`: a format that names its channels' speakers.
const WAVE_FORMAT_EXTENSIBLE: u32 = 0xfffe;

/// `KSDATAFORMAT_SUBTYPE_PCM`: integer PCM in a `WAVEFORMATEXTENSIBLE`.
const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

/// The device buffer each client asks for: 20 ms, in 100 ns units.
const BUFFER_DURATION: i64 = 20 * 10_000;

/// The context the host's own changes of a session carry, so the session's events
/// tell them apart from the user's.
const OWN_CHANGE: GUID = GUID::from_u128(0x3c1f5a2e_8d47_4b6a_9e0f_d5a17c2b6e94);

/// What Windows' volume mixer shows for the guest's outputs, as the subsystem names them.
#[derive(Debug, Clone, Copy)]
pub struct MixerNames {
    /// The name of the line the guest's shared output plays on: the subsystem's own
    /// ([`AppStream::name_shown`]).
    pub shared_label: &'static str,
    /// What each app's session identity is made from beside the app's package
    /// ([`session_id`]), so a line keeps its identity across runs.
    pub session_prefix: &'static str,
    /// The program an app's line shows the icon of, from the app's package and label; `None`
    /// when the app has none, and the line shows this program's own icon.
    pub program: fn(package: &str, label: &str) -> Option<PathBuf>,
    /// The resource ID of the icon group in that program.
    pub icon_group: u16,
}

/// The user's default output device, and their default capture device for the guest's
/// microphone.
pub struct DefaultOutput {
    log: Arc<dyn Fn(&str) + Send + Sync>,
    volumes: Arc<AppVolumes>,
    names: MixerNames,
}

impl DefaultOutput {
    /// Plays on the default output device, each output as the app `volumes` says it plays,
    /// under the lines `names` gives; `log` takes lines for the host's log.
    pub fn new(
        log: Arc<dyn Fn(&str) + Send + Sync>,
        volumes: Arc<AppVolumes>,
        names: MixerNames,
    ) -> DefaultOutput {
        DefaultOutput {
            log,
            volumes,
            names,
        }
    }
}

struct WasapiPlayback {
    stop: Arc<AtomicBool>,
    wake: Arc<Wake>,
    device_frames: Arc<AtomicU32>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Playback for WasapiPlayback {
    fn device_frames(&self) -> u32 {
        self.device_frames.load(Ordering::Relaxed)
    }
}

impl Drop for WasapiPlayback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl AudioDevice for DefaultOutput {
    fn play(&self, name: &str, source: SharedBuffer) -> Result<Box<dyn Playback>, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Wake::new()?;
        let device_frames = Arc::new(AtomicU32::new(0));
        let (opened_tx, opened_rx) = mpsc::channel();
        let thread = {
            let stop = Arc::clone(&stop);
            let wake = Arc::clone(&wake);
            let device_frames = Arc::clone(&device_frames);
            let log = Arc::clone(&self.log);
            let volumes = Arc::clone(&self.volumes);
            let names = self.names;
            let name = name.to_string();
            thread::Builder::new()
                .name("audio-render".into())
                .spawn(move || {
                    let stream = Stream {
                        name: &name,
                        volumes: &volumes,
                        names: &names,
                        log: &*log,
                    };
                    render(&stream, source, &stop, &wake, &device_frames, opened_tx)
                })
                .map_err(|e| format!("no thread to play on: {e}"))?
        };
        let playback = WasapiPlayback {
            stop,
            wake,
            device_frames,
            thread: Some(thread),
        };
        // The first device either opens or says why not. Later failures are the thread's to
        // recover from.
        match opened_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Box::new(playback)),
            Ok(Err(why)) => Err(why),
            Err(_) => Err("the default output device did not open in time".into()),
        }
    }

    fn record(&self, name: &str, sink: CaptureSink) -> Result<Box<dyn Recording>, String> {
        microphone::record(name, sink, Arc::clone(&self.log))
    }

    fn output_speakers(&self) -> SpeakerLayout {
        let read = || -> Result<SpeakerLayout, String> {
            let _com = Com::enter()?;
            // SAFETY: COM is entered on this thread.
            let enumerator: IMMDeviceEnumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                    .map_err(|e| format!("the audio devices cannot be listed: {e}"))?;
            default_speakers(&enumerator)
        };
        read().unwrap_or_else(|e| {
            (self.log)(&format!(
                "audio: the output device's speakers cannot be read, so the guest plays stereo: \
                 {e}"
            ));
            SpeakerLayout::STEREO
        })
    }

    fn watch_output(&self, changed: SpeakerSink) -> Result<Box<dyn OutputWatch>, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Wake::new()?;
        let (started_tx, started_rx) = mpsc::channel();
        let thread = {
            let stop = Arc::clone(&stop);
            let wake = Arc::clone(&wake);
            let log = Arc::clone(&self.log);
            thread::Builder::new()
                .name("dsa-audio-speakers".into())
                .spawn(move || watch_speakers(&changed, &stop, &wake, &*log, started_tx))
                .map_err(|e| format!("no thread to watch the output device on: {e}"))?
        };
        let watch = SpeakerWatch {
            stop,
            wake,
            thread: Some(thread),
        };
        // The watch is registered before this returns, so no change after it is missed.
        match started_rx.recv() {
            Ok(Ok(())) => Ok(Box::new(watch)),
            Ok(Err(why)) => Err(why),
            Err(_) => Err("the watch of the output device ended before it started".into()),
        }
    }
}

/// The speakers of the default output device's mix format: its channel mask, or the usual
/// speakers for its channel count when the format names none.
fn default_speakers(enumerator: &IMMDeviceEnumerator) -> Result<SpeakerLayout, String> {
    let device = default_device(enumerator)?;
    // SAFETY: activating the device's audio client on this thread's COM.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| format!("the default output device has no audio client: {e}"))?;
    // SAFETY: an activated client; the format is freed below.
    let format = unsafe { client.GetMixFormat() }
        .map_err(|e| format!("the default output device has no mix format: {e}"))?;
    if format.is_null() {
        return Err("the default output device has no mix format".into());
    }
    // SAFETY: GetMixFormat returned a valid WAVEFORMATEX, followed by the rest of a
    // WAVEFORMATEXTENSIBLE when its tag says so; read unaligned, as Windows packs them.
    let speakers = unsafe {
        let base = std::ptr::read_unaligned(format);
        if u32::from(base.wFormatTag) == WAVE_FORMAT_EXTENSIBLE
            && usize::from(base.cbSize)
                >= std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>()
        {
            let extensible = std::ptr::read_unaligned(format as *const WAVEFORMATEXTENSIBLE);
            if extensible.dwChannelMask != 0 {
                SpeakerLayout::from_mask(extensible.dwChannelMask)
            } else {
                SpeakerLayout::positional(base.nChannels)
            }
        } else {
            SpeakerLayout::positional(base.nChannels)
        }
    };
    // SAFETY: GetMixFormat's format, allocated with the COM allocator.
    unsafe { CoTaskMemFree(Some(format as *const _)) };
    Ok(speakers)
}

/// A watch of the default output device's speakers; dropping it ends its thread.
struct SpeakerWatch {
    stop: Arc<AtomicBool>,
    wake: Arc<Wake>,
    thread: Option<thread::JoinHandle<()>>,
}

impl OutputWatch for SpeakerWatch {}

impl Drop for SpeakerWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Sleeps until Windows reports a change of the output devices (the default device, a
/// device's state or its format), then gives `changed` the default device's speakers. Nothing
/// wakes it but those reports and its stop.
fn watch_speakers(
    changed: &SpeakerSink,
    stop: &AtomicBool,
    wake: &Arc<Wake>,
    log: &(dyn Fn(&str) + Send + Sync),
    started: mpsc::Sender<Result<(), String>>,
) {
    let begin = || -> Result<(Com, IMMDeviceEnumerator, EndpointWatch), String> {
        let com = Com::enter()?;
        // SAFETY: COM is entered on this thread.
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|e| format!("the audio devices cannot be listed: {e}"))?;
        let devices = EndpointWatch::start_with_formats(&enumerator, eRender, wake)?;
        Ok((com, enumerator, devices))
    };
    // Dropped in reverse: the watch, the enumerator, then COM.
    let (_com, enumerator, devices) = match begin() {
        Ok(parts) => {
            let _ = started.send(Ok(()));
            parts
        }
        Err(why) => {
            let _ = started.send(Err(why));
            return;
        }
    };
    loop {
        wake.wait();
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if devices.changed() {
            match default_speakers(&enumerator) {
                Ok(speakers) => changed(speakers),
                // No output device now: the next report brings one.
                Err(e) => log(&format!("audio: the output device's speakers: {e}")),
            }
        }
    }
    drop(devices);
}

/// COM on this thread, for as long as it lives.
pub(super) struct Com;

impl Com {
    pub(super) fn enter() -> Result<Com, String> {
        // SAFETY: initialises COM for this thread; undone on drop.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|e| format!("COM did not start: {e}"))?;
        Ok(Com)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: balances the successful CoInitializeEx of this thread.
        unsafe { CoUninitialize() };
    }
}

/// An event the device sets each time it wants more sound.
pub(super) struct Event(pub(super) windows_sys::Win32::Foundation::HANDLE);

impl Event {
    pub(super) fn new() -> Result<Event, String> {
        // SAFETY: an unnamed auto-reset event with default security.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(format!(
                "no event for the device: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Event(handle))
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle CreateEventW returned, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// An event a stream's thread waits on beside its device's, set when the thread has something
/// to do that the device does not signal: the stream stops, Windows reports a change of the
/// audio devices, or what the output plays changed. The reason is in a flag beside it.
pub(super) struct Wake(Event);

// SAFETY: an event handle may be set and waited on from any thread.
unsafe impl Send for Wake {}
// SAFETY: as above; setting it takes no exclusive access.
unsafe impl Sync for Wake {}

impl Wake {
    pub(super) fn new() -> Result<Arc<Wake>, String> {
        Ok(Arc::new(Wake(Event::new()?)))
    }

    pub(super) fn set(&self) {
        // SAFETY: a valid event handle this struct owns.
        unsafe { SetEvent((self.0).0) };
    }

    /// Sleeps until the event is set.
    pub(super) fn wait(&self) {
        // SAFETY: a valid event handle this struct owns.
        unsafe { WaitForSingleObject((self.0).0, INFINITE) };
    }
}

/// What a stream's wait ended on.
pub(super) enum Woken {
    /// The device wants sound, or has some.
    Device,
    /// The stream's [`Wake`]: look at the flags.
    Wake,
}

/// Sleeps until the device's event or the stream's wake is set, with no time limit: a device
/// that went away is reported through the wake by Windows' notification of the change.
pub(super) fn wait_either(device: &Event, wake: &Wake) -> Woken {
    // The wake first, so it is never held back by a device that signals at every period.
    let handles = [(wake.0).0, device.0];
    // SAFETY: two valid event handles that outlive the call.
    let which = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
    if which == WAIT_OBJECT_0 {
        Woken::Wake
    } else {
        Woken::Device
    }
}

/// Windows' reports of a change to the audio devices of one direction: the default device
/// changed, or a device came, went, or was turned on or off, and, for a watch of the output's
/// speakers, a device's format changed. Each sets a flag and the stream's wake.
#[implement(IMMNotificationClient)]
struct EndpointNotices {
    flow: EDataFlow,
    /// Whether a change of a device's format (`PKEY_AudioEngine_DeviceFormat`) counts.
    formats: bool,
    changed: Arc<AtomicBool>,
    wake: Arc<Wake>,
}

impl EndpointNotices {
    fn report(&self) {
        self.changed.store(true, Ordering::SeqCst);
        self.wake.set();
    }
}

impl IMMNotificationClient_Impl for EndpointNotices_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        self.report();
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.report();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.report();
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == self.flow && role == eConsole {
            self.report();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, key: &PROPERTYKEY) -> windows::core::Result<()> {
        // The user picked another speaker setup or format for a device ("Configure speakers",
        // the device's advanced format). Only that key: Windows reports many others.
        if self.formats
            && key.fmtid == PKEY_AudioEngine_DeviceFormat.fmtid
            && key.pid == PKEY_AudioEngine_DeviceFormat.pid
        {
            self.report();
        }
        Ok(())
    }
}

/// A stream's hearing of Windows' reports of a change to the audio devices; dropping it ends
/// it.
pub(super) struct EndpointWatch {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    changed: Arc<AtomicBool>,
}

impl EndpointWatch {
    pub(super) fn start(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        wake: &Arc<Wake>,
    ) -> Result<EndpointWatch, String> {
        EndpointWatch::register(enumerator, flow, false, wake)
    }

    /// As [`EndpointWatch::start`], and a change of a device's format counts too.
    fn start_with_formats(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        wake: &Arc<Wake>,
    ) -> Result<EndpointWatch, String> {
        EndpointWatch::register(enumerator, flow, true, wake)
    }

    fn register(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        formats: bool,
        wake: &Arc<Wake>,
    ) -> Result<EndpointWatch, String> {
        let changed = Arc::new(AtomicBool::new(false));
        let client: IMMNotificationClient = EndpointNotices {
            flow,
            formats,
            changed: Arc::clone(&changed),
            wake: Arc::clone(wake),
        }
        .into();
        // SAFETY: an enumerator of this thread's COM and a client it may call from any thread.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }
            .map_err(|e| format!("Windows does not report changes of the audio devices: {e}"))?;
        Ok(EndpointWatch {
            enumerator: enumerator.clone(),
            client,
            changed,
        })
    }

    /// Whether Windows reported a change since the last call.
    pub(super) fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::SeqCst)
    }
}

impl Drop for EndpointWatch {
    fn drop(&mut self) {
        // SAFETY: the client this watch registered, on the same enumerator.
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.client)
        };
    }
}

/// Whether the client's device is no longer the default of `flow`: another is, or there is
/// none.
pub(super) fn moved_from(enumerator: &IMMDeviceEnumerator, flow: EDataFlow, id: &str) -> bool {
    // SAFETY: an enumerator of this thread's COM.
    match unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) } {
        Ok(device) => device_id(&device).map(|now| now != id).unwrap_or(true),
        Err(_) => true,
    }
}

/// The audio session an output plays in, as its app: its name and icon in the volume mixer,
/// its volume, and the events that tell of the user's changes.
struct Session {
    control: IAudioSessionControl,
    volume: ISimpleAudioVolume,
    events: IAudioSessionEvents,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the events this session registered, on this thread's COM.
        let _ = unsafe {
            self.control
                .UnregisterAudioSessionNotification(&self.events)
        };
    }
}

impl Session {
    /// Sets the session's volume and mute to what the guest gives the app.
    fn apply(&self, app: &AppStream) {
        // SAFETY: the session's volume, on this thread's COM, with the host's context.
        unsafe {
            let _ = self.volume.SetMasterVolume(app.volume, &OWN_CHANGE);
            let _ = self.volume.SetMute(app.muted, &OWN_CHANGE);
        }
    }
}

/// Hears the user's changes of a session's volume and mute in the volume mixer.
#[implement(IAudioSessionEvents)]
struct SessionEvents {
    stream: String,
    volumes: Arc<AppVolumes>,
}

impl IAudioSessionEvents_Impl for SessionEvents_Impl {
    fn OnDisplayNameChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnIconPathChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnSimpleVolumeChanged(
        &self,
        volume: f32,
        muted: BOOL,
        context: *const GUID,
    ) -> windows::core::Result<()> {
        // SAFETY: Windows passes the change's context, or null for none.
        let own = !context.is_null() && unsafe { *context } == OWN_CHANGE;
        if !own {
            self.volumes
                .host_changed(&self.stream, volume, muted.as_bool());
        }
        Ok(())
    }

    fn OnChannelVolumeChanged(
        &self,
        _: u32,
        _: *const f32,
        _: u32,
        _: *const GUID,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnGroupingParamChanged(&self, _: *const GUID, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnStateChanged(&self, _: AudioSessionState) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnSessionDisconnected(&self, _: AudioSessionDisconnectReason) -> windows::core::Result<()> {
        Ok(())
    }
}

/// The session identity of `app`: one for each app, and one for the subsystem's shared
/// output.
fn session_guid(app: &AppStream, names: &MixerNames) -> GUID {
    GUID::from_u128(u128::from_be_bytes(session_id(
        names.session_prefix,
        &app.package_name,
    )))
}

/// The icon the volume mixer shows for `app`: the icon of the app's own window program, as
/// Windows names a resource of a file (`path,-id`), else this program's own.
fn icon_path(app: &AppStream, names: &MixerNames) -> String {
    let own = std::env::current_exe()
        .map(|path| format!("{},0", path.display()))
        .unwrap_or_default();
    if app.is_shared() {
        return own;
    }
    let program: Option<PathBuf> = (names.program)(&app.package_name, &app.app_label);
    match program {
        Some(path) if path.is_file() => {
            format!("{},-{}", path.display(), names.icon_group)
        }
        _ => own,
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Gives `client`'s session the app's name, icon and volume, and hears the user's changes.
fn open_session(
    client: &IAudioClient,
    app: &AppStream,
    stream: &Stream,
) -> Result<Session, String> {
    // SAFETY: an initialised client of this thread's COM.
    let control: IAudioSessionControl =
        unsafe { client.GetService() }.map_err(|e| format!("the session has no controls: {e}"))?;
    // SAFETY: an initialised client of this thread's COM.
    let volume: ISimpleAudioVolume =
        unsafe { client.GetService() }.map_err(|e| format!("the session has no volume: {e}"))?;
    let name = wide(app.name_shown(stream.names.shared_label));
    let icon = wide(&icon_path(app, stream.names));
    // SAFETY: NUL-terminated strings that outlive the calls, and the host's context.
    unsafe {
        let _ = control.SetDisplayName(PCWSTR(name.as_ptr()), &OWN_CHANGE);
        let _ = control.SetIconPath(PCWSTR(icon.as_ptr()), &OWN_CHANGE);
    }
    let events: IAudioSessionEvents = SessionEvents {
        stream: stream.name.to_string(),
        volumes: Arc::clone(stream.volumes),
    }
    .into();
    // SAFETY: events that live as long as the session, which unregisters them when it goes.
    unsafe { control.RegisterAudioSessionNotification(&events) }
        .map_err(|e| format!("the session tells nothing of its volume: {e}"))?;
    let session = Session {
        control,
        volume,
        events,
    };
    session.apply(app);
    Ok(session)
}

/// One shared-mode client of one device, started.
struct Client {
    id: String,
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    event: Event,
    /// What the client plays as, and the revision of it the session has.
    app: AppStream,
    revision: u64,
    /// The app's session, when Windows gave its controls.
    session: Option<Session>,
}

impl Drop for Client {
    fn drop(&mut self) {
        // The session lets go of its events before the client stops.
        self.session = None;
        // SAFETY: a started client of this thread's COM.
        let _ = unsafe { self.client.Stop() };
    }
}

pub(super) fn device_id(device: &IMMDevice) -> Result<String, String> {
    // SAFETY: a device of this thread's COM; the string is freed below.
    let id: PWSTR = unsafe { device.GetId() }.map_err(|e| format!("the device has no ID: {e}"))?;
    // SAFETY: GetId returned a valid NUL-terminated string.
    let text = unsafe { id.to_string() }.unwrap_or_default();
    // SAFETY: GetId's string, allocated with the COM allocator.
    unsafe { CoTaskMemFree(Some(id.0 as *const _)) };
    Ok(text)
}

fn default_device(enumerator: &IMMDeviceEnumerator) -> Result<IMMDevice, String> {
    // SAFETY: an enumerator of this thread's COM.
    unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .map_err(|e| format!("there is no default output device: {e}"))
}

/// What a render thread plays: the output's name, where it learns which app that is, and
/// where it logs.
struct Stream<'a> {
    name: &'a str,
    volumes: &'a Arc<AppVolumes>,
    names: &'a MixerNames,
    log: &'a (dyn Fn(&str) + Send + Sync),
}

/// The client format of a stream with `speakers`: 16-bit PCM at the guest's rate. Stereo is
/// plain PCM, as it always was; more speakers are `WAVEFORMATEXTENSIBLE` with their channel
/// mask, so Windows puts each channel on its speaker, and mixes down itself when the device
/// has fewer.
fn client_format(speakers: SpeakerLayout) -> WAVEFORMATEXTENSIBLE {
    let channels = speakers.channels() as u16;
    let block_align = channels * 2;
    let mut format = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: channels,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: 16,
            cbSize: 0,
        },
        ..Default::default()
    };
    if speakers != SpeakerLayout::STEREO {
        format.Format.wFormatTag = WAVE_FORMAT_EXTENSIBLE as u16;
        format.Format.cbSize = (std::mem::size_of::<WAVEFORMATEXTENSIBLE>()
            - std::mem::size_of::<WAVEFORMATEX>()) as u16;
        format.Samples.wValidBitsPerSample = 16;
        format.dwChannelMask = speakers.mask();
        format.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;
    }
    format
}

fn open(
    enumerator: &IMMDeviceEnumerator,
    stream: &Stream,
    speakers: SpeakerLayout,
) -> Result<(Client, u32), String> {
    let (app, revision) = stream.volumes.app_of(stream.name);
    let device = default_device(enumerator)?;
    let id = device_id(&device)?;
    // SAFETY: activating the device's audio client on this thread's COM.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| format!("the default output device has no audio client: {e}"))?;
    let format = client_format(speakers);
    // The app's own session: every output that plays the app shares its line in the mixer.
    let session_guid = session_guid(&app, stream.names);
    // SAFETY: a valid format; Windows converts it to the device's mix format. The session's
    // identity outlives the call.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER_DURATION,
            0,
            &format.Format,
            Some(&session_guid as *const GUID),
        )
    }
    .map_err(|e| format!("the default output device refused the guest's format: {e}"))?;
    let event = Event::new()?;
    // SAFETY: the event outlives the client, which this struct drops first.
    unsafe { client.SetEventHandle(HANDLE(event.0)) }
        .map_err(|e| format!("the device takes no event: {e}"))?;
    // SAFETY: an initialised client.
    let buffer_frames =
        unsafe { client.GetBufferSize() }.map_err(|e| format!("the device has no buffer: {e}"))?;
    // SAFETY: an initialised client.
    let render: IAudioRenderClient =
        unsafe { client.GetService() }.map_err(|e| format!("the device takes no sound: {e}"))?;
    // The device's own delay, at the guest's rate (the stream's rate before conversion).
    // SAFETY: an initialised client.
    let latency = unsafe { client.GetStreamLatency() }.unwrap_or(0).max(0) as u64;
    let device_frames =
        (latency * u64::from(SAMPLE_RATE) / 10_000_000) as u32 + buffer_frames.min(SAMPLE_RATE);
    // The session is set before the first sound, so nothing plays at another volume.
    let session = match open_session(&client, &app, stream) {
        Ok(session) => Some(session),
        Err(why) => {
            (stream.log)(&format!(
                "audio stream {}: plays without its app's line in the volume mixer: {why}",
                stream.name
            ));
            None
        }
    };
    // SAFETY: an initialised client.
    unsafe { client.Start() }.map_err(|e| format!("the device did not start: {e}"))?;
    Ok((
        Client {
            id,
            client,
            render,
            buffer_frames,
            event,
            app,
            revision,
            session,
        },
        device_frames,
    ))
}

/// Fills what the device has room for. Returns false when the device went away.
fn fill(client: &Client, renderer: &mut Renderer) -> bool {
    // SAFETY: a started client.
    let padding = match unsafe { client.client.GetCurrentPadding() } {
        Ok(padding) => padding,
        Err(_) => return false,
    };
    let frames = client.buffer_frames.saturating_sub(padding);
    if frames == 0 {
        return true;
    }
    // SAFETY: the device's buffer has room for `frames` frames of the client's format.
    let data = match unsafe { client.render.GetBuffer(frames) } {
        Ok(data) => data,
        Err(_) => return false,
    };
    let bytes = frames as usize * renderer.format().bytes_per_frame();
    // SAFETY: GetBuffer returned `bytes` writable bytes, released below.
    let out = unsafe { std::slice::from_raw_parts_mut(data, bytes) };
    renderer.render(out);
    // SAFETY: releases the frames GetBuffer gave.
    unsafe { client.render.ReleaseBuffer(frames, 0) }.is_ok()
}

/// Follows what the output plays: a new volume goes to the session, and another app on the
/// output needs a client in that app's session. False when the client must be opened again.
fn follow_app(client: &mut Client, stream: &Stream) -> bool {
    let (app, revision) = stream.volumes.app_of(stream.name);
    if revision == client.revision {
        return true;
    }
    if !app.same_app(&client.app) {
        (stream.log)(&format!(
            "audio stream {} now plays {}",
            stream.name,
            app.name_shown(stream.names.shared_label)
        ));
        return false;
    }
    if let Some(session) = &client.session {
        session.apply(&app);
    }
    client.app = app;
    client.revision = revision;
    true
}

fn render(
    stream: &Stream,
    source: SharedBuffer,
    stop: &AtomicBool,
    wake: &Arc<Wake>,
    device_frames: &AtomicU32,
    opened: mpsc::Sender<Result<(), String>>,
) {
    let (name, log) = (stream.name, stream.log);
    let mut opened = Some(opened);
    let report = |opened: &mut Option<mpsc::Sender<Result<(), String>>>, result| {
        if let Some(tx) = opened.take() {
            let _ = tx.send(result);
        }
    };
    let _com = match Com::enter() {
        Ok(com) => com,
        Err(e) => return report(&mut opened, Err(e)),
    };
    // SAFETY: COM is entered on this thread.
    let enumerator: IMMDeviceEnumerator =
        match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(enumerator) => enumerator,
            Err(e) => {
                return report(
                    &mut opened,
                    Err(format!("the audio devices cannot be listed: {e}")),
                )
            }
        };
    let devices = match EndpointWatch::start(&enumerator, eRender, wake) {
        Ok(devices) => devices,
        Err(e) => return report(&mut opened, Err(e)),
    };
    // What the output plays, or its volume, changed.
    let replayed = Arc::new(AtomicBool::new(false));
    let _listening = {
        let (replayed, wake) = (Arc::clone(&replayed), Arc::clone(wake));
        stream.volumes.listen(move || {
            replayed.store(true, Ordering::SeqCst);
            wake.set();
        })
    };
    // The client plays the stream's own speakers, so each channel goes to its speaker as it
    // is, and Windows converts to the device.
    let speakers = source.lock().layout();
    let format = DeviceFormat {
        sample_rate: SAMPLE_RATE,
        channels: speakers.channels() as u16,
        sample: SampleType::I16,
    };
    let mut renderer = match Renderer::with_speakers(format, speakers, source) {
        Ok(renderer) => renderer,
        Err(e) => return report(&mut opened, Err(e)),
    };
    while !stop.load(Ordering::Relaxed) {
        let mut client = match open(&enumerator, stream, speakers) {
            Ok((client, frames)) => {
                device_frames.store(frames, Ordering::Relaxed);
                report(&mut opened, Ok(()));
                log(&format!(
                    "audio stream {name} plays as {} on {} ({} frames of device buffer)",
                    client.app.name_shown(stream.names.shared_label),
                    client.id,
                    client.buffer_frames
                ));
                client
            }
            Err(e) => {
                if opened.is_some() {
                    return report(&mut opened, Err(e));
                }
                log(&format!(
                    "audio stream {name}: {e}; waiting for Windows to report an output device"
                ));
                wake.wait();
                continue;
            }
        };
        while !stop.load(Ordering::Relaxed) {
            match wait_either(&client.event, wake) {
                Woken::Device => {
                    if !fill(&client, &mut renderer) {
                        log(&format!(
                            "audio stream {name}: the output device went away; moving to the \
                             default"
                        ));
                        break;
                    }
                }
                Woken::Wake => {
                    if replayed.swap(false, Ordering::SeqCst) && !follow_app(&mut client, stream) {
                        break;
                    }
                    if devices.changed() && moved_from(&enumerator, eRender, &client.id) {
                        log(&format!(
                            "audio stream {name}: the default output device changed"
                        ));
                        break;
                    }
                }
            }
        }
        drop(client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr54_the_client_format_names_the_streams_speakers() {
        let stereo = client_format(SpeakerLayout::STEREO);
        assert_eq!(u32::from(stereo.Format.wFormatTag), WAVE_FORMAT_PCM);
        assert_eq!({ stereo.Format.nChannels }, 2);
        assert_eq!({ stereo.Format.nBlockAlign }, 4);

        let surround = client_format(SpeakerLayout::SURROUND_7_1);
        assert_eq!(
            u32::from(surround.Format.wFormatTag),
            WAVE_FORMAT_EXTENSIBLE
        );
        assert_eq!({ surround.Format.nChannels }, 8);
        assert_eq!({ surround.Format.nBlockAlign }, 16);
        assert_eq!({ surround.Format.nAvgBytesPerSec }, 48_000 * 16);
        assert_eq!({ surround.Format.cbSize }, 22);
        let mask = surround.dwChannelMask;
        assert_eq!(mask, 0x63f);
        let subformat = surround.SubFormat;
        assert_eq!(subformat, KSDATAFORMAT_SUBTYPE_PCM);
    }

    #[test]
    fn fr26_each_app_has_a_session_of_its_own_and_dsa_one_for_the_shared_output() {
        let music = AppStream {
            stream: "app 0".into(),
            package_name: "com.example.music".into(),
            app_label: "Music".into(),
            volume: 1.0,
            muted: false,
        };
        let shared = AppStream::unknown("primary");
        let names = MixerNames {
            shared_label: "Subsystem",
            session_prefix: "subsystem",
            program: |_, _| None,
            icon_group: 1,
        };
        assert_eq!(
            session_guid(&music, &names),
            session_guid(&music.clone(), &names)
        );
        assert_ne!(session_guid(&music, &names), session_guid(&shared, &names));
        assert_ne!(session_guid(&music, &names), GUID::from_u128(0));
        // The shared output shows this program's own icon.
        assert!(icon_path(&shared, &names).ends_with(",0"));
    }
}
