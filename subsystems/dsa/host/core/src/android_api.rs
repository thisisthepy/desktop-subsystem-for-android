//! The Android side of the local API: what the local API asks of a user's Android beyond
//! what every guest does.
//!
//! The local API ([`crate::host_api`]) drives every user's guest through
//! [`UserGuest`], which names nothing a single kind of guest has, and an Android's through
//! [`UserAndroid`] too, for the requests its part of the service answers. What only Android has
//! (APKs, adb, root approval, the install policy, ARM translation, Google's apps, the add-on
//! disk) is [`AndroidUser`], implemented here for the session and by the test fakes. A guest
//! hands this part out through [`UserGuest::guest_part`], and [`AndroidParts`] finds the
//! [`AndroidUser`] in it. The wrappers around a session (image updates, the program's status)
//! forward that part as it is, so they never name what is in it.
//!
//! The requests only Android answers are this side's too. [`AndroidApi`] is Android's part of
//! the local API's service ([`crate::host_api::GuestApi`]): it answers those requests, adds
//! Android's own settings to the service's, and looks after each boot's add-ons.
//! [`AndroidService`] sets it up as the service is built, and [`AndroidClient`] is what a
//! client asks of it.
//!
//! [`UserGuest`]: crate::host_api::UserGuest
//! [`UserGuest::guest_part`]: crate::host_api::UserGuest::guest_part

use std::any::Any;
use std::io::{self, Read};

use dsa_protocol::control;

use crate::adb_discovery::AutoConnectState;
use crate::addon_disk::Addon;
use crate::apk::{InstallOutcome, InstallPart, InstalledPackage};
use crate::arm_translation::GuestArmTranslation;
use crate::gapps::GuestGapps;
use crate::host_api::{request_error, UserAndroid, PACKAGE_QUERY_WAIT};
use crate::native_abi::{self, RunAsArmOutcome};
use crate::session::{Session, SessionError};
use crate::tasks::TaskRequestError;

mod client;
#[cfg(feature = "conformance")]
pub mod conformance;
pub(crate) mod games;
pub(crate) mod host_services;
mod requests;
mod service;
mod wire;

pub use client::AndroidClient;
pub use service::{
    service, AddonDiskSource, AndroidApi, AndroidService, ApproverRecordSource,
    DefaultArmTranslationSource,
};
pub use wire::{
    AndroidSettingsWire, ArmTranslationStatus, GappsStatus, InstallPolicyReport, SettingsReport,
    SETTINGS_WIRE,
};

/// How setting an app's root level went, as [`AndroidClient::set_app_root`] reports it.
pub use dsa_protocol::host_api::types::AppRootStatus;
/// A port of an app as the settings list it, and what [`AndroidClient::set_guest_port`] asks.
pub use dsa_protocol::host_api::types::{GuestPort, SetGuestPort};

