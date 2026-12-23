//! The window manager's side of the app window hosts.
//!
//! The window manager owns no window. One thread, the manager, keeps the guest's tasks
//! (`TaskWindows`) and the window hosts (`WindowHosts`) and carries out what they decide:
//! it starts each app's window program, sends each window host its windows, and asks the
//! guest to end a task whose window the user closed. The rules are the shared window
//! manager's (`Manager`); this file is what they need of this desktop (`Desktop`, its
//! `Platform`) and the loop that hands them their events. A listener thread takes the window
//! hosts' connections, and a thread per connection reads what each says.
//!
//! Frames go from the renderer to the window hosts on the GPU: each task with a window has a
//! [`RemoteWindow`], the frame target the renderer copies into. It makes a shared texture on
//! the renderer's GPU, and for each frame tells the window host and waits until the frame has
//! been copied out. The window host makes no Direct3D device: it asks this process to copy the
//! frame into the window's swapchain, which this process owns and shows in the window through
//! a DirectComposition surface handle placed in the window host's process (`surfaces`). No
//! frame passes through the CPU. The texture has the size of the guest's buffers, the largest a
//! frame of the task can be, so resizing the window does not remake it: each frame fills its
//! top-left region and says how large that region is.
//!
//! A task's [`RemoteWindow`] is there from the moment the task has a window, before its window
//! host has connected. The frames drawn meanwhile land in its texture, and the newest is shown
//! as soon as the window host connects: an app's splash screen is drawn once, right after
//! launch, and would otherwise be lost, leaving the window empty until the app draws.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::compositor::caption::CaptionBand;
use crate::compositor::early_frames::EarlyFrames;
use crate::compositor::frame_buffers::{pixel_texture_fits, texture_fits};
use crate::compositor::frame_damage::{DamageRect, FrameDamage};
use crate::compositor::frame_ring::{choose, RingChoice, RingSlot};
use crate::compositor::frame_stall::Stall;
use crate::compositor::idle_device::IdleDevice;
use crate::compositor::program_exit::{describe_exit, ended_by_crash, EXIT_WAIT};
use crate::compositor::resize_queue::DrawnFrames;
use crate::compositor::window_hosts::HostedApp;
use crate::compositor::window_hosts::{
    accept_window_host, answer_attached, report_from_wire, to_wire, HostId, ToHost,
};
use crate::compositor::window_manager::{Focus, Manager, Platform, Route};
use crate::compositor::window_monitor::{ClosedSize, DesktopMonitor};
use crate::media::MediaCommand;
use crate::records::AppPlaces;
use crate::tasks::{PinShortcutRequest, TaskRequest};
use dsx_protocol::queue::Bell;
use dsx_protocol::window_host::types::{envelope::Body, Frame, SurfaceAnswer, SurfaceCall};
use dsx_protocol::window_host::{decode, encode_body};
use dsx_transport::{Closer, Connection, FrameSender, Listener, Stop, TransportError};
use windows_sys::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, WaitForMultipleObjects,
    WaitForSingleObject, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};

use super::frames::{FrameRouter, FrameTarget};
use super::log::{
    input_trace, input_trace_on, note, trace_detailed, trace_forget, trace_stage, trace_summary,
    CompositorLogger,
};
use super::present::{Gpu, SharedTexture};
use super::surfaces::{Surfaces, WindowSurfaces};
use dsx_base::resize_trace::millis;

/// What the window manager's side of the window hosts goes by: the build it names itself by
/// to the window hosts, the names of the task windows and the guest's display numbers.
#[derive(Clone, Copy)]
pub struct HostsLooks {
    pub build: &'static str,
    pub names: &'static crate::window_names::WindowNames,
    pub model: &'static crate::compositor::display_model::DisplayModel,
}

/// How long a window host may take over its handshake.
const HANDSHAKE: Duration = Duration::from_secs(5);

// How long the renderer waits for a window host to copy a frame out of its texture, and the
// least time between two looks of the manager at its windows' timers: the same on every host.
use crate::compositor::window_sizing::PRESENT_WAIT;

/// What the other threads tell the manager: the shared window manager's events, with this
/// host's connection to a window host, for a guest whose apps are `A`.
pub type ManagerEventOf<A> =
    crate::compositor::window_manager::ManagerEvent<Arc<HostLink>, A, PinShortcutRequest>;

/// Tells the manager something changed that its looks read, as one [`ManagerEventOf`] while the
/// manager has not taken the last one: what rings it may ring many times a second. The shared
/// wake, for this host's events.
pub type ManagerWakeOf<A> = crate::compositor::manager_wake::ManagerWake<ManagerEventOf<A>>;

/// The wake of the running manager for a change of the monitors. Windows announces one to the
/// system settings' hidden windows (`WM_DISPLAYCHANGE`, and `WM_DPICHANGED` to the hidden window
/// on the monitor whose scale changed), which ring it ([`monitors_changed`]).
static MONITORS_WAKE: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

/// Tells the window manager that the monitors may have changed: one came or went, or one's
/// scale changed. Called on the thread of the hidden window that heard Windows say so.
pub fn monitors_changed() {
    if let Ok(wake) = MONITORS_WAKE.lock() {
        if let Some(ring) = wake.as_ref() {
            ring();
        }
    }
}

/// How many task windows are the active window now: the game controllers reach the guest only
/// while one is, as they reach any program only while it is in front.
static FOCUSED_WINDOWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether a task window is the active window.
pub fn any_window_focused() -> bool {
    FOCUSED_WINDOWS.load(Ordering::Relaxed) > 0
}

/// Whether no task window is the active window, but the last one that was still shows an app
/// that keeps its focus.
static KEPT_FOCUS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the game controllers reach the guest now: a task window is the active window, or the
/// last one was and its app keeps its focus.
pub fn controllers_reach_guest_now() -> bool {
    dsx_hal::gamepads::controllers_reach_guest(
        any_window_focused(),
        KEPT_FOCUS.load(Ordering::Relaxed),
    )
}

/// The task window with the keyboard focus and the link to its window host, which the game
/// controllers' changes go to for the window's key map ([`pads_changed`]).
static FOCUSED_HOST: Mutex<Option<(i32, Arc<HostLink>)>> = Mutex::new(None);

/// What the focused window's host was last told of the controllers.
static PADS_TOLD: Mutex<Option<crate::key_map::PadChanges>> = Mutex::new(None);

/// The controllers connected now, after one came, went or changed (the gamepad thread hears
/// it from Windows): each change goes to the window with the keyboard focus, whose key map
/// works the controls bound to the controller. Nothing goes while no task window has it.
pub fn pads_changed(
    pads: &[(
        dsx_hal::gamepads::GamepadInfo,
        dsx_hal::gamepads::GamepadState,
        dsx_hal::gamepads::GamepadDetails,
    )],
) {
    let changed = PADS_TOLD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .changed(pads);
    let focused = FOCUSED_HOST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some((task_id, link)) = focused else {
        return;
    };
    for (pad, connected) in changed {
        let raw = |value: f32| (value * 32767.0).round() as i32;
        link.send(to_wire(&ToHost::Pad {
            task_id,
            pad_id: pad.pad_id,
            connected,
            buttons: pad.buttons,
            left: (raw(pad.left.0), raw(pad.left.1)),
            right: (raw(pad.right.0), raw(pad.right.1)),
        }));
    }
}

/// Who is told when whether the game controllers reach the guest changes, and what it was told
/// last.
static CONTROLLERS_REACH: std::sync::Mutex<Option<(ReachListener, bool)>> =
    std::sync::Mutex::new(None);

/// What is told whether the game controllers reach the guest.
pub type ReachListener = Box<dyn Fn(bool) + Send>;

