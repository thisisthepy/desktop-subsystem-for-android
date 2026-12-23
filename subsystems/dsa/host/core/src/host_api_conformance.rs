//! The local API's behaviour over any transport, as tests that run against each of them.
//!
//! A crate that implements a local API transport runs the suite with
//! [`host_api_conformance!`](crate::host_api_conformance), passing an expression that makes
//! a fresh listener, a connector that reaches it, and the user the transport will report
//! for this process. The in-memory transport runs the same suite.
//!
//! The suite checks what every guest has, against [`PlainGuest`]: a fake guest with no part of
//! its own, served by a service with no guest's part. A kind of guest checks its own requests
//! in a suite of its own, beside this one, with its part plugged into [`FakeGuest`] and into
//! the service.

use crate::queue::Sender;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dsa_protocol::host_api::types::{self, ErrorCode, Role};
use dsa_protocol::host_api::{client_connect, local_hello, HandshakeError};
use dsa_transport::local::LocalListener;
use dsa_transport::{Connector, Stop};

use crate::accessibility::{
    AccessibilityWatch, ActionRequest, ActionResult, GuestAccessibility, Node, NodeAction,
    TreeUpdate,
};
use crate::android_api::AndroidService;
use crate::app_audio::{AppAudioHub, AppAudioWatch, AppStream, VolumeChange};
use crate::background::{
    BackgroundApp, BackgroundCommand, BackgroundEvent, BackgroundHub, BackgroundWatch,
    MediaCommand, MediaSession, Playback,
};
use crate::files::{FileAction, FileTransfer, MAX_FILE_BYTES};
use crate::host_api::{
    running_of, stop_every, ClientError, GuestApi, GuestSettingsWire, HostApiClient,
    HostApiService, NoGuestSettings, ProgramUpdate, ServiceFacts, UpdateProgram, UserAndroid,
    UserGuest, UserGuests,
};
use crate::ime::{ImeCursor, ImeEvent};
use crate::input::{
    buttons, CaptureInput, CapturedPointer, PointerAction, PointerEvent, PointerTool,
};
use crate::keys::{keycode, meta, KeyAction, KeyEvent, KeysOutcome, PressedKeys, WindowKeys};
use crate::notifications::{
    Notification, NotificationAction, NotificationButton, NotificationEvent,
};
use crate::print::{
    Duplex, PageRange, PrintDocument, PrintEvent, PrintLayout, PrintOutcome, PrintRequest,
};
use crate::session::{BackgroundRequest, SessionState};
use crate::settings::{
    GuestKey, GuestSettings, GuestValue, MemorySettings, Settings, SettingsStore,
};
use crate::tasks::{
    Bounds, StatusBarAppearance, Task, TaskEvent, TaskRequest, TaskRequestError, TaskTable,
    TaskWatch,
};
use crate::widgets::{
    AppIcon, Placement, PreviewSource, Widget, WidgetError, WidgetEvent, WidgetFrame,
    WidgetGallery, WidgetPreview, WidgetProvider, WidgetSize,
};

/// A fresh listener, a connector that reaches it, and the user it reports for this process.
pub type LocalPair = (Box<dyn LocalListener>, Box<dyn Connector>, String);

/// Makes a [`LocalPair`].
pub type MakeLocal<'a> = &'a mut dyn FnMut() -> LocalPair;

pub(crate) const WAIT: Duration = Duration::from_secs(10);

/// The widgets placed in a [`FakeGuest`], by ID, and who watches them.
type FakeWidgets = (
    std::collections::BTreeMap<i32, WidgetProvider>,
    Vec<Sender<WidgetEvent>>,
);

/// A guest that only remembers what it was asked. `P` is what only one kind of guest has: its
/// own fields, which the fake reaches through `Deref`, and its own calls, which that kind of
/// guest implements for `FakeGuest<P>`. [`PlainGuest`] has none.
pub struct FakeGuest<P> {
    state: Mutex<SessionState>,
    /// Rung at each change of `state`.
    state_bells: crate::queue::Bells,
    /// Rung after it takes something a test waits for ([`FakeGuest::ring_when_told`]).
    /// Shared with the ends of its accessibility watches, which ring it from the service's
    /// thread.
    told_bells: Arc<crate::queue::Bells>,
    /// How many times its state was read: a watch of the status reads it each time it wakes.
    pub state_looks: Mutex<usize>,
    tasks: Mutex<(TaskTable, Vec<Sender<TaskEvent>>)>,
    /// Who keeps its installed apps, as a session has one ([`UserGuest::keep_installed`]).
    installed_keeper: Mutex<Option<crate::session::InstalledKeeper>>,
    /// How many times it was asked for the update alerts a desktop has not shown: the watch of
    /// its notifications asks each time it wakes.
    pub update_alert_looks: Mutex<usize>,
    /// The requests about tasks it was asked to carry out, in order.
    pub requests: Mutex<Vec<TaskRequest>>,
    /// The pointer events it was given, in order.
    pub pointers: Mutex<Vec<PointerEvent>>,
    /// How many pointer events it refused because it was not running.
    pub pointers_refused: Mutex<usize>,
    /// Whether a start leaves it `Stalled`, as an Android whose boot outlasts the host's limit
    /// is, until the test makes it `Active`.
    pub starts_stalled: Mutex<bool>,
    /// The key events it was given, in order.
    pub keys: Mutex<Vec<KeyEvent>>,
    /// The text input it was given, in order.
    pub text: Mutex<Vec<ImeEvent>>,
    /// The pointer capture input it was given (a captured mouse, a release), in order.
    pub captured: Mutex<Vec<CaptureInput>>,
    /// The keys `dsa key` handed to its windows, pressed or released, with when, in order.
    pub window_keys: Mutex<Vec<(WindowKeys, Instant)>>,
    /// Each word on whether any task window is shown, in order. Taken in every state, as a
    /// session takes it.
    pub shown: Mutex<Vec<bool>>,
    /// Each word on which tasks have their window shown, in order. Taken in every state too.
    pub tasks_shown: Mutex<Vec<Vec<i32>>>,
    /// Each word on whether it may be frozen when idle, in order.
    pub freeze_when_idle: Mutex<Vec<bool>>,
    /// Each word that a window manager began (`true`) or stopped watching the tasks, in order.
    pub window_manager_watching: Waited<Vec<bool>>,
    /// Whether it says the host's resolver answers its DNS queries.
    pub dns_answered_by_host: Mutex<Option<bool>>,
    /// Each word on file sharing (on, and the folders), in order.
    pub shared_folders: Mutex<Vec<(bool, Vec<String>)>>,
    /// The drags the host ended, and whether each was dropped.
    pub ended_drags: Mutex<Vec<(u32, bool)>>,
    link_watchers: Mutex<Vec<Sender<String>>>,
    /// The files it was given, in order.
    pub files: Mutex<Vec<FileTransfer>>,
    /// Each word on whether the clipboard is shared, in order.
    pub clipboard_shared: Mutex<Vec<bool>>,
    /// The text copied on the host it was given, in order.
    pub host_clipboard: Mutex<Vec<String>>,
    clipboard_watchers: Mutex<Vec<Sender<String>>>,
    /// The images copied on the host it was given, as PNG, in order.
    pub host_clipboard_images: Mutex<Vec<Vec<u8>>>,
    clip_watchers: Mutex<Vec<Sender<crate::clipboard::Clip>>>,
    /// What the user did with its notifications on the host, in order.
    pub notification_actions: Mutex<Vec<NotificationAction>>,
    notification_watchers: Mutex<Vec<Sender<NotificationEvent>>>,
    /// What became of its print jobs, as the host said, in order.
    pub print_results: Mutex<Vec<(u32, PrintOutcome)>>,
    print_watchers: Mutex<Vec<Sender<PrintEvent>>>,
    /// The layouts its print dialogs asked for: the job, the layout's number and the layout.
    pub print_layouts: Mutex<Vec<(u32, u32, PrintLayout)>>,
    /// The documents in its shared memory that a client said it reads no more: the job and the
    /// layout's number, in order.
    pub print_releases: Mutex<Vec<(u32, u32)>>,
    /// The apps that run in the background in it, and who watches them.
    background: Mutex<BackgroundHub>,
    /// What the user did with its apps that run in the background, in order.
    pub background_requests: Mutex<Vec<BackgroundRequest>>,
    /// Which app each output of its sound plays, and who watches it.
    app_audio: Mutex<AppAudioHub>,
    /// The app volumes the host set, in order.
    pub app_volumes: Mutex<Vec<VolumeChange>>,
    /// The widgets its apps offer.
    pub widget_offer: Mutex<Vec<WidgetProvider>>,
    /// The previews its widgets draw, by provider.
    pub widget_previews: Mutex<Vec<WidgetPreview>>,
    /// The providers whose previews it was asked for, request by request.
    pub widget_preview_requests: Mutex<Vec<Vec<String>>>,
    /// The widgets placed in it, by ID, and who watches them.
    widgets: Mutex<FakeWidgets>,
    /// The sizes its widgets were given, in order.
    pub widget_sizes: Mutex<Vec<(i32, WidgetSize)>>,
    /// The pointer input its widgets were given, in order.
    pub widget_pointers: Mutex<Vec<dsa_protocol::control::WidgetPointer>>,
    /// The widgets whose setup it was asked to open again, in order.
    pub widget_reconfigures: Mutex<Vec<i32>>,
    /// How the user leaves the next setups opened again: None finishes them, Some says why
    /// they did not.
    pub widget_reconfigure_answer: Mutex<Option<String>>,
    /// Each start (`true`) and end (`false`) of a watch of a task's accessibility tree, in
    /// order.
    pub accessibility_watches: Arc<Mutex<Vec<(i32, bool)>>>,
    accessibility_watchers: Mutex<Vec<(i32, Sender<GuestAccessibility>)>>,
    /// Each time a watch's client said whether a screen reader listens, in order.
    pub accessibility_listening: Arc<Mutex<Vec<(i32, bool)>>>,
    /// The accessibility actions it was asked for, in order.
    pub accessibility_actions: Mutex<Vec<(i32, ActionRequest)>>,
    /// Each app whose settings it was asked to open, in order; `None` for the list of apps.
    pub app_settings: Mutex<Vec<Option<String>>>,
    /// How many times it was asked to read its apps again.
    pub app_refreshes: Mutex<u32>,
    /// Each word on whether it restarts by itself into a downloaded image, in order.
    pub image_auto_restart: Mutex<Vec<bool>>,
    /// The downloaded image it waits to restart into, if any.
    pub restart_pending: Mutex<Option<String>>,
    /// The images it was asked to restart into now, in order.
    pub restarted_into: Mutex<Vec<String>>,
    /// The part only one kind of guest has.
    part: P,
}

/// A fake guest with no part of its own.
pub type PlainGuest = FakeGuest<()>;

/// The system app the fake Android lists, which it refuses to uninstall.
pub const SYSTEM_PACKAGE: &str = "com.android.settings";

/// The apps the fake Android has installed: [`KNOWN_PACKAGE`], a user app, and
/// [`SYSTEM_PACKAGE`].
pub fn sample_installed_apps() -> Vec<crate::tasks::AppInfo> {
    vec![
        crate::tasks::AppInfo {
            package_name: SYSTEM_PACKAGE.into(),
            label: "Settings".into(),
            icon_png: vec![0x89, b'P', b'N', b'G', 1],
            version_name: "16".into(),
            version_code: 36,
            system_app: true,
            app_bytes: 40_000_000,
            ..Default::default()
        },
        crate::tasks::AppInfo {
            package_name: KNOWN_PACKAGE.into(),
            label: "Notes".into(),
            icon_png: vec![0x89, b'P', b'N', b'G', 2],
            version_name: "4.1".into(),
            version_code: INSTALLED_VERSION,
            // 2023-11-14T22:13:20Z.
            first_install_time_ms: 1_700_000_000_000,
            last_update_time_ms: 1_710_000_000_000,
            system_app: false,
            app_bytes: 3_000_000,
            data_bytes: 20_480,
            cache_bytes: 1_024,
            ..Default::default()
        },
    ]
}

/// The package the fake guest has installed already, at [`INSTALLED_VERSION`].
pub const KNOWN_PACKAGE: &str = "com.example.notes";
/// The version of [`KNOWN_PACKAGE`] the fake Android has installed.
pub const INSTALLED_VERSION: i64 = 41;

impl<P: Send + Sync + 'static> FakeGuest<P> {
    /// Sends what an agent says about a task's accessibility to the task's watchers.
    pub fn publish_accessibility(&self, task_id: i32, message: GuestAccessibility) {
        self.accessibility_watchers
            .lock()
            .unwrap()
            .retain(|(task, watcher)| *task != task_id || watcher.send(message.clone()).is_ok());
    }

    /// Moves to `state`, and rings the watches of the status, as a session does where it
    /// changes state. Setting the state it has already changes nothing and rings nothing.
    pub fn set_state(&self, state: SessionState) {
        let mut now = self.state.lock().unwrap();
        if *now == state {
            return;
        }
        *now = state;
        drop(now);
        self.state_bells.ring();
    }

    /// Rings `bell` each time it has taken something a test waits for, once that is recorded:
    /// a request about its tasks (including the words on which windows are shown), a pointer,
    /// key, text or pointer capture event, the keys handed to its windows, a new watch of its
    /// tasks, of its print jobs or of its clipboard, a print layout asked for, a print document
    /// let go, a print job's outcome, an app's volume set from the host, the text or image
    /// copied on the host, each look for untold update news, a widget's pointer input, size or
    /// setup asked for, and the start and end of a watch of a task's accessibility tree, its
    /// client's word on whether a screen reader listens, and an accessibility action. A test
    /// waits on the bell instead of looking again on a timer.
    pub fn ring_when_told(&self, bell: &crate::queue::Bell) {
        self.told_bells.add(bell.clone());
    }

    /// Waits until `check` finds what it looks for, looking again each time it has taken
    /// something ([`FakeGuest::ring_when_told`]), for at most `limit`. None when `limit`
    /// passed first.
    pub fn wait_until<T>(
        &self,
        limit: Duration,
        mut check: impl FnMut(&Self) -> Option<T>,
    ) -> Option<T> {
        let bell = crate::queue::Bell::new();
        self.ring_when_told(&bell);
        // Closed bells are let go at the next ring.
        let _done = Closed(&bell);
        let deadline = Instant::now() + limit;
        // A ring counted after the check ran makes the wait return at once, so nothing told
        // between the check and the wait is missed.
        let mut seen = 0;
        loop {
            if let Some(found) = check(self) {
                return Some(found);
            }
            if Instant::now() >= deadline {
                return None;
            }
            bell.wait_until(&mut seen, Some(deadline));
        }
    }

    /// Rings the bells of [`FakeGuest::ring_when_told`].
    pub(crate) fn told(&self) {
        self.told_bells.ring();
    }

    /// Changes its widgets as its agent would, and tells the watchers.
    pub fn widget_event(&self, event: WidgetEvent) {
        let mut widgets = self.widgets.lock().unwrap();
        match &event {
            WidgetEvent::Placed(widget) => {
                widgets.0.insert(widget.widget_id, widget.provider.clone());
            }
            WidgetEvent::Removed { widget_id } => {
                widgets.0.remove(widget_id);
            }
            WidgetEvent::Frame(_) | WidgetEvent::Listed(_) => {}
        }
        widgets
            .1
            .retain(|watcher| watcher.send(event.clone()).is_ok());
    }

    pub(crate) fn running_or(&self) -> Result<(), String> {
        if matches!(
            self.state(),
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            Ok(())
        } else {
            Err(format!("Android is {}, not running", self.state()))
        }
    }

    /// Changes its apps that run in the background as its agent would, and tells the watchers.
    pub fn background_event(&self, event: BackgroundEvent) {
        self.background.lock().unwrap().apply(event);
    }

    /// Lists which app each output of its sound plays, as its agent would, and tells the
    /// watchers.
    pub fn list_app_audio(&self, streams: Vec<AppStream>) {
        self.app_audio.lock().unwrap().apply(streams);
    }

    /// Changes its notifications as an app in this Android would, and tells the watchers.
    pub fn notify(&self, event: NotificationEvent) {
        self.notification_watchers
            .lock()
            .unwrap()
            .retain(|watcher| watcher.send(event.clone()).is_ok());
    }

    /// Prints as an app in this Android would: hands a job to the first print watcher still
    /// listening, and a document, a failed layout or a withdrawal to every watcher (only the
    /// one with the job acts on it). False when a job reached nobody.
    pub fn print(&self, event: PrintEvent) -> bool {
        let mut watchers = self.print_watchers.lock().unwrap();
        match event {
            PrintEvent::Job(_) => {
                let mut delivered = false;
                watchers.retain(|watcher| {
                    if delivered {
                        return true;
                    }
                    delivered = watcher.send(event.clone()).is_ok();
                    delivered
                });
                delivered
            }
            PrintEvent::Document(_)
            | PrintEvent::LayoutFailed { .. }
            | PrintEvent::Withdrawn { .. } => {
                watchers.retain(|watcher| watcher.send(event.clone()).is_ok());
                true
            }
        }
    }

    /// Opens `url` as an app in this Android would, and tells the link watchers.
    pub fn open_link_in_android(&self, url: &str) {
        self.link_watchers
            .lock()
            .unwrap()
            .retain(|watcher| watcher.send(url.to_string()).is_ok());
    }

    /// Copies `text` as an app in this Android would, and tells the clipboard watchers.
    pub fn copy_in_android(&self, text: &str) {
        self.clipboard_watchers
            .lock()
            .unwrap()
            .retain(|watcher| watcher.send(text.to_string()).is_ok());
        self.publish_clip(crate::clipboard::Clip::Text(text.to_string()));
    }

    /// Copies an image (`png`) as an app in this Android would, and tells the clip watchers.
    pub fn copy_image_in_android(&self, png: &[u8]) {
        self.publish_clip(crate::clipboard::Clip::Image(png.into()));
    }

    /// How many watches of what is copied in this Android were taken
    /// ([`FakeGuest::ring_when_told`] rings for each).
    pub fn clip_watches(&self) -> usize {
        self.clip_watchers.lock().unwrap().len()
    }

    /// How many watches of the links opened in this Android were taken
    /// ([`FakeGuest::ring_when_told`] rings for each).
    pub fn link_watches(&self) -> usize {
        self.link_watchers.lock().unwrap().len()
    }

    fn publish_clip(&self, clip: crate::clipboard::Clip) {
        self.clip_watchers
            .lock()
            .unwrap()
            .retain(|watcher| watcher.send(clip.clone()).is_ok());
    }

    /// How many watches of its tasks are still there, once a change has gone to them all.
    pub fn task_watchers(&self) -> usize {
        let mut tasks = self.tasks.lock().unwrap();
        let event = TaskEvent::Removed { task_id: i32::MAX };
        tasks
            .1
            .retain(|watcher| watcher.send(event.clone()).is_ok());
        tasks.1.len()
    }

    /// Waits until every watch of its tasks taken so far has ended (whoever read it let it
    /// go), for at most `limit`. True when they all have.
    pub fn wait_for_task_watches_to_end(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let watchers: Vec<Sender<TaskEvent>> = self.tasks.lock().unwrap().1.clone();
        watchers.iter().all(|watcher| watcher.wait_closed(deadline))
    }

    /// Ends every watch of its tasks, as a service that goes away does.
    pub fn end_watches(&self) {
        self.tasks.lock().unwrap().1.clear();
    }

    /// Changes its tasks as a guest's task message would, and tells the watchers.
    pub fn publish(&self, event: TaskEvent) {
        let mut tasks = self.tasks.lock().unwrap();
        if !tasks.0.apply(&event) {
            return;
        }
        tasks
            .1
            .retain(|watcher| watcher.send(event.clone()).is_ok());
        let installed = match &event {
            TaskEvent::Installed(_) => tasks.0.installed(),
            _ => None,
        };
        drop(tasks);
        let keeper = self.installed_keeper.lock().unwrap().clone();
        if let (Some(apps), Some(keeper)) = (installed, keeper) {
            keeper(&apps);
        }
    }
}

impl<P: Default> FakeGuest<P> {
    pub fn new() -> Self {
        FakeGuest {
            state: Mutex::new(SessionState::Stopped),
            state_bells: crate::queue::Bells::default(),
            told_bells: Arc::default(),
            state_looks: Mutex::new(0),
            tasks: Mutex::new((TaskTable::new(), Vec::new())),
            installed_keeper: Mutex::new(None),
            update_alert_looks: Mutex::new(0),
            requests: Mutex::new(Vec::new()),
            pointers: Mutex::new(Vec::new()),
            pointers_refused: Mutex::new(0),
            starts_stalled: Mutex::new(false),
            keys: Mutex::new(Vec::new()),
            text: Mutex::new(Vec::new()),
            captured: Mutex::new(Vec::new()),
            window_keys: Mutex::new(Vec::new()),
            shown: Mutex::new(Vec::new()),
            tasks_shown: Mutex::new(Vec::new()),
            freeze_when_idle: Mutex::new(Vec::new()),
            window_manager_watching: Waited::default(),
            dns_answered_by_host: Mutex::new(None),
            shared_folders: Mutex::new(Vec::new()),
            ended_drags: Mutex::new(Vec::new()),
            link_watchers: Mutex::new(Vec::new()),
            files: Mutex::new(Vec::new()),
            clipboard_shared: Mutex::new(Vec::new()),
            host_clipboard: Mutex::new(Vec::new()),
            clipboard_watchers: Mutex::new(Vec::new()),
            host_clipboard_images: Mutex::new(Vec::new()),
            clip_watchers: Mutex::new(Vec::new()),
            notification_actions: Mutex::new(Vec::new()),
            notification_watchers: Mutex::new(Vec::new()),
            print_results: Mutex::new(Vec::new()),
            print_watchers: Mutex::new(Vec::new()),
            print_layouts: Mutex::new(Vec::new()),
            print_releases: Mutex::new(Vec::new()),
            background: Mutex::new(BackgroundHub::default()),
            background_requests: Mutex::new(Vec::new()),
            app_audio: Mutex::new(AppAudioHub::default()),
            app_volumes: Mutex::new(Vec::new()),
            widget_offer: Mutex::new(Vec::new()),
            widget_previews: Mutex::new(Vec::new()),
            widget_preview_requests: Mutex::new(Vec::new()),
            widgets: Mutex::new((std::collections::BTreeMap::new(), Vec::new())),
            widget_sizes: Mutex::new(Vec::new()),
            widget_pointers: Mutex::new(Vec::new()),
            widget_reconfigures: Mutex::new(Vec::new()),
            widget_reconfigure_answer: Mutex::new(None),
            accessibility_watches: Arc::new(Mutex::new(Vec::new())),
            accessibility_watchers: Mutex::new(Vec::new()),
            accessibility_listening: Arc::new(Mutex::new(Vec::new())),
            accessibility_actions: Mutex::new(Vec::new()),
            app_settings: Mutex::new(Vec::new()),
            app_refreshes: Mutex::new(0),
            image_auto_restart: Mutex::new(Vec::new()),
            restart_pending: Mutex::new(None),
            restarted_into: Mutex::new(Vec::new()),
            part: P::default(),
        }
    }
}

