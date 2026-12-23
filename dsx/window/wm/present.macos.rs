//! Each task window's frames, from the renderer to its window host.
//!
//! The renderer's frames come per guest display. The manager's routes say which task window
//! each display's frames are for; frames of any other display are dropped. Each window has
//! two shared surfaces ([`FrameSlots`]): the renderer writes one while the window host shows
//! the other, and the window host is told of each new surface (`FrameTexture`, its Mach port
//! sent alongside) and of each frame in it (`Frame`).
//!
//! A window takes its task's frames from the moment it has a route, before its window host
//! has connected: the first ones are often the app's splash screen, drawn once. Until the
//! window host is there they go into one surface, which keeps the newest
//! ([`EarlyFrames`]); when the window host has the window it is handed that surface and
//! shown that frame at once ([`Presenter::hand_over`]).
//!
//! A surface is at least as large as the frames written into it and is made again only when
//! a frame does not fit, so resizing a window does not remake it; each frame says how much of
//! the surface it fills. A window whose route is withdrawn (it was closed, or minimized: a
//! minimized window here shows nothing) lets go of its surfaces at once, and the renderer of
//! what it held for that display.
//!
//! A frame that waits while the window host still shows the last one goes without its answer
//! after [`super::frame_slots::PRESENT_WAIT`]. The presenter says when the next such deadline
//! is ([`Presenter::next_due`]), and wakes the window manager's loop when an earlier one
//! appears, so the loop runs [`Presenter::tick`] then and at no other time.
//!
//! The renderer runs in a process of its own (the subsystem's graphics renderer): its requests for
//! a frame's surface, and its word that a frame is in it, reach [`Presenter::target_for`] and
//! [`FrameSink::copied`] over its connection.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::compositor::blank_frames::{BlankChanged, BlankFrames};
use crate::compositor::early_frames::EarlyFrames;
use crate::compositor::frame_buffers::{sample_points, uniform_colour};
use crate::compositor::resize_queue::DrawnFrames;
use crate::compositor::window_hosts::HostId;
use crate::compositor::window_manager::Route;
use dsx_protocol::window_host::types::envelope::Body;
use dsx_protocol::window_host::types::{Frame, FrameTexture};

use super::frame_sink::FrameSink;
use super::frame_slots::{earlier_due, Announce, FrameSlots, SLOTS};
use super::hosts::HostLink;
use crate::compositor::surface::Surface;
use crate::compositor::surface_port::SurfacePorts;
use crate::program_names::names;

/// How long the handing of a surface to a window host waits for the window host's Mach port.
///
/// The window host says its Mach hello before its `Attach`, and the surfaces are handed over
/// only after the `Attach`, so the hello is normally filed already and
/// [`SurfacePorts::send`] returns at once. It waits on the event that files a hello (a
/// condition variable the Mach service's thread signals), never on a timer; this is only the
/// bound on that wait, for the moment between the hello being queued in the kernel and the
/// service's thread filing it. A window host whose hello never comes (its program could not
/// reach the Mach service) waits out the bound once ([`Presenter::portless`]); its surfaces then go
/// as global surfaces found by their IDs.
const PORT_WAIT: Duration = Duration::from_millis(200);

/// The largest frame taken, in pixels on a side. A size beyond it is a broken guest.
const MAX_SIDE: u32 = 16384;

/// What is told when a frame that waits for its window host's answer has a deadline earlier
/// than the loop knows of.
pub type FramesDue = Arc<dyn Fn() + Send + Sync>;

struct TaskSurface {
    surface: Surface,
    texture_id: u64,
    /// How the window host finds the surface: 0 for one sent as a Mach port, else the global
    /// surface's ID.
    handle: u64,
}

/// One task window: the task that draws into it, the window host showing it, and its
/// surfaces.
struct Shown {
    window: i32,
    /// The guest task that draws into the window: its own, or the one that took it over after
    /// a GPU reset.
    drawing: i32,
    /// The window host's connection; `None` until it has the window.
    link: Option<Arc<HostLink>>,
    /// What has reached the window host of the surface and the frames in it.
    early: EarlyFrames,
    slots: FrameSlots,
    surfaces: [Option<TaskSurface>; SLOTS],
    /// The slot the renderer copies into on the GPU now.
    copying: Option<usize>,
}

