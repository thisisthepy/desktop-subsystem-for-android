//! The user's keys sealed for 2.0 on Windows ([`dsa_host_core::v2_keys`]).
//!
//! The service seals them as the user and opens them again. That alone would not show that
//! Windows put the TPM key where a program of the user's finds it, so one is started and asked:
//! the installed window host, in the user's session, opens the same files and answers with its
//! exit code. It shows nothing and says nothing of what the files hold.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dsa_host_core::host_keys::{HostKeyStore, KeyPurpose};
use dsa_host_core::v2_keys::{opens_all, seal_again};

use crate::credential_store::{for_user, of_the_users_own, Holder, TpmDpapiSealer};

/// Asks the window program whether it opens the keys in the folder named after it.
const OPENS_KEYS_ARGUMENT: &str = "--opens-keys";
/// Its answer when it does. Any other means it does not.
const OPENS: u32 = 71;
const DOES_NOT_OPEN: u32 = 72;
/// How long it may take. A slow TPM opens a key in a few seconds; one that takes longer is not
/// one to depend on.
const ANSWER_WAIT: Duration = Duration::from_secs(60);

/// Whether the keys of the user `sid` in `keys` open now, and a key of the user's own that seals
/// them for 2.0 works. It leaves that key in the TPM, where the move finds it.
pub fn ready(sid: &str, keys: &Path) -> Result<(), String> {
    let now = for_user(sid, keys);
    now.load(KeyPurpose::KeyMintRoot)
        .map_err(|why| why.to_string())?;
    let kept = now
        .protection(KeyPurpose::KeyMintRoot)
        .map_err(|why| why.to_string())?;
    if kept.is_some_and(|kept| kept.hardware) {
        TpmDpapiSealer::check(sid, Holder::User)?;
    }
    Ok(())
}

/// Seals the keys of the user `sid` in `keys` again into `next`, and has a program of theirs
/// open them.
pub fn seal(sid: &str, keys: &Path, next: &Path) -> Result<(), String> {
    seal_again(&for_user(sid, keys), &of_the_users_own(sid, next))?;
    for folder in [Some(next), next.parent()].into_iter().flatten() {
        crate::safe_fs::flush_folder(folder)?;
    }
    let arguments = format!(
        "{OPENS_KEYS_ARGUMENT} {}",
        crate::setup::quote_argument(&next.to_string_lossy())
    );
    match crate::root_approval::answer_in_session(sid, &arguments, ANSWER_WAIT)? {
        OPENS => Ok(()),
        code => Err(format!(
            "a program of {sid}'s does not open the keys that were sealed for them (exit code \
             {code}), so the next version could not read Android's data; the reason is in \
             dsa-app-window.log"
        )),
    }
}

/// The folder `args` ask the window program about, if they do.
pub fn asked(args: &[String]) -> Option<PathBuf> {
    match args {
        [argument, folder] if argument == OPENS_KEYS_ARGUMENT => Some(PathBuf::from(folder)),
        _ => None,
    }
}

/// The window program's answer about `folder`, and why it is no.
pub fn answer(folder: &Path) -> (u32, Result<(), String>) {
    let opened = crate::pipe::current_user_sid()
        .map_err(|why| why.to_string())
        .and_then(|sid| opens_all(&of_the_users_own(&sid, folder)));
    let code = if opened.is_ok() { OPENS } else { DOES_NOT_OPEN };
    (code, opened)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::host_keys::load_or_create;

    #[test]
    fn fr56_keys_sealed_for_the_user_open_for_a_program_of_theirs() {
        let sid = crate::pipe::current_user_sid().unwrap();
        let dir = std::env::temp_dir().join(format!("dsa-next-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (keys, next) = (dir.join("keys"), dir.join("keys.next"));
        let kept = for_user(&sid, &keys);
        let root = load_or_create(&kept, KeyPurpose::KeyMintRoot).unwrap();
        ready(&sid, &keys).unwrap();
        assert_eq!(answer(&next).0, DOES_NOT_OPEN, "nothing is there");
        seal_again(&kept, &of_the_users_own(&sid, &next)).unwrap();
        let args = [OPENS_KEYS_ARGUMENT.to_string(), next.display().to_string()];
        assert_eq!(answer(&asked(&args).unwrap()), (OPENS, Ok(())));
        let opened = of_the_users_own(&sid, &next)
            .load(KeyPurpose::KeyMintRoot)
            .unwrap();
        assert_eq!(opened, Some(root));
        assert_eq!(asked(&args[..1]), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
