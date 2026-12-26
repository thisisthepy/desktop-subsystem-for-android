//! The requests of the local API only Android answers beyond its installs and add-ons: its
//! system settings, its data reset, its versions and device identity, its memory report, its
//! log and diagnostics, its clipboard, notifications, shares, files and background apps, and
//! the language services it reaches on the host. The service hands them to Android's part
//! ([`AndroidApi`]) with every other request it does not answer itself.

use crate::queue::{Bell, Receiver};
use std::sync::mpsc::TryRecvError;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dsa_protocol::host_api::types::{
    self, envelope::Body, request, response, Envelope, ErrorCode, Response,
};
use dsa_protocol::host_api::{decode, send};
use dsa_transport::local::Peer;
use dsa_transport::Connection;
use dsx_api::service::unknown_request;
use dsx_api::service::{nothing_expected, pass_on};

use crate::app_audio::VolumeChange;
use crate::background::{
    self, BackgroundApp, BackgroundCommand, BackgroundEvent, MediaCommand, MediaSession, Playback,
};
use crate::clipboard::Clip;
use crate::device_identity::IdentityReport;
use crate::files::{self, FileAction, FileTransfer};
use crate::gamepads::{GamepadEvent, GamepadInfo, GamepadState};
use crate::memory::{snapshot_to_wire, MemorySnapshot};
use crate::notifications::{self, NotificationAction, NotificationEvent};
use crate::session::BackgroundRequest;
use crate::share::ShareOutcome;
use crate::system_settings::SystemSettings;
use crate::tasks::TaskRequestError;
use crate::terminal::cell_count;
use crate::update::alerts as update_alerts;

use crate::host_api::*;

use super::AndroidApi;

