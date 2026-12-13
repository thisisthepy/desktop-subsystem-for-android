//! `dsa-tray`: DSA's own icon in the notification area, with [Stop all] and [Start].
//!
//! Starts at sign-in, without a console window, and holds only the icon and its menu. It is
//! not the window manager's, because [Stop all] ends the window manager and the icon stays to
//! bring it back. One runs in each session.
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("dsa-tray runs on Windows only");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
fn main() {
    use std::sync::Arc;

    use dsa_host_windows::compositor::log::{default_log_dir, CompositorLogger};
    use dsa_host_windows::compositor::single_instance::SingleInstanceMutex;

    let logger = CompositorLogger::open(default_log_dir().join("dsa-tray.log"))
        .ok()
        .map(Arc::new);
    let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line: &str| {
        if let Some(logger) = &logger {
            logger.log(line);
        }
    });
    let _instance = match SingleInstanceMutex::acquire(r"Local\DSA_Tray_SingleInstance") {
        Ok(guard) => guard,
        Err(why) => {
            log(&format!("exiting: {why}"));
            return;
        }
    };
    if let Err(why) = dsa_host_windows::stack_tray::run(Arc::clone(&log)) {
        log(&format!("the notification area icon ended: {why}"));
    }
}
