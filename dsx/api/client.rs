//! The client end of the local API: the connection to the service, the call machinery, its
//! errors, and the requests and watches whose words every subsystem shares.
//!
//! A [`Client`] connects through a [`Connector`], completes the handshake, and sends one
//! request at a time, each awaited for at most its timeout. A request that watches something
//! takes the connection over: the client is used up, and the stream it returns reads what the
//! service sends from then on.
//!
//! The requests only one kind of guest has stay with that guest's subsystem, which builds on
//! this client: it sends them through [`Client::exchange`] and [`Client::done`], and a watch
//! of its own takes the connection with [`Client::into_connection`].
//!
//! The client names no guest and no subsystem. The words of its errors say whose service
//! answered through the [`Subsystem`] the client is made for.

use std::convert::Infallible;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use dsx_base::identity::Identity;
use dsx_hal::app_audio::VolumeChange;
use dsx_hal::geocode::{self, GeocodeOutcome, GeocodeQuery};
use dsx_hal::graphics_state::GraphicsState;
use dsx_hal::location::{LocationEvent, Wanted};
use dsx_hal::print::{
    self, Duplex, PageRange, PrintDocument, PrintEvent, PrintLayout, PrintOutcome, PrintPdf,
    PrintRequest,
};
use dsx_protocol::control;
use dsx_protocol::host_api::types::{
    self, envelope::Body, request, response, Envelope, ErrorCode, Request, Role,
};
use dsx_protocol::host_api::{client_connect, decode, encode, local_hello, send, HandshakeError};
use dsx_transport::{Closer, Connection, Connector, FrameSender, TransportError};

/// The subsystem a client or a service is made for: the names the words of its errors use, the
/// numbers its guest's windows work with, and what it knows of its guest's apps.
pub trait Subsystem: std::fmt::Debug + Clone + PartialEq + Eq + Send + Sync + 'static {
    /// The subsystem's names: an error says "the <short> service".
    const IDENTITY: Identity;
    /// The numbers the guest gives the window layer, such as its density.
    const DISPLAY_MODEL: dsx_window::compositor::display_model::DisplayModel;
    /// Everything else the guest gives the window layer, such as its apps' window settings.
    const GUEST_MODEL: dsx_window::guest_model::GuestModel;
    /// One of the guest's apps, as the subsystem knows it.
    type App: crate::tasks::GuestApp;
}

/// The answer to a request to update the subsystem itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramUpdate {
    /// The version setup is installing; `None` when there is nothing newer.
    pub installing: Option<String>,
    /// What happens next, in words for the user.
    pub detail: String,
}

/// The time a stream's `next` waits that has no limit: it returns only with what comes, when
/// the stream ends, or when its closer is used.
pub const UNTIL_CLOSED: Duration = Duration::MAX;

/// The time limit a client's read passes to the transport: none for [`UNTIL_CLOSED`].
pub fn wait_limit(timeout: Duration) -> Option<Duration> {
    (timeout != UNTIL_CLOSED).then_some(timeout)
}

/// Why a local API call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError<S> {
    /// Connecting or the handshake failed; the detail says why.
    Connect(HandshakeError),
    /// The connection broke or timed out.
    Transport(TransportError),
    /// The service answered with an error.
    Service { code: ErrorCode, detail: String },
    /// The service's answer did not make sense.
    Malformed(String),
    /// Never made: it only carries the subsystem whose name the error's words use.
    #[doc(hidden)]
    Unnamed(Infallible, PhantomData<fn() -> S>),
}

impl<S: Subsystem> std::fmt::Display for ClientError<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Connect(error) => write!(f, "{error}"),
            ClientError::Transport(error) => {
                write!(f, "the {} service: {error}", S::IDENTITY.short)
            }
            ClientError::Service { detail, .. } => {
                write!(f, "the {} service: {detail}", S::IDENTITY.short)
            }
            ClientError::Malformed(why) => {
                write!(f, "the {} service answered oddly: {why}", S::IDENTITY.short)
            }
            ClientError::Unnamed(never, _) => match *never {},
        }
    }
}

impl<S: Subsystem + fmt::Debug> std::error::Error for ClientError<S> {}

impl<S> ClientError<S> {
    /// Whether the service refused to move to an older guest major because that erases
    /// user data the request did not agree to lose.
    pub fn data_would_be_lost(&self) -> bool {
        matches!(
            self,
            ClientError::Service {
                code: ErrorCode::DataWouldBeLost,
                ..
            }
        )
    }

    /// Whether the service answered that the guest is not running.
    pub fn is_not_running(&self) -> bool {
        matches!(
            self,
            ClientError::Service {
                code: ErrorCode::NotRunning,
                ..
            }
        )
    }
}

/// Tells the service that the caller has just started listening on its guest's device port
/// `port` (sound, video decoding, sensors, cameras), so a guest HAL that found no host there
/// connects now. Every host's window manager or device lender calls this right after it binds
/// a device port, for each VM it binds one for. `api` reaches the service and `build` names
/// the caller. An error says why the service could not be told; the port serves all the same.
pub fn report_device_port<S: Subsystem>(
    api: &mut dyn Connector,
    build: &str,
    port: u32,
) -> Result<(), String> {
    Client::<S>::connect(api, build, Duration::from_secs(5))
        .and_then(|mut client| client.report_device_port(port))
        .map_err(|e| format!("the service was not told of device port {port}: {e}"))
}