/// Tells `listener` whether the game controllers reach the guest now, and again each time that
/// changes, as the task windows' focus changes; `None` stops telling.
pub fn follow_controllers_reach(listener: Option<ReachListener>) {
    let mut told = CONTROLLERS_REACH.lock().unwrap_or_else(|e| e.into_inner());
    *told = listener.map(|listener| {
        let reach = controllers_reach_guest_now();
        listener(reach);
        (listener, reach)
    });
}

/// Tells the listener of [`follow_controllers_reach`] when whether the controllers reach
/// the guest has changed.
fn controllers_reach_changed() {
    let reach = controllers_reach_guest_now();
    let mut told = CONTROLLERS_REACH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((listener, last)) = told.as_mut() {
        if *last != reach {
            *last = reach;
            listener(reach);
        }
    }
}

/// Which icon a window program that was started shows before it is told anything.
pub use crate::compositor::window_manager::ProgramIcon;

/// Starts each app's window program.
pub trait HostLauncher<A>: Send {
    /// Starts the window host of `package`, named and drawn as `app` when it is known. The
    /// window host then connects by itself.
    fn start(&mut self, package: &str, app: Option<&A>) -> Result<(), String>;

    /// [`start`](Self::start), and which icon the program it ran shows. A launcher whose
    /// programs always hold the app's icon has nothing to add.
    fn start_showing(&mut self, package: &str, app: Option<&A>) -> Result<ProgramIcon, String> {
        self.start(package, app).map(|()| ProgramIcon::AsGiven)
    }

    /// The window host of `package` ended, and `app` is the app's name and icon as the guest
    /// last gave them. A program that could not take them while it ran takes them now.
    fn ended(&mut self, _package: &str, _app: Option<&A>) {}

    /// The process of `package`'s last window program has ended, after its connection: what
    /// [`ended`](Self::ended) could not do while the process held its file is done now.
    fn exited(&mut self, _package: &str) {}
}

/// The window manager's end of one window host's connection.
pub struct HostLink {
    id: HostId,
    /// The guest's display numbers, which a window's swapchains are sized by.
    model: &'static crate::compositor::display_model::DisplayModel,
    sender: Mutex<Option<Box<dyn FrameSender>>>,
    /// Ends the connection's reading thread's wait, at once.
    closer: Closer,
    /// The window host's process, which textures' handles are placed in.
    process: Option<ProcessHandle>,
    /// The ID of the window host's process, which a focused window it opens may bring to the
    /// front ([`crate::foreground`]).
    process_id: u32,
    /// The last frame each task's window host has copied out, by task.
    presented: Mutex<HashMap<i32, u64>>,
    progress: Condvar,
    closed: AtomicBool,
    next_texture: AtomicU64,
    /// Each task's frame textures now and their IDs, newest last, which the window host's
    /// calls show or copy from.
    textures: Mutex<HashMap<i32, FrameTextures>>,
    /// Each task window's swapchains, which the window host's calls draw into.
    surfaces: Mutex<Surfaces>,
}

/// A task's frame textures and their IDs, newest last.
type FrameTextures = Vec<(Arc<SharedTexture>, u64)>;

struct ProcessHandle(HANDLE);

// SAFETY: a kernel handle, usable from any thread.
unsafe impl Send for ProcessHandle {}
unsafe impl Sync for ProcessHandle {}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: an owned handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

