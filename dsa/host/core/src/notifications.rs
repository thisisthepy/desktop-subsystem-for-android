//! The notifications of a user's Android, as the host shows them.
//!
//! The guest's agent forwards each notification a person would see, with its key. The host
//! shows it in its own notification centre, replaces it when a notification with the same key
//! comes again, and removes it when the guest says it is gone. What the user does with it on
//! the host goes back to the guest by key: a click opens it, a dismissal cancels it, and a
//! choice of one of its action buttons runs that action in the guest, with the reply the user
//! wrote when the button takes one. So a person who uses a keyboard or a screen reader acts on
//! a notification from the host's notification centre, as they would in Android's shade.
//!
//! A notification from the guest is checked before it goes on ([`checked`]): one without a
//! key, or with a key, text or icon past the limits here, is cut down or dropped, so a bad
//! guest can neither crash the host nor make it hold more than a bounded amount per
//! notification. How many reach the host is limited too ([`RateLimit`]).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dsa_protocol::control;

/// The longest key the host keeps, in bytes. Android's keys are a few dozen bytes: the user,
/// the package, the id and the tag.
pub const MAX_KEY_BYTES: usize = 512;

/// The longest title, app name or package the host keeps, in characters. A longer one is cut;
/// a notification centre shows one line of it.
pub const MAX_LINE_CHARS: usize = 256;

/// The longest body the host keeps, in characters. A longer one is cut; a notification
/// centre shows a few lines of it.
pub const MAX_TEXT_CHARS: usize = 4096;

/// The largest big picture the host takes, in bytes of JPEG. The agent draws it at most 720
/// pixels on a side, the width a notification centre gives it at 200 %; a larger one is left
/// out and the notification still shows.
pub const MAX_PICTURE_BYTES: usize = 512 * 1024;

/// The largest icon the host takes, in bytes of PNG. The agent draws icons at 96 pixels on a
/// side, which takes far less; a larger icon is left out and the notification still shows.
pub const MAX_ICON_BYTES: usize = 64 * 1024;

/// The most action buttons the host keeps of one notification. Android shows three; a Windows
/// toast takes five. The rest are left out, so the buttons kept keep their places.
pub const MAX_BUTTONS: usize = 5;

/// The most replies a button offers to pick from that the host keeps.
pub const MAX_CHOICES: usize = 5;

/// The longest reply the host passes to the guest, in characters.
pub const MAX_REPLY_CHARS: usize = 4096;

/// One action button of a notification ("Reply", "Mark as read").
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct NotificationButton {
    pub title: String,
    /// Whether it takes a reply the user writes or picks.
    pub reply: bool,
    /// The words the reply field shows while it is empty; empty for none.
    pub reply_label: String,
    /// The replies offered to pick from; empty for none.
    pub reply_choices: Vec<String>,
    /// True when the reply must be one of `reply_choices`.
    pub reply_choices_only: bool,
    /// What it does, as Android numbers it (1 reply, 2 mark as read, 4 delete, ...); 0 for
    /// none said.
    pub semantic_action: i32,
}

/// Android's number for an action that deletes what the notification is about.
pub const SEMANTIC_ACTION_DELETE: i32 = 4;

/// One notification of the guest.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notification {
    /// Android's key: unique in the guest while it is posted.
    pub key: String,
    pub package_name: String,
    pub app_label: String,
    pub title: String,
    pub text: String,
    /// A PNG image; empty for none.
    pub icon_png: Vec<u8>,
    /// As Android numbers it: 1 minimum, 2 low, 3 default, 4 high.
    pub importance: i32,
    pub high_priority: bool,
    /// Whether the user may dismiss it.
    pub clearable: bool,
    pub when_millis: i64,
    /// Its action buttons, in the app's order, at most [`MAX_BUTTONS`].
    pub buttons: Vec<NotificationButton>,
    /// How far its work has come; `None` when it shows no progress.
    pub progress: Option<Progress>,
    /// The app's own icon, a PNG image, for the host to show the app by; empty for none.
    /// `icon_png` is the notification's own large icon only.
    pub app_icon_png: Vec<u8>,
    /// The line Android shows beside the app's name (an account); empty for none.
    pub sub_text: String,
    /// A new version of it replaces the old one without a sound or a pop-up.
    pub alert_once: bool,
    /// The app's group of notifications and the group's title; empty for none.
    pub group: String,
    pub group_title: String,
    /// A big picture, a JPEG image; empty for none.
    pub picture_jpeg: Vec<u8>,
    /// Whether `icon_png` is a person's picture, which is shown round.
    pub icon_is_person: bool,
    /// Whether the app keeps it until its work ends.
    pub ongoing: bool,
    /// Whether Android's Do Not Disturb holds it back: no sound and no pop-up.
    pub silenced: bool,
    /// What it is about, as Android names it ("call", "alarm", "msg"); empty for none.
    pub category: String,
}

