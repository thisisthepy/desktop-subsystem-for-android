//! Starting a window manager's task windows on Windows: the frames' route from the renderer,
//! the Direct3D devices the windows are shown with, the manager's thread and the thread that
//! takes the window hosts' connections.
//!
//! A subsystem fills a [`ManagerStart`] with its parts (its renderer's displays, its window
//! programs' launcher, where its window hosts connect, its looks) and starts the rest of its
//! window manager (the watch of the guest's tasks, the requests to the guest, the idle trim)
//! from what [`start_manager`] hands back.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsx_protocol::queue::{Bell, Bells};
use dsx_transport::{Listener, Stop};

use super::frames::{DisplaySink, FrameRouter};
use super::gpu::Gpu;
use super::hosts::{
    accept_hosts, manage, HostLauncher, HostsLooks, ManagerEventOf, ManagerSetup, ManagerWakeOf,
    Recovery, RemoteWindow, WindowSized,
};
use super::idle_device::IdleDevice;
use super::log::{note, CompositorLogger};
use super::resize_queue::DrawnFrames;
use super::window_hosts::HostedApp;
use crate::media::MediaCommand;
use crate::records::AppPlaces;
use crate::tasks::TaskRequest;
use crate::window_names::WindowNames;

/// Hands every display's frames to a sink, or stops with `None`.
pub type PresentFn = Arc<dyn Fn(Option<Arc<dyn DisplaySink>>) -> Result<(), String> + Send + Sync>;

/// The LUID of the GPU the frames are on, once the renderer says it.
pub type LuidFn = Arc<dyn Fn() -> Option<[u8; 8]> + Send + Sync>;

/// What is called each time the renderer's device is lost or made again.
pub type DeviceChanged = Arc<dyn Fn() + Send + Sync>;

/// The renderer's displays, as the task windows reach them.
pub struct ManagerFrames {
    /// Starts handing every display's frames to the sink, or stops with `None`.
    pub present: PresentFn,
    /// The LUID of the GPU the frames are on, once the renderer says it.
    pub luid: LuidFn,
    /// A display lost its window: the renderer lets go of its texture.
    pub forget: Box<dyn Fn(u32) + Send + Sync>,
    /// A count that changes with each GPU reset the renderer sees.
    pub generation: Box<dyn Fn() -> u64 + Send>,
    /// Calls the given function each time that count changes.
    pub on_device_change: Box<dyn FnOnce(DeviceChanged)>,
}

/// What a subsystem gives its window manager's task windows to start.
pub struct ManagerStart<A: HostedApp> {
    /// The renderer's displays; `None` shows no frames.
    pub frames: Option<ManagerFrames>,
    /// Whether the Direct3D devices are made only when a window or a frame first needs them
    /// (and let go of while the guest is stopped), rather than now.
    pub lazy_devices: bool,
    /// How long the frames are quiet before the idle trim may give memory back.
    pub quiet: Duration,
    /// Starts each app's window host.
    pub launcher: Box<dyn HostLauncher<A>>,
    /// Where the window hosts connect.
    pub listener: Box<dyn Listener>,
    /// Stops the manager and the window hosts' listener.
    pub stop: Stop,
    pub logger: Option<Arc<CompositorLogger>>,
    /// The tasks that have a window, listed after each change.
    pub listing: Arc<Mutex<Vec<i32>>>,
    /// Rung after `listing` and the frames' routes are set.
    pub listed: Arc<Bells>,
    /// Rung after the manager noted a GPU reset.
    pub gpu_resets_seen: Arc<Bells>,
    /// Told of each size a task window reported.
    pub sized: Option<WindowSized>,
    /// Told whether any task window is shown.
    pub shown: Box<dyn FnMut(bool) + Send>,
    pub looks: HostsLooks,
    /// The names of the threads.
    pub names: &'static WindowNames,
    /// Where the window hosts remember their apps' windows.
    pub places: Option<Arc<dyn AppPlaces>>,
    /// Opens an app's page in the subsystem's settings.
    pub open_app_page: fn(&str) -> Result<(), String>,
    /// Rung where what the idle trim follows changes.
    pub trim_wake: Arc<Bells>,
    /// Told whether a task window is in front.
    pub fronts: Option<Sender<bool>>,
    /// Where a media button pressed in a task window's taskbar preview goes.
    pub media_pressed: Option<dsx_protocol::queue::Sender<(String, MediaCommand)>>,
    /// What the manager does after a GPU reset stalled the guest's frames.
    pub recover: Option<Recovery>,
    /// The frames each task drew, which the requests to the guest wait on.
    pub drawn: DrawnFrames,
}

/// What [`start_manager`] hands back for the rest of the window manager.
pub struct StartedManager<A: HostedApp> {
    /// The manager's events: the watch of the tasks and the subsystem's own news send here.
    pub events: Sender<ManagerEventOf<A>>,
    /// The requests the manager makes of the guest.
    pub requests: Receiver<TaskRequest>,
    /// The task windows' Direct3D devices, when frames are shown.
    pub gpu: Option<Arc<Gpu>>,
    /// Whether any task window exists, which says when the devices go.
    pub device: Option<Arc<Mutex<IdleDevice>>>,
    /// The frames' route, which says how long the frames have been quiet.
    pub router: Arc<FrameRouter<RemoteWindow>>,
    /// The manager's thread and the listener's.
    pub threads: Vec<thread::JoinHandle<()>>,
}