impl<P: Default> Default for FakeGuest<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P> std::ops::Deref for FakeGuest<P> {
    type Target = P;

    fn deref(&self) -> &P {
        &self.part
    }
}

/// A value a fake changes on one thread and a test waits for on another: each change through
/// [`Waited::set`] or [`Waited::change`] wakes the waits, so a test never looks again on a
/// timer.
#[derive(Debug, Default)]
pub struct Waited<T> {
    value: Mutex<T>,
    changed: std::sync::Condvar,
}

impl<T> Waited<T> {
    pub fn new(value: T) -> Waited<T> {
        Waited {
            value: Mutex::new(value),
            changed: std::sync::Condvar::new(),
        }
    }

    /// The value now, to read. A change made through this guard wakes no one.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.value.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Replaces the value and wakes the waits.
    pub fn set(&self, value: T) {
        self.change(|now| *now = value);
    }

    /// Changes the value with `change` and wakes the waits.
    pub fn change<R>(&self, change: impl FnOnce(&mut T) -> R) -> R {
        let changed = change(&mut self.lock());
        self.changed.notify_all();
        changed
    }

    /// Waits until `check` finds what it looks for, looking again after each change, for at
    /// most `limit`. None when `limit` passed first.
    pub fn wait_for<R>(
        &self,
        limit: Duration,
        mut check: impl FnMut(&T) -> Option<R>,
    ) -> Option<R> {
        let deadline = Instant::now() + limit;
        let mut value = self.lock();
        loop {
            if let Some(found) = check(&value) {
                return Some(found);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            value = self
                .changed
                .wait_timeout(value, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// Closes a bell a wait made for itself once the wait is over, so whoever rings it lets it go.
struct Closed<'a>(&'a crate::queue::Bell);

impl Drop for Closed<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl<P: Send + Sync + 'static> UserGuest for FakeGuest<P> {
    type Subsystem = crate::host_api::Dsa;

    fn guest_part(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn state(&self) -> SessionState {
        *self.state_looks.lock().unwrap() += 1;
        *self.state.lock().unwrap()
    }

    fn last_reason(&self) -> Option<String> {
        (self.state() == SessionState::Stopped).then(|| "stopped on request".into())
    }

    fn start(&self) {
        let stalls = *self.starts_stalled.lock().unwrap();
        self.set_state(if stalls {
            SessionState::Stalled
        } else {
            SessionState::Active
        });
    }

    fn stop(&self) {
        self.set_state(SessionState::Stopped);
    }

    fn vm_id(&self) -> Option<String> {
        (self.state() == SessionState::Active).then(|| "fake-vm-id-1234".into())
    }

    fn ring_on_status_change(&self, bell: &crate::queue::Bell) {
        self.state_bells.add(bell.clone());
    }

    fn keep_installed(
        &self,
        kept: crate::session::KeptApps,
        keeper: crate::session::InstalledKeeper,
    ) {
        {
            let mut slot = self.installed_keeper.lock().unwrap();
            if slot.is_some() {
                return;
            }
            *slot = Some(keeper.clone());
        }
        let mut tasks = self.tasks.lock().unwrap();
        if let Some(apps) = tasks.0.installed() {
            drop(tasks);
            keeper(&apps);
            return;
        }
        if let Some(event) = tasks.0.remember_installed(&kept()) {
            tasks
                .1
                .retain(|watcher| watcher.send(event.clone()).is_ok());
        }
    }

    fn watch_tasks(&self) -> Option<TaskWatch> {
        let (tx, events) = crate::queue::channel();
        let mut tasks = self.tasks.lock().unwrap();
        tasks.1.push(tx);
        let watch = TaskWatch {
            current: tasks.0.snapshot(),
            events,
        };
        drop(tasks);
        self.told();
        Some(watch)
    }

    fn window_manager_watching(&self, watching: bool) {
        self.window_manager_watching
            .change(|told| told.push(watching));
    }

    fn freeze_when_idle(&self, on: bool) {
        self.freeze_when_idle.lock().unwrap().push(on);
    }

    fn image_auto_restart(&self, on: bool) {
        self.image_auto_restart.lock().unwrap().push(on);
    }

    fn dns_answered_by_host(&self) -> Option<bool> {
        *self.dns_answered_by_host.lock().unwrap()
    }

    fn watch_links(&self) -> Option<crate::queue::Receiver<String>> {
        let (tx, rx) = crate::queue::channel();
        self.link_watchers.lock().unwrap().push(tx);
        self.told();
        Some(rx)
    }

    fn share_folders(&self, on: bool, folders: Vec<String>) {
        self.shared_folders.lock().unwrap().push((on, folders));
    }

    fn drag_out(
        &self,
        out: crate::drag::DragOut,
    ) -> Result<Option<crate::drag::DragOffer>, TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        if out.task_id != DRAGGING_TASK {
            return Ok(None);
        }
        Ok(Some(crate::drag::DragOffer {
            drag_id: DRAG_ID,
            items: vec![
                crate::drag::DragItem {
                    name: "notes.txt".into(),
                    size: Some(DRAGGED_FILE.len() as u64),
                    mime_type: "text/plain".into(),
                    text: None,
                },
                crate::drag::DragItem {
                    name: String::new(),
                    size: None,
                    mime_type: "text/plain".into(),
                    text: Some("hello".into()),
                },
            ],
        }))
    }

    fn read_drag(
        &self,
        read: crate::drag::DragRead,
    ) -> Result<crate::drag::DragChunk, TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        if read.drag_id != DRAG_ID || read.item != 0 {
            return Err(TaskRequestError::Failed("no such dragged file".into()));
        }
        let start = (read.offset as usize).min(DRAGGED_FILE.len());
        let end = (start + read.length as usize).min(DRAGGED_FILE.len());
        Ok(crate::drag::DragChunk {
            data: DRAGGED_FILE[start..end].to_vec(),
            end: end == DRAGGED_FILE.len(),
        })
    }

    fn end_drag(&self, drag_id: u32, dropped: bool) -> Result<(), TaskRequestError> {
        self.ended_drags.lock().unwrap().push((drag_id, dropped));
        Ok(())
    }

    fn watch_accessibility(&self, task_id: i32) -> Option<AccessibilityWatch> {
        let (tx, rx) = crate::queue::channel();
        self.accessibility_watchers
            .lock()
            .unwrap()
            .push((task_id, tx));
        self.accessibility_watches
            .lock()
            .unwrap()
            .push((task_id, true));
        self.told();
        let watches = Arc::clone(&self.accessibility_watches);
        let listening = Arc::clone(&self.accessibility_listening);
        let ended = Arc::clone(&self.told_bells);
        let heard = Arc::clone(&self.told_bells);
        Some(
            AccessibilityWatch::new(rx, move || {
                watches.lock().unwrap().push((task_id, false));
                ended.ring();
            })
            .with_listening(move |on| {
                listening.lock().unwrap().push((task_id, on));
                heard.ring();
            }),
        )
    }

    fn accessibility_action(
        &self,
        task_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        if self.state() != SessionState::Active {
            return Err(TaskRequestError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.accessibility_actions
            .lock()
            .unwrap()
            .push((task_id, action.clone()));
        self.told();
        Ok(())
    }

    fn share_clipboard(&self, on: bool) {
        self.clipboard_shared.lock().unwrap().push(on);
    }

    fn watch_print_jobs(&self) -> Option<crate::queue::Receiver<PrintEvent>> {
        let (tx, rx) = crate::queue::channel();
        self.print_watchers.lock().unwrap().push(tx);
        self.told();
        Some(rx)
    }

    fn lay_out_print_job(
        &self,
        job_id: u32,
        layout_id: u32,
        layout: &PrintLayout,
    ) -> Result<(), TaskRequestError> {
        self.print_layouts
            .lock()
            .unwrap()
            .push((job_id, layout_id, layout.clone()));
        self.told();
        Ok(())
    }

    fn release_print_document(&self, job_id: u32, layout_id: u32) {
        self.print_releases
            .lock()
            .unwrap()
            .push((job_id, layout_id));
        self.told();
    }

    fn print_result(&self, job_id: u32, outcome: &PrintOutcome) -> Result<(), TaskRequestError> {
        // As a session does, it takes an outcome in any state: one for a job it no longer has
        // is left alone there.
        self.print_results
            .lock()
            .unwrap()
            .push((job_id, outcome.clone()));
        self.told();
        Ok(())
    }

    fn watch_app_audio(&self) -> Option<AppAudioWatch> {
        Some(self.app_audio.lock().unwrap().watch())
    }

    fn watch_widgets(&self) -> Option<crate::session::WidgetWatch> {
        let (tx, events) = crate::queue::channel();
        let mut widgets = self.widgets.lock().unwrap();
        let current = widgets
            .0
            .iter()
            .map(|(id, provider)| {
                WidgetEvent::Placed(Widget {
                    widget_id: *id,
                    provider: provider.clone(),
                    placement: Placement::default(),
                })
            })
            .collect();
        widgets.1.push(tx);
        Some(crate::session::WidgetWatch { current, events })
    }

    fn widgets(&self) -> Vec<(i32, WidgetProvider)> {
        self.widgets
            .lock()
            .unwrap()
            .0
            .iter()
            .map(|(id, provider)| (*id, provider.clone()))
            .collect()
    }

    fn announce_widgets(&self, ids: &[i32]) {
        let placed: Vec<Widget> = {
            let widgets = self.widgets.lock().unwrap();
            ids.iter()
                .filter_map(|id| {
                    widgets.0.get(id).map(|provider| Widget {
                        widget_id: *id,
                        provider: provider.clone(),
                        placement: Placement::default(),
                    })
                })
                .collect()
        };
        for widget in placed {
            self.widget_event(WidgetEvent::Placed(widget));
        }
    }

    fn widget_providers(&self) -> Result<Vec<WidgetProvider>, WidgetError> {
        self.running_or().map_err(WidgetError::NotRunning)?;
        Ok(self.widget_offer.lock().unwrap().clone())
    }

    fn widget_gallery(&self, lazy_previews: bool) -> Result<WidgetGallery, WidgetError> {
        self.running_or().map_err(WidgetError::NotRunning)?;
        let offer = self.widget_offer.lock().unwrap().clone();
        if !lazy_previews {
            return Ok(WidgetGallery {
                providers: offer,
                app_icons: Vec::new(),
            });
        }
        // As the agent does: no previews, and each app's icon once.
        let mut app_icons: Vec<AppIcon> = Vec::new();
        for provider in &offer {
            if !app_icons
                .iter()
                .any(|icon| icon.package_name == provider.package_name)
            {
                app_icons.push(AppIcon {
                    package_name: provider.package_name.clone(),
                    png: b"\x89PNGicon".to_vec(),
                });
            }
        }
        Ok(WidgetGallery {
            providers: offer
                .into_iter()
                .map(|provider| WidgetProvider {
                    preview_png: Vec::new(),
                    ..provider
                })
                .collect(),
            app_icons,
        })
    }

    fn widget_previews(&self, providers: &[String]) -> Result<Vec<WidgetPreview>, WidgetError> {
        self.running_or().map_err(WidgetError::NotRunning)?;
        self.widget_preview_requests
            .lock()
            .unwrap()
            .push(providers.to_vec());
        let drawn = self.widget_previews.lock().unwrap();
        Ok(providers
            .iter()
            .filter_map(|provider| drawn.iter().find(|p| &p.provider == provider).cloned())
            .collect())
    }

    fn add_widget(&self, provider: &str) -> Result<i32, WidgetError> {
        self.running_or().map_err(WidgetError::NotRunning)?;
        let offered = self
            .widget_offer
            .lock()
            .unwrap()
            .iter()
            .find(|offered| offered.provider == provider)
            .cloned()
            .ok_or_else(|| WidgetError::Refused(format!("no app offers {provider}")))?;
        let widget_id = self
            .widgets
            .lock()
            .unwrap()
            .0
            .keys()
            .last()
            .map_or(1, |last| last + 1);
        self.widget_event(WidgetEvent::Placed(Widget {
            widget_id,
            provider: offered,
            placement: Placement::default(),
        }));
        Ok(widget_id)
    }

    fn remove_widget(&self, widget_id: i32) -> Result<(), TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        self.widget_event(WidgetEvent::Removed { widget_id });
        Ok(())
    }

    fn reconfigure_widget(&self, widget_id: i32) -> Result<(), WidgetError> {
        self.running_or().map_err(WidgetError::NotRunning)?;
        self.widget_reconfigures.lock().unwrap().push(widget_id);
        self.told();
        match self.widget_reconfigure_answer.lock().unwrap().clone() {
            None => Ok(()),
            Some(why) => Err(WidgetError::Refused(why)),
        }
    }

    fn resize_widget(&self, widget_id: i32, size: WidgetSize) -> Result<(), TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        self.widget_sizes.lock().unwrap().push((widget_id, size));
        self.told();
        Ok(())
    }

    fn widget_pointer(
        &self,
        pointer: dsa_protocol::control::WidgetPointer,
    ) -> Result<(), TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        self.widget_pointers.lock().unwrap().push(pointer);
        self.told();
        Ok(())
    }

    fn refresh_apps(&self) -> Result<(), TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        *self.app_refreshes.lock().unwrap() += 1;
        let current = self.tasks.lock().unwrap().0.installed();
        self.publish(TaskEvent::Installed(
            current.unwrap_or_else(sample_installed_apps),
        ));
        Ok(())
    }

    fn freeze(&self) -> Result<(), TaskRequestError> {
        let mut state = self.state.lock().unwrap();
        match *state {
            SessionState::Active | SessionState::Dozing | SessionState::Frozen => {
                *state = SessionState::Frozen;
                Ok(())
            }
            other => Err(TaskRequestError::NotRunning(format!(
                "Android is {other}, not running"
            ))),
        }
    }

