//! The window manager's rules, the same on every host: which task has a window, which app's
//! window host shows it, where each display's frames go, and what happens when a window
//! program crashes, the GPU is reset or the guest stops drawing.
//!
//! One thread, the manager, keeps the guest's tasks ([`TaskWindows`]) and the window hosts
//! ([`WindowHosts`]) and carries out what they decide through a [`Platform`]: it starts each
//! app's window program, sends each window host its windows, and asks the guest to end a task
//! whose window the user closed. What must touch the host's operating system (the window
//! programs' processes and connections, the frame targets, the GPU device, the monitors, the
//! desktop's other windows, the files that remember an app's last window) is the platform's;
//! the rules are here, once, and are tested with a fake platform.
//!
//! The platform runs the loop. It hands each event to [`Manager::handle`], and after every
//! wake, whether an event came or a timer fell due, calls [`Manager::after_wake`]. It sleeps
//! until the next event or until [`Manager::next_wake`], with no limit when that is `None`:
//! the manager has no timer of its own, and looks at its windows only when something changed
//! or one of their timers is due.
//!
//! A minimized window keeps its frames or gives them up as the platform chooses
//! ([`Platform::minimized_keeps_frames`]): a host whose minimized windows show a preview of
//! their content needs the frames, and one whose minimized windows show nothing lets the
//! frame surfaces of their tasks go until the window is shown again. Either way, once no
//! window is shown the guest is told so and may sleep.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use crate::app_windows::AppWindows;
use crate::compositor::blank_windows::BlankWatch;
use crate::compositor::caption::CaptionBand;
use crate::compositor::frame_stall::{FrameStall, Stall};
use crate::compositor::gpu_reset::{GpuResetWindows, Report};
use crate::compositor::host_vsync::{GuestVsync, HostVsync, Phase};
use crate::compositor::manager_looks::{earliest, ManagerLooks};
use crate::compositor::program_exit::CrashRestarts;
use crate::compositor::resize_queue::DrawnFrames;
use crate::compositor::shown_windows::{CoverWatch, ShownWindows};
use crate::compositor::task_windows::WindowChange;
use crate::compositor::window_hosts::HostedApp;
use crate::compositor::window_hosts::{
    FromHost, HostId, MediaButtons, MenuAction, MenuWork, ToHost,
};
use crate::compositor::window_monitor::{opening_monitor, ClosedSize, DesktopMonitor};
use crate::media::MediaCommand;
use crate::tasks::TaskRequest;

/// The tasks of the platform's guest and their windows.
type TaskWindows<P> =
    crate::compositor::task_windows::TaskWindows<<P as Platform>::App, <P as Platform>::PinRequest>;

/// The window hosts of the platform's guest's apps.
type WindowHosts<P> = crate::compositor::window_hosts::WindowHosts<<P as Platform>::App>;

/// What the platform must do for the window hosts of its guest's apps.
type HostAction<P> = crate::compositor::window_hosts::HostAction<<P as Platform>::App>;

/// A change to the guest's tasks, with the apps and shortcut requests of the platform's guest.
type TaskEvent<P> = crate::tasks::TaskEvent<<P as Platform>::App, <P as Platform>::PinRequest>;

/// The least time between two looks at which task windows are covered by other windows: a
/// window dragged over them moves many times a second, and one look a second follows it.
pub const COVERS_CHECK: Duration = Duration::from_secs(1);

/// What the manager is told. `L` is what the platform keeps of a window host's connection,
/// handed to it when the window host attaches ([`Platform::attached`]); `A` and `R` are the
/// guest's apps and its apps' requests for a shortcut on the desktop ([`Platform::App`],
/// [`Platform::PinRequest`]).
pub enum ManagerEvent<L, A, R> {
    /// A new watch began; these are the guest's tasks now.
    Sync(Vec<crate::tasks::TaskEvent<A, R>>),
    /// A change to the guest's tasks. Boxed, as an app's event carries its icons.
    Task(Box<crate::tasks::TaskEvent<A, R>>),
    /// The service cannot be reached, so the guest's tasks are unknown.
    Lost,
    /// The request to end a task whose window the user closed did not reach the guest.
    CloseFailed(i32),
    /// A window host connected on `host` and said which app it shows.
    Attached {
        host: HostId,
        link: L,
        package: String,
        launch: bool,
        /// With `launch`, the shortcut of the app to start rather than the app; empty for none.
        shortcut: String,
    },
    /// A window host reported what the user did to a window.
    Report { host: HostId, report: FromHost },
    /// A window host's connection ended. `exit` is how its program ended, as the platform
    /// reads it ([`Platform::ended_by_crash`]), when the program ended with it.
    Gone { host: HostId, exit: Option<u32> },
    /// The user's window settings for each app, as the service has them now.
    AppWindows(AppWindows),
    /// The app's media session changed, or ended (`None`): the media buttons its windows
    /// show follow it.
    Media {
        package: String,
        media: Option<MediaButtons>,
    },
    /// Something the manager's looks read changed outside its other events: a GPU device was
    /// lost or made, or a watched window's frames turned one colour or stopped being so.
    Look,
    /// A window on the desktop moved, changed or went, so which task windows are covered may
    /// have changed.
    CoversChanged,
    /// A monitor came or went, or a monitor's scale changed, so the title bar band a task
    /// draws under at each density may have changed.
    MonitorsChanged,
    /// The process of `package`'s window program has ended, after its connection did.
    ProgramExited { package: String },
}

/// Which icon a window program that was started shows before it is told anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramIcon {
    /// The app's icon it was started with: its program holds it.
    AsGiven,
    /// The one its program was made with before: the program runs already, or its file is
    /// held, so it could not be made again with the app's icon.
    Older,
}

/// Where one display's frames go: the window that shows its task, by the ID its window host
/// knows it by (`window`), the task that draws into it (`task_id`), and the window host that
/// shows it once one is connected. A task that took a window over after a GPU reset draws
/// into that window, whose ID is the task it first opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub display_id: u32,
    pub window: i32,
    pub task_id: i32,
    pub host: Option<HostId>,
}

/// Which task windows are the active window, as the platform is told after every change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Focus {
    /// How many task windows are the active window.
    pub windows: usize,
    /// The task window with the keyboard focus and the window host that shows it.
    pub keyboard: Option<(i32, HostId)>,
    /// No task window is the active window, but the last one that was still shows an app
    /// that keeps its focus.
    pub kept: bool,
}

