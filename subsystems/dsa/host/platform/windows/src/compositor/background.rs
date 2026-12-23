//! The apps of the user's Android that keep running with no window, in the notification area
//! and in Windows' media controls (the shared core's), with DSA's service behind them and DSA's
//! names, GUIDs, icon and app IDs.

use std::sync::Mutex;
use std::time::Duration;

pub use dsx_window::compositor::background::*;

use dsa_host_core::background::BackgroundEvent;
use dsa_host_core::host_api::{BackgroundStream, ClientError, HostApiClient, UNTIL_CLOSED};
use dsa_host_core::stack_tray::TrayBadge;
use dsa_transport::Connector;

/// What the window manager calls itself to the service.
const BUILD: &str = "dsa-wm background apps";

/// How long a request to the service is waited for.
const ANSWER: Duration = Duration::from_secs(5);

/// DSA's tray: DSA's window names, its GUID prefix, its tray icon and its apps' IDs.
pub const DSA_TRAY_LOOKS: TrayLooks = TrayLooks {
    names: &crate::window_names::DSA_WINDOW_NAMES,
    guid_prefix: "Thisisthepy.DSA.tray.",
    own_icon_png: dsa_tray_png,
    app_id: crate::start_menu::app_user_model_id,
};

/// The PNG image of DSA's own notification area icon, with no badge, for a light or dark
/// taskbar at `size` pixels. An app whose icon cannot be read shows it.
fn dsa_tray_png(size: u32, light: bool) -> Option<Vec<u8>> {
    crate::tray_icon::png_for(taskbar_theme(light), TrayBadge::None, size)
}

/// The taskbar's theme from whether it is light.
fn taskbar_theme(light: bool) -> crate::tray_icon::TaskbarTheme {
    crate::tray_icon::TaskbarTheme::from_system_uses_light_theme(Some(u32::from(light)))
}

/// DSA's own notification area icon with `badge` at the size of the notification area for
/// `window`, drawn for the taskbar's current theme; the default application icon when it
/// cannot be read. The caller destroys it unless it is the default one, which the flag says.
#[cfg(windows)]
pub fn dsa_icon(
    window: windows_sys::Win32::Foundation::HWND,
    badge: TrayBadge,
) -> (windows_sys::Win32::UI::WindowsAndMessaging::HICON, bool) {
    win::own_icon(window, &|size, light| {
        crate::tray_icon::png_for(taskbar_theme(light), badge, size)
    })
}

/// The apps that run in the background, through DSA's local API.
pub struct ServiceBackground(Mutex<Box<dyn Connector>>);

impl ServiceBackground {
    pub fn new(connector: Box<dyn Connector>) -> ServiceBackground {
        ServiceBackground(Mutex::new(connector))
    }

    /// A new connection; the connector is held only while it dials.
    fn connect(&self) -> Result<HostApiClient, ClientError> {
        let mut connector = self.0.lock().unwrap_or_else(|e| e.into_inner());
        HostApiClient::connect(&mut **connector, BUILD, ANSWER)
    }
}

impl BackgroundService for ServiceBackground {
    fn watch(&self) -> Result<WatchedApps, String> {
        let watched = self
            .connect()
            .and_then(|client| client.watch_background())
            .and_then(|stream| stream.closer().map(|closer| (stream, closer)));
        let (mut stream, closer) = watched.map_err(|error| error.to_string())?;
        Ok(WatchedApps {
            apps: std::mem::take(&mut stream.apps),
            media: std::mem::take(&mut stream.media),
            events: Box::new(ServiceEvents(stream)),
            closer,
        })
    }

    fn ask_before_stop(&self) -> Option<bool> {
        self.connect()
            .and_then(|mut client| client.settings(&dsa_host_core::android_api::SETTINGS_WIRE))
            .ok()
            .map(|settings| !settings.settings.stop_without_asking)
    }