    fn request(&self, request: TaskRequest) -> Result<(), TaskRequestError> {
        if let TaskRequest::WindowsShown { shown } = request {
            self.shown.lock().unwrap().push(shown);
            self.told();
            return Ok(());
        }
        if let TaskRequest::TasksShown { task_ids } = &request {
            self.tasks_shown.lock().unwrap().push(task_ids.clone());
            self.told();
            return Ok(());
        }
        if self.state() != SessionState::Active {
            return Err(TaskRequestError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.requests.lock().unwrap().push(request);
        self.told();
        Ok(())
    }

    fn pointer(&self, event: &PointerEvent) -> Result<(), TaskRequestError> {
        if self.state() != SessionState::Active {
            *self.pointers_refused.lock().unwrap() += 1;
            self.told();
            return Err(TaskRequestError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.pointers.lock().unwrap().push(*event);
        self.told();
        Ok(())
    }

    fn key(&self, event: &KeyEvent) -> Result<(), TaskRequestError> {
        if self.state() != SessionState::Active {
            return Err(TaskRequestError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.keys.lock().unwrap().push(*event);
        self.told();
        Ok(())
    }

    fn ime(&self, event: &ImeEvent) -> Result<(), TaskRequestError> {
        if self.state() != SessionState::Active {
            return Err(TaskRequestError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.text.lock().unwrap().push(event.clone());
        self.told();
        Ok(())
    }

    fn captured(&self, event: &CaptureInput) -> Result<(), TaskRequestError> {
        if self.state() != SessionState::Active {
            return Err(TaskRequestError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.captured.lock().unwrap().push(*event);
        self.told();
        Ok(())
    }

    fn open_app_settings(&self, package: Option<&str>) -> Result<(), TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        self.app_settings
            .lock()
            .unwrap()
            .push(package.map(str::to_string));
        Ok(())
    }
}

impl<P: Send + Sync + 'static> UserAndroid for FakeGuest<P> {
    fn restart_pending(&self) -> Option<String> {
        self.restart_pending.lock().unwrap().clone()
    }

    fn restart_for_update(&self) -> Result<Option<String>, String> {
        let waiting = self.restart_pending.lock().unwrap().take();
        if let Some(version) = &waiting {
            self.restarted_into.lock().unwrap().push(version.clone());
        }
        Ok(waiting)
    }

    fn android_files(&self) -> Result<String, String> {
        self.start();
        Ok(r"\\dsx\Android".into())
    }

    fn open_file(&self, file: &FileTransfer) -> Result<(), TaskRequestError> {
        if self.state() != SessionState::Active {
            return Err(TaskRequestError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.files.lock().unwrap().push(file.clone());
        Ok(())
    }

    fn host_clipboard(&self, text: String) {
        self.host_clipboard.lock().unwrap().push(text);
        self.told();
    }

    fn watch_clipboard(&self) -> Option<crate::queue::Receiver<String>> {
        let (tx, rx) = crate::queue::channel();
        self.clipboard_watchers.lock().unwrap().push(tx);
        self.told();
        Some(rx)
    }

    fn host_clipboard_image(&self, png: Vec<u8>) {
        self.host_clipboard_images.lock().unwrap().push(png);
        self.told();
    }

    fn watch_clips(&self) -> Option<crate::queue::Receiver<crate::clipboard::Clip>> {
        let (tx, rx) = crate::queue::channel();
        self.clip_watchers.lock().unwrap().push(tx);
        self.told();
        Some(rx)
    }

    fn untold_update_alerts(&self, _user: &str) -> Vec<crate::update::alerts::UpdateAlert> {
        *self.update_alert_looks.lock().unwrap() += 1;
        self.told();
        Vec::new()
    }

    fn watch_notifications(&self) -> Option<crate::queue::Receiver<NotificationEvent>> {
        let (tx, rx) = crate::queue::channel();
        self.notification_watchers.lock().unwrap().push(tx);
        Some(rx)
    }

    fn notification_action(&self, action: NotificationAction) -> Result<(), TaskRequestError> {
        if !matches!(
            self.state(),
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        ) {
            return Err(TaskRequestError::NotRunning(format!(
                "Android is {}, not running",
                self.state()
            )));
        }
        self.notification_actions.lock().unwrap().push(action);
        Ok(())
    }

    fn watch_background(&self) -> Option<BackgroundWatch> {
        Some(self.background.lock().unwrap().watch())
    }

    fn background_apps(&self) -> (Vec<BackgroundApp>, Vec<MediaSession>) {
        let hub = self.background.lock().unwrap();
        (hub.apps(), hub.media())
    }

    fn background_action(&self, request: BackgroundRequest) -> Result<(), TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        self.background_requests.lock().unwrap().push(request);
        Ok(())
    }

    fn set_app_volume(&self, change: &VolumeChange) -> Result<(), TaskRequestError> {
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        self.app_volumes.lock().unwrap().push(change.clone());
        self.told();
        Ok(())
    }

    fn uninstall_app(
        &self,
        package: &str,
    ) -> Result<crate::apps::UninstallOutcome, TaskRequestError> {
        use crate::apps::{UninstallOutcome, UninstallStatus};
        self.running_or().map_err(TaskRequestError::NotRunning)?;
        let apps = self
            .tasks
            .lock()
            .unwrap()
            .0
            .installed()
            .unwrap_or_else(sample_installed_apps);
        let status = match apps.iter().find(|app| app.package_name == package) {
            None => UninstallStatus::NotInstalled,
            Some(app) if app.system_app => UninstallStatus::SystemApp,
            Some(_) => {
                let left = apps
                    .iter()
                    .filter(|app| app.package_name != package)
                    .cloned()
                    .collect();
                self.publish(TaskEvent::Installed(left));
                UninstallStatus::Uninstalled
            }
        };
        Ok(UninstallOutcome {
            package_name: package.to_string(),
            status,
            message: if status == UninstallStatus::Uninstalled {
                "Success".into()
            } else {
                "DELETE_FAILED_INTERNAL_ERROR".into()
            },
        })
    }

    fn window_keys(&self, keys: &WindowKeys) -> Result<bool, TaskRequestError> {
        // As a session does: through the watches of the tasks, in any state.
        self.window_keys
            .lock()
            .unwrap()
            .push((keys.clone(), Instant::now()));
        self.told();
        let event = TaskEvent::WindowKeys(keys.clone());
        let mut tasks = self.tasks.lock().unwrap();
        if !tasks.0.apply(&event) {
            return Ok(false);
        }
        tasks
            .1
            .retain(|watcher| watcher.send(event.clone()).is_ok());
        Ok(true)
    }
}

/// One [`FakeGuest`] per user, except for the users it refuses.
#[derive(Default)]
pub struct FakeGuests<P> {
    pub androids: Mutex<HashMap<String, Arc<FakeGuest<P>>>>,
    pub refused: Vec<String>,
    /// Rung after a user's Android is made ([`FakeGuests::ring_when_made`]). Public, so
    /// another crate can still write `PlainGuests { refused, ..PlainGuests::default() }`,
    /// which a private field refuses.
    pub made: crate::queue::Bells,
}

/// One [`PlainGuest`] per user.
pub type PlainGuests = FakeGuests<()>;

impl<P: Default + Send + Sync + 'static> FakeGuests<P> {
    /// The Android of `user`, if that user has asked for it.
    pub fn of(&self, user: &str) -> Option<Arc<FakeGuest<P>>> {
        self.androids.lock().unwrap().get(user).cloned()
    }

    /// Rings `bell` each time a user's Android is made, once it is in
    /// [`FakeGuests::androids`]: the service makes it when that user's first client asks for
    /// it.
    pub fn ring_when_made(&self, bell: &crate::queue::Bell) {
        self.made.add(bell.clone());
    }

    /// Waits until `check` finds what it looks for among the Androids made so far, looking
    /// again each time one is made, for at most `limit`. None when `limit` passed first.
    pub fn wait_until<T>(
        &self,
        limit: Duration,
        mut check: impl FnMut(&HashMap<String, Arc<FakeGuest<P>>>) -> Option<T>,
    ) -> Option<T> {
        let bell = crate::queue::Bell::new();
        self.ring_when_made(&bell);
        let _done = Closed(&bell);
        let deadline = Instant::now() + limit;
        let mut seen = 0;
        loop {
            if let Some(found) = check(&self.androids.lock().unwrap()) {
                return Some(found);
            }
            if Instant::now() >= deadline {
                return None;
            }
            bell.wait_until(&mut seen, Some(deadline));
        }
    }
}

impl<P: Default + Send + Sync + 'static> UserGuests<dyn UserAndroid> for FakeGuests<P> {
    fn guest(&self, user: &str) -> Result<Arc<dyn UserAndroid>, String> {
        if self.refused.iter().any(|refused| refused == user) {
            return Err(format!("{user} may not run Android on this machine"));
        }
        let mut androids = self.androids.lock().unwrap();
        let made = !androids.contains_key(user);
        let android: Arc<FakeGuest<P>> = Arc::clone(androids.entry(user.to_string()).or_default());
        drop(androids);
        if made {
            self.made.ring();
        }
        Ok(android)
    }
    fn running(&self) -> Vec<(String, SessionState)> {
        let androids = self.all();
        running_of(androids.iter().map(|(user, android)| (user, android)))
    }
    fn stop_all(&self, timeout: Duration) -> Vec<(String, SessionState)> {
        stop_every(self.all(), timeout)
    }
}

impl<P: Default + Send + Sync + 'static> FakeGuests<P> {
    fn all(&self) -> Vec<(String, Arc<dyn UserAndroid>)> {
        self.androids
            .lock()
            .unwrap()
            .iter()
            .map(|(user, android)| (user.clone(), Arc::clone(android) as Arc<dyn UserAndroid>))
            .collect()
    }
}

/// A program updater that answers with `answer` and counts the requests.
pub struct FakeProgramUpdates {
    pub answer: Result<ProgramUpdate, String>,
    pub requests: Mutex<u32>,
}

impl FakeProgramUpdates {
    pub fn answering(answer: Result<ProgramUpdate, String>) -> FakeProgramUpdates {
        FakeProgramUpdates {
            answer,
            requests: Mutex::new(0),
        }
    }
}

impl UpdateProgram for FakeProgramUpdates {
    fn update_now(&self) -> Result<ProgramUpdate, String> {
        *self.requests.lock().unwrap() += 1;
        self.answer.clone()
    }
}

/// A service running on its own thread, stopped and joined on drop.
pub struct RunningService {
    stop: Stop,
    thread: Option<JoinHandle<()>>,
}

impl RunningService {
    pub fn start(
        listener: Box<dyn LocalListener>,
        androids: Arc<dyn UserGuests<dyn UserAndroid>>,
    ) -> Self {
        Self::start_service(
            listener,
            crate::android_api::service(androids, "test service"),
        )
    }

    /// A service that answers `dsa update` with `program`.
    pub fn start_updating(
        listener: Box<dyn LocalListener>,
        androids: Arc<dyn UserGuests<dyn UserAndroid>>,
        program: Arc<dyn UpdateProgram>,
    ) -> Self {
        let service = HostApiService::new(androids, "test service").with_program_updates(program);
        Self::start_service(listener, service)
    }

    /// Serves `service`, configured as the test needs.
    pub fn start_service(listener: Box<dyn LocalListener>, service: HostApiService) -> Self {
        let stop = Stop::new();
        let service = Arc::new(service);
        let flag = stop.clone();
        let thread = thread::spawn(move || {
            if let Err(error) = service.serve(listener, flag) {
                panic!("the service stopped taking connections: {error}");
            }
        });
        RunningService {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for RunningService {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Generates one `#[test]` per check, named after the requirement it defends. It is used from
/// an integration test, whose `CARGO_TARGET_TMPDIR` holds the files a check writes.
///
/// ```text
/// dsa_host_core::host_api_conformance!(memory_local_pair());
/// ```
#[macro_export]
macro_rules! host_api_conformance {
    ($make:expr) => {
        #[test]
        fn pr5_the_client_reads_the_state_of_its_users_android() {
            $crate::host_api_conformance::reads_its_users_state(&mut || $make);
        }
        #[test]
        fn pr5_the_client_reads_the_vm_id_of_its_users_android() {
            $crate::host_api_conformance::reads_its_users_vm_id(&mut || $make);
        }
        #[test]
        fn pr5_start_and_stop_reach_the_callers_android() {
            $crate::host_api_conformance::start_and_stop_reach_the_caller(&mut || $make);
        }
        #[test]
        fn pr5_a_client_from_a_different_definition_is_refused() {
            $crate::host_api_conformance::different_definition_is_refused(&mut || $make);
        }
        #[test]
        fn pr5_a_broken_client_does_not_stop_the_service() {
            $crate::host_api_conformance::broken_client_does_not_stop_the_service(&mut || $make);
        }
        #[test]
        fn pr5_a_user_without_an_android_is_told_why() {
            $crate::host_api_conformance::user_without_an_android_is_told_why(&mut || $make);
        }
        #[test]
        fn fr3_a_watching_client_receives_every_change_to_its_tasks() {
            $crate::host_api_conformance::watcher_receives_task_changes(&mut || $make);
        }
        #[test]
        fn fr3_a_client_that_watches_late_starts_from_the_current_tasks() {
            $crate::host_api_conformance::late_watcher_starts_from_current_tasks(&mut || $make);
        }
        #[test]
        fn fr3_a_watch_made_while_android_is_stopped_receives_the_tasks_after_it_starts() {
            $crate::host_api_conformance::watch_made_while_stopped_receives_tasks_after_start(
                &mut || $make,
            );
        }
        #[test]
        fn fr3_waiting_for_a_task_change_returns_within_its_timeout() {
            $crate::host_api_conformance::waiting_for_a_change_returns_in_time(&mut || $make);
        }
        #[test]
        fn fr3_closing_a_task_and_launching_an_app_reach_the_callers_android() {
            $crate::host_api_conformance::close_and_launch_reach_the_caller(&mut || $make);
        }
        #[test]
        fn fr7_app_shortcuts_and_pin_requests_reach_the_caller_and_back() {
            $crate::host_api_conformance::app_shortcuts_reach_the_caller(&mut || $make);
        }
        #[test]
        fn fr4_resizing_and_rescaling_a_task_reach_the_callers_android() {
            $crate::host_api_conformance::resize_and_density_reach_the_caller(&mut || $make);
        }
        #[test]
        fn fr10_the_word_on_shown_windows_reaches_the_callers_android_in_any_state() {
            $crate::host_api_conformance::windows_shown_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn nfr2_the_shown_tasks_reach_the_callers_android_in_any_state() {
            $crate::host_api_conformance::tasks_shown_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr10_freezing_reaches_the_callers_android_only_while_it_runs() {
            $crate::host_api_conformance::freeze_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr3_a_request_to_an_android_that_is_not_running_says_so() {
            $crate::host_api_conformance::request_to_stopped_android_says_so(&mut || $make);
        }
        #[test]
        fn nfr5_a_watching_client_that_sends_a_request_is_disconnected() {
            $crate::host_api_conformance::watcher_that_sends_is_disconnected(&mut || $make);
        }
        #[test]
        fn fr5_pointer_input_reaches_the_callers_android_in_order() {
            $crate::host_api_conformance::pointer_input_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr5_pointer_input_to_an_android_that_is_not_running_is_dropped() {
            $crate::host_api_conformance::pointer_input_to_stopped_android_is_dropped(&mut || {
                $make
            });
        }
        #[test]
        fn fr44_pointers_a_window_left_down_are_dropped_when_its_input_stream_ends() {
            $crate::host_api_conformance::pointers_left_down_are_dropped_when_the_stream_ends(
                &mut || $make,
            );
        }
        #[test]
        fn fr16_key_input_reaches_the_callers_android_in_order_with_pointer_input() {
            $crate::host_api_conformance::key_input_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr16_a_key_event_that_makes_no_sense_is_dropped_and_the_stream_goes_on() {
            $crate::host_api_conformance::bad_key_event_is_dropped(&mut || $make);
        }
        #[test]
        fn fr6_text_input_reaches_the_callers_android_in_order_with_key_input() {
            $crate::host_api_conformance::text_input_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr6_text_input_that_makes_no_sense_is_dropped_and_the_stream_goes_on() {
            $crate::host_api_conformance::bad_text_input_is_dropped(&mut || $make);
        }
        #[test]
        fn fr6_a_watcher_hears_where_the_cursor_of_a_tasks_editor_is() {
            $crate::host_api_conformance::watcher_receives_cursor(&mut || $make);
        }
        #[test]
        fn fr6_a_watcher_hears_the_editor_focused_in_a_task() {
            $crate::host_api_conformance::watcher_receives_editor(&mut || $make);
        }
        #[test]
        fn fr5_a_watcher_hears_which_task_holds_pointer_capture() {
            $crate::host_api_conformance::watcher_receives_pointer_capture(&mut || $make);
        }
        #[test]
        fn fr44_dsa_key_needs_an_open_window() {
            $crate::host_api_conformance::press_keys_needs_an_open_window(&mut || $make);
        }
        #[test]
        fn fr44_dsa_key_reaches_the_window_of_the_apps_focused_task_and_releases_after_the_hold() {
            $crate::host_api_conformance::press_keys_reach_the_apps_window(&mut || $make);
        }
        #[test]
        fn nfr3_a_window_manager_that_comes_or_goes_is_told_to_the_android_once() {
            $crate::host_api_conformance::window_manager_comings_and_goings_reach_the_android_once_each(
                &mut || $make,
            );
        }
        #[test]
        fn fr44_dsa_key_stops_waiting_when_its_caller_goes() {
            $crate::host_api_conformance::press_keys_stop_waiting_when_the_caller_goes(
                &mut || $make,
            );
        }
        #[test]
        fn fr44_dsa_key_is_refused_while_the_key_map_editor_is_open() {
            $crate::host_api_conformance::press_keys_refused_while_the_editor_is_open(
                &mut || $make,
            );
        }
        #[test]
        fn fr44_dsa_key_is_refused_when_the_window_manager_goes_before_it_answers() {
            $crate::host_api_conformance::press_keys_refused_when_the_window_manager_goes(
                &mut || $make,
            );
        }
        #[test]
        fn fr5_a_captured_mouse_and_its_release_reach_the_callers_android() {
            $crate::host_api_conformance::captured_mouse_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr6_the_input_methods_selection_and_reconversion_reach_the_callers_android() {
            $crate::host_api_conformance::selection_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn nfr5_a_client_that_streams_input_and_sends_a_request_is_disconnected() {
            $crate::host_api_conformance::input_stream_that_sends_a_request_is_disconnected(
                &mut || $make,
            );
        }
        #[test]
        fn fr13_an_image_copied_on_the_host_reaches_the_callers_android() {
            $crate::host_api_conformance::host_clipboard_image_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr13_an_image_copied_in_the_callers_android_reaches_the_client() {
            $crate::host_api_conformance::guest_clipboard_image_reaches_the_client(&mut || $make);
        }
        #[test]
        fn fr13_text_copied_on_the_host_reaches_the_callers_android() {
            $crate::host_api_conformance::host_clipboard_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr13_text_copied_in_the_callers_android_reaches_the_client() {
            $crate::host_api_conformance::guest_clipboard_reaches_the_client(&mut || $make);
        }
        #[test]
        fn fr17_the_device_identity_is_the_callers_own_and_refuses_bad_values() {
            $crate::host_api_conformance::device_identity_is_the_callers_own(&mut || $make);
        }
        #[test]
        fn fr17_the_device_identity_defaults_are_the_computers_and_say_where_they_came_from() {
            $crate::host_api_conformance::device_identity_defaults_are_the_computers(&mut || $make);
        }
        #[test]
        fn fr13_turning_clipboard_sharing_off_and_on_reaches_the_callers_android() {
            $crate::host_api_conformance::clipboard_setting_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn nfr5_a_clipboard_client_that_sends_a_request_is_disconnected() {
            $crate::host_api_conformance::clipboard_client_that_sends_a_request_is_disconnected(
                &mut || $make,
            );
        }
        #[test]
        fn fr9_a_link_opened_in_the_callers_android_reaches_the_client() {
            $crate::host_api_conformance::link_reaches_the_client(&mut || $make);
        }
        #[test]
        fn fr29_the_file_sharing_setting_reaches_the_callers_android() {
            $crate::host_api_conformance::file_sharing_setting_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr29_a_file_dragged_out_of_a_window_reaches_the_caller() {
            $crate::host_api_conformance::dragged_file_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr29_the_caller_learns_where_their_android_files_are() {
            $crate::host_api_conformance::android_files_reach_the_caller(&mut || $make);
        }
        #[test]
        fn fr17_a_guests_own_settings_travel_with_the_settings() {
            $crate::host_api_conformance::guest_settings_travel_with_the_settings(&mut || $make);
        }
        #[test]
        fn fr5_touch_gestures_off_is_on_by_default_and_reports_what_the_window_manager_said() {
            $crate::host_api_conformance::touch_gestures_report_reaches_the_settings(&mut || $make);
        }
        #[test]
        fn pr3_the_vulkan_driver_setting_and_the_graphics_report_reach_the_caller() {
            $crate::host_api_conformance::graphics_report_reaches_the_settings_and_gates_the_start(
                &mut || $make,
            );
        }
        #[test]
        fn nfr5_a_link_client_that_sends_a_frame_is_disconnected() {
            $crate::host_api_conformance::link_client_that_sends_is_disconnected(&mut || $make);
        }
        #[test]
        fn fr18_a_watched_tree_and_action_results_reach_the_client() {
            $crate::host_api_conformance::accessibility_reaches_the_client(&mut || $make);
        }
        #[test]
        fn fr18_a_tree_reaches_the_client_at_once_with_no_poll_wait() {
            $crate::host_api_conformance::accessibility_trees_reach_the_client_at_once(&mut || {
                $make
            });
        }
        #[test]
        fn fr18_a_screen_reader_listening_reaches_the_callers_android() {
            $crate::host_api_conformance::accessibility_listening_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr18_actions_reach_the_callers_android_and_closing_ends_the_watch() {
            $crate::host_api_conformance::accessibility_actions_reach_the_caller(&mut || $make);
        }
        #[test]
        fn nfr5_an_accessibility_client_that_sends_something_else_is_disconnected() {
            $crate::host_api_conformance::accessibility_client_that_sends_a_request_is_disconnected(
                &mut || $make,
            );
        }
        #[test]
        fn fr9_a_host_file_reaches_the_callers_android_whole() {
            $crate::host_api_conformance::file_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr9_a_file_larger_than_the_limit_is_refused() {
            $crate::host_api_conformance::oversized_file_is_refused(&mut || $make);
        }
        #[test]
        fn fr9_a_file_for_an_android_that_is_not_running_is_refused() {
            $crate::host_api_conformance::file_for_stopped_android_is_refused(&mut || $make);
        }
        #[test]
        fn nfr5_a_file_client_that_sends_something_else_is_refused() {
            $crate::host_api_conformance::malformed_file_is_refused(&mut || $make);
        }
        #[test]
        fn fr8_notifications_of_the_callers_android_reach_a_watcher() {
            $crate::host_api_conformance::notifications_reach_a_watcher(&mut || $make);
        }
        #[test]
        fn fr8_opening_and_dismissing_a_notification_reach_the_callers_android() {
            $crate::host_api_conformance::notification_actions_reach_the_caller(&mut || $make);
        }
        #[test]
        fn fr18_notification_actions_reach_the_local_api() {
            $crate::host_api_conformance::notification_buttons_reach_a_watcher(&mut || $make);
        }
        #[test]
        fn fr18_choosing_a_button_with_a_reply_reaches_the_callers_android() {
            $crate::host_api_conformance::notification_button_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr8_acting_on_a_notification_of_a_stopped_android_says_it_is_not_running() {
            $crate::host_api_conformance::notification_action_needs_a_running_android(&mut || {
                $make
            });
        }
        #[test]
        fn nfr5_a_malformed_action_on_a_notification_is_refused() {
            $crate::host_api_conformance::malformed_notification_action_is_refused(&mut || $make);
        }
        #[test]
        fn fr26_a_print_job_of_the_callers_android_reaches_one_watcher_whole() {
            $crate::host_api_conformance::print_job_reaches_one_watcher(&mut || $make);
        }
        #[test]
        fn fr26_a_print_dialogs_layout_reaches_the_callers_android() {
            $crate::host_api_conformance::print_layout_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn nfr3_a_print_document_in_shared_memory_crosses_without_pieces() {
            $crate::host_api_conformance::print_document_in_shared_memory_crosses_without_pieces(
                &mut || $make,
            );
        }
        #[test]
        fn fr26_what_became_of_a_print_job_reaches_the_callers_android() {
            $crate::host_api_conformance::print_outcome_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn nfr5_a_malformed_print_outcome_is_refused() {
            $crate::host_api_conformance::malformed_print_outcome_is_refused(&mut || $make);
        }
        #[test]
        fn nfr5_a_notification_watcher_that_sends_something_is_disconnected() {
            $crate::host_api_conformance::notification_watcher_that_sends_is_disconnected(
                &mut || $make,
            );
        }
        #[test]
        fn fr26_app_outputs_reach_a_watcher_and_a_hosts_volume_reaches_the_callers_android() {
            $crate::host_api_conformance::app_audio_reaches_a_watcher(&mut || $make);
        }
        #[test]
        fn nfr5_a_malformed_app_volume_is_refused() {
            $crate::host_api_conformance::malformed_app_volume_is_refused(&mut || $make);
        }
        #[test]
        fn fr24_apps_that_run_in_the_background_reach_a_watcher_and_a_list() {
            $crate::host_api_conformance::background_apps_reach_a_watcher(&mut || $make);
        }
        #[test]
        fn fr24_open_action_stop_and_media_keys_reach_the_callers_android() {
            $crate::host_api_conformance::background_actions_reach_the_caller(&mut || $make);
        }
        #[test]
        fn fr24_stopping_an_app_of_a_stopped_android_says_it_is_not_running() {
            $crate::host_api_conformance::background_action_needs_a_running_android(&mut || $make);
        }
        #[test]
        fn nfr5_a_malformed_action_on_a_background_app_is_refused() {
            $crate::host_api_conformance::malformed_background_action_is_refused(&mut || $make);
        }
        #[test]
        fn fr12_the_gallery_lists_the_widgets_the_callers_android_offers() {
            $crate::host_api_conformance::widget_gallery_lists_the_offer(&mut || $make);
        }
        #[test]
        fn fr12_a_gallery_grouped_by_app_asks_for_the_previews_it_shows() {
            $crate::host_api_conformance::widget_gallery_by_app_asks_for_previews(&mut || $make);
        }
        #[test]
        fn fr12_long_pressing_a_widget_edits_it_like_a_home_screen() {
            $crate::host_api_conformance::widget_reconfigure_round_trip(&mut || $make);
        }
        #[test]
        fn fr12_adding_a_widget_places_it_and_the_service_keeps_its_place() {
            $crate::host_api_conformance::added_widget_is_placed_and_kept(&mut || $make);
        }
        #[test]
        fn fr12_a_widget_watcher_receives_widgets_frames_and_removals() {
            $crate::host_api_conformance::widget_watcher_receives_changes(&mut || $make);
        }
        #[test]
        fn fr12_moving_or_resizing_a_widget_window_tells_android_its_size_in_dp() {
            $crate::host_api_conformance::placed_widget_size_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn fr12_widget_stacks_are_made_switched_taken_apart_and_kept_by_the_service() {
            $crate::host_api_conformance::widget_stacks_round_trip(&mut || $make);
        }
        #[test]
        fn fr12_a_widget_stack_is_never_read_half_made_while_it_is_kept() {
            $crate::host_api_conformance::widget_stack_is_read_whole(&mut || $make);
        }
        #[test]
        fn fr12_pointer_input_in_a_widget_window_reaches_the_callers_android() {
            $crate::host_api_conformance::widget_pointer_reaches_the_caller(&mut || $make);
        }
        #[test]
        fn nfr5_malformed_widget_requests_are_refused_and_the_service_goes_on() {
            $crate::host_api_conformance::malformed_widget_requests_are_refused(&mut || $make);
        }
        #[test]
        fn fr17_settings_are_read_and_changed_through_the_service() {
            $crate::host_api_conformance::settings_round_trip(&mut || $make);
        }
        #[test]
        fn fr17_the_settings_name_the_android_image_the_next_start_boots() {
            $crate::host_api_conformance::android_version_follows_the_image(&mut || $make);
        }
        #[test]
        fn fr17_an_invalid_setting_is_refused_with_its_reason() {
            $crate::host_api_conformance::invalid_setting_is_refused(&mut || $make);
        }
        #[test]
        fn fr15_an_update_request_reaches_the_program_updater() {
            $crate::host_api_conformance::update_request_reaches_the_updater(&mut || $make);
        }
        #[test]
        fn fr15_an_update_that_cannot_be_installed_is_reported_with_its_reason() {
            $crate::host_api_conformance::update_failure_is_reported(&mut || $make);
        }
    };
}

pub(crate) fn connect(connector: &mut dyn Connector) -> HostApiClient {
    HostApiClient::connect(connector, "test client", WAIT).expect("connecting to the service")
}

pub fn reads_its_users_state(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    let status = client.status().expect("status");
    assert_eq!(status.state, SessionState::Stopped);
    assert_eq!(status.last_reason.as_deref(), Some("stopped on request"));
    let users: Vec<String> = androids.androids.lock().unwrap().keys().cloned().collect();
    assert_eq!(
        users,
        vec![user],
        "the service must act for the user the transport reports"
    );
}

pub fn reads_its_users_vm_id(make: MakeLocal<'_>) {
    let (listener, mut connector, _user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids);
    let mut client = connect(&mut *connector);
    assert_eq!(client.vm_id().unwrap(), None);

    client.start().unwrap();
    assert_eq!(client.vm_id().unwrap().as_deref(), Some("fake-vm-id-1234"));

    client.stop().unwrap();
    assert_eq!(client.vm_id().unwrap(), None);
}

pub fn start_and_stop_reach_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    assert_eq!(client.start().unwrap().state, SessionState::Active);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Active);
    assert_eq!(client.stop().unwrap().state, SessionState::Stopped);
    assert_eq!(androids.of(&user).unwrap().state(), SessionState::Stopped);
}

pub fn different_definition_is_refused(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut connection = connector.connect(WAIT).unwrap();
    let mut hello = local_hello(Role::Client, "old client");
    hello.schema_hash[0] ^= 0xff;
    let result = client_connect(&mut *connection, &hello, WAIT);
    assert!(
        matches!(result, Err(HandshakeError::Rejected { .. })),
        "{result:?}"
    );
}

pub fn broken_client_does_not_stop_the_service(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    // One client sends garbage before the handshake, another after it.
    let mut garbage = connector.connect(WAIT).unwrap();
    garbage.send(&[0xff; 7]).unwrap();
    let mut after = connector.connect(WAIT).unwrap();
    client_connect(&mut *after, &local_hello(Role::Client, "client"), WAIT).unwrap();
    after.send(&[0xff; 7]).unwrap();
    assert!(
        after.recv(Some(WAIT)).is_err(),
        "the service closes a broken client"
    );
    let mut client = connect(&mut *connector);
    assert_eq!(client.status().unwrap().state, SessionState::Stopped);
}

pub fn user_without_an_android_is_told_why(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests {
        refused: vec![user.clone()],
        ..PlainGuests::default()
    });
    let _service = RunningService::start(listener, androids);
    let mut client = connect(&mut *connector);
    match client.start() {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::Unavailable);
            assert!(detail.contains(&user), "{detail}");
        }
        other => panic!("expected the service to refuse, got {other:?}"),
    }
}

pub fn update_request_reaches_the_updater(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let program = Arc::new(FakeProgramUpdates::answering(Ok(ProgramUpdate {
        installing: Some("0.1.1".into()),
        detail: "installing DSA 0.1.1".into(),
    })));
    let _service =
        RunningService::start_updating(listener, Arc::new(PlainGuests::default()), program.clone());
    let mut client = connect(&mut *connector);
    let update = client.update_program(WAIT).expect("the update request");
    assert_eq!(update.installing.as_deref(), Some("0.1.1"));
    assert_eq!(update.detail, "installing DSA 0.1.1");
    assert_eq!(*program.requests.lock().unwrap(), 1);
    // The connection goes on serving after the update request.
    assert_eq!(client.status().unwrap().state, SessionState::Stopped);
}

pub fn update_failure_is_reported(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let program = Arc::new(FakeProgramUpdates::answering(Err(
        "the program list is not signed by the project".into(),
    )));
    let _service =
        RunningService::start_updating(listener, Arc::new(PlainGuests::default()), program);
    let mut client = connect(&mut *connector);
    match client.update_program(WAIT) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::UpdateFailed);
            assert!(detail.contains("not signed"), "{detail}");
        }
        other => panic!("expected the service to refuse, got {other:?}"),
    }
    // A service that does not update itself says so.
    let (listener, mut connector, _) = make();
    let _plain = RunningService::start(listener, Arc::new(PlainGuests::default()));
    match connect(&mut *connector).update_program(WAIT) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::UpdateFailed);
            assert!(detail.contains("by hand"), "{detail}");
        }
        other => panic!("expected the service to refuse, got {other:?}"),
    }
}

/// A task as a guest's agent would describe it.
pub fn sample_task(task_id: i32, label: &str) -> Task {
    Task {
        task_id,
        bounds: Bounds {
            left: 0,
            top: 0,
            right: 1080,
            bottom: 1920,
        },
        package_name: "com.example.app".into(),
        label: label.into(),
        focused: false,
        density_dpi: 320,
        max_width: 3840,
        max_height: 2160,
        min_width: 700,
        min_height: 500,
        status_bar: StatusBarAppearance::Dark,
        status_bar_color: 0xFF20_2124,
        ..Task::default()
    }
}

fn next_event(stream: &mut crate::host_api::TaskStream) -> TaskEvent {
    stream
        .next(WAIT)
        .expect("the watch goes on")
        .expect("a task event in time")
}

pub fn watcher_receives_task_changes(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut stream = connect(&mut *connector).watch_tasks().expect("watching");
    assert!(stream.current().tasks.is_empty());
    let android = androids
        .of(&user)
        .expect("the watch asked for the caller's Android");

    android.publish(TaskEvent::Updated(sample_task(4, "Clock")));
    android.publish(TaskEvent::Frames {
        task_id: 4,
        display_id: 2,
    });
    android.publish(TaskEvent::Removed { task_id: 4 });

    assert_eq!(
        next_event(&mut stream),
        TaskEvent::Updated(sample_task(4, "Clock"))
    );
    assert_eq!(
        next_event(&mut stream),
        TaskEvent::Frames {
            task_id: 4,
            display_id: 2
        }
    );
    assert_eq!(next_event(&mut stream), TaskEvent::Removed { task_id: 4 });
    assert_eq!(
        stream
            .next(Duration::from_millis(50))
            .expect("still watching"),
        None
    );
}

/// How long the tests below leave a watch idle before anything happens: long enough for
/// many rounds of the service's and the client's timed-out reads.
const IDLE: Duration = Duration::from_secs(3);

/// How much later than its timeout a wait for a task change may return.
const LATE: Duration = Duration::from_millis(500);

/// Waits on `stream` for `IDLE`, one short wait after another, as the compositor does.
fn idle(stream: &mut crate::host_api::TaskStream) {
    let deadline = Instant::now() + IDLE;
    while Instant::now() < deadline {
        assert_eq!(
            stream
                .next(Duration::from_millis(200))
                .expect("the watch goes on"),
            None
        );
    }
}

pub fn watch_made_while_stopped_receives_tasks_after_start(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut stream = connect(&mut *connector).watch_tasks().expect("watching");
    let android = androids.of(&user).unwrap();
    assert_eq!(android.state(), SessionState::Stopped);
    idle(&mut stream);

    let mut client = connect(&mut *connector);
    assert_eq!(client.start().unwrap().state, SessionState::Active);
    idle(&mut stream);
    android.publish(TaskEvent::Updated(sample_task(7, "Settings")));

    assert_eq!(
        next_event(&mut stream),
        TaskEvent::Updated(sample_task(7, "Settings"))
    );
}

pub fn waiting_for_a_change_returns_in_time(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut stream = connect(&mut *connector).watch_tasks().expect("watching");
    for timeout in [1, 50, 200, 500].map(Duration::from_millis) {
        let started = Instant::now();
        assert_eq!(stream.next(timeout).expect("the watch goes on"), None);
        let waited = started.elapsed();
        assert!(
            waited < timeout + LATE,
            "a wait of {timeout:?} for a task change took {waited:?}"
        );
    }
}

pub fn late_watcher_starts_from_current_tasks(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.status().unwrap();
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(1, "Clock")));
    android.publish(TaskEvent::Updated(sample_task(2, "Maps")));
    android.publish(TaskEvent::Frames {
        task_id: 2,
        display_id: 7,
    });

    let list = client.tasks().expect("the list of tasks");
    assert_eq!(
        list.tasks,
        vec![sample_task(1, "Clock"), sample_task(2, "Maps")]
    );
    assert_eq!(list.frames, vec![(2, 7)]);

    let stream = client.watch_tasks().expect("watching");
    assert_eq!(stream.current(), &list);
}

pub fn close_and_launch_reach_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    client.launch_app("com.example.clock").expect("the launch");
    client.close_task(9).expect("the close");
    // The user's Stop for an app kept running in the background.
    client.stop_app("com.example.music").expect("the stop");
    assert_eq!(
        *androids.of(&user).unwrap().requests.lock().unwrap(),
        vec![
            TaskRequest::Launch {
                package_name: "com.example.clock".into()
            },
            TaskRequest::Close { task_id: 9 },
            TaskRequest::StopApp {
                package_name: "com.example.music".into()
            },
        ]
    );
}

pub fn resize_and_density_reach_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    client.set_task_density(9, 320, false).expect("the density");
    client
        .set_task_density(9, 262, true)
        .expect("the forced density");
    // A step of a drag, and the resize that ends it.
    client
        .resize_task(9, 1280, 720, true)
        .expect("the live resize");
    client.resize_task(9, 1280, 720, false).expect("the resize");
    // An overlay window of a forced app on a monitor of another density, and back.
    client
        .set_overlay_density(0x4000_0001, 262)
        .expect("the overlay's density");
    client
        .request(&TaskRequest::SetOverlayDensity {
            overlay_id: 0x4000_0001,
            density_dpi: 0,
        })
        .expect("the overlay's own density again");
    assert_eq!(
        *androids.of(&user).unwrap().requests.lock().unwrap(),
        vec![
            TaskRequest::SetDensity {
                task_id: 9,
                density_dpi: 320,
                forced: false
            },
            TaskRequest::SetDensity {
                task_id: 9,
                density_dpi: 262,
                forced: true
            },
            TaskRequest::Resize {
                task_id: 9,
                width: 1280,
                height: 720,
                live: true
            },
            TaskRequest::Resize {
                task_id: 9,
                width: 1280,
                height: 720,
                live: false
            },
            TaskRequest::SetOverlayDensity {
                overlay_id: 0x4000_0001,
                density_dpi: 262
            },
            TaskRequest::SetOverlayDensity {
                overlay_id: 0x4000_0001,
                density_dpi: 0
            },
        ]
    );
}

pub fn windows_shown_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    // Taken while the Android is stopped, for its next start.
    client
        .request(&TaskRequest::WindowsShown { shown: false })
        .expect("the word while stopped");
    client.start().unwrap();
    client
        .set_windows_shown(true)
        .expect("the word while running");
    let android = androids.of(&user).unwrap();
    assert_eq!(*android.shown.lock().unwrap(), vec![false, true]);
    assert!(android.requests.lock().unwrap().is_empty());
}

pub fn tasks_shown_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    // Taken while the Android is stopped, for its next start.
    client
        .request(&TaskRequest::TasksShown { task_ids: vec![3] })
        .expect("the word while stopped");
    client.start().unwrap();
    client
        .set_tasks_shown(&[3, 5])
        .expect("the word while running");
    let android = androids.of(&user).unwrap();
    assert_eq!(
        *android.tasks_shown.lock().unwrap(),
        vec![vec![3], vec![3, 5]]
    );
    assert!(android.requests.lock().unwrap().is_empty());
}

pub fn freeze_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids);
    let mut client = connect(&mut *connector);
    match client.freeze() {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::NotRunning),
        other => panic!("expected the service to say Android is not running, got {other:?}"),
    }
    client.start().unwrap();
    assert_eq!(client.freeze().unwrap().state, SessionState::Frozen);
}

pub fn request_to_stopped_android_says_so(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut client = connect(&mut *connector);
    match client.launch_app("com.example.clock") {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::NotRunning);
            assert!(detail.contains("not running"), "{detail}");
        }
        other => panic!("expected the service to refuse, got {other:?}"),
    }
    // The connection goes on serving.
    assert_eq!(client.status().unwrap().state, SessionState::Stopped);
}

pub fn watcher_that_sends_is_disconnected(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let watch = dsa_protocol::host_api::types::Request {
        id: 1,
        body: Some(dsa_protocol::host_api::types::request::Body::WatchTasks(
            dsa_protocol::host_api::types::WatchTasks::default(),
        )),
    };
    dsa_protocol::host_api::send(
        &mut *connection,
        dsa_protocol::host_api::types::envelope::Body::Request(watch.clone()),
    )
    .unwrap();
    connection
        .recv(Some(WAIT))
        .expect("the answer to the watch");
    dsa_protocol::host_api::send(
        &mut *connection,
        dsa_protocol::host_api::types::envelope::Body::Request(watch),
    )
    .unwrap();
    assert!(
        connection.recv(Some(WAIT)).is_err(),
        "the service closes a watching client that sends a request"
    );
    // Other clients are served.
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Stopped
    );
}

fn pointer(task_id: i32, action: PointerAction, x: f32) -> PointerEvent {
    let mut event = PointerEvent::new(task_id, action, PointerTool::Mouse, (x, 20.0));
    if action == PointerAction::Down || action == PointerAction::Move {
        event.buttons = buttons::PRIMARY;
        event.pressure = 1.0;
    }
    event
}

/// Waits until `android` has been given `count` pointer events, on its word as it takes each,
/// and returns them.
fn pointers_given(android: &PlainGuest, count: usize) -> Vec<PointerEvent> {
    android
        .wait_until(WAIT, |android| {
            let given = android.pointers.lock().unwrap().clone();
            (given.len() >= count).then_some(given)
        })
        .unwrap_or_else(|| android.pointers.lock().unwrap().clone())
}

pub fn pointer_input_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    let sent: Vec<PointerEvent> = (0..50)
        .map(|step| {
            let action = match step {
                0 => PointerAction::Down,
                49 => PointerAction::Up,
                _ => PointerAction::Move,
            };
            pointer(4, action, step as f32)
        })
        .collect();
    for event in &sent {
        input.send(event).expect("the event is sent");
    }
    let android = androids.of(&user).unwrap();
    assert_eq!(pointers_given(&android, sent.len()), sent);
}

pub fn pointer_input_to_stopped_android_is_dropped(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    input
        .send(&pointer(4, PointerAction::Down, 1.0))
        .expect("the event is sent");
    // The service reads the stream on a thread of its own, and nothing answers an input
    // event, so the test waits until Android has refused the first event before it starts:
    // first for the user's Android to be made, then on its word as it refuses the event.
    let deadline = Instant::now() + WAIT;
    let refused = androids
        .wait_until(WAIT, |made| made.get(&user).cloned())
        .and_then(|android| {
            android.wait_until(
                deadline.saturating_duration_since(Instant::now()),
                |android| (*android.pointers_refused.lock().unwrap() > 0).then_some(()),
            )
        });
    assert!(
        refused.is_some(),
        "the event sent while Android was stopped never reached it"
    );
    // Once Android runs, the same stream carries input to it.
    connect(&mut *connector).start().unwrap();
    let up = pointer(4, PointerAction::Up, 2.0);
    input.send(&up).expect("the event is sent");
    let android = androids.of(&user).unwrap();
    assert_eq!(pointers_given(&android, 1), vec![up]);
}

pub fn pointers_left_down_are_dropped_when_the_stream_ends(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    // A mouse press, and a mapped key's touch, that the window never lifts.
    let press = pointer(4, PointerAction::Down, 1.0);
    let mut touch = PointerEvent::new(4, PointerAction::Down, PointerTool::Touch, (5.0, 6.0));
    touch.pointer_id = 0x4b4d_0000;
    touch.pressure = 1.0;
    input.send(&press).expect("the event is sent");
    input.send(&touch).expect("the event is sent");
    let android = androids.of(&user).unwrap();
    assert_eq!(pointers_given(&android, 2), vec![press, touch]);
    // The window's program ends: its connection goes with it.
    drop(input);
    let given = pointers_given(&android, 4);
    assert_eq!(
        given.len(),
        4,
        "Android was not told to drop the pointers: {given:?}"
    );
    let dropped: Vec<(PointerAction, PointerTool, u32)> = given[2..]
        .iter()
        .map(|event| (event.action, event.tool, event.pointer_id))
        .collect();
    assert_eq!(
        dropped,
        vec![
            (PointerAction::Cancel, PointerTool::Mouse, 0),
            (PointerAction::Cancel, PointerTool::Touch, 0x4b4d_0000),
        ]
    );
}

fn key(task_id: i32, action: KeyAction, key_code: u32, meta_state: u32) -> KeyEvent {
    KeyEvent {
        task_id,
        action,
        key_code,
        repeat_count: 0,
        meta_state,
        event_time_ms: 100,
        canceled: false,
    }
}

/// Waits until `android` has been given `count` key events, on its word as it takes each, and
/// returns them.
fn keys_given(android: &PlainGuest, count: usize) -> Vec<KeyEvent> {
    android
        .wait_until(WAIT, |android| {
            let given = android.keys.lock().unwrap().clone();
            (given.len() >= count).then_some(given)
        })
        .unwrap_or_else(|| android.keys.lock().unwrap().clone())
}

pub fn key_input_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    let ctrl = meta::CTRL_ON | meta::CTRL_LEFT_ON;
    let keys = [
        key(4, KeyAction::Down, keycode::CTRL_LEFT, ctrl),
        key(4, KeyAction::Down, keycode::A, ctrl),
        key(4, KeyAction::Up, keycode::A, ctrl),
        key(4, KeyAction::Up, keycode::CTRL_LEFT, 0),
    ];
    // Both kinds share the one stream.
    input
        .send(&pointer(4, PointerAction::Down, 1.0))
        .expect("the event is sent");
    for event in &keys {
        input.send_key(event).expect("the event is sent");
    }
    input
        .send_input(&crate::input::InputEvent::Pointer(pointer(
            4,
            PointerAction::Up,
            1.0,
        )))
        .expect("the event is sent");
    let android = androids.of(&user).unwrap();
    assert_eq!(keys_given(&android, keys.len()), keys.to_vec());
    assert_eq!(pointers_given(&android, 2).len(), 2);
}

pub fn bad_key_event_is_dropped(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    input
        .send_key(&key(4, KeyAction::Down, 0, 0))
        .expect("the event is sent");
    let good = key(4, KeyAction::Down, keycode::ENTER, 0);
    input.send_key(&good).expect("the event is sent");
    let android = androids.of(&user).unwrap();
    assert_eq!(keys_given(&android, 1), vec![good]);
}

/// Waits until `android` has been given `count` pieces of text input, on its word as it takes
/// each, and returns them.
fn text_given(android: &PlainGuest, count: usize) -> Vec<ImeEvent> {
    android
        .wait_until(WAIT, |android| {
            let given = android.text.lock().unwrap().clone();
            (given.len() >= count).then_some(given)
        })
        .unwrap_or_else(|| android.text.lock().unwrap().clone())
}

pub fn text_input_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    let text = [
        ImeEvent::Composition {
            task_id: 4,
            text: "\u{3131}".into(),
            cursor: 1,
        },
        ImeEvent::Composition {
            task_id: 4,
            text: "\u{ac00}".into(),
            cursor: 1,
        },
        ImeEvent::Commit {
            task_id: 4,
            text: "\u{ac00}".into(),
        },
    ];
    for event in &text {
        input.send_ime(event).expect("the event is sent");
    }
    input
        .send_input(&crate::input::InputEvent::Key(key(
            4,
            KeyAction::Down,
            keycode::DPAD_LEFT,
            0,
        )))
        .expect("the event is sent");
    input
        .send_input(&crate::input::InputEvent::Ime(ImeEvent::Commit {
            task_id: 4,
            text: "a".into(),
        }))
        .expect("the event is sent");
    let android = androids.of(&user).unwrap();
    let given = text_given(&android, 4);
    assert_eq!(given[..3], text);
    assert_eq!(keys_given(&android, 1).len(), 1);
}

pub fn bad_text_input_is_dropped(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    // A cursor past the end of its composition, and a commit of nothing.
    input
        .send_ime(&ImeEvent::Composition {
            task_id: 4,
            text: "a".into(),
            cursor: 5,
        })
        .expect("the event is sent");
    input
        .send_ime(&ImeEvent::Commit {
            task_id: 4,
            text: String::new(),
        })
        .expect("the event is sent");
    let good = ImeEvent::Commit {
        task_id: 4,
        text: "\u{d55c}".into(),
    };
    input.send_ime(&good).expect("the event is sent");
    let android = androids.of(&user).unwrap();
    assert_eq!(text_given(&android, 1), vec![good]);
}

pub fn watcher_receives_editor(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut stream = connect(&mut *connector).watch_tasks().expect("watching");
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(4, "Notes")));
    let editor = TaskEvent::ImeEditor {
        task_id: 4,
        editor: crate::ime::ImeEditor {
            kind: crate::ime::InputKind::Url,
            text: "https://\u{d55c}".into(),
            text_start: 100,
            selection: (109, 109),
            composition: Some((108, 109)),
        },
    };
    android.publish(editor.clone());
    assert_eq!(
        next_event(&mut stream),
        TaskEvent::Updated(sample_task(4, "Notes"))
    );
    assert_eq!(next_event(&mut stream), editor);
}

pub fn watcher_receives_pointer_capture(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    // The service makes the caller's Android when a request first asks for it: a first watch
    // does, and ends before the capture.
    drop(connect(&mut *connector).watch_tasks().expect("watching"));
    let android = androids
        .of(&user)
        .expect("the watch asked for the caller's Android");
    android.publish(TaskEvent::Updated(sample_task(4, "Game")));
    android.publish(TaskEvent::PointerCapture {
        task_id: 4,
        captured: true,
    });
    // A watcher that comes after the capture hears of it right after the tasks.
    let mut late = connect(&mut *connector).watch_tasks().expect("watching");
    assert_eq!(
        next_event(&mut late),
        TaskEvent::PointerCapture {
            task_id: 4,
            captured: true,
        }
    );
    // And of its end as it happens.
    android.publish(TaskEvent::PointerCapture {
        task_id: 4,
        captured: false,
    });
    assert_eq!(
        next_event(&mut late),
        TaskEvent::PointerCapture {
            task_id: 4,
            captured: false,
        }
    );
}

/// A window manager of the caller's for the presses of `dsa key`: it watches the tasks as the
/// window manager and answers each press with `answer`, on a thread of its own, until the
/// service goes away. With `None` it goes away at the first press instead, without answering.
pub fn fake_window_manager(connector: &mut dyn Connector, answer: Option<KeysOutcome>) {
    let mut watch = connect(connector)
        .watch_tasks_as_window_manager()
        .expect("watching as the window manager");
    let mut answers = connect(connector);
    thread::spawn(move || loop {
        match watch.next(WAIT) {
            Ok(Some(TaskEvent::WindowKeys(keys))) if keys.down => match answer {
                Some(outcome) => {
                    if answers.answer_window_keys(keys.press_id, outcome).is_err() {
                        return;
                    }
                }
                None => return,
            },
            Ok(_) => {}
            Err(_) => return,
        }
    });
}

/// A window manager of the caller's that is given the presses of `dsa key` and never answers
/// them, as one whose window host froze: it watches until the stream it returns is dropped.
pub fn silent_window_manager(connector: &mut dyn Connector) -> crate::host_api::TaskStream {
    connect(connector)
        .watch_tasks_as_window_manager()
        .expect("watching as the window manager")
}

pub fn window_manager_comings_and_goings_reach_the_android_once_each(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).unwrap();
    // A client that only watches the tasks is no window manager: the Android hears nothing.
    let plain = connect(&mut *connector)
        .watch_tasks()
        .expect("watching the tasks");
    drop(plain);
    let manager = silent_window_manager(&mut *connector);
    let told = android
        .window_manager_watching
        .wait_for(WAIT, |told| (!told.is_empty()).then(|| told.clone()));
    assert_eq!(
        told,
        Some(vec![true]),
        "a window manager that began watching"
    );
    drop(manager);
    let told = android
        .window_manager_watching
        .wait_for(WAIT, |told| (told.len() >= 2).then(|| told.clone()));
    assert_eq!(
        told,
        Some(vec![true, false]),
        "a window manager that went away was not told once"
    );
}