impl Shown {
    /// A window whose window host has not connected yet.
    fn waiting(window: i32) -> Shown {
        Shown {
            window,
            drawing: window,
            link: None,
            early: EarlyFrames::waiting(),
            slots: FrameSlots::new(),
            surfaces: std::array::from_fn(|_| None),
            copying: None,
        }
    }

    /// A window the window host on `link` shows.
    fn linked(window: i32, link: Arc<HostLink>) -> Shown {
        Shown {
            link: Some(link),
            early: EarlyFrames::linked(),
            ..Shown::waiting(window)
        }
    }

    /// The window shows nothing for now: its surfaces go, and the next frame makes new ones,
    /// which its window host is told of.
    fn release(&mut self) {
        self.surfaces = std::array::from_fn(|_| None);
        self.slots.reset();
        self.copying = None;
        self.early = EarlyFrames::linked();
    }
}

#[derive(Default)]
struct State {
    /// The task windows that take frames, by window.
    windows: HashMap<i32, Shown>,
    /// The window each routed display's frames go to.
    displays: HashMap<u32, i32>,
    next_texture: u64,
    /// The deadline the window manager's loop last read, or was woken for.
    due_told: Option<Instant>,
}

/// Where the renderer's frames go.
pub struct Presenter {
    state: Mutex<State>,
    ports: Option<Arc<SurfacePorts>>,
    /// Told of each display no longer shown, so the renderer lets go of what it held for it.
    #[allow(clippy::type_complexity)]
    forget: Mutex<Option<Box<dyn Fn(u32) + Send + Sync>>>,
    /// How many frames reached a task window: after a GPU reset, a guest that draws none has a
    /// compositor that did not recover.
    frames_shown: AtomicU64,
    /// Told of each frame an app drew, so a size of a drag held back for it may go.
    drawn: DrawnFrames,
    /// The windows the manager watches for frames that stay one colour.
    blank: Mutex<BlankFrames>,
    /// Wakes the window manager's loop for an earlier deadline.
    frames_due: FramesDue,
    /// The window host processes, by ID, whose Mach hello did not come within [`PORT_WAIT`]:
    /// their next surfaces take a port only if the hello has come since, without waiting again.
    portless: Mutex<HashSet<u32>>,
}

impl Presenter {
    pub fn new(
        ports: Option<Arc<SurfacePorts>>,
        drawn: DrawnFrames,
        frames_due: FramesDue,
    ) -> Presenter {
        Presenter {
            state: Mutex::new(State {
                next_texture: 1,
                ..State::default()
            }),
            ports,
            forget: Mutex::new(None),
            frames_shown: AtomicU64::new(0),
            drawn,
            blank: Mutex::new(BlankFrames::new()),
            frames_due,
            portless: Mutex::new(HashSet::new()),
        }
    }

    /// How many frames have reached a task window so far.
    pub fn frames_shown(&self) -> u64 {
        self.frames_shown.load(Ordering::Relaxed)
    }

    /// Tells `forget` of each display no longer shown: the renderer (in its own process)
    /// lets go of what it holds for it.
    pub fn on_forget(&self, forget: Box<dyn Fn(u32) + Send + Sync>) {
        *self.forget.lock().unwrap_or_else(|e| e.into_inner()) = Some(forget);
    }

    /// The window manager's Mach service, when it has one: surfaces go to the renderer
    /// process through it too.
    pub fn ports(&self) -> Option<&Arc<SurfacePorts>> {
        self.ports.as_ref()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn forget_displays(&self, displays: Vec<u32>) {
        if displays.is_empty() {
            return;
        }
        if let Some(forget) = self
            .forget
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            for display_id in displays {
                forget(display_id);
            }
        }
    }

    /// The `IOSurfaceRef` to put display `display_id`'s next frame in: of `exact`ly
    /// `width` x `height` pixels for a copy on the GPU, at least that for a frame written by the
    /// CPU. Null drops the frame. The surface stays valid until the display gets another or is
    /// no longer shown.
    pub fn target_for(&self, display_id: u32, width: u32, height: u32, exact: bool) -> *mut c_void {
        self.target_with_serial(display_id, width, height, exact).0
    }

