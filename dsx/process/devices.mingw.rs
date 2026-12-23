//! The guest's devices on Windows: the sound and the microphone through WASAPI, the video
//! codecs through Media Foundation, the cameras through Media Foundation's capture, and the
//! sensors through `Windows.Devices.Sensors`.
//!
//! Windows' privacy settings decide what the guest may use, and Windows shows that this program
//! uses it.
//!
//! Each app's sound plays as that app in Windows' volume mixer, under its name and the icon of
//! its own window program, at the volume the guest gives it, and a volume the user sets there
//! goes back to the guest. Which app each output plays comes from the host's service over a
//! channel of its own ([`Names::app_audio`]), which this program opens when the guest first
//! opens its sound, the service being there by then.

use super::{app_name, FollowingApps, Log, AUDIO, CAMERA, VIDEO};
use dsx_hal::app_audio::AppVolumes;
use dsx_hal::audio::host::{DefaultOutput, MixerNames};
use dsx_hal::audio::AudioDevice;
use dsx_hal::camera::host::MediaFoundationCameras;
use dsx_hal::self_run::SelfRun;
use dsx_hal::sensors::host::WindowsSensors;
use dsx_hal::video::host::MediaFoundationDecoders;
use dsx_kernel::links::served::ServedListener;
use dsx_transport::{Listener, Stop};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// What the subsystem calls things the user sees.
#[derive(Clone)]
pub struct Names {
    /// The guest, in the lines the log has of it.
    pub guest: String,
    /// The guest's sound in Windows' volume mixer.
    pub sound: String,
    /// What the mixer line's identity is made from, so it keeps its place across runs.
    pub sound_identity: String,
    /// The pipe of the host's service that says which app each output of the guest's sound
    /// plays, and takes the volumes the user sets; without it every app plays as one line.
    pub app_audio: Option<String>,
    /// The folder of the apps' own window programs (`<folder>/<package>/<name>.exe`), whose
    /// icons the apps' lines show.
    pub app_programs: Option<PathBuf>,
    /// The resource ID of the icon group in those programs.
    pub icon_group: u16,
    /// The pipe of the host's service that asks where the kernel's process and the guest's
    /// processes show memory they share, when the user's memory is counted.
    pub memory_views: Option<String>,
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
            let _ = APP_PROGRAMS.set(names.app_programs.clone());
            let mixer = MixerNames {
                shared_label: Box::leak(names.sound.clone().into_boxed_str()),
                session_prefix: Box::leak(names.sound_identity.clone().into_boxed_str()),
                program: app_program,
                icon_group: names.icon_group,
            };
            let device: Arc<dyn AudioDevice> = Arc::new(DefaultOutput::new(
                Arc::clone(&log),
                Arc::clone(&volumes),
                mixer,
            ));
            let mut listener = FollowingApps::new(
                listener,
                names.app_audio.clone(),
                volumes,
                build.clone(),
                Arc::clone(&log),
                crate::service_pipe::connect,
            );
            let listener: &mut dyn Listener = &mut listener;
            dsx_hal::audio::serve_port(listener, device, &build, &stop, log);
        }
        VIDEO => {
            let probe_log = Arc::clone(&log);
            let decoders = MediaFoundationDecoders::lazy(
                Box::new(move |line: &str| probe_log(line)),
                // What the decoders let go of goes back to Windows at once.
                Box::new(compact_heaps),
                // Each stream's pictures go in the memory its own connection maps.
                Box::new(|| Err("the guest's pictures go in each connection's memory".into())),
            );
            dsx_hal::video::serve(Box::new(listener), Arc::new(decoders), build, stop, log);
        }
        CAMERA => {
            let camera_log = Arc::clone(&log);
            let cameras = MediaFoundationCameras::new(Box::new(move |line: &str| camera_log(line)));
            let cameras = Arc::new(cameras);
            dsx_hal::camera::serve(Box::new(listener), cameras, build, &names.guest, stop, log);
        }
        _ => {
            let sensors = WindowsSensors::hearing_display_changes("Host");
            dsx_hal::sensors::serve(Box::new(listener), Arc::new(sensors), build, stop, log);
        }
    }
}

/// The folder of the apps' window programs, once the sound is served.
static APP_PROGRAMS: OnceLock<Option<PathBuf>> = OnceLock::new();

/// The window program of the app `package`: the program in its folder, the newest when it has
/// more than one. `None` when it has none, and its line shows this program's icon.
fn app_program(package: &str, _label: &str) -> Option<PathBuf> {
    let folder = APP_PROGRAMS.get()?.as_deref()?.join(package);
    if !app_name(package) {
        return None;
    }
    newest_program(&folder)
}

fn newest_program(folder: &Path) -> Option<PathBuf> {
    std::fs::read_dir(folder)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "exe"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

/// Has the process's heaps give Windows back the free memory they hold: what a video's decoder
/// and Media Foundation took is freed into them, and a heap keeps it until it is asked.
fn compact_heaps() {
    use windows_sys::Win32::System::Memory::{GetProcessHeaps, HeapCompact};
    let mut heaps = [std::ptr::null_mut(); 64];
    // SAFETY: room for so many handles.
    let count = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) } as usize;
    for &heap in &heaps[..count.min(heaps.len())] {
        // SAFETY: a heap of this process; compacting it changes no block in use.
        unsafe { HeapCompact(heap, 0) };
    }
}

/// When the program is started by a HAL in it to ask a child something: the answer, to print.
/// The video decoders ask which formats this computer decodes and the cameras ask what cameras
/// it has, so a driver that fails takes only the child down and the drivers load into this
/// process only once the guest uses a device.
pub fn child_answer(arguments: &[std::ffi::OsString]) -> Option<String> {
    let (run, arguments) = asked(arguments)?;
    Some(match run {
        SelfRun::VideoFormats => dsx_hal::video::host::probe_here(),
        SelfRun::Cameras => {
            dsx_hal::camera::host::list_here(&dsx_hal::camera::known_links(&arguments))
        }
    })
}

/// The question the program was started with, and its arguments as text.
fn asked(arguments: &[std::ffi::OsString]) -> Option<(SelfRun, Vec<String>)> {
    let arguments: Vec<String> = arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    Some((SelfRun::asked(&arguments)?, arguments))
}

#[cfg(test)]
mod tests {
    use super::asked;
    use dsx_hal::self_run::SelfRun;

    #[test]
    fn fr26_the_kernels_process_answers_what_each_hal_asks_its_own_program() {
        // Answering runs the device's drivers; what is checked here is that the program takes
        // each question for one, before its own arguments, and that the cameras it is told it
        // knows reach the answer.
        for run in SelfRun::ALL {
            let given = [run.argument().into(), r"\\?\usb#a".into()];
            assert_eq!(asked(&given).map(|(asked, _)| asked), Some(run));
        }
        let (_, arguments) = asked(&[SelfRun::Cameras.argument().into(), "usb#a".into()]).unwrap();
        assert_eq!(dsx_hal::camera::known_links(&arguments), ["usb#a"]);
        assert!(asked(&["--memory".into(), "64".into()]).is_none());
        assert!(asked(&[]).is_none());
    }
}