/// How far a notification's work has come (a download, an install).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// `value` of `max`, with `0 <= value <= max`; both 0 when indeterminate.
    pub value: i32,
    pub max: i32,
    /// The work goes on with no known end.
    pub indeterminate: bool,
}

impl Progress {
    /// The progress Android's fields describe, or `None` when they describe none: no
    /// maximum, and not indeterminate. A value past the ends is held to them.
    pub fn of(value: i32, max: i32, indeterminate: bool) -> Option<Progress> {
        if indeterminate {
            return Some(Progress {
                value: 0,
                max: 0,
                indeterminate: true,
            });
        }
        if max <= 0 {
            return None;
        }
        Some(Progress {
            value: value.clamp(0, max),
            max,
            indeterminate: false,
        })
    }

    /// The part done, from 0.0 to 1.0; `None` when indeterminate.
    pub fn fraction(&self) -> Option<f64> {
        (!self.indeterminate).then(|| f64::from(self.value) / f64::from(self.max))
    }

    /// The part done in whole percent, rounded down, so 100 shows only when it is done.
    pub fn percent(&self) -> Option<u8> {
        (!self.indeterminate).then(|| (i64::from(self.value) * 100 / i64::from(self.max)) as u8)
    }
}

/// A change to the guest's notifications, as a watcher hears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationEvent {
    /// A notification is new, or replaces the one with its key. Boxed, as a notification is
    /// far larger than a removal and most events of a busy watch are small.
    Posted(Box<Notification>),
    /// The notification with this key is gone.
    Removed { key: String },
}

impl NotificationEvent {
    /// The event that `notification` is new, or replaces the one with its key.
    pub fn posted(notification: Notification) -> NotificationEvent {
        NotificationEvent::Posted(Box::new(notification))
    }
}

/// What the user did with a notification on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationAction {
    /// Clicked it: the guest opens it.
    Open { key: String },
    /// Dismissed it: the guest cancels it, unless it may not be dismissed.
    Dismiss { key: String },
    /// Chose its action button at place `button` in [`Notification::buttons`], whose title
    /// is `title`, with the reply the user wrote or picked (empty for a button that takes
    /// none): the guest runs that action.
    Button {
        key: String,
        button: u32,
        title: String,
        reply: String,
    },
}

impl NotificationAction {
    pub fn key(&self) -> &str {
        match self {
            NotificationAction::Open { key }
            | NotificationAction::Dismiss { key }
            | NotificationAction::Button { key, .. } => key,
        }
    }
}

/// The buttons the guest sent, cut to the limits here. Only the first [`MAX_BUTTONS`] are
/// kept, so every one kept keeps its place, which is how the guest finds it again.
fn checked_buttons(buttons: Vec<control::NotificationButton>) -> Vec<NotificationButton> {
    buttons
        .into_iter()
        .take(MAX_BUTTONS)
        .map(|button| NotificationButton {
            title: cut(button.title, MAX_LINE_CHARS),
            reply: button.reply,
            reply_label: cut(button.reply_label, MAX_LINE_CHARS),
            reply_choices: button
                .reply_choices
                .into_iter()
                .take(MAX_CHOICES)
                .map(|choice| cut(choice, MAX_LINE_CHARS))
                .collect(),
            reply_choices_only: button.reply_choices_only,
            semantic_action: button.semantic_action,
        })
        .collect()
}