    /// As [`Presenter::target_for`], with the serial of the surface that was given: no two
    /// surfaces made by this presenter have the same one, which an address or a system surface
    /// ID, both reused after a surface is freed, cannot promise.
    pub fn target_with_serial(
        &self,
        display_id: u32,
        width: u32,
        height: u32,
        exact: bool,
    ) -> (*mut c_void, u64) {
        let none = (std::ptr::null_mut(), 0);
        if !valid_size(width, height) {
            return none;
        }
        let mut guard = self.lock();
        let State {
            windows,
            displays,
            next_texture,
            ..
        } = &mut *guard;
        let Some(shown) = displays
            .get(&display_id)
            .and_then(|window| windows.get_mut(window))
        else {
            return none;
        };
        let slot = shown.slots.begin();
        match self.surface(next_texture, shown, slot, (width, height), exact) {
            Some(target) => {
                let given = (target.surface.as_raw(), target.texture_id);
                shown.copying = Some(slot);
                given
            }
            None => {
                shown.slots.abandon();
                none
            }
        }
    }

    /// From now on each display's frames go to the window `routes` say. A window with a route
    /// takes its frames whether or not its window host has connected. One whose window host
    /// has not connected and that has no route any more goes; one that is shown and has no
    /// route (it was minimized) lets go of its surfaces until it has one again.
    pub fn set_routes(&self, routes: &[Route]) {
        let mut forgotten = Vec::new();
        {
            let mut guard = self.lock();
            let state = &mut *guard;
            state.windows.retain(|window, shown| {
                if routes.iter().any(|route| route.window == *window) {
                    return true;
                }
                if shown.link.is_none() {
                    return false;
                }
                shown.release();
                true
            });
            for route in routes {
                let shown = state
                    .windows
                    .entry(route.window)
                    .or_insert_with(|| Shown::waiting(route.window));
                shown.drawing = route.task_id;
            }
            let displays: HashMap<u32, i32> = routes
                .iter()
                .map(|route| (route.display_id, route.window))
                .collect();
            for (display_id, window) in &state.displays {
                if displays.get(display_id) != Some(window) {
                    forgotten.push(*display_id);
                }
            }
            state.displays = displays;
        }
        self.forget_displays(forgotten);
    }

    /// The window host on `link` is about to be sent `window`: its frames go to that window
    /// host from now on. A window whose window host had not connected keeps its surface and
    /// frame, which are handed over once the window host has the window
    /// ([`Presenter::hand_over`]); any other gets new surfaces, told to that window host.
    pub fn open(&self, window: i32, link: Arc<HostLink>) {
        let mut forgotten = Vec::new();
        {
            let mut state = self.lock();
            if state
                .windows
                .get(&window)
                .is_some_and(|shown| shown.link.is_none())
            {
                return;
            }
            let mut shown = Shown::linked(window, link);
            if let Some(old) = state.windows.remove(&window) {
                shown.drawing = old.drawing;
                // The renderer let go of the old surfaces, so it takes the new ones.
                forgotten = state
                    .displays
                    .iter()
                    .filter(|(_, on)| **on == window)
                    .map(|(display_id, _)| *display_id)
                    .collect();
            }
            state.windows.insert(window, shown);
        }
        self.forget_displays(forgotten);
    }

    /// The window host on `link` was sent `window`: it is told of the surface the frames its
    /// task drew before it connected are in, and shown the newest of them.
    pub fn hand_over(&self, window: i32, link: Arc<HostLink>) {
        let mut guard = self.lock();
        let State {
            windows,
            next_texture,
            ..
        } = &mut *guard;
        let Some(shown) = windows.get_mut(&window) else {
            return;
        };
        if shown.link.is_some() {
            return;
        }
        let handover = shown.early.link(shown.surfaces[0].is_some());
        shown.link = Some(Arc::clone(&link));
        if handover.texture {
            if let Err(why) = self.hand_surface(&link, window, &mut shown.surfaces[0], next_texture)
            {
                // The next frame makes a surface the window host can open.
                names().log(&format!(
                    "could not hand task window {window}'s first frames to it: {why}"
                ));
                shown.surfaces = std::array::from_fn(|_| None);
                return;
            }
        }
        // A frame being copied now is newer, and goes when it is in.
        if shown.copying.is_some() {
            return;
        }
        if let Some(content) = handover.frame {
            if let Some(announce) = shown.slots.written(0, content, Instant::now()) {
                announce_frame(shown, announce);
            }
        }
    }

    /// `window` is gone: its frames go nowhere, and its surfaces are let go.
    pub fn close(&self, window: i32) {
        self.lock().windows.remove(&window);
    }

    /// The connection `host` was ended: the windows it showed take no more frames.
    pub fn drop_host(&self, host: HostId) {
        self.lock()
            .windows
            .retain(|_, shown| shown.link.as_ref().is_none_or(|link| link.id() != host));
    }