/// A piece of the caller's graphics memory window, as the service answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsPiece {
    pub offset: u64,
    pub length: u64,
    pub section_name: String,
}

impl GraphicsPiece {
    fn from_wire(piece: &types::GraphicsMemoryPiece) -> GraphicsPiece {
        GraphicsPiece {
            offset: piece.offset,
            length: piece.length,
            section_name: piece.section_name.clone(),
        }
    }
}

/// The caller's graphics memory window, as the service answers ListGraphicsMemory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphicsMemoryList {
    /// The window's size in bytes; 0 while the guest runs without one.
    pub window: u64,
    /// The cap the user's settings set, in bytes; 0 for none but the host's memory. Also there
    /// while the guest runs without the window when its graphics memory goes through fixed
    /// regions instead, whose cap the renderer keeps to itself.
    pub cap: u64,
    /// Every piece backed now.
    pub pieces: Vec<GraphicsPiece>,
    /// The units of the grants table backed now past the first, in order: each piece's offset
    /// is its unit.
    pub table_units: Vec<GraphicsPiece>,
    /// Why the guest runs without the window, when something refused it this boot: the guest
    /// started without it, and host-visible memory goes through shared memory of a fixed size,
    /// or, without that too, is copied through the graphics stream.
    pub unavailable: Option<String>,
}

/// A GraphicsMemoryGrowth as the client reads it.
fn growth_from_wire(growth: types::GraphicsMemoryGrowth) -> Result<GraphicsPiece, GraphicsRefusal> {
    match growth.piece {
        Some(piece) if growth.refused == 0 => Ok(GraphicsPiece::from_wire(&piece)),
        _ => Err(GraphicsRefusal {
            commit_refused: growth.refused == types::GraphicsMemoryRefusal::CommitRefused as i32,
            cap_reached: growth.refused == types::GraphicsMemoryRefusal::CapReached as i32,
            detail: growth.detail,
        }),
    }
}

/// Why the service did not back a piece of graphics memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsRefusal {
    /// The host would not commit the memory.
    pub commit_refused: bool,
    /// The cap the user's settings set is reached.
    pub cap_reached: bool,
    pub detail: String,
}

/// What a call that uses a client up (a watch) takes: the client itself, or a subsystem's own
/// client built on it.
pub trait IntoClient {
    /// The subsystem the client is made for.
    type Subsystem: Subsystem;

    fn into_client(self) -> Client<Self::Subsystem>;
}

impl<S: Subsystem> IntoClient for Client<S> {
    type Subsystem = S;

    fn into_client(self) -> Client<S> {
        self
    }
}

/// The client end of the local API.
pub struct Client<S> {
    connection: Box<dyn Connection>,
    next_id: u64,
    timeout: Duration,
    names: PhantomData<fn() -> S>,
}

impl<S> Client<S> {
    /// Connects through `connector` and completes the handshake, waiting at most `timeout`
    /// for each step.
    pub fn connect(
        connector: &mut dyn Connector,
        build: &str,
        timeout: Duration,
    ) -> Result<Client<S>, ClientError<S>> {
        let mut connection = connector
            .connect(timeout)
            .map_err(|error| ClientError::Connect(HandshakeError::Transport(error)))?;
        client_connect(&mut *connection, &local_hello(Role::Client, build), timeout)
            .map_err(ClientError::Connect)?;
        Ok(Client {
            connection,
            next_id: 1,
            timeout,
            names: PhantomData,
        })
    }