impl HostLink {
    fn new(
        id: HostId,
        sender: Box<dyn FrameSender>,
        closer: Closer,
        process_id: u32,
        model: &'static crate::compositor::display_model::DisplayModel,
    ) -> HostLink {
        // SAFETY: opened only to place handles in it, closed by ProcessHandle.
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, process_id) };
        HostLink {
            id,
            model,
            sender: Mutex::new(Some(sender)),
            closer,
            process: (!process.is_null()).then_some(ProcessHandle(process)),
            process_id,
            presented: Mutex::new(HashMap::new()),
            progress: Condvar::new(),
            closed: AtomicBool::new(false),
            next_texture: AtomicU64::new(1),
            textures: Mutex::new(HashMap::new()),
            surfaces: Mutex::new(HashMap::new()),
        }
    }

    pub fn id(&self) -> HostId {
        self.id
    }

    /// The ID of the window host's process.
    pub fn process_id(&self) -> u32 {
        self.process_id
    }

    /// Sends `body` to the window host. False when the connection is gone.
    fn send(&self, body: Body) -> bool {
        let frame = encode_body(body);
        let mut sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        match sender.as_mut() {
            Some(sender) => sender.send(&frame).is_ok(),
            None => false,
        }
    }

    /// Ends the connection; the window host then exits.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
        // The reading thread wakes now and lets the connection go.
        self.closer.close();
        self.progress.notify_all();
        // The windows' swapchains and textures go with the connection.
        self.surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Task `task_id`'s frames come in `texture`, named `id`, too, besides the textures it
    /// already has.
    fn set_texture(&self, task_id: i32, texture: &HostTexture) {
        let mut textures = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        let list = textures.entry(task_id).or_default();
        list.retain(|(_, id)| *id != texture.id);
        list.push((Arc::clone(&texture.shared), texture.id));
    }

    /// Task `task_id`'s frames no longer come in any texture but those named in `keep`.
    fn keep_textures(&self, task_id: i32, keep: &[u64]) {
        if let Some(list) = self
            .textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&task_id)
        {
            list.retain(|(_, id)| keep.contains(id));
        }
    }

    /// Task `task_id`'s window is gone: its swapchains and texture go.
    fn forget(&self, task_id: i32) {
        self.surfaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&task_id);
        self.textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&task_id);
    }

    /// Carries out a window host's call on its window's swapchains, on `gpu`, and returns the
    /// answers. Without a GPU every call is answered with why.
    fn serve_call(
        &self,
        call: &SurfaceCall,
        gpu: Option<&Arc<Gpu>>,
        logger: &Option<Arc<CompositorLogger>>,
    ) -> Vec<SurfaceAnswer> {
        let Some(gpu) = gpu else {
            return vec![SurfaceAnswer {
                task_id: call.task_id,
                call_id: call.call_id,
                error: "the window manager has no GPU to show frames with".into(),
                ..Default::default()
            }];
        };
        // The texture the call names, or the newest for a call that names none.
        let texture = self
            .textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&call.task_id)
            .and_then(|list| {
                list.iter()
                    .find(|(_, id)| *id == call.texture_id)
                    .or_else(|| list.last())
                    .cloned()
            });
        let mut surfaces = self.surfaces.lock().unwrap_or_else(|e| e.into_inner());
        let window = match surfaces.entry(call.task_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                match WindowSurfaces::new(call.task_id, Arc::clone(gpu), logger.clone(), self.model)
                {
                    Ok(window) => entry.insert(window),
                    Err(why) => {
                        return vec![SurfaceAnswer {
                            task_id: call.task_id,
                            call_id: call.call_id,
                            error: format!("the window manager has no GPU device now: {why}"),
                            ..Default::default()
                        }]
                    }
                }
            }
        };
        let answers = window.call(call, texture, &|handle| self.place(handle));
        if call.op == crate::compositor::surface_calls::SURFACE_OP_RELEASE_ALL {
            surfaces.remove(&call.task_id);
        }
        answers
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Places a copy of `handle` in the window host's process and returns its value there.
    fn place(&self, handle: isize) -> Option<u64> {
        let process = self.process.as_ref()?;
        let mut placed: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates a handle of this process into a process opened for that.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle as HANDLE,
                process.0,
                &mut placed,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        (ok != 0).then_some(placed as usize as u64)
    }

    fn presented(&self, task_id: i32, sequence: u64) {
        self.presented
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id, sequence);
        self.progress.notify_all();
    }

    /// Waits until the window host has copied out frame `sequence` of `task_id`.
    fn wait_presented(&self, task_id: i32, sequence: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut presented = self.presented.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if presented
                .get(&task_id)
                .is_some_and(|done| *done >= sequence)
            {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.is_closed() {
                return false;
            }
            presented = self
                .progress
                .wait_timeout(presented, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// An event handle this process owns, closed when dropped.
struct OwnedEvent(HANDLE);

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        // SAFETY: an owned handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// A texture a window host shows a task's frames from.
pub struct HostTexture {
    shared: Arc<SharedTexture>,
    id: u64,
}

struct RemoteState {
    /// The window host's connection; `None` until it connects.
    link: Option<Arc<HostLink>>,
    /// The texture the newest frame was given, which a window host that connects is told of.
    texture: Option<Arc<HostTexture>>,
    /// Every texture the window has for its frames (`frame_ring`).
    ring: Vec<Arc<HostTexture>>,
    /// What has reached the window host of the texture and the frames in it.
    early: EarlyFrames,
    sequence: u64,
    /// Where the frames changed since the window host was last sent one.
    damage: FrameDamage,
    closed: bool,
}

/// A task window in a window host, as the renderer's frame target.
///
/// It exists from the moment the task has a window, before the window's host has connected,
/// so the frames the task draws meanwhile (its splash screen) are copied into its texture
/// rather than dropped, and the newest is shown as soon as the window is there.
pub struct RemoteWindow {
    task_id: i32,
    /// The guest task that draws into the window: its own, or the one that took it over
    /// after a GPU reset.
    drawing: std::sync::atomic::AtomicI32,
    /// Told of each frame the app draws, so a size of a drag held back for it may go.
    drawn: DrawnFrames,
    gpu: Arc<Gpu>,
    state: Mutex<RemoteState>,
    logger: Option<Arc<CompositorLogger>>,
}

impl RemoteWindow {
    /// The frame target of a task whose window host is connected on `link`.
    pub fn new(
        task_id: i32,
        link: Arc<HostLink>,
        gpu: Arc<Gpu>,
        drawn: DrawnFrames,
        logger: Option<Arc<CompositorLogger>>,
    ) -> Arc<RemoteWindow> {
        Self::make(
            task_id,
            Some(link),
            EarlyFrames::linked(),
            gpu,
            drawn,
            logger,
        )
    }

    /// The frame target of a task whose window host has not connected yet.
    pub fn waiting(
        task_id: i32,
        gpu: Arc<Gpu>,
        drawn: DrawnFrames,
        logger: Option<Arc<CompositorLogger>>,
    ) -> Arc<RemoteWindow> {
        Self::make(task_id, None, EarlyFrames::waiting(), gpu, drawn, logger)
    }

    fn make(
        task_id: i32,
        link: Option<Arc<HostLink>>,
        early: EarlyFrames,
        gpu: Arc<Gpu>,
        drawn: DrawnFrames,
        logger: Option<Arc<CompositorLogger>>,
    ) -> Arc<RemoteWindow> {
        Arc::new(RemoteWindow {
            task_id,
            drawing: std::sync::atomic::AtomicI32::new(task_id),
            drawn,
            gpu,
            state: Mutex::new(RemoteState {
                link,
                texture: None,
                ring: Vec::new(),
                early,
                sequence: 0,
                damage: FrameDamage::new(),
                closed: false,
            }),
            logger,
        })
    }

    /// Whether the window host has not connected yet.
    fn is_waiting(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.link.is_none() && !state.closed
    }

    /// Whether the window host on `host` shows this window.
    fn is_on(&self, host: HostId) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.link.as_ref().is_some_and(|link| link.id() == host)
    }

    /// The window host connected on `link` and was sent the window. It is told of the texture
    /// the task's frames are in and shown the newest frame the task drew before it connected.
    /// The window is sent first, so the frame has a window to go to.
    pub fn attach(&self, link: Arc<HostLink>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.early.is_linked() {
            return;
        }
        let texture = state.texture.clone();
        let handover = state.early.link(texture.is_some());
        state.link = Some(Arc::clone(&link));
        // A new window host shows nothing of the frames before.
        state.damage.forget();
        let Some(texture) = texture else {
            return;
        };
        // The window host's calls copy from it whether or not it was told of it yet.
        link.set_texture(self.task_id, &texture);
        if handover.texture && !announce(&link, self.task_id, &texture) {
            // The window host cannot open it: the next frame makes a texture it can.
            state.texture = None;
            state.ring.clear();
            note(
                self.logger.as_deref(),
                &format!(
                    "could not hand task {}'s first frames to its window: {}",
                    self.task_id,
                    std::io::Error::last_os_error()
                ),
            );
            return;
        }
        if let Some(size) = handover.frame {
            let (width, height) = frame_size(&texture, size);
            // Shown whole: the frames after it are compared with it.
            state.damage.shown_whole();
            state.sequence += 1;
            let sequence = state.sequence;
            drop(state);
            // Not waited for: the renderer waits for the window host only before it writes
            // the texture again, and its next frame does.
            let sent = link.send(Body::Frame(Frame {
                task_id: self.task_id,
                texture_id: texture.id,
                sequence,
                width,
                height,
                ..Default::default()
            }));
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                "wm.early_frame",
                (width, height),
                &format!("texture={} sequence={sequence} sent={sent}", texture.id),
            );
        }
    }

    /// Task `task_id` draws into the window from now on.
    fn drawn_by(&self, task_id: i32) {
        self.drawing.store(task_id, Ordering::Relaxed);
    }

    /// The window is gone: nothing more is sent for it.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.texture = None;
        state.ring.clear();
        if let Some(link) = &state.link {
            link.forget(self.task_id);
        }
        trace_forget(self.task_id);
    }
}

/// Makes `texture` the one the window host's calls for task `task_id` copy frames from. The
/// texture stays in this process: the window host has no device to open it on. Returns
/// whether that went.
fn announce(link: &HostLink, task_id: i32, texture: &HostTexture) -> bool {
    if link.is_closed() {
        return false;
    }
    link.set_texture(task_id, texture);
    true
}

/// The size a frame says it fills, the whole texture when it says none, so the window host,
/// which does not know the texture's size, always knows the frame's.
fn frame_size(texture: &HostTexture, (width, height): (u32, u32)) -> (u32, u32) {
    if width == 0 || height == 0 {
        texture.shared.size()
    } else {
        (width, height)
    }
}

/// The textures of task windows whose window host has not connected yet are numbered from
/// here, apart from those a connected window host numbers from 1.
static EARLY_TEXTURE: AtomicU64 = AtomicU64::new(1 << 48);