    /// The window host that shows `window`, while one does.
    pub fn host_of(&self, window: i32) -> Option<HostId> {
        let state = self.lock();
        let shown = state.windows.get(&window)?;
        shown.link.as_ref().map(|link| link.id())
    }

    /// The window host on `host` showed frame `sequence` of `window`: the frame that waited
    /// goes.
    pub fn presented(&self, host: HostId, window: i32, sequence: u64, now: Instant) {
        let mut state = self.lock();
        let Some(shown) = state.windows.get_mut(&window) else {
            return;
        };
        if shown.link.as_ref().is_none_or(|link| link.id() != host) {
            return;
        }
        if let Some(announce) = shown.slots.presented(sequence, now) {
            announce_frame(shown, announce);
        }
    }

    /// When the next frame that waits for its window host's answer goes without it; `None`
    /// while none waits. The window manager's loop reads it before it sleeps, and is woken
    /// when a frame comes to wait with an earlier deadline.
    pub fn next_due(&self) -> Option<Instant> {
        let mut state = self.lock();
        let due = state
            .windows
            .values()
            .filter_map(|shown| shown.slots.due())
            .min();
        state.due_told = due;
        due
    }

    /// The window hosts late to answer: their next frame goes without the answer.
    pub fn tick(&self, now: Instant) {
        let mut state = self.lock();
        for shown in state.windows.values_mut() {
            if let Some(announce) = shown.slots.overdue(now) {
                announce_frame(shown, announce);
            }
        }
    }