/// What the local API asks of one user's Android beyond [`UserAndroid`]. Each method has a
/// default that says this Android cannot do it, which is what a guest without an Android part
/// answers, except those that say they have none.
pub trait AndroidUser: Send + Sync {
    /// Lets the web links apps in this Android open go to apps in it (`on`), or to the host,
    /// as the user's setting says.
    fn links_in_android(&self, on: bool) {
        let _ = on;
    }
    /// Turns developer mode on (adb reaches this Android through `127.0.0.1:port`) or off,
    /// as the user's setting says. An error says why the port could not be opened.
    fn developer_mode(&self, on: bool, port: u16) -> Result<(), String> {
        if on {
            Err(format!(
                "this Android has no adb bridge, so 127.0.0.1:{port} stays closed"
            ))
        } else {
            Ok(())
        }
    }
    /// Whether this Android uses the SIM in the computer, as the user's setting says.
    fn cellular(&self, on: bool) {
        let _ = on;
    }
    /// Turns the user's adb auto-connect setting on or off: whether, while developer mode is
    /// on, the port is attached to the user's adb server by itself.
    fn adb_auto_connect(&self, on: bool) {
        let _ = on;
    }
    /// Where auto-connect stands for this Android.
    fn adb_auto_connect_state(&self) -> AutoConnectState {
        AutoConnectState::Off
    }
    /// Sets the user's root elevation settings: the computer's switch and the apps with a
    /// level other than off. The running Android is told at once (see
    /// [`Session::set_root_elevation_config`]).
    fn set_root_elevation_config(&self, on: bool, apps: Vec<crate::root_elevation::AppLevel>) {
        let _ = (on, apps);
    }
    /// Asks the computer's administrator, in this user's session and through the prompt su
    /// calls use, to let `package` keep root without asking each time. `Err` says why not.
    fn approve_keep_root(&self, package: &str) -> Result<(), String> {
        let _ = package;
        Err("this computer cannot ask its administrator for root approval".into())
    }
    /// Asks the computer's administrator once, in this user's session and through the prompt
    /// su calls use, to let this user's root requests ask only the account's owner. `Ok` names
    /// who approved; `Err` says why not.
    fn approve_owner_mode(&self) -> Result<String, String> {
        Err("this computer cannot ask its administrator for root approval".into())
    }
    /// Asks the computer's administrator once, in this user's session and through the prompt
    /// su calls use, to loosen the computer's app install policy as `what` says. `Ok` names
    /// who approved; `Err` says why not.
    fn approve_install_policy(&self, what: &str) -> Result<String, String> {
        let _ = what;
        Err("this computer cannot ask its administrator for approval".into())
    }
    /// Has this Android decide each install by `policy` and `locks`: the guest's verifier asks
    /// the host about every install, and the host answers by them from now on.
    fn set_install_policy(
        &self,
        policy: crate::install_policy::InstallPolicy,
        locks: crate::install_policy::Locks,
    ) {
        let _ = (policy, locks);
    }
    /// Installs the APK called `name`, of `size` bytes read from `content`, in this Android,
    /// and returns how the install ended. One install runs at a time; a second waits.
    fn install_apk(
        &self,
        name: &str,
        size: u64,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        let _ = (name, size, content);
        Err(InstallError::Refused(
            "this Android does not install APKs".into(),
        ))
    }
    /// Installs an APK as [`install_apk`](AndroidUser::install_apk) does, with its native code
    /// for `abi` (`x86_64` or `arm64-v8a`); `None` leaves the choice to Android. An Android
    /// that cannot be told an ABI installs the APK as Android chooses.
    fn install_apk_for(
        &self,
        name: &str,
        size: u64,
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        let _ = abi;
        self.install_apk(name, size, content)
    }
    /// Installs an app made of several files, `parts`, whose bytes are read from `content` one
    /// after another, in this Android, with its native code for `abi` as in
    /// [`install_apk_for`](AndroidUser::install_apk_for), and returns how the install ended:
    /// the APKs go into one install session, and the expansion files into the app's folder
    /// under `Android/obb/`. `name` is the bundle the parts come from. One install runs at a
    /// time; a second waits.
    fn install_parts(
        &self,
        name: &str,
        parts: &[InstallPart],
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        let _ = (name, parts, abi, content);
        Err(InstallError::Refused(
            "this Android does not install apps made of several APKs".into(),
        ))
    }
    /// Installs the app `package` again from the APKs it has in this Android, with its native
    /// code for arm64-v8a (`on`) or x86_64, keeping its data; with `erase_data`, also when
    /// that erases its data. Says how it went.
    fn set_run_as_arm(
        &self,
        package: &str,
        on: bool,
        erase_data: bool,
    ) -> Result<RunAsArmOutcome, TaskRequestError> {
        let _ = (package, on, erase_data);
        Err(TaskRequestError::Failed(
            "this Android cannot install its apps again".into(),
        ))
    }
    /// Reads up to `length` bytes from `offset` of `addon`'s image that a DSA from before the
    /// add-on disk left on this Android's disk, which the service moves onto the add-on disk.
    fn read_addon_image(
        &self,
        addon: Addon,
        offset: u64,
        length: u32,
    ) -> Result<AddonImagePart, InstallError> {
        let _ = (addon, offset, length);
        Err(InstallError::Refused(
            "this Android keeps no add-on image on its disk".into(),
        ))
    }
    /// Removes the ARM translation package's image a DSA from before the add-on disk left on
    /// this Android's disk.
    fn remove_arm_translation(&self) -> Result<GuestArmTranslation, InstallError> {
        Err(InstallError::Refused(
            "this Android cannot take an ARM translation package".into(),
        ))
    }
    /// Where ARM translation stands in this Android while it runs; `None` when it is not
    /// running or does not say.
    fn arm_translation(&self) -> Option<GuestArmTranslation> {
        None
    }
    /// Removes the Google apps' image a DSA from before the add-on disk left on this Android's
    /// disk.
    fn remove_gapps(&self) -> Result<GuestGapps, InstallError> {
        Err(InstallError::Refused(
            "this Android cannot take Google's apps".into(),
        ))
    }
    /// Where the Google apps stand in this Android while it runs, with the Android version
    /// and processor it reports; `None` when it is not running or does not say.
    fn gapps(&self) -> Option<GuestGapps> {
        None
    }
    /// Has the ports of this Android's apps open at the host's localhost as the user chose, from
    /// now on, and tries again those whose port another program of the host had. What cannot
    /// open a port would leave the user's switch without effect, so this has no default.
    fn set_localhost_ports(&self, choices: dsx_api::guest_ports::Choices);