impl AndroidApi {
    /// Answers an OpenFile request: refuses a file that is too large or badly named, else
    /// takes its content in FileChunk frames, sends it to the caller's Android and answers
    /// again with the outcome. The connection ends with the transfer.
    fn open_file(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        open: types::OpenFile,
    ) {
        let answer = |connection: &mut dyn Connection, body: response::Body| {
            let _ = send(
                connection,
                Body::Response(Response {
                    id,
                    body: Some(body),
                }),
            );
        };
        let action = match types::FileAction::try_from(open.action) {
            Ok(types::FileAction::View) => FileAction::View,
            Ok(types::FileAction::Send) => FileAction::Send,
            _ => {
                answer(
                    &mut *connection,
                    error(
                        ErrorCode::FileRefused,
                        "the request says neither to open nor to share the file".into(),
                    ),
                );
                connection.close();
                return;
            }
        };
        let checked = files::check_name(&open.name).and_then(|()| files::check_size(open.size));
        let android = match (checked, service.guests().guest(&peer.user)) {
            (Err(why), _) => {
                eprintln!("files: refused a file from {}: {why}", peer.user);
                answer(&mut *connection, error(ErrorCode::FileRefused, why));
                connection.close();
                return;
            }
            (_, Err(why)) => {
                answer(&mut *connection, error(ErrorCode::Unavailable, why));
                connection.close();
                return;
            }
            (Ok(()), Ok(android)) => android,
        };
        answer(&mut *connection, response::Body::Done(types::Done {}));
        let mut content = Vec::with_capacity(open.size as usize);
        while (content.len() as u64) < open.size {
            let refuse = |why: String| error(ErrorCode::FileRefused, why);
            let frame = match connection.recv(Some(FILE_CHUNK_WAIT)) {
                Ok(frame) => frame,
                Err(error) => {
                    eprintln!(
                        "files: the file from {} did not arrive whole ({error}); dropping it",
                        peer.user
                    );
                    answer(
                        &mut *connection,
                        refuse(format!("the file did not arrive whole: {error}")),
                    );
                    connection.close();
                    return;
                }
            };
            match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::FileChunk(chunk)),
                }) if content.len() as u64 + chunk.data.len() as u64 <= open.size => {
                    content.extend_from_slice(&chunk.data);
                }
                Ok(Envelope {
                    body: Some(Body::FileChunk(_)),
                }) => {
                    eprintln!(
                        "files: a client of {} sent more than the {} bytes it announced; \
                         dropping the file",
                        peer.user, open.size
                    );
                    answer(
                        &mut *connection,
                        refuse(format!(
                            "more than the {} bytes announced arrived",
                            open.size
                        )),
                    );
                    connection.close();
                    return;
                }
                Ok(_) | Err(_) => {
                    eprintln!(
                        "files: a client of {} sent something other than a piece of its file; \
                         dropping the file and closing its connection",
                        peer.user
                    );
                    answer(
                        &mut *connection,
                        refuse("something other than a piece of the file arrived".into()),
                    );
                    connection.close();
                    return;
                }
            }
        }
        let file = FileTransfer {
            name: open.name,
            content,
            action,
            package: open.package,
        };
        eprintln!(
            "files: {} asked to {} {} ({} bytes) in Android",
            peer.user,
            file.action,
            file.name,
            file.content.len()
        );
        let body = match android.open_file(&file) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => {
                eprintln!("files: {} was not opened in Android: {why}", file.name);
                error(ErrorCode::FileRefused, why)
            }
        };
        answer(&mut *connection, body);
        connection.close();
    }

    /// Answers a WatchGamepads request, then passes the changes to the client's controllers to
    /// its Android, and the rumble its Android plays to the client, until the client goes
    /// away. The controllers it connected are disconnected then. What the client sends that is
    /// not a controller change closes the connection; a frame that cannot be read is dropped.
    fn watch_gamepads(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
    ) {
        let watched = match service.guests().guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_gamepad_rumble() {
                Some(rumble) => Ok((android, rumble)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android takes no game controllers".into(),
                )),
            },
        };
        let (android, rumble) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        // The window manager hears the user's choices first, before it gives Android any
        // controller the user keeps away from it.
        let (hub_id, commands) = self.gamepad_hub.join(&peer.user);
        // The Games page hears that a window manager reads the controllers now.
        self.tell_gamepads(&peer.user);
        let choices = super::games::hub_frame(crate::gamepads::HubCommand::Choices(
            self.controllers_not_in_android(service, &peer.user),
        ));
        // The pads this window manager connected, which the rumble thread reads.
        let connected: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        if send(&mut *connection, choices).is_ok() {
            let bell = Bell::new();
            commands.ring(&bell);
            rumble.ring(&bell);
            carry_stream::<Dsa>(
                connection,
                peer,
                "carries the controllers",
                bell,
                |out| {
                    // A hub that goes away ends nothing: the controllers' own stream goes on.
                    while let Ok(command) = commands.try_recv() {
                        if !out.send(super::games::hub_frame(command)) {
                            return false;
                        }
                    }
                    while let Ok(effect) = rumble.try_recv() {
                        let ours = connected
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .contains(&effect.pad_id);
                        if !ours {
                            continue;
                        }
                        let frame = Body::GamepadRumble(types::GamepadRumble {
                            pad_id: effect.pad_id,
                            strong: u32::from(effect.strong),
                            weak: u32::from(effect.weak),
                            duration_ms: effect.duration_ms,
                            key: String::new(),
                        });
                        if !out.send(frame) {
                            return false;
                        }
                    }
                    true
                },
                |frame, _| self.gamepad_frame(&frame, peer, &*android, &connected),
            );
        }
        self.gamepad_hub.leave(&peer.user, hub_id);
        self.tell_gamepads(&peer.user);
        // The controllers go with the window manager that read them.
        let connected = connected.into_inner().unwrap_or_else(|e| e.into_inner());
        for pad_id in connected {
            android.gamepad(GamepadEvent::Disconnected { pad_id });
        }
    }

    /// Takes one frame the window manager sent on the connection that carries the
    /// controllers. False when it closes the connection.
    fn gamepad_frame(
        &self,
        frame: &[u8],
        peer: &Peer,
        android: &dyn UserAndroid,
        connected: &Mutex<Vec<u32>>,
    ) -> bool {
        match decode(frame) {
            Ok(Envelope {
                body:
                    Some(Body::GamepadEvent(types::GamepadEvent {
                        event: Some(types::gamepad_event::Event::Inventory(inventory)),
                    })),
            }) => {
                let list = inventory
                    .controllers
                    .iter()
                    .take(crate::gamepads::MAX_PADS * 2)
                    .map(crate::gamepads::GamepadReport::from_wire)
                    .collect();
                self.gamepad_hub.report(&peer.user, list);
                self.tell_gamepads(&peer.user);
            }
            Ok(Envelope {
                body: Some(Body::GamepadEvent(event)),
            }) => {
                let Some(event) = gamepad_from_wire(event) else {
                    return true;
                };
                {
                    let mut connected = connected.lock().unwrap_or_else(|e| e.into_inner());
                    match &event {
                        GamepadEvent::Connected(info) if !connected.contains(&info.pad_id) => {
                            connected.push(info.pad_id)
                        }
                        GamepadEvent::Disconnected { pad_id } => {
                            connected.retain(|known| known != pad_id)
                        }
                        _ => {}
                    }
                }
                android.gamepad(event);
            }
            Ok(_) => {
                eprintln!(
                    "local API: a client of {} sent something other than a controller change on \
                     a connection that carries the controllers; closing its connection",
                    peer.user
                );
                return false;
            }
            Err(error) => {
                eprintln!(
                    "local API: a client of {} sent an unreadable frame on a connection that \
                     carries the controllers ({error}); dropping it",
                    peer.user
                );
            }
        }
        true
    }

    /// Answers an OpenShell request: starts the caller's Android when it is stopped and waits
    /// until it runs, opens the shell, then carries the client's input and size to it and its
    /// output and end to the client, until it ends or the client goes away (which hangs it up).
    /// Android's shell starts in one folder, so a request that names another is refused.
    fn open_shell(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        open: types::OpenShell,
    ) {
        let types::OpenShell {
            command,
            rows,
            cols,
            pty,
            folder,
            // Says what to do about a folder, and there is none.
            folder_or_home: _,
        } = open;
        let nowhere_else = if folder.is_empty() {
            Ok(())
        } else {
            let why = format!(
                "a shell of Android cannot be told to start in a folder ({folder}); open it \
                 without one"
            );
            Err((ErrorCode::UnknownRequest, why))
        };
        let opened = nowhere_else
            .and_then(|()| {
                let guest = service.guests().guest(&peer.user);
                guest.map_err(|why| (ErrorCode::Unavailable, why))
            })
            .and_then(|android| {
                wait_until_running(&*android).map_err(|why| (ErrorCode::NotRunning, why))?;
                let spec = crate::terminal::ShellSpec {
                    command,
                    rows: cell_count(rows),
                    cols: cell_count(cols),
                    pty,
                };
                self.android_parts
                    .of(&*android)
                    .open_shell(&spec)
                    .map_err(|why| (ErrorCode::Unavailable, why))
            });
        let shell = match opened {
            Ok(shell) => shell,
            Err((code, why)) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(error(code, why)),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        if let Err(why) = crate::terminal::pass(connection, shell) {
            eprintln!(
                "local API: a shell of {} cannot be carried: {why}",
                peer.user
            );
        }
    }

    /// Answers a WatchClipboard request, then passes the text and the images the client copies
    /// to its Android, and those its Android copies to the client, until the client goes away.
    /// What the client sends that is neither closes the connection; a frame that cannot be read
    /// is dropped.
    fn watch_clipboard(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
    ) {
        let watched = match service.guests().guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_clips() {
                Some(watch) => Ok((android, ClipWatch::Clips(watch))),
                None => match android.watch_clipboard() {
                    Some(watch) => Ok((android, ClipWatch::Text(watch))),
                    None => Err(error(
                        ErrorCode::Unavailable,
                        "this Android does not share its clipboard".into(),
                    )),
                },
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream::<Dsa>(
            connection,
            peer,
            "carries the clipboard",
            bell,
            |out| loop {
                match watch.try_recv() {
                    Ok(clip) => {
                        let frame = match clip {
                            Clip::Text(text) => Body::ClipboardText(types::ClipboardText { text }),
                            Clip::Image(png) => {
                                Body::ClipboardImage(types::ClipboardImage { png: png.to_vec() })
                            }
                        };
                        if !out.send(frame) {
                            return false;
                        }
                    }
                    Err(TryRecvError::Empty) => return true,
                    Err(TryRecvError::Disconnected) => return false,
                }
            },
            |frame, _| {
                match decode(&frame) {
                    Ok(Envelope {
                        body: Some(Body::ClipboardText(clip)),
                    }) => android.host_clipboard(clip.text),
                    Ok(Envelope {
                        body: Some(Body::ClipboardImage(image)),
                    }) => android.host_clipboard_image(image.png),
                    Ok(_) => {
                        eprintln!(
                            "local API: a client of {} sent something other than a clip on a \
                             connection that carries the clipboard; closing its connection",
                            peer.user
                        );
                        return false;
                    }
                    Err(error) => {
                        eprintln!(
                            "local API: a client of {} sent an unreadable frame on a connection \
                             that carries the clipboard ({error}); dropping it",
                            peer.user
                        );
                    }
                }
                true
            },
        );
    }

    /// Answers a ServeLanguageServices request, then passes the speech and spelling requests
    /// of the client's Android to it and its answers to the Android, until the client goes
    /// away. What it had not answered then fails in the Android. A frame that cannot be read is
    /// dropped; one that is no answer closes the connection.
    fn serve_language(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
    ) {
        let served = match service.guests().guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.serve_language() {
                Some(served) => Ok((android, served)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android takes no speech or spelling from the host".into(),
                )),
            },
        };
        let (android, served) = match served {
            Ok(served) => served,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_ok() {
            carry_language(connection, peer, &*android, &served);
        }
        android.language_server_gone(served.id);
    }

    /// Answers a WatchNotifications request, then passes the notifications of the client's
    /// Android to it until the client goes away. The client sends nothing more: anything it
    /// sends closes the connection, except a frame that cannot be read, which is dropped.
    fn watch_notifications(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
    ) {
        let watched = match service.guests().guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_notifications() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android does not show its notifications on the host".into(),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        // The news about updates this user's desktop has not shown yet comes with the
        // notifications: raised while it was not watching, or later, when the update service
        // rings the bell.
        let bell = Bell::new();
        watch.ring(&bell);
        android.ring_on_update_alerts(&bell);
        carry_stream::<Dsa>(
            connection,
            peer,
            "watches notifications",
            bell,
            |out| {
                for alert in android.untold_update_alerts(&peer.user) {
                    let posted = NotificationEvent::posted(alert.notification());
                    if !out.send(notification_to_wire(posted)) {
                        return false;
                    }
                    android.update_alert_told(&peer.user, &alert);
                }
                pass_on(&watch, |event| out.send(notification_to_wire(event)))
            },
            |frame, _| nothing_expected(&frame, peer, "watches notifications"),
        );
    }

    /// Answers a WatchMemory request, then sends a MemoryChanged each time what GetMemory
    /// answers may have changed, as the Android rings for it
    /// ([`UserAndroid::ring_on_memory_change`]): one for the rings that came while the last
    /// was sent. Nothing is sent, and nothing wakes, while none of it changes. The client sends
    /// nothing more: anything it sends closes the connection, except a frame that cannot be
    /// read, which is dropped.
    fn watch_memory(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
    ) {
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(error(ErrorCode::Unavailable, why)),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        android.ring_on_memory_change(&bell);
        // The first turn is the watch's start, which the client read already.
        let mut started = false;
        carry_stream::<Dsa>(
            connection,
            peer,
            "watches the memory",
            bell,
            |out| {
                if !std::mem::replace(&mut started, true) {
                    return true;
                }
                out.send(Body::MemoryChanged(types::MemoryChanged {}))
            },
            |frame, _| nothing_expected(&frame, peer, "watches the memory"),
        );
    }

    /// Answers a WatchShares request, then passes what the apps of the client's Android share
    /// to it until the client goes away. The client sends nothing more on it. A share that
    /// cannot be sent fails in Android, and Android gives back its access to the files.
    fn watch_shares(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
    ) {
        let watched = match service.guests().guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_shares() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    "this Android does not share with the host".into(),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream::<Dsa>(
            connection,
            peer,
            "watches shares",
            bell,
            |out| {
                pass_on(&watch, |request| {
                    let share_id = request.share_id;
                    if out.send(Body::ShareOffer(request.to_host_api())) {
                        return true;
                    }
                    let outcome = ShareOutcome::Failed(
                        "the desktop session that was to share it went away".into(),
                    );
                    let _ = android.end_drag(share_id, false);
                    let _ = android.share_result(share_id, &outcome);
                    false
                })
            },
            |frame, _| nothing_expected(&frame, peer, "watches shares"),
        );
    }

    /// Passes what became of a share to the caller's Android.
    fn report_share(
        &self,
        service: &HostApiService,
        peer: &Peer,
        report: types::ReportShare,
    ) -> response::Body {
        let outcome = match ShareOutcome::from_host_api(&report) {
            Ok(outcome) => outcome,
            Err(why) => return error(ErrorCode::UnknownRequest, why),
        };
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.share_result(report.share_id, &outcome) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(_)) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn uninstall_app(
        &self,
        service: &HostApiService,
        peer: &Peer,
        package: &str,
    ) -> response::Body {
        if !self.valid_app_name(package) {
            return not_a_package(package);
        }
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.uninstall_app(package) {
            Ok(outcome) => response::Body::UninstallResult(outcome.to_wire()),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes what the user did with a notification to the caller's Android.
    fn act_on_notification(
        &self,
        service: &HostApiService,
        peer: &Peer,
        act: types::ActOnNotification,
    ) -> response::Body {
        if !notifications::valid_key(&act.key) {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "a notification key is 1 to {} bytes, not {}",
                    notifications::MAX_KEY_BYTES,
                    act.key.len()
                ),
            );
        }
        let action = match types::NotificationAction::try_from(act.action) {
            Ok(types::NotificationAction::Open) => NotificationAction::Open { key: act.key },
            Ok(types::NotificationAction::Dismiss) => NotificationAction::Dismiss { key: act.key },
            Ok(types::NotificationAction::Button) => {
                if act.reply_text.chars().count() > notifications::MAX_REPLY_CHARS {
                    return error(
                        ErrorCode::UnknownRequest,
                        format!(
                            "a reply to a notification is at most {} characters",
                            notifications::MAX_REPLY_CHARS
                        ),
                    );
                }
                if act.button as usize >= notifications::MAX_BUTTONS {
                    return error(
                        ErrorCode::UnknownRequest,
                        format!(
                            "a notification has at most {} buttons, so there is no button {}",
                            notifications::MAX_BUTTONS,
                            act.button
                        ),
                    );
                }
                NotificationAction::Button {
                    key: act.key,
                    button: act.button,
                    title: act
                        .button_title
                        .chars()
                        .take(notifications::MAX_LINE_CHARS)
                        .collect(),
                    reply: act.reply_text,
                }
            }
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "the action on a notification is to open it, to dismiss it or to choose one \
                     of its buttons"
                        .into(),
                )
            }
        };
        // An update alert is the host's alone: its desktop opens the update settings on a
        // click, and Android has nothing to open or dismiss. So is a notice that Android was
        // restarted to recover its graphics, and the offer to restart it for a SIM.
        if update_alerts::is_update_key(action.key())
            || crate::compositor::frame_stall::is_recovery_key(action.key())
            || action.key() == crate::cellular::NOTICE_KEY
        {
            return response::Body::Done(types::Done {});
        }
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.notification_action(action) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// The apps that run in the background in the caller's Android and its media sessions.
    /// An Android that is not running has none.
    fn list_background(&self, service: &HostApiService, peer: &Peer) -> response::Body {
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let (apps, media) = android.background_apps();
        response::Body::BackgroundApps(background_to_wire(apps, media))
    }

    /// Answers a WatchBackgroundApps request with the apps there are now, then passes every
    /// change until the client goes away. The client sends nothing more: anything it sends
    /// closes the connection, except a frame that cannot be read, which is dropped.
    fn watch_background(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
    ) {
        let watched = match service.guests().guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => android.watch_background().ok_or_else(|| {
                error(
                    ErrorCode::Unavailable,
                    "this Android does not report the apps that run in the background".into(),
                )
            }),
        };
        let watch = match watched {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::BackgroundApps(background_to_wire(
                watch.apps,
                watch.media,
            ))),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.events.ring(&bell);
        let events = watch.events;
        carry_stream::<Dsa>(
            connection,
            peer,
            "watches the apps that run in the background",
            bell,
            |out| pass_on(&events, |event| out.send(background_event_to_wire(event))),
            |frame, _| {
                nothing_expected(&frame, peer, "watches the apps that run in the background")
            },
        );
    }

    /// Gives the caller's Android the volume the user set for one of its apps on the host.
    fn set_app_volume(
        &self,
        service: &HostApiService,
        peer: &Peer,
        set: types::SetAppVolume,
    ) -> response::Body {
        let change = match VolumeChange::from_host_api(set, crate::background::valid_package) {
            Ok(change) => change,
            Err(why) => return error(ErrorCode::UnknownRequest, why),
        };
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.set_app_volume(&change) {
            Ok(()) => response::Body::Done(types::Done {}),
            // The app went with its Android; there is nothing to set.
            Err(TaskRequestError::NotRunning(_)) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes what the user did with an app that runs in the background to the caller's
    /// Android.
    fn act_on_background(
        &self,
        service: &HostApiService,
        peer: &Peer,
        act: types::ActOnBackgroundApp,
    ) -> response::Body {
        if !background::valid_package(&act.package_name) {
            return error(
                ErrorCode::UnknownRequest,
                "the package name is not an Android package name".into(),
            );
        }
        let command = match types::BackgroundAppCommand::try_from(act.command) {
            Ok(types::BackgroundAppCommand::Open) => BackgroundCommand::Open,
            Ok(types::BackgroundAppCommand::Action) => match u32::try_from(act.action) {
                Ok(index) if (index as usize) < background::MAX_ACTIONS => {
                    BackgroundCommand::Action(index)
                }
                _ => {
                    return error(
                        ErrorCode::UnknownRequest,
                        format!(
                            "a notification has at most {} actions; there is no action {}",
                            background::MAX_ACTIONS,
                            act.action
                        ),
                    )
                }
            },
            Ok(types::BackgroundAppCommand::Stop) => BackgroundCommand::Stop,
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "an app that runs in the background can be opened, sent one of its \
                     notification's actions, or stopped"
                        .into(),
                )
            }
        };
        self.background_request(
            service,
            peer,
            BackgroundRequest::App(act.package_name, command),
        )
    }

    /// Runs a media key's command on a media session of the caller's Android.
    fn control_media(
        &self,
        service: &HostApiService,
        peer: &Peer,
        control: types::ControlMedia,
    ) -> response::Body {
        if !background::valid_package(&control.package_name) {
            return error(
                ErrorCode::UnknownRequest,
                "the package name is not an Android package name".into(),
            );
        }
        let command = match types::MediaCommand::try_from(control.command) {
            Ok(types::MediaCommand::Play) => MediaCommand::Play,
            Ok(types::MediaCommand::Pause) => MediaCommand::Pause,
            Ok(types::MediaCommand::Next) => MediaCommand::Next,
            Ok(types::MediaCommand::Previous) => MediaCommand::Previous,
            Ok(types::MediaCommand::Stop) => MediaCommand::Stop,
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "a media command is play, pause, next, previous or stop".into(),
                )
            }
        };
        self.background_request(
            service,
            peer,
            BackgroundRequest::Media(control.package_name, command),
        )
    }

    fn background_request(
        &self,
        service: &HostApiService,
        peer: &Peer,
        request: BackgroundRequest,
    ) -> response::Body {
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.background_action(request) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// What the memory of `user`'s Android is now: the guest's report, after asking it for a
    /// new one and waiting at most the service's memory wait for it, and the host's processes
    /// as the platform measures them. The wait ends as soon as the report comes: it sleeps on
    /// [`UserAndroid::ring_on_memory_change`], not on a timer.
    pub fn memory_of(&self, user: &str, android: &dyn UserAndroid) -> MemorySnapshot {
        let before = android.guest_memory().map(|report| report.age);
        let bell = Bell::new();
        android.ring_on_memory_change(&bell);
        if android.request_guest_memory().is_ok() {
            let deadline = Instant::now() + self.memory_wait;
            let mut seen = 0;
            loop {
                let now = android.guest_memory().map(|report| report.age);
                // A report younger than the one before arrived since the request.
                if now.is_some_and(|age| before.is_none_or(|age_before| age < age_before)) {
                    break;
                }
                if Instant::now() >= deadline || !bell.wait_until(&mut seen, Some(deadline)) {
                    break;
                }
            }
        }
        // Let go by the Android at its next ring.
        bell.close();
        self.last_memory_of(user, android)
    }

    /// What the memory of `user`'s Android is now, with the guest's last report as it is: what
    /// a client that follows the watch of the memory reads.
    pub fn last_memory_of(&self, user: &str, android: &dyn UserAndroid) -> MemorySnapshot {
        match &self.host_memory {
            Some(host) => MemorySnapshot::of(user, android, &**host),
            None => MemorySnapshot::new(android.guest_memory(), Default::default(), &[]),
        }
    }

    /// The caller's device identity, after replacing it with `wanted` when there is one.
    fn device_identity(
        &self,
        peer: &Peer,
        wanted: Option<types::DeviceIdentity>,
    ) -> response::Body {
        let Some((store, build)) = &self.identities else {
            return HostApiService::no_settings();
        };
        let chosen = match wanted {
            Some(wanted) => {
                match store.set(&peer.user, &crate::device_identity::from_wire(wanted)) {
                    Ok(chosen) => chosen,
                    Err(why) => return error(ErrorCode::InvalidSetting, why),
                }
            }
            None => match store.get(&peer.user) {
                Ok(chosen) => chosen,
                Err(why) => return error(ErrorCode::Unavailable, why),
            },
        };
        let computer = match &self.computer {
            Some(read) => read().identity(),
            None => crate::computer_identity::ComputerIdentity::dsa(),
        };
        let report = IdentityReport::new(&chosen, build(&peer.user).as_ref(), &computer);
        response::Body::DeviceIdentity(crate::device_identity::report_to_wire(&report))
    }

    /// Reports the Android version, after choosing `chosen` when there is one.
    pub(super) fn android_versions(
        &self,
        service: &HostApiService,
        peer: &Peer,
        chosen: Option<types::UseAndroidVersion>,
    ) -> response::Body {
        use crate::update::versions::{Channel, ChooseError};
        let Some(versions) = &self.versions else {
            return error(
                ErrorCode::Unavailable,
                "this service does not keep Android images it can update, so the Android \
                 version cannot be chosen here"
                    .into(),
            );
        };
        let report = match chosen {
            None => versions
                .report()
                .map_err(|why| error(ErrorCode::Unavailable, why)),
            Some(_) if versions.needs_administrator() && !peer.administrator => Err(error(
                ErrorCode::NotAllowed,
                "only an administrator can choose the Android version; every user of this \
                 computer runs the same one. Run the command as an administrator."
                    .into(),
            )),
            Some(chosen) => versions
                .choose(Channel::from_wire(chosen.major), chosen.erase_data)
                .map_err(|why| match why {
                    ChooseError::Unsupported(why) => error(ErrorCode::InvalidSetting, why),
                    ChooseError::DataWouldBeLost(why) => error(ErrorCode::DataWouldBeLost, why),
                    ChooseError::Store(why) => error(ErrorCode::Unavailable, why),
                })
                .inspect(|report| {
                    // A choice of the version is a setting every watch hears of.
                    service.settings_saved();
                    eprintln!(
                        "local API: {} chose Android {} (now {}, moving to {})",
                        peer.user,
                        match report.channel {
                            Channel::Latest => "latest".to_string(),
                            Channel::Major(major) => major.to_string(),
                        },
                        if report.has_image() {
                            format!("Android {}", report.android_major)
                        } else {
                            "no image".to_string()
                        },
                        report.target_major
                    )
                }),
        };
        match report {
            Ok(mut report) => {
                report.restart_pending = service
                    .guests()
                    .guest(&peer.user)
                    .ok()
                    .and_then(|android| android.restart_pending());
                response::Body::AndroidVersions(versions_to_wire(&report))
            }
            Err(body) => body,
        }
    }

    /// Restarts the caller's Android into the Android image that waits for it.
    fn restart_for_update(&self, service: &HostApiService, peer: &Peer) -> response::Body {
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.restart_for_update() {
            Ok(Some(version)) => {
                eprintln!(
                    "local API: {} asked to restart Android into {version} now",
                    peer.user
                );
                response::Body::UpdateRestart(types::UpdateRestart {
                    detail: format!(
                        "Android restarts now into Android {version}. Its app windows close; \
                         open the apps again once it has started"
                    ),
                    version,
                })
            }
            Ok(None) => response::Body::UpdateRestart(types::UpdateRestart {
                version: String::new(),
                detail: "no downloaded Android image waits: Android is not running, or it \
                         already runs the newest image"
                    .into(),
            }),
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Erases the caller's Android data: stops their Android and has the platform put a fresh
    /// data disk in place of theirs.
    fn reset_data(&self, service: &HostApiService, peer: &Peer) -> response::Body {
        let Some(reset) = &self.data_reset else {
            return error(
                ErrorCode::Unavailable,
                "this service cannot reset Android's data; update the service".into(),
            );
        };
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match crate::data_reset::reset_user_data(
            android.as_ref(),
            reset.as_ref(),
            &peer.user,
            self.data_reset_wait,
        ) {
            Ok(()) => {
                // The widgets placed on the desktop were in the old data, so where their
                // windows were is forgotten too.
                let _ = service.placements().update(&peer.user, &mut |all| {
                    all.keys().map(|widget_id| (*widget_id, None)).collect()
                });
                eprintln!(
                    "local API: {} reset their Android data; the next start boots a new disk",
                    peer.user
                );
                response::Body::Done(types::Done {})
            }
            Err(why) => {
                eprintln!(
                    "local API: resetting the Android data of {}: {why}",
                    peer.user
                );
                error(ErrorCode::Unavailable, why)
            }
        }
    }

    /// Gives the caller logd's reader connection of its own Android, put into `process`, the
    /// process the operating system named for the caller's connection: the caller reads logd
    /// itself, and nothing here reads or keeps the log. An Android whose log comes through the
    /// service, or that does not run now, is answered with no connection, and the caller reads
    /// its log with WatchLog.
    ///
    /// The connection is put into the caller's process, or passed with the answer over
    /// `connection`, which then ends: the caller needs nothing more from it.
    fn open_log_reader(
        &self,
        service: &HostApiService,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
    ) -> Option<(Box<dyn Connection>, Response)> {
        let answer = |body| Response {
            id,
            body: Some(body),
        };
        let given = |handle, passed| {
            answer(response::Body::LogReaderGiven(types::LogReaderGiven {
                handle,
                passed,
            }))
        };
        let android = match service.guests().guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return Some((connection, answer(error(ErrorCode::Unavailable, why)))),
        };
        let (Some(readers), Some(vm_id)) = (&self.log_readers, android.vm_id()) else {
            return Some((connection, given(0, false)));
        };
        match readers(&vm_id, &peer.user, connection.peer_process()) {
            Ok(None) => Some((connection, given(0, false))),
            Ok(Some(LogReader::Put(handle))) => Some((connection, given(handle, false))),
            Ok(Some(LogReader::Passed(passed))) => {
                let frame = dsa_protocol::host_api::encode(&Envelope {
                    body: Some(Body::Response(given(0, true))),
                });
                if let Err(why) = connection.send_passing(&frame, passed) {
                    eprintln!("local API: logd's reader for {}: {why}", peer.user);
                    return None;
                }
                // The connection, and what it passed with it, stays until the client has taken
                // it: until the client goes, or asks anything more, which it does only once the
                // answer came. A descriptor whose only reference is in flight may be lost on
                // some hosts while the other end receives it, so it is never left only there.
                let _ = connection.recv(None);
                None
            }
            Err(why) => {
                eprintln!("local API: logd's reader for {}: {why}", peer.user);
                let body = error(
                    ErrorCode::Unavailable,
                    format!("Android's log cannot be read: {why}"),
                );
                Some((connection, answer(body)))
            }
        }
    }

    /// Serves `body` from `peer`: one of the requests Android's part answers here, or an
    /// unknown request. Returns the connection with the answer to send on it, or `None` when
    /// a request that streams on a connection of its own kept it.
    pub(super) fn serve_host_request(
        &self,
        service: &HostApiService,
        connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        body: Option<request::Body>,
    ) -> Option<(Box<dyn Connection>, Response)> {
        let body = match body {
            Some(request::Body::WatchLog(watch)) => {
                let android = service.guests().guest(&peer.user);
                crate::guest_log_api::serve_watch_log(connection, peer, android, id, &watch);
                return None;
            }
            Some(request::Body::CollectDiagnostics(_)) => {
                let android = service.guests().guest(&peer.user);
                // Taken first, so the memory files and the guest's part are one moment's.
                let memory = android
                    .as_ref()
                    .ok()
                    .map(|android| self.memory_of(&peer.user, &**android));
                let host_files = self
                    .host_logs
                    .as_ref()
                    .map(|files| files(&peer.user))
                    .unwrap_or_default();
                crate::guest_log_api::serve_collect_diagnostics(
                    connection,
                    android,
                    id,
                    &host_files,
                    service.build(),
                    memory,
                );
                return None;
            }
            Some(request::Body::PressKeys(press)) => {
                self.serve_press_keys(service, connection, peer, id, press);
                return None;
            }
            Some(request::Body::WatchClipboard(_)) => {
                self.watch_clipboard(service, connection, peer, id);
                return None;
            }
            Some(request::Body::OpenShell(open)) => {
                self.open_shell(service, connection, peer, id, open);
                return None;
            }
            Some(request::Body::WatchGamepads(_)) => {
                self.watch_gamepads(service, connection, peer, id);
                return None;
            }
            Some(request::Body::WatchKeyMaps(_)) => {
                self.watch_key_maps(service, connection, peer, id);
                return None;
            }
            Some(request::Body::WatchGamepadList(_)) => {
                self.watch_gamepad_list(service, connection, peer, id);
                return None;
            }
            Some(request::Body::WatchNotifications(_)) => {
                self.watch_notifications(service, connection, peer, id);
                return None;
            }
            Some(request::Body::WatchMemory(_)) => {
                self.watch_memory(service, connection, peer, id);
                return None;
            }
            Some(request::Body::WatchPasskeys(_)) => {
                self.watch_passkeys(service, connection, peer, id);
                return None;
            }
            Some(request::Body::ServeLanguageServices(_)) => {
                self.serve_language(service, connection, peer, id);
                return None;
            }
            Some(request::Body::WatchShares(_)) => {
                self.watch_shares(service, connection, peer, id);
                return None;
            }
            Some(request::Body::WatchBackgroundApps(_)) => {
                self.watch_background(service, connection, peer, id);
                return None;
            }
            Some(request::Body::OpenFile(open)) => {
                self.open_file(service, connection, peer, id, open);
                return None;
            }
            Some(request::Body::SetSystemSettings(set)) => {
                match service.guests().guest(&peer.user) {
                    Err(why) => error(ErrorCode::Unavailable, why),
                    Ok(android) => {
                        let settings = SystemSettings::from_wire(&set.settings.unwrap_or_default());
                        android.set_system_settings(settings);
                        response::Body::Done(types::Done {})
                    }
                }
            }
            Some(request::Body::OpenLogReader(_)) => {
                return self.open_log_reader(service, connection, peer, id);
            }
            Some(request::Body::ResetData(_)) => self.reset_data(service, peer),
            Some(request::Body::BackupNow(_)) => self.backup_now(service, peer),
            Some(request::Body::GetBackup(_)) => self.get_backup(service, peer),
            Some(request::Body::RestoreBackup(_)) => self.restore_backup(service, peer),
            Some(request::Body::GetBackupRecoveryKey(_)) => self.backup_recovery_key(service, peer),
            Some(request::Body::SetBackupRecoveryKey(set)) => {
                self.set_backup_recovery_key(service, peer, &set.key)
            }
            Some(request::Body::SetBackup(set)) => self.set_backup(service, peer, &set),
            Some(request::Body::GetKeyProtection(_)) => self.key_protection(service, peer),
            Some(request::Body::ExportKeys(_)) => self.export_keys(service, peer),
            Some(request::Body::ImportKeys(import)) => self.import_keys(service, peer, &import),
            Some(request::Body::ReportPasskeyCeremony(report)) => {
                self.report_passkey_ceremony(service, peer, report)
            }
            Some(request::Body::GetAndroidVersions(_)) => {
                self.android_versions(service, peer, None)
            }
            Some(request::Body::UseAndroidVersion(chosen)) => {
                self.android_versions(service, peer, Some(chosen))
            }
            Some(request::Body::RestartForUpdate(_)) => self.restart_for_update(service, peer),
            Some(request::Body::GetDeviceIdentity(_)) => self.device_identity(peer, None),
            Some(request::Body::SetDeviceIdentity(set)) => {
                self.device_identity(peer, Some(set.identity.unwrap_or_default()))
            }
            Some(request::Body::GetMemory(get)) => match service.guests().guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => {
                    let memory = if get.last_report {
                        self.last_memory_of(&peer.user, &*android)
                    } else {
                        self.memory_of(&peer.user, &*android)
                    };
                    response::Body::Memory(snapshot_to_wire(&memory))
                }
            },
            Some(request::Body::GetAndroidFiles(_)) => match service.guests().guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => match android.android_files() {
                    Ok(url) => {
                        response::Body::AndroidFiles(types::AndroidFilesLocation { location: url })
                    }
                    Err(why) => {
                        eprintln!("files: Android's files for {}: {why}", peer.user);
                        error(ErrorCode::Unavailable, why)
                    }
                },
            },
            Some(request::Body::UninstallApp(uninstall)) => {
                self.uninstall_app(service, peer, &uninstall.package_name)
            }
            Some(request::Body::ListGamepads(_)) => self.gamepads(service, peer, None),
            Some(request::Body::SetGamepadAndroid(set)) => self.gamepads(service, peer, Some(set)),
            Some(request::Body::TestGamepadRumble(test)) => self.test_gamepad_rumble(peer, test),
            Some(request::Body::ListKeyMaps(_)) => self.key_maps(service, peer, None),
            Some(request::Body::SetKeyMap(set)) => {
                self.key_maps(service, peer, Some(set.map.unwrap_or_default()))
            }
            Some(request::Body::SetKeyMapLook(set)) => {
                self.key_map_look(service, peer, set.look.unwrap_or_default())
            }
            Some(request::Body::AnswerWindowKeys(answer)) => self.answer_window_keys(peer, answer),
            Some(request::Body::ActOnNotification(act)) => {
                self.act_on_notification(service, peer, act)
            }
            Some(request::Body::ReportShare(report)) => self.report_share(service, peer, report),
            Some(request::Body::SetAppVolume(set)) => self.set_app_volume(service, peer, set),
            Some(request::Body::ListBackgroundApps(_)) => self.list_background(service, peer),
            Some(request::Body::ActOnBackgroundApp(act)) => {
                self.act_on_background(service, peer, act)
            }
            Some(request::Body::ControlMedia(control)) => {
                self.control_media(service, peer, control)
            }
            _ => return Some((connection, unknown_request(id))),
        };
        Some((
            connection,
            Response {
                id,
                body: Some(body),
            },
        ))
    }
}