pub fn press_keys_stop_waiting_when_the_caller_goes(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(4, "Game")));
    let _manager = silent_window_manager(&mut *connector);
    // A caller that gives up: its answer does not come in time, and it goes away.
    let impatient =
        HostApiClient::connect(&mut *connector, "test client", Duration::from_millis(500))
            .expect("connecting to the service");
    let w = keycode::letter('w').unwrap();
    assert!(matches!(
        impatient.press_keys("com.example.app", &[w], 0),
        Err(ClientError::Transport(_))
    ));
    // The service stops waiting for it as its connection closes, though the window never
    // answered: what it pressed for the caller is released, and nothing is held for it.
    android.wait_until(WAIT, |android| {
        (android.window_keys.lock().unwrap().len() >= 2).then_some(())
    });
    let given = android.window_keys.lock().unwrap().clone();
    assert_eq!(given.len(), 2, "pressed, then released: {given:?}");
    let (down, up) = (&given[0].0, &given[1].0);
    assert!(down.down && !up.down);
    assert_eq!((up.task_id, up.press_id), (4, down.press_id));
    // The press waits for nothing now: a later press goes the same way, and the service still
    // serves it, so the thread of the first was freed rather than left waiting.
    let again = HostApiClient::connect(&mut *connector, "test client", Duration::from_millis(500))
        .expect("connecting to the service");
    assert!(again.press_keys("com.example.app", &[w], 0).is_err());
    android.wait_until(WAIT, |android| {
        (android.window_keys.lock().unwrap().len() >= 4).then_some(())
    });
    assert_eq!(android.window_keys.lock().unwrap().len(), 4);
}

