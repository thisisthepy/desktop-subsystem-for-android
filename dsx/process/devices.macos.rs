//! The guest's devices on macOS: the sound and the microphone through Audio Queue Services, the
//! video codecs through VideoToolbox on the media engine, the cameras through AVFoundation, and
//! the sensors a Mac has none of that macOS lets a program read (the guest is told so).
//!
//! Each device is opened when a connection of the guest wants it and closed when none does, and
//! is followed by what the host says of it: Core Audio's property listeners, AVFoundation's
//! notifications of cameras plugged in or out. Nothing is read on a timer.
//!
//! macOS has one volume for every program, so the guest's apps all play at the Mac's volume: a
//! volume an app sets in the guest becomes the Mac's, and the user's change of the Mac's becomes
//! every app's. Which app each output plays comes from the host's service over a Unix socket of
//! its own ([`Names::app_audio`]), which this program connects to when the guest first opens its
//! sound.

use super::{FollowingApps, Log, AUDIO, CAMERA, VIDEO};
use dsx_hal::app_audio::{AppStream, AppVolumes, OneVolume};
use dsx_hal::audio::host::CoreAudio;
use dsx_hal::audio::AudioDevice;
use dsx_hal::camera::host::MacCameras;
use dsx_hal::sensors::host::MacSensors;
use dsx_hal::video::host::VideoToolboxDecoders;
use dsx_kernel::links::served::ServedListener;
use dsx_transport::stream::{shut_down_both_ways, FramedConnection, StreamSocket};
use dsx_transport::{Connection, Listener, Stop};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the subsystem calls things the user sees, and where the host's services are.
#[derive(Clone)]
pub struct Names {
    /// The guest, in the lines the log has of it.
    pub guest: String,
    /// The subsystem's short name, which the camera's and the microphone's prompts show.
    pub product: String,
    /// The Unix socket of the host's service that says which app each output of the guest's
    /// sound plays; without it every app plays as one.
    pub app_audio: Option<String>,
}

impl Default for Names {
    fn default() -> Self {
        Names {
            guest: "the guest".to_owned(),
            product: "Desktop Subsystem".to_owned(),
            app_audio: None,
        }
    }
}

/// A text the process keeps for as long as it runs.
fn kept(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

/// Serves the device the guest calls `name` on this thread, as long as the process lasts.
pub(super) fn serve(
    name: &str,
    listener: ServedListener,
    build: String,
    stop: Stop,
    log: Log,
    names: Names,
) {
    match name {
        AUDIO => {
            let volumes = AppVolumes::new();
            let one = Arc::new(Mutex::new(OneVolume::default()));
            {
                let (volumes, one, stop) = (Arc::clone(&volumes), Arc::clone(&one), stop.clone());
                let spawned = std::thread::Builder::new()
                    .name("mac volume".into())
                    .spawn(move || dsx_hal::app_audio::host::follow(&volumes, &one, &stop));
                if let Err(why) = spawned {
                    log(&format!("the Mac's volume is not the apps' volume: {why}"));
                }
            }
            let device: Arc<dyn AudioDevice> = Arc::new(CoreAudio::new(kept(&names.product)));
            let mut listener = FollowingApps::new(
                listener,
                names.app_audio.clone(),
                volumes,
                build.clone(),
                Arc::clone(&log),
                connect_service,
            )
            .telling(Arc::new(move |changed: &[AppStream]| {
                let set = (one.lock())
                    .unwrap_or_else(|held| held.into_inner())
                    .guest_changed(changed);
                if let Some((volume, muted)) = set {
                    dsx_hal::app_audio::host::set(volume, muted);
                }
            }));
            let listener: &mut dyn Listener = &mut listener;
            dsx_hal::audio::serve_port(listener, device, &build, &stop, log);
        }
        VIDEO => {
            let decoders = VideoToolboxDecoders::new(kept(&names.guest));
            dsx_hal::video::serve(Box::new(listener), Arc::new(decoders), build, stop, log);
        }
        CAMERA => {
            let cameras = Arc::new(MacCameras::new(kept(&names.product)));
            dsx_hal::camera::serve(Box::new(listener), cameras, build, &names.guest, stop, log);
        }
        _ => {
            dsx_hal::sensors::serve(Box::new(listener), Arc::new(MacSensors), build, stop, log);
        }
    }
}

/// A connection to the host's service over its Unix socket at `place`, in the protocol's frames.
fn connect_service(place: &str) -> io::Result<Box<dyn Connection>> {
    let stream = UnixStream::connect(place)?;
    Ok(Box::new(FramedConnection::new(UnixSocket(stream))))
}

/// A Unix socket as a stream the protocol's frames go over.
struct UnixSocket(UnixStream);

impl Read for UnixSocket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

impl Write for UnixSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl StreamSocket for UnixSocket {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }

    fn shutdown(&mut self) {
        shut_down_both_ways(|how| self.0.shutdown(how));
    }

    fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(UnixSocket)
    }
}