/// What the manager needs done outside itself, on the host's operating system.
pub trait Platform {
    /// What the guest says of one of its apps: its name and icons, which its windows show.
    type App: HostedApp;
    /// An app's request to put one of its shortcuts on the desktop.
    type PinRequest;
    /// What the platform keeps of a window host's connection.
    type Link;
    /// Where the platform remembers each app's last window.
    type Records;

    /// The time now. Every rule reads the clock here.
    fn now(&mut self) -> Instant;
    /// Writes a line to the log.
    fn log(&mut self, line: &str);

    /// Starts the window program of `package`, named and drawn as `app` when it is known, and
    /// says which icon it shows. The program then connects by itself.
    fn start_host(&mut self, package: &str, app: Option<&Self::App>)
        -> Result<ProgramIcon, String>;
    /// A window program was started and is about to connect.
    fn host_starting(&mut self);
    /// The window host on `host` connected; `link` is its connection.
    fn attached(&mut self, host: HostId, link: Self::Link);
    /// The connection `host` ended.
    fn detached(&mut self, host: HostId);
    /// Whether a window host is connected on `host`.
    fn connected(&self, host: HostId) -> bool;
    /// Sends `message` to the window host on `host`.
    fn send(&mut self, host: HostId, message: &ToHost);
    /// The window host on `host` is about to open a window focused: it is given the right to
    /// bring it to the front.
    fn give_foreground(&mut self, host: HostId);
    /// Ends the connection `host`, if there is one; its window host then exits. The frames of
    /// the windows it showed go nowhere from now on.
    fn disconnect(&mut self, host: HostId);
    /// The window manager stops: every connection ends.
    fn close_connections(&mut self);
    /// The window program of `package` no longer runs, and `app` is the app's name and icon as
    /// the guest last gave them: a program that could not take them while it ran takes them
    /// now.
    fn host_ended(&mut self, package: &str, app: Option<&Self::App>);
    /// The process of `package`'s last window program has ended.
    fn host_exited(&mut self, package: &str);
    /// Whether a window program that ended with `exit` crashed, `exit` being how the program
    /// ended as the platform reads it ([`ManagerEvent::Gone`]): each operating system says it
    /// its own way. A crashed program's windows come back in a new one, and their tasks go on.
    fn ended_by_crash(&self, exit: u32) -> bool;

    /// Sends `request` to the guest. False when requests no longer reach it.
    fn request(&mut self, request: TaskRequest) -> bool;
    /// The apps installed in the guest changed.
    fn installed(&mut self, apps: &[Self::App]);
    /// An app asks for one of its shortcuts on the desktop.
    fn pin_requested(&mut self, request: &Self::PinRequest);
    /// Opens the settings app on the Apps page at `package`, as a window's App Info does.
    fn open_app_page(&mut self, package: &str) -> Result<(), String>;
    /// A media button of one of `package`'s windows was pressed: `command` goes to the app's
    /// media session. False when the media controls have ended.
    fn media_pressed(&mut self, package: String, command: MediaCommand) -> bool;

    /// Whether a minimized window keeps its frames (its route stays), or gives them up until
    /// it is shown again.
    fn minimized_keeps_frames(&self) -> bool;
    /// The window host on `host` is about to be sent `window`: its frames go to that window
    /// host from now on.
    fn open_frames(&mut self, host: HostId, window: i32);
    /// The window host on `host` was sent `window`: the frames its task drew before the window
    /// host connected are handed over now.
    fn hand_over_frames(&mut self, host: HostId, window: i32);
    /// `window` is gone: its frames go nowhere.
    fn close_frames(&mut self, window: i32);
    /// From now on the frames of each display go as `routes` say, and no others are shown.
    fn routes(&mut self, routes: &[Route]);
    /// No display's frames go anywhere from now on.
    fn unroute(&mut self);
    /// The tasks that have a window now, in task ID order.
    fn listed(&mut self, windows: Vec<i32>);
    /// How many frames have reached a task window so far.
    fn frames_shown(&mut self) -> u64;

    /// Makes the device the task windows' frames are on again if the GPU was reset.
    fn recover_device(&mut self);
    /// How many times the window manager's own GPU device was made again after a GPU reset.
    fn gpu_generation(&mut self) -> u64;
    /// How many times the renderer made its GPU device again after a GPU reset.
    fn renderer_generation(&mut self) -> u64;
    /// The manager noted a GPU reset.
    fn gpu_reset_seen(&mut self);
    /// The guest's compositor did not recover from a GPU reset: the user is told, and the
    /// guest restarted when `stall` says so, with `packages` (the apps that had windows)
    /// opened again.
    fn recover(&mut self, stall: &Stall, packages: Vec<String>);

    /// For each watched task, whether its newest frame is one colour.
    fn blank_frames(&mut self) -> Vec<(i32, bool)>;
    /// The tasks whose frames are looked at for one colour from now on; none ends the look.
    fn watch_blank_frames(&mut self, tasks: &[i32]);

    /// Starts hearing the desktop's window events, which say that which task windows are
    /// covered may have changed ([`ManagerEvent::CoversChanged`]).
    fn start_cover_events(&mut self) -> Result<(), String>;
    /// Stops hearing them.
    fn stop_cover_events(&mut self);
    /// The task windows, by window ID, that the user cannot see although they are open and
    /// not minimized: covered by other windows, or on another virtual desktop.
    fn covered_windows(&mut self) -> BTreeSet<i32>;

    /// The monitors of the desktop.
    fn desktop_monitors(&mut self) -> Vec<DesktopMonitor>;
    /// The title bar band a task window shows on a monitor of `dpi`.
    fn caption_band_at(&mut self, dpi: u32) -> CaptionBand;
    /// Where what is remembered of each app's last window is kept; `None` when it cannot be
    /// found.
    fn records(&mut self) -> Option<Self::Records>;
    /// The ID of the monitor `package`'s last window closed on.
    fn remembered_monitor(&mut self, records: &Self::Records, package: &str) -> Option<String>;
    /// The size `package`'s last window closed at.
    fn remembered_closed_size(
        &mut self,
        records: &Self::Records,
        package: &str,
    ) -> Option<ClosedSize>;
    /// Remembers that `package`'s last window closed at `closed`.
    fn remember_closed_size(
        &mut self,
        records: &Self::Records,
        package: &str,
        closed: ClosedSize,
    ) -> Result<(), String>;

    /// Which task windows are the active window, after a change.
    fn focus(&mut self, focus: &Focus);
    /// Whether a task window is the active window changed to `any`.
    fn focused(&mut self, any: bool);

