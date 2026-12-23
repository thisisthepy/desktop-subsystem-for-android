//! The window host's connection to the window manager: it attaches, opens the windows the
//! window manager asks for, shows the frames it tells of, and dials a new window manager when
//! the one it had is gone, while the windows keep their last frame.
//!
//! A subsystem fills a [`HostRun`]: its window manager's connector, what it attaches as, its
//! names, what serves the windows' input, and what makes the windows' setup.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsx_protocol::window_host::types::{envelope::Body, Attach, Frame, FramePresented};
use dsx_protocol::window_host::{decode, encode_body};
use dsx_transport::{Connector, FrameSender, TransportError};

use super::window::{self, Presenters, UiSetup};
use crate::compositor::log::{input_trace, input_trace_on, note, trace_forget, CompositorLogger};
use crate::compositor::present::SurfaceLink;
use crate::compositor::window_hosts::{
    connect_window_host, report_to_wire, to_host_from_wire, FromHost, ToHost,
};
use crate::compositor::window_reconnect::{
    reconnect_window_host, ClosedSender, GaveUp, KeptWindows, Outage, REATTACH_SETTLE,
};
use crate::compositor::window_tasks::WindowTasks;
use crate::input::InputEvent;
use crate::window_names::WindowNames;
use dsx_base::resize_trace::millis;

/// How long connecting and the handshake may take.
const CONNECT: Duration = Duration::from_secs(5);

/// How long a frame for a window that is being opened waits for the window to be there. The
/// window manager sends the frames a task drew before this window host connected (its splash
/// screen) right after the window, and the window opens on another thread.
const WINDOW_OPENING: Duration = Duration::from_secs(1);

/// What the windows' thread is given from the connection to the window manager, to make its
/// setup from.
pub struct UiLinks {
    /// Sends what a window reports to the window manager.
    pub report: window::Report,
    /// Where the windows' pointer and key input goes, to the input thread.
    pub input: std::sync::mpsc::Sender<InputEvent>,
    pub surfaces: Arc<SurfaceLink>,
    pub presenters: Presenters,
    /// The task each window shows.
    pub tasks: WindowTasks,
}

/// What a subsystem gives its window host to run.
pub struct HostRun {
    /// Dials the window manager.
    pub connector: Box<dyn Connector>,
    /// What the window host says when it attaches: its app, its process, and whether the user
    /// started it.
    pub attach: Attach,
    /// The build the window host names itself by to the window manager.
    pub build: &'static str,
    /// What the guest is called, in what the window host says while it has no window manager.
    pub guest: &'static str,
    /// The names its threads go by.
    pub names: &'static WindowNames,
    pub logger: Option<Arc<CompositorLogger>>,
    /// Serves the windows' input, on a thread of its own, until the sender is dropped.
    pub serve_input: Box<dyn FnOnce(std::sync::mpsc::Receiver<InputEvent>, WindowTasks) + Send>,
    /// Makes the windows' setup from the links to the window manager.
    pub ui: Box<dyn FnOnce(UiLinks) -> UiSetup>,
}