    fn report(&self, report: &TrayReport) -> Result<(), String> {
        let client = self.connect();
        let result = client.and_then(|mut client| match report {
            TrayReport::Command(package, command) => client.act_on_background(package, *command),
            TrayReport::Media(package, command) => client.control_media(package, *command),
            TrayReport::NeverAskBeforeStop => {
                let mut settings = client
                    .settings(&dsa_host_core::android_api::SETTINGS_WIRE)?
                    .settings;
                settings.stop_without_asking = true;
                client
                    .set_settings(&settings, &dsa_host_core::android_api::SETTINGS_WIRE)
                    .map(|_| ())
            }
        });
        result.map_err(|error| error.to_string())
    }
}

/// The changes of a watch through DSA's local API.
struct ServiceEvents(BackgroundStream);

impl BackgroundEvents for ServiceEvents {
    fn next(&mut self) -> Result<Option<BackgroundEvent>, String> {
        self.0.next(UNTIL_CLOSED).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::background::{BackgroundApp, BackgroundCommand, MediaCommand, MediaSession};
    use dsa_host_core::compositor::window_hosts::MediaButtons;
    use dsa_host_core::queue::Bell;
    use std::sync::Arc;
    use std::thread;

    fn music(actions: &[&str]) -> BackgroundApp {
        BackgroundApp {
            package_name: "com.example.music".into(),
            app_label: "Music".into(),
            icon_png: Vec::new(),
            title: "Playing".into(),
            text: "Song - Artist".into(),
            actions: actions.iter().map(|a| a.to_string()).collect(),
        }
    }

    #[derive(Default)]
    struct Recorded {
        commands: Vec<TrayCommand>,
        reports: Vec<TrayReport>,
        bells: dsa_host_core::queue::Bells,
    }

    /// A tray that records what it is asked, and hands over what a test put in its reports.
    struct RecordedTray(Arc<std::sync::Mutex<Recorded>>);

    impl Tray for RecordedTray {
        fn command(&mut self, command: TrayCommand) {
            self.0.lock().unwrap().commands.push(command);
        }
        fn reports(&mut self) -> Vec<TrayReport> {
            std::mem::take(&mut self.0.lock().unwrap().reports)
        }
        fn ring_on_reports(&mut self, bell: &Bell) {
            self.0.lock().unwrap().bells.add(bell.clone());
        }
    }

    #[test]
    fn fr24_the_tray_follows_the_service_and_passes_a_stop_back() {
        use dsa_host_core::android_api::conformance::{FakeAndroids, RunningService};
        use dsa_host_core::host_api::UserGuest;
        use dsa_host_core::session::BackgroundRequest;
        use std::time::Instant;

        let (listener, connector) = dsa_transport::local::pair();
        let androids = Arc::new(FakeAndroids::default());
        let _service = RunningService::start(Box::new(listener), androids.clone());
        let recorded = Arc::new(std::sync::Mutex::new(Recorded::default()));
        let stop = dsa_transport::Stop::new();
        let syncing = {
            let mut tray = RecordedTray(Arc::clone(&recorded));
            let stop = stop.clone();
            thread::spawn(move || {
                sync(
                    Box::new(ServiceBackground::new(Box::new(connector))),
                    &mut dsa_host_core::follower::NoStarts,
                    &mut tray,
                    &crate::window_names::DSA_WINDOW_NAMES,
                    stop,
                    None,
                )
            })
        };
        // The watch is up once the service has made the caller's Android for it.
        let deadline = Instant::now() + Duration::from_secs(10);
        let android = loop {
            if let Some(android) = androids.androids.lock().unwrap().values().next().cloned() {
                break android;
            }
            assert!(Instant::now() < deadline, "the apps were never watched");
            thread::sleep(Duration::from_millis(10));
        };
        thread::sleep(Duration::from_millis(100));
        android.start();
        android.background_event(BackgroundEvent::App(music(&["Pause"])));
        let wait = |what: &str, done: &dyn Fn(&Recorded) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done(&recorded.lock().unwrap()) {
                assert!(Instant::now() < deadline, "{what}");
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait("the app's icon was never shown", &|r| {
            r.commands.contains(&TrayCommand::Show(music(&["Pause"])))
        });
        recorded.lock().unwrap().reports.push(TrayReport::Command(
            "com.example.music".into(),
            BackgroundCommand::Stop,
        ));
        recorded.lock().unwrap().bells.ring();
        let deadline = Instant::now() + Duration::from_secs(10);
        while android.background_requests.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the stop never reached Android");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            *android.background_requests.lock().unwrap(),
            vec![BackgroundRequest::App(
                "com.example.music".into(),
                BackgroundCommand::Stop
            )]
        );
        android.background_event(BackgroundEvent::AppRemoved {
            package_name: "com.example.music".into(),
        });
        wait("the app's icon was never removed", &|r| {
            r.commands
                .contains(&TrayCommand::Remove("com.example.music".into()))
        });
        stop.stop();
        syncing.join().unwrap();
    }

    #[test]
    fn fr24_the_taskbar_preview_buttons_follow_the_session_and_reach_it() {
        use dsa_host_core::android_api::conformance::{FakeAndroids, RunningService};
        use dsa_host_core::background::Playback;
        use dsa_host_core::host_api::UserGuest;
        use dsa_host_core::session::BackgroundRequest;
        use std::time::Instant;

        let (listener, connector) = dsa_transport::local::pair();
        let androids = Arc::new(FakeAndroids::default());
        let _service = RunningService::start(Box::new(listener), androids.clone());
        let recorded = Arc::new(std::sync::Mutex::new(Recorded::default()));
        let told = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (press, pressed) = dsa_host_core::queue::channel();
        let stop = dsa_transport::Stop::new();
        let syncing = {
            let mut tray = RecordedTray(Arc::clone(&recorded));
            let told = Arc::clone(&told);
            let stop = stop.clone();
            thread::spawn(move || {
                let mut linked = WithWindowMedia {
                    tray: &mut tray,
                    windows: Box::new(move |package: &str, media| {
                        told.lock().unwrap().push((package.to_string(), media));
                    }),
                    pressed,
                };
                sync(
                    Box::new(ServiceBackground::new(Box::new(connector))),
                    &mut dsa_host_core::follower::NoStarts,
                    &mut linked,
                    &crate::window_names::DSA_WINDOW_NAMES,
                    stop,
                    None,
                )
            })
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let android = loop {
            if let Some(android) = androids.androids.lock().unwrap().values().next().cloned() {
                break android;
            }
            assert!(Instant::now() < deadline, "the apps were never watched");
            thread::sleep(Duration::from_millis(10));
        };
        thread::sleep(Duration::from_millis(100));
        android.start();
        let session = MediaSession {
            package_name: "com.example.music".into(),
            app_label: "Music".into(),
            playback: Playback::Playing,
            can_pause: true,
            can_next: true,
            ..MediaSession::default()
        };
        android.background_event(BackgroundEvent::Media(session.clone()));
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                thread::sleep(Duration::from_millis(10));
            }
        };
        let buttons = MediaButtons::of(&session);
        wait("the windows never heard of the session", &|| {
            told.lock()
                .unwrap()
                .contains(&("com.example.music".to_string(), Some(buttons)))
        });
        // The media controls hear of it too, as before.
        assert!(recorded
            .lock()
            .unwrap()
            .commands
            .contains(&TrayCommand::Media(session.clone())));
        // A click on Next in a window's preview reaches the session, as the Next key does.
        press
            .send(("com.example.music".to_string(), MediaCommand::Next))
            .unwrap();
        wait("the press never reached Android", &|| {
            !android.background_requests.lock().unwrap().is_empty()
        });
        assert_eq!(
            *android.background_requests.lock().unwrap(),
            vec![BackgroundRequest::Media(
                "com.example.music".into(),
                MediaCommand::Next
            )]
        );
        // The session's end hides the buttons.
        android.background_event(BackgroundEvent::MediaRemoved {
            package_name: "com.example.music".into(),
        });
        wait("the windows never heard the session end", &|| {
            told.lock()
                .unwrap()
                .contains(&("com.example.music".to_string(), None))
        });
        stop.stop();
        syncing.join().unwrap();
    }
}