/// What an Android copies, as text only or as text and images.
enum ClipWatch {
    Text(Receiver<String>),
    Clips(Receiver<Clip>),
}

impl ClipWatch {
    fn try_recv(&self) -> Result<Clip, TryRecvError> {
        match self {
            ClipWatch::Text(watch) => watch.try_recv().map(Clip::Text),
            ClipWatch::Clips(watch) => watch.try_recv(),
        }
    }

    fn ring(&self, bell: &Bell) {
        match self {
            ClipWatch::Text(watch) => watch.ring(bell),
            ClipWatch::Clips(watch) => watch.ring(bell),
        }
    }
}

/// The controller change a local API message carries; `None` when it carries none.
fn gamepad_from_wire(event: types::GamepadEvent) -> Option<GamepadEvent> {
    use types::gamepad_event::Event;
    let clamp = |value: i32| value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let trigger = |value: u32| value.min(255) as u8;
    let id = |value: u32| value.min(u32::from(u16::MAX)) as u16;
    Some(match event.event? {
        Event::Connected(pad) => GamepadEvent::Connected(GamepadInfo {
            pad_id: pad.pad_id,
            name: pad.name,
            vendor_id: id(pad.vendor_id),
            product_id: id(pad.product_id),
            rumble: pad.rumble,
        }),
        Event::Disconnected(pad) => GamepadEvent::Disconnected { pad_id: pad.pad_id },
        Event::State(state) => GamepadEvent::State(GamepadState {
            pad_id: state.pad_id,
            buttons: state.buttons & crate::gamepads::buttons::ALL,
            left_x: clamp(state.left_x),
            left_y: clamp(state.left_y),
            right_x: clamp(state.right_x),
            right_y: clamp(state.right_y),
            left_trigger: trigger(state.left_trigger),
            right_trigger: trigger(state.right_trigger),
        }),
        // The list for the Games page, which the connection takes apart.
        Event::Inventory(_) => return None,
    })
}

