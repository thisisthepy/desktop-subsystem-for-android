//! The Windows host.
//!
//! - [`kernel_process`]: starting and stopping Android's kernel as a program of this host
//!   (Windows only).
//! - [`console_log`]: the kernel's console, kept in a log per user, and the end of it that a
//!   failed start reports.
//! - [`https`]: downloads for image updates and the documents a passkey check reads, through
//!   WinHTTP (Windows only).
//! - [`credential_store`]: each user's backup key and KeyMint root key, sealed by DPAPI and the
//!   computer's TPM (the sealing part on Windows only).
//! - [`pipe`]: the local API over a named pipe (Windows only).
//! - [`guid`]: GUIDs, which name each start of a kernel and its pipes.
//! - [`guest_listener`]: a listener on the kernel's pipes that follows the guest across restarts.
//! - [`host_certificates`]: the root certificates a user or an administrator added to Windows,
//!   which the user's Android trusts beside its own.
//! - [`host_config`]: the configuration file `dsa-hostd` reads.
//! - [`paths`]: where every file DSA makes at run time goes, in the machine's and each user's
//!   DSA folder, and moving files from where earlier releases kept them.
//! - [`monitors`]: the record of the user's monitors the guest display is sized from.
//! - [`power`]: the computer's power, which each guest's battery state follows.
//! - [`host_memory`]: the host's memory for each user's Android: its kernel's and processes'
//!   memory and its window processes (the measuring part on Windows only).
//! - [`host_virtualization`]: what keeps the computer's hypervisor from running, read when
//!   Android cannot start without one .
//! - [`service`]: the local API and one Android per user behind it, as `dsa-hostd` serves
//!   them (Windows only).
//! - [`setup`]: running a downloaded setup file apart from the service, to update DSA
//!   (the process part on Windows only).
//! - [`profile`]: where a user's local application data is, from their SID (Windows only).
//! - [`scm`]: running under the Service Control Manager (Windows only).
//! - [`uninstall`]: what uninstalling needs from `dsa-hostd`, and [`earlier_registrations`]:
//!   removing the Hyper-V socket registrations of versions that ran Android in a VM (Windows
//!   only).
//! - [`user_registry`]: removing the keys DSA wrote in each user's classes (Windows only).
//! - [`account`]: the Windows account the host runs as (Windows only).
//! - [`render_gpu`]: which GPU the host renderer runs on, and the setting that chooses it.
//! - [`renderer`]: the graphics renderer in a process of its own, `dsa-gfx.exe`, and the
//!   window manager's side of it (the processes are Windows only).
//! - [`window_manager`]: starting a user's window manager in their session (Windows only).
//! - [`compositor`]: the DSA Window Manager, which owns no window and hands each task's
//!   frames to its app's window host (Windows only).
//! - [`app_window`]: the app window host, the program that owns an app's task windows
//!   (Windows only), and its UI Automation tree of each task ([`ui_automation`] says what
//!   each node is in it).
//! - [`app_exe`]: each app's own copy of the window host, named and drawn as the app
//!   (Windows only).
//! - [`background_process`]: starting DSA's own helper programs without the busy pointer
//!   (the starting part on Windows only).
//! - [`com_apartment`]: COM for as long as the process runs (Windows only).
//! - [`start_menu`]: a Start menu shortcut for each app installed in the user's Android, which
//!   Windows search finds (Windows only).
//! - [`vm_leftovers`]: removing what releases that ran Android in a VM left, as the service
//!   starts.
//! - [`ui_language`]: the language DSA's own words are shown in, from the user's Windows
//!   display language.

/// The DSA release this program belongs to. The installer build sets `DSA_VERSION` to the
/// release's version; a plain `cargo build` falls back to the crate's version.
pub use dsa_host_windows_base::VERSION;

#[cfg(windows)]
pub use dsa_host_windows_base::account;
#[cfg(windows)]
pub mod adb_discovery;
pub mod android_files;
#[cfg(windows)]
pub mod app_exe;
#[cfg(windows)]
pub mod app_window;
pub use dsa_host_windows_base::background_thread;
pub use dsx_base::background_process;
pub use dsx_base::child_probe;
#[cfg(windows)]
pub use dsx_base::com_apartment;
#[cfg(windows)]
pub use dsx_hal::capability_access;
#[cfg(windows)]
pub mod compositor;
pub mod computer_identity;
pub use dsa_host_windows_base::console_log;
pub mod credential_store;
#[cfg(windows)]
pub mod data_reset;
#[cfg(windows)]
pub mod desktop_shortcuts;
#[cfg(windows)]
pub mod earlier_registrations;
#[cfg(windows)]
pub use dsx_files::file_share::host as file_share;
#[cfg(windows)]
pub use dsx_hal::dns::host as dns_resolver;
#[cfg(windows)]
pub mod foreground;
pub mod guest_address;
pub use dsa_host_windows_base::guid;
#[cfg(windows)]
pub use dsx_hal::host_certificates::host as host_certificates;
pub mod host_config;
#[cfg(windows)]
pub mod host_lock;
pub mod host_memory;
pub mod host_virtualization;
#[cfg(windows)]
pub mod hosted_disks;
#[cfg(windows)]
pub mod https;
#[cfg(windows)]
pub mod installed_apps;
pub mod installer_actions;
#[cfg(windows)]
pub mod jump_list;
#[cfg(windows)]
pub mod kernel_process;
#[cfg(windows)]
pub mod machine_user_folder;
pub mod monitors;
pub mod org_policy;
pub use dsa_host_windows_base::paths;
#[cfg(windows)]
pub use dsa_host_windows_base::pipe;
#[cfg(windows)]
pub mod portable;
pub use dsa_host_windows_base::power;
#[cfg(windows)]
pub use dsa_host_windows_base::profile;
pub mod render_gpu;
pub mod renderer;
pub mod root_approval;
#[cfg(windows)]
pub use dsa_host_windows_base::scm;
#[cfg(windows)]
pub use dsa_host_windows_base::sparse_file;
#[cfg(windows)]
pub use dsx_files::safe_fs;
pub use dsx_files::safe_paths;
#[cfg(windows)]
pub use dsx_window::scheduling;
#[cfg(windows)]
pub mod service;
pub mod setup;
#[cfg(windows)]
pub mod stack_tray;
#[cfg(windows)]
pub mod start_menu;
#[cfg(windows)]
pub(crate) use dsa_host_windows_base::stop_event;
pub mod tray_icon;
pub mod ui_automation;
/// The language DSA's own words are shown in: the shared core's, and on Windows how it is read
/// from the user's display languages.
pub mod ui_language {
    #[cfg(windows)]
    pub use dsx_base::ui_language::host::*;
    pub use dsx_base::ui_language::UiLanguage;
}
pub mod uninstall;
#[cfg(windows)]
pub mod user_data_folder;
#[cfg(windows)]
pub use dsa_host_windows_base::folder_access;
#[cfg(windows)]
pub mod user_registry;
pub mod virtualization_fix;
pub mod vm_leftovers;
pub use dsa_host_windows_base::guest_listener;
pub mod vulkan_driver;
#[cfg(windows)]
pub mod window_manager;
#[cfg(windows)]
pub use dsx_window::window_monitors;
#[cfg(windows)]
pub mod window_names;
#[cfg(windows)]
pub use dsx_base::windows_build;