/// Starts the task windows' frames, devices, manager and listener. A part that cannot start is
/// logged; the rest goes on.
pub fn start_manager<A: HostedApp + Send + 'static>(start: ManagerStart<A>) -> StartedManager<A> {
    let ManagerStart {
        frames,
        lazy_devices,
        quiet,
        launcher,
        listener,
        stop: manager_stop,
        logger,
        listing,
        listed,
        gpu_resets_seen,
        sized,
        shown,
        looks,
        names,
        places,
        open_app_page,
        trim_wake,
        fronts,
        media_pressed,
        recover,
        drawn,
    } = start;
    let log = |message: &str| note(logger.as_deref(), message);
    let router = Arc::new(FrameRouter::new(quiet));
    {
        let logger = logger.clone();
        router.on_note(Box::new(move |line: &str| note(logger.as_deref(), line)));
    }
    let (luid, generation, on_device_change) = match frames {
        Some(ManagerFrames {
            present,
            luid,
            forget,
            generation,
            on_device_change,
        }) => {
            router.on_forget(forget);
            let gpu = make_gpu(&present, &luid, lazy_devices, &router, &logger);
            (luid, Some((generation, gpu)), Some(on_device_change))
        }
        None => (Arc::new(|| None) as LuidFn, None, None),
    };
    let (renderer_generation, gpu) = match generation {
        Some((generation, gpu)) => (Some(generation), gpu),
        None => (None, None),
    };

    let (events_tx, events_rx) = mpsc::channel();
    let (requests_tx, requests_rx) = mpsc::channel();
    // Whether any task window exists, which says when the task windows' device goes.
    let device = gpu
        .as_ref()
        .map(|_| Arc::new(Mutex::new(IdleDevice::new(Instant::now()))));
    // What wakes the manager besides its events: the renderer saying its device was lost or
    // made again is one.
    let look: ManagerWakeOf<A> = ManagerWakeOf::<A>::look(&events_tx);
    if let Some(on_device_change) = on_device_change {
        on_device_change(look.callback());
    }
    let accept_again = Bell::new();
    let setup = ManagerSetup {
        events: events_rx,
        requests: requests_tx,
        router: Arc::clone(&router),
        gpu: gpu.clone(),
        launcher,
        logger: logger.clone(),
        listing,
        listed,
        gpu_resets_seen,
        sized,
        stop: manager_stop.clone(),
        look,
        covers: ManagerWakeOf::<A>::covers(&events_tx),
        monitors: ManagerWakeOf::<A>::monitors(&events_tx),
        accept_again: accept_again.clone(),
        shown,
        looks,
        places,
        open_app_page,
        device: device.clone(),
        trim_wake,
        fronts,
        renderer_generation,
        media_pressed,
        recover,
        drawn,
    };
    let manager = thread::Builder::new()
        .name(names.thread("wm-manager"))
        .spawn(move || manage(setup))
        .map_err(|e| log(&format!("could not start the window manager's thread: {e}")))
        .ok();

    let accept_events = events_tx.clone();
    let accept_stop = manager_stop.clone();
    let accept_logger = logger.clone();
    let accept_gpu = gpu.clone();
    let acceptor = thread::Builder::new()
        .name(names.thread("wm-hosts"))
        .spawn(move || {
            accept_hosts(
                listener,
                looks,
                accept_events,
                move || luid(),
                accept_gpu,
                accept_stop,
                accept_again,
                accept_logger,
            )
        })
        .map_err(|e| log(&format!("could not take the app windows' connections: {e}")))
        .ok();

    StartedManager {
        events: events_tx,
        requests: requests_rx,
        gpu,
        device,
        router,
        threads: [manager, acceptor].into_iter().flatten().collect(),
    }
}

/// The task windows' Direct3D devices on the renderer's GPU, with every display's frames
/// handed to `router`; `None` (logged) when no frame can be shown.
fn make_gpu(
    present: &PresentFn,
    luid: &LuidFn,
    lazy: bool,
    router: &Arc<FrameRouter<RemoteWindow>>,
    logger: &Option<Arc<CompositorLogger>>,
) -> Option<Arc<Gpu>> {
    let log = |message: &str| note(logger.as_deref(), message);
    let made = if lazy {
        // The devices are made when a window or a frame first needs them, on the renderer's
        // GPU, and let go of while the guest is stopped.
        let luid = Arc::clone(luid);
        let logger = logger.clone();
        Ok(Gpu::lazy(
            Box::new(move || luid()),
            Box::new(move |line: &str| note(logger.as_deref(), line)),
        ))
    } else {
        let luid = luid();
        Gpu::new(luid).inspect(|gpu| {
            if luid.is_some() && gpu.on_renderer_gpu() == Some(false) {
                log("the renderer's GPU was not found; task windows may stay empty");
            }
        })
    };
    match made {
        Ok(gpu) => match present(Some(Arc::clone(router) as Arc<dyn DisplaySink>)) {
            Ok(()) => Some(gpu),
            Err(why) => {
                log(&why);
                None
            }
        },
        Err(why) => {
            log(&format!("task windows cannot show frames: {why}"));
            None
        }
    }
}