/// A reply cut to [`MAX_REPLY_CHARS`].
pub fn cut_reply(reply: String) -> String {
    cut(reply, MAX_REPLY_CHARS)
}

fn cut(text: String, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text;
    }
    text.chars().take(chars).collect()
}

/// What the keys of the host's own notifications start with, such as the offer to run an app
/// as ARM. A guest's keys start with its user ID, so a guest can never post one of these.
pub const HOST_KEY_PREFIX: &str = "dsa:";

/// Whether `key` is one the host keeps: not empty, and not longer than [`MAX_KEY_BYTES`].
pub fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_BYTES
}

/// The notification the guest sent, cut to the limits here, or why it is dropped.
pub fn checked(message: control::GuestNotification) -> Result<Notification, String> {
    if !valid_key(&message.key) {
        return Err(format!(
            "a key of {} bytes; keys are 1 to {MAX_KEY_BYTES} bytes",
            message.key.len()
        ));
    }
    if message.key.starts_with(HOST_KEY_PREFIX) {
        return Err(format!(
            "a key that starts with {HOST_KEY_PREFIX:?}, which only the host's own notifications \
             have"
        ));
    }
    let icon_png = if message.icon_png.len() > MAX_ICON_BYTES {
        eprintln!(
            "notifications: left out an icon of {} bytes from {}; icons are at most {MAX_ICON_BYTES}",
            message.icon_png.len(),
            message.package_name
        );
        Vec::new()
    } else {
        message.icon_png
    };
    Ok(Notification {
        key: message.key,
        package_name: cut(message.package_name, MAX_LINE_CHARS),
        app_label: cut(message.app_label, MAX_LINE_CHARS),
        title: cut(message.title, MAX_LINE_CHARS),
        text: cut(message.text, MAX_TEXT_CHARS),
        icon_png,
        importance: message.importance.clamp(0, 5),
        high_priority: message.high_priority,
        clearable: message.clearable,
        when_millis: message.when_millis,
        buttons: checked_buttons(message.buttons),
        progress: Progress::of(
            message.progress,
            message.progress_max,
            message.progress_indeterminate,
        ),
        app_icon_png: if message.app_icon_png.len() > MAX_ICON_BYTES {
            Vec::new()
        } else {
            message.app_icon_png
        },
        sub_text: cut(message.sub_text, MAX_LINE_CHARS),
        alert_once: message.alert_once,
        group: cut(message.group, MAX_LINE_CHARS),
        group_title: cut(message.group_title, MAX_LINE_CHARS),
        picture_jpeg: if message.picture_jpeg.len() > MAX_PICTURE_BYTES
            || !message.picture_jpeg.starts_with(&[0xFF, 0xD8])
        {
            Vec::new()
        } else {
            message.picture_jpeg
        },
        icon_is_person: message.icon_is_person,
        ongoing: message.ongoing,
        silenced: message.silenced,
        category: cut(message.category, MAX_LINE_CHARS),
    })
}

/// The product's name as a notification names who brought it, the way a notification centre
/// shows the program between an app and the user. It is a name, so it is the same in every
/// language; the trademark sign marks Android's name the first time a person sees it there.
pub const ATTRIBUTION: &str = "Desktop Subsystem for Android\u{2122}";

/// The line that says who brought the notification: Android's sub text (an account) when the
/// app gave one, then the product's name.
pub fn attribution(notification: &Notification) -> String {
    let sub = notification.sub_text.trim();
    if sub.is_empty() {
        ATTRIBUTION.to_string()
    } else {
        format!("{sub} \u{00B7} {ATTRIBUTION}")
    }
}

/// The title a notification is shown with: its own, else its app's name, else its package.
pub fn shown_title(notification: &Notification) -> &str {
    if !notification.title.trim().is_empty() {
        &notification.title
    } else if !notification.app_label.trim().is_empty() {
        &notification.app_label
    } else {
        &notification.package_name
    }
}

/// The words beside a progress bar: the notification's text ("36 seconds left"), which
/// Android shows under the bar too.
pub fn progress_status(notification: &Notification) -> &str {
    notification.text.trim()
}

