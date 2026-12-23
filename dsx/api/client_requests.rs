//! The requests of the local API's client that every guest answers alike: its tasks and
//! apps, the window settings of its apps, the drags out of its windows, its widgets and the
//! settings.

use std::time::Duration;

use dsx_protocol::host_api::types::{self, request, response};
use dsx_window::app_windows::{AppWindowSettings, AppWindows, FullScreenDefaults};
use dsx_window::drag::{DragChunk, DragItem, DragOffer, DragOut, DragRead};
use dsx_window::keys::KeysOutcome;
use dsx_window::tasks::{AppSettingsPage, Task, TaskRequest};
use dsx_window::touch_gestures::TouchGesturesState;
use dsx_window::widget_stacks;
use dsx_window::widgets::{Placement, Widget, WidgetGallery, WidgetPreview, WidgetProvider};

use crate::client::{Client, ClientError, Subsystem};
use crate::dispatch::{
    app_icon_from_wire, placement_to_wire, preview_from_wire, provider_from_wire, widget_from_wire,
};
use crate::service::{settings_to_wire, GuestSettingsWire, ServiceFacts, ServiceSettings};
use crate::settings::Settings;
use crate::tasks::{installed_from_wire, task_from_wire, GuestApp, GuestTaskEvent, TaskEventOf};

/// How long the service waits for the guest to say what is dragged out of a window. The user
/// holds the button meanwhile, so it is short: a drag that does not start soon is no drag.
pub const DRAG_OUT_WAIT: Duration = Duration::from_secs(3);

/// How long the service waits for one piece of a dragged file. The app's content provider
/// may have to fetch or decode it, so it gets longer than a question.
pub const DRAG_READ_WAIT: Duration = Duration::from_secs(30);

/// How long the service waits for the guest to list its widgets.
pub const WIDGET_LIST_WAIT: Duration = Duration::from_secs(20);

/// How long the service waits for the guest to draw the previews asked for at once: up to
/// [`MAX_PREVIEWS_ASKED`](dsx_window::widgets::MAX_PREVIEWS_ASKED) layouts, each drawn in a fraction of a second.
pub const WIDGET_PREVIEW_WAIT: Duration = Duration::from_secs(30);

/// How long the service waits for the guest to read its apps again, sizes included.
pub const REFRESH_WAIT: Duration = Duration::from_secs(15);

impl<S: Subsystem> Client<S> {
    /// Tells the service how the window manager's window took the press `press_id` of the
    /// subsystem's key command ([`TaskRequest::AnswerKeys`]).
    pub fn answer_window_keys(
        &mut self,
        press_id: u64,
        outcome: KeysOutcome,
    ) -> Result<(), ClientError<S>> {
        let (kind, pressed) = outcome.to_wire();
        self.done(request::Body::AnswerWindowKeys(types::AnswerWindowKeys {
            press_id,
            outcome: kind as i32,
            mapped: pressed.mapped,
            key_events: pressed.key_events,
        }))
    }

