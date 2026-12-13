//! Android's lock is the host's sign-in.
//!
//! The guest has no SystemUI, so Android can show neither its lock screen nor the screen that
//! asks for the device credential. Both belong to the host instead, whose sign-in has already
//! checked the person at the computer:
//! - the host account's sign-in lock (a password, a PIN, Windows Hello, Touch ID) decides
//!   whether Android is a secured device. The platform says whether the account has one, through
//!   [`HostSignIn`];
//! - Android's lock is then set with a random credential only the guest's agent is given. The
//!   host keeps it in the user's credential store ([`KeyPurpose::GuestLock`]) and hands it to
//!   the agent each boot ([`control::HostLock`]), so the agent unlocks the user's credential
//!   encrypted storage without any screen in the guest. Without a host lock, the agent removes
//!   the lock it set;
//! - an app that asks Android to confirm the user (BiometricPrompt, the device credential,
//!   KeyguardManager's confirm credential) is answered by the host's owner check, the one root
//!   requests use ([`RootApproval::confirm_user`]): Windows Hello, Touch ID or the login
//!   password, polkit. Its proof is verified by the service itself. After it passes, the agent
//!   verifies Android's credential, which gives Android's Keystore the token its
//!   user-authenticated keys need.

use std::sync::Arc;

use dsa_protocol::control;

use crate::host_keys::{load_or_create, HostKeyStore, KeyError, KeyPurpose};
use crate::root_approval::{ApprovalRequest, RootApproval};
use crate::tasks::AppInfo;

/// Whether the host account Android belongs to has a sign-in lock. Each platform answers it
/// from its own account database.
pub trait HostSignIn: Send + Sync {
    /// `Ok(true)` when signing in to the account needs a password, a PIN or another check of
    /// the person; `Ok(false)` when anyone at the computer is signed in without one. `Err`
    /// says why the platform cannot tell.
    fn secured(&self) -> Result<bool, String>;
}

/// What the session answers the agent's [`control::HostLockRequest`] with.
pub struct HostLock {
    sign_in: Arc<dyn HostSignIn>,
    keys: Arc<dyn HostKeyStore>,
}

impl HostLock {
    /// Reads the account's lock through `sign_in` and keeps Android's credential in `keys`.
    pub fn new(sign_in: Arc<dyn HostSignIn>, keys: Arc<dyn HostKeyStore>) -> HostLock {
        HostLock { sign_in, keys }
    }

    /// The answer to request `request_id`: whether the account has a sign-in lock now, and
    /// Android's credential, made on first use. An account whose lock the platform cannot
    /// read is taken as secured, the side that never leaves Android's storage open on a
    /// computer that locks.
    pub fn answer(&self, request_id: u64) -> control::HostLock {
        let secured = match self.sign_in.secured() {
            Ok(secured) => secured,
            Err(why) => {
                eprintln!(
                    "host lock: cannot tell whether this account has a sign-in lock ({why}); \
                     Android is kept as a locked device"
                );
                true
            }
        };
        match load_or_create(self.keys.as_ref(), KeyPurpose::GuestLock) {
            Ok(secret) => control::HostLock {
                request_id,
                secured,
                credential: secret.bytes().to_vec(),
                message: String::new(),
            },
            Err(error) => control::HostLock {
                request_id,
                secured,
                credential: Vec::new(),
                message: lock_problem(&error),
            },
        }
    }
}

/// What a person reads when Android's lock credential cannot be had, with what to do.
pub fn lock_problem(error: &KeyError) -> String {
    match error {
        KeyError::Unavailable(why) => format!(
            "this computer's credential store cannot be used now ({why}), so Android's storage \
             stays locked and only apps that run before it is unlocked start; it opens at the \
             next start of Android once the credential store is back"
        ),
        KeyError::Unreadable(why) => format!(
            "Android's lock credential kept for this user cannot be opened here ({why}), so \
             Android's storage cannot be unlocked on this computer; reset Android's data \
             (dsa reset-data) to start over"
        ),
        KeyError::Failed(why) => format!("Android's lock credential cannot be had: {why}"),
    }
}

/// The owner check an app's [`control::UserAuthRequest`] makes, with the app's name and icon as
/// the guest last listed it (`app`), in `language` (a BCP 47 tag).
pub fn user_auth_request(
    request: &control::UserAuthRequest,
    app: Option<AppInfo>,
    language: &str,
) -> ApprovalRequest {
    let app = app.unwrap_or_else(|| AppInfo {
        package_name: request.package.clone(),
        ..Default::default()
    });
    ApprovalRequest::confirm_user(
        request.request_id,
        app,
        request.uid,
        &request.title,
        &request.description,
    )
    .with_language(language)
}

/// Answers `request` through `approval`'s owner check, or refuses it when this host has none.
pub fn confirm_user(
    approval: Option<&RootApproval>,
    request: ApprovalRequest,
) -> control::UserAuthResult {
    let request_id = request.request_id;
    let Some(approval) = approval else {
        return control::UserAuthResult {
            request_id,
            approved: false,
            reason: "this computer cannot check that its user is at it".to_string(),
        };
    };
    match approval.confirm_user(request) {
        Ok(_) => control::UserAuthResult {
            request_id,
            approved: true,
            reason: String::new(),
        },
        Err(reason) => control::UserAuthResult {
            request_id,
            approved: false,
            reason,
        },
    }
}