/// The progress as words, for a notification centre that draws no bar: "28%", or nothing for
/// work with no known end, whose text already says what goes on.
pub fn progress_text(progress: &Progress) -> String {
    progress
        .percent()
        .map(|percent| format!("{percent}%"))
        .unwrap_or_default()
}

/// The body for a notification centre that has no progress bar: the text, with the progress
/// after it ("36 seconds left \u{00B7} 28%").
pub fn body_with_progress(notification: &Notification) -> String {
    let Some(progress) = &notification.progress else {
        return notification.text.clone();
    };
    let percent = progress_text(progress);
    match (notification.text.trim().is_empty(), percent.is_empty()) {
        (_, true) => notification.text.clone(),
        (true, false) => percent,
        (false, false) => format!("{} \u{00B7} {percent}", notification.text.trim()),
    }
}

/// Whether `next`, which replaces `shown`, should sound and pop up, as Android decides for a
/// notification posted again: not when Do Not Disturb holds it back, not when its app asked
/// for it to alert only once, and not when only its progress moved, which Android redraws in
/// place, or only the title of its group, which comes when the group's summary does. A
/// notification shown for the first time alerts unless Do Not Disturb holds it.
pub fn alerts(shown: Option<&Notification>, next: &Notification) -> bool {
    if next.silenced {
        return false;
    }
    let Some(shown) = shown else {
        return true;
    };
    if next.alert_once {
        return false;
    }
    // Ongoing work (a download, an install) is one notification that alerts once, when it
    // starts: every later version, whatever changed, is the same work moving on.
    if is_ongoing_work(shown) && is_ongoing_work(next) {
        return false;
    }
    let calm = |n: &Notification| Notification {
        group_title: String::new(),
        ..n.clone()
    };
    let (before, after) = (calm(shown), calm(next));
    if moves_in_place(&before, &after) {
        return false;
    }
    // Only the group's title came: nothing else the person sees changed.
    !(before == after && shown.group_title != next.group_title)
}

/// Whether `notification` is ongoing work with a bar (a download, an install, an upload),
/// which the host shows as one notification moved in place, as WSA showed the Play Store's
/// install, until the work is cancelled or done.
pub fn is_ongoing_work(notification: &Notification) -> bool {
    notification.ongoing && notification.progress.is_some()
}

/// Whether `next` differs from `shown` only in its progress, its title and the words beside
/// the bar, so the host may change those in the notification it shows instead of showing a
/// new one.
pub fn moves_in_place(shown: &Notification, next: &Notification) -> bool {
    if shown.progress.is_none() || next.progress.is_none() {
        return false;
    }
    let same = |n: &Notification| Notification {
        progress: None,
        title: String::new(),
        text: String::new(),
        when_millis: 0,
        ..n.clone()
    };
    same(shown) == same(next)
}

/// The words on the button that opens Android's settings of the app's notifications, as
/// WSA's notifications had it, in `language`.
pub fn manage_label(language: crate::ui_language::UiLanguage) -> &'static str {
    use crate::ui_language::UiLanguage;
    match language {
        UiLanguage::English => "Manage notifications",
        UiLanguage::Korean => "알림 관리",
        UiLanguage::Japanese => "通知の管理",
        UiLanguage::ChineseSimplified => "管理通知",
        UiLanguage::ChineseTraditional => "管理通知",
        UiLanguage::Spanish => "Administrar notificaciones",
        UiLanguage::French => "Gérer les notifications",
        UiLanguage::German => "Benachrichtigungen verwalten",
        UiLanguage::PortugueseBrazil => "Gerenciar notificações",
        UiLanguage::Russian => "Управление уведомлениями",
        UiLanguage::Italian => "Gestisci notifiche",
        UiLanguage::Vietnamese => "Quản lý thông báo",
        UiLanguage::Indonesian => "Kelola notifikasi",
        UiLanguage::Turkish => "Bildirimleri yönet",
    }
}