impl RemoteWindow {
    /// The window's texture for a frame of `width` x `height` pixels: the one it has while
    /// `fits` says the frame fits it, otherwise a new one of that size.
    fn texture_where(
        &self,
        width: u32,
        height: u32,
        fits: fn((u32, u32), (u32, u32)) -> bool,
    ) -> Option<Arc<HostTexture>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.link.as_ref().is_some_and(|link| link.is_closed()) {
            return None;
        }
        // A GPU reset removes the device the textures are made on, and every texture with it:
        // the device is made again here, before the renderer copies into a lost texture, and
        // the window gets a new texture on the new device.
        // Until one can be made the frame is dropped; the window manager's tick says why.
        if self.gpu.recover().is_err() {
            return None;
        }
        let generation = self.gpu.generation();
        // Where the host's compositor shows the textures as they are, the one on the screen is
        // not written: the frame goes into another of the window's textures (`frame_ring`).
        // Where the window manager copies frames out, the one texture is free again by now.
        let mut waited = false;
        loop {
            let slots: Vec<RingSlot> = state
                .ring
                .iter()
                .map(|texture| RingSlot {
                    size: texture.shared.size(),
                    generation: texture.shared.generation(),
                    free: texture.shared.is_free(),
                })
                .collect();
            match choose(&slots, (width, height), generation, fits) {
                RingChoice::Use(index) => {
                    let texture = Arc::clone(&state.ring[index]);
                    state.texture = Some(Arc::clone(&texture));
                    return Some(texture);
                }
                RingChoice::Make => break,
                RingChoice::Replace => {
                    state.ring.clear();
                    state.texture = None;
                    if let Some(link) = &state.link {
                        link.keep_textures(self.task_id, &[]);
                    }
                    break;
                }
                RingChoice::Wait if waited => {
                    note(
                        self.logger.as_deref(),
                        &format!(
                            "task {}'s window held all its textures for longer than {} ms: \
                             the frame is dropped",
                            self.task_id,
                            PRESENT_WAIT.as_millis()
                        ),
                    );
                    return None;
                }
                RingChoice::Wait => {
                    // The host's compositor sets each texture's event when it lets it go.
                    let events: Vec<OwnedEvent> = state
                        .ring
                        .iter()
                        .filter_map(|texture| texture.shared.release_event())
                        .map(|event| OwnedEvent(event.0 as HANDLE))
                        .collect();
                    if events.is_empty() {
                        return None;
                    }
                    drop(state);
                    let handles: Vec<HANDLE> = events.iter().map(|event| event.0).collect();
                    // SAFETY: event handles this thread owns until `events` drops.
                    unsafe {
                        WaitForMultipleObjects(
                            handles.len() as u32,
                            handles.as_ptr(),
                            0,
                            PRESENT_WAIT.as_millis() as u32,
                        )
                    };
                    drop(events);
                    waited = true;
                    state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.closed {
                        return None;
                    }
                }
            }
        }
        // The renderer has the first frame for this window, or the guest's buffers changed
        // size, which they do only when its display does.
        let started = Instant::now();
        let shared = match self.gpu.shared_texture(width, height) {
            Ok(shared) => shared,
            Err(why) => {
                note(self.logger.as_deref(), &why);
                return None;
            }
        };
        let created = Instant::now();
        let link = state.link.clone();
        let id = match &link {
            Some(link) => link.next_texture.fetch_add(1, Ordering::Relaxed),
            None => EARLY_TEXTURE.fetch_add(1, Ordering::Relaxed),
        };
        let texture = Arc::new(HostTexture {
            shared: Arc::new(shared),
            id,
        });
        let now = state.early.texture_made();
        let announced = match (&link, now) {
            (Some(link), true) => {
                let announced = announce(link, self.task_id, &texture);
                if !announced {
                    note(
                        self.logger.as_deref(),
                        &format!(
                            "could not hand task {}'s frames to its window: {}",
                            self.task_id,
                            std::io::Error::last_os_error()
                        ),
                    );
                }
                announced
            }
            // Kept for the window host, which is told of it when it connects.
            _ => true,
        };
        let done = Instant::now();
        trace_stage(
            self.logger.as_deref(),
            self.task_id,
            "wm.texture",
            (width, height),
            &format!(
                "texture={id} create={} announce={} linked={} announced={announced}",
                millis(created.saturating_duration_since(started)),
                millis(done.saturating_duration_since(created)),
                link.is_some()
            ),
        );
        trace_summary(
            self.logger.as_deref(),
            self.task_id,
            "wm.summary",
            (width, height),
            &format!(
                "texture={id} create={} announce={}",
                millis(created.saturating_duration_since(started)),
                millis(done.saturating_duration_since(created))
            ),
        );
        if !announced {
            return None;
        }
        state.ring.push(Arc::clone(&texture));
        state.texture = Some(Arc::clone(&texture));
        Some(texture)
    }
}

impl FrameTarget for RemoteWindow {
    type Texture = HostTexture;

    fn texture(&self, width: u32, height: u32) -> Option<Arc<HostTexture>> {
        self.texture_where(width, height, texture_fits)
    }

    fn pixel_texture(&self, width: u32, height: u32) -> Option<Arc<HostTexture>> {
        self.texture_where(width, height, pixel_texture_fits)
    }

    fn upload(&self, texture: &HostTexture, rgba: &[u8], size: (u32, u32)) -> bool {
        match texture.shared.upload(rgba, size) {
            Ok(()) => true,
            Err(why) => {
                note(
                    self.logger.as_deref(),
                    &format!(
                        "task {}'s read-back frame was not shown: {why}",
                        self.task_id
                    ),
                );
                false
            }
        }
    }

    fn handle(texture: &HostTexture) -> isize {
        texture.shared.handle()
    }

    fn present(&self, texture: &HostTexture, size: (u32, u32)) {
        self.present_damaged(texture, size, None);
    }

    fn present_damaged(&self, texture: &HostTexture, size: (u32, u32), damage: Option<DamageRect>) {
        let (width, height) = frame_size(texture, size);
        let (link, sequence, damage) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return;
            }
            // Counted before the frame may be held: a frame never sent leaves its change to
            // the next one.
            state.damage.add(damage);
            if !state.early.frame((width, height)) {
                // No window host yet: the frame stays in the texture until one connects, and
                // is shown then, so the window need not ask the guest for one.
                self.drawn
                    .frame_arrived(self.drawing.load(Ordering::Relaxed));
                return;
            }
            let Some(link) = state.link.clone() else {
                return;
            };
            state.sequence += 1;
            let damage = state.damage.take((width, height));
            (link, state.sequence, damage)
        };
        // The app has drawn this size: the next size of a drag may go to it.
        self.drawn
            .frame_drawn(self.drawing.load(Ordering::Relaxed), (width, height));
        let started = Instant::now();
        let sent = link.send(Body::Frame(Frame {
            task_id: self.task_id,
            texture_id: texture.id,
            sequence,
            width,
            height,
            has_damage: damage.is_some(),
            damage_left: damage.map_or(0, |d| d[0]),
            damage_top: damage.map_or(0, |d| d[1]),
            damage_right: damage.map_or(0, |d| d[2]),
            damage_bottom: damage.map_or(0, |d| d[3]),
        }));
        if !sent {
            // The window host did not get it: what it shows is not known.
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .damage
                .forget();
        }
        // The renderer writes the texture again once this returns, so the window host must
        // have copied the frame out by then.
        let shown = sent && link.wait_presented(self.task_id, sequence, PRESENT_WAIT);
        if input_trace_on() {
            input_trace(
                "wm.frame",
                self.task_id,
                &format!(
                    "sequence={sequence} round_trip={}",
                    millis(started.elapsed())
                ),
            );
        }
        if trace_detailed() {
            trace_stage(
                self.logger.as_deref(),
                self.task_id,
                "wm.frame",
                (width, height),
                &format!(
                    "texture={} sequence={sequence} shown={shown} round_trip={}",
                    texture.id,
                    millis(started.elapsed())
                ),
            );
        }
        if sent && !shown {
            note(
                self.logger.as_deref(),
                &format!(
                    "task {}'s window took longer than {} ms to show a frame",
                    self.task_id,
                    PRESENT_WAIT.as_millis()
                ),
            );
        }
    }
}