    /// The window host of process `process_id` went away: its Mach port is of no more use.
    pub fn host_gone(&self, process_id: u32) {
        if let Some(ports) = &self.ports {
            ports.forget(process_id);
        }
        self.portless
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&process_id);
    }

    /// Sends `surface` as texture `texture_id` to the window host whose process is `pid` as a
    /// Mach port. False when the window manager has no Mach service, or the window host's port
    /// did not come (within [`PORT_WAIT`], or at once for a window host that already missed
    /// it once), or the send failed: the surface must then go as a global one.
    fn send_by_port(&self, pid: u32, texture_id: u64, surface: &Surface) -> bool {
        let Some(ports) = &self.ports else {
            return false;
        };
        let mut portless = self.portless.lock().unwrap_or_else(|e| e.into_inner());
        let wait = if portless.contains(&pid) {
            Duration::ZERO
        } else {
            PORT_WAIT
        };
        let sent = ports.send(pid, texture_id, surface, wait);
        if sent {
            portless.remove(&pid);
        } else {
            portless.insert(pid);
        }
        sent
    }

    /// The windows whose frames are looked at for one colour from now on, and what is told
    /// when one of them turns one colour or stops being so.
    pub fn watch_blank_frames(&self, windows: &[i32], changed: BlankChanged) {
        self.blank
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watch(windows, changed);
    }

    /// Whether the newest frame of each watched window was one colour.
    pub fn blank_frames(&self) -> Vec<(i32, bool)> {
        self.blank
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .frames()
    }

    /// The surface of `slot` for `shown`, made (and announced, once its window host has the
    /// window) when it is missing or a frame of `size` does not fit it. The renderer copies on
    /// the GPU only into a surface of `exact`ly its color buffer's size, which changes only
    /// with the guest's display.
    fn surface<'a>(
        &self,
        next_texture: &mut u64,
        shown: &'a mut Shown,
        slot: usize,
        size: (u32, u32),
        exact: bool,
    ) -> Option<&'a TaskSurface> {
        let fits = shown.surfaces[slot].as_ref().is_some_and(|have| {
            let (width, height) = have.surface.size();
            if exact {
                (width, height) == size
            } else {
                width >= size.0 && height >= size.1
            }
        });
        if !fits {
            shown.surfaces[slot] = None;
            let texture_id = *next_texture;
            *next_texture += 1;
            let made = self.make_surface(shown.link.as_deref(), shown.window, texture_id, size);
            match made {
                Ok(surface) => {
                    shown.surfaces[slot] = Some(surface);
                    shown.early.texture_made();
                }
                Err(why) => {
                    names().log(&format!(
                        "task window {}'s frames cannot be shown: {why}",
                        shown.window
                    ));
                    return None;
                }
            }
        }
        shown.surfaces[slot].as_ref()
    }

    /// A surface of `size` for `window`, as texture `texture_id`. With its window host's
    /// `link` it is handed over now: as a Mach port where the window host has said hello to the
    /// window manager's Mach service, else as a global surface found by its ID. Without one it
    /// is kept for the window host, to be handed over when it connects: private when the window
    /// manager has a Mach service, else global.
    fn make_surface(
        &self,
        link: Option<&HostLink>,
        window: i32,
        texture_id: u64,
        (width, height): (u32, u32),
    ) -> Result<TaskSurface, String> {
        let Some(link) = link else {
            let global = self.ports.is_none();
            let surface = Surface::create(width, height, global)?;
            let handle = if global { u64::from(surface.id()) } else { 0 };
            return Ok(TaskSurface {
                surface,
                texture_id,
                handle,
            });
        };
        let mut sent = None;
        if self.ports.is_some() {
            let private = Surface::create(width, height, false)?;
            if self.send_by_port(link.process_id(), texture_id, &private) {
                sent = Some(private);
            }
        }
        let (surface, handle) = match sent {
            Some(surface) => (surface, 0),
            None => {
                let global = Surface::create(width, height, true)?;
                let id = u64::from(global.id());
                (global, id)
            }
        };
        let announced = link.send(Body::FrameTexture(FrameTexture {
            task_id: window,
            texture_id,
            handle,
            width,
            height,
        }));
        if !announced {
            return Err("its window has closed".into());
        }
        Ok(TaskSurface {
            surface,
            texture_id,
            handle,
        })
    }

    /// Tells the window host on `link` of the surface kept in `slot` for `window` before it
    /// connected. A private surface goes as a Mach port; when the window host's port does not
    /// come, the frame in it is copied into a global surface, under a new texture, which the
    /// renderer is given from then on.
    fn hand_surface(
        &self,
        link: &HostLink,
        window: i32,
        slot: &mut Option<TaskSurface>,
        next_texture: &mut u64,
    ) -> Result<(), String> {
        let Some(have) = slot.as_mut() else {
            return Ok(());
        };
        if have.handle == 0 {
            let sent = self.send_by_port(link.process_id(), have.texture_id, &have.surface);
            if !sent {
                let global = copy_to_global(&have.surface)?;
                have.handle = u64::from(global.id());
                have.surface = global;
                have.texture_id = *next_texture;
                *next_texture += 1;
            }
        }
        let (width, height) = have.surface.size();
        let announced = link.send(Body::FrameTexture(FrameTexture {
            task_id: window,
            texture_id: have.texture_id,
            handle: have.handle,
            width,
            height,
        }));
        if !announced {
            return Err("its window has closed".into());
        }
        Ok(())
    }

    /// Whether the frame of `content` pixels in `slot` is one colour, when its window is
    /// watched for that: what is to be told when that changed.
    fn look_for_blank(
        &self,
        shown: &Shown,
        slot: usize,
        content: (u32, u32),
    ) -> Option<BlankChanged> {
        let mut blank = self.blank.lock().unwrap_or_else(|e| e.into_inner());
        if !blank.is_watched(shown.window) {
            return None;
        }
        let surface = &shown.surfaces[slot].as_ref()?.surface;
        // A failed read says nothing about the frame: the last answer stands.
        let one = surface
            .read(|bytes, stride| one_colour(bytes, stride, content))
            .ok()
            .flatten()?;
        blank.note(shown.window, one)
    }

    /// A frame of `content` pixels is in `slot` of `shown`. Its window host is told of it now,
    /// or once it shows the last one; before the window host connected, it is kept for it.
    /// Returns whether the loop is to be woken for an earlier deadline.
    fn frame_in(
        &self,
        shown: &mut Shown,
        slot: usize,
        content: (u32, u32),
        due_told: &mut Option<Instant>,
    ) -> bool {
        self.frames_shown.fetch_add(1, Ordering::Relaxed);
        if !shown.early.frame(content) {
            // No window host yet: the frame stays in the surface until one connects, and is
            // shown then, so the window need not ask the guest for one.
            shown.slots.abandon();
            self.drawn.frame_arrived(shown.drawing);
            return false;
        }
        // The app has drawn this size: the next size of a drag may go to it.
        self.drawn.frame_drawn(shown.drawing, content);
        if let Some(announce) = shown.slots.written(slot, content, Instant::now()) {
            announce_frame(shown, announce);
        }
        earlier_due(due_told, shown.slots.due())
    }

    /// Wakes the loop and the manager when the frame said so.
    fn tell(&self, due: bool, blank: Option<BlankChanged>) {
        if due {
            (self.frames_due)();
        }
        if let Some(changed) = blank {
            changed();
        }
    }
}