/// The refusal a press got: its code and its reason.
fn press_refusal(outcome: Result<PressedKeys, ClientError>) -> (ErrorCode, String) {
    match outcome {
        Err(ClientError::Service { code, detail }) => (code, detail),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

pub fn press_keys_needs_an_open_window(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let w = keycode::letter('w').unwrap();
    // Android is not running: the app has no window, and the reason says why.
    let (code, detail) =
        press_refusal(connect(&mut *connector).press_keys("com.example.app", &[w], 0));
    assert_eq!(code, ErrorCode::NotRunning);
    assert!(detail.contains("com.example.app"), "{detail}");
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(4, "Notes")));
    // Running, with a task of another app only.
    let (code, detail) =
        press_refusal(connect(&mut *connector).press_keys("com.example.game", &[w], 500));
    assert_eq!(code, ErrorCode::NoWindow);
    assert!(
        detail.contains("com.example.game") && detail.contains("no open window"),
        "{detail}"
    );
    assert!(android.window_keys.lock().unwrap().is_empty());
    // The app has a task, but no window manager of the user's shows windows.
    let (code, detail) =
        press_refusal(connect(&mut *connector).press_keys("com.example.app", &[w], 0));
    assert_eq!(code, ErrorCode::NoWindow);
    assert!(detail.contains("no window manager"), "{detail}");
    assert!(
        android.window_keys.lock().unwrap().is_empty(),
        "nothing is pressed without a window manager"
    );
    // A watcher that is not the window manager does not count.
    let _list = connect(&mut *connector).watch_tasks().expect("watching");
    let (code, _) = press_refusal(connect(&mut *connector).press_keys("com.example.app", &[w], 0));
    assert_eq!(code, ErrorCode::NoWindow);
    // The window manager shows no window for the task.
    fake_window_manager(&mut *connector, Some(KeysOutcome::NoWindow));
    let (code, detail) =
        press_refusal(connect(&mut *connector).press_keys("com.example.app", &[w], 0));
    assert_eq!(code, ErrorCode::NoWindow);
    assert!(
        detail.contains("com.example.app has no open window") && detail.contains("task 4"),
        "{detail}"
    );
    // Given the press, but nothing was released: nothing was held.
    let given = android.window_keys.lock().unwrap().clone();
    assert_eq!(given.len(), 1);
    assert!(given[0].0.down);
    // Keys Android has no code for are refused before anything is pressed.
    let (code, _) = press_refusal(connect(&mut *connector).press_keys("com.example.app", &[0], 0));
    assert_eq!(code, ErrorCode::InvalidSetting);
    let (code, _) =
        press_refusal(connect(&mut *connector).press_keys("com.example.app", &[w, w], 0));
    assert_eq!(code, ErrorCode::InvalidSetting);
    assert_eq!(android.window_keys.lock().unwrap().len(), 1);
}

pub fn press_keys_refused_while_the_editor_is_open(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(4, "Game")));
    fake_window_manager(&mut *connector, Some(KeysOutcome::EditorOpen));
    let w = keycode::letter('w').unwrap();
    let (code, detail) =
        press_refusal(connect(&mut *connector).press_keys("com.example.app", &[w], 300));
    assert_eq!(code, ErrorCode::KeysRefused);
    assert!(detail.contains("key map editor is open"), "{detail}");
    // Refused at once: no release follows, since nothing was pressed.
    let given = android.window_keys.lock().unwrap().clone();
    assert_eq!(given.len(), 1);
    assert!(given[0].0.down);
}

pub fn press_keys_refused_when_the_window_manager_goes(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(4, "Game")));
    fake_window_manager(&mut *connector, None);
    let w = keycode::letter('w').unwrap();
    let (code, detail) =
        press_refusal(connect(&mut *connector).press_keys("com.example.app", &[w], 0));
    assert_eq!(code, ErrorCode::NoWindow);
    assert!(detail.contains("went away"), "{detail}");
}

pub fn press_keys_reach_the_apps_window(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).unwrap();
    let mut focused = sample_task(6, "Game");
    focused.focused = true;
    android.publish(TaskEvent::Updated(sample_task(4, "Game")));
    android.publish(TaskEvent::Updated(focused));
    android.publish(TaskEvent::Updated(sample_task(9, "Game")));
    let taken = PressedKeys {
        mapped: 1,
        key_events: 1,
    };
    fake_window_manager(&mut *connector, Some(KeysOutcome::Pressed(taken)));
    // A watcher that is not the window manager is never given the keys.
    let mut list = connect(&mut *connector).watch_tasks().expect("watching");
    let w = keycode::letter('w').unwrap();
    let keys = [keycode::SHIFT_LEFT, w];
    let started = Instant::now();
    let pressed = connect(&mut *connector)
        .press_keys("com.example.app", &keys, 300)
        .expect("pressed");
    // The window's answer comes back, once the keys are released after the hold.
    assert_eq!(pressed, taken);
    assert!(started.elapsed() >= Duration::from_millis(300));
    let given = android.window_keys.lock().unwrap().clone();
    assert_eq!(given.len(), 2);
    let (down, up) = (&given[0].0, &given[1].0);
    assert_eq!(
        (down.task_id, down.key_codes.as_slice(), down.down),
        (6, &keys[..], true),
        "the focused task's window"
    );
    assert_eq!(
        (up.task_id, up.down, up.press_id),
        (6, false, down.press_id)
    );
    assert!(given[1].1.duration_since(given[0].1) >= Duration::from_millis(300));
    loop {
        match list.next(Duration::from_millis(200)) {
            Ok(Some(TaskEvent::WindowKeys(_))) => panic!("not the window manager's watch"),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    // Nothing else was asked of Android: no focus, no launch.
    assert!(android.requests.lock().unwrap().is_empty());
    assert!(android.keys.lock().unwrap().is_empty());
}

/// Waits until `android` has been given `count` pieces of pointer capture input, and returns
/// them.
fn captured_given(android: &PlainGuest, count: usize) -> Vec<CaptureInput> {
    android
        .wait_until(WAIT, |android| {
            let given = android.captured.lock().unwrap().clone();
            (given.len() >= count).then_some(given)
        })
        .unwrap_or_else(|| android.captured.lock().unwrap().clone())
}

pub fn captured_mouse_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    let moved = CaptureInput::Pointer(CapturedPointer {
        task_id: 4,
        dx: 12.5,
        dy: -3.0,
        buttons: buttons::PRIMARY,
        scroll_x: 0.0,
        scroll_y: 0.5,
    });
    let released = CaptureInput::Release { task_id: 4 };
    input
        .send_input(&crate::input::InputEvent::Capture(moved))
        .expect("the event is sent");
    input
        .send_input(&crate::input::InputEvent::Capture(released))
        .expect("the event is sent");
    let android = androids.of(&user).unwrap();
    assert_eq!(captured_given(&android, 2), vec![moved, released]);
    // A window that goes away after it sent a captured mouse, and let go, leaves nothing.
    drop(input);
    let mut again = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    again
        .send_input(&crate::input::InputEvent::Capture(moved))
        .expect("the event is sent");
    assert_eq!(captured_given(&android, 3).len(), 3);
    // One that goes away while it holds the pointer for a capture has Android end it.
    drop(again);
    assert_eq!(captured_given(&android, 4).last(), Some(&released));
}

pub fn app_shortcuts_reach_the_caller(make: MakeLocal<'_>) {
    use crate::tasks::{AppInfo, AppShortcut, PinShortcutRequest};
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    let mut stream = connect(&mut *connector).watch_tasks().expect("watching");
    let android = androids.of(&user).unwrap();
    let new_chat = AppShortcut {
        id: "new-chat".into(),
        short_label: "New chat".into(),
        long_label: "Start a new chat".into(),
        icon_png: vec![0x89, b'P', b'N', b'G', 9],
        rank: 0,
        manifest: true,
        ..Default::default()
    };
    let installed = TaskEvent::Installed(vec![AppInfo {
        package_name: "com.example.chat".into(),
        label: "Chat".into(),
        shortcuts: vec![new_chat.clone()],
        ..Default::default()
    }]);
    android.publish(installed.clone());
    assert_eq!(next_event(&mut stream), installed);
    let pin = TaskEvent::PinShortcut(PinShortcutRequest {
        request_id: 3,
        package_name: "com.example.chat".into(),
        app_label: "Chat".into(),
        shortcut: AppShortcut {
            pinned: true,
            ..new_chat
        },
    });
    android.publish(pin.clone());
    assert_eq!(next_event(&mut stream), pin);

    client
        .launch_shortcut("com.example.chat", "new-chat")
        .expect("the launch");
    client.answer_pin_shortcut(3, false).expect("the answer");
    assert_eq!(
        *android.requests.lock().unwrap(),
        vec![
            TaskRequest::LaunchShortcut {
                package_name: "com.example.chat".into(),
                shortcut_id: "new-chat".into(),
            },
            TaskRequest::AnswerPinShortcut {
                request_id: 3,
                accepted: false,
            },
        ]
    );
}

pub fn selection_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut input = connect(&mut *connector)
        .stream_input()
        .expect("streaming input");
    // Reconverting the first word: select it, make it the composition, compose over it.
    let text = [
        ImeEvent::SetSelection {
            task_id: 4,
            start: 0,
            end: 1,
        },
        ImeEvent::SetComposingRegion {
            task_id: 4,
            start: 0,
            end: 1,
        },
        ImeEvent::Composition {
            task_id: 4,
            text: "\u{6f22}".into(),
            cursor: 1,
        },
    ];
    for event in &text {
        input.send_ime(event).expect("the event is sent");
    }
    let android = androids.of(&user).unwrap();
    assert_eq!(text_given(&android, 3), text);
}

pub fn watcher_receives_cursor(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut stream = connect(&mut *connector).watch_tasks().expect("watching");
    let android = androids.of(&user).unwrap();
    android.publish(TaskEvent::Updated(sample_task(4, "Notes")));
    let cursor = TaskEvent::ImeCursor {
        task_id: 4,
        cursor: ImeCursor {
            left: 30,
            top: 40,
            right: 32,
            bottom: 70,
        },
    };
    android.publish(cursor.clone());
    assert_eq!(
        next_event(&mut stream),
        TaskEvent::Updated(sample_task(4, "Notes"))
    );
    assert_eq!(next_event(&mut stream), cursor);
}

pub fn input_stream_that_sends_a_request_is_disconnected(make: MakeLocal<'_>) {
    use dsa_protocol::host_api::types::{envelope::Body, request, Request, StreamInput};
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let stream = Request {
        id: 1,
        body: Some(request::Body::StreamInput(StreamInput {})),
    };
    dsa_protocol::host_api::send(&mut *connection, Body::Request(stream.clone())).unwrap();
    connection
        .recv(Some(WAIT))
        .expect("the answer to the request to stream input");
    dsa_protocol::host_api::send(&mut *connection, Body::Request(stream)).unwrap();
    assert!(
        connection.recv(Some(WAIT)).is_err(),
        "the service closes a client that sends a request on a stream of input"
    );
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Stopped
    );
}

/// Waits until `android` has been given `count` texts copied on the host.
fn host_texts(android: &PlainGuest, count: usize) -> Vec<String> {
    android
        .wait_until(WAIT, |android| {
            let texts = android.host_clipboard.lock().unwrap().clone();
            (texts.len() >= count).then_some(texts)
        })
        .unwrap_or_else(|| android.host_clipboard.lock().unwrap().clone())
}

pub fn host_clipboard_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut clipboard = connect(&mut *connector)
        .watch_clipboard()
        .expect("carrying the clipboard");
    clipboard.send("copied on the host").unwrap();
    clipboard.send("\u{d55c}\u{ae00}").unwrap();
    let android = androids.of(&user).expect("the caller's Android");
    assert_eq!(
        host_texts(&android, 2),
        vec![
            "copied on the host".to_string(),
            "\u{d55c}\u{ae00}".to_string()
        ]
    );
}

pub fn guest_clipboard_reaches_the_client(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut clipboard = connect(&mut *connector)
        .watch_clipboard()
        .expect("carrying the clipboard");
    let android = androids.of(&user).expect("the caller's Android");
    assert_eq!(clipboard.next(Duration::from_millis(50)).unwrap(), None);
    android.copy_in_android("copied in Android");
    assert_eq!(
        clipboard.next(WAIT).unwrap().as_deref(),
        Some("copied in Android")
    );
}

/// A small image as PNG: a 2 by 2 bitmap of four colours.
fn sample_png() -> Vec<u8> {
    let mut dib = vec![0u8; 40];
    dib[0] = 40;
    dib[4] = 2;
    dib[8] = 2;
    dib[12] = 1;
    dib[14] = 24;
    // Two rows of two blue-green-red pixels, each row padded to four bytes.
    dib.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0]);
    dib.extend_from_slice(&[0, 0, 255, 255, 255, 255, 0, 0]);
    crate::clipboard::dib_to_png(&dib).expect("a PNG")
}

pub fn host_clipboard_image_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut clipboard = connect(&mut *connector)
        .watch_clipboard()
        .expect("carrying the clipboard");
    let png = sample_png();
    clipboard.send_image(&png).unwrap();
    // Something that is not a PNG is refused by the client, and the connection goes on.
    assert!(clipboard.send_image(b"not an image").is_err());
    clipboard.send("after the image").unwrap();
    let android = androids.of(&user).expect("the caller's Android");
    assert_eq!(host_texts(&android, 1), vec!["after the image".to_string()]);
    assert_eq!(*android.host_clipboard_images.lock().unwrap(), vec![png]);
}

pub fn guest_clipboard_image_reaches_the_client(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut clipboard = connect(&mut *connector)
        .watch_clipboard()
        .expect("carrying the clipboard");
    let android = androids.of(&user).expect("the caller's Android");
    assert_eq!(
        clipboard.next_clip(Duration::from_millis(50)).unwrap(),
        None
    );
    let png = sample_png();
    android.copy_image_in_android(&png);
    android.copy_in_android("then text");
    assert_eq!(
        clipboard.next_clip(WAIT).unwrap(),
        Some(crate::clipboard::Clip::Image(png.into()))
    );
    assert_eq!(
        clipboard.next_clip(WAIT).unwrap(),
        Some(crate::clipboard::Clip::Text("then text".into()))
    );
}

pub fn device_identity_is_the_callers_own(make: MakeLocal<'_>) {
    use crate::device_identity::{
        DeviceIdentity, DeviceIdentityStore, Field, ImageBuild, MemoryDeviceIdentities,
    };
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemoryDeviceIdentities::default());
    let build = ImageBuild {
        release: "16".into(),
        id: "BP2A".into(),
        incremental: "1.dsaab".into(),
        tags: "release-keys".into(),
        arch: "x86_64".into(),
    };
    let service = HostApiService::new(Arc::new(PlainGuests::default()), "test service")
        .with_device_identities(store.clone(), Arc::new(move |_: &str| Some(build.clone())));
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);

    let (chosen, effective) = client.device_identity().unwrap();
    assert!(chosen.is_default());
    assert_eq!(effective.model, "Desktop Subsystem for Android");
    assert_eq!(
        effective.fingerprint,
        "DSA/dsa_x86_64/dsa_x86_64:16/BP2A/1.dsaab:user/release-keys"
    );

    let mut wanted = DeviceIdentity::default();
    wanted.set(Field::Model, "My tablet").unwrap();
    wanted.set(Field::Brand, "mine").unwrap();
    let (chosen, effective) = client.set_device_identity(&wanted).unwrap();
    assert_eq!(chosen, wanted);
    assert_eq!(effective.model, "My tablet");
    assert_eq!(
        effective.fingerprint,
        "mine/dsa_x86_64/dsa_x86_64:16/BP2A/1.dsaab:user/release-keys"
    );
    assert_eq!(store.get(&user).unwrap(), wanted);

    let refused = DeviceIdentity {
        fingerprint: "not a fingerprint".into(),
        ..DeviceIdentity::default()
    };
    match client.set_device_identity(&refused) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::InvalidSetting),
        other => panic!("a bad fingerprint was not refused: {other:?}"),
    }
    assert_eq!(
        store.get(&user).unwrap(),
        wanted,
        "a refused value changes nothing"
    );

    let (chosen, _) = client
        .set_device_identity(&DeviceIdentity::default())
        .unwrap();
    assert!(chosen.is_default());
}

pub fn device_identity_defaults_are_the_computers(make: MakeLocal<'_>) {
    use crate::computer_identity::{ComputerInfo, HostKind};
    use crate::device_identity::{DeviceIdentity, Field, ImageBuild, MemoryDeviceIdentities};
    let (listener, mut connector, _user) = make();
    let build = ImageBuild {
        release: "16".into(),
        id: "BP2A".into(),
        incremental: "1.dsaab".into(),
        tags: "release-keys".into(),
        arch: "x86_64".into(),
    };
    let service = HostApiService::new(Arc::new(PlainGuests::default()), "test service")
        .with_device_identities(
            Arc::new(MemoryDeviceIdentities::default()),
            Arc::new(move |_: &str| Some(build.clone())),
        )
        .with_computer_identity(Arc::new(|| ComputerInfo {
            system_manufacturer: "SAMSUNG ELECTRONICS CO., LTD.".into(),
            system_product: "960XGL".into(),
            system_family: "Galaxy Book4 Ultra".into(),
            system_version: "P10ALX".into(),
            baseboard_product: "NT960XGP-G72AG".into(),
            computer_name: "BREW-BOOK".into(),
            cpu_vendor: "GenuineIntel".into(),
            cpu_name: "Intel(R) Core(TM) Ultra 7 155H".into(),
            host_kind: HostKind::Desktop,
        }));
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);

    let report = client.device_identity_report().unwrap();
    assert_eq!(report.effective.manufacturer, "Samsung");
    assert_eq!(report.effective.brand, "Samsung");
    assert_eq!(report.effective.model, "NT960XGP-G72AG");
    assert_eq!(report.computer.model_name, "Galaxy Book4 Ultra");
    assert_eq!(report.computer.device_name, "BREW-BOOK");
    assert_eq!(report.computer.soc_manufacturer, "Intel");
    assert_eq!(report.computer.soc_model, "Core Ultra 7 155H");
    assert_eq!(
        report.effective.fingerprint,
        "Samsung/dsa_x86_64/dsa_x86_64:16/BP2A/1.dsaab:user/release-keys"
    );
    for key in [
        "manufacturer",
        "brand",
        "model",
        "model_name",
        "device_name",
    ] {
        assert_eq!(report.origin(key), "computer", "{key}");
    }
    for key in ["device", "name", "characteristics", "fingerprint.type"] {
        assert_eq!(report.origin(key), "dsa", "{key}");
    }

    // The user's choice wins, and the defaults stay what the computer says.
    let mut wanted = DeviceIdentity::default();
    wanted.set(Field::Model, "My tablet").unwrap();
    let report = client.set_device_identity_report(&wanted).unwrap();
    assert_eq!(report.effective.model, "My tablet");
    assert_eq!(report.defaults.model, "NT960XGP-G72AG");
    // Resetting gives the computer's value back.
    let report = client
        .set_device_identity_report(&DeviceIdentity::default())
        .unwrap();
    assert_eq!(report.effective.model, "NT960XGP-G72AG");
}

pub fn clipboard_setting_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(PlainGuests::default());
    let service =
        HostApiService::new(androids.clone(), "test service").with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    assert!(
        client
            .settings(&NoGuestSettings)
            .unwrap()
            .settings
            .clipboard,
        "on by default"
    );
    let off = client
        .set_settings(
            &Settings {
                clipboard: false,
                ..Settings::default()
            },
            &NoGuestSettings,
        )
        .expect("turning clipboard sharing off");
    assert!(!off.settings.clipboard);
    assert!(!store.get(&user).unwrap().clipboard);
    client
        .set_settings(&Settings::default(), &NoGuestSettings)
        .unwrap();
    assert_eq!(
        *androids.of(&user).unwrap().clipboard_shared.lock().unwrap(),
        vec![false, true]
    );
}

pub fn clipboard_client_that_sends_a_request_is_disconnected(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let watch = dsa_protocol::host_api::types::Request {
        id: 1,
        body: Some(
            dsa_protocol::host_api::types::request::Body::WatchClipboard(
                dsa_protocol::host_api::types::WatchClipboard {},
            ),
        ),
    };
    dsa_protocol::host_api::send(
        &mut *connection,
        dsa_protocol::host_api::types::envelope::Body::Request(watch.clone()),
    )
    .unwrap();
    connection
        .recv(Some(WAIT))
        .expect("the answer to the watch");
    // A frame that cannot be read is dropped, and the connection goes on.
    connection.send(&[0xff, 0xff, 0xff]).unwrap();
    dsa_protocol::host_api::send(
        &mut *connection,
        dsa_protocol::host_api::types::envelope::Body::Request(watch),
    )
    .unwrap();
    assert!(
        connection.recv(Some(WAIT)).is_err(),
        "the service closes a clipboard client that sends a request"
    );
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Stopped
    );
}

fn small_tree(epoch: u32) -> TreeUpdate {
    TreeUpdate {
        task_id: 7,
        epoch,
        full: true,
        roots: vec![1],
        nodes: vec![
            Node {
                id: 1,
                children: vec![2],
                class_name: "android.widget.FrameLayout".into(),
                ..Node::default()
            },
            Node {
                id: 2,
                class_name: "android.widget.Button".into(),
                text: "OK".into(),
                actions: vec![NodeAction::Click],
                ..Node::default()
            },
        ],
        removed: vec![],
        focused: Some(2),
        accessibility_focused: None,
    }
}

/// Waits until `watches` holds `expected`, which the service records from its own thread.
fn wait_for_watches(android: &PlainGuest, expected: &[(i32, bool)]) {
    let held = android.wait_until(WAIT, |android| {
        (*android.accessibility_watches.lock().unwrap() == expected).then_some(())
    });
    assert!(
        held.is_some(),
        "the watches were {:?}",
        android.accessibility_watches.lock().unwrap()
    );
}

pub fn accessibility_reaches_the_client(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut stream = connect(&mut *connector)
        .watch_accessibility(7)
        .expect("watching the tree");
    let android = androids.of(&user).expect("the caller's Android");
    wait_for_watches(&android, &[(7, true)]);
    assert_eq!(stream.next(Duration::from_millis(50)).unwrap(), None);
    // Another task's tree does not reach this watch.
    android.publish_accessibility(8, GuestAccessibility::Tree(small_tree(1)));
    android.publish_accessibility(7, GuestAccessibility::Tree(small_tree(1)));
    assert_eq!(
        stream.next(WAIT).unwrap(),
        Some(GuestAccessibility::Tree(small_tree(1)))
    );
    let result = ActionResult {
        request_id: 3,
        outcome: Err("the node is gone".into()),
    };
    android.publish_accessibility(7, GuestAccessibility::ActionResult(result.clone()));
    assert_eq!(
        stream.next(WAIT).unwrap(),
        Some(GuestAccessibility::ActionResult(result))
    );
    // An app's toast reaches the window's screen reader as well.
    let toast = crate::accessibility::Announcement {
        text: "Saved".into(),
        assertive: false,
        toast: true,
    };
    android.publish_accessibility(7, GuestAccessibility::Announcement(toast.clone()));
    assert_eq!(
        stream.next(WAIT).unwrap(),
        Some(GuestAccessibility::Announcement(toast))
    );
}