/// Runs a window host until the window manager closes the connection. An error says why it
/// could not start.
pub fn run_host(host: HostRun) -> Result<(), String> {
    let HostRun {
        mut connector,
        attach,
        build,
        guest,
        names,
        logger: log,
        serve_input,
        ui: make_ui,
    } = host;
    let mut connection = connector
        .connect(CONNECT)
        .map_err(|e| format!("could not reach the window manager: {e}"))?;
    let luid = connect_window_host(&mut *connection, build, attach.clone(), CONNECT)?;
    let sender: Arc<Mutex<Box<dyn FrameSender>>> =
        Arc::new(Mutex::new(connection.try_clone_sender().ok_or(
            "the connection to the window manager cannot be shared",
        )?));
    // The window manager's GPU is the only one this process draws with, through it.
    let _ = luid;
    let surfaces = SurfaceLink::new(Arc::clone(&sender));
    let report_sender = Arc::clone(&sender);
    // The windows the user asked to close while there was no window manager to tell: they are
    // told once there is one again.
    let unsent_closes: Arc<Mutex<Vec<i32>>> = Arc::default();
    let report_unsent = Arc::clone(&unsent_closes);
    let report: window::Report = Arc::new(move |report: FromHost| {
        let frame = encode_body(report_to_wire(&report));
        let sent = report_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(&frame);
        if let (Err(_), FromHost::Closed { task_id }) = (sent, &report) {
            report_unsent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(*task_id);
        }
    });
    // The task each window shows, which what the windows send Android itself goes to.
    let tasks = WindowTasks::new();
    let (input_tx, input_rx) = std::sync::mpsc::channel();
    let input_tasks = tasks.clone();
    let input = std::thread::Builder::new()
        .name(names.thread("app-window-input"))
        .spawn(move || serve_input(input_rx, input_tasks))
        .map_err(|e| format!("could not start the window input: {e}"))?;
    let presenters: Presenters = Arc::default();
    let ui = window::start(make_ui(UiLinks {
        report,
        input: input_tx,
        surfaces: Arc::clone(&surfaces),
        presenters: Arc::clone(&presenters),
        tasks: tasks.clone(),
    }))?;

    // Frames are shown on a thread of their own, which the renderer waits for: showing one
    // waits for the window manager's answer, which this thread reads.
    let (frames_tx, frames_rx) = std::sync::mpsc::channel::<(Frame, bool, u64)>();
    // Which window manager a frame came from: frames of one that is gone are neither shown nor
    // answered, since the new window manager numbers its frames from the start.
    let epoch = Arc::new(AtomicU64::new(0));
    let present_presenters = Arc::clone(&presenters);
    let present_sender = Arc::clone(&sender);
    let present_log = log.clone();
    let present_epoch = Arc::clone(&epoch);
    let presenting = std::thread::Builder::new()
        .name(names.thread("app-window-present"))
        .spawn(move || {
            crate::scheduling::raise_this_thread();
            show_frames(
                frames_rx,
                present_presenters,
                present_sender,
                present_epoch,
                present_log,
            )
        })
        .map_err(|e| format!("could not start the frames' thread: {e}"))?;
    // The windows asked for whose presenter may not be there yet.
    let mut opening: HashSet<i32> = HashSet::new();
    // The windows that are open, and which of them a new window manager still wants.
    let mut kept = KeptWindows::new();
    // What the window host says to a new window manager: the same app, never started by the
    // user.
    let reattach = Attach {
        launch: false,
        shortcut_id: String::new(),
        ..attach
    };
    // The time without a window manager, from the loss to a window manager that shows the
    // windows again.
    let mut outage: Option<Outage> = None;
    let mut reattached = false;
    'connected: loop {
        // One connection to a window manager, until it ends.
        loop {
            for task_id in kept.unwanted(Instant::now(), REATTACH_SETTLE) {
                note(
                    log.as_deref(),
                    &format!(
                        "the new window manager has no task {task_id} for its window; the \
                         window closes"
                    ),
                );
                let close = ToHost::Close { task_id };
                tasks.follow(&close);
                opening.remove(&task_id);
                trace_forget(task_id);
                if !ui.send(close) {
                    break 'connected;
                }
                if kept.is_empty() {
                    // The app has no window left, so its program ends, as when its last
                    // window closes.
                    break 'connected;
                }
            }
            // The connection is waited on with no time limit, but for the time a new window
            // manager is given to name the windows, when the windows it did not name close.
            let wait = kept
                .settles_at(REATTACH_SETTLE)
                .map(|at| at.saturating_duration_since(Instant::now()));
            let frame = match connection.recv(wait) {
                Ok(frame) => frame,
                Err(TransportError::Timeout) => continue,
                Err(TransportError::Closed) => {
                    // The window manager ends the connection when the app's last window
                    // closed, and when it stops or crashes.
                    note(
                        log.as_deref(),
                        &format!(
                            "the window manager closed the connection; {} window(s) open",
                            kept.tasks().len()
                        ),
                    );
                    break;
                }
                Err(error) => {
                    note(
                        log.as_deref(),
                        &format!("the connection to the window manager failed: {error}"),
                    );
                    break;
                }
            };
            let body = match decode(&frame) {
                Ok(envelope) => envelope.body,
                Err(error) => {
                    note(
                        log.as_deref(),
                        &format!("dropped a message from the window manager: {error}"),
                    );
                    continue;
                }
            };
            let Some(body) = body else {
                continue;
            };
            if let Some(command) = to_host_from_wire(&body) {
                // Before the windows act on it, so what they send next goes where it now
                // belongs.
                tasks.follow(&command);
                match &command {
                    ToHost::Close { task_id } => {
                        opening.remove(task_id);
                        kept.closed(*task_id);
                        trace_forget(*task_id);
                    }
                    ToHost::Show { task_id, .. } => {
                        opening.insert(*task_id);
                        kept.shown(*task_id);
                        // A window manager that shows the windows again has taken them over.
                        outage = None;
                    }
                    _ => {}
                }
                if !ui.send(command) {
                    note(
                        log.as_deref(),
                        "the windows' thread has ended, so the program ends with its windows",
                    );
                    break 'connected;
                }
                continue;
            }
            match body {
                Body::SurfaceAnswer(answer) => surfaces.answered(answer),
                Body::Frame(frame) => {
                    let opening = opening.remove(&frame.task_id);
                    let from = epoch.load(Ordering::SeqCst);
                    if frames_tx.send((frame, opening, from)).is_err() {
                        break 'connected;
                    }
                }
                _ => {}
            }
        }
        // The connection ended. With no window open there is nothing to keep, and the program
        // ends, as when the app's last window closes.
        if kept.is_empty() {
            break;
        }
        // The window manager is gone with windows open: they keep their last frame and their
        // taskbar entries, and this process dials the next window manager.
        let now = Instant::now();
        let mut lost = outage.take().unwrap_or_else(|| Outage::new(now, guest));
        if reattached && !kept.any_named() {
            // Taken on and turned away, so it does not know the app's tasks (yet).
            lost.refused(now);
        }
        // Nothing waits on the window manager that went; anything sent to it fails at once.
        surfaces.close();
        *sender.lock().unwrap_or_else(|e| e.into_inner()) = Box::new(ClosedSender);
        epoch.fetch_add(1, Ordering::SeqCst);
        note(
            log.as_deref(),
            &format!(
                "no window manager: {} window(s) stay open showing their last frame, and this \
                 program dials a new one",
                kept.tasks().len()
            ),
        );
        let redialled = reconnect_window_host(
            &mut *connector,
            build,
            &reattach,
            &lost,
            &|| false,
            &std::thread::sleep,
        );
        let (next, _luid) = match redialled {
            Ok(next) => next,
            Err(GaveUp::TimedOut(why)) => {
                note(log.as_deref(), &format!("{why}; the windows close"));
                break;
            }
            Err(GaveUp::Stopped) => break,
        };
        let Some(next_sender) = next.try_clone_sender() else {
            note(
                log.as_deref(),
                "the new window manager's connection cannot be shared; the windows close",
            );
            break;
        };
        connection = next;
        *sender.lock().unwrap_or_else(|e| e.into_inner()) = next_sender;
        surfaces.reopen();
        outage = Some(lost);
        reattached = true;
        opening.clear();
        kept.reattached(Instant::now());
        for presenter in presenters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            presenter.window_manager_replaced();
        }
        // What the user closed meanwhile is told to the window manager that can end the task.
        let closed: Vec<i32> =
            std::mem::take(&mut *unsent_closes.lock().unwrap_or_else(|e| e.into_inner()));
        for task_id in closed.into_iter().filter(|id| kept.tasks().contains(id)) {
            let told = encode_body(report_to_wire(&FromHost::Closed { task_id }));
            let _ = sender.lock().unwrap_or_else(|e| e.into_inner()).send(&told);
        }
        note(
            log.as_deref(),
            "a new window manager took this program on; it names the windows that stay",
        );
    }
    // Nothing waits on the window manager any more.
    surfaces.close();
    drop(frames_tx);
    // A frame still waiting for its window's presenter waits no more.
    presenters.stop();
    let _ = presenting.join();
    // The windows close first; the pointer input ends with them.
    ui.stop();
    let _ = input.join();
    Ok(())
}