/// Takes the window hosts' connections until `stop` is set, and reads each one on a thread
/// of its own. `adapter_luid` says the GPU the frames are on, which each window host is told
/// as it attaches: the renderer names it once it has started, so it is read for each one.
///
/// `again` rings when a window host's connection ends and when the manager starts a window
/// program. A failed take is tried again at once: it was about one client, which went, and the
/// next take sleeps until another comes. Only a second failure in a row, with no connection
/// between, may be the listener itself failing (no pipe instance can be made, which fails at
/// once and would only fail again): the next try then waits for `again`, when a connection
/// that ended has freed what it held, or a new window program is about to dial.
#[allow(clippy::too_many_arguments)]
pub fn accept_hosts<A: HostedApp + Send + 'static>(
    mut listener: Box<dyn Listener>,
    looks: HostsLooks,
    events: Sender<ManagerEventOf<A>>,
    adapter_luid: impl Fn() -> Option<[u8; 8]>,
    gpu: Option<Arc<Gpu>>,
    stop: Stop,
    again: Bell,
    logger: Option<Arc<CompositorLogger>>,
) {
    let mut next = 1u64;
    let _closing = stop.close_on_stop(listener.closer());
    let _waking = stop.close_on_stop(again.closer());
    let mut rung = 0u64;
    let mut failed = false;
    while !stop.is_stopped() {
        let connection = match listener.accept(None) {
            Ok(connection) => connection,
            Err(error) => {
                if stop.is_stopped() {
                    break;
                }
                note(
                    logger.as_deref(),
                    &format!("could not take an app window's connection: {error}"),
                );
                if failed && !again.wait(&mut rung) {
                    break;
                }
                failed = true;
                continue;
            }
        };
        failed = false;
        let id = HostId(next);
        next += 1;
        let events = events.clone();
        let stop = stop.clone();
        let logger = logger.clone();
        let gpu = gpu.clone();
        let adapter_luid = adapter_luid();
        let ended = again.clone();
        let _ = thread::Builder::new()
            .name(looks.names.thread("wm-host"))
            .spawn(move || {
                serve_host(
                    connection,
                    id,
                    events,
                    adapter_luid,
                    gpu,
                    stop,
                    logger,
                    looks,
                );
                ended.ring();
            });
    }
}

/// `STILL_ACTIVE`: what `GetExitCodeProcess` answers while the process runs.
const STILL_ACTIVE: u32 = 259;

/// An app window program's process, held from the moment it attached, so its exit code can be
/// read once its connection ends, though its process ID may name another process by then.
struct ProgramProcess(HANDLE);

impl ProgramProcess {
    fn open(process_id: u32) -> Option<ProgramProcess> {
        // SAFETY: a plain call; the handle it returns is closed once, in drop.
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                process_id,
            )
        };
        (!handle.is_null()).then_some(ProgramProcess(handle))
    }

    /// The program's exit code, waiting `wait` at most for it to end (with no limit for
    /// [`Duration::MAX`]); `None` while it runs.
    fn exit_code(&self, wait: Duration) -> Option<u32> {
        let mut code = STILL_ACTIVE;
        let deadline = dsx_base::wait::deadline_after(Some(wait));
        dsx_base::wait::wait_until_deadline(deadline, |millis| {
            // SAFETY: the handle this holds.
            unsafe { WaitForSingleObject(self.0, millis) }
        });
        // SAFETY: the handle this holds; `code` is a local.
        let read = unsafe { GetExitCodeProcess(self.0, &mut code) };
        (read != 0 && code != STILL_ACTIVE).then_some(code)
    }
}

impl Drop for ProgramProcess {
    fn drop(&mut self) {
        // SAFETY: the handle OpenProcess gave, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

#[allow(clippy::too_many_arguments)]
fn serve_host<A: HostedApp + Send + 'static>(
    mut connection: Box<dyn Connection>,
    id: HostId,
    events: Sender<ManagerEventOf<A>>,
    adapter_luid: Option<[u8; 8]>,
    gpu: Option<Arc<Gpu>>,
    stop: Stop,
    logger: Option<Arc<CompositorLogger>>,
    looks: HostsLooks,
) {
    let attach = match accept_window_host(&mut *connection, looks.build, HANDSHAKE) {
        Ok(attach) => attach,
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("refused an app window's connection: {why}"),
            );
            return;
        }
    };
    if let Err(why) = answer_attached(&mut *connection, adapter_luid) {
        note(logger.as_deref(), &why);
        return;
    }
    let Some(sender) = connection.try_clone_sender() else {
        note(
            logger.as_deref(),
            "an app window's connection cannot be shared",
        );
        return;
    };
    // What ends the wait below when the manager closes the link or the window manager stops,
    // so the wait has no time limit.
    let closer = match connection.closer() {
        Ok(closer) => closer,
        Err(why) => {
            note(
                logger.as_deref(),
                &format!("an app window's connection cannot be ended from here: {why}"),
            );
            return;
        }
    };
    let _closing = stop.close_on_stop(closer.clone());
    let link = Arc::new(HostLink::new(
        id,
        sender,
        closer,
        attach.process_id,
        looks.model,
    ));
    let package = attach.package_name.clone();
    // Held from now, so the exit code read when the connection ends is this program's.
    let process = ProgramProcess::open(attach.process_id);
    let mut exit = None;
    let attached = ManagerEventOf::Attached {
        host: id,
        link: Arc::clone(&link),
        package: attach.package_name,
        launch: attach.launch,
        shortcut: attach.shortcut_id,
    };
    if events.send(attached).is_err() {
        return;
    }
    while !stop.is_stopped() && !link.is_closed() {
        let frame = match connection.recv(None) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => continue,
            Err(_) if link.is_closed() || stop.is_stopped() => break,
            Err(error) => {
                // Its windows close with it and the guest ends their tasks, or, when it crashed,
                // it starts again with its windows; the log says which it was.
                exit = process
                    .as_ref()
                    .and_then(|process| process.exit_code(EXIT_WAIT));
                let how = exit.map_or_else(
                    || "it still runs, or its exit code cannot be read".to_string(),
                    describe_exit,
                );
                note(
                    logger.as_deref(),
                    &format!(
                        "{package}'s window program (process {}) is gone: {error} ({how})",
                        attach.process_id
                    ),
                );
                break;
            }
        };
        let Ok(envelope) = decode(&frame) else {
            note(
                logger.as_deref(),
                "dropped a malformed message from an app window",
            );
            continue;
        };
        let Some(body) = envelope.body else {
            continue;
        };
        if let Body::FramePresented(presented) = &body {
            link.presented(presented.task_id, presented.sequence);
        } else if let Body::SurfaceCall(call) = &body {
            // Carried out on this thread, which reads nothing else meanwhile: the window host
            // waits for the answer, and the renderer waits for that window host.
            for answer in link.serve_call(call, gpu.as_ref(), &logger) {
                if !link.send(Body::SurfaceAnswer(answer)) {
                    break;
                }
            }
        } else if let Some(report) = report_from_wire(&body) {
            if events
                .send(ManagerEventOf::Report { host: id, report })
                .is_err()
            {
                break;
            }
        }
    }
    link.close();
    connection.close();
    if events
        .send(ManagerEventOf::Gone { host: id, exit })
        .is_err()
    {
        return;
    }
    // The program's file stays held until its process ends, which may be a little after its
    // connection: this thread waits for that end, with no time limit, and tells the manager.
    if exit.is_none() {
        if let Some(process) = &process {
            process.exit_code(Duration::MAX);
        }
    }
    let _ = events.send(ManagerEventOf::ProgramExited { package });
}

/// What is done when the guest's compositor did not recover from a GPU reset, with the apps
/// that had windows.
pub type Recovery = Box<dyn Fn(&Stall, Vec<String>) + Send>;

/// Called on the manager's thread when a task window reported its client size: the task, the
/// size, and the requests that size asks of the guest, before they go to the request thread.
pub type WindowSized = Arc<dyn Fn(i32, (u32, u32), &[TaskRequest]) + Send + Sync>;