    /// Says whether any task window of the caller's guest is shown.
    pub fn set_windows_shown(&mut self, shown: bool) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetWindowsShown(types::SetWindowsShown {
            shown,
        }))
    }

    /// Says which tasks of the caller's guest have their window shown: open and not
    /// minimized.
    pub fn set_tasks_shown(&mut self, task_ids: &[i32]) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetTasksShown(types::SetTasksShown {
            task_ids: task_ids.to_vec(),
        }))
    }

    /// Says where the host's screen is in its refresh under the window that leads: it last
    /// refreshed `since_vblank` ago, every `period` (`None`: not known). The caller's guest
    /// ticks its vsync with it.
    pub fn set_display_vsync(
        &mut self,
        since_vblank: std::time::Duration,
        period: Option<std::time::Duration>,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetDisplayVsync(types::SetDisplayVsync {
            since_vblank_ns: i64::try_from(since_vblank.as_nanos()).unwrap_or(i64::MAX),
            period_ns: period.map_or(0, |p| i64::try_from(p.as_nanos()).unwrap_or(0)),
        }))
    }

    /// Tells the service that the caller has just started listening on its guest's device
    /// port `port`, so the guest's HAL for it, if it found no host there, connects now.
    pub fn report_device_port(&mut self, port: u32) -> Result<(), ClientError<S>> {
        self.done(request::Body::ReportDevicePort(types::ReportDevicePort {
            port,
        }))
    }

    /// Asks the service to back `length` bytes at `offset` of the caller's graphics memory
    /// window. The piece, or why it was refused.
    pub fn grow_graphics_memory(
        &mut self,
        offset: u64,
        length: u64,
    ) -> Result<Result<GraphicsPiece, GraphicsRefusal>, ClientError<S>> {
        let timeout = self.timeout;
        match self.exchange(
            request::Body::GrowGraphicsMemory(types::GrowGraphicsMemory { offset, length }),
            timeout,
        )? {
            response::Body::GraphicsMemoryGrowth(growth) => Ok(growth_from_wire(growth)),
            _ => Err(ClientError::Malformed(
                "expected graphics memory pieces".into(),
            )),
        }
    }

    /// Asks the service to back the unit `unit` of the caller's grants table. The unit (its
    /// offset is the unit), or why it was refused.
    pub fn grow_graphics_table(
        &mut self,
        unit: u64,
    ) -> Result<Result<GraphicsPiece, GraphicsRefusal>, ClientError<S>> {
        let timeout = self.timeout;
        match self.exchange(
            request::Body::GrowGraphicsTable(types::GrowGraphicsTable { unit }),
            timeout,
        )? {
            response::Body::GraphicsMemoryGrowth(growth) => Ok(growth_from_wire(growth)),
            _ => Err(ClientError::Malformed(
                "expected a unit of the graphics grants table".into(),
            )),
        }
    }

    /// Tells the service no entry of the unit `unit` of the grants table is in use, and it
    /// drops it.
    pub fn shrink_graphics_table(&mut self, unit: u64) -> Result<(), ClientError<S>> {
        self.done(request::Body::ShrinkGraphicsTable(
            types::ShrinkGraphicsTable { unit },
        ))
    }

    /// Tells the service the guest let go of the piece at `offset`, which it then drops.
    pub fn shrink_graphics_memory(&mut self, offset: u64) -> Result<(), ClientError<S>> {
        self.done(request::Body::ShrinkGraphicsMemory(
            types::ShrinkGraphicsMemory { offset },
        ))
    }

    /// The caller's graphics memory window: its size, its cap (0 for none), every piece backed
    /// now, and why there is none when something refused it this boot. The cap is there also
    /// when the memory goes through fixed regions instead of the window.
    pub fn list_graphics_memory(&mut self) -> Result<GraphicsMemoryList, ClientError<S>> {
        let timeout = self.timeout;
        match self.exchange(
            request::Body::ListGraphicsMemory(types::ListGraphicsMemory {}),
            timeout,
        )? {
            response::Body::GraphicsMemoryPieces(list) => Ok(GraphicsMemoryList {
                window: list.window,
                cap: list.cap,
                pieces: list.pieces.iter().map(GraphicsPiece::from_wire).collect(),
                unavailable: Some(list.unavailable).filter(|why| !why.is_empty()),
                table_units: list
                    .table_units
                    .iter()
                    .map(GraphicsPiece::from_wire)
                    .collect(),
            }),
            _ => Err(ClientError::Malformed(
                "expected graphics memory pieces".into(),
            )),
        }
    }

    /// Tells the service what the caller's graphics renderer runs on, which the settings then
    /// report; while it is unavailable the service does not start the caller's guest.
    pub fn report_graphics(&mut self, state: &GraphicsState) -> Result<(), ClientError<S>> {
        self.done(request::Body::ReportGraphics(types::ReportGraphics {
            state: state.as_str().to_string(),
            detail: state.detail().to_string(),
        }))
    }

    /// Asks the service to install the newest version of the subsystem now. Downloading it can take
    /// a while, so the answer is awaited for at most `timeout`.
    pub fn update_program(&mut self, timeout: Duration) -> Result<ProgramUpdate, ClientError<S>> {
        match self.exchange(
            request::Body::UpdateProgram(types::UpdateProgram {}),
            timeout,
        )? {
            response::Body::ProgramUpdate(update) => Ok(ProgramUpdate {
                installing: Some(update.installing).filter(|version| !version.is_empty()),
                detail: update.detail,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer to an update request".into(),
            )),
        }
    }

    /// Asks for the runtime ID of the caller's guest VM, if running.
    pub fn vm_id(&mut self) -> Result<Option<String>, ClientError<S>> {
        match self.exchange(request::Body::GetVmId(types::GetVmId {}), self.timeout)? {
            response::Body::VmId(vm_id) => Ok(Some(vm_id.vm_id).filter(|id| !id.is_empty())),
            _ => Err(ClientError::Malformed("expected a vm_id response".into())),
        }
    }

    /// Asks the caller's guest to end a task, as when the user closes its window.
    pub fn close_task(&mut self, task_id: i32) -> Result<(), ClientError<S>> {
        self.done(request::Body::CloseTask(types::CloseTask { task_id }))
    }

    /// Asks the caller's guest to end every process of an app and give its memory back,
    /// even one a widget or a foreground service keeps running: the user's Stop.
    pub fn stop_app(&mut self, package_name: &str) -> Result<(), ClientError<S>> {
        self.done(request::Body::StopApp(types::StopApp {
            package_name: package_name.to_string(),
        }))
    }

    /// Asks the caller's guest to start an app in a new task of its own.
    pub fn launch_app(&mut self, package_name: &str) -> Result<(), ClientError<S>> {
        self.done(request::Body::LaunchApp(types::LaunchApp {
            package_name: package_name.into(),
            new_window: false,
        }))
    }

    /// Asks the caller's guest to start another task of an app that supports several
    /// windows, even when it has one, in a window of its own.
    pub fn new_window(&mut self, package_name: &str) -> Result<(), ClientError<S>> {
        self.done(request::Body::LaunchApp(types::LaunchApp {
            package_name: package_name.into(),
            new_window: true,
        }))
    }

    /// Asks the caller's guest to give a task the client size of its window, in the guest's
    /// display pixels, as when the user resizes the window. `live` is true while the user is
    /// still dragging the window's edge: the task takes the size without being reconfigured,
    /// and the resize with `live` false at the end of the drag reconfigures it once.
    pub fn resize_task(
        &mut self,
        task_id: i32,
        width: u32,
        height: u32,
        live: bool,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::ResizeTask(types::ResizeTask {
            task_id,
            width,
            height,
            live,
        }))
    }

    /// Asks the caller's guest to draw a task at `density_dpi`, as when its window moves
    /// to a monitor of another scale. With `forced`, the task's app is set to System (forced)
    /// scaling: the guest gives the task the density without relaunching its activity, or gives
    /// it none.
    pub fn set_task_density(
        &mut self,
        task_id: i32,
        density_dpi: u32,
        forced: bool,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetTaskDensity(types::SetTaskDensity {
            task_id,
            density_dpi,
            // Never set: the guest redraws or recreates the task at a new density on its own.
            recreate: false,
            forced,
        }))
    }

    /// Asks the caller's guest to draw an app overlay window alone at `density_dpi`, the
    /// density of the monitor its window is on, or at its app's own density again with 0.
    pub fn set_overlay_density(
        &mut self,
        overlay_id: i32,
        density_dpi: u32,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetOverlayDensity(types::SetOverlayDensity {
            overlay_id,
            density_dpi,
        }))
    }

    /// Tells the caller's guest which apps start below the title bar, which keep their focus
    /// while another app's window has it, which draw in the title bar with the contract forced,
    /// and which draw there themselves once given the desktop caption insets.
    pub fn set_caption_compat(
        &mut self,
        below_title_bar: &[String],
        keep_focus: &[String],
        title_bar_contract: &[String],
        desktop_caption: &[String],
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetCaptionCompat(types::SetCaptionCompat {
            below_title_bar: below_title_bar.to_vec(),
            keep_focus: keep_focus.to_vec(),
            title_bar_contract: title_bar_contract.to_vec(),
            desktop_caption: desktop_caption.to_vec(),
        }))
    }

    /// Asks the caller's guest to give a task a top inset of `height` pixels, which its
    /// window's title bar covers, or of `app_drawn_height` pixels while the task's app draws
    /// its own title bar.
    pub fn set_task_caption(
        &mut self,
        task_id: i32,
        height: u32,
        start_width: u32,
        end_width: u32,
        app_drawn_height: u32,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetTaskCaption(types::SetTaskCaption {
            task_id,
            height,
            start_width,
            end_width,
            app_drawn_height,
        }))
    }

    /// Asks the caller's guest to keep a task that leaves freeform for fullscreen inside its
    /// window (`in_window`), or to let it fill the screen.
    pub fn set_task_full_screen(
        &mut self,
        task_id: i32,
        in_window: bool,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetTaskFullScreen(types::SetTaskFullScreen {
            task_id,
            in_window,
        }))
    }

    /// Asks the caller's guest to give the task `width` by `height` when the activity on top
    /// of it now finishes, before the activity below resumes; 0 by 0 takes the size away.
    pub fn set_task_return_size(
        &mut self,
        task_id: i32,
        width: u32,
        height: u32,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetTaskReturnSize(types::SetTaskReturnSize {
            task_id,
            width,
            height,
        }))
    }

    /// Asks the caller's guest to give the task `width` by `height` when an activity that
    /// declares a fixed orientation the task's size does not have starts on it, before that
    /// activity is first laid out; 0 by 0 takes the size away.
    pub fn set_task_turn_size(
        &mut self,
        task_id: i32,
        width: u32,
        height: u32,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetTaskTurnSize(types::SetTaskTurnSize {
            task_id,
            width,
            height,
        }))
    }

    /// Asks the caller's guest for the current frame of a task whose window has none yet:
    /// it is sent even when nothing in it changed.
    pub fn request_task_frame(&mut self, task_id: i32) -> Result<(), ClientError<S>> {
        self.done(request::Body::RequestTaskFrame(types::RequestTaskFrame {
            task_id,
        }))
    }

    /// Asks the caller's guest to start one of an app's shortcuts in a task of its own, as
    /// its jump list task or desktop shortcut does.
    pub fn launch_shortcut(
        &mut self,
        package_name: &str,
        shortcut_id: &str,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::LaunchShortcut(types::LaunchShortcut {
            package_name: package_name.into(),
            shortcut_id: shortcut_id.into(),
        }))
    }

    /// Gives the caller's guest the user's answer to an app's request to put a shortcut on
    /// the desktop.
    pub fn answer_pin_shortcut(
        &mut self,
        request_id: u32,
        accepted: bool,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::AnswerPinShortcut(types::AnswerPinShortcut {
            request_id,
            accepted,
        }))
    }

    /// Carries the location between the host and the caller's guest: the client hears when
    /// the guest wants it and sends what the host's location service reports. The
    /// connection carries nothing else from here on, so the client is used up.
    pub fn watch_location(mut self) -> Result<LocationStream<S>, ClientError<S>> {
        match self.exchange(
            request::Body::WatchLocation(types::WatchLocation {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(LocationStream {
                connection: self.connection,
                names: PhantomData,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the location is carried".into(),
            )),
        }
    }

    /// Serves the speech and spelling of the caller's guest: the client hears each request
    /// of its text-to-speech engine, speech recognition service and spell checker, and sends
    /// the answers. The connection carries nothing else from here on, so the client is used up.
    pub fn serve_language_services(mut self) -> Result<LanguageServiceStream<S>, ClientError<S>> {
        match self.exchange(
            request::Body::ServeLanguageServices(types::ServeLanguageServices {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(LanguageServiceStream {
                connection: self.connection,
                names: PhantomData,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that speech and spelling are served".into(),
            )),
        }
    }

    /// Serves the Bluetooth of the caller's guest: the client hears each of its Bluetooth
    /// messages, and sends the host's. The connection carries nothing else from here on, so the
    /// client is used up.
    pub fn serve_bluetooth(mut self) -> Result<BluetoothServiceStream<S>, ClientError<S>> {
        match self.exchange(
            request::Body::ServeBluetooth(types::ServeBluetooth {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(BluetoothServiceStream {
                connection: self.connection,
                names: PhantomData,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that Bluetooth is served".into(),
            )),
        }
    }

    /// Receives the web links the caller's guest opens, for the host's browser. The
    /// connection carries nothing else from here on, so the client is used up.
    pub fn watch_links(mut self) -> Result<LinkStream<S>, ClientError<S>> {
        match self.exchange(
            request::Body::WatchLinks(types::WatchLinks {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(LinkStream {
                connection: self.connection,
                names: PhantomData,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that links are sent".into(),
            )),
        }
    }

    /// Watches the print jobs of the caller's guest. The connection carries nothing else
    /// from here on, so the client is used up.
    pub fn watch_print_jobs(mut self) -> Result<PrintStream<S>, ClientError<S>> {
        match self.exchange(
            request::Body::WatchPrintJobs(types::WatchPrintJobs {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(PrintStream {
                connection: self.connection,
                arriving: None,
                names: PhantomData,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that print jobs are watched".into(),
            )),
        }
    }

    /// Asks the app that prints one of the caller's guest's print jobs for its document laid
    /// out as `layout`. The document comes on the connection that watches print jobs, with
    /// `layout_id`.
    pub fn lay_out_print_job(
        &mut self,
        job_id: u32,
        layout_id: u32,
        layout: &PrintLayout,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::LayOutPrintJob(layout_to_wire(
            job_id, layout_id, layout,
        )))
    }

    /// Tells the caller's guest that the client reads a document it was given in the memory
    /// the guest shares for print documents no more ([`PrintPdf::InRegion`]).
    pub fn release_print_job_document(
        &mut self,
        job_id: u32,
        layout_id: u32,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::ReleasePrintJobDocument(
            types::ReleasePrintJobDocument { job_id, layout_id },
        ))
    }

    /// Tells the caller's guest what became of one of its print jobs.
    pub fn report_print_job(
        &mut self,
        job_id: u32,
        outcome: &PrintOutcome,
    ) -> Result<(), ClientError<S>> {
        let (outcome, message) = match outcome {
            PrintOutcome::Printed => (types::PrintOutcome::Printed, String::new()),
            PrintOutcome::Canceled => (types::PrintOutcome::Canceled, String::new()),
            PrintOutcome::Failed(why) => (types::PrintOutcome::Failed, why.clone()),
        };
        self.done(request::Body::ReportPrintJob(types::ReportPrintJob {
            job_id,
            outcome: outcome as i32,
            message,
        }))
    }

    /// Watches the address lookups of the caller's guest. The connection carries nothing
    /// else from here on, so the client is used up.
    pub fn watch_geocoding(mut self) -> Result<GeocodeStream<S>, ClientError<S>> {
        match self.exchange(
            request::Body::WatchGeocoding(types::WatchGeocoding {}),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(GeocodeStream {
                connection: self.connection,
                names: PhantomData,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that lookups are watched".into(),
            )),
        }
    }

    /// Tells the caller's guest what one of its lookups found.
    pub fn report_geocode(
        &mut self,
        query_id: u32,
        outcome: &GeocodeOutcome,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::ReportGeocode(geocode::report_to_host_api(
            query_id, outcome,
        )))
    }

    /// Gives the caller's guest the volume the user set for one of its apps on the host.
    pub fn set_app_volume(&mut self, change: &VolumeChange) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetAppVolume(change.to_host_api()))
    }

    /// Ends a drag `drag_out` handed over, dropped or cancelled, so the guest
    /// gives back its access to what was dragged.
    pub fn end_drag(&mut self, drag_id: u32, dropped: bool) -> Result<(), ClientError<S>> {
        match self.exchange(
            request::Body::EndDrag(types::EndDrag { drag_id, dropped }),
            self.timeout,
        )? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed("expected Done".into())),
        }
    }

    /// Removes a widget.
    pub fn remove_widget(&mut self, widget_id: i32) -> Result<(), ClientError<S>> {
        self.done(request::Body::RemoveWidget(types::RemoveWidget {
            widget_id,
        }))
    }

    /// Passes pointer input in a widget's window to the caller's guest. `action` is one of
    /// press, move, release and cancel.
    pub fn widget_pointer(
        &mut self,
        widget_id: i32,
        action: types::PointerAction,
        pointer_id: u32,
        x: f32,
        y: f32,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::WidgetPointer(types::WidgetPointer {
            widget_id,
            action: action as i32,
            pointer_id,
            x,
            y,
        }))
    }

    /// Sends `body` and waits for the answer that the request was carried out.
    pub fn done(&mut self, body: request::Body) -> Result<(), ClientError<S>> {
        match self.exchange(body, self.timeout)? {
            response::Body::Done(_) => Ok(()),
            _ => Err(ClientError::Malformed(
                "expected the answer that the request was carried out".into(),
            )),
        }
    }

    /// The id the next request takes.
    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    /// How long each step waits for the service.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Sends `body` as the next request without waiting for its answer, and returns its id.
    pub fn send_request(&mut self, body: request::Body) -> Result<u64, ClientError<S>> {
        let id = self.next_id;
        self.next_id += 1;
        send(
            &mut *self.connection,
            Body::Request(Request {
                id,
                body: Some(body),
            }),
        )
        .map_err(ClientError::Transport)?;
        Ok(id)
    }

    /// Sends `frame` on the connection, as a request that streams its content does.
    pub fn send_frame(&mut self, frame: Body) -> Result<(), TransportError> {
        send(&mut *self.connection, frame)
    }

    /// Closes the connection, as a request whose content cannot be read does.
    pub fn close(&mut self) {
        self.connection.close();
    }

    /// Sends `body` and returns the answer's body; an error answer is an error.
    pub fn exchange(
        &mut self,
        body: request::Body,
        timeout: Duration,
    ) -> Result<response::Body, ClientError<S>> {
        let id = self.send_request(body)?;
        self.answer(id, timeout)
    }

    /// Waits at most `timeout` for the answer to request `id` and returns its body; an error
    /// answer is an error.
    pub fn answer(&mut self, id: u64, timeout: Duration) -> Result<response::Body, ClientError<S>> {
        let frame = self
            .connection
            .recv(Some(timeout))
            .map_err(ClientError::Transport)?;
        let response = match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::Response(response)),
            }) => response,
            Ok(_) => return Err(ClientError::Malformed("expected a response".into())),
            Err(error) => return Err(ClientError::Malformed(error.to_string())),
        };
        if response.id != id {
            return Err(ClientError::Malformed(format!(
                "the answer is for request {}, expected {id}",
                response.id
            )));
        }
        match response.body {
            Some(response::Body::Error(error)) => Err(ClientError::Service {
                code: ErrorCode::try_from(error.code).unwrap_or(ErrorCode::Unspecified),
                detail: error.detail,
            }),
            Some(body) => Ok(body),
            None => Err(ClientError::Malformed("an empty response".into())),
        }
    }

    /// The connection, for a request of the subsystem's own that sends on it.
    pub fn connection(&mut self) -> &mut dyn Connection {
        &mut *self.connection
    }

    /// The connection, for a watch of the subsystem's own that it carries from here on.
    pub fn into_connection(self) -> Box<dyn Connection> {
        self.connection
    }
}

