//! `dsa-tray` on macOS: DSA's own menu bar item, with [Stop all] and [Start].
//!
//! Runs from its own launchd agent (`io.github.thisisthepy.dsa.tray`), apart from the window
//! manager's, because [Stop all] ends the window manager and the item stays to bring it back.
//!
//! How the window manager is ended and kept down: its agent has `RunAtLoad`, `KeepAlive`
//! (restart unless it exited cleanly) and a Mach service, through which launchd would start it
//! again the moment a window host looked it up. So [Stop all] first disables the agent
//! (`launchctl disable`), which stops launchd from starting it for any reason, and then sends
//! it SIGTERM (`launchctl kill SIGTERM`), on which it ends cleanly and takes its renderer with
//! it. Booting the agent out would do the same, but bringing it back would then need its
//! property list, which for an agent registered through SMAppService lives in DSA.app and is
//! loaded by the system, not by `launchctl bootstrap`. [Start] enables the agent and starts it
//! (`launchctl kickstart`), the same way for either kind of agent. launchd keeps a disabled
//! state across logins, so this program enables the agent again when it starts: a stop lasts
//! until Android starts again ([Start], or an app opened, as the service enables the agent
//! before it starts the window manager) or the next login.

/// The program's Info.plist, the same one its helper bundle (`DSA Tray.app` in DSA.app's
/// `Contents/Helpers`) carries, so a development build run outside the bundle has no Dock icon
/// either.
#[cfg(target_os = "macos")]
#[used]
#[link_section = "__TEXT,__info_plist"]
static INFO_PLIST: [u8; include_bytes!("../../packaging/dsa-tray-Info.plist").len()] =
    *include_bytes!("../../packaging/dsa-tray-Info.plist");

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("dsa-tray: this build is the macOS menu bar item and runs on macOS only");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    dsa_host_macos::app_service::log_to_agent_file();
    match mac::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("dsa-tray: {why}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};

    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
    use objc2::sel;

    use dsa_host_core::stack_tray::{self, MenuFacts, StatusBoard};
    use dsa_host_core::ui_text::stack_tray::{stack_tray_words, StackTrayWords};
    use dsa_host_macos::compositor::window_host::{host_api_socket, window_manager_socket};
    use dsa_host_macos::launchd::{launchctl, window_manager_beside, wm_service_target};
    use dsa_host_macos::objc::{class, ns_string, on_main};
    use dsa_host_unix::stack_tray::{follow, run_in_worker, Busy, UnixStack, WindowManagerControl};
    use dsa_transport::Stop;

    /// The window manager, through its launchd agent.
    struct WindowManager {
        socket: PathBuf,
        target: String,
    }

    impl WindowManager {
        /// Whether launchd has the window manager's agent; a development build run by hand
        /// has none, and its window manager is started as a program.
        fn has_agent(&self) -> bool {
            dsa_host_macos::app_service::loaded(&self.target)
        }
    }

    impl WindowManagerControl for WindowManager {
        fn runs(&mut self) -> bool {
            UnixStream::connect(&self.socket).is_ok()
        }

        fn end(&mut self) -> Result<(), String> {
            if self.has_agent() {
                launchctl(&["disable".to_string(), self.target.clone()])?;
                if self.runs() {
                    launchctl(&["kill".into(), "SIGTERM".into(), self.target.clone()])?;
                }
                return Ok(());
            }
            Err("the window manager has no launchd agent, so it is left running".to_string())
        }

        fn start(&mut self) -> Result<(), String> {
            if self.has_agent() {
                launchctl(&["enable".to_string(), self.target.clone()])?;
                return launchctl(&["kickstart".to_string(), self.target.clone()]);
            }
            let this = std::env::current_exe().map_err(|e| e.to_string())?;
            let program = window_manager_beside(&this)
                .ok_or("the window manager is not installed beside this program")?;
            std::process::Command::new(&program)
                .spawn()
                .map(drop)
                .map_err(|e| {
                    format!(
                        "the window manager {} could not start: {e}",
                        program.display()
                    )
                })
        }
    }

    struct Tray {
        board: Arc<StatusBoard>,
        busy: Busy,
        words: StackTrayWords,
        host_api: PathBuf,
        wm_socket: PathBuf,
        target: String,
        build: String,
    }

    static TRAY: OnceLock<Tray> = OnceLock::new();

    /// The status item and its menu, which live on the main thread only.
    struct Item {
        item: Retained<AnyObject>,
        menu: Retained<AnyObject>,
        /// The menu's delegate and its items' target, which AppKit holds weakly.
        _target: Retained<AnyObject>,
        /// The state badge the item's image shows.
        shown: std::cell::Cell<stack_tray::TrayBadge>,
    }

    thread_local! {
        static ITEM: std::cell::RefCell<Option<Item>> = const { std::cell::RefCell::new(None) };
    }

    impl Tray {
        fn window_manager(&self) -> WindowManager {
            WindowManager {
                socket: self.wm_socket.clone(),
                target: self.target.clone(),
            }
        }

        fn stack(&self) -> UnixStack<WindowManager> {
            UnixStack {
                socket: self.host_api.clone(),
                board: self.board.clone(),
                window_manager: self.window_manager(),
                build: self.build.clone(),
            }
        }
    }

    /// Fills the menu's items and the item's tooltip from the state now. Main thread only.
    unsafe fn refresh() {
        let Some(tray) = TRAY.get() else {
            return;
        };
        ITEM.with(|cell| {
            let cell = cell.borrow();
            let Some(item) = cell.as_ref() else {
                return;
            };
            let tooltip = stack_tray::tooltip(tray.board.get(), &tray.words);
            let button: *mut AnyObject = msg_send![&*item.item, button];
            if !button.is_null() {
                let _: () = msg_send![button, setToolTip: &*ns_string(&tooltip)];
                let badge = stack_tray::badge(tray.board.get());
                if item.shown.get() != badge {
                    set_image(button, badge);
                    item.shown.set(badge);
                }
            }
            let entries = stack_tray::menu(
                MenuFacts {
                    state: tray.board.get(),
                    window_manager_runs: tray.window_manager().runs(),
                    busy: tray.busy.get(),
                    // Read as the menu fills, so it shows what the settings app or `dsa settings`
                    // last chose.
                    start_at_sign_in: dsa_host_unix::stack_tray::start_at_sign_in(
                        &tray.host_api,
                        &tray.build,
                    ),
                },
                &tray.words,
            );
            for entry in entries {
                let menu_item: *mut AnyObject =
                    msg_send![&*item.menu, itemWithTag: entry.id as isize];
                if menu_item.is_null() {
                    continue;
                }
                let _: () = msg_send![menu_item, setTitle: &*ns_string(entry.label)];
                let _: () = msg_send![menu_item, setEnabled: entry.enabled];
                if let Some(checked) = entry.checked {
                    // NSControlStateValueOn and NSControlStateValueOff.
                    let state: isize = if checked { 1 } else { 0 };
                    let _: () = msg_send![menu_item, setState: state];
                }
            }
        });
    }

    /// Asks before [Stop all] closes `open` app windows; called on the worker's thread, it
    /// waits for the answer the main thread's alert gives.
    fn ask(open: usize) -> bool {
        let Some(tray) = TRAY.get() else {
            return false;
        };
        let Some(question) = stack_tray::question(open, &tray.words) else {
            return true;
        };
        let (answer, answered) = std::sync::mpsc::sync_channel(1);
        on_main(move || unsafe {
            let confirmed = (|| -> Result<bool, String> {
                let alert: Retained<AnyObject> = msg_send![class(c"NSAlert")?, new];
                let _: () = msg_send![&*alert, setMessageText: &*ns_string(&question.title)];
                let _: () = msg_send![&*alert, setInformativeText: &*ns_string(&question.body)];
                let _: *mut AnyObject =
                    msg_send![&*alert, addButtonWithTitle: &*ns_string(&question.confirm)];
                let _: *mut AnyObject =
                    msg_send![&*alert, addButtonWithTitle: &*ns_string(&question.cancel)];
                let app: *mut AnyObject = msg_send![class(c"NSApplication")?, sharedApplication];
                dsa_host_macos::objc::activate_as_accessory(app);
                // NSAlertFirstButtonReturn.
                let response: isize = msg_send![&*alert, runModal];
                Ok(response == 1000)
            })();
            let _ = answer.send(confirmed.unwrap_or(false));
        });
        answered.recv().unwrap_or(false)
    }

    /// Opens DSA.app, the settings app, or brings it forward when it is open.
    fn open_settings() {
        let opened = std::process::Command::new("/usr/bin/open")
            .args(["-b", dsa_host_macos::launchd::APP_BUNDLE_ID])
            .status();
        if !opened.is_ok_and(|status| status.success()) {
            eprintln!("dsa-tray: the settings app could not be opened");
        }
    }

    unsafe extern "C-unwind" fn choose(_this: &AnyObject, _: Sel, sender: *mut AnyObject) {
        if sender.is_null() {
            return;
        }
        let tag: isize = msg_send![sender, tag];
        let Some(tray) = TRAY.get() else {
            return;
        };
        let id = tag as u32;
        if id == stack_tray::OPEN_SETTINGS {
            open_settings();
            return;
        }
        if id == stack_tray::START_AT_SIGN_IN {
            dsa_host_unix::stack_tray::toggle_start_at_sign_in(tray.stack(), |result| {
                if let Err(why) = result {
                    eprintln!(
                        "dsa-tray: the setting to start Android at sign-in did not change: {why}"
                    );
                }
                on_main(|| unsafe { refresh() });
            });
            return;
        }
        if id != stack_tray::STOP_ALL && id != stack_tray::START {
            return;
        }
        run_in_worker(
            &tray.busy,
            tray.stack(),
            id == stack_tray::STOP_ALL,
            ask,
            |result| {
                if let Err(why) = result {
                    eprintln!("dsa-tray: {why}");
                }
                on_main(|| unsafe { refresh() });
            },
        );
        refresh();
    }

    /// The menu is about to open: its items are filled from the state now.
    unsafe extern "C-unwind" fn menu_needs_update(
        _this: &AnyObject,
        _: Sel,
        _menu: *mut AnyObject,
    ) {
        refresh();
    }

    fn target_class() -> Result<&'static AnyClass, String> {
        static CLASS: OnceLock<Result<&'static AnyClass, String>> = OnceLock::new();
        CLASS
            .get_or_init(|| unsafe {
                let mut builder = ClassBuilder::new(c"DSATrayTarget", class(c"NSObject")?)
                    .ok_or("the menu bar item's target class is already defined")?;
                builder.add_method(
                    sel!(chooseTrayItem:),
                    choose as unsafe extern "C-unwind" fn(_, _, _),
                );
                builder.add_method(
                    sel!(menuNeedsUpdate:),
                    menu_needs_update as unsafe extern "C-unwind" fn(_, _, _),
                );
                Ok(builder.register())
            })
            .clone()
    }

    /// Shows the menu bar image for `badge` on the item's button, marked as a template so the
    /// system colours it. Main thread only.
    unsafe fn set_image(button: *mut AnyObject, badge: stack_tray::TrayBadge) {
        let Ok(images) = class(c"NSImage") else {
            return;
        };
        let name = dsa_host_macos::menu_bar::image_name(badge);
        let image: *mut AnyObject = msg_send![images, imageNamed: &*ns_string(name)];
        if !image.is_null() {
            let _: () = msg_send![image, setTemplate: true];
            let _: () = msg_send![button, setImage: image];
        }
    }

    /// Makes the status item and its menu. Main thread only.
    unsafe fn make_item(words: &StackTrayWords) -> Result<Item, String> {
        let target: Retained<AnyObject> = msg_send![target_class()?, new];
        let bar: *mut AnyObject = msg_send![class(c"NSStatusBar")?, systemStatusBar];
        // NSVariableStatusItemLength.
        let item: Option<Retained<AnyObject>> = msg_send![bar, statusItemWithLength: -1.0f64];
        let item = item.ok_or("the menu bar has no room for DSA's item")?;
        let button: *mut AnyObject = msg_send![&*item, button];
        if !button.is_null() {
            let image: *mut AnyObject =
                msg_send![class(c"NSImage")?, imageNamed: &*ns_string("MenuBarTemplate")];
            if image.is_null() {
                let _: () = msg_send![button, setTitle: &*ns_string("DSA")];
            } else {
                let _: () = msg_send![image, setTemplate: true];
                let _: () = msg_send![button, setImage: image];
            }
        }
        let menu: Retained<AnyObject> = msg_send![class(c"NSMenu")?, new];
        let _: () = msg_send![&*menu, setAutoenablesItems: false];
        let _: () = msg_send![&*menu, setDelegate: &*target];
        for (id, label) in [
            (stack_tray::STATE, words.unreachable),
            (stack_tray::STOP_ALL, words.stop_all),
            (stack_tray::START, words.start),
            (stack_tray::START_AT_SIGN_IN, words.start_at_sign_in),
            (stack_tray::OPEN_SETTINGS, words.open_settings),
        ] {
            let entry: Retained<AnyObject> = msg_send![class(c"NSMenuItem")?, new];
            let _: () = msg_send![&*entry, setTitle: &*ns_string(label)];
            let _: () = msg_send![&*entry, setAction: sel!(chooseTrayItem:)];
            let _: () = msg_send![&*entry, setTarget: &*target];
            let _: () = msg_send![&*entry, setTag: id as isize];
            let _: () = msg_send![&*menu, addItem: &*entry];
        }
        let _: () = msg_send![&*item, setMenu: &*menu];
        Ok(Item {
            item,
            menu,
            _target: target,
            shown: std::cell::Cell::new(stack_tray::TrayBadge::None),
        })
    }

    pub fn run() -> Result<(), String> {
        if !dsa_host_macos::objc::is_main_thread() {
            return Err("the menu bar item must run on the main thread".into());
        }
        let support = dsa_host_macos::compositor::window_host::support_folder()
            .ok_or("HOME is not set, so DSA's folder cannot be found")?;
        let uid = dsa_host_unix::socket::current_uid();
        let words = stack_tray_words(dsa_host_macos::ui_language::current());
        let tray = Tray {
            board: Arc::new(StatusBoard::new()),
            busy: Busy::default(),
            words,
            host_api: host_api_socket(&support),
            wm_socket: window_manager_socket(&support),
            target: wm_service_target(uid),
            build: format!("dsa-tray {}", dsa_host_macos::VERSION),
        };
        // A stop from an earlier login does not carry into this one.
        if dsa_host_macos::app_service::loaded(&tray.target) {
            let _ = launchctl(&["enable".to_string(), tray.target.clone()]);
        }
        let board = tray.board.clone();
        let host_api = tray.host_api.clone();
        let build = tray.build.clone();
        let _ = TRAY.set(tray);

        let app: *mut AnyObject = unsafe { msg_send![class(c"NSApplication")?, sharedApplication] };
        // NSApplicationActivationPolicyAccessory: no Dock icon.
        let _: bool = unsafe { msg_send![app, setActivationPolicy: 1isize] };
        let item = unsafe { make_item(&words)? };
        ITEM.with(|cell| *cell.borrow_mut() = Some(item));
        unsafe { refresh() };

        let stop = Stop::new();
        let _watch = follow(
            host_api,
            build,
            board,
            stop.clone(),
            || on_main(|| unsafe { refresh() }),
            |why| eprintln!("dsa-tray: {why}"),
        )
        .map_err(|e| format!("cannot watch the status: {e}"))?;
        // SIGTERM, which launchd sends at logout, ends the run loop.
        let signalled = Stop::new();
        dsa_host_unix::signals::stop_on_signals(signalled.clone())
            .map_err(|e| format!("the stop signals cannot be handled: {e}"))?;
        std::thread::Builder::new()
            .name("dsa-tray-signals".into())
            .spawn(move || {
                signalled.wait();
                on_main(|| unsafe {
                    if let Ok(app_class) = class(c"NSApplication") {
                        let app: *mut AnyObject = msg_send![app_class, sharedApplication];
                        let _: () = msg_send![app, terminate: std::ptr::null::<AnyObject>()];
                    }
                });
            })
            .map_err(|e| e.to_string())?;
        let _: () = unsafe { msg_send![app, run] };
        stop.stop();
        Ok(())
    }
}