/// Carries the speech and spelling of `android` between it and the client on `connection`,
/// until either goes away.
fn carry_language(
    connection: Box<dyn Connection>,
    peer: &Peer,
    android: &dyn UserAndroid,
    served: &crate::language::relay::Served,
) {
    let bell = Bell::new();
    served.requests.ring(&bell);
    carry_stream::<Dsa>(
        connection,
        peer,
        "serves speech and spelling",
        bell,
        |out| {
            pass_on(&served.requests, |request| {
                out.send(Body::LanguageServiceFrame(types::LanguageServiceFrame {
                    control: dsa_protocol::encode(&request),
                }))
            })
        },
        |frame, _| {
            let carried = match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::LanguageServiceFrame(frame)),
                }) => dsa_protocol::decode(&frame.control).map_err(|e| e.to_string()),
                Ok(_) => {
                    eprintln!(
                        "local API: a client of {} sent something other than speech or spelling \
                         on a connection that serves them; closing its connection",
                        peer.user
                    );
                    return false;
                }
                Err(error) => Err(error.to_string()),
            };
            match carried {
                Ok(envelope) => {
                    if let Err(why) = android.language_answer(served.id, envelope) {
                        eprintln!(
                            "local API: a client of {} sent what Android did not ask for \
                             ({why}); closing its connection",
                            peer.user
                        );
                        return false;
                    }
                }
                Err(why) => eprintln!(
                    "local API: a client of {} sent an unreadable frame on a connection that \
                     serves speech and spelling ({why}); dropping it",
                    peer.user
                ),
            }
            true
        },
    );
}