/// A connection that serves the speech and spelling of the caller's guest, from
/// [`Client::serve_language_services`].
pub struct LanguageServiceStream<S> {
    connection: Box<dyn Connection>,
    names: PhantomData<fn() -> S>,
}

impl<S> LanguageServiceStream<S> {
    /// The guest's next request, waiting at most `timeout`. `Ok(None)` means none came in
    /// time; an error means the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<control::Envelope>, ClientError<S>> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::LanguageServiceFrame(frame)),
            }) => dsx_protocol::decode(&frame.control)
                .map(Some)
                .map_err(|error| ClientError::Malformed(error.to_string())),
            Ok(_) => Err(ClientError::Malformed(
                "expected a speech or spelling request".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }

    /// Sends an answer to the guest. Nothing is awaited. An error means the connection has
    /// ended, and a new one is needed.
    pub fn send(&mut self, answer: &control::Envelope) -> Result<(), ClientError<S>> {
        let frame = Body::LanguageServiceFrame(types::LanguageServiceFrame {
            control: dsx_protocol::encode(answer),
        });
        send(&mut *self.connection, frame).map_err(ClientError::Transport)
    }
}

/// A connection that serves the Bluetooth of the caller's guest, from
/// [`Client::serve_bluetooth`].
pub struct BluetoothServiceStream<S> {
    connection: Box<dyn Connection>,
    names: PhantomData<fn() -> S>,
}