/// A screen reader hears a focus move as soon as Android sends it: the service passes each
/// tree on as it comes, not at its next look for news. The median over many trees is taken so
/// one slow wake-up of a busy machine does not decide it.
pub fn accessibility_trees_reach_the_client_at_once(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut stream = connect(&mut *connector)
        .watch_accessibility(7)
        .expect("watching the tree");
    let android = androids.of(&user).expect("the caller's Android");
    wait_for_watches(&android, &[(7, true)]);
    let mut took = Vec::new();
    for _ in 0..21 {
        // The service is idle, waiting for its client, when the tree comes.
        thread::sleep(Duration::from_millis(12));
        let sent = Instant::now();
        android.publish_accessibility(7, GuestAccessibility::Tree(small_tree(1)));
        assert_eq!(
            stream.next(WAIT).unwrap(),
            Some(GuestAccessibility::Tree(small_tree(1)))
        );
        took.push(sent.elapsed());
    }
    took.sort();
    let median = took[took.len() / 2];
    assert!(
        median < Duration::from_millis(10),
        "a tree took {median:?} (median) to reach the client; all: {took:?}"
    );
}

pub fn accessibility_listening_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut stream = connect(&mut *connector)
        .watch_accessibility(7)
        .expect("watching the tree");
    let android = androids.of(&user).expect("the caller's Android");
    wait_for_watches(&android, &[(7, true)]);
    stream.set_listening(true).unwrap();
    stream.set_listening(false).unwrap();
    let arrived = android.wait_until(WAIT, |android| {
        (android.accessibility_listening.lock().unwrap().len() >= 2).then_some(())
    });
    assert!(arrived.is_some(), "the listening never arrived");
    assert_eq!(
        *android.accessibility_listening.lock().unwrap(),
        vec![(7, true), (7, false)]
    );
    // Saying it keeps the watch: the connection is not closed for it.
    android.publish_accessibility(7, GuestAccessibility::Tree(small_tree(1)));
    assert_eq!(
        stream.next(WAIT).unwrap(),
        Some(GuestAccessibility::Tree(small_tree(1)))
    );
}

pub fn accessibility_actions_reach_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    let mut stream = client.watch_accessibility(7).expect("watching the tree");
    let android = androids.of(&user).expect("the caller's Android");
    let action = ActionRequest {
        epoch: 1,
        node_id: 2,
        action: NodeAction::Click,
        text: String::new(),
        request_id: 4,
        ..ActionRequest::default()
    };
    stream.perform(&action).unwrap();
    let arrived = android.wait_until(WAIT, |android| {
        (!android.accessibility_actions.lock().unwrap().is_empty()).then_some(())
    });
    assert!(arrived.is_some(), "the action never arrived");
    assert_eq!(
        *android.accessibility_actions.lock().unwrap(),
        vec![(7, action)]
    );
    // An action for an Android that is not running is answered with why.
    android.stop();
    let refused = ActionRequest {
        request_id: 5,
        ..ActionRequest {
            epoch: 1,
            node_id: 2,
            action: NodeAction::Click,
            text: String::new(),
            request_id: 0,
            ..ActionRequest::default()
        }
    };
    stream.perform(&refused).unwrap();
    match stream.next(WAIT).unwrap() {
        Some(GuestAccessibility::ActionResult(result)) => {
            assert_eq!(result.request_id, 5);
            assert!(result.outcome.is_err());
        }
        other => panic!("expected the refusal, got {other:?}"),
    }
    // Closing the connection ends the watch, so Android stops reading the tree.
    drop(stream);
    wait_for_watches(&android, &[(7, true), (7, false)]);
}

pub fn accessibility_client_that_sends_a_request_is_disconnected(make: MakeLocal<'_>) {
    use dsa_protocol::host_api::types as wire;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let watch = wire::Request {
        id: 1,
        body: Some(wire::request::Body::WatchAccessibility(
            wire::WatchAccessibility {
                task_id: 7,
                widget_id: 0,
            },
        )),
    };
    dsa_protocol::host_api::send(
        &mut *connection,
        wire::envelope::Body::Request(watch.clone()),
    )
    .unwrap();
    connection
        .recv(Some(WAIT))
        .expect("the answer to the watch");
    dsa_protocol::host_api::send(&mut *connection, wire::envelope::Body::Request(watch)).unwrap();
    assert!(
        connection.recv(Some(WAIT)).is_err(),
        "the service closes an accessibility client that sends a request"
    );
    let android = androids.of(&user).expect("the caller's Android");
    wait_for_watches(&android, &[(7, true), (7, false)]);
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Stopped
    );
}

pub fn link_reaches_the_client(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut links = connect(&mut *connector)
        .watch_links()
        .expect("watching links");
    let android = androids.of(&user).expect("the caller's Android");
    assert_eq!(links.next(Duration::from_millis(50)).unwrap(), None);
    android.open_link_in_android("https://example.com/page");
    assert_eq!(
        links.next(WAIT).unwrap().as_deref(),
        Some("https://example.com/page")
    );
}

pub fn touch_gestures_report_reaches_the_settings(make: MakeLocal<'_>) {
    use crate::touch_gestures::TouchGesturesState;
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(PlainGuests::default());
    let service =
        HostApiService::new(androids, "test service").with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let fresh = client.settings(&NoGuestSettings).unwrap();
    assert!(fresh.settings.touch_gestures_off, "on by default");
    assert_eq!(fresh.touch_gestures, TouchGesturesState::Unknown);

    client
        .report_touch_gestures(&TouchGesturesState::Available)
        .expect("the window manager's report");
    assert_eq!(
        client.settings(&NoGuestSettings).unwrap().touch_gestures,
        TouchGesturesState::Available
    );

    let failed = TouchGesturesState::Failed("access is denied".into());
    client.report_touch_gestures(&failed).unwrap();
    // A client that turns the setting off still sees why it cannot be used.
    let off = client
        .set_settings(
            &Settings {
                touch_gestures_off: false,
                ..Settings::default()
            },
            &NoGuestSettings,
        )
        .expect("turning the setting off");
    assert!(!off.settings.touch_gestures_off);
    assert_eq!(off.touch_gestures, failed);
    assert!(!store.get(&user).unwrap().touch_gestures_off);

    client
        .report_touch_gestures(&TouchGesturesState::Unsupported)
        .unwrap();
    assert_eq!(
        client.settings(&NoGuestSettings).unwrap().touch_gestures,
        TouchGesturesState::Unsupported
    );
}

pub fn graphics_report_reaches_the_settings_and_gates_the_start(make: MakeLocal<'_>) {
    use crate::graphics_state::GraphicsState;
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(PlainGuests::default());
    let service =
        HostApiService::new(androids.clone(), "test service").with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let fresh = client.settings(&NoGuestSettings).unwrap();
    assert_eq!(fresh.settings.vulkan_driver, "auto", "auto by default");
    assert_eq!(fresh.graphics, GraphicsState::Unknown);

    // The setting is the user's, normalised, and anything else is refused.
    let dozen = client
        .set_settings(
            &Settings {
                vulkan_driver: "Dozen".into(),
                ..Settings::default()
            },
            &NoGuestSettings,
        )
        .expect("choosing dozen");
    assert_eq!(dozen.settings.vulkan_driver, "dozen");
    assert_eq!(store.get(&user).unwrap().vulkan_driver, "dozen");
    match client.set_settings(
        &Settings {
            vulkan_driver: "swiftshader".into(),
            ..Settings::default()
        },
        &NoGuestSettings,
    ) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InvalidSetting);
            assert!(detail.contains("Vulkan driver"), "{detail}");
        }
        other => panic!("an unknown Vulkan driver was taken: {other:?}"),
    }
    assert_eq!(store.get(&user).unwrap().vulkan_driver, "dozen");

    // A renderer with nothing to draw on keeps Android stopped, with what to install.
    let missing = GraphicsState::Unavailable("install the Compatibility Pack".into());
    client
        .report_graphics(&missing)
        .expect("the window manager's report");
    assert_eq!(client.settings(&NoGuestSettings).unwrap().graphics, missing);
    match client.start() {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::Unavailable);
            assert!(
                detail.contains("install the Compatibility Pack"),
                "{detail}"
            );
        }
        other => panic!("Android started with nothing to draw on: {other:?}"),
    }
    assert_ne!(
        androids.of(&user).map(|android| android.state()),
        Some(SessionState::Active)
    );

    // Once the renderer runs, even on the CPU, Android starts.
    let cpu = GraphicsState::LayeredOnCpu("Microsoft Basic Render Driver".into());
    client.report_graphics(&cpu).unwrap();
    assert_eq!(client.settings(&NoGuestSettings).unwrap().graphics, cpu);
    assert_eq!(client.start().unwrap().state, SessionState::Active);
}

/// A made-up guest's own setting of each user: how far its windows are zoomed, in percent.
pub static MADE_UP_ZOOM: GuestKey = GuestKey {
    name: "zoom",
    after: "freeze",
    default: GuestValue::U16(100),
    keep: GuestKey::as_given,
};

/// A made-up guest's own setting of the computer: whether its printer is shared.
pub static MADE_UP_PRINTER: GuestKey = GuestKey {
    name: "shared_printer",
    after: "image_updates",
    default: GuestValue::Bool(false),
    keep: GuestKey::as_given,
};

/// How the made-up guest's settings travel: as `name=value` words in the list of managed
/// settings, which the service every guest shares leaves to the guest.
pub struct MadeUpSettingsWire;

/// The made-up guest's settings in the settings message.
pub static MADE_UP_SETTINGS: MadeUpSettingsWire = MadeUpSettingsWire;

impl MadeUpSettingsWire {
    fn value(wire: &types::Settings, key: &GuestKey) -> Option<String> {
        let prefix = format!("{}=", key.name);
        wire.managed
            .iter()
            .find_map(|word| word.strip_prefix(&prefix).map(str::to_string))
    }
}

impl GuestSettingsWire for MadeUpSettingsWire {
    fn read(&self, wire: &types::Settings) -> GuestSettings {
        let mut settings = GuestSettings::default();
        if let Some(zoom) = Self::value(wire, &MADE_UP_ZOOM).and_then(|zoom| zoom.parse().ok()) {
            settings.user.set(&MADE_UP_ZOOM, GuestValue::U16(zoom));
        }
        if let Some(shared) = Self::value(wire, &MADE_UP_PRINTER) {
            settings
                .machine
                .set(&MADE_UP_PRINTER, GuestValue::Bool(shared == "on"));
        }
        settings
    }

    fn refusal(&self, wire: &types::Settings) -> Option<String> {
        (Self::value(wire, &MADE_UP_ZOOM).as_deref() == Some("0"))
            .then(|| "a zoom of 0 shows nothing; use one from 1".to_string())
    }

    fn write(&self, settings: &GuestSettings, wire: &mut types::Settings) {
        if let GuestValue::U16(zoom) = settings.user.get(&MADE_UP_ZOOM) {
            wire.managed.push(format!("zoom={zoom}"));
        }
        if let GuestValue::Bool(shared) = settings.machine.get(&MADE_UP_PRINTER) {
            wire.managed.push(format!(
                "shared_printer={}",
                if shared { "on" } else { "off" }
            ));
        }
    }
}

/// The made-up guest's part of the service: its settings, and nothing else.
pub struct MadeUpGuestPart;

impl GuestApi<dyn UserAndroid> for MadeUpGuestPart {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn settings_wire(&self) -> &dyn GuestSettingsWire {
        &MADE_UP_SETTINGS
    }
}

/// The made-up guest's settings in `settings`: the zoom of the user's windows, and whether the
/// computer's printer is shared.
pub fn made_up_settings(settings: &GuestSettings) -> (GuestValue, GuestValue) {
    (
        settings.user.get(&MADE_UP_ZOOM),
        settings.machine.get(&MADE_UP_PRINTER),
    )
}

pub fn guest_settings_travel_with_the_settings(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(PlainGuests::default());
    let service = HostApiService::new(androids, "test service")
        .with_guest(MadeUpGuestPart)
        .with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let fresh = client.settings(&MADE_UP_SETTINGS).unwrap().settings;
    assert_eq!(
        made_up_settings(&fresh.guest),
        (GuestValue::U16(100), GuestValue::Bool(false)),
        "the guest's defaults"
    );

    // The guest's own setting is saved and answered with the others.
    let mut zoomed = fresh.clone();
    zoomed.guest.user.set(&MADE_UP_ZOOM, GuestValue::U16(150));
    let changed = client.set_settings(&zoomed, &MADE_UP_SETTINGS).unwrap();
    assert_eq!(changed.settings, zoomed);
    assert_eq!(
        store.get(&user).unwrap().guest.user.get(&MADE_UP_ZOOM),
        GuestValue::U16(150)
    );

    // A change of a setting every guest has keeps the guest's own as they were read.
    let mut read = client.settings(&MADE_UP_SETTINGS).unwrap().settings;
    assert_eq!(read, zoomed);
    read.clipboard = false;
    client.set_settings(&read, &MADE_UP_SETTINGS).unwrap();
    let kept = store.get(&user).unwrap();
    assert!(!kept.clipboard);
    assert_eq!(kept.guest.user.get(&MADE_UP_ZOOM), GuestValue::U16(150));

    // What the guest refuses is not saved, and the caller learns why.
    let mut nothing = read.clone();
    nothing.guest.user.set(&MADE_UP_ZOOM, GuestValue::U16(0));
    match client.set_settings(&nothing, &MADE_UP_SETTINGS) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InvalidSetting);
            assert!(detail.contains("a zoom of 0"), "{detail}");
        }
        other => panic!("expected the guest to refuse the zoom, got {other:?}"),
    }
    assert_eq!(
        store.get(&user).unwrap().guest.user.get(&MADE_UP_ZOOM),
        GuestValue::U16(150)
    );

    // A client that knows none of the guest's settings reads only the shared ones.
    let plain = client.settings(&NoGuestSettings).unwrap().settings;
    assert_eq!(plain.guest, GuestSettings::default());
    assert!(!plain.clipboard);
}

pub fn file_sharing_setting_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(PlainGuests::default());
    let service =
        HostApiService::new(androids.clone(), "test service").with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let read = client.settings(&NoGuestSettings).unwrap().settings;
    assert!(read.file_sharing, "folders are shared by default");
    assert_eq!(read.shared_folders, crate::file_share::all_folders());
    let changed = client
        .set_settings(
            &Settings {
                shared_folders: vec!["Pictures".into(), "Documents".into()],
                ..Settings::default()
            },
            &NoGuestSettings,
        )
        .expect("choosing the shared folders");
    assert_eq!(changed.settings.shared_folders, ["Documents", "Pictures"]);
    client
        .set_settings(
            &Settings {
                file_sharing: false,
                ..Settings::default()
            },
            &NoGuestSettings,
        )
        .expect("turning file sharing off");
    assert!(!store.get(&user).unwrap().file_sharing);
    assert!(client
        .set_settings(
            &Settings {
                shared_folders: vec!["..".into()],
                ..Settings::default()
            },
            &NoGuestSettings
        )
        .is_err());
    assert_eq!(
        *androids.of(&user).unwrap().shared_folders.lock().unwrap(),
        vec![
            (true, vec!["Documents".to_string(), "Pictures".to_string()]),
            (false, crate::file_share::all_folders()),
        ]
    );
}

/// The task [`PlainGuest`] has an app dragging out of.
const DRAGGING_TASK: i32 = 7;
/// The ID of [`PlainGuest`]'s drag.
const DRAG_ID: u32 = 3;
/// The content of the file [`PlainGuest`]'s drag carries.
const DRAGGED_FILE: &[u8] = b"the notes an app dragged out of its window";

pub fn dragged_file_reaches_the_caller(make: MakeLocal<'_>) {
    use std::io::Read;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    let out = |task_id| crate::drag::DragOut {
        task_id,
        x: 10.0,
        y: 0.0,
        tool: types::PointerTool::Mouse as i32,
        pointer_id: 0,
    };
    assert_eq!(
        client.drag_out(out(DRAGGING_TASK + 1)).unwrap(),
        None,
        "a window nothing is dragged out of starts no drag"
    );
    let offer = client
        .drag_out(out(DRAGGING_TASK))
        .unwrap()
        .expect("the drag");
    assert_eq!(offer.items[0].name, "notes.txt");
    assert_eq!(offer.text().as_deref(), Some("hello"));
    let mut copied = Vec::new();
    crate::drag::DragContent::new(offer.drag_id, 0, crate::IDENTITY.guest, |read| {
        client.read_drag(read).map_err(|e| e.to_string())
    })
    .read_to_end(&mut copied)
    .unwrap();
    assert_eq!(copied, DRAGGED_FILE, "the file arrives as it is in Android");
    client.end_drag(offer.drag_id, true).unwrap();
    assert_eq!(
        *androids.of(&user).unwrap().ended_drags.lock().unwrap(),
        [(DRAG_ID, true)]
    );
}

pub fn android_files_reach_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let location = connect(&mut *connector).android_files().unwrap();
    assert_eq!(location, r"\\dsx\Android");
    assert_eq!(
        androids.of(&user).unwrap().state(),
        SessionState::Active,
        "asking for the files starts Android"
    );
}

pub fn link_client_that_sends_is_disconnected(make: MakeLocal<'_>) {
    use dsa_protocol::host_api::types as wire;
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let watch = wire::Request {
        id: 1,
        body: Some(wire::request::Body::WatchLinks(wire::WatchLinks {})),
    };
    dsa_protocol::host_api::send(
        &mut *connection,
        wire::envelope::Body::Request(watch.clone()),
    )
    .unwrap();
    connection
        .recv(Some(WAIT))
        .expect("the answer to the watch");
    dsa_protocol::host_api::send(&mut *connection, wire::envelope::Body::Request(watch)).unwrap();
    assert!(
        connection.recv(Some(WAIT)).is_err(),
        "the service closes a link client that sends a frame"
    );
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Stopped,
        "the service goes on"
    );
}

pub fn file_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    // Larger than one piece on the local API, and not a whole number of them.
    let content: Vec<u8> = (0..(2 * crate::files::LOCAL_CHUNK_BYTES + 12_345))
        .map(|i| (i % 251) as u8)
        .collect();
    let file = FileTransfer {
        name: "\u{c0ac}\u{c9c4} photo.jpg".into(),
        content,
        action: FileAction::Send,
        package: String::new(),
    };
    connect(&mut *connector)
        .open_file(&file)
        .expect("sending the file");
    let empty = FileTransfer {
        name: "empty.txt".into(),
        content: Vec::new(),
        action: FileAction::View,
        package: String::new(),
    };
    connect(&mut *connector)
        .open_file(&empty)
        .expect("sending an empty file");
    assert_eq!(
        *androids.of(&user).unwrap().files.lock().unwrap(),
        vec![file, empty]
    );
}

/// Sends an OpenFile request by hand and returns the connection and the first answer.
fn raw_open_file(
    connector: &mut dyn Connector,
    open: dsa_protocol::host_api::types::OpenFile,
) -> (
    Box<dyn dsa_transport::Connection>,
    dsa_protocol::host_api::types::Response,
) {
    use dsa_protocol::host_api::types as wire;
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    dsa_protocol::host_api::send(
        &mut *connection,
        wire::envelope::Body::Request(wire::Request {
            id: 7,
            body: Some(wire::request::Body::OpenFile(open)),
        }),
    )
    .unwrap();
    let answer = response_of(&mut *connection);
    (connection, answer)
}

fn response_of(
    connection: &mut dyn dsa_transport::Connection,
) -> dsa_protocol::host_api::types::Response {
    use dsa_protocol::host_api::types as wire;
    let frame = connection.recv(Some(WAIT)).expect("an answer");
    match dsa_protocol::host_api::decode(&frame) {
        Ok(wire::Envelope {
            body: Some(wire::envelope::Body::Response(response)),
        }) => response,
        other => panic!("expected a response, got {other:?}"),
    }
}

fn refusal(response: &dsa_protocol::host_api::types::Response) -> Option<(i32, String)> {
    match &response.body {
        Some(dsa_protocol::host_api::types::response::Body::Error(error)) => {
            Some((error.code, error.detail.clone()))
        }
        _ => None,
    }
}

pub fn oversized_file_is_refused(make: MakeLocal<'_>) {
    use dsa_protocol::host_api::types as wire;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let (_connection, answer) = raw_open_file(
        &mut *connector,
        wire::OpenFile {
            name: "movie.mp4".into(),
            size: MAX_FILE_BYTES + 1,
            action: wire::FileAction::View as i32,
            package: String::new(),
        },
    );
    let (code, detail) = refusal(&answer).expect("the file is refused");
    assert_eq!(code, ErrorCode::FileRefused as i32);
    assert!(detail.contains("MiB"), "{detail}");
    let (_connection, answer) = raw_open_file(
        &mut *connector,
        wire::OpenFile {
            name: "..\\secret".into(),
            size: 3,
            action: wire::FileAction::View as i32,
            package: String::new(),
        },
    );
    assert_eq!(
        refusal(&answer).map(|(code, _)| code),
        Some(ErrorCode::FileRefused as i32),
        "a name with a folder is refused"
    );
    assert!(androids.of(&user).unwrap().files.lock().unwrap().is_empty());
}

pub fn file_for_stopped_android_is_refused(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let file = FileTransfer {
        name: "a.txt".into(),
        content: b"abc".to_vec(),
        action: FileAction::View,
        package: String::new(),
    };
    match connect(&mut *connector).open_file(&file) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::NotRunning);
            assert!(detail.contains("not running"), "{detail}");
        }
        other => panic!("expected the file to be refused, got {other:?}"),
    }
}

pub fn malformed_file_is_refused(make: MakeLocal<'_>) {
    use dsa_protocol::host_api::types as wire;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let open = wire::OpenFile {
        name: "a.txt".into(),
        size: 4,
        action: wire::FileAction::View as i32,
        package: String::new(),
    };

    // More bytes than announced.
    let (mut connection, answer) = raw_open_file(&mut *connector, open.clone());
    assert!(refusal(&answer).is_none(), "the file is taken at first");
    dsa_protocol::host_api::send(
        &mut *connection,
        wire::envelope::Body::FileChunk(wire::FileChunk {
            data: b"too long".to_vec(),
        }),
    )
    .unwrap();
    let (code, _) = refusal(&response_of(&mut *connection)).expect("refused");
    assert_eq!(code, ErrorCode::FileRefused as i32);

    // An unreadable frame in place of a piece.
    let (mut connection, _) = raw_open_file(&mut *connector, open.clone());
    connection.send(&[0xff, 0xff, 0xff]).unwrap();
    let (code, _) = refusal(&response_of(&mut *connection)).expect("refused");
    assert_eq!(code, ErrorCode::FileRefused as i32);

    // Neither open nor share.
    let (_connection, answer) = raw_open_file(
        &mut *connector,
        wire::OpenFile {
            action: wire::FileAction::Unspecified as i32,
            ..open
        },
    );
    assert!(refusal(&answer).is_some());

    assert!(androids.of(&user).unwrap().files.lock().unwrap().is_empty());
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Active,
        "the service goes on"
    );
}