/// Copies the frame in `surface` into a new global surface of its size.
fn copy_to_global(surface: &Surface) -> Result<Surface, String> {
    let (width, height) = surface.size();
    let global = Surface::create(width, height, true)?;
    let row = width as usize * 4;
    let pixels = surface.read(|bytes, stride| {
        let mut pixels = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            let start = y * stride;
            pixels.extend_from_slice(bytes.get(start..start + row)?);
        }
        Some(pixels)
    })?;
    let pixels = pixels.ok_or("the kept frame could not be read")?;
    global.write(width, height, &pixels)?;
    Ok(global)
}

/// Whether the frame of `content` pixels at the top left of `bytes` (four bytes a pixel,
/// `stride` bytes a row) is one colour, by the same grid of samples the Windows host reads.
/// `None` when the frame is empty or the samples fall outside `bytes`.
fn one_colour(bytes: &[u8], stride: usize, content: (u32, u32)) -> Option<bool> {
    if content.0 == 0 || content.1 == 0 {
        return None;
    }
    let samples: Option<Vec<[u8; 4]>> = sample_points(content)
        .into_iter()
        .map(|(x, y)| {
            let at = y as usize * stride + x as usize * 4;
            bytes.get(at..at + 4).map(|p| [p[0], p[1], p[2], p[3]])
        })
        .collect();
    Some(uniform_colour(&samples?).is_some())
}

/// Tells the window host that frame `announce` is in its surface.
fn announce_frame(shown: &Shown, announce: Announce) {
    let (Some(surface), Some(link)) = (&shown.surfaces[announce.slot], &shown.link) else {
        return;
    };
    link.send(Body::Frame(Frame {
        task_id: shown.window,
        texture_id: surface.texture_id,
        sequence: announce.sequence,
        width: announce.content.0,
        height: announce.content.1,
        ..Default::default()
    }));
}

fn valid_size(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= MAX_SIDE && height <= MAX_SIDE
}

impl FrameSink for Presenter {
    fn pixels(&self, display_id: u32, width: u32, height: u32, rgba: &[u8]) {
        if !valid_size(width, height) {
            return;
        }
        let (due, blank) = {
            let mut guard = self.lock();
            let State {
                windows,
                displays,
                next_texture,
                due_told,
            } = &mut *guard;
            let Some(shown) = displays
                .get(&display_id)
                .and_then(|window| windows.get_mut(window))
            else {
                return;
            };
            let slot = shown.slots.begin();
            let written = match self.surface(next_texture, shown, slot, (width, height), false) {
                Some(target) => target.surface.write_rgba(width, height, rgba),
                None => Err(String::new()),
            };
            if let Err(why) = written {
                shown.slots.abandon();
                if !why.is_empty() {
                    names().log(&format!(
                        "a frame of task window {} was dropped: {why}",
                        shown.window
                    ));
                }
                return;
            }
            let blank = self.look_for_blank(shown, slot, (width, height));
            (self.frame_in(shown, slot, (width, height), due_told), blank)
        };
        self.tell(due, blank);
    }

    fn target(&self, display_id: u32, width: u32, height: u32) -> *mut c_void {
        self.target_for(display_id, width, height, true)
    }

