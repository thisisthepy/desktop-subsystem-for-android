//! The session bus's notification service (`org.freedesktop.Notifications`), which every
//! Linux desktop runs.

use std::collections::HashMap;
use std::path::PathBuf;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::Value;

use super::notifications::Notify;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// What the service says the user did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    ActionInvoked {
        id: u32,
        action: String,
    },
    Closed {
        id: u32,
        reason: u32,
    },
    /// The user sent `text` in the inline reply field (`NotificationReplied`), on a service
    /// that offers one.
    Replied {
        id: u32,
        text: String,
    },
}

/// A connection to the notification service.
pub struct Notifier {
    connection: Connection,
    /// Where a notification's icon is written for the service to read.
    icons: PathBuf,
}

impl Notifier {
    pub fn connect(icons: PathBuf) -> Result<Notifier, String> {
        let connection = Connection::session()
            .map_err(|error| format!("cannot reach the session bus: {error}"))?;
        Ok(Notifier { connection, icons })
    }

    /// Whether the service offers an inline reply field (the `inline-reply` capability).
    /// False when it cannot be asked.
    pub fn offers_inline_reply(&self) -> bool {
        self.connection
            .call_method(Some(SERVICE), PATH, Some(SERVICE), "GetCapabilities", &())
            .ok()
            .and_then(|reply| reply.body().deserialize::<Vec<String>>().ok())
            .is_some_and(|capabilities| {
                capabilities
                    .iter()
                    .any(|capability| capability == super::notifications::INLINE_REPLY)
            })
    }

    /// Shows a notification; returns the number the service gave it.
    pub fn notify(&self, notify: &Notify, icon_png: &[u8]) -> Result<u32, String> {
        let mut hints: HashMap<&str, Value> = HashMap::new();
        hints.insert("urgency", Value::from(notify.urgency));
        hints.insert("desktop-entry", Value::from(notify.desktop_entry.as_str()));
        if let Some(percent) = notify.progress {
            hints.insert("value", Value::from(i32::from(percent)));
        }
        if notify.resident {
            hints.insert("resident", Value::from(true));
        }
        if notify.quiet {
            hints.insert("suppress-sound", Value::from(true));
        }
        // The notification's own picture (a contact, an album) is its image. The app's icon
        // in the header comes from the app's launcher entry (`desktop-entry`), whose icon is
        // the app's own as its launcher draws it, so the `app_icon` argument stays empty: a
        // service that heads the notification with `app_icon` would otherwise show the
        // picture in place of the app.
        let icon = if icon_png.is_empty() {
            String::new()
        } else {
            let path = self.icons.join(format!("{}.png", notify.desktop_entry));
            let _ = std::fs::create_dir_all(&self.icons);
            match std::fs::write(&path, icon_png) {
                Ok(()) => path.to_string_lossy().into_owned(),
                Err(_) => String::new(),
            }
        };
        if !icon.is_empty() {
            hints.insert("image-path", Value::from(icon.as_str()));
        }
        if !notify.reply_placeholder.is_empty() {
            hints.insert(
                "x-kde-reply-placeholder-text",
                Value::from(notify.reply_placeholder.as_str()),
            );
        }
        let actions: Vec<&str> = notify.actions.iter().map(String::as_str).collect();
        let reply = self
            .connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(SERVICE),
                "Notify",
                &(
                    notify.app_name.as_str(),
                    notify.replaces_id,
                    "",
                    notify.summary.as_str(),
                    notify.body.as_str(),
                    actions,
                    hints,
                    -1i32,
                ),
            )
            .map_err(|error| format!("the notification service refused it: {error}"))?;
        reply
            .body()
            .deserialize::<u32>()
            .map_err(|error| format!("the notification service answered oddly: {error}"))
    }

    /// Closes the notification numbered `id`.
    pub fn close(&self, id: u32) {
        let _ = self.connection.call_method(
            Some(SERVICE),
            PATH,
            Some(SERVICE),
            "CloseNotification",
            &(id,),
        );
    }

    /// Calls `each` with what the user does with the notifications, until the connection
    /// ends.
    pub fn watch(&self, mut each: impl FnMut(Signal)) -> Result<(), String> {
        let proxy = Proxy::new(&self.connection, SERVICE, PATH, SERVICE)
            .map_err(|error| format!("cannot watch the notification service: {error}"))?;
        let signals = proxy
            .receive_all_signals()
            .map_err(|error| format!("cannot watch the notification service: {error}"))?;
        for message in signals {
            let header = message.header();
            let Some(member) = header.member() else {
                continue;
            };
            match member.as_str() {
                "ActionInvoked" => {
                    if let Ok((id, action)) = message.body().deserialize::<(u32, String)>() {
                        each(Signal::ActionInvoked { id, action });
                    }
                }
                "NotificationClosed" => {
                    if let Ok((id, reason)) = message.body().deserialize::<(u32, u32)>() {
                        each(Signal::Closed { id, reason });
                    }
                }
                "NotificationReplied" => {
                    if let Ok((id, text)) = message.body().deserialize::<(u32, String)>() {
                        each(Signal::Replied { id, text });
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