    /// Whether any window is shown changed to `shown`, before the guest is told.
    fn windows_shown(&mut self, shown: bool);
    /// After every wake: the platform notes how many windows and window programs exist.
    fn note_windows(&mut self);

    /// A task window reported its client size `size`.
    fn trace_resized(&mut self, task_id: i32, size: (u32, u32));
    /// The requests a task window's client size asks of the guest, before they are sent.
    fn sized(&mut self, task_id: i32, size: (u32, u32), requests: &[TaskRequest]);

    /// For a platform whose task windows are its own, in the window manager's process, rather
    /// than another program's: the window host of `package` it has at once, as a connection
    /// and its link, which attaches as soon as it was started ([`Platform::start_host`]).
    /// `None`, the default, when a window program was started and connects by itself.
    fn own_host(&mut self, _package: &str) -> Option<(HostId, Self::Link)> {
        None
    }

    /// Whether a window program is made with its app's name and icon, so the start of one
    /// waits a little for them when the guest has not given them yet. True by default; a
    /// platform whose windows are its own makes no program, and its windows open at once.
    fn programs_take_app_names(&self) -> bool {
        true
    }

    /// The DPI of the monitor `window` is on, for a window shown just now that opened at once
    /// in the window manager's process: the window takes its size there now. `None`, the
    /// default, when its window host reports the monitor itself ([`FromHost::Dpi`]).
    fn opened_dpi(&mut self, _window: i32) -> Option<u32> {
        None
    }

    /// Whether the platform can tell which monitor a window opens on before it opens, so a
    /// new task is given that monitor's density and size first. True by default; false where
    /// the desktop places a window and says where only once it is shown (Wayland).
    fn knows_opening_monitor(&self) -> bool {
        true
    }

    /// The guest told of `app`, its name, icon or what its windows offer, before the window
    /// hosts hear of it.
    fn app_changed(&mut self, _app: &Self::App) {}
}

/// The window manager's state.
pub struct Manager<P: Platform> {
    windows: TaskWindows<P>,
    /// The windows kept through a GPU reset, and which task each shows.
    resets: GpuResetWindows,
    /// How often each app's window program started again after a crash lately.
    crashes: CrashRestarts,
    /// Whether the guest draws again after a GPU reset.
    stall: FrameStall,
    /// The windows that outlived a window manager restart and show nothing.
    blank: BlankWatch,
    /// The generations of the window manager's GPU device and of the renderer's last seen: a
    /// change is a GPU reset.
    gpu_generation: u64,
    renderer_generation: u64,
    hosts: WindowHosts<P>,
    /// The package each window host that connected said it shows, until its connection ends.
    host_packages: HashMap<HostId, String>,
    shown: ShownWindows,
    /// The task windows covered by other windows or on another virtual desktop, and since when.
    covers: CoverWatch,
    /// When the task windows were last looked at for that.
    covers_checked: Instant,
    /// Whether a window on the desktop changed since that look.
    covers_changed: bool,
    /// Set when the desktop's window events could not be heard: covers are not followed.
    covers_unheard: bool,
    /// Whether the desktop's window events are heard now.
    hearing_covers: bool,
    /// When the manager last looked at its windows' timers, and whether an event came since.
    looks: ManagerLooks,
    /// The task windows that are the active window.
    focused: BTreeSet<i32>,
    /// The task window that was the active window last, while it is known.
    last_focused: Option<i32>,
    /// The windows' refreshes, and the phase the guest's vsync was told.
    vsync: HostVsync,
    /// Whether a task window was the active window, as the platform was last told.
    front: bool,
    platform: P,
}

impl<P: Platform> Manager<P> {
    /// A manager that starts now, with no task and no window host.
    pub fn new(mut platform: P) -> Manager<P> {
        let gpu_generation = platform.gpu_generation();
        let renderer_generation = platform.renderer_generation();
        let blank = BlankWatch::new(platform.now());
        let covers_checked = platform.now();
        let looks = ManagerLooks::new(platform.now());
        let mut hosts = WindowHosts::<P>::new();
        hosts.set_starts_wait_for_names(platform.programs_take_app_names());
        Manager {
            windows: TaskWindows::<P>::new(),
            resets: GpuResetWindows::new(),
            crashes: CrashRestarts::new(),
            stall: FrameStall::new(),
            blank,
            gpu_generation,
            renderer_generation,
            hosts,
            host_packages: HashMap::new(),
            shown: ShownWindows::new(),
            covers: CoverWatch::default(),
            covers_checked,
            covers_changed: false,
            covers_unheard: false,
            hearing_covers: false,
            looks,
            focused: BTreeSet::new(),
            vsync: HostVsync::new(),
            last_focused: None,
            front: false,
            platform,
        }
    }

    pub fn platform(&self) -> &P {
        &self.platform
    }

    pub fn platform_mut(&mut self) -> &mut P {
        &mut self.platform
    }

    /// The tasks that have a window, in task ID order.
    pub fn windows(&self) -> Vec<i32> {
        self.windows.windows()
    }

    /// The task window `window` shows now: the task it opened for, or the one that took it
    /// over after a GPU reset. `None` while it waits for its app's next task after one. A
    /// platform whose windows are its own sends their input to it.
    pub fn task_of(&self, window: i32) -> Option<i32> {
        self.resets.task_of(window)
    }

    /// Where the frames that reach a window are reported: a window that opens with no frame
    /// asks the guest for its task's frame until one arrives.
    pub fn watch_frames(&mut self, drawn: DrawnFrames) {
        self.windows.watch_frames(drawn);
    }

    /// Reads the monitors and notes the title bar band a task window shows on each, which the
    /// guest is told by density so a task's first window has its icon and caption buttons
    /// where they will be. Read when the manager starts and when the monitors changed
    /// ([`ManagerEvent::MonitorsChanged`]), never on a timer.
    pub fn caption_geometry(&mut self) {
        let bands: Vec<_> = self
            .platform
            .desktop_monitors()
            .into_iter()
            .map(|monitor| (monitor.dpi, self.platform.caption_band_at(monitor.dpi)))
            .collect();
        self.windows.set_caption_geometry(bands);
    }

    /// When the platform's loop wakes next if no event comes first: the next look its windows'
    /// timers allow. `None` while nothing waits for a time: the loop sleeps until an event.
    pub fn next_wake(&self) -> Option<Instant> {
        self.looks.next(self.next_due())
    }

