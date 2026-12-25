//! Whether a Linux account has a sign-in lock, for [`dsa_host_core::host_lock`].
//!
//! The service runs as root, so it reads the account's entry in `/etc/shadow`: an empty
//! password field means the account signs in, and unlocks its screen, without one. Any other
//! field (a password hash, or a locked password with which nobody types their way in) means
//! the person is checked, by a password or by what PAM asks in its place (a fingerprint
//! through fprintd), and Android is a secured device.

use std::path::PathBuf;

use dsa_host_core::host_lock::HostSignIn;

/// The sign-in lock of the account `name`, read from `shadow`.
pub struct ShadowSignIn {
    name: String,
    shadow: PathBuf,
}

impl ShadowSignIn {
    /// The account `name`, read from the system's `/etc/shadow`.
    pub fn new(name: &str) -> ShadowSignIn {
        ShadowSignIn {
            name: name.to_string(),
            shadow: PathBuf::from("/etc/shadow"),
        }
    }
}

impl HostSignIn for ShadowSignIn {
    fn secured(&self) -> Result<bool, String> {
        let text = std::fs::read_to_string(&self.shadow)
            .map_err(|e| format!("{} cannot be read: {e}", self.shadow.display()))?;
        secured_in(&text, &self.name)
            .ok_or_else(|| format!("{} has no entry for {}", self.shadow.display(), self.name))
    }
}

/// Whether `name`'s entry in the shadow file `text` has a password; `None` without an entry.
pub fn secured_in(text: &str, name: &str) -> Option<bool> {
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next()? == name).then(|| !fields.next().unwrap_or_default().is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr36_the_host_sign_in_decides_whether_android_is_secured() {
        let shadow = "root:*:19000:0:99999:7:::\n\
                      alice:$y$j9T$abc$def:19000:0:99999:7:::\n\
                      kiosk::19000:0:99999:7:::\n\
                      locked:!:19000:0:99999:7:::\n";
        assert_eq!(secured_in(shadow, "alice"), Some(true));
        assert_eq!(secured_in(shadow, "kiosk"), Some(false));
        assert_eq!(secured_in(shadow, "locked"), Some(true));
        assert_eq!(secured_in(shadow, "nobody"), None);
    }
}
