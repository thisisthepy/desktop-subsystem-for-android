//! Work the service does in the background, behind a running Android and the desktop.

#[cfg(windows)]
use std::io;

/// Takes the calling thread to Windows' background mode: idle CPU priority, very low I/O and
/// memory priority, for as long as it runs.
pub fn lower_this_thread() -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        // SAFETY: the pseudo handle of the calling thread, which needs no closing.
        if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
    }
    Ok(())
}