    /// Who makes the programs of this Android's apps, on a host whose apps have programs of their
    /// own ([`crate::app_programs`]).
    fn app_programs(&self) -> Option<std::sync::Arc<dyn crate::app_programs::AppPrograms>>;
    /// Has `forget` told the packages of the choices whose apps are not installed any more, each
    /// time this Android finds some.
    fn forget_localhost_ports_by(&self, forget: crate::localhost_ports::ForgetPorts);
    /// The boot of this Android that runs, if one does: a number that no other boot has while the
    /// service runs. An Android has it on every host, also where no VM with an ID runs it, so
    /// this has no default.
    fn running_boot(&self) -> Option<u64>;
    /// What this Android has installed of `package`, if anything: its version and signing
    /// certificates.
    fn package_state(&self, package: &str) -> Result<Option<InstalledPackage>, TaskRequestError> {
        let _ = package;
        Err(TaskRequestError::Failed(
            "this Android cannot say which apps it has installed".into(),
        ))
    }
    /// Opens a shell in this Android, which must be running, for the host's terminal. It has no
    /// default: a guest that cannot says so itself.
    fn open_shell(
        &self,
        spec: &crate::terminal::ShellSpec,
    ) -> Result<crate::terminal::ShellLink, String>;
}

/// An Android part that does nothing: what a guest without one answers through.
struct NoAndroid;

impl AndroidUser for NoAndroid {
    fn open_shell(
        &self,
        _: &crate::terminal::ShellSpec,
    ) -> Result<crate::terminal::ShellLink, String> {
        Err("this guest is no Android, so it has no shell of one".into())
    }
    // It has no apps, so there are no ports and none is ever forgotten.
    fn set_localhost_ports(&self, _: dsx_api::guest_ports::Choices) {}

    fn app_programs(&self) -> Option<std::sync::Arc<dyn crate::app_programs::AppPrograms>> {
        None
    }
    fn forget_localhost_ports_by(&self, _: crate::localhost_ports::ForgetPorts) {}
    fn running_boot(&self) -> Option<u64> {
        None
    }
}

static NO_ANDROID: NoAndroid = NoAndroid;

/// Finds the [`AndroidUser`] in a user's guest: one cast for each type that implements it and
/// is handed out by [`UserGuest::guest_part`]. The session is always among them; a test adds
/// its fakes with [`AndroidParts::with`].
///
/// [`UserGuest::guest_part`]: crate::host_api::UserGuest::guest_part
#[derive(Clone)]
pub struct AndroidParts(Vec<Cast>);

/// Gives the Android part of a guest's own part, when the part is of the cast's type.
type Cast = fn(&dyn Any) -> Option<&dyn AndroidUser>;

impl Default for AndroidParts {
    fn default() -> AndroidParts {
        AndroidParts(vec![cast::<Session>])
    }
}

