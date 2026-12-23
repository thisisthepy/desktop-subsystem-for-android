//! The console of Android's kernel, kept in one log file per user
//! ([`dsa_host_core::console_record`]), with what only the Windows host says about it.
//!
//! Nothing here touches the pipe the console arrives on (`console_pipe`, Windows only), so
//! it is tested on every platform.

use std::time::SystemTime;

use dsa_host_core::boot_signs::BootWords;

pub use dsa_host_core::console_log::{old_copy_path, rotate_if_large, utc_timestamp};
pub use dsa_host_core::console_record::*;

/// The line that opens a boot in the log.
pub fn boot_header(time: SystemTime, image_version: Option<&str>, cmdline: &str) -> String {
    dsa_host_core::console_log::boot_header(crate::VERSION, time, image_version, cmdline)
}
/// What the Windows host tells the user about a late boot that no other host would: where the
/// renderer runs, and how to start over.
pub const BOOT_WORDS: BootWords<'static> = BootWords {
    renderer_note: "The renderer is in the DSA Window Manager (dsa-wm.exe), which must run in \
                    your Windows session; its log is %LOCALAPPDATA%\\DSA\\logs\\dsa-wm.log.",
    start_over: "run `dsa stop` and move",
};