/// Whether a notification of the user's Android gets the button that opens its app's
/// notification settings: one of an app (not DSA's own news), with room left beside the
/// app's own buttons.
pub fn offers_settings(notification: &Notification) -> bool {
    !notification.key.starts_with(HOST_KEY_PREFIX)
        && !notification.package_name.is_empty()
        && notification
            .buttons
            .iter()
            .filter(|button| !button.title.trim().is_empty())
            .count()
            < MAX_BUTTONS
}

/// The moment `millis` since the Unix epoch as an ISO 8601 time in UTC
/// ("2026-12-14T09:30:00Z"), as a notification centre takes the time a notification was
/// posted; `None` for no time (0 or before 1970).
pub fn iso_time(millis: i64) -> Option<String> {
    if millis <= 0 {
        return None;
    }
    let secs = millis / 1000;
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    ))
}

/// How many notifications reach the host at once before the rest wait.
pub const BURST: u32 = 10;

/// How often one more may go once the burst is spent.
pub const REFILL: Duration = Duration::from_millis(500);

/// The most notifications that wait for their turn. Past that, the newest is dropped.
pub const MAX_WAITING: usize = 64;

/// Limits how many notifications reach the host.
///
/// An app that posts in a loop, by a bug or on purpose, would otherwise cover the user's
/// screen with notifications, fill the notification centre, and keep the host busy drawing
/// them. Notifications up to [`BURST`] go at once; after that one goes every [`REFILL`]. The
/// ones that wait are kept by key, so a notification an app updates many times while it
/// waits (a download's progress) goes once, in its latest form. A removal never waits: it
/// takes a notification away, and drops a waiting one with its key.
#[derive(Debug)]
pub struct RateLimit {
    tokens: u32,
    refilled: Instant,
    waiting: Vec<String>,
    latest: HashMap<String, Notification>,
}

impl RateLimit {
    pub fn new(now: Instant) -> RateLimit {
        RateLimit {
            tokens: BURST,
            refilled: now,
            waiting: Vec::new(),
            latest: HashMap::new(),
        }
    }

    fn refill(&mut self, now: Instant) {
        while self.tokens < BURST && now.duration_since(self.refilled) >= REFILL {
            self.tokens += 1;
            self.refilled += REFILL;
        }
        if self.tokens == BURST {
            self.refilled = now;
        }
    }

    /// Takes a notification: `Some` when it may go now, `None` when it waits or is dropped.
    pub fn offer(&mut self, notification: Notification, now: Instant) -> Option<Notification> {
        self.refill(now);
        if let Some(waiting) = self.latest.get_mut(&notification.key) {
            *waiting = notification;
            return None;
        }
        if self.waiting.is_empty() && self.tokens > 0 {
            self.tokens -= 1;
            return Some(notification);
        }
        if self.waiting.len() >= MAX_WAITING {
            eprintln!(
                "notifications: dropped one from {}: {MAX_WAITING} are already waiting their turn",
                notification.package_name
            );
            return None;
        }
        self.waiting.push(notification.key.clone());
        self.latest.insert(notification.key.clone(), notification);
        None
    }

    /// Drops the waiting notification with `key`. True when one was waiting.
    pub fn remove(&mut self, key: &str) -> bool {
        if self.latest.remove(key).is_some() {
            self.waiting.retain(|waiting| waiting != key);
            true
        } else {
            false
        }
    }

    /// The waiting notifications whose turn has come, oldest first.
    pub fn due(&mut self, now: Instant) -> Vec<Notification> {
        self.refill(now);
        let mut due = Vec::new();
        while self.tokens > 0 && !self.waiting.is_empty() {
            let key = self.waiting.remove(0);
            if let Some(notification) = self.latest.remove(&key) {
                self.tokens -= 1;
                due.push(notification);
            }
        }
        due
    }

    /// When [`RateLimit::due`] next has a notification to hand on: `None` while none waits.
    pub fn next_due(&self) -> Option<Instant> {
        if self.waiting.is_empty() {
            None
        } else if self.tokens > 0 {
            Some(self.refilled)
        } else {
            self.refilled.checked_add(REFILL)
        }
    }