/// What the manager thread is given.
pub struct ManagerSetup<A: HostedApp> {
    pub events: Receiver<ManagerEventOf<A>>,
    /// Where the requests to the guest go.
    pub requests: Sender<TaskRequest>,
    pub router: Arc<FrameRouter<RemoteWindow>>,
    /// The GPU the frames are on, or `None` when frames cannot be shown (the windows still
    /// open and close with their tasks).
    pub gpu: Option<Arc<Gpu>>,
    pub launcher: Box<dyn HostLauncher<A>>,
    pub logger: Option<Arc<CompositorLogger>>,
    /// Where the manager lists the tasks that have a window, in task ID order.
    pub listing: Arc<Mutex<Vec<i32>>>,
    /// Rung after each listing, once the frames' routes are set too, for tests that wait on it.
    pub listed: Arc<dsx_protocol::queue::Bells>,
    /// Rung after the manager noted a GPU reset, for tests that act once it has.
    pub gpu_resets_seen: Arc<dsx_protocol::queue::Bells>,
    /// Told of each client size a task window reported, with the requests it asks of the
    /// guest, for tests. None in real runs.
    pub sized: Option<WindowSized>,
    /// Set when the window manager stops; it wakes the manager.
    pub stop: Stop,
    /// Wakes the manager when something its looks read changed: a GPU device, the renderer's
    /// device, a watched window's frames, the stop.
    pub look: ManagerWakeOf<A>,
    /// Wakes the manager when a window on the desktop moved, changed or went.
    pub covers: ManagerWakeOf<A>,
    /// Wakes the manager when a monitor came or went or changed its scale
    /// ([`monitors_changed`]).
    pub monitors: ManagerWakeOf<A>,
    /// Rung when the manager starts a window program, so a listener that could not take a
    /// connection tries again then ([`accept_hosts`]).
    pub accept_again: Bell,
    /// Told whether any window is shown, for the trim of idle memory.
    pub shown: Box<dyn FnMut(bool) + Send>,
    /// The build, names and display numbers the manager goes by.
    pub looks: HostsLooks,
    /// Where what is remembered of each app's last window is kept. `None` remembers none.
    pub places: Option<Arc<dyn AppPlaces>>,
    /// Opens the subsystem's settings at an app's page, as the system menu's App info does.
    pub open_app_page: fn(&str) -> Result<(), String>,
    /// Told how many task windows and window programs exist, which says when the task
    /// windows' Direct3D device goes and when it is made ahead of a window. None when there is
    /// no device.
    pub device: Option<Arc<Mutex<IdleDevice>>>,
    /// Rung after `shown` or `device` is told something, so the trim looks again then rather
    /// than on a timer.
    pub trim_wake: Arc<dsx_protocol::queue::Bells>,
    /// Told, on each change, whether a task window is the active window, for Windows' touch
    /// gestures. None when nothing follows that.
    pub fronts: Option<Sender<bool>>,
    /// How many times the renderer has made its Vulkan device again after a GPU reset. None
    /// when the renderer cannot say.
    pub renderer_generation: Option<Box<dyn Fn() -> u64 + Send>>,
    /// Where a media button clicked in a window's taskbar preview goes: to the media
    /// controls' connection to the service, which sends it to the app's media session, as a
    /// media key's press goes. None when the media sessions are not followed.
    pub media_pressed: Option<dsx_protocol::queue::Sender<(String, MediaCommand)>>,
    /// Told when the guest's compositor did not recover from a GPU reset, with the apps that
    /// had windows: it tells the user, and restarts the guest when the stall says to. None when
    /// nothing is done about it.
    pub recover: Option<Recovery>,
    /// The frames the apps drew, shared with the thread that sends the requests to the guest.
    pub drawn: DrawnFrames,
}

/// What the window manager's rules ([`Manager`]) need of this desktop: the window programs'
/// connections, each task window's frame target, the Direct3D device, the monitors, the
/// desktop's other windows and the files that remember an app's last window.
struct Desktop<A: HostedApp> {
    requests: Sender<TaskRequest>,
    router: Arc<FrameRouter<RemoteWindow>>,
    gpu: Option<Arc<Gpu>>,
    launcher: Box<dyn HostLauncher<A>>,
    logger: Option<Arc<CompositorLogger>>,
    listing: Arc<Mutex<Vec<i32>>>,
    listed: Arc<dsx_protocol::queue::Bells>,
    gpu_resets_seen: Arc<dsx_protocol::queue::Bells>,
    sized: Option<WindowSized>,
    look: ManagerWakeOf<A>,
    covers: ManagerWakeOf<A>,
    accept_again: Bell,
    shown: Box<dyn FnMut(bool) + Send>,
    looks: HostsLooks,
    places: Option<Arc<dyn AppPlaces>>,
    open_app_page: fn(&str) -> Result<(), String>,
    device: Option<Arc<Mutex<IdleDevice>>>,
    trim_wake: Arc<dsx_protocol::queue::Bells>,
    fronts: Option<Sender<bool>>,
    renderer_generation: Option<Box<dyn Fn() -> u64 + Send>>,
    media_pressed: Option<dsx_protocol::queue::Sender<(String, MediaCommand)>>,
    recover: Option<Recovery>,
    drawn: DrawnFrames,
    /// The window hosts' connections, by host.
    links: HashMap<HostId, Arc<HostLink>>,
    /// Each task window's frame target, by window.
    remotes: HashMap<i32, Arc<RemoteWindow>>,
    /// Hears the desktop's window events while a task window exists.
    cover_events: Option<super::occlusion::CoverEvents>,
}

