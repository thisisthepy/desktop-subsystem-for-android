//! The speakers of the user's default output device, read from the sound server, and each
//! change of them as the server reports it.
//!
//! The default device is the server's default sink (`@DEFAULT_SINK@`), and its speakers are
//! the positions of its channel map. A watch subscribes to the server's sink and server
//! events: the user picking another default device is a server event, a device changing its
//! channels (a new profile in the mixer) is a sink event. Each event asks the server for the
//! default sink again and reports its speakers; the session sends the guest only a layout that
//! differs from the last one. Nothing is read on a timer.
//!
//! The watch has its own threaded main loop, which runs the callbacks. Its thread waits in the
//! loop's wait until the context fails or the watch stops; a server that went away is waited
//! for with `PA_CONTEXT_NOFAIL`, and the new context subscribes and reads again.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::audio::{OutputWatch, SpeakerLayout, SpeakerSink};

use super::pulse_stream::{
    api, speakers_of, Async, ChannelMap, CONTEXT_FAILED, CONTEXT_NOFAIL, CONTEXT_READY,
    CONTEXT_TERMINATED, FACILITY_MASK,
};
use super::SampleSpec;

/// `PA_SUBSCRIPTION_MASK_SINK`.
const MASK_SINK: c_int = 0x0001;
/// `PA_SUBSCRIPTION_MASK_SERVER`: among others, the default sink changed.
const MASK_SERVER: c_int = 0x0080;
/// `PA_SUBSCRIPTION_EVENT_SINK`.
const FACILITY_SINK: u32 = 0x0000;
/// `PA_SUBSCRIPTION_EVENT_SERVER`.
const FACILITY_SERVER: u32 = 0x0007;

/// The name the server gives its default sink.
const DEFAULT_SINK: &CStr = c"@DEFAULT_SINK@";

/// How long a single read of the speakers waits for the server's answer before the guest
/// plays stereo. It bounds a server that accepts the connection and never answers.
const READ_WAIT: Duration = Duration::from_secs(5);

/// `pa_sink_info`, up to the channel map, the last field read here.
#[repr(C)]
#[allow(dead_code)]
pub(super) struct SinkInfo {
    index: u32,
    name: *const c_char,
    description: *const c_char,
    sample_spec: SampleSpec,
    channel_map: ChannelMap,
}

pub(super) type SinkInfoFn = extern "C" fn(*mut c_void, *const SinkInfo, c_int, *mut c_void);

/// Takes the default sink's speakers, or `None` when the server has no default sink or the
/// read ended without one.
type Report = Box<dyn Fn(Option<SpeakerLayout>) + Send + Sync>;

/// What the main loop's callbacks share with the watch's thread. It is boxed so its address
/// stays put, and dropped only after the main loop has stopped.
struct Shared {
    api: &'static Async,
    mainloop: *mut c_void,
    report: Report,
    /// Wait for a server that is not there, and connect again when it goes away. A single
    /// read does neither.
    follow: bool,
    /// The context reached the ready state since it was made.
    ready: AtomicBool,
    stop: AtomicBool,
}

// SAFETY: the main loop pointer is used under the main loop's lock, or after its thread has
// stopped; the rest is thread-safe.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

/// Asks the server for the default sink; the answer reaches [`sink_info`].
fn ask(shared: &Shared, context: *mut c_void, user: *mut c_void) {
    // SAFETY: the context this callback runs for, under its main loop's lock, a NUL-terminated
    // name and callbacks that outlive the main loop.
    let operation = unsafe {
        (shared.api.sink_info_by_name)(context, DEFAULT_SINK.as_ptr(), Some(sink_info), user)
    };
    shared.api.forget(operation);
}

extern "C" fn state_changed(context: *mut c_void, user: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the shared state this context was given, which outlives its main loop.
        let shared = unsafe { &*(user as *const Shared) };
        // SAFETY: the context this callback runs for, under its main loop's lock.
        if unsafe { (shared.api.context_state)(context) } == CONTEXT_READY {
            shared.ready.store(true, Ordering::Relaxed);
            if shared.follow {
                // SAFETY: the ready context; its events reach `subscribed`.
                shared.api.forget(unsafe {
                    (shared.api.subscribe)(
                        context,
                        MASK_SINK | MASK_SERVER,
                        None,
                        std::ptr::null_mut(),
                    )
                });
            }
            ask(shared, context, user);
        }
        // SAFETY: the main loop running this callback.
        unsafe { (shared.api.mainloop_signal)(shared.mainloop, 0) };
    });
}

extern "C" fn subscribed(context: *mut c_void, event: u32, _index: u32, user: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the shared state this context was given, which outlives its main loop.
        let shared = unsafe { &*(user as *const Shared) };
        let facility = event & FACILITY_MASK;
        if facility == FACILITY_SINK || facility == FACILITY_SERVER {
            ask(shared, context, user);
        }
    });
}