    /// Takes one event. Then, since a window that closed or an app's setting that changed may
    /// change whether the last active window keeps its focus, the focus is told again, and
    /// the next look is armed.
    pub fn handle(&mut self, event: ManagerEvent<P::Link, P::App, P::PinRequest>) {
        self.event(event);
        self.focus_changed();
        self.looks.arm();
    }

    /// What the loop does after every wake, whether an event came or not: a look at the
    /// timers when one is due, then the routes and the listing, the platform's note of its
    /// windows, and the desktop's window events while a task window exists.
    pub fn after_wake(&mut self) {
        let now = self.platform.now();
        if self.looks.is_due(now, self.next_due()) {
            self.looks.looked(now);
            self.tick();
        }
        self.publish();
        self.platform.note_windows();
        self.follow_cover_events();
    }

    /// The window manager stops: the desktop's window events are no longer heard, every
    /// window host is let go and every connection ends, and no frame is routed.
    pub fn finish(&mut self) {
        self.hearing_covers = false;
        self.platform.stop_cover_events();
        let actions = self.hosts.reset();
        self.carry_out(actions);
        self.platform.close_connections();
        self.platform.unroute();
        self.publish();
    }

    fn log(&mut self, line: &str) {
        self.platform.log(line);
    }

    /// The guest's name as people call it, for the log.
    fn guest_name() -> &'static str {
        <P::App as HostedApp>::guest().name
    }

    /// Tells the task rules the DPI of the monitor each new task's window opens on, and the
    /// size its app's last window closed at there, before they decide its window: the same
    /// monitor its window host puts it on.
    fn note_opening_monitors(&mut self, events: &[TaskEvent<P>]) {
        // Where the desktop places a window, its task takes the monitor's density and size
        // once the window is shown.
        if !self.platform.knows_opening_monitor() {
            return;
        }
        let mut monitors: Option<Vec<DesktopMonitor>> = None;
        let records = self.platform.records();
        for event in events {
            let TaskEvent::<P>::Updated(task) = event else {
                continue;
            };
            if task.is_overlay() || self.windows.package_of(task.task_id).is_some() {
                continue;
            }
            let monitors = monitors.get_or_insert_with(|| self.platform.desktop_monitors());
            // The monitor the app's last window closed on, while it is connected.
            let last = records.as_ref().and_then(|records| {
                self.platform
                    .remembered_monitor(records, &task.package_name)
            });
            let dpi =
                opening_monitor(last.as_deref(), monitors.as_slice()).map(|monitor| monitor.dpi);
            self.windows.set_opening_dpi(&task.package_name, dpi);
            // And the size it closed at there, which it opens at again.
            let closed = records.as_ref().and_then(|records| {
                self.platform
                    .remembered_closed_size(records, &task.package_name)
            });
            self.windows.set_closed_size(&task.package_name, closed);
        }
    }

    /// Remembers the size each window that closed closed at, beside the monitor its window
    /// host remembers, so that its app's next window opens at it.
    fn remember_closed_sizes(&mut self) {
        let closed = self.windows.take_closed_sizes();
        if closed.is_empty() {
            return;
        }
        let Some(records) = self.platform.records() else {
            return;
        };
        for (package, size) in closed {
            if let Err(why) = self.platform.remember_closed_size(&records, &package, size) {
                self.log(&format!("the size {package}'s window closed at: {why}"));
            }
        }
    }

    /// What an app's event asks of the window hosts and the platform before the task rules
    /// take it.
    fn app_event(&mut self, event: &TaskEvent<P>, now: Instant) {
        match event {
            TaskEvent::<P>::App(app) => {
                self.platform.app_changed(app);
                let actions = self.hosts.app(app, now);
                self.carry_out(actions);
            }
            TaskEvent::<P>::Installed(apps) => self.platform.installed(apps),
            TaskEvent::<P>::PinShortcut(request) => self.platform.pin_requested(request),
            _ => {}
        }
    }

    fn event(&mut self, event: ManagerEvent<P::Link, P::App, P::PinRequest>) {
        let now = self.platform.now();
        match event {
            ManagerEvent::Sync(current) => {
                // A new watch may follow a restart of the service, which forgot the word on
                // shown windows.
                self.shown.retell();
                // And a guest that started again ticks on its own clock's phase.
                let told = self.vsync.guest_restarted(now);
                self.tell_vsync(told);
                for event in &current {
                    self.app_event(event, now);
                }
                self.note_opening_monitors(&current);
                let changes = self.windows.sync(&current);
                self.guest_change(changes, now);
            }
            ManagerEvent::Task(event) => {
                self.app_event(&event, now);
                // An app opened again opens its windows that never showed.
                if let TaskEvent::<P>::Launched { package_name } = &*event {
                    let actions = self.hosts.launched(package_name);
                    self.carry_out(actions);
                }
                self.note_opening_monitors(std::slice::from_ref(&*event));
                let changes = self.windows.apply(&event);
                for note in self.windows.take_notes() {
                    self.log(&note);
                }
                self.guest_change(changes, now);
                // A task that took a size its window gave it live outside a drag (a
                // maximise, a snap) is reconfigured for it now, at a size it has.
                let requests = self.windows.reconfigures(now);
                self.request(requests);
            }
            ManagerEvent::Lost => {
                let changes = self.windows.reset();
                self.change(changes, now);
                // A window kept for its app's next task waits for nothing now.
                let kept = self.resets.close_all();
                self.send_to_hosts(kept, now);
            }
            ManagerEvent::CloseFailed(task_id) => {
                self.log(&format!(
                    "the request to end task {task_id} did not reach {}; its window opens \
                     again",
                    Self::guest_name()
                ));
                let changes = self.windows.close_failed(task_id);
                self.change(changes, now);
            }
            ManagerEvent::Attached {
                host,
                link,
                package,
                launch,
                shortcut,
            } => {
                self.platform.attached(host, link);
                self.host_packages.insert(host, package.clone());
                let actions = self.hosts.attached_for(
                    host,
                    &package,
                    launch,
                    Some(shortcut.as_str()).filter(|id| !id.is_empty()),
                    now,
                );
                self.carry_out(actions);
            }
            ManagerEvent::Report { host, report } => {
                // A window host may only speak of its own windows.
                if let Some(report) = self.hosts.from_host(host, report) {
                    self.reported(report, now);
                }
            }
            ManagerEvent::AppWindows(apps) => {
                let mut changes = self.windows.set_app_windows(&apps.apps);
                changes.extend(self.windows.set_full_screen_defaults(apps.defaults));
                self.change(changes, now);
            }
            ManagerEvent::Media { package, media } => {
                let actions = self.hosts.media(&package, media);
                self.carry_out(actions);
            }
            // The look this brings reads what changed.
            ManagerEvent::Look => {}
            ManagerEvent::CoversChanged => self.covers_changed = true,
            ManagerEvent::MonitorsChanged => {
                self.caption_geometry();
                let requests = self.windows.reconfigures(now);
                self.request(requests);
            }
            ManagerEvent::ProgramExited { package } => {
                // Only once no window program of the app runs: a new one holds the file now.
                if !self.host_packages.values().any(|p| *p == package) {
                    self.platform.host_exited(&package);
                }
            }
            ManagerEvent::Gone { host, exit } => self.gone(host, exit, now),
        }
    }

    /// The connection `host` ended, its program with `exit` when that is known.
    fn gone(&mut self, host: HostId, exit: Option<u32>, now: Instant) {
        self.platform.detached(host);
        let package = self.hosts.package_of(host).map(str::to_string);
        let tasks = self.hosts.detached(host);
        let crashed =
            exit.is_some_and(|exit| self.platform.ended_by_crash(exit)) && !tasks.is_empty();
        // A program that crashed did not mean its windows to close: it starts again and opens
        // them for the same tasks, which go on in the guest. A GPU reset is one way a window
        // program can crash, and the app must not end with it.
        let restart = crashed
            && package
                .as_deref()
                .is_some_and(|package| self.crashes.may_restart(package, now));
        if restart {
            self.log(&format!(
                "{}'s window program crashed with task windows {tasks:?} open; it starts \
                 again with them, and their tasks go on",
                package.as_deref().unwrap_or_default()
            ));
            self.program_ended(host);
            for window in tasks {
                self.drop_frames(window);
                // A window kept through a GPU reset has no task to show yet; the app's next
                // task opens a window of its own.
                let Some(task_id) = self.resets.window_gone(window) else {
                    continue;
                };
                // The new window becomes the active window when the user picks it.
                if self.focused.remove(&task_id) {
                    self.focus_changed();
                }
                let changes = self.windows.reopen(task_id);
                self.change(changes, now);
            }
            return;
        }
        if crashed {
            self.log(
                "the window program crashed too often of late to start it again; its windows \
                 close",
            );
        }
        if !tasks.is_empty() {
            self.log(&format!(
                "a window program ended with task windows {tasks:?} open; they close, and {} \
                 ends their tasks",
                Self::guest_name()
            ));
        }
        for window in tasks {
            self.drop_frames(window);
            // A window kept through a GPU reset has no task to end.
            let Some(task_id) = self.resets.window_gone(window) else {
                continue;
            };
            // A window that went with its program is no longer the active window, though it
            // never said so.
            if self.focused.remove(&task_id) {
                self.focus_changed();
            }
            // Ending an app's window program closes its windows, as ending any program does:
            // the guest ends their tasks.
            self.user_closed(task_id, now);
        }
        self.program_ended(host);
    }

    /// The window program on `host` no longer runs. One that ran under a name or icon the
    /// guest has since changed (or never gave) is made again now.
    fn program_ended(&mut self, host: HostId) {
        if let Some(package) = self.host_packages.remove(&host) {
            if !self.host_packages.values().any(|p| *p == package) {
                let app = self.hosts.app_info(&package).cloned();
                self.platform.host_ended(&package, app.as_ref());
            }
        }
    }

    fn reported(&mut self, report: FromHost, now: Instant) {
        // The window hosts name windows; the task rules, tasks.
        let report = match self.resets.report(report) {
            Report::Task(report) => report,
            Report::CloseKept(close) => {
                self.log("a window kept through a GPU reset was closed before its app came back");
                self.send_to_hosts(vec![close], now);
                return;
            }
            Report::Dropped => return,
        };
        match report {
            FromHost::Closed { task_id } => self.user_closed(task_id, now),
            // The task takes its window's client size, and draws at its monitor's density.
            // The requests go to the platform, which may send only the latest size of a task
            // when several are waiting.
            FromHost::Resized {
                task_id,
                width,
                height,
            } => {
                self.platform.trace_resized(task_id, (width, height));
                let requests = self.windows.window_resized(task_id, (width, height), now);
                self.platform.sized(task_id, (width, height), &requests);
                self.request(requests);
            }
            FromHost::Dpi { task_id, dpi } => {
                let (changes, requests) = self.windows.window_dpi(task_id, dpi);
                self.request(requests);
                self.change(changes, now);
            }
            // The sizes asked for while the user drags are live; the end of a drag that
            // resized the task asks once more, not live, which reconfigures the task.
            FromHost::Dragging { task_id, dragging } => {
                let requests = self.windows.window_dragging(task_id, dragging, now);
                self.request(requests);
            }
            FromHost::Caption { task_id, band } => {
                let requests = self.windows.window_caption(task_id, band);
                self.request(requests);
            }
            FromHost::Focus { task_id, focused } => {
                if focused {
                    self.focused.insert(task_id);
                    self.last_focused = Some(task_id);
                } else {
                    self.focused.remove(&task_id);
                }
                self.focus_changed();
            }
            FromHost::Shown { task_id, shown } => self.shown.reported(task_id, shown),
            // A frame of the window reached the screen at a new phase of its display's
            // refresh: the guest's vsync follows the window that leads.
            FromHost::Presented {
                task_id,
                since_vblank,
                period,
            } => {
                let phase = Phase::reported(now, since_vblank, period);
                let told = self.vsync.reported(task_id, phase, now);
                self.tell_vsync(told);
            }
            // A window that keeps the size the desktop gave it asks for it once more when its
            // task did not take it in time, rather than fall back to the task's size.
            FromHost::Held { task_id, held } => {
                self.log(&format!(
                    "task {task_id}: its window {}",
                    if held {
                        "keeps the size the desktop gave it"
                    } else {
                        "takes its frames' size again"
                    }
                ));
                self.windows.window_held(task_id, held);
            }
            // How large the window may turn on its monitor, for the size the guest is told in
            // advance for an activity of the other orientation.
            FromHost::Room {
                task_id,
                width,
                height,
            } => self.windows.window_room(task_id, (width, height)),
            // The user turned a window that keeps its shape between portrait and landscape.
            FromHost::MenuChosen {
                task_id,
                action: MenuAction::Turn,
            } => {
                let changes = self.windows.turn_window(task_id);
                self.change(changes, now);
            }
            FromHost::MenuChosen { task_id, action } => {
                let window = self.resets.window_of(task_id);
                match self.hosts.menu_chosen(window, action) {
                    Some(MenuWork::Request(request)) => self.request(vec![request]),
                    Some(MenuWork::AppPage { package }) => {
                        if let Err(why) = self.platform.open_app_page(&package) {
                            self.log(&format!("could not open the settings of {package}: {why}"));
                        }
                    }
                    None => {}
                }
            }
            // How a window took the keys the command line pressed: the service answers the press.
            FromHost::KeysAnswered {
                press_id, outcome, ..
            } => self.request(vec![TaskRequest::AnswerKeys { press_id, outcome }]),
            FromHost::MediaButton { task_id, button } => {
                let window = self.resets.window_of(task_id);
                let Some((package, command)) = self.hosts.media_pressed(window, button) else {
                    return;
                };
                if !self.platform.media_pressed(package, command) {
                    self.log(&format!(
                        "the media controls have ended; a media button does not reach {}",
                        Self::guest_name()
                    ));
                }
            }
        }
    }

    /// Tells the platform which task windows are the active window, and when whether any is
    /// changes.
    fn focus_changed(&mut self) {
        let keyboard = self
            .last_focused
            .filter(|task_id| self.focused.contains(task_id))
            .and_then(|task_id| Some((task_id, self.hosts.host_of(task_id)?)));
        let keyboard_task = keyboard.as_ref().map(|(task_id, _)| *task_id);
        let kept = self.focused.is_empty()
            && self
                .last_focused
                .is_some_and(|task_id| self.windows.keeps_focus(task_id));
        self.platform.focus(&Focus {
            windows: self.focused.len(),
            keyboard,
            kept,
        });
        // The window with the keyboard leads the guest's vsync once it has reported.
        let now = self.platform.now();
        let told = self.vsync.focused(keyboard_task, now);
        self.tell_vsync(told);
        let front = !self.focused.is_empty();
        if front != self.front {
            self.front = front;
            self.platform.focused(front);
        }
    }

    /// Tells the guest where the host's screen is in its refresh, when that changed.
    fn tell_vsync(&mut self, told: Option<GuestVsync>) {
        if let Some(told) = told {
            self.request(vec![TaskRequest::DisplayVsync {
                since_vblank: told.since_vblank,
                period: told.period,
            }]);
        }
    }

    /// Sends `requests` to the guest in order, and stops at the first that does not reach it.
    pub fn request(&mut self, requests: Vec<TaskRequest>) {
        for request in requests {
            if !self.platform.request(request) {
                self.log(&format!(
                    "the request thread has ended; a window's change does not reach {}",
                    Self::guest_name()
                ));
                return;
            }
        }
    }

    fn user_closed(&mut self, task_id: i32, now: Instant) {
        match self.windows.user_closed(task_id) {
            Some(request) => {
                if !self.platform.request(request) {
                    self.log("the request thread has ended; a closed window's task stays");
                }
            }
            None => return,
        }
        self.change(vec![WindowChange::Close { task_id }], now);
    }

    /// The task rules' changes the guest did not cause by ending a task: to the window hosts,
    /// with the IDs of the windows the tasks show.
    fn change(&mut self, changes: Vec<WindowChange>, now: Instant) {
        self.log_modes(&changes);
        self.closing(&changes);
        let changes = self.resets.changes(changes);
        self.send_to_hosts(changes, now);
    }

    /// Logs every mode a task window is told, with why the task rules chose it. A mode
    /// changes rarely, so the line costs nothing between changes.
    fn log_modes(&mut self, changes: &[WindowChange]) {
        for change in changes {
            if let WindowChange::Mode {
                task_id,
                mode,
                resizable,
                top_edge_reveal,
            } = change
            {
                let why = self
                    .windows
                    .mode_reason(*task_id)
                    .unwrap_or_else(|| "the task is not known".to_string());
                self.log(&format!(
                    "task {task_id}: its window is told mode {mode:?} (resizable {resizable}, \
                     top edge reveal {top_edge_reveal}): {why}"
                ));
            }
        }
    }

    /// The task rules' changes after the guest's tasks changed. A task that ended soon after a
    /// GPU reset keeps its window and its app is started again; the app's new task takes the
    /// window over.
    fn guest_change(&mut self, changes: Vec<WindowChange>, now: Instant) {
        self.log_modes(&changes);
        self.closing(&changes);
        let outcome = self.resets.guest_changes(changes, now);
        for window in &outcome.kept {
            self.log(&format!(
                "task window {window}'s task ended right after a GPU reset; the window stays \
                 open and its app is started again"
            ));
        }
        for package in outcome.relaunch {
            self.request(vec![TaskRequest::Launch {
                package_name: package,
            }]);
        }
        for (task_id, size) in outcome.adopted {
            let window = self.resets.window_of(task_id);
            self.log(&format!(
                "task {task_id} took over task window {window} after the GPU reset"
            ));
            // The new task takes the size of the window it shows.
            if let Some(size) = size {
                let requests = self.windows.window_resized(task_id, size, now);
                self.request(requests);
            }
        }
        self.send_to_hosts(outcome.changes, now);
    }

    /// A window that closes is no longer the active window, though it may never say so.
    fn closing(&mut self, changes: &[WindowChange]) {
        self.remember_closed_sizes();
        let mut changed = false;
        for change in changes {
            if let WindowChange::Close { task_id } = change {
                changed |= self.focused.remove(task_id);
            }
        }
        if changed {
            self.focus_changed();
        }
    }

    /// Changes by window ID, to the window hosts.
    fn send_to_hosts(&mut self, changes: Vec<WindowChange>, now: Instant) {
        for change in changes {
            if let WindowChange::Close { task_id } = &change {
                let told = self.vsync.closed(*task_id, now);
                self.tell_vsync(told);
            }
            let actions = self.hosts.change(&change, now);
            self.carry_out(actions);
        }
    }

    /// Notes a GPU reset: the window manager's GPU device or the renderer's was made again
    /// since the last look. The window manager's device is asked to recover here too, so a
    /// reset is seen while no frame comes.
    fn follow_gpu_resets(&mut self, now: Instant) {
        let mut reset = false;
        self.platform.recover_device();
        // Devices let go of while the guest was stopped and made again are not a reset.
        let generation = self.platform.gpu_generation();
        if generation != self.gpu_generation {
            self.gpu_generation = generation;
            reset = true;
        }
        // It changes the moment the renderer finds its device lost, so the reset is followed
        // long before the window manager's own device fails, and before the guest ends a task
        // that lost its rendering.
        let generation = self.platform.renderer_generation();
        if generation != self.renderer_generation {
            self.renderer_generation = generation;
            reset = true;
        }
        if reset {
            self.resets.gpu_reset(now);
            let frames = self.platform.frames_shown();
            self.stall.gpu_reset(now, frames);
            self.platform.gpu_reset_seen();
        }
    }

    /// After a GPU reset, looks whether the guest draws again: when no task window has had a
    /// frame for long, its compositor did not recover, and the platform tells the user and
    /// restarts the guest, with the apps that had windows opened again.
    fn follow_frame_stall(&mut self, now: Instant) {
        let shown = self.shown.shown_among(&self.windows.windows());
        let frames = self.platform.frames_shown();
        let Some(stall) = self.stall.tick(now, &shown, frames) else {
            return;
        };
        self.log(&stall.reason(Self::guest_name()));
        let mut packages = self.windows.window_packages();
        for package in self.resets.kept_packages() {
            if !packages.contains(&package) {
                packages.push(package);
            }
        }
        self.platform.recover(&stall, packages);
    }

    /// Closes the windows that outlived a window manager restart and still show one colour:
    /// the graphics stream of their app ended with the old renderer, and the window would stay
    /// black for good while its task runs. Opening the app again gives it a new stream.
    fn follow_blank_windows(&mut self, now: Instant) {
        self.blank.inherit(&self.windows.windows(), now);
        for (task_id, blank) in self.platform.blank_frames() {
            self.blank.frame(task_id, blank, now);
        }
        for task_id in self.blank.due(now) {
            self.log(&format!(
                "task {task_id}'s window has shown one colour since the window manager started: \
                 its app lost its graphics stream with the old renderer and did not draw again, \
                 so the window closes"
            ));
            self.user_closed(task_id, now);
        }
        let watched = self.blank.watched(now);
        self.platform.watch_blank_frames(&watched);
    }

    /// When the next of the manager's timers comes due if no event comes first: its windows',
    /// the windows kept through a GPU reset, the watch of frames after a reset and of windows
    /// that stayed one colour, the window hosts on their way, a covered window coming to count
    /// as hidden, and the next look at covers after a window on the desktop changed. `None`
    /// while all of them wait for an event.
    fn next_due(&self) -> Option<Instant> {
        let mut due = None;
        earliest(&mut due, self.windows.next_due());
        earliest(&mut due, self.resets.next_due());
        earliest(&mut due, self.stall.next_due());
        earliest(&mut due, self.blank.next_due());
        earliest(&mut due, self.hosts.next_due());
        earliest(&mut due, self.covers.next_due());
        if self.covers_changed {
            earliest(&mut due, Some(self.covers_checked + COVERS_CHECK));
        }
        due
    }

    /// Hears the desktop's window events while a task window exists, and not otherwise: which
    /// task windows are covered matters only while there are some.
    fn follow_cover_events(&mut self) {
        let wanted = !self.windows.windows().is_empty();
        if wanted == self.hearing_covers || (wanted && self.covers_unheard) {
            return;
        }
        if !wanted {
            self.hearing_covers = false;
            self.platform.stop_cover_events();
            return;
        }
        match self.platform.start_cover_events() {
            Ok(()) => {
                self.hearing_covers = true;
                // The windows as they are now are looked at once.
                self.covers_changed = true;
            }
            Err(why) => {
                self.covers_unheard = true;
                self.log(&format!(
                    "which task windows other windows cover is not followed: {why}"
                ));
            }
        }
    }

    /// Looks at the timers: a GPU reset and the frames after it, the windows that stayed one
    /// colour, the windows kept through a GPU reset, the windows whose task did not take their
    /// size, the window hosts that are late, and which windows are covered. Each step reads
    /// the clock itself.
    pub fn tick(&mut self) {
        let now = self.platform.now();
        self.follow_gpu_resets(now);
        let now = self.platform.now();
        self.follow_frame_stall(now);
        let now = self.platform.now();
        self.follow_blank_windows(now);
        // A window kept through a GPU reset whose app did not come back closes.
        let now = self.platform.now();
        let late = self.resets.tick(now);
        if !late.is_empty() {
            self.log(&format!(
                "{} task window(s) kept through a GPU reset close: their app did not come back",
                late.len()
            ));
        }
        let now = self.platform.now();
        self.send_to_hosts(late, now);
        // A window whose task did not take the size it asked for takes the task's size.
        let now = self.platform.now();
        let changes = self.windows.tick(now);
        let now = self.platform.now();
        self.change(changes, now);
        // A task that never took the size it was given live is reconfigured at the size it
        // stayed at, which its window has gone back to.
        let now = self.platform.now();
        let requests = self.windows.reconfigures(now);
        self.request(requests);
        let now = self.platform.now();
        let (failed, actions) = self.hosts.tick(now);
        for (package, tasks) in failed {
            self.log(&format!(
                "{package}'s window program did not start in time; {} window(s) stay closed",
                tasks.len()
            ));
        }
        self.carry_out(actions);
        let now = self.platform.now();
        self.follow_covers(now);
    }

    /// After a window on the desktop changed (at most once a second), looks at which task
    /// windows the user cannot see although they are open and not minimized (covered by other
    /// windows, or on another virtual desktop), and tells the guest when which tasks the user
    /// can see changed: it trims and keeps less memory for the apps of the others. A covered
    /// window still counts as shown for the guest's sleep. When only time has passed, the
    /// windows covered at the last look still are, and a window covered long enough comes to
    /// count without the desktop being read again.
    fn follow_covers(&mut self, now: Instant) {
        let hidden = if self.covers_changed {
            if now.duration_since(self.covers_checked) < COVERS_CHECK {
                return;
            }
            self.covers_checked = now;
            self.covers_changed = false;
            // The platform names windows; the guest is told of tasks.
            self.platform
                .covered_windows()
                .into_iter()
                .filter_map(|window| self.resets.task_of(window))
                .collect()
        } else {
            self.covers.last_covered()
        };
        let covered = self.covers.seen(&hidden, now);
        self.shown.covered(covered.clone());
        let windows = self.windows.windows();
        if let Some(request) = self.shown.update_tasks(&windows) {
            // Once for each change of which windows the user can see, so the log shows the
            // guest is told before it trims the apps of the others.
            if let TaskRequest::TasksShown { task_ids } = &request {
                self.log(&format!(
                    "the user can see task windows {task_ids:?} of {windows:?}; covered or on another \
                     desktop: {covered:?}"
                ));
            }
            self.request(vec![request]);
        }
    }

    /// `window` opened at once on a monitor of `dpi`: it takes the client size its task has
    /// there and the scale it shows the task at, and the task is asked for that monitor's
    /// density when it follows its monitor. Its window host's later reports of a monitor are
    /// moves.
    fn window_opened(&mut self, window: i32, dpi: u32) {
        let Some((size, requests, more)) = self.windows.window_opened(window, dpi) else {
            return;
        };
        let mut changes = vec![WindowChange::Resize {
            task_id: window,
            width: size.0,
            height: size.1,
        }];
        changes.extend(more);
        let now = self.platform.now();
        self.send_to_hosts(changes, now);
        self.request(requests);
    }

    /// `window` is gone: it is not watched for one colour, and its frames go nowhere.
    fn drop_frames(&mut self, window: i32) {
        self.blank.forget(window);
        self.platform.close_frames(window);
    }

    fn carry_out(&mut self, actions: Vec<HostAction<P>>) {
        for action in actions {
            match action {
                HostAction::<P>::Start { package, app } => {
                    match self.platform.start_host(&package, app.as_deref()) {
                        Err(why) => {
                            self.log(&format!(
                                "could not start {package}'s window program: {why}"
                            ));
                            self.hosts.start_failed(&package);
                        }
                        Ok(shows) => {
                            // Its windows are sent the app's icon when it connects, since its
                            // program could not take it.
                            if shows == ProgramIcon::Older {
                                self.hosts.started_with_older_icon(&package);
                            }
                            self.platform.host_starting();
                            // A window host of the platform's own attaches at once, and its
                            // windows open with it.
                            if let Some((host, link)) = self.platform.own_host(&package) {
                                self.event(ManagerEvent::Attached {
                                    host,
                                    link,
                                    package,
                                    launch: false,
                                    shortcut: String::new(),
                                });
                            }
                        }
                    }
                }
                HostAction::<P>::Send { host, message } => {
                    if !self.platform.connected(host) {
                        continue;
                    }
                    // A window that opens focused may come to the front: the window host that
                    // opens it gets the right to, once, now.
                    if let ToHost::Show { focused: true, .. } = &message {
                        self.platform.give_foreground(host);
                    }
                    match &message {
                        ToHost::Show { task_id, .. } => self.platform.open_frames(host, *task_id),
                        ToHost::Close { task_id } => {
                            self.focused.remove(task_id);
                            self.focus_changed();
                            self.drop_frames(*task_id);
                        }
                        ToHost::Retitle { .. }
                        | ToHost::AppMenu { .. }
                        | ToHost::AppIcon { .. }
                        | ToHost::AppMedia { .. }
                        | ToHost::Resize { .. }
                        | ToHost::Turn { .. }
                        | ToHost::TaskSize { .. }
                        | ToHost::ImeCursor { .. }
                        | ToHost::ImeEditor { .. }
                        | ToHost::PointerCapture { .. }
                        | ToHost::Keys { .. }
                        | ToHost::Pad { .. }
                        | ToHost::CaptionTone { .. }
                        | ToHost::CaptionMode { .. }
                        | ToHost::CaptionBack { .. }
                        | ToHost::AppColor { .. }
                        | ToHost::ShownTask { .. }
                        | ToHost::Overlay { .. }
                        | ToHost::Mode { .. }
                        | ToHost::Aspect { .. } => {}
                    }
                    self.platform.send(host, &message);
                    // A window whose task drew before its window host connected: its frames
                    // are handed over once the window host has the window.
                    if let ToHost::Show { task_id, .. } = &message {
                        self.platform.hand_over_frames(host, *task_id);
                        // A window that opened at once in this process takes its size on its
                        // monitor now; another window host reports its monitor itself.
                        if let Some(dpi) = self.platform.opened_dpi(*task_id) {
                            self.window_opened(*task_id, dpi);
                        }
                    }
                }
                HostAction::<P>::Launch { package, shortcut } => {
                    let request = match shortcut {
                        Some(shortcut_id) => TaskRequest::LaunchShortcut {
                            package_name: package,
                            shortcut_id,
                        },
                        None => TaskRequest::Launch {
                            package_name: package,
                        },
                    };
                    if !self.platform.request(request) {
                        self.log("the request thread has ended; an app cannot be started");
                    }
                }
                HostAction::<P>::Disconnect { host, why } => {
                    if self.platform.connected(host) {
                        self.log(&format!("closing an app window program: {why}"));
                    }
                    self.platform.disconnect(host);
                }
                HostAction::<P>::Reopen { window } => {
                    // A window kept through a GPU reset waits for its app's next task instead.
                    let Some(task_id) = self.resets.task_of(window) else {
                        continue;
                    };
                    self.log(&format!(
                        "task {task_id}'s window never showed, as its window program could not \
                         start; its app was opened again, so the window opens now"
                    ));
                    let changes = self.windows.reopen(task_id);
                    let now = self.platform.now();
                    self.change(changes, now);
                }
            }
        }
    }

    /// Tells the guest when which windows are shown changed, so it can sleep or wake, and the
    /// platform where each display's frames go and which windows there are.
    fn publish(&mut self) {
        // A press from the command line that no window can take is answered so.
        let mut answers = self.windows.take_key_answers();
        answers.extend(self.hosts.take_key_answers());
        self.request(answers);
        let windows = self.windows.windows();
        if let Some(request) = self.shown.update_tasks(&windows) {
            self.request(vec![request]);
        }
        if let Some(request) = self.shown.update(&windows) {
            if let TaskRequest::WindowsShown { shown } = request {
                self.platform.windows_shown(shown);
            }
            self.request(vec![request]);
        }
        // Each display's frames go to the window its task shows: a task that took a window
        // over after a GPU reset draws into that window. Every task with a window takes its
        // frames whether or not its window host has connected: the first ones are often its
        // splash screen, drawn once. A minimized window keeps them only when the platform
        // says so.
        let keeps_minimized = self.platform.minimized_keeps_frames();
        let routes: Vec<Route> = self
            .windows
            .routes()
            .into_iter()
            .filter(|(_, task_id)| {
                keeps_minimized || !self.shown.shown_among(&[*task_id]).is_empty()
            })
            .map(|(display_id, task_id)| {
                let window = self.resets.window_of(task_id);
                Route {
                    display_id,
                    window,
                    task_id,
                    host: self.hosts.host_of(window),
                }
            })
            .collect();
        self.platform.routes(&routes);
        self.platform.listed(windows);
    }
}