/// Runs the manager until the window manager stops, or every sender of its events is gone.
/// Every window host is disconnected when it ends.
pub fn manage<A: HostedApp + Send + 'static>(setup: ManagerSetup<A>) {
    let ManagerSetup {
        events,
        requests,
        router,
        gpu,
        launcher,
        logger,
        listing,
        listed,
        gpu_resets_seen,
        sized,
        stop,
        look,
        covers,
        monitors,
        accept_again,
        shown,
        looks,
        places,
        open_app_page,
        device,
        trim_wake,
        fronts,
        renderer_generation,
        media_pressed,
        recover,
        drawn,
    } = setup;
    let desktop = Desktop {
        requests,
        router,
        gpu,
        launcher,
        logger,
        listing,
        listed,
        gpu_resets_seen,
        sized,
        look: look.clone(),
        covers: covers.clone(),
        accept_again,
        shown,
        looks,
        places,
        open_app_page,
        device,
        trim_wake,
        fronts,
        renderer_generation,
        media_pressed,
        recover,
        drawn: drawn.clone(),
        links: HashMap::new(),
        remotes: HashMap::new(),
        cover_events: None,
    };
    let mut manager = Manager::new(desktop);
    // A window that opens with no frame asks the guest for its task's frame until one arrives.
    manager.watch_frames(drawn);
    // The title bar band at each monitor's density, now and whenever Windows says the monitors
    // changed: a change before the wake was in place was heard by no one.
    if let Ok(mut wake) = MONITORS_WAKE.lock() {
        let monitors = monitors.clone();
        *wake = Some(Box::new(move || monitors.ring()));
    }
    manager.caption_geometry();
    // What changes outside the manager's events wakes it: its own GPU device lost or made, the
    // renderer's, and the stop.
    if let Some(gpu) = &manager.platform().gpu {
        gpu.on_change(look.callback());
    }
    let stop_wake = look.clone();
    let _stop_wakes = stop.close_on_stop(Closer::new(move || stop_wake.ring()));
    // The manager sleeps until an event comes or one of its windows' timers is due; with
    // neither it sleeps for good.
    while !stop.is_stopped() {
        let next = manager.next_wake();
        let received = match next {
            Some(at) => events.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => events.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(event) => {
                // A wake taken: the next ring of its kind sends another.
                match &event {
                    ManagerEventOf::Look => look.taken(),
                    ManagerEventOf::CoversChanged => covers.taken(),
                    ManagerEventOf::MonitorsChanged => monitors.taken(),
                    _ => {}
                }
                manager.handle(event);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        manager.after_wake();
    }
    manager.finish();
}

impl<A: HostedApp + Send + 'static> Platform for Desktop<A> {
    type App = A;
    type PinRequest = PinShortcutRequest;
    type Link = Arc<HostLink>;
    type Records = Arc<dyn AppPlaces>;

    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn log(&mut self, line: &str) {
        note(self.logger.as_deref(), line);
    }

    fn start_host(&mut self, package: &str, app: Option<&A>) -> Result<ProgramIcon, String> {
        self.launcher.start_showing(package, app)
    }

    /// The program is about to dial: a listener that could not take a connection tries again.
    fn host_starting(&mut self) {
        self.accept_again.ring();
    }

    fn attached(&mut self, host: HostId, link: Arc<HostLink>) {
        self.links.insert(host, link);
    }

    fn detached(&mut self, host: HostId) {
        self.links.remove(&host);
    }

    fn connected(&self, host: HostId) -> bool {
        self.links.contains_key(&host)
    }

    fn send(&mut self, host: HostId, message: &ToHost) {
        if let Some(link) = self.links.get(&host) {
            link.send(to_wire(message));
        }
    }

    /// The window host that opens a focused window gets the right to take the foreground from
    /// this window manager, once, now. The right came from the program the user acted in (the
    /// subsystem's settings or command line tool, an app's shortcut), or, when an app window in front opened it, from
    /// that window, which is asked for it first.
    fn give_foreground(&mut self, host: HostId) {
        let Some(link) = self.links.get(&host) else {
            return;
        };
        let opener = link.process_id();
        let links = &self.links;
        crate::foreground::take_from_foreground_task_window_of(
            self.looks.names,
            opener,
            |process| links.values().any(|other| other.process_id() == process),
        );
        crate::foreground::pass_to(opener);
    }

    fn disconnect(&mut self, host: HostId) {
        if let Some(link) = self.links.remove(&host) {
            link.close();
        }
        self.remotes.retain(|_, remote| {
            let keep = !remote.is_on(host);
            if !keep {
                remote.close();
            }
            keep
        });
    }

    fn close_connections(&mut self) {
        for link in self.links.values() {
            link.close();
        }
    }

    fn host_ended(&mut self, package: &str, app: Option<&A>) {
        self.launcher.ended(package, app);
    }

    fn host_exited(&mut self, package: &str) {
        self.launcher.exited(package);
    }

    /// The exit code: an exception's status is a crash.
    fn ended_by_crash(&self, exit: u32) -> bool {
        ended_by_crash(exit)
    }

    fn request(&mut self, request: TaskRequest) -> bool {
        self.requests.send(request).is_ok()
    }

    /// The watch of tasks hands the installed apps to the Start menu's thread itself.
    fn installed(&mut self, _apps: &[A]) {}

    /// The watch of tasks hands an app's request to pin a shortcut to the thread that asks the
    /// user itself.
    fn pin_requested(&mut self, _request: &PinShortcutRequest) {}

    fn open_app_page(&mut self, package: &str) -> Result<(), String> {
        (self.open_app_page)(package)
    }

    fn media_pressed(&mut self, package: String, command: MediaCommand) -> bool {
        self.media_pressed
            .as_ref()
            .is_some_and(|media| media.send((package, command)).is_ok())
    }

    /// A minimized window's taskbar preview shows its content, so its frames go on.
    fn minimized_keeps_frames(&self) -> bool {
        true
    }

    /// A window whose task drew before its window host connected keeps its frame target, whose
    /// frames are handed over once the window host has the window; any other gets a new one
    /// on the window host's connection.
    fn open_frames(&mut self, host: HostId, window: i32) {
        match self.remotes.get(&window) {
            Some(remote) if remote.is_waiting() => {}
            _ => {
                let (Some(gpu), Some(link)) = (&self.gpu, self.links.get(&host)) else {
                    return;
                };
                let remote = RemoteWindow::new(
                    window,
                    Arc::clone(link),
                    Arc::clone(gpu),
                    self.drawn.clone(),
                    self.logger.clone(),
                );
                if let Some(old) = self.remotes.insert(window, remote) {
                    old.close();
                }
            }
        }
    }

    fn hand_over_frames(&mut self, host: HostId, window: i32) {
        let Some(link) = self.links.get(&host) else {
            return;
        };
        if let Some(remote) = self
            .remotes
            .get(&window)
            .filter(|remote| remote.is_waiting())
        {
            remote.attach(Arc::clone(link));
        }
    }

    fn close_frames(&mut self, window: i32) {
        if let Some(remote) = self.remotes.remove(&window) {
            remote.close();
        }
    }

    /// Every task with a window takes its frames from now on, whether or not its window host
    /// has connected: the first ones are often its splash screen, drawn once. A task whose
    /// window went before its window host connected lets its texture go.
    fn routes(&mut self, routes: &[Route]) {
        if let Some(gpu) = &self.gpu {
            for route in routes {
                self.remotes.entry(route.window).or_insert_with(|| {
                    RemoteWindow::waiting(
                        route.window,
                        Arc::clone(gpu),
                        self.drawn.clone(),
                        self.logger.clone(),
                    )
                });
            }
        }
        self.remotes.retain(|window, remote| {
            let keep = !remote.is_waiting() || routes.iter().any(|route| route.window == *window);
            if !keep {
                remote.close();
            }
            keep
        });
        let routed: Vec<(u32, Arc<RemoteWindow>)> = routes
            .iter()
            .filter_map(|route| {
                let remote = self.remotes.get(&route.window)?;
                remote.drawn_by(route.task_id);
                Some((route.display_id, Arc::clone(remote)))
            })
            .collect();
        self.router.set_routes(routed);
    }

    fn unroute(&mut self) {
        self.router.set_routes([]);
    }

    fn listed(&mut self, windows: Vec<i32>) {
        *self.listing.lock().unwrap_or_else(|e| e.into_inner()) = windows;
        self.listed.ring();
    }

    fn frames_shown(&mut self) -> u64 {
        self.router.frames_shown()
    }

    fn recover_device(&mut self) {
        let Some(gpu) = self.gpu.clone() else {
            return;
        };
        match gpu.recover() {
            Ok(Some((reason, generation))) => self.log(&format!(
                "the GPU was reset (0x{:08x}); made a new Direct3D device for the task \
                 windows' textures (number {generation})",
                reason as u32
            )),
            Ok(None) => {}
            Err(why) => self.log(&format!(
                "the GPU was reset, and a new Direct3D device cannot be made yet: {why}"
            )),
        }
    }

    fn gpu_generation(&mut self) -> u64 {
        self.gpu.as_ref().map_or(0, |gpu| gpu.resets())
    }

    /// It changes the moment the renderer finds its device lost, in its own process or in this
    /// one.
    fn renderer_generation(&mut self) -> u64 {
        self.renderer_generation.as_ref().map_or(0, |seen| seen())
    }

    fn gpu_reset_seen(&mut self) {
        self.gpu_resets_seen.ring();
    }

    fn recover(&mut self, stall: &Stall, packages: Vec<String>) {
        if let Some(recover) = &self.recover {
            recover(stall, packages);
        }
    }

    fn blank_frames(&mut self) -> Vec<(i32, bool)> {
        super::surfaces::blank_frames()
    }

    fn watch_blank_frames(&mut self, tasks: &[i32]) {
        super::surfaces::watch_blank_frames(tasks, self.look.callback());
    }

    fn start_cover_events(&mut self) -> Result<(), String> {
        let events =
            super::occlusion::CoverEvents::start(self.looks.names, self.covers.callback())?;
        self.cover_events = Some(events);
        Ok(())
    }

    fn stop_cover_events(&mut self) {
        self.cover_events = None;
    }

    /// The window marks name windows.
    fn covered_windows(&mut self) -> BTreeSet<i32> {
        super::occlusion::hidden_task_windows(self.looks.names)
    }

    fn desktop_monitors(&mut self) -> Vec<DesktopMonitor> {
        crate::window_monitors::desktop_monitors()
    }

    fn caption_band_at(&mut self, dpi: u32) -> CaptionBand {
        crate::app_window::window::caption_band_at(dpi, self.looks.model)
    }

    fn records(&mut self) -> Option<Arc<dyn AppPlaces>> {
        self.places.clone()
    }

    fn remembered_monitor(&mut self, places: &Arc<dyn AppPlaces>, package: &str) -> Option<String> {
        places.monitor(package)
    }

    fn remembered_closed_size(
        &mut self,
        places: &Arc<dyn AppPlaces>,
        package: &str,
    ) -> Option<ClosedSize> {
        places.closed_size(package)
    }

    fn remember_closed_size(
        &mut self,
        places: &Arc<dyn AppPlaces>,
        package: &str,
        closed: ClosedSize,
    ) -> Result<(), String> {
        places.remember_closed_size(package, closed)
    }

    /// Publishes which task windows are the active window, for the game controllers, which
    /// reach the guest only while one is, and the window with the keyboard focus, which hears
    /// their changes.
    fn focus(&mut self, focus: &Focus) {
        FOCUSED_WINDOWS.store(focus.windows, Ordering::Relaxed);
        let focused_host = focus
            .keyboard
            .and_then(|(task_id, host)| Some((task_id, Arc::clone(self.links.get(&host)?))));
        let mut told = FOCUSED_HOST.lock().unwrap_or_else(|e| e.into_inner());
        if told.as_ref().map(|(id, _)| *id) != focused_host.as_ref().map(|(id, _)| *id) {
            // The window that takes the focus hears every controller at its next change; the
            // one that lost it let go of what they held when it lost the keyboard focus.
            *PADS_TOLD.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        *told = focused_host;
        drop(told);
        KEPT_FOCUS.store(focus.kept, Ordering::Relaxed);
        controllers_reach_changed();
    }

    fn focused(&mut self, any: bool) {
        if let Some(fronts) = &self.fronts {
            // A touch gestures thread that ended has put the user's value back already.
            let _ = fronts.send(any);
        }
    }

    fn windows_shown(&mut self, shown: bool) {
        (self.shown)(shown);
        self.trim_wake.ring();
    }

    /// Tells the device's idle rule how many windows exist (the tasks with a window and the
    /// window programs connected, which may show a splash before their task has one), and has
    /// the device made ahead of the first frame of a window that appears while it is gone: on
    /// a thread of its own, so the manager goes on meanwhile, while the window program makes
    /// its window. Its first call for a surface, or the renderer's first frame, waits for that
    /// device rather than making another.
    fn note_windows(&mut self) {
        let Some(device) = &self.device else {
            return;
        };
        let windows = self.remotes.len() + self.links.len();
        let (appeared, changed) = {
            let mut device = device.lock().unwrap_or_else(|e| e.into_inner());
            let before = device.in_use();
            let appeared = device.windows_open(windows, Instant::now());
            (appeared, device.in_use() != before)
        };
        // The last window went, or the first came: the device's release moves.
        if changed {
            self.trim_wake.ring();
        }
        if !appeared {
            return;
        }
        let Some(gpu) = self.gpu.clone() else {
            return;
        };
        if gpu.is_made() {
            return;
        }
        let logger = self.logger.clone();
        let spawned = thread::Builder::new()
            .name(self.looks.names.thread("wm-device"))
            .spawn(move || {
                if let Err(why) = gpu.prepare() {
                    note(
                        logger.as_deref(),
                        &format!(
                            "could not make the task windows' Direct3D device ahead of a \
                             window: {why}; the window's first frame tries again"
                        ),
                    );
                }
            });
        if let Err(why) = spawned {
            self.log(&format!(
                "could not start making the task windows' Direct3D device ahead of a window: \
                 {why}; the window's first frame makes it"
            ));
        }
    }

    fn trace_resized(&mut self, task_id: i32, size: (u32, u32)) {
        trace_stage(
            self.logger.as_deref(),
            task_id,
            "wm.window_resized",
            size,
            "",
        );
    }

    fn sized(&mut self, task_id: i32, size: (u32, u32), requests: &[TaskRequest]) {
        if let Some(sized) = &self.sized {
            sized(task_id, size, requests);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use dsx_protocol::queue::Bell;
    use dsx_transport::{Closer, Connection, Listener, Stop, TransportError};

    use super::{accept_hosts, ManagerEventOf, ManagerWakeOf};

    /// The build, names and display numbers of a test's window manager.
    const TEST_LOOKS: super::HostsLooks = super::HostsLooks {
        build: "test-wm",
        names: &crate::app_window::test_looks::NAMES,
        model: &crate::compositor::display_model::TRACED,
    };

    /// An app of a test's guest.
    #[derive(Clone)]
    struct TestApp;

    impl crate::tasks::AppLook for TestApp {
        fn package_name(&self) -> &str {
            "com.example.app"
        }
        fn display_name(&self) -> &str {
            "App"
        }
        fn icon_png(&self) -> &[u8] {
            &[]
        }
        fn caption_icon_png(&self) -> &[u8] {
            &[]
        }
        fn multiple_windows(&self) -> bool {
            false
        }
    }

    impl crate::compositor::window_hosts::HostedApp for TestApp {
        fn guest() -> &'static crate::guest_model::GuestModel {
            &crate::guest_model::TEST_GUEST
        }
        fn set_caption_icon_png(&mut self, _: Vec<u8>) {}
    }

    /// How long a test lets a thread that should stay asleep go on, to see it does.
    const STAYS_ASLEEP: Duration = Duration::from_millis(300);

    /// Waits until `count` reaches `want`, for at most ten seconds.
    fn reaches(count: &AtomicUsize, want: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < want {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// A listener that cannot make the next pipe instance: every take fails at once.
    struct Failing(Arc<AtomicUsize>);

    impl Listener for Failing {
        fn accept(&mut self, _: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(TransportError::Io {
                kind: std::io::ErrorKind::OutOfMemory,
                message: "no pipe instance can be made".into(),
            })
        }
        fn closer(&self) -> Closer {
            Closer::new(|| {})
        }
    }

    #[test]
    fn nfr3_rings_before_the_manager_takes_its_wake_send_one_event() {
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = ManagerWakeOf::<TestApp>::look(&tx);
        wake.ring();
        wake.ring();
        (wake.callback())();
        assert!(matches!(rx.try_recv(), Ok(ManagerEventOf::Look)));
        assert!(
            rx.try_recv().is_err(),
            "one event for every ring before it is taken"
        );
        wake.taken();
        wake.ring();
        assert!(matches!(rx.try_recv(), Ok(ManagerEventOf::Look)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn nfr3_a_listener_that_keeps_failing_waits_for_a_connection_to_end_not_for_a_time() {
        let tries = Arc::new(AtomicUsize::new(0));
        let listener = Failing(Arc::clone(&tries));
        let (tx, _rx) = std::sync::mpsc::channel::<ManagerEventOf<TestApp>>();
        let stop = Stop::new();
        let again = Bell::new();
        let thread = {
            let stop = stop.clone();
            let again = again.clone();
            std::thread::spawn(move || {
                accept_hosts(
                    Box::new(listener),
                    TEST_LOOKS,
                    tx,
                    || None,
                    None,
                    stop,
                    again,
                    None,
                )
            })
        };
        // A failure is tried again at once: it may have been one client's.
        assert!(reaches(&tries, 2));
        // A second one in a row is the listener's: it sleeps until something can change it.
        std::thread::sleep(STAYS_ASLEEP);
        assert_eq!(tries.load(Ordering::SeqCst), 2);
        // A connection that ended, or a window program about to dial: one more try each.
        again.ring();
        assert!(reaches(&tries, 3));
        std::thread::sleep(STAYS_ASLEEP);
        assert_eq!(tries.load(Ordering::SeqCst), 3);
        // The stop ends it.
        stop.stop();
        thread.join().unwrap();
        assert_eq!(tries.load(Ordering::SeqCst), 3);
    }
    #[test]
    fn nfr8_the_windows_manager_keeps_the_shared_timing() {
        use crate::compositor::window_sizing::vectors::TIMING;
        // The manager paces its looks with ManagerLooks, at the shared tick.
        assert_eq!(crate::compositor::window_sizing::MANAGER_TICK, TIMING.tick);
        assert_eq!(super::PRESENT_WAIT, TIMING.present_wait);
    }
}