    fn copied(&self, display_id: u32, width: u32, height: u32) {
        let (due, blank) = {
            let mut guard = self.lock();
            let State {
                windows,
                displays,
                due_told,
                ..
            } = &mut *guard;
            let Some(shown) = displays
                .get(&display_id)
                .and_then(|window| windows.get_mut(window))
            else {
                return;
            };
            let Some(slot) = shown.copying.take() else {
                return;
            };
            let blank = self.look_for_blank(shown, slot, (width, height));
            (self.frame_in(shown, slot, (width, height), due_told), blank)
        };
        self.tell(due, blank);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_protocol::window_host::decode;
    use std::sync::atomic::AtomicUsize;

    const HOST: HostId = HostId(1);

    fn route(window: i32, host: Option<HostId>) -> Route {
        Route {
            display_id: 1,
            window,
            task_id: window,
            host,
        }
    }

    fn presenter() -> (Presenter, Arc<AtomicUsize>) {
        let woken = Arc::new(AtomicUsize::new(0));
        let wake = Arc::clone(&woken);
        let presenter = Presenter::new(
            None,
            DrawnFrames::new(),
            Arc::new(move || {
                wake.fetch_add(1, Ordering::SeqCst);
            }),
        );
        (presenter, woken)
    }

    /// One frame of `size` drawn on the GPU into display 1.
    fn draw(presenter: &Presenter, size: (u32, u32)) -> u64 {
        let (raw, serial) = presenter.target_with_serial(1, size.0, size.1, true);
        assert!(!raw.is_null());
        presenter.copied(1, size.0, size.1);
        serial
    }

    /// The window host on `link` connects and is sent window `window`, as the manager does.
    fn connect(presenter: &Presenter, window: i32, link: HostLink) {
        let link = Arc::new(link);
        presenter.open(window, Arc::clone(&link));
        presenter.hand_over(window, link);
    }

    /// What the window host on `sent` was sent.
    fn bodies(sent: &Mutex<Vec<Vec<u8>>>) -> Vec<Body> {
        sent.lock()
            .unwrap()
            .drain(..)
            .filter_map(|frame| decode(&frame).ok()?.body)
            .collect()
    }

    #[test]
    fn pr3_a_surface_made_again_in_the_place_of_an_old_one_is_a_new_texture() {
        let (presenter, _) = presenter();
        presenter.set_routes(&[route(7, Some(HOST))]);
        connect(&presenter, 7, HostLink::silent(HOST, 1));
        let mut serials = Vec::new();
        // A resize makes a surface where the old one was, 64 times over; each is a texture
        // the renderer does not hold, however the system reuses addresses and IDs.
        for step in 0..64u32 {
            serials.push(draw(&presenter, (100 + step, 80)));
            presenter.presented(HOST, 7, u64::from(step) + 1, Instant::now());
        }
        let mut sorted = serials.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), serials.len());
    }

    #[test]
    fn fr3_a_frame_drawn_before_the_window_host_connects_is_shown_when_it_does() {
        let (presenter, _) = presenter();
        presenter.set_routes(&[route(7, None)]);
        // The splash screen and two more frames before the window host is there: all go into
        // one surface, which keeps the newest.
        let first = draw(&presenter, (800, 600));
        assert_eq!(draw(&presenter, (800, 600)), first);
        assert_eq!(draw(&presenter, (800, 600)), first);
        assert_eq!(presenter.frames_shown(), 3);
        let (link, sent) = HostLink::recording(HOST, 1);
        let link = Arc::new(link);
        presenter.open(7, Arc::clone(&link));
        assert!(bodies(&sent).is_empty(), "kept until the window is sent");
        presenter.hand_over(7, link);
        let told = bodies(&sent);
        assert!(matches!(
            told.as_slice(),
            [Body::FrameTexture(FrameTexture { task_id: 7, texture_id, width: 800, height: 600, .. }),
             Body::Frame(Frame { task_id: 7, texture_id: shown, width: 800, height: 600, .. })]
                if texture_id == shown && *texture_id == first
        ));
        // From then on frames go at once, into the other surface.
        assert_ne!(draw(&presenter, (800, 600)), first);
    }

    #[test]
    fn fr3_a_window_host_connected_before_any_frame_gets_its_frames_as_they_come() {
        let (presenter, _) = presenter();
        presenter.set_routes(&[route(7, None)]);
        let (link, sent) = HostLink::recording(HOST, 1);
        let link = Arc::new(link);
        presenter.open(7, Arc::clone(&link));
        presenter.hand_over(7, link);
        assert!(bodies(&sent).is_empty());
        draw(&presenter, (640, 480));
        let told = bodies(&sent);
        assert!(matches!(
            told.as_slice(),
            [Body::FrameTexture(_), Body::Frame(Frame { width: 640, .. })]
        ));
    }

    #[test]
    fn nfr3_a_waiting_frame_wakes_the_loop_once_for_its_deadline() {
        let (presenter, woken) = presenter();
        presenter.set_routes(&[route(7, Some(HOST))]);
        let (link, sent) = HostLink::recording(HOST, 1);
        connect(&presenter, 7, link);
        assert_eq!(presenter.next_due(), None);
        draw(&presenter, (100, 80));
        // In flight, nothing waits: nothing is due.
        assert_eq!(woken.load(Ordering::SeqCst), 0);
        draw(&presenter, (100, 80));
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        // Another frame replaces the one that waits, with the same deadline: no new wake.
        draw(&presenter, (100, 80));
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        let due = presenter.next_due().expect("a frame waits");
        bodies(&sent);
        presenter.tick(due - Duration::from_millis(1));
        assert!(bodies(&sent).is_empty());
        presenter.tick(due);
        assert!(matches!(bodies(&sent).as_slice(), [Body::Frame(_)]));
        assert_eq!(presenter.next_due(), None);
    }

    #[test]
    fn fr10_a_minimized_window_lets_go_of_its_surfaces_until_it_is_shown() {
        let (presenter, _) = presenter();
        presenter.set_routes(&[route(7, Some(HOST))]);
        let (link, sent) = HostLink::recording(HOST, 1);
        connect(&presenter, 7, link);
        let before = draw(&presenter, (100, 80));
        // Minimized: no route, so its frames are dropped and its surfaces gone.
        presenter.set_routes(&[]);
        assert!(presenter.target_for(1, 100, 80, true).is_null());
        assert_eq!(presenter.host_of(7), Some(HOST));
        bodies(&sent);
        // Shown again: a new surface, told to its window host.
        presenter.set_routes(&[route(7, Some(HOST))]);
        assert_ne!(draw(&presenter, (100, 80)), before);
        assert!(matches!(
            bodies(&sent).as_slice(),
            [Body::FrameTexture(_), Body::Frame(_)]
        ));
    }

    #[test]
    fn fr3_a_window_whose_window_host_never_came_goes_with_its_route() {
        let (presenter, _) = presenter();
        presenter.set_routes(&[route(7, None)]);
        draw(&presenter, (100, 80));
        presenter.set_routes(&[]);
        presenter.set_routes(&[route(7, None)]);
        let (link, sent) = HostLink::recording(HOST, 1);
        let link = Arc::new(link);
        presenter.open(7, Arc::clone(&link));
        presenter.hand_over(7, link);
        // Its kept frame went with it: nothing is handed over.
        assert!(bodies(&sent).is_empty());
    }

    #[test]
    fn nfr5_a_window_host_answers_only_for_its_own_window() {
        let (presenter, _) = presenter();
        presenter.set_routes(&[route(7, Some(HOST))]);
        let (link, sent) = HostLink::recording(HOST, 1);
        connect(&presenter, 7, link);
        draw(&presenter, (100, 80));
        draw(&presenter, (100, 80));
        bodies(&sent);
        presenter.presented(HostId(2), 7, 1, Instant::now());
        assert!(bodies(&sent).is_empty());
        presenter.presented(HOST, 7, 1, Instant::now());
        assert!(matches!(bodies(&sent).as_slice(), [Body::Frame(_)]));
    }

    #[test]
    fn nfr5_a_watched_window_that_shows_one_colour_wakes_the_manager() {
        let (presenter, _) = presenter();
        presenter.set_routes(&[route(7, Some(HOST))]);
        connect(&presenter, 7, HostLink::silent(HOST, 1));
        let told = Arc::new(AtomicUsize::new(0));
        let ring = Arc::clone(&told);
        presenter.watch_blank_frames(
            &[7],
            Arc::new(move || {
                ring.fetch_add(1, Ordering::SeqCst);
            }),
        );
        // A new surface is cleared: one colour.
        presenter.pixels(1, 16, 16, &[0u8; 16 * 16 * 4]);
        assert_eq!(presenter.blank_frames(), vec![(7, true)]);
        assert_eq!(told.load(Ordering::SeqCst), 1);
        let drawn: Vec<u8> = (0..16 * 16 * 4).map(|i| (i % 251) as u8).collect();
        presenter.presented(HOST, 7, 1, Instant::now());
        presenter.pixels(1, 16, 16, &drawn);
        assert_eq!(presenter.blank_frames(), vec![(7, false)]);
        assert_eq!(told.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn nfr5_one_colour_reads_the_same_grid_as_the_windows_host() {
        let stride = 40;
        let blank = vec![9u8; stride * 10];
        assert_eq!(one_colour(&blank, stride, (10, 10)), Some(true));
        let mut drawn = blank.clone();
        // The sample at the centre of the grid's first cell.
        drawn[0] = 1;
        assert_eq!(one_colour(&drawn, stride, (10, 10)), Some(false));
        assert_eq!(one_colour(&blank, stride, (0, 10)), None);
        assert_eq!(one_colour(&blank[..8], stride, (10, 10)), None);
    }
}