/// How long the service waits for the next piece of a file a client sends. A client reads
/// the file before it starts, so a gap this long means it is stuck or gone.
const FILE_CHUNK_WAIT: Duration = Duration::from_secs(30);

fn versions_to_wire(report: &crate::update::versions::VersionReport) -> types::AndroidVersions {
    types::AndroidVersions {
        version: report.version.clone(),
        android_major: report.android_major,
        build: report.build,
        build_id: report.build_id.clone().unwrap_or_default(),
        security_patch: report.security_patch.clone().unwrap_or_default(),
        chosen_major: report.channel.to_wire(),
        supported_majors: report.supported_majors.clone(),
        target_major: report.target_major,
        on_trial: report.on_trial,
        notice: report.notice.clone().unwrap_or_default(),
        restart_pending: report.restart_pending.clone().unwrap_or_default(),
    }
}

fn background_app_to_wire(app: BackgroundApp) -> types::BackgroundApp {
    types::BackgroundApp {
        package_name: app.package_name,
        app_label: app.app_label,
        icon_png: app.icon_png,
        title: app.title,
        text: app.text,
        actions: app.actions,
    }
}

fn media_to_wire(session: MediaSession) -> types::MediaSession {
    let playback = match session.playback {
        Playback::Stopped => types::MediaPlayback::Stopped,
        Playback::Playing => types::MediaPlayback::Playing,
        Playback::Paused => types::MediaPlayback::Paused,
    };
    types::MediaSession {
        package_name: session.package_name,
        app_label: session.app_label,
        title: session.title,
        artist: session.artist,
        album: session.album,
        art_png: session.art_png,
        playback: playback as i32,
        can_play: session.can_play,
        can_pause: session.can_pause,
        can_next: session.can_next,
        can_previous: session.can_previous,
    }
}

