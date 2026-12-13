//! Whether the Mac account has a sign-in lock, for [`dsa_host_core::host_lock`].
//!
//! LocalAuthentication answers it: the device owner policy (Touch ID or the login password)
//! can be evaluated only when the account has a password, and `canEvaluatePolicy` says
//! `LAErrorPasscodeNotSet` when it has none. Nothing is shown to the person.

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};

use dsa_host_core::host_lock::HostSignIn;

// LAContext, by its class name.
#[link(name = "LocalAuthentication", kind = "framework")]
extern "C" {}

/// `LAPolicyDeviceOwnerAuthentication`: biometrics or the account's password.
const DEVICE_OWNER_AUTHENTICATION: isize = 2;
/// `LAErrorPasscodeNotSet`.
const PASSCODE_NOT_SET: isize = -5;

/// The sign-in lock of the account the service runs for.
pub struct MacSignIn;

impl HostSignIn for MacSignIn {
    fn secured(&self) -> Result<bool, String> {
        let class = crate::objc::class(c"LAContext")?;
        // SAFETY: a fresh LAContext, owned by the Retained.
        let context: Option<Retained<AnyObject>> = unsafe { msg_send![class, new] };
        let context = context.ok_or("macOS gave no LocalAuthentication context")?;
        let mut error: *mut AnyObject = std::ptr::null_mut();
        // SAFETY: a live context and a place for the error it may give, autoreleased.
        let can: Bool = unsafe {
            msg_send![&*context, canEvaluatePolicy: DEVICE_OWNER_AUTHENTICATION, error: &mut error]
        };
        if can.as_bool() {
            return Ok(true);
        }
        if error.is_null() {
            return Err("LocalAuthentication said no without a reason".into());
        }
        // SAFETY: an NSError LocalAuthentication gave.
        let code: isize = unsafe { msg_send![&*error, code] };
        // Any other reason (Touch ID locked out, no user interface) still means the account
        // has a password, which is what the device owner policy falls back to.
        Ok(code != PASSCODE_NOT_SET)
    }
}