/// What the host sends the guest for a confirmed or refused [`control::UserAuthRequest`] of
/// `kind`: the agent's [`control::UserAuthResult`] and, when the owner confirmed a biometric
/// request, the [`control::FingerprintTouch`] that has the guest's fingerprint HAL report the
/// user's finger, so the app's biometric prompt and the keys bound to biometrics see the same
/// answer the agent does.
pub fn user_auth_answers(
    kind: control::UserAuthKind,
    result: control::UserAuthResult,
) -> Vec<control::envelope::Body> {
    use control::envelope::Body;
    let touch = (result.approved && kind == control::UserAuthKind::Biometric).then_some(
        Body::FingerprintTouch(control::FingerprintTouch {
            request_id: result.request_id,
        }),
    );
    // The HAL is told first, so the authentication it runs has its token before the agent
    // hears the answer and closes the prompt.
    touch
        .into_iter()
        .chain(std::iter::once(Body::UserAuthResult(result)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_keys::{KeyProtection, Secret};
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct SignIn(Result<bool, String>);

    impl HostSignIn for SignIn {
        fn secured(&self) -> Result<bool, String> {
            self.0.clone()
        }
    }

    #[derive(Default)]
    struct Keys {
        kept: Mutex<HashMap<&'static str, Secret>>,
        broken: bool,
    }

    impl HostKeyStore for Keys {
        fn load(&self, purpose: KeyPurpose) -> Result<Option<Secret>, KeyError> {
            if self.broken {
                return Err(KeyError::Unavailable("no credential store".into()));
            }
            Ok(self.kept.lock().unwrap().get(purpose.name()).cloned())
        }

        fn store(&self, purpose: KeyPurpose, secret: &Secret) -> Result<(), KeyError> {
            self.kept
                .lock()
                .unwrap()
                .insert(purpose.name(), secret.clone());
            Ok(())
        }

        fn remove(&self, purpose: KeyPurpose) -> Result<(), KeyError> {
            self.kept.lock().unwrap().remove(purpose.name());
            Ok(())
        }

        fn protection(&self, _purpose: KeyPurpose) -> Result<Option<KeyProtection>, KeyError> {
            Ok(None)
        }
    }

    #[test]
    fn fr36_the_host_sign_in_decides_whether_android_is_secured() {
        let keys: Arc<dyn HostKeyStore> = Arc::new(Keys::default());
        let locked = HostLock::new(Arc::new(SignIn(Ok(true))), Arc::clone(&keys));
        let first = locked.answer(1);
        assert_eq!(first.request_id, 1);
        assert!(first.secured);
        assert_eq!(first.credential.len(), crate::host_keys::SECRET_LEN);
        assert!(first.message.is_empty());
        // The same credential every boot: Android's lock was set with it.
        assert_eq!(locked.answer(2).credential, first.credential);
        assert_eq!(
            keys.load(KeyPurpose::GuestLock).unwrap().unwrap().bytes(),
            &first.credential[..]
        );

        // No sign-in lock: Android has none either, and the agent still gets the credential,
        // which it needs to remove the lock it set before.
        let open = HostLock::new(Arc::new(SignIn(Ok(false))), Arc::clone(&keys));
        let answer = open.answer(3);
        assert!(!answer.secured);
        assert_eq!(answer.credential, first.credential);

        // A lock the platform cannot read keeps Android locked.
        let unknown = HostLock::new(Arc::new(SignIn(Err("no account".into()))), keys);
        assert!(unknown.answer(4).secured);

        // No credential store: no credential, and the reason.
        let broken = HostLock::new(
            Arc::new(SignIn(Ok(true))),
            Arc::new(Keys {
                broken: true,
                ..Default::default()
            }),
        );
        let answer = broken.answer(5);
        assert!(answer.credential.is_empty());
        assert!(
            answer.message.contains("credential store"),
            "{}",
            answer.message
        );
    }

    #[test]
    fn fr36_an_apps_request_names_the_app_and_its_words() {
        let request = control::UserAuthRequest {
            request_id: 9,
            package: "com.example.bank".into(),
            uid: 10_100,
            title: "Sign in".into(),
            description: "Confirm to see your balance".into(),
            kind: control::UserAuthKind::Credential as i32,
        };
        let asked = user_auth_request(
            &request,
            Some(AppInfo {
                package_name: "com.example.bank".into(),
                label: "Bank".into(),
                ..Default::default()
            }),
            "ko",
        );
        assert_eq!(asked.request_id, 9);
        assert_eq!(asked.uid, 10_100);
        assert_eq!(asked.app.label, "Bank");
        let text = asked.owner_check_text_in(asked.language());
        assert!(text.contains("Bank"), "{text}");
        assert!(
            text.contains("Sign in: Confirm to see your balance"),
            "{text}"
        );
        // No host prompt: refused, never passed.
        let refused = confirm_user(None, asked);
        assert!(!refused.approved);
        assert_eq!(refused.request_id, 9);
        assert!(!refused.reason.is_empty());
    }

    #[test]
    fn fr36_a_confirmed_biometric_request_touches_the_guests_fingerprint_sensor() {
        use control::envelope::Body;
        let result = |approved| control::UserAuthResult {
            request_id: 7,
            approved,
            reason: String::new(),
        };
        let answers = user_auth_answers(control::UserAuthKind::Biometric, result(true));
        assert_eq!(
            answers,
            vec![
                Body::FingerprintTouch(control::FingerprintTouch { request_id: 7 }),
                Body::UserAuthResult(result(true)),
            ]
        );
        // A refusal, or a credential request, touches nothing.
        assert_eq!(
            user_auth_answers(control::UserAuthKind::Biometric, result(false)),
            vec![Body::UserAuthResult(result(false))]
        );
        assert_eq!(
            user_auth_answers(control::UserAuthKind::Credential, result(true)),
            vec![Body::UserAuthResult(result(true))]
        );
    }
}