    /// Tells the service whether the caller's window manager can turn the host's touch
    /// gestures off, which the settings then report.
    pub fn report_touch_gestures(
        &mut self,
        state: &TouchGesturesState,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::ReportTouchGestures(
            types::ReportTouchGestures {
                state: state.as_str().to_string(),
                problem: state.problem().to_string(),
            },
        ))
    }

    /// The app tasks of the caller's guest.
    pub fn tasks(&mut self) -> Result<TaskList<S::App>, ClientError<S>> {
        match self.exchange(
            request::Body::ListTasks(types::ListTasks {}),
            self.timeout(),
        )? {
            response::Body::Tasks(tasks) => Ok(tasks_from_wire::<S::App>(tasks)),
            _ => Err(ClientError::Malformed("expected the list of tasks".into())),
        }
    }

    /// The settings of the caller's subsystem, with the guest's own as `guest` reads them.
    pub fn settings(
        &mut self,
        guest: &dyn GuestSettingsWire,
    ) -> Result<ServiceSettings, ClientError<S>> {
        self.settings_wire()
            .map(|settings| ServiceSettings::from_wire(settings, guest))
    }

    /// The settings as the service answered them, for a guest's side that reads its own part
    /// of them too.
    pub fn settings_wire(&mut self) -> Result<types::Settings, ClientError<S>> {
        match self.exchange(
            request::Body::GetSettings(types::GetSettings {}),
            self.timeout(),
        )? {
            response::Body::Settings(settings) => Ok(settings),
            _ => Err(ClientError::Malformed("expected the settings".into())),
        }
    }

    /// Replaces the settings of the caller's subsystem, the guest's own as `guest` writes them, and
    /// returns them as the service now keeps them.
    pub fn set_settings(
        &mut self,
        settings: &Settings,
        guest: &dyn GuestSettingsWire,
    ) -> Result<ServiceSettings, ClientError<S>> {
        self.set_settings_wire(settings, guest)
            .map(|answer| ServiceSettings::from_wire(answer, guest))
    }

    /// Replaces the settings as [`set_settings`](Self::set_settings) does, and returns them as
    /// the service answered, for a guest's side that reads its own part of them too.
    pub fn set_settings_wire(
        &mut self,
        settings: &Settings,
        guest: &dyn GuestSettingsWire,
    ) -> Result<types::Settings, ClientError<S>> {
        let body = request::Body::SetSettings(types::SetSettings {
            settings: Some(settings_to_wire(settings, &ServiceFacts::default(), guest)),
        });
        match self.exchange(body, self.timeout())? {
            response::Body::Settings(settings) => Ok(settings),
            _ => Err(ClientError::Malformed("expected the settings".into())),
        }
    }

    /// The apps installed in the caller's guest that a launcher lists, in package order;
    /// `None` until it has said which since the service started.
    pub fn installed_apps(&mut self) -> Result<Option<Vec<S::App>>, ClientError<S>> {
        self.list_apps(false)
    }

    /// The apps installed in the caller's guest, as [`Client::installed_apps`], after
    /// Android has read them again, so their sizes are current. Needs the guest to be running.
    pub fn refreshed_apps(&mut self) -> Result<Option<Vec<S::App>>, ClientError<S>> {
        self.list_apps(true)
    }

    fn list_apps(&mut self, refresh: bool) -> Result<Option<Vec<S::App>>, ClientError<S>> {
        let timeout = if refresh {
            self.timeout().max(REFRESH_WAIT + Duration::from_secs(5))
        } else {
            self.timeout()
        };
        match self.exchange(
            request::Body::ListApps(types::ListApps { refresh }),
            timeout,
        )? {
            response::Body::InstalledApps(installed) => Ok(installed_from_wire(installed)),
            _ => Err(ClientError::Malformed(
                "expected the list of installed apps".into(),
            )),
        }
    }

    /// Opens the guest's own settings of `package` in a window of its own, or the guest's list of
    /// every app when it is `None`.
    pub fn open_app_settings(&mut self, package: Option<&str>) -> Result<(), ClientError<S>> {
        self.open_app_settings_page(package, AppSettingsPage::Details)
    }

    /// Opens one of the guest's settings pages of `package` (`page`) in a window of its own:
    /// its info, its aspect ratio or whether it opens the links it supports.
    pub fn open_app_settings_page(
        &mut self,
        package: Option<&str>,
        page: AppSettingsPage,
    ) -> Result<(), ClientError<S>> {
        let page = match page {
            AppSettingsPage::Details => types::AppSettingsPage::Details,
            AppSettingsPage::AspectRatio => types::AppSettingsPage::AspectRatio,
            AppSettingsPage::OpenByDefault => types::AppSettingsPage::OpenByDefault,
            AppSettingsPage::Notifications => types::AppSettingsPage::Notifications,
        };
        self.done(request::Body::OpenAppSettings(types::OpenAppSettings {
            package_name: package.unwrap_or_default().to_string(),
            page: page as i32,
        }))
    }

    /// Tells the caller's guest the title bar band the task windows draw at each density a
    /// task can draw at on the host's monitors.
    pub fn set_caption_geometry(
        &mut self,
        bands: &[dsx_window::tasks::DensityCaption],
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::SetCaptionGeometry(
            types::SetCaptionGeometry {
                caption: bands
                    .iter()
                    .map(|band| types::DensityCaption {
                        density_dpi: band.density_dpi,
                        height: band.height,
                        start_width: band.start_width,
                        end_width: band.end_width,
                        app_drawn_height: band.app_drawn_height,
                    })
                    .collect(),
            },
        ))
    }

    /// Carries out `request` against the caller's guest.
    pub fn request(&mut self, request: &TaskRequest) -> Result<(), ClientError<S>> {
        match request {
            TaskRequest::Close { task_id } => self.close_task(*task_id),
            TaskRequest::Launch { package_name } => self.launch_app(package_name),
            TaskRequest::NewWindow { package_name } => self.new_window(package_name),
            TaskRequest::OpenAppSettings { package_name, page } => {
                self.open_app_settings_page(Some(package_name), *page)
            }
            TaskRequest::Resize {
                task_id,
                width,
                height,
                live,
            } => self.resize_task(*task_id, *width, *height, *live),
            TaskRequest::SetDensity {
                task_id,
                density_dpi,
                forced,
            } => self.set_task_density(*task_id, *density_dpi, *forced),
            TaskRequest::SetOverlayDensity {
                overlay_id,
                density_dpi,
            } => self.set_overlay_density(*overlay_id, *density_dpi),
            TaskRequest::SetCaption {
                task_id,
                height,
                start_width,
                end_width,
                app_drawn_height,
            } => self.set_task_caption(
                *task_id,
                *height,
                *start_width,
                *end_width,
                *app_drawn_height,
            ),
            TaskRequest::SetFullScreen { task_id, in_window } => {
                self.set_task_full_screen(*task_id, *in_window)
            }
            TaskRequest::SetReturnSize {
                task_id,
                width,
                height,
            } => self.set_task_return_size(*task_id, *width, *height),
            TaskRequest::SetTurnSize {
                task_id,
                width,
                height,
            } => self.set_task_turn_size(*task_id, *width, *height),
            TaskRequest::RequestFrame { task_id } => self.request_task_frame(*task_id),
            TaskRequest::AnswerKeys { press_id, outcome } => {
                self.answer_window_keys(*press_id, *outcome)
            }
            TaskRequest::CaptionCompat {
                below_title_bar,
                keep_focus,
                title_bar_contract,
                desktop_caption,
            } => self.set_caption_compat(
                below_title_bar,
                keep_focus,
                title_bar_contract,
                desktop_caption,
            ),
            TaskRequest::CaptionGeometry { bands } => self.set_caption_geometry(bands),
            TaskRequest::WindowsShown { shown } => self.set_windows_shown(*shown),
            TaskRequest::TasksShown { task_ids } => self.set_tasks_shown(task_ids),
            TaskRequest::DisplayVsync {
                since_vblank,
                period,
            } => self.set_display_vsync(*since_vblank, *period),
            TaskRequest::StopApp { package_name } => self.stop_app(package_name),
            TaskRequest::LaunchShortcut {
                package_name,
                shortcut_id,
            } => self.launch_shortcut(package_name, shortcut_id),
            TaskRequest::AnswerPinShortcut {
                request_id,
                accepted,
            } => self.answer_pin_shortcut(*request_id, *accepted),
        }
    }

    /// The caller's window settings for every app that has any.
    pub fn app_window_settings(&mut self) -> Result<Vec<AppWindowSettings>, ClientError<S>> {
        Ok(self.app_windows()?.apps)
    }

    /// The caller's window settings for every app that has any, with the full screen choices
    /// every app without its own follows: what a window manager reads.
    pub fn app_windows(&mut self) -> Result<AppWindows, ClientError<S>> {
        let body = request::Body::ListAppWindowSettings(types::ListAppWindowSettings {});
        match self.exchange(body, self.timeout())? {
            response::Body::AppWindowSettings(list) => Ok(AppWindows {
                apps: list
                    .apps
                    .iter()
                    .map(|app| AppWindowSettings::from_wire(&S::GUEST_MODEL, app))
                    .collect(),
                defaults: FullScreenDefaults::from_wire(list.defaults.as_ref()),
            }),
            _ => Err(ClientError::Malformed(
                "expected the window settings of apps".into(),
            )),
        }
    }

    /// Replaces the caller's window settings for one app, and returns every app's as they are
    /// now.
    pub fn set_app_window_settings(
        &mut self,
        app: &AppWindowSettings,
    ) -> Result<Vec<AppWindowSettings>, ClientError<S>> {
        let body = request::Body::SetAppWindowSettings(types::SetAppWindowSettings {
            app: Some(app.to_wire(&S::GUEST_MODEL)),
        });
        app_windows_report(self.exchange(body, self.timeout())?)
    }

    /// The pointer left a task's window with a button held (`out`): what an app in the
    /// caller's guest drags out of it, or `None` when nothing is being dragged.
    pub fn drag_out(&mut self, out: DragOut) -> Result<Option<DragOffer>, ClientError<S>> {
        match self.exchange(
            request::Body::DragOut(types::DragOut {
                task_id: out.task_id,
                x: out.x,
                y: out.y,
                tool: out.tool,
                pointer_id: out.pointer_id,
            }),
            self.timeout().max(DRAG_OUT_WAIT + Duration::from_secs(2)),
        )? {
            response::Body::DragOffer(offer) if offer.items.is_empty() => Ok(None),
            response::Body::DragOffer(offer) => Ok(Some(DragOffer {
                drag_id: offer.drag_id,
                items: offer
                    .items
                    .into_iter()
                    .enumerate()
                    .map(|(index, item)| DragItem::from_wire(item, index))
                    .collect(),
            })),
            _ => Err(ClientError::Malformed(
                "expected what is dragged out of the window".into(),
            )),
        }
    }

    /// Part of a file of a drag [`drag_out`](Self::drag_out) handed over.
    pub fn read_drag(&mut self, read: DragRead) -> Result<DragChunk, ClientError<S>> {
        match self.exchange(
            request::Body::ReadDrag(types::ReadDrag {
                drag_id: read.drag_id,
                item: read.item,
                offset: read.offset,
                length: read.length,
            }),
            self.timeout().max(DRAG_READ_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::DragData(data) => Ok(DragChunk {
                data: data.data,
                end: data.end,
            }),
            _ => Err(ClientError::Malformed(
                "expected part of the dragged file".into(),
            )),
        }
    }

    /// The widgets the apps in the caller's guest offer, in label order.
    pub fn widget_providers(&mut self) -> Result<Vec<WidgetProvider>, ClientError<S>> {
        self.list_widget_providers(false)
            .map(|gallery| gallery.providers)
    }

    /// The widgets the apps in the caller's guest offer, in label order, without their
    /// previews, and the icon of each app that offers one: what a gallery grouped by app
    /// shows before the user opens an app. The previews of the widgets it shows come from
    /// [`widget_previews`](Self::widget_previews).
    pub fn widget_gallery(&mut self) -> Result<WidgetGallery, ClientError<S>> {
        self.list_widget_providers(true)
    }

    fn list_widget_providers(
        &mut self,
        lazy_previews: bool,
    ) -> Result<WidgetGallery, ClientError<S>> {
        match self.exchange(
            request::Body::ListWidgetProviders(types::ListWidgetProviders { lazy_previews }),
            self.timeout()
                .max(WIDGET_LIST_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::WidgetProviders(list) => Ok(WidgetGallery {
                providers: list.providers.into_iter().map(provider_from_wire).collect(),
                app_icons: list.app_icons.into_iter().map(app_icon_from_wire).collect(),
            }),
            _ => Err(ClientError::Malformed(
                "expected the widgets on offer".into(),
            )),
        }
    }

    /// The previews of the widgets `providers` names (at most
    /// [`widgets::MAX_PREVIEWS_ASKED`]), each the best its app gives, in the order asked.
    pub fn widget_previews(
        &mut self,
        providers: &[String],
    ) -> Result<Vec<WidgetPreview>, ClientError<S>> {
        match self.exchange(
            request::Body::GetWidgetPreviews(types::GetWidgetPreviews {
                providers: providers.to_vec(),
            }),
            self.timeout()
                .max(WIDGET_PREVIEW_WAIT + Duration::from_secs(5)),
        )? {
            response::Body::WidgetPreviews(list) => {
                Ok(list.previews.into_iter().map(preview_from_wire).collect())
            }
            _ => Err(ClientError::Malformed(
                "expected the widgets' previews".into(),
            )),
        }
    }

    /// Places a new widget of `provider` and returns it, waiting at most `timeout`, which
    /// includes the user setting the widget up when its app asks them to.
    pub fn add_widget(
        &mut self,
        provider: &str,
        timeout: Duration,
    ) -> Result<Widget, ClientError<S>> {
        self.add_widget_to_stack(provider, 0, timeout)
    }

    /// Places a new widget of `provider` as [`add_widget`](Self::add_widget) does, in the
    /// widget stack of `stack_with` when it is above 0: the widget takes the stack's size and is
    /// the one it shows. A widget that cannot take that size is removed again, and the error
    /// says so.
    pub fn add_widget_to_stack(
        &mut self,
        provider: &str,
        stack_with: i32,
        timeout: Duration,
    ) -> Result<Widget, ClientError<S>> {
        match self.exchange(
            request::Body::AddWidget(types::AddWidget {
                provider: provider.to_string(),
                stack_with,
            }),
            timeout,
        )? {
            response::Body::Widget(widget) => Ok(widget_from_wire(widget)),
            _ => Err(ClientError::Malformed("expected the placed widget".into())),
        }
    }

    /// Opens the setup of a placed widget again, as its app's window, and returns the widget
    /// once the user finishes it, waiting at most `timeout`. A setup the user leaves, or a
    /// widget that cannot be set up again, is an error with the reason.
    pub fn reconfigure_widget(
        &mut self,
        widget_id: i32,
        timeout: Duration,
    ) -> Result<Widget, ClientError<S>> {
        match self.exchange(
            request::Body::ReconfigureWidget(types::ReconfigureWidget { widget_id }),
            timeout,
        )? {
            response::Body::Widget(widget) => Ok(widget_from_wire(widget)),
            _ => Err(ClientError::Malformed(
                "expected the widget set up again".into(),
            )),
        }
    }

    /// The widgets placed on the caller's desktop, and how many places the service keeps.
    pub fn widgets(&mut self) -> Result<(Vec<Widget>, u32), ClientError<S>> {
        match self.exchange(
            request::Body::ListWidgets(types::ListWidgets {}),
            self.timeout(),
        )? {
            response::Body::Widgets(list) => Ok((
                list.widgets.into_iter().map(widget_from_wire).collect(),
                list.remembered,
            )),
            _ => Err(ClientError::Malformed("expected the placed widgets".into())),
        }
    }

    /// Remembers where a widget's window is and tells the guest its size: `width` by `height`
    /// pixels on a monitor of `density_dpi`. A size of 0 only moves it.
    pub fn place_widget(
        &mut self,
        widget_id: i32,
        placement: Placement,
        width: u32,
        height: u32,
        density_dpi: u32,
    ) -> Result<(), ClientError<S>> {
        self.done(request::Body::PlaceWidget(types::PlaceWidget {
            widget_id,
            placement: Some(placement_to_wire(placement)),
            width,
            height,
            density_dpi,
        }))
    }

    /// Makes `change` to the widget stack of `widget_id`. Every watch of the widgets hears the
    /// widgets whose placement changed placed anew.
    pub fn arrange_widget_stack(
        &mut self,
        widget_id: i32,
        change: widget_stacks::StackChange,
    ) -> Result<(), ClientError<S>> {
        use widget_stacks::StackChange;
        let (change, other) = match change {
            StackChange::Join { onto } => (types::WidgetStackChange::Join, onto),
            StackChange::Show => (types::WidgetStackChange::Show, 0),
            StackChange::Move { to } => (
                types::WidgetStackChange::Move,
                i32::try_from(to).unwrap_or(i32::MAX),
            ),
            StackChange::TakeOut => (types::WidgetStackChange::TakeOut, 0),
            StackChange::Break => (types::WidgetStackChange::Break, 0),
        };
        self.done(request::Body::ArrangeWidgetStack(
            types::ArrangeWidgetStack {
                widget_id,
                change: change as i32,
                other,
            },
        ))
    }
}

pub fn tasks_from_wire<A: GuestApp>(tasks: types::Tasks) -> TaskList<A> {
    TaskList {
        installed: tasks.installed.and_then(installed_from_wire),
        tasks: tasks.tasks.into_iter().map(task_from_wire).collect(),
        frames: tasks
            .frames
            .into_iter()
            .map(|frames| (frames.task_id, frames.display_id))
            .collect(),
        apps: tasks.apps.into_iter().map(A::from_wire).collect(),
    }
}

/// The tasks of the caller's guest as the service reported them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskList<A> {
    /// In task ID order.
    pub tasks: Vec<Task>,
    /// The display of each task whose frames have been placed, as `(task_id, display_id)`,
    /// in task ID order.
    pub frames: Vec<(i32, u32)>,
    /// The name and icon of each app that has a task, in package order.
    pub apps: Vec<A>,
    /// The apps installed in the guest that a launcher lists, in package order; `None`
    /// until it has said which.
    pub installed: Option<Vec<A>>,
}

impl<A: Clone> TaskList<A> {
    /// The events that bring an empty list of tasks to this one: the installed apps when
    /// they are known, then every app, then every task, then every task's display.
    pub fn events(&self) -> Vec<TaskEventOf<A>> {
        let installed = self.installed.clone().map(GuestTaskEvent::Installed);
        let apps = installed
            .into_iter()
            .chain(self.apps.iter().cloned().map(GuestTaskEvent::App));
        let tasks = self.tasks.iter().cloned().map(GuestTaskEvent::Updated);
        let frames = self
            .frames
            .iter()
            .map(|(task_id, display_id)| GuestTaskEvent::Frames {
                task_id: *task_id,
                display_id: *display_id,
            });
        apps.chain(tasks).chain(frames).collect()
    }
}

/// The app window settings an answer carries.
fn app_windows_report<S: Subsystem>(
    body: response::Body,
) -> Result<Vec<AppWindowSettings>, ClientError<S>> {
    match body {
        response::Body::AppWindowSettings(list) => Ok(list
            .apps
            .iter()
            .map(|app| AppWindowSettings::from_wire(&S::GUEST_MODEL, app))
            .collect()),
        _ => Err(ClientError::Malformed(
            "expected the window settings of the apps".into(),
        )),
    }
}