impl AndroidParts {
    /// Also finds the Android part in a guest whose part is a `T`.
    pub fn with<T: AndroidUser + 'static>(mut self) -> AndroidParts {
        self.0.push(cast::<T>);
        self
    }

    /// The Android part of `android`, or one that cannot do anything when it has none.
    pub fn of<'a>(&self, android: &'a dyn UserAndroid) -> &'a dyn AndroidUser {
        android
            .guest_part()
            .and_then(|part| self.0.iter().find_map(|cast| cast(part)))
            .unwrap_or(&NO_ANDROID)
    }
}

/// The Android part of a session, through any wrappers around it: what the platform services
/// use as they make each user's Android, which is always a session.
pub fn session_part(android: &dyn UserAndroid) -> &dyn AndroidUser {
    android
        .guest_part()
        .and_then(cast::<Session>)
        .unwrap_or(&NO_ANDROID)
}

fn cast<T: AndroidUser + 'static>(part: &dyn Any) -> Option<&dyn AndroidUser> {
    part.downcast_ref::<T>()
        .map(|android| android as &dyn AndroidUser)
}

/// Why an APK did not reach Android.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// The Android is not running.
    NotRunning(String),
    /// The APK was not taken, or did not arrive whole; the detail says why.
    Refused(String),
}

/// Why an ARM translation package's image did not reach the session's Android, as the local
/// API reports it.
pub(crate) fn arm_install_error(error: SessionError) -> InstallError {
    match error {
        SessionError::NotActive(state) => {
            InstallError::NotRunning(format!("Android is {state}; start it and try again"))
        }
        SessionError::InstallRefused(why) => InstallError::Refused(why),
        other => InstallError::Refused(format!("Android could not be reached: {other}")),
    }
}

/// A part of an add-on image a DSA from before the add-on disk left on an Android's disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddonImagePart {
    pub data: Vec<u8>,
    /// The size of the whole image.
    pub size: u64,
}

/// How much of an image left on an Android's disk is asked for at a time.
const LEFT_IMAGE_PART: u32 = 1 << 20;

/// An add-on image left on an Android's disk, read part by part as the add-on disk takes it.
pub(crate) struct LeftImage<'a> {
    android: &'a dyn AndroidUser,
    addon: Addon,
    /// Where the next part starts.
    at: u64,
    piece: Vec<u8>,
    /// How much of `piece` has been read.
    used: usize,
}

impl<'a> LeftImage<'a> {
    /// Asks for the first part, which says how large the image is.
    pub(crate) fn open(
        android: &'a dyn AndroidUser,
        addon: Addon,
    ) -> Result<(LeftImage<'a>, u64), String> {
        let first = android
            .read_addon_image(addon, 0, LEFT_IMAGE_PART)
            .map_err(|(InstallError::NotRunning(why) | InstallError::Refused(why))| why)?;
        let size = first.size;
        let at = first.data.len() as u64;
        Ok((
            LeftImage {
                android,
                addon,
                at,
                piece: first.data,
                used: 0,
            },
            size,
        ))
    }
}

impl Read for LeftImage<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.used == self.piece.len() {
            let part = self
                .android
                .read_addon_image(self.addon, self.at, LEFT_IMAGE_PART)
                .map_err(
                    |(InstallError::NotRunning(why) | InstallError::Refused(why))| {
                        io::Error::other(why)
                    },
                )?;
            self.at += part.data.len() as u64;
            self.piece = part.data;
            self.used = 0;
        }
        let length = buf.len().min(self.piece.len() - self.used);
        buf[..length].copy_from_slice(&self.piece[self.used..self.used + length]);
        self.used += length;
        Ok(length)
    }
}

/// What an install that did not end with Android's answer tells a client.
pub(crate) fn install_error(error: SessionError) -> InstallError {
    match error {
        SessionError::NotActive(state) => InstallError::NotRunning(format!(
            "Android is {state}; start it and install the app again"
        )),
        SessionError::InstallRefused(why) => InstallError::Refused(why),
        other => InstallError::Refused(format!("the app did not reach Android: {other}")),
    }
}