impl<S> BluetoothServiceStream<S> {
    /// The guest's next Bluetooth message, waiting at most `timeout`. `Ok(None)` means none
    /// came in time; an error means the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<control::Envelope>, ClientError<S>> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::BluetoothServiceFrame(frame)),
            }) => dsx_protocol::decode(&frame.control)
                .map(Some)
                .map_err(|error| ClientError::Malformed(error.to_string())),
            Ok(_) => Err(ClientError::Malformed(
                "expected a Bluetooth message".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }

    /// Sends a message to the guest. Nothing is awaited. An error means the connection has
    /// ended, and a new one is needed.
    pub fn send(&mut self, message: &control::Envelope) -> Result<(), ClientError<S>> {
        let frame = Body::BluetoothServiceFrame(types::BluetoothServiceFrame {
            control: dsx_protocol::encode(message),
        });
        send(&mut *self.connection, frame).map_err(ClientError::Transport)
    }
}

/// A connection that carries the location between the host and the caller's guest, from
/// [`Client::watch_location`].
pub struct LocationStream<S> {
    connection: Box<dyn Connection>,
    names: PhantomData<fn() -> S>,
}

impl<S> LocationStream<S> {
    /// The guest's next word on whether it wants the location, waiting at most `timeout`.
    /// `Ok(None)` means none came in time; an error means the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Wanted>, ClientError<S>> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::LocationWanted(wanted)),
            }) => Ok(Some(Wanted::from_host_api(&wanted))),
            Ok(_) => Err(ClientError::Malformed(
                "expected whether the location is wanted".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }

    /// Sends what the host's location service reported. Nothing is awaited. An error means
    /// the connection has ended, and a new one is needed.
    pub fn send(&mut self, event: &LocationEvent) -> Result<(), ClientError<S>> {
        send(&mut *self.connection, event.to_host_api()).map_err(ClientError::Transport)
    }
}