extern "C" fn sink_info(_: *mut c_void, info: *const SinkInfo, eol: c_int, user: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the shared state this context was given, which outlives its main loop.
        let shared = unsafe { &*(user as *const Shared) };
        if eol < 0 {
            // No default sink: the server has no output device.
            (shared.report)(None);
            return;
        }
        if eol != 0 || info.is_null() {
            return;
        }
        // SAFETY: the server's description of the sink, valid during the callback.
        let info = unsafe { &*info };
        (shared.report)(Some(speakers_of(&info.channel_map)));
    });
}

/// The pointer to the shared state, for the watch's thread.
struct SharedPtr(*const Shared);

// SAFETY: `Shared` is Sync, and it outlives the thread, which is joined before it is dropped.
unsafe impl Send for SharedPtr {}

/// Connects to the server and keeps the context until it fails or the watch stops; with
/// `follow`, connects again each time it fails.
fn run(shared: &Shared) {
    let api = shared.api;
    let user = shared as *const Shared as *mut c_void;
    // SAFETY: the watch's main loop, held by this thread except while it waits.
    unsafe { (api.mainloop_lock)(shared.mainloop) };
    while !shared.stop.load(Ordering::Relaxed) {
        shared.ready.store(false, Ordering::Relaxed);
        // SAFETY: the main loop's API and a NUL-terminated name; no property list.
        let context = unsafe {
            (api.context_new)(
                (api.mainloop_api)(shared.mainloop),
                c"Desktop Subsystem for Android".as_ptr(),
                std::ptr::null_mut(),
            )
        };
        if context.is_null() {
            eprintln!("sound: the output device's speakers cannot be watched: no context");
            break;
        }
        // SAFETY: the new context, and callbacks that outlive the main loop.
        unsafe {
            (api.set_subscribe_callback)(context, Some(subscribed), user);
            (api.context_set_state_callback)(context, Some(state_changed), user);
        }
        let flags = if shared.follow { CONTEXT_NOFAIL } else { 0 };
        // SAFETY: the default server, with no spawn API.
        let connected =
            unsafe { (api.context_connect)(context, std::ptr::null(), flags, std::ptr::null()) };
        let mut again = connected >= 0;
        if connected < 0 {
            // SAFETY: the context that failed.
            let why = api.describe(unsafe { (api.context_errno)(context) });
            eprintln!("sound: the sound server cannot be reached for its speakers: {why}");
        } else {
            loop {
                // SAFETY: the context, under the lock.
                let state = unsafe { (api.context_state)(context) };
                if state == CONTEXT_FAILED || state == CONTEXT_TERMINATED {
                    // A context that never became ready fails the same way again at once.
                    again = shared.ready.load(Ordering::Relaxed);
                    break;
                }
                if shared.stop.load(Ordering::Relaxed) {
                    break;
                }
                // SAFETY: the main loop, whose lock this thread holds; the wait gives it
                // back while it sleeps. The state callback signals at each change.
                unsafe { (api.mainloop_wait)(shared.mainloop) };
            }
        }
        // SAFETY: the context made above, released once under the lock, its callbacks
        // taken away first.
        unsafe {
            (api.context_set_state_callback)(context, None, std::ptr::null_mut());
            (api.set_subscribe_callback)(context, None, std::ptr::null_mut());
            (api.context_disconnect)(context);
            (api.context_unref)(context);
        }
        if !again || !shared.follow {
            break;
        }
    }
    // SAFETY: the lock taken above.
    unsafe { (api.mainloop_unlock)(shared.mainloop) };
    // A single read that ended without an answer reports none, so its reader does not wait.
    if !shared.follow {
        (shared.report)(None);
    }
}

/// A watch of the default sink's speakers, or a single read of them; dropping it stops it.
pub(super) struct SinkWatch {
    shared: Box<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl OutputWatch for SinkWatch {}

impl SinkWatch {
    /// Calls `changed` with the default sink's speakers now and at each sink or server event,
    /// until the watch is dropped. `subsystem` is the name an error gives when the sound
    /// library lacks a function.
    pub(super) fn start(changed: SpeakerSink, subsystem: &str) -> Result<SinkWatch, String> {
        SinkWatch::open(
            subsystem,
            Box::new(move |speakers| {
                if let Some(speakers) = speakers {
                    changed(speakers);
                }
            }),
            true,
        )
    }