    /// Forgets every waiting notification, as when the guest stops.
    pub fn clear(&mut self) {
        self.waiting.clear();
        self.latest.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(key: &str, title: &str) -> Notification {
        Notification {
            key: key.into(),
            title: title.into(),
            ..Notification::default()
        }
    }

    #[test]
    fn fr25_a_guest_cannot_post_a_notification_with_a_key_of_the_hosts_own() {
        let message = |key: &str| control::GuestNotification {
            key: key.into(),
            title: "Install again".into(),
            ..Default::default()
        };
        assert!(checked(message("dsa:run-as-arm:offer:com.example.game")).is_err());
        assert!(checked(message("0|com.example.game|1|null|10100")).is_ok());
    }

    fn download(value: i32, text: &str) -> Notification {
        Notification {
            key: "0|com.android.vending|1|null|10050".into(),
            package_name: "com.android.vending".into(),
            app_label: "Google Play Store".into(),
            title: "Game".into(),
            text: text.into(),
            progress: Progress::of(value, 100, false),
            buttons: vec![NotificationButton {
                title: "Cancel".into(),
                ..NotificationButton::default()
            }],
            ..Notification::default()
        }
    }

    #[test]
    fn fr8_progress_carries_from_the_guest_and_is_held_to_its_ends() {
        let kept = checked(control::GuestNotification {
            key: "0|com.android.vending|1|null|10050".into(),
            progress: 28,
            progress_max: 100,
            ..Default::default()
        })
        .expect("kept");
        let progress = kept.progress.expect("progress");
        assert_eq!(progress.percent(), Some(28));
        assert_eq!(progress_text(&progress), "28%");
        assert_eq!(Progress::of(150, 100, false).unwrap().value, 100);
        assert_eq!(Progress::of(5, 0, false), None);
        let spinning = Progress::of(0, 0, true).unwrap();
        assert!(spinning.indeterminate);
        assert_eq!(spinning.fraction(), None);
        assert_eq!(progress_text(&spinning), "");
    }

    #[test]
    fn fr8_a_progress_update_moves_the_bar_without_alerting_again() {
        let first = download(10, "1 minute left");
        let next = download(28, "36 seconds left");
        assert!(alerts(None, &first));
        assert!(moves_in_place(&first, &next));
        assert!(!alerts(Some(&first), &next));
        let renamed = Notification {
            title: "Other".into(),
            ..next.clone()
        };
        // A new title moves in place too: it is bound like the bar.
        assert!(moves_in_place(&first, &renamed));
        let renamed = Notification {
            buttons: Vec::new(),
            ..renamed
        };
        assert!(!moves_in_place(&first, &renamed));
        assert!(alerts(Some(&first), &renamed));
        let once = Notification {
            alert_once: true,
            ..renamed
        };
        assert!(!alerts(Some(&first), &once));
        // The group's title arriving with its summary changes nothing the person hears.
        let titled = Notification {
            group: "g".into(),
            group_title: "Family".into(),
            ..first.clone()
        };
        let untitled = Notification {
            group_title: String::new(),
            ..titled.clone()
        };
        assert!(!alerts(Some(&untitled), &titled));
        // An app that posts the same message again alerts again, as in Android.
        let message = Notification {
            progress: None,
            ..untitled
        };
        assert!(alerts(Some(&message), &message));
        assert_eq!(body_with_progress(&next), "36 seconds left \u{00B7} 28%");
    }

    #[test]
    fn fr8_ongoing_work_is_one_toast_that_never_alerts_again() {
        let work = |value: i32, title: &str, buttons: &[&str]| Notification {
            ongoing: true,
            title: title.into(),
            buttons: buttons
                .iter()
                .map(|title| NotificationButton {
                    title: (*title).into(),
                    ..NotificationButton::default()
                })
                .collect(),
            ..download(value, "")
        };
        let started = work(0, "Downloading Game", &["Cancel"]);
        assert!(is_ongoing_work(&started));
        // It alerts once, when it starts.
        assert!(alerts(None, &started));
        // Whatever changes after, it never alerts again: the title, the buttons, a bar that
        // stops knowing its end.
        let installing = work(60, "Installing Game", &[]);
        assert!(!alerts(Some(&started), &installing));
        let waiting = Notification {
            progress: Progress::of(0, 0, true),
            ..installing.clone()
        };
        assert!(is_ongoing_work(&waiting));
        assert!(!alerts(Some(&installing), &waiting));
        // A notification that is not ongoing, or has no bar, is not such work.
        assert!(!is_ongoing_work(&download(10, "")));
        let music = Notification {
            progress: None,
            ..started.clone()
        };
        assert!(!is_ongoing_work(&music));
        // Work that ended and is posted again as news ("Game installed") alerts.
        let done = Notification {
            ongoing: false,
            progress: None,
            title: "Game installed".into(),
            ..started.clone()
        };
        assert!(alerts(Some(&installing), &done));
    }

    #[test]
    fn fr8_do_not_disturb_in_android_keeps_a_notification_quiet() {
        let held = Notification {
            silenced: true,
            ..download(0, "")
        };
        assert!(!alerts(None, &held));
    }

    #[test]
    fn fr8_the_attribution_names_the_product_and_the_apps_sub_text() {
        let plain = download(1, "x");
        assert_eq!(attribution(&plain), "Desktop Subsystem for Android\u{2122}");
        let account = Notification {
            sub_text: "ann@example.com".into(),
            ..plain
        };
        assert_eq!(
            attribution(&account),
            "ann@example.com \u{00B7} Desktop Subsystem for Android\u{2122}"
        );
        assert!(!attribution(&account).contains("Windows"));
    }

    #[test]
    fn fr8_manage_notifications_is_offered_in_every_language_when_there_is_room() {
        use crate::ui_language::UiLanguage;
        for language in [
            UiLanguage::English,
            UiLanguage::Korean,
            UiLanguage::Japanese,
            UiLanguage::ChineseSimplified,
            UiLanguage::ChineseTraditional,
            UiLanguage::Spanish,
            UiLanguage::French,
            UiLanguage::German,
            UiLanguage::PortugueseBrazil,
            UiLanguage::Russian,
            UiLanguage::Italian,
            UiLanguage::Vietnamese,
            UiLanguage::Indonesian,
            UiLanguage::Turkish,
        ] {
            assert!(!manage_label(language).is_empty());
        }
        assert_eq!(manage_label(UiLanguage::Korean), "알림 관리");
        assert!(offers_settings(&download(1, "")));
        let full = Notification {
            buttons: vec![
                NotificationButton {
                    title: "b".into(),
                    ..NotificationButton::default()
                };
                MAX_BUTTONS
            ],
            ..download(1, "")
        };
        assert!(!offers_settings(&full));
        let ours = Notification {
            key: format!("{HOST_KEY_PREFIX}update:android"),
            ..download(1, "")
        };
        assert!(!offers_settings(&ours));
    }

    #[test]
    fn fr8_a_timestamp_is_an_iso_time_in_utc() {
        assert_eq!(iso_time(0), None);
        assert_eq!(iso_time(1_000).as_deref(), Some("1970-01-01T00:00:01Z"));
        assert_eq!(
            iso_time(1_797_240_600_000).as_deref(),
            Some("2026-12-14T09:30:00Z")
        );
    }

    #[test]
    fn nfr5_a_picture_that_is_not_a_jpeg_or_too_large_is_left_out() {
        let with = |picture: Vec<u8>| {
            checked(control::GuestNotification {
                key: "0|com.example|1|null|10001".into(),
                picture_jpeg: picture,
                ..Default::default()
            })
            .unwrap()
            .picture_jpeg
        };
        assert!(with(b"\x89PNG".to_vec()).is_empty());
        assert!(with(vec![0xFF; MAX_PICTURE_BYTES + 1]).is_empty());
        assert_eq!(with(vec![0xFF, 0xD8, 0xFF]).len(), 3);
    }

    #[test]
    fn fr8_a_burst_goes_at_once_and_the_rest_wait_their_turn() {
        let start = Instant::now();
        let mut limit = RateLimit::new(start);
        for i in 0..BURST {
            assert!(limit.offer(note(&format!("k{i}"), "x"), start).is_some());
        }
        assert!(limit.offer(note("late", "x"), start).is_none());
        assert!(limit.due(start).is_empty());
        let due = limit.due(start + REFILL);
        assert_eq!(due, vec![note("late", "x")]);
    }

    #[test]
    fn fr8_a_waiting_notification_goes_once_in_its_latest_form() {
        let start = Instant::now();
        let mut limit = RateLimit::new(start);
        for i in 0..BURST {
            limit.offer(note(&format!("k{i}"), "x"), start);
        }
        limit.offer(note("progress", "1%"), start);
        limit.offer(note("progress", "50%"), start);
        limit.offer(note("progress", "99%"), start);
        assert_eq!(limit.due(start + REFILL * 3), vec![note("progress", "99%")]);
    }

    #[test]
    fn fr8_removing_a_waiting_notification_drops_it() {
        let start = Instant::now();
        let mut limit = RateLimit::new(start);
        for i in 0..BURST {
            limit.offer(note(&format!("k{i}"), "x"), start);
        }
        limit.offer(note("gone", "x"), start);
        assert!(limit.remove("gone"));
        assert!(limit.due(start + REFILL * 5).is_empty());
    }

    #[test]
    fn fr8_past_the_waiting_limit_the_newest_is_dropped() {
        let start = Instant::now();
        let mut limit = RateLimit::new(start);
        for i in 0..(BURST as usize + MAX_WAITING + 5) {
            limit.offer(note(&format!("k{i}"), "x"), start);
        }
        let mut due = Vec::new();
        for step in 1..=200u32 {
            due.extend(limit.due(start + REFILL * step));
        }
        assert_eq!(due.len(), MAX_WAITING);
        assert_eq!(due[0].key, format!("k{BURST}"));
    }

    #[test]
    fn nfr5_a_notification_without_a_key_is_dropped_and_a_large_icon_left_out() {
        assert!(checked(control::GuestNotification::default()).is_err());
        let long_key = control::GuestNotification {
            key: "k".repeat(MAX_KEY_BYTES + 1),
            ..Default::default()
        };
        assert!(checked(long_key).is_err());
        let big = checked(control::GuestNotification {
            key: "0|com.example|1|null|10001".into(),
            title: "t".repeat(MAX_LINE_CHARS + 10),
            icon_png: vec![0; MAX_ICON_BYTES + 1],
            importance: 99,
            ..Default::default()
        })
        .expect("kept");
        assert!(big.icon_png.is_empty());
        assert_eq!(big.title.chars().count(), MAX_LINE_CHARS);
        assert_eq!(big.importance, 5);
    }

    #[test]
    fn fr18_buttons_past_the_limits_are_cut_and_the_kept_ones_keep_their_places() {
        let button = |title: &str| control::NotificationButton {
            title: title.into(),
            ..Default::default()
        };
        let mut buttons: Vec<_> = (0..MAX_BUTTONS + 2)
            .map(|i| button(&format!("b{i}")))
            .collect();
        buttons[1] = control::NotificationButton {
            title: "r".repeat(MAX_LINE_CHARS + 5),
            reply: true,
            reply_label: "Reply to Ann".into(),
            reply_choices: (0..MAX_CHOICES + 3).map(|i| format!("c{i}")).collect(),
            reply_choices_only: true,
            semantic_action: 1,
        };
        let kept = checked(control::GuestNotification {
            key: "0|com.example.chat|1|null|10100".into(),
            buttons,
            ..Default::default()
        })
        .expect("kept");
        assert_eq!(kept.buttons.len(), MAX_BUTTONS);
        assert_eq!(kept.buttons[0].title, "b0");
        assert_eq!(kept.buttons[2].title, "b2");
        let reply = &kept.buttons[1];
        assert_eq!(reply.title.chars().count(), MAX_LINE_CHARS);
        assert!(reply.reply && reply.reply_choices_only);
        assert_eq!(reply.reply_label, "Reply to Ann");
        assert_eq!(reply.reply_choices.len(), MAX_CHOICES);
        assert_eq!(reply.semantic_action, 1);
        assert_eq!(
            cut_reply("x".repeat(MAX_REPLY_CHARS + 1)).len(),
            MAX_REPLY_CHARS
        );
    }
}