/// The address lookups of the caller's guest, from [`Client::watch_geocoding`].
pub struct GeocodeStream<S> {
    connection: Box<dyn Connection>,
    names: PhantomData<fn() -> S>,
}

impl<S> GeocodeStream<S> {
    /// The next lookup, checked, waiting at most `timeout`. `Ok(None)` means none came in
    /// time; an error means the connection has ended or the service sent something else.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<GeocodeQuery>, ClientError<S>> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::GeocodeQuery(query)),
            }) => GeocodeQuery::from_host_api(&query)
                .map(Some)
                .map_err(ClientError::Malformed),
            Ok(_) => Err(ClientError::Malformed("expected an address lookup".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// The web links the caller's guest opens, from [`Client::watch_links`].
pub struct LinkStream<S> {
    connection: Box<dyn Connection>,
    names: PhantomData<fn() -> S>,
}

impl<S> LinkStream<S> {
    /// The next link, waiting at most `timeout`. `Ok(None)` means none came in time; an error
    /// means the connection has ended, and a new one is needed. The link is as the service
    /// sent it: the caller checks it again before opening it.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<String>, ClientError<S>> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::OpenLink(link)),
            }) => Ok(Some(link.url)),
            Ok(_) => Err(ClientError::Malformed("expected a link".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// A print layout on the wire, for the job `job_id`.
fn layout_to_wire(job_id: u32, layout_id: u32, layout: &PrintLayout) -> types::LayOutPrintJob {
    types::LayOutPrintJob {
        job_id,
        layout_id,
        media_width_mils: layout.media_width_mils,
        media_height_mils: layout.media_height_mils,
        landscape: layout.landscape,
        color: layout.color,
        duplex: match layout.duplex {
            Duplex::None => types::PrintDuplex::None,
            Duplex::LongEdge => types::PrintDuplex::LongEdge,
            Duplex::ShortEdge => types::PrintDuplex::ShortEdge,
        } as i32,
        dpi: layout.dpi,
        preview: layout.preview,
        pages: ranges_to_wire(&layout.pages),
    }
}

pub fn ranges_to_wire(ranges: &[PageRange]) -> Vec<types::PrintPageRange> {
    ranges
        .iter()
        .take(print::MAX_RANGES)
        .map(|range| types::PrintPageRange {
            first: range.first,
            last: range.last,
        })
        .collect()
}

pub fn ranges_from_wire(ranges: &[types::PrintPageRange]) -> Vec<PageRange> {
    ranges
        .iter()
        .take(print::MAX_RANGES)
        .map(|range| PageRange::new(range.first, range.last))
        .collect()
}

/// A document whose pieces are still arriving on a [`PrintStream`].
struct ArrivingDocument {
    header: types::PrintJobDocument,
    pdf: Vec<u8>,
}

/// A connection that watches the print jobs of the caller's guest, from
/// [`Client::watch_print_jobs`].
pub struct PrintStream<S> {
    connection: Box<dyn Connection>,
    arriving: Option<ArrivingDocument>,
    names: PhantomData<fn() -> S>,
}

impl<S> PrintStream<S> {
    /// The next print job, whole document, failed layout or withdrawal, waiting at most
    /// `timeout` for each frame ([`UNTIL_CLOSED`] for no limit). `Ok(None)` means nothing whole
    /// came in time; an error means the connection has ended or the service sent something
    /// that is not about a print job.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<PrintEvent>, ClientError<S>> {
        loop {
            let frame = match self.connection.recv(wait_limit(timeout)) {
                Ok(frame) => frame,
                Err(TransportError::Timeout) => return Ok(None),
                Err(error) => return Err(ClientError::Transport(error)),
            };
            let body = match decode(&frame) {
                Ok(Envelope { body: Some(body) }) => body,
                Ok(_) => return Err(ClientError::Malformed("expected a print job".into())),
                Err(error) => return Err(ClientError::Malformed(error.to_string())),
            };
            match body {
                Body::PrintJobOffer(offer) => {
                    return Ok(Some(PrintEvent::Job(PrintRequest {
                        job_id: offer.job_id,
                        package_name: offer.package_name,
                        app_label: offer.app_label,
                        document_name: offer.document_name,
                    })));
                }
                Body::PrintJobDocument(header) => {
                    if header.size == 0 || header.size > print::MAX_PRINT_BYTES {
                        return Err(ClientError::Malformed(format!(
                            "a print document of {} bytes",
                            header.size
                        )));
                    }
                    if header.in_region {
                        // No pieces follow: the client reads it in its own view of the memory.
                        self.arriving = None;
                        return Ok(Some(PrintEvent::Document(PrintDocument {
                            job_id: header.job_id,
                            layout_id: header.layout_id,
                            page_count: header.page_count,
                            written: ranges_from_wire(&header.written),
                            pdf: PrintPdf::InRegion {
                                region_id: header.region_id,
                                offset: header.region_offset,
                                size: header.size,
                            },
                        })));
                    }
                    self.arriving = Some(ArrivingDocument {
                        header,
                        pdf: Vec::new(),
                    });
                }
                Body::PrintJobData(piece) => {
                    let Some(arriving) = self.arriving.as_mut() else {
                        return Err(ClientError::Malformed(
                            "a piece of a print document that was not announced".into(),
                        ));
                    };
                    let received = arriving.pdf.len() as u64;
                    let end = received + piece.data.len() as u64;
                    let in_place = piece.job_id == arriving.header.job_id
                        && piece.layout_id == arriving.header.layout_id
                        && piece.offset == received
                        && end <= arriving.header.size;
                    if !in_place {
                        return Err(ClientError::Malformed(
                            "a piece of a print document out of place".into(),
                        ));
                    }
                    if arriving.pdf.is_empty() {
                        arriving.pdf.reserve_exact(arriving.header.size as usize);
                    }
                    arriving.pdf.extend_from_slice(&piece.data);
                    if (arriving.pdf.len() as u64) < arriving.header.size {
                        continue;
                    }
                    let Some(ArrivingDocument { header, pdf }) = self.arriving.take() else {
                        continue;
                    };
                    return Ok(Some(PrintEvent::Document(PrintDocument {
                        job_id: header.job_id,
                        layout_id: header.layout_id,
                        page_count: header.page_count,
                        written: ranges_from_wire(&header.written),
                        pdf: PrintPdf::Bytes(Arc::new(pdf)),
                    })));
                }
                Body::PrintJobLayoutFailed(failed) => {
                    return Ok(Some(PrintEvent::LayoutFailed {
                        job_id: failed.job_id,
                        layout_id: failed.layout_id,
                        why: failed.message,
                    }));
                }
                Body::PrintJobWithdrawn(withdrawn) => {
                    return Ok(Some(PrintEvent::Withdrawn {
                        job_id: withdrawn.job_id,
                    }));
                }
                _ => return Err(ClientError::Malformed("expected a print job".into())),
            }
        }
    }
}

/// The sending half of a stream from the service, from its `sender`: one thread sends on it
/// while another waits in the stream's `next`.
pub struct StreamSender<S>(Box<dyn FrameSender>, PhantomData<fn() -> S>);

impl<S> StreamSender<S> {
    /// Sends `body` on the stream.
    pub fn send(&mut self, body: Body) -> Result<(), ClientError<S>> {
        self.0
            .send(&encode(&Envelope { body: Some(body) }))
            .map_err(ClientError::Transport)
    }

    /// Sends the host's speech and spelling answer, as [`LanguageServiceStream::send`] does.
    pub fn send_language(&mut self, answer: &control::Envelope) -> Result<(), ClientError<S>> {
        self.send(Body::LanguageServiceFrame(types::LanguageServiceFrame {
            control: dsx_protocol::encode(answer),
        }))
    }

    /// Sends a Bluetooth message of the host, as [`BluetoothServiceStream::send`] does.
    pub fn send_bluetooth(&mut self, message: &control::Envelope) -> Result<(), ClientError<S>> {
        self.send(Body::BluetoothServiceFrame(types::BluetoothServiceFrame {
            control: dsx_protocol::encode(message),
        }))
    }
}

/// Ends the stream on `connection` from another thread: a `next` waiting now returns an error
/// at once, and so does every later one.
pub fn stream_closer<S>(connection: &dyn Connection) -> Result<Closer, ClientError<S>> {
    connection.closer().map_err(ClientError::Transport)
}

/// A handle that sends on the stream on `connection` from another thread while this one waits
/// in `next`. An error for a transport that cannot share a connection.
pub fn stream_sender<S>(connection: &dyn Connection) -> Result<StreamSender<S>, ClientError<S>> {
    connection
        .try_clone_sender()
        .map(|sender| StreamSender(sender, PhantomData))
        .ok_or_else(|| {
            ClientError::Transport(TransportError::Unsupported(
                "this connection cannot send while another thread receives".into(),
            ))
        })
}

/// Gives the client streams the two handles a follower needs to wait in `next` with no time
/// limit: one that ends the wait from another thread, and one that sends meanwhile.
macro_rules! stream_handles {
    ($($stream:ident),*) => {
        $(impl<S> $stream<S> {
            /// Ends this stream from another thread: a `next` waiting now returns an error at
            /// once, and so does every later one.
            pub fn closer(&self) -> Result<Closer, ClientError<S>> {
                stream_closer(&*self.connection)
            }

            /// A handle that sends on this stream from another thread while this one waits in
            /// `next`. An error for a transport that cannot share a connection.
            pub fn sender(&self) -> Result<StreamSender<S>, ClientError<S>> {
                stream_sender(&*self.connection)
            }
        })*
    };
}

stream_handles!(
    LanguageServiceStream,
    BluetoothServiceStream,
    LocationStream,
    GeocodeStream,
    PrintStream,
    LinkStream
);