    fn open(subsystem: &str, report: Report, follow: bool) -> Result<SinkWatch, String> {
        let api = api(subsystem)?;
        // SAFETY: a new main loop, freed by the watch.
        let mainloop = unsafe { (api.mainloop_new)() };
        if mainloop.is_null() {
            return Err("the sound server's main loop could not be made".into());
        }
        let mut watch = SinkWatch {
            shared: Box::new(Shared {
                api,
                mainloop,
                report,
                follow,
                ready: AtomicBool::new(false),
                stop: AtomicBool::new(false),
            }),
            thread: None,
        };
        // SAFETY: the main loop, which runs until the watch drops.
        if unsafe { (api.mainloop_start)(mainloop) } < 0 {
            // SAFETY: the main loop made above, which did not start.
            unsafe { (api.mainloop_free)(mainloop) };
            watch.shared.mainloop = std::ptr::null_mut();
            return Err("the sound server's main loop did not start".into());
        }
        let shared = SharedPtr(&*watch.shared);
        watch.thread = Some(
            thread::Builder::new()
                .name("audio-speakers".into())
                .spawn(move || {
                    let shared = shared;
                    // SAFETY: the shared state, which outlives this thread (see `Drop`).
                    run(unsafe { &*shared.0 });
                })
                .map_err(|e| format!("cannot start the speakers' thread: {e}"))?,
        );
        Ok(watch)
    }
}

impl Drop for SinkWatch {
    fn drop(&mut self) {
        let api = self.shared.api;
        let mainloop = self.shared.mainloop;
        if mainloop.is_null() {
            return;
        }
        self.shared.stop.store(true, Ordering::Relaxed);
        // SAFETY: the running main loop; the signal wakes the thread waiting in it.
        unsafe {
            (api.mainloop_lock)(mainloop);
            (api.mainloop_signal)(mainloop, 0);
            (api.mainloop_unlock)(mainloop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // SAFETY: the main loop, whose context the thread released; stopped, then freed once.
        unsafe {
            (api.mainloop_stop)(mainloop);
            (api.mainloop_free)(mainloop);
        }
    }
}

/// The default sink's speakers, read once. `subsystem` is the name an error gives when the
/// sound library lacks a function.
pub(super) fn default_speakers(subsystem: &str) -> Result<SpeakerLayout, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let _read = SinkWatch::open(
        subsystem,
        Box::new(move |speakers| {
            let _ = tx.try_send(speakers);
        }),
        false,
    )?;
    match rx.recv_timeout(READ_WAIT) {
        Ok(Some(speakers)) => Ok(speakers),
        Ok(None) => Err("the sound server has no default output device".into()),
        Err(_) => Err("the sound server did not say its default output device in time".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::pulse_stream::{channel_map, CHANNELS_MAX};
    use super::*;

    #[test]
    fn fr54_the_sink_info_structure_has_the_c_layout() {
        // index, name, description, sample_spec, channel_map: the offsets pulse/introspect.h
        // gives them on a 64-bit computer.
        assert_eq!(std::mem::offset_of!(SinkInfo, name), 8);
        assert_eq!(std::mem::offset_of!(SinkInfo, sample_spec), 24);
        assert_eq!(std::mem::offset_of!(SinkInfo, channel_map), 36);
    }

    fn map_of(positions: &[c_int]) -> ChannelMap {
        let mut map = [0; CHANNELS_MAX];
        map[..positions.len()].copy_from_slice(positions);
        ChannelMap {
            channels: positions.len() as u8,
            map,
        }
    }

    #[test]
    fn fr54_the_hosts_layout_is_understood() {
        // front-left, front-right, front-center, lfe, rear-left, rear-right, side-left,
        // side-right: PipeWire's 7.1.
        let surround = map_of(&[1, 2, 3, 7, 5, 6, 10, 11]);
        assert_eq!(speakers_of(&surround), SpeakerLayout::SURROUND_7_1);
        // front-left, front-right, rear-left, rear-right, front-center, lfe: the 5.1 order
        // ALSA's cards give.
        let five = map_of(&[1, 2, 5, 6, 3, 7]);
        assert_eq!(speakers_of(&five), SpeakerLayout::SURROUND_5_1);
        assert_eq!(speakers_of(&map_of(&[0])), SpeakerLayout::MONO);
        // aux0 and top-center are no speaker the guest has.
        assert_eq!(speakers_of(&map_of(&[1, 2, 12, 44])), SpeakerLayout::STEREO);
    }

    #[test]
    fn fr54_the_output_opens_with_its_layout() {
        let map = channel_map(SpeakerLayout::SURROUND_7_1);
        assert_eq!(map.channels, 8);
        assert_eq!(&map.map[..8], &[1, 2, 3, 7, 5, 6, 10, 11]);
        assert_eq!(speakers_of(&map), SpeakerLayout::SURROUND_7_1);
        let stereo = channel_map(SpeakerLayout::STEREO);
        assert_eq!((stereo.channels, &stereo.map[..2]), (2, &[1, 2][..]));
    }
}