fn background_to_wire(apps: Vec<BackgroundApp>, media: Vec<MediaSession>) -> types::BackgroundApps {
    types::BackgroundApps {
        apps: apps.into_iter().map(background_app_to_wire).collect(),
        media: media.into_iter().map(media_to_wire).collect(),
    }
}

fn background_event_to_wire(event: BackgroundEvent) -> Body {
    use types::background_app_event::Body as Event;
    let body = match event {
        BackgroundEvent::App(app) => Event::App(background_app_to_wire(app)),
        BackgroundEvent::AppRemoved { package_name } => {
            Event::AppRemoved(types::BackgroundAppRemoved { package_name })
        }
        BackgroundEvent::Media(session) => Event::Media(media_to_wire(session)),
        BackgroundEvent::MediaRemoved { package_name } => {
            Event::MediaRemoved(types::MediaSessionRemoved { package_name })
        }
    };
    Body::BackgroundAppEvent(types::BackgroundAppEvent { body: Some(body) })
}

fn notification_to_wire(event: NotificationEvent) -> Body {
    match event {
        NotificationEvent::Posted(n) => Body::Notification(types::Notification {
            key: n.key,
            package_name: n.package_name,
            app_label: n.app_label,
            title: n.title,
            text: n.text,
            icon_png: n.icon_png,
            importance: n.importance,
            high_priority: n.high_priority,
            clearable: n.clearable,
            when_millis: n.when_millis,
            buttons: n
                .buttons
                .into_iter()
                .map(|b| types::NotificationButton {
                    title: b.title,
                    reply: b.reply,
                    reply_label: b.reply_label,
                    reply_choices: b.reply_choices,
                    reply_choices_only: b.reply_choices_only,
                    semantic_action: b.semantic_action,
                })
                .collect(),
            progress: n.progress.map_or(0, |p| p.value),
            progress_max: n.progress.map_or(0, |p| p.max),
            progress_indeterminate: n.progress.is_some_and(|p| p.indeterminate),
            app_icon_png: n.app_icon_png,
            sub_text: n.sub_text,
            alert_once: n.alert_once,
            group: n.group,
            group_title: n.group_title,
            picture_jpeg: n.picture_jpeg,
            icon_is_person: n.icon_is_person,
            ongoing: n.ongoing,
            silenced: n.silenced,
            category: n.category,
        }),
        NotificationEvent::Removed { key } => {
            Body::NotificationRemoved(types::NotificationRemoved { key })
        }
    }
}

/// A user's Android as the shared core's shell start needs it.
struct AndroidToWake<'a>(&'a dyn UserAndroid);

impl crate::terminal::GuestToWake for AndroidToWake<'_> {
    fn state(&self) -> crate::session::SessionState {
        self.0.state()
    }
    fn start(&self) {
        self.0.start_because("a shell for the host's terminal");
    }
    fn ring_on_change(&self, bell: &Bell) {
        self.0.ring_on_status_change(bell);
    }
    fn last_reason(&self) -> Option<String> {
        self.0.last_reason()
    }
}

/// Starts `android` when it is stopped, and waits until it runs.
fn wait_until_running(android: &dyn UserAndroid) -> Result<(), String> {
    crate::terminal::wait_until_running(&AndroidToWake(android), crate::terminal::START_WAIT)
}