fn sample_background_app(title: &str) -> BackgroundApp {
    BackgroundApp {
        package_name: "com.example.music".into(),
        app_label: "Music".into(),
        icon_png: vec![0x89, b'P', b'N', b'G'],
        title: title.into(),
        text: "\u{c544}\u{c774}\u{c720}".into(),
        actions: vec!["Pause".into(), "Next".into()],
    }
}

fn sample_media() -> MediaSession {
    MediaSession {
        package_name: "com.example.music".into(),
        app_label: "Music".into(),
        title: "Song".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        art_png: vec![0x89, b'P', b'N', b'G'],
        playback: Playback::Playing,
        can_play: false,
        can_pause: true,
        can_next: true,
        can_previous: true,
    }
}

pub fn background_apps_reach_a_watcher(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).expect("the caller's Android");
    let playing = sample_background_app("Playing");
    android.background_event(BackgroundEvent::App(playing.clone()));

    let mut watch = connect(&mut *connector)
        .watch_background()
        .expect("watching the apps that run in the background");
    assert_eq!(
        watch.apps,
        vec![playing.clone()],
        "starts from the apps now"
    );
    assert!(watch.media.is_empty());
    assert_eq!(watch.next(Duration::from_millis(50)).unwrap(), None);

    let media = sample_media();
    android.background_event(BackgroundEvent::Media(media.clone()));
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(BackgroundEvent::Media(media.clone()))
    );
    let paused = sample_background_app("Paused");
    android.background_event(BackgroundEvent::App(paused.clone()));
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(BackgroundEvent::App(paused.clone()))
    );
    assert_eq!(
        connect(&mut *connector).background_apps().unwrap(),
        (vec![paused], vec![media])
    );
    android.background_event(BackgroundEvent::AppRemoved {
        package_name: playing.package_name.clone(),
    });
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(BackgroundEvent::AppRemoved {
            package_name: playing.package_name
        })
    );
}

/// An output of sound that plays `package` at `volume`.
pub fn sample_app_stream(stream: &str, package: &str, volume: f32) -> AppStream {
    AppStream {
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

pub fn app_audio_reaches_a_watcher(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let android = androids.of(&user).expect("the caller's Android");
    let first = vec![
        sample_app_stream("primary", "", 1.0),
        sample_app_stream("app 0", "com.example.music", 0.5),
    ];
    android.list_app_audio(first.clone());

    let mut watch = connect(&mut *connector)
        .watch_app_audio()
        .expect("watching the outputs of Android's sound");
    assert_eq!(watch.streams, first, "starts from the outputs now");
    assert_eq!(watch.next(Duration::from_millis(50)).unwrap(), None);
    let louder = vec![
        sample_app_stream("primary", "", 1.0),
        sample_app_stream("app 0", "com.example.music", 0.75),
    ];
    android.list_app_audio(louder.clone());
    assert_eq!(watch.next(WAIT).unwrap(), Some(louder));

    let change = VolumeChange {
        package_name: "com.example.music".into(),
        volume: 0.25,
        muted: true,
    };
    connect(&mut *connector)
        .set_app_volume(&change)
        .expect("the host's volume reaches Android");
    assert_eq!(*android.app_volumes.lock().unwrap(), vec![change.clone()]);
    // A stopped Android has no app to set it for, and that is no failure.
    connect(&mut *connector).stop().unwrap();
    connect(&mut *connector)
        .set_app_volume(&change)
        .expect("nothing to set is no failure");
    assert_eq!(android.app_volumes.lock().unwrap().len(), 1);
}

pub fn malformed_app_volume_is_refused(make: MakeLocal<'_>) {
    let (listener, mut connector, _user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    let refused = client.set_app_volume(&VolumeChange {
        package_name: "not a package".into(),
        volume: 0.5,
        muted: false,
    });
    assert!(
        refused.is_err(),
        "a package name that is not one is refused"
    );
    // The service goes on.
    assert!(connect(&mut *connector).status().is_ok());
}

pub fn background_actions_reach_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    let package = "com.example.music";
    client
        .act_on_background(package, BackgroundCommand::Open)
        .expect("opened");
    client
        .act_on_background(package, BackgroundCommand::Action(1))
        .expect("action run");
    client
        .control_media(package, MediaCommand::Pause)
        .expect("paused");
    client
        .act_on_background(package, BackgroundCommand::Stop)
        .expect("stopped");
    assert_eq!(
        *androids
            .of(&user)
            .unwrap()
            .background_requests
            .lock()
            .unwrap(),
        vec![
            BackgroundRequest::App(package.into(), BackgroundCommand::Open),
            BackgroundRequest::App(package.into(), BackgroundCommand::Action(1)),
            BackgroundRequest::Media(package.into(), MediaCommand::Pause),
            BackgroundRequest::App(package.into(), BackgroundCommand::Stop),
        ]
    );
}

pub fn background_action_needs_a_running_android(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut client = connect(&mut *connector);
    match client.act_on_background("com.example.music", BackgroundCommand::Stop) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::NotRunning),
        other => panic!("expected the Android not to be running, got {other:?}"),
    }
}

pub fn malformed_background_action_is_refused(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    for package in ["", "../../evil", "a b", "com.example/x"] {
        match client.act_on_background(package, BackgroundCommand::Stop) {
            Err(ClientError::Service { code, .. }) => {
                assert_eq!(code, ErrorCode::UnknownRequest, "{package:?}")
            }
            other => panic!("expected {package:?} to be refused, got {other:?}"),
        }
    }
    match client.act_on_background(
        "com.example.music",
        BackgroundCommand::Action(crate::background::MAX_ACTIONS as u32),
    ) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::UnknownRequest),
        other => panic!("expected an action past the last to be refused, got {other:?}"),
    }
    assert!(androids
        .of(&user)
        .unwrap()
        .background_requests
        .lock()
        .unwrap()
        .is_empty());
    assert_eq!(
        client.status().unwrap().state,
        SessionState::Active,
        "the service goes on"
    );
}

fn sample_notification(key: &str, title: &str) -> Notification {
    Notification {
        key: key.into(),
        package_name: "com.example.chat".into(),
        app_label: "Chat".into(),
        title: title.into(),
        text: "\u{c548}\u{b155}".into(),
        icon_png: vec![0x89, b'P', b'N', b'G'],
        importance: 4,
        high_priority: true,
        clearable: true,
        when_millis: 1_700_000_000_000,
        buttons: Vec::new(),
        ..Notification::default()
    }
}

pub fn notification_buttons_reach_a_watcher(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut watch = connect(&mut *connector)
        .watch_notifications()
        .expect("watching notifications");
    let android = androids.of(&user).expect("the caller's Android");
    let posted = Notification {
        buttons: vec![
            NotificationButton {
                title: "Reply".into(),
                reply: true,
                reply_label: "Reply to Ann".into(),
                reply_choices: vec!["On my way".into(), "\u{c548}\u{b155}".into()],
                reply_choices_only: false,
                semantic_action: 1,
            },
            NotificationButton {
                title: "Delete".into(),
                semantic_action: 4,
                ..Default::default()
            },
        ],
        ..sample_notification("0|com.example.chat|1|null|10100", "Ann")
    };
    android.notify(NotificationEvent::posted(posted.clone()));
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(NotificationEvent::posted(posted))
    );
}

pub fn notification_button_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    let reply = NotificationAction::Button {
        key: "0|com.example.chat|1|null|10100".into(),
        button: 0,
        title: "Reply".into(),
        reply: "see you at noon".into(),
    };
    let read = NotificationAction::Button {
        key: "0|com.example.chat|1|null|10100".into(),
        button: 1,
        title: "Mark as read".into(),
        reply: String::new(),
    };
    client.act_on_notification(&reply).expect("replied");
    client.act_on_notification(&read).expect("marked as read");
    assert_eq!(
        *androids
            .of(&user)
            .unwrap()
            .notification_actions
            .lock()
            .unwrap(),
        vec![reply, read]
    );
}

pub fn notifications_reach_a_watcher(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut watch = connect(&mut *connector)
        .watch_notifications()
        .expect("watching notifications");
    let android = androids.of(&user).expect("the caller's Android");
    assert_eq!(watch.next(Duration::from_millis(50)).unwrap(), None);
    let posted = sample_notification("0|com.example.chat|1|null|10100", "Ann");
    android.notify(NotificationEvent::posted(posted.clone()));
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(NotificationEvent::posted(posted.clone()))
    );
    let updated = sample_notification("0|com.example.chat|1|null|10100", "Ann (2)");
    android.notify(NotificationEvent::posted(updated.clone()));
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(NotificationEvent::posted(updated))
    );
    android.notify(NotificationEvent::Removed {
        key: posted.key.clone(),
    });
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(NotificationEvent::Removed { key: posted.key })
    );
}

/// A print job an app started.
pub fn sample_print_request(job_id: u32) -> PrintRequest {
    PrintRequest {
        job_id,
        package_name: "com.example.docs".into(),
        app_label: "Docs".into(),
        document_name: "Quarterly report".into(),
    }
}

/// A document of `size` bytes that starts as a PDF does, written for the layout `layout_id`.
pub fn sample_print_document(job_id: u32, layout_id: u32, size: usize) -> PrintDocument {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    pdf.extend((0..size.saturating_sub(pdf.len())).map(|i| (i % 251) as u8));
    PrintDocument {
        job_id,
        layout_id,
        page_count: 3,
        written: vec![PageRange::new(0, 1)],
        pdf: Arc::new(pdf).into(),
    }
}

/// A layout a print dialog asks for when the user picked A4 in landscape.
pub fn sample_print_layout() -> PrintLayout {
    PrintLayout {
        media_width_mils: 8268,
        media_height_mils: 11693,
        landscape: true,
        color: true,
        duplex: Duplex::LongEdge,
        dpi: 600,
        preview: true,
        pages: vec![PageRange::new(0, 1)],
    }
}

pub fn print_layout_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let layout = sample_print_layout();
    connect(&mut *connector)
        .lay_out_print_job(5, 2, &layout)
        .expect("asked for the layout");
    assert_eq!(
        *androids.of(&user).unwrap().print_layouts.lock().unwrap(),
        vec![(5, 2, layout)]
    );
}

pub fn print_job_reaches_one_watcher(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut first = connect(&mut *connector)
        .watch_print_jobs()
        .expect("watching print jobs");
    let mut second = connect(&mut *connector)
        .watch_print_jobs()
        .expect("watching print jobs");
    let android = androids.of(&user).expect("the caller's Android");
    assert_eq!(first.next(Duration::from_millis(50)).unwrap(), None);
    let job = sample_print_request(5);
    assert!(android.print(PrintEvent::Job(job.clone())));
    assert_eq!(first.next(WAIT).unwrap(), Some(PrintEvent::Job(job)));
    assert_eq!(
        second.next(Duration::from_millis(200)).unwrap(),
        None,
        "one dialog per job"
    );
    // Larger than one piece, so it crosses in several.
    let document = sample_print_document(5, 2, crate::print::PIECE_BYTES * 2 + 17);
    android.print(PrintEvent::Document(document.clone()));
    assert_eq!(
        first.next(WAIT).unwrap(),
        Some(PrintEvent::Document(document))
    );
    let failed = PrintEvent::LayoutFailed {
        job_id: 5,
        layout_id: 3,
        why: "the app ran out of memory".into(),
    };
    android.print(failed.clone());
    assert_eq!(first.next(WAIT).unwrap(), Some(failed));
    android.print(PrintEvent::Withdrawn { job_id: 5 });
    assert_eq!(
        first.next(WAIT).unwrap(),
        Some(PrintEvent::Withdrawn { job_id: 5 })
    );
}

/// A document that lies in the memory Android shares for print documents reaches the watcher as
/// its place there, with no piece: nothing of it crosses the local API. The client's release
/// reaches the caller's Android, and a watch that ends releases every such document it gave.
pub fn print_document_in_shared_memory_crosses_without_pieces(make: MakeLocal<'_>) {
    use crate::print::PrintPdf;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut watch = connect(&mut *connector)
        .watch_print_jobs()
        .expect("watching print jobs");
    let android = androids.of(&user).expect("the caller's Android");
    assert!(android.print(PrintEvent::Job(sample_print_request(5))));
    assert!(matches!(
        watch.next(WAIT).unwrap(),
        Some(PrintEvent::Job(_))
    ));
    let mut document = sample_print_document(5, 2, 10);
    document.pdf = PrintPdf::InRegion {
        region_id: 0x5150,
        offset: 64 * 1024,
        size: 3 * 1024 * 1024,
    };
    android.print(PrintEvent::Document(document.clone()));
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(PrintEvent::Document(document))
    );
    // Nothing more came for it: a piece would have been a frame here.
    android.print(PrintEvent::Withdrawn { job_id: 5 });
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(PrintEvent::Withdrawn { job_id: 5 })
    );
    connect(&mut *connector)
        .release_print_job_document(5, 2)
        .expect("released");
    assert_eq!(*android.print_releases.lock().unwrap(), vec![(5, 2)]);
    // The watch ends: the service releases what it gave, a second time changing nothing.
    drop(watch);
    android.wait_until(WAIT, |android| {
        (android.print_releases.lock().unwrap().len() >= 2).then_some(())
    });
    assert_eq!(
        *android.print_releases.lock().unwrap(),
        vec![(5, 2), (5, 2)]
    );
}

pub fn print_outcome_reaches_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    client
        .report_print_job(1, &PrintOutcome::Printed)
        .expect("printed");
    client
        .report_print_job(2, &PrintOutcome::Canceled)
        .expect("canceled");
    client
        .report_print_job(3, &PrintOutcome::Failed("the printer is offline".into()))
        .expect("failed");
    assert_eq!(
        *androids.of(&user).unwrap().print_results.lock().unwrap(),
        vec![
            (1, PrintOutcome::Printed),
            (2, PrintOutcome::Canceled),
            (3, PrintOutcome::Failed("the printer is offline".into())),
        ]
    );
}

pub fn malformed_print_outcome_is_refused(make: MakeLocal<'_>) {
    use dsa_protocol::host_api::types::{
        envelope::Body, request, response, Envelope, ReportPrintJob, Request,
    };
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    for (id, outcome) in [0, 77].into_iter().enumerate() {
        let request = Request {
            id: id as u64 + 1,
            body: Some(request::Body::ReportPrintJob(ReportPrintJob {
                job_id: 1,
                outcome,
                message: String::new(),
            })),
        };
        dsa_protocol::host_api::send(&mut *connection, Body::Request(request)).unwrap();
        let frame = connection.recv(Some(WAIT)).expect("an answer");
        match dsa_protocol::host_api::decode(&frame) {
            Ok(Envelope {
                body:
                    Some(Body::Response(dsa_protocol::host_api::types::Response {
                        body: Some(response::Body::Error(_)),
                        ..
                    })),
            }) => {}
            other => panic!("expected the outcome to be refused, got {other:?}"),
        }
    }
    assert!(androids
        .of(&user)
        .unwrap()
        .print_results
        .lock()
        .unwrap()
        .is_empty());
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Active,
        "the service goes on"
    );
}

pub fn notification_actions_reach_the_caller(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    let open = NotificationAction::Open {
        key: "0|com.example.chat|1|null|10100".into(),
    };
    let dismiss = NotificationAction::Dismiss {
        key: "0|com.example.chat|2|null|10100".into(),
    };
    client.act_on_notification(&open).expect("opened");
    client.act_on_notification(&dismiss).expect("dismissed");
    assert_eq!(
        *androids
            .of(&user)
            .unwrap()
            .notification_actions
            .lock()
            .unwrap(),
        vec![open, dismiss]
    );
}

pub fn notification_action_needs_a_running_android(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut client = connect(&mut *connector);
    match client.act_on_notification(&NotificationAction::Open { key: "k".into() }) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::NotRunning),
        other => panic!("expected the Android not to be running, got {other:?}"),
    }
}

pub fn malformed_notification_action_is_refused(make: MakeLocal<'_>) {
    use dsa_protocol::host_api::types::{
        envelope::Body, request, response, ActOnNotification, Envelope, Request,
    };
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let _service = RunningService::start(listener, androids.clone());
    connect(&mut *connector).start().unwrap();
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let bad = [
        ActOnNotification {
            key: String::new(),
            action: 1,
            ..Default::default()
        },
        ActOnNotification {
            key: "k".repeat(crate::notifications::MAX_KEY_BYTES + 1),
            action: 1,
            ..Default::default()
        },
        ActOnNotification {
            key: "k".into(),
            action: 0,
            ..Default::default()
        },
        ActOnNotification {
            key: "k".into(),
            action: 77,
            ..Default::default()
        },
        // A reply past the limit, and a button past the most a notification has.
        ActOnNotification {
            key: "k".into(),
            action: 3,
            button: 0,
            button_title: "Reply".into(),
            reply_text: "x".repeat(crate::notifications::MAX_REPLY_CHARS + 1),
        },
        ActOnNotification {
            key: "k".into(),
            action: 3,
            button: crate::notifications::MAX_BUTTONS as u32,
            button_title: "Reply".into(),
            reply_text: String::new(),
        },
    ];
    for (id, act) in bad.into_iter().enumerate() {
        let request = Request {
            id: id as u64 + 1,
            body: Some(request::Body::ActOnNotification(act)),
        };
        dsa_protocol::host_api::send(&mut *connection, Body::Request(request)).unwrap();
        let frame = connection.recv(Some(WAIT)).expect("an answer");
        match dsa_protocol::host_api::decode(&frame) {
            Ok(Envelope {
                body:
                    Some(Body::Response(dsa_protocol::host_api::types::Response {
                        body: Some(response::Body::Error(_)),
                        ..
                    })),
            }) => {}
            other => panic!("expected the action to be refused, got {other:?}"),
        }
    }
    assert!(androids
        .of(&user)
        .unwrap()
        .notification_actions
        .lock()
        .unwrap()
        .is_empty());
    // The service is still there.
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Active
    );
}

pub fn notification_watcher_that_sends_is_disconnected(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let _service = RunningService::start(listener, Arc::new(PlainGuests::default()));
    let mut connection = connector.connect(WAIT).unwrap();
    client_connect(&mut *connection, &local_hello(Role::Client, "client"), WAIT).unwrap();
    let watch = dsa_protocol::host_api::types::Request {
        id: 1,
        body: Some(
            dsa_protocol::host_api::types::request::Body::WatchNotifications(
                dsa_protocol::host_api::types::WatchNotifications {},
            ),
        ),
    };
    dsa_protocol::host_api::send(
        &mut *connection,
        dsa_protocol::host_api::types::envelope::Body::Request(watch.clone()),
    )
    .unwrap();
    connection
        .recv(Some(WAIT))
        .expect("the answer to the watch");
    // A frame that cannot be read is dropped, and the connection goes on.
    connection.send(&[0xff, 0xff, 0xff]).unwrap();
    dsa_protocol::host_api::send(
        &mut *connection,
        dsa_protocol::host_api::types::envelope::Body::Request(watch),
    )
    .unwrap();
    assert!(
        connection.recv(Some(WAIT)).is_err(),
        "the service closes a notification watcher that sends a request"
    );
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Stopped
    );
}

pub(crate) fn facts() -> ServiceFacts {
    ServiceFacts {
        version: "0.0.9".into(),
        log_dir: Some("C:\\ProgramData\\DSA\\logs".into()),
        program_updates_available: true,
        update_channel_available: true,
        image_updates_available: false,
        guest_version: Some("16.0.0-15581820-7".into()),
    }
}

pub fn android_version_follows_the_image(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let next = Arc::new(Mutex::new(Some("16.0.0-15581820-7".to_string())));
    let source = Arc::clone(&next);
    let service = HostApiService::new(Arc::new(PlainGuests::default()), "test service")
        .with_settings(Arc::new(MemorySettings::default()), facts())
        .with_guest_version(Arc::new(move || source.lock().unwrap().clone()));
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    assert_eq!(
        client
            .settings(&NoGuestSettings)
            .unwrap()
            .facts
            .guest_version
            .as_deref(),
        Some("16.0.0-15581820-7")
    );
    // An image update moves the next start to another image while the service runs.
    *next.lock().unwrap() = Some("17.0.0-16373615-7".into());
    assert_eq!(
        client
            .settings(&NoGuestSettings)
            .unwrap()
            .facts
            .guest_version
            .as_deref(),
        Some("17.0.0-16373615-7")
    );
    *next.lock().unwrap() = None;
    assert_eq!(
        client
            .settings(&NoGuestSettings)
            .unwrap()
            .facts
            .guest_version,
        None
    );
}

pub fn settings_round_trip(make: MakeLocal<'_>) {
    let (listener, mut connector, user) = make();
    let store = Arc::new(MemorySettings::default());
    let androids = Arc::new(PlainGuests::default());
    let service =
        HostApiService::new(androids.clone(), "test service").with_settings(store.clone(), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    let report = client.settings(&NoGuestSettings).expect("the settings");
    assert_eq!(report.settings, Settings::default());
    assert!(!report.settings.freeze, "freeze is off by default");
    assert_eq!(report.facts, facts());

    // The caller's own settings: any user may change them.
    let changed = client
        .set_settings(
            &Settings {
                render_gpu: "Discrete".into(),
                freeze: true,
                ..Settings::default()
            },
            &NoGuestSettings,
        )
        .expect("changing the settings");
    assert_eq!(changed.settings.render_gpu, "discrete");
    assert!(changed.settings.freeze);
    // The caller's Android follows the freeze setting at once.
    assert_eq!(
        *androids.of(&user).unwrap().freeze_when_idle.lock().unwrap(),
        vec![true]
    );
    assert_eq!(
        changed.facts.version, "0.0.9",
        "a client cannot change the facts"
    );
    assert_eq!(store.get(&user).unwrap().render_gpu, "discrete");
    assert!(store.machine().program_updates);
    assert_eq!(
        client.settings(&NoGuestSettings).unwrap().settings,
        changed.settings
    );
}

pub fn invalid_setting_is_refused(make: MakeLocal<'_>) {
    let (listener, mut connector, _) = make();
    let service = HostApiService::new(Arc::new(PlainGuests::default()), "test service")
        .with_settings(Arc::new(MemorySettings::default()), facts());
    let _service = RunningService::start_service(listener, service);
    let mut client = connect(&mut *connector);
    match client.set_settings(
        &Settings {
            render_gpu: "  ".into(),
            ..Settings::default()
        },
        &NoGuestSettings,
    ) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::InvalidSetting);
            assert!(detail.contains("render GPU"), "{detail}");
        }
        other => panic!("expected the service to refuse, got {other:?}"),
    }
    assert_eq!(
        client.settings(&NoGuestSettings).unwrap().settings,
        Settings::default()
    );
}