impl AndroidUser for Session {
    fn links_in_android(&self, on: bool) {
        Session::links_in_android(self, on)
    }
    fn developer_mode(&self, on: bool, port: u16) -> Result<(), String> {
        Session::developer_mode(self, on, port)
    }
    fn cellular(&self, on: bool) {
        Session::set_cellular(self, on)
    }
    fn adb_auto_connect(&self, on: bool) {
        Session::adb_auto_connect(self, on)
    }
    fn adb_auto_connect_state(&self) -> AutoConnectState {
        Session::adb_auto_connect_state(self)
    }
    fn set_root_elevation_config(&self, on: bool, apps: Vec<crate::root_elevation::AppLevel>) {
        Session::set_root_elevation_config(self, on, apps)
    }
    fn approve_keep_root(&self, package: &str) -> Result<(), String> {
        Session::approve_keep_root(self, package)
    }
    fn approve_owner_mode(&self) -> Result<String, String> {
        Session::approve_owner_mode(self)
    }
    fn approve_install_policy(&self, what: &str) -> Result<String, String> {
        Session::approve_install_policy(self, what)
    }
    fn set_install_policy(
        &self,
        policy: crate::install_policy::InstallPolicy,
        locks: crate::install_policy::Locks,
    ) {
        Session::set_install_policy(self, policy, locks)
    }
    fn install_apk(
        &self,
        name: &str,
        size: u64,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        AndroidUser::install_apk_for(self, name, size, None, content)
    }
    fn install_apk_for(
        &self,
        name: &str,
        size: u64,
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        Session::install_apk_for(self, name, size, abi, content).map_err(install_error)
    }
    fn install_parts(
        &self,
        name: &str,
        parts: &[InstallPart],
        abi: Option<&str>,
        content: &mut dyn Read,
    ) -> Result<InstallOutcome, InstallError> {
        Session::install_parts(self, name, parts, abi, content).map_err(install_error)
    }
    fn set_run_as_arm(
        &self,
        package: &str,
        on: bool,
        erase_data: bool,
    ) -> Result<RunAsArmOutcome, TaskRequestError> {
        Session::set_run_as_arm(self, package, on, erase_data, native_abi::REINSTALL_WAIT)
            .map_err(request_error)
    }
    fn package_state(&self, package: &str) -> Result<Option<InstalledPackage>, TaskRequestError> {
        Session::package_state(self, package, PACKAGE_QUERY_WAIT).map_err(request_error)
    }
    fn open_shell(
        &self,
        spec: &crate::terminal::ShellSpec,
    ) -> Result<crate::terminal::ShellLink, String> {
        Session::open_shell(self, spec)
    }
    fn read_addon_image(
        &self,
        addon: Addon,
        offset: u64,
        length: u32,
    ) -> Result<AddonImagePart, InstallError> {
        let image = match addon {
            Addon::Gapps => control::AddonImage::Gapps,
            Addon::ArmTranslation => control::AddonImage::ArmTranslation,
            Addon::Widevine => {
                return Err(InstallError::Refused(
                    "no DSA kept the Widevine module on Android's disk".into(),
                ))
            }
        };
        Session::read_addon_image(self, image, offset, length)
            .map(|part| AddonImagePart {
                data: part.data,
                size: part.size,
            })
            .map_err(arm_install_error)
    }
    fn remove_arm_translation(&self) -> Result<GuestArmTranslation, InstallError> {
        Session::remove_arm_translation(self).map_err(arm_install_error)
    }
    fn arm_translation(&self) -> Option<GuestArmTranslation> {
        Session::arm_translation(self).ok()
    }
    fn remove_gapps(&self) -> Result<GuestGapps, InstallError> {
        Session::remove_gapps(self).map_err(arm_install_error)
    }
    fn gapps(&self) -> Option<GuestGapps> {
        Session::gapps(self).ok()
    }
    fn app_programs(&self) -> Option<std::sync::Arc<dyn crate::app_programs::AppPrograms>> {
        Session::app_programs(self)
    }

    fn set_localhost_ports(&self, choices: dsx_api::guest_ports::Choices) {
        Session::set_localhost_ports(self, choices)
    }
    fn forget_localhost_ports_by(&self, forget: crate::localhost_ports::ForgetPorts) {
        Session::forget_localhost_ports_by(self, forget)
    }
    fn running_boot(&self) -> Option<u64> {
        Session::running_boot(self)
    }
}