/// Shows each frame `frames` brings in its window, and tells the window manager once it has
/// been copied out, until the connection ends.
fn show_frames(
    frames: std::sync::mpsc::Receiver<(Frame, bool, u64)>,
    presenters: Presenters,
    sender: Arc<Mutex<Box<dyn FrameSender>>>,
    epoch: Arc<AtomicU64>,
    log: Option<Arc<CompositorLogger>>,
) {
    for (frame, opening, from) in frames {
        // A frame of a window manager that is gone: its texture is gone with it, and the new
        // window manager sends the window's next frame itself.
        if epoch.load(Ordering::SeqCst) != from {
            continue;
        }
        let presenter = if opening {
            presenters.wait_for(frame.task_id, WINDOW_OPENING)
        } else {
            presenters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&frame.task_id)
                .cloned()
        };
        if let Some(presenter) = presenter {
            let started = std::time::Instant::now();
            // A failure (a GPU reset among them) is logged and the window stays.
            let damage = frame.has_damage.then_some([
                frame.damage_left,
                frame.damage_top,
                frame.damage_right,
                frame.damage_bottom,
            ]);
            if let Err(why) =
                presenter.present_damaged(frame.texture_id, (frame.width, frame.height), damage)
            {
                note(log.as_deref(), &why);
            }
            if input_trace_on() {
                input_trace(
                    "app.present",
                    frame.task_id,
                    &format!(
                        "sequence={} took={}",
                        frame.sequence,
                        millis(started.elapsed())
                    ),
                );
            }
        }
        if epoch.load(Ordering::SeqCst) != from {
            continue;
        }
        // Answered even when nothing was shown, so the renderer never waits on it.
        let presented = encode_body(Body::FramePresented(FramePresented {
            task_id: frame.task_id,
            sequence: frame.sequence,
        }));
        let sent = sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(&presented);
        // A connection that ended is the connection thread's to handle: it dials a new window
        // manager, and the frames that come after are answered to that one.
        if let Err(why) = sent {
            note(
                log.as_deref(),
                &format!("could not tell the window manager a frame was shown: {why}"),
            );
        }
    }
}