/// The clock widget of the widget checks.
pub fn sample_widget_provider() -> WidgetProvider {
    WidgetProvider {
        provider: "com.example.clock/.ClockWidget".into(),
        package_name: "com.example.clock".into(),
        label: "Clock".into(),
        preview_png: vec![0x89, b'P', b'N', b'G'],
        min_width_dp: 110,
        min_height_dp: 40,
        default_width_dp: 180,
        default_height_dp: 110,
        max_width_dp: 0,
        max_height_dp: 0,
        resize_mode: 3,
        needs_configuration: false,
        app_label: "Clock App".into(),
        reconfigurable: false,
    }
}

/// A widget whose app lets the user set it up again from its menu.
pub fn sample_reconfigurable_widget_provider() -> WidgetProvider {
    WidgetProvider {
        provider: "com.example.weather/.WeatherWidget".into(),
        package_name: "com.example.weather".into(),
        label: "Weather".into(),
        needs_configuration: true,
        reconfigurable: true,
        ..sample_widget_provider()
    }
}

/// Opening a placed widget's settings again reaches its Android for that widget and answers
/// with the widget once the user finishes; a setup the user leaves and a widget that cannot be
/// set up again are refused with the reason, and the widget stays placed.
pub fn widget_reconfigure_round_trip(make: MakeLocal<'_>) {
    let (_service, androids, _connector, user, mut client) = widget_android(make);
    let android = androids.of(&user).unwrap();
    android
        .widget_offer
        .lock()
        .unwrap()
        .push(sample_reconfigurable_widget_provider());
    let weather = client
        .add_widget("com.example.weather/.WeatherWidget", WAIT)
        .unwrap();
    assert!(weather.provider.reconfigurable);
    let again = client.reconfigure_widget(weather.widget_id, WAIT).unwrap();
    assert_eq!(again, weather, "the widget stays where it was");
    assert_eq!(
        *android.widget_reconfigures.lock().unwrap(),
        vec![weather.widget_id]
    );
    // The user leaves the setup: the caller hears why, and the widget stays.
    *android.widget_reconfigure_answer.lock().unwrap() =
        Some("the user canceled the widget's settings".into());
    match client.reconfigure_widget(weather.widget_id, WAIT) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::WidgetRefused);
            assert!(detail.contains("canceled"), "{detail}");
        }
        other => panic!("expected the setup to be left, got {other:?}"),
    }
    let (placed, _) = client.widgets().unwrap();
    assert!(placed.iter().any(|w| w.widget_id == weather.widget_id));
    // A widget whose app offers no settings is never asked of Android.
    let clock = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    match client.reconfigure_widget(clock.widget_id, WAIT) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::WidgetRefused),
        other => panic!("expected the clock to have no settings, got {other:?}"),
    }
    match client.reconfigure_widget(9999, WAIT) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::UnknownRequest),
        other => panic!("expected an unknown widget, got {other:?}"),
    }
    assert_eq!(android.widget_reconfigures.lock().unwrap().len(), 2);
}

/// A started Android that offers the clock widget, and a client of it.
fn widget_android(
    make: MakeLocal<'_>,
) -> (
    RunningService,
    Arc<PlainGuests>,
    Box<dyn Connector>,
    String,
    HostApiClient,
) {
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let service = RunningService::start(listener, androids.clone());
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    androids
        .of(&user)
        .unwrap()
        .widget_offer
        .lock()
        .unwrap()
        .push(sample_widget_provider());
    (service, androids, connector, user, client)
}

pub fn widget_gallery_lists_the_offer(make: MakeLocal<'_>) {
    let (_service, _androids, _connector, _user, mut client) = widget_android(make);
    assert_eq!(
        client.widget_providers().unwrap(),
        vec![sample_widget_provider()]
    );
    client.stop().unwrap();
    match client.widget_providers() {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::NotRunning),
        other => panic!("expected the Android not to be running, got {other:?}"),
    }
}

/// A gallery grouped by app reads the widgets without their previews and each app's icon
/// once, then asks for the previews of the widgets it shows: the caller's Android draws them,
/// and they come back in the order asked, each saying where it came from.
pub fn widget_gallery_by_app_asks_for_previews(make: MakeLocal<'_>) {
    let (_service, androids, _connector, user, mut client) = widget_android(make);
    let android = androids.of(&user).unwrap();
    let battery = WidgetProvider {
        provider: "com.appslab.widgets/.Battery".into(),
        package_name: "com.appslab.widgets".into(),
        label: "Battery".into(),
        app_label: "Material You Widgets".into(),
        ..sample_widget_provider()
    };
    android.widget_offer.lock().unwrap().push(battery.clone());
    *android.widget_previews.lock().unwrap() = vec![
        WidgetPreview {
            provider: battery.provider.clone(),
            png: b"\x89PNGlayout".to_vec(),
            source: PreviewSource::Layout,
        },
        WidgetPreview {
            provider: "com.example.clock/.ClockWidget".into(),
            png: b"\x89PNGimage".to_vec(),
            source: PreviewSource::Image,
        },
    ];
    let gallery = client.widget_gallery().unwrap();
    assert_eq!(gallery.providers.len(), 2);
    assert!(gallery.providers.iter().all(|p| p.preview_png.is_empty()));
    let packages: Vec<&str> = gallery
        .app_icons
        .iter()
        .map(|icon| icon.package_name.as_str())
        .collect();
    assert_eq!(packages, ["com.example.clock", "com.appslab.widgets"]);
    let apps = crate::widgets::group_by_app(&gallery.providers, &gallery.app_icons);
    assert_eq!(apps.len(), 2);
    assert!(apps.iter().all(|app| !app.icon_png.is_empty()));
    // The previews of the widgets shown, in the order asked.
    let asked = vec![
        battery.provider.clone(),
        "com.example.clock/.ClockWidget".to_string(),
    ];
    let previews = client.widget_previews(&asked).unwrap();
    let got: Vec<(&str, PreviewSource)> = previews
        .iter()
        .map(|p| (p.provider.as_str(), p.source))
        .collect();
    assert_eq!(
        got,
        [
            ("com.appslab.widgets/.Battery", PreviewSource::Layout),
            ("com.example.clock/.ClockWidget", PreviewSource::Image),
        ]
    );
    assert_eq!(previews[0].png, b"\x89PNGlayout");
    assert_eq!(
        *android.widget_preview_requests.lock().unwrap(),
        vec![asked]
    );
    // More than a request may hold, or a name that is no widget, is refused before Android.
    let many: Vec<String> = (0..=crate::widgets::MAX_PREVIEWS_ASKED)
        .map(|i| format!("com.example.clock/.W{i}"))
        .collect();
    match client.widget_previews(&many) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::UnknownRequest),
        other => panic!("expected too many previews to be refused, got {other:?}"),
    }
    match client.widget_previews(&["clock".to_string()]) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::UnknownRequest),
        other => panic!("expected a bad name to be refused, got {other:?}"),
    }
    assert_eq!(android.widget_preview_requests.lock().unwrap().len(), 1);
    // The plain list still carries each widget's preview, as before.
    assert_eq!(
        client.widget_providers().unwrap()[0].preview_png,
        sample_widget_provider().preview_png
    );
    client.stop().unwrap();
    match client.widget_previews(&["com.example.clock/.ClockWidget".to_string()]) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::NotRunning),
        other => panic!("expected the Android not to be running, got {other:?}"),
    }
}

pub fn added_widget_is_placed_and_kept(make: MakeLocal<'_>) {
    let (_service, _androids, _connector, _user, mut client) = widget_android(make);
    let widget = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    assert_eq!(widget.provider, sample_widget_provider());
    assert_eq!(
        widget.placement,
        Placement {
            x: 64,
            y: 64,
            width_dp: 180,
            height_dp: 110,
            resized: false,
            stack: None,
        }
    );
    let second = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    assert_ne!(
        second.placement, widget.placement,
        "a new widget hides none"
    );
    let (placed, remembered) = client.widgets().unwrap();
    assert_eq!(placed, vec![widget, second]);
    assert_eq!(remembered, 2);
    match client.add_widget("com.example.other/.Nothing", WAIT) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::WidgetRefused, "{detail}")
        }
        other => panic!("expected the widget to be refused, got {other:?}"),
    }
}

pub fn widget_watcher_receives_changes(make: MakeLocal<'_>) {
    let (_service, androids, mut connector, user, mut client) = widget_android(make);
    let first = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    let mut watch = connect(&mut *connector).watch_widgets().unwrap();
    assert_eq!(watch.current(), std::slice::from_ref(&first));
    assert_eq!(watch.remembered(), 1);
    let android = androids.of(&user).unwrap();
    let frame = WidgetFrame {
        widget_id: first.widget_id,
        width: 2,
        height: 1,
        png: vec![0x89, b'P', b'N', b'G'],
    };
    android.widget_event(WidgetEvent::Frame(frame.clone()));
    assert_eq!(watch.next(WAIT).unwrap(), Some(WidgetEvent::Frame(frame)));
    // Described again, as when Android starts: the same place.
    android.widget_event(WidgetEvent::Placed(Widget {
        placement: Placement::default(),
        ..first.clone()
    }));
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(WidgetEvent::Placed(first.clone()))
    );
    client.remove_widget(first.widget_id).unwrap();
    assert_eq!(
        watch.next(WAIT).unwrap(),
        Some(WidgetEvent::Removed {
            widget_id: first.widget_id
        })
    );
    assert_eq!(client.widgets().unwrap(), (Vec::new(), 0));
    match client.remove_widget(first.widget_id) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::UnknownRequest),
        other => panic!("expected an unknown widget, got {other:?}"),
    }
}

pub fn placed_widget_size_reaches_the_caller(make: MakeLocal<'_>) {
    let (_service, androids, _connector, user, mut client) = widget_android(make);
    let widget = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    let moved = Placement {
        x: -300,
        y: 20,
        width_dp: 240,
        height_dp: 147,
        resized: false,
        stack: None,
    };
    client
        .place_widget(widget.widget_id, moved, 360, 220, 240)
        .unwrap();
    let sizes = androids
        .of(&user)
        .unwrap()
        .widget_sizes
        .lock()
        .unwrap()
        .clone();
    assert_eq!(
        sizes,
        vec![(
            widget.widget_id,
            WidgetSize {
                width: 360,
                height: 220,
                density_dpi: 240,
                width_dp: 240,
                height_dp: 147
            }
        )]
    );
    assert_eq!(client.widgets().unwrap().0[0].placement, moved);
    // A size the widget does not allow is kept within its limits, and no side gets smaller
    // than a widget window can be: 40 of the host's device-independent pixels, 49 dp.
    client
        .place_widget(
            widget.widget_id,
            Placement {
                width_dp: 1,
                height_dp: 1,
                ..moved
            },
            0,
            0,
            0,
        )
        .unwrap();
    let kept = client.widgets().unwrap().0[0].placement;
    assert_eq!((kept.width_dp, kept.height_dp), (110, 49));
}

/// A widget stack through the local API: a widget added for a stack joins it at the stack's
/// place and size and is the one shown; one that cannot take that size is refused and goes
/// again; every watch hears the widgets whose placement a change moved; the widget shown moves
/// and resizes its stack, and Android draws each of the stack's widgets at its size; a widget
/// taken out stands on its own, and a stack of one is a plain widget again.
pub fn widget_stacks_round_trip(make: MakeLocal<'_>) {
    use crate::widget_stacks::{is_drawn, StackChange};
    let (_service, androids, mut connector, user, mut client) = widget_android(make);
    let android = androids.of(&user).unwrap();
    let clock = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    let mut watch = connect(&mut *connector).watch_widgets().unwrap();
    let second = client
        .add_widget_to_stack("com.example.clock/.ClockWidget", clock.widget_id, WAIT)
        .unwrap();
    let slot = second
        .placement
        .stack
        .expect("the new widget joins a stack");
    assert!(slot.shown);
    assert_eq!((second.placement.x, second.placement.y), (64, 64));
    assert_eq!(
        (second.placement.width_dp, second.placement.height_dp),
        (180, 110)
    );
    // The watch hears the widget the stack hid, placed anew in the stack.
    let deadline = Instant::now() + WAIT;
    let mut hidden = None;
    while hidden.is_none() && Instant::now() < deadline {
        if let Some(WidgetEvent::Placed(widget)) = watch.next(WAIT).unwrap() {
            if widget.widget_id == clock.widget_id && widget.placement.stack.is_some() {
                hidden = Some(widget);
            }
        }
    }
    let hidden = hidden.expect("the watch hears the clock join the stack");
    assert!(!is_drawn(&hidden.placement));
    assert_eq!(hidden.placement.stack.unwrap().id, slot.id);
    // A widget that cannot be 180 by 110 dp is refused, and is not left placed.
    android.widget_offer.lock().unwrap().push(WidgetProvider {
        provider: "com.example.note/.Note".into(),
        package_name: "com.example.note".into(),
        min_width_dp: 100,
        min_height_dp: 100,
        default_width_dp: 100,
        default_height_dp: 100,
        resize_mode: 0,
        ..WidgetProvider::default()
    });
    match client.add_widget_to_stack("com.example.note/.Note", clock.widget_id, WAIT) {
        Err(ClientError::Service { code, detail }) => {
            assert_eq!(code, ErrorCode::WidgetRefused, "{detail}");
            assert!(detail.contains("180 by 110 dp"), "{detail}");
        }
        other => panic!("expected the widget to be refused, got {other:?}"),
    }
    assert_eq!(client.widgets().unwrap().0.len(), 2);
    // Switching back to the clock.
    client
        .arrange_widget_stack(clock.widget_id, StackChange::Show)
        .unwrap();
    let placed = client.widgets().unwrap().0;
    let of = |id: i32| placed.iter().find(|w| w.widget_id == id).unwrap().placement;
    assert!(is_drawn(&of(clock.widget_id)) && !is_drawn(&of(second.widget_id)));
    // The widget shown moves and resizes the stack; Android draws both at the new size.
    android.widget_sizes.lock().unwrap().clear();
    let moved = Placement {
        x: 300,
        y: 200,
        width_dp: 240,
        height_dp: 147,
        ..of(clock.widget_id)
    };
    client
        .place_widget(clock.widget_id, moved, 360, 220, 240)
        .unwrap();
    let resized: Vec<i32> = android
        .widget_sizes
        .lock()
        .unwrap()
        .iter()
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(resized, vec![clock.widget_id, second.widget_id]);
    let placed = client.widgets().unwrap().0;
    for widget in &placed {
        let p = widget.placement;
        assert_eq!((p.x, p.y, p.width_dp, p.height_dp), (300, 200, 240, 147));
    }
    // A hidden widget's window does not move the stack.
    client
        .place_widget(
            second.widget_id,
            Placement {
                x: 0,
                y: 0,
                ..moved
            },
            0,
            0,
            0,
        )
        .unwrap();
    assert_eq!(client.widgets().unwrap().0[1].placement.x, 300);
    // Taking one out of two leaves two plain widgets apart.
    client
        .arrange_widget_stack(second.widget_id, StackChange::TakeOut)
        .unwrap();
    let placed = client.widgets().unwrap().0;
    assert!(placed.iter().all(|w| w.placement.stack.is_none()));
    assert_ne!(
        (placed[0].placement.x, placed[0].placement.y),
        (placed[1].placement.x, placed[1].placement.y)
    );
    // A change that needs a stack is refused for a widget in none.
    match client.arrange_widget_stack(clock.widget_id, StackChange::Break) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::WidgetRefused),
        other => panic!("expected a refusal, got {other:?}"),
    }
    // Stacked again by a drop, then the stack is broken up.
    client
        .arrange_widget_stack(
            second.widget_id,
            StackChange::Join {
                onto: clock.widget_id,
            },
        )
        .unwrap();
    assert!(client
        .widgets()
        .unwrap()
        .0
        .iter()
        .all(|w| w.placement.stack.is_some()));
    client
        .arrange_widget_stack(clock.widget_id, StackChange::Break)
        .unwrap();
    assert!(client
        .widgets()
        .unwrap()
        .0
        .iter()
        .all(|w| w.placement.stack.is_none() && is_drawn(&w.placement)));
}

/// What another request does at the moment a placement in a widget stack is kept.
type ReadWhileStacking = Box<dyn FnOnce() + Send>;

/// Placements kept in memory that, the first time a write keeps a widget in a stack, let
/// another request run before the writing request goes on. That is the moment a client's
/// watch of the widgets, or any request that reads them, can come between the placements one
/// stack change keeps.
struct HoldsAtStacking {
    kept: crate::widgets::MemoryWidgetPlacements,
    meanwhile: Mutex<Option<ReadWhileStacking>>,
}

impl HoldsAtStacking {
    fn after_write(&self, stacked: bool) {
        if !stacked {
            return;
        }
        let meanwhile = self.meanwhile.lock().unwrap().take();
        if let Some(meanwhile) = meanwhile {
            meanwhile();
        }
    }
}

impl crate::widgets::WidgetPlacements for HoldsAtStacking {
    fn all(&self, user: &str) -> Result<std::collections::BTreeMap<i32, Placement>, String> {
        self.kept.all(user)
    }
    fn set(&self, user: &str, widget_id: i32, placement: Placement) -> Result<(), String> {
        self.kept.set(user, widget_id, placement)?;
        self.after_write(placement.stack.is_some());
        Ok(())
    }
    fn remove(&self, user: &str, widget_id: i32) -> Result<(), String> {
        self.kept.remove(user, widget_id)
    }
    fn set_new(
        &self,
        user: &str,
        widget_id: i32,
        placement: Placement,
    ) -> Result<Placement, String> {
        self.kept.set_new(user, widget_id, placement)
    }
    fn update(
        &self,
        user: &str,
        change: &mut dyn FnMut(
            &std::collections::BTreeMap<i32, Placement>,
        ) -> crate::widgets::PlacementChanges,
    ) -> Result<std::collections::BTreeMap<i32, Placement>, String> {
        let mut stacked = false;
        let kept = self.kept.update(user, &mut |all| {
            let changes = change(all);
            stacked = changes
                .values()
                .any(|placement| placement.is_some_and(|p| p.stack.is_some()));
            changes
        })?;
        self.after_write(stacked);
        Ok(kept)
    }
}

/// A widget added to a stack: a request that reads the widgets while the service keeps the
/// stack sees it whole, never one widget alone in it, so reading does not take the stack apart;
/// and the watch hears the widget the stack hid placed in the stack. It holds the service at
/// the point where the watch's own read raced the stack being kept, so it fails every run
/// rather than some.
pub fn widget_stack_is_read_whole(make: MakeLocal<'_>) {
    use crate::widget_stacks::is_drawn;
    let (listener, mut connector, user) = make();
    let androids = Arc::new(PlainGuests::default());
    let store = Arc::new(HoldsAtStacking {
        kept: crate::widgets::MemoryWidgetPlacements::default(),
        meanwhile: Mutex::new(None),
    });
    let _service = RunningService::start_service(
        listener,
        HostApiService::new(androids.clone(), "test service").with_widget_placements(store.clone()),
    );
    let mut client = connect(&mut *connector);
    client.start().unwrap();
    androids
        .of(&user)
        .unwrap()
        .widget_offer
        .lock()
        .unwrap()
        .push(sample_widget_provider());
    let clock = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    let mut watch = connect(&mut *connector).watch_widgets().unwrap();
    let seen = Arc::new(Mutex::new(None));
    let seen_by_reader = seen.clone();
    *store.meanwhile.lock().unwrap() = Some(Box::new(move || {
        let read = connect(&mut *connector).widgets().unwrap().0;
        *seen_by_reader.lock().unwrap() = Some(read);
    }));
    let second = client
        .add_widget_to_stack("com.example.clock/.ClockWidget", clock.widget_id, WAIT)
        .unwrap();
    let slot = second
        .placement
        .stack
        .expect("the new widget joins a stack");
    let stacks = |widgets: &[Widget]| -> Vec<(i32, Option<u32>)> {
        widgets
            .iter()
            .map(|w| (w.widget_id, w.placement.stack.map(|s| s.id)))
            .collect()
    };
    let whole = vec![
        (clock.widget_id, Some(slot.id)),
        (second.widget_id, Some(slot.id)),
    ];
    let read_meanwhile = seen
        .lock()
        .unwrap()
        .take()
        .expect("another request read the widgets while the stack was kept");
    assert_eq!(
        stacks(&read_meanwhile),
        whole,
        "a read while the stack is kept sees both widgets in it"
    );
    assert_eq!(
        stacks(&client.widgets().unwrap().0),
        whole,
        "the read did not take the stack apart"
    );
    // The watch hears every change in order: the first time it hears of the clock is when the
    // stack hid it.
    let heard = loop {
        match watch.next(WAIT).unwrap() {
            Some(WidgetEvent::Placed(widget)) if widget.widget_id == clock.widget_id => {
                break widget
            }
            Some(_) => {}
            None => panic!("the watch heard nothing of the clock"),
        }
    };
    assert_eq!(
        heard.placement.stack.map(|s| s.id),
        Some(slot.id),
        "the watch hears the clock join the stack"
    );
    assert!(!is_drawn(&heard.placement));
}

pub fn widget_pointer_reaches_the_caller(make: MakeLocal<'_>) {
    let (_service, androids, _connector, user, mut client) = widget_android(make);
    let widget = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    client
        .widget_pointer(widget.widget_id, types::PointerAction::Down, 0, 10.5, 20.25)
        .unwrap();
    client
        .widget_pointer(widget.widget_id, types::PointerAction::Up, 0, 10.5, 20.25)
        .unwrap();
    let given = androids
        .of(&user)
        .unwrap()
        .widget_pointers
        .lock()
        .unwrap()
        .clone();
    assert_eq!(given.len(), 2);
    assert_eq!(
        given[0].action,
        dsa_protocol::control::PointerAction::Down as i32
    );
    assert_eq!((given[1].x, given[1].y), (10.5, 20.25));
}

pub fn malformed_widget_requests_are_refused(make: MakeLocal<'_>) {
    let (_service, androids, mut connector, user, mut client) = widget_android(make);
    let widget = client
        .add_widget("com.example.clock/.ClockWidget", WAIT)
        .unwrap();
    let refused = |result: Result<(), ClientError>| match result {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::UnknownRequest),
        other => panic!("expected a refusal, got {other:?}"),
    };
    refused(client.widget_pointer(
        widget.widget_id,
        types::PointerAction::Down,
        0,
        f32::NAN,
        1.0,
    ));
    refused(client.widget_pointer(widget.widget_id, types::PointerAction::Down, 0, 1e9, 1.0));
    refused(client.widget_pointer(widget.widget_id, types::PointerAction::Scroll, 0, 1.0, 1.0));
    refused(client.widget_pointer(999, types::PointerAction::Down, 0, 1.0, 1.0));
    refused(client.place_widget(999, Placement::default(), 10, 10, 160));
    match client.add_widget("../../etc", WAIT) {
        Err(ClientError::Service { code, .. }) => assert_eq!(code, ErrorCode::UnknownRequest),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(androids
        .of(&user)
        .unwrap()
        .widget_pointers
        .lock()
        .unwrap()
        .is_empty());
    assert_eq!(
        connect(&mut *connector).status().unwrap().state,
        SessionState::Active
    );
}
