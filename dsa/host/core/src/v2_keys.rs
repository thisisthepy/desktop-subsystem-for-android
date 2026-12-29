//! The user's secrets sealed again for 2.0, while a move to it is prepared ([`crate::v2_move`]).
//!
//! Hardware that seals a secret does it with a key that belongs to an account. This version's
//! service seals as itself. 2.0 opens the same files as the user, to whom the service's key is
//! another's, so it could open neither the disk nor Android's own keys. So the same secrets are
//! sealed once more, by the user's own key, into a store of their own. The files of this version
//! are only read.

use crate::host_keys::{load_or_create, HostKeyStore, KeyPurpose};

/// Every secret there may be. Android's data opens only with the first.
const ALL: [KeyPurpose; 3] = [
    KeyPurpose::KeyMintRoot,
    KeyPurpose::GuestLock,
    KeyPurpose::Backup,
];

/// Seals what `now` keeps into `next`, which keeps nothing yet, and opens each again. A secret
/// that this computer's hardware sealed is not kept by less in `next`.
pub fn seal_again(now: &dyn HostKeyStore, next: &dyn HostKeyStore) -> Result<(), String> {
    for purpose in ALL {
        let what = purpose.description();
        let secret = if purpose == KeyPurpose::KeyMintRoot {
            // The carry makes the disk with it, and makes it when there is none, as a start does.
            Some(load_or_create(now, purpose))
        } else {
            now.load(purpose).transpose()
        };
        let Some(secret) = secret else {
            continue;
        };
        let secret = secret.map_err(|why| why.to_string())?;
        let in_hardware = |store: &dyn HostKeyStore| {
            store
                .protection(purpose)
                .map(|kept| kept.unwrap_or_default())
                .map_err(|why| why.to_string())
        };
        let before = in_hardware(now)?;
        next.store(purpose, &secret)
            .map_err(|why| why.to_string())?;
        let opened = next.load(purpose).map_err(|why| why.to_string())?;
        if opened.as_ref() != Some(&secret) {
            return Err(format!("the {what} did not open again to the same secret"));
        }
        let after = in_hardware(next)?;
        if before.hardware && !after.hardware {
            return Err(format!(
                "the {what} is kept by {}, which could not seal it for the user: {}",
                before.description, after.fallback_reason
            ));
        }
    }
    Ok(())
}

/// Whether `store` opens everything it keeps, the secret Android's data needs among it: what a
/// program of the user's is asked before 2.0 depends on it.
pub fn opens_all(store: &dyn HostKeyStore) -> Result<(), String> {
    for purpose in ALL {
        let found = store.load(purpose).map_err(|why| why.to_string())?;
        if found.is_none() && purpose == KeyPurpose::KeyMintRoot {
            return Err(format!("there is no {}", purpose.description()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_keys::{HardwareOrStore, KeyError, SealedKeys, Sealer, Secret, SECRET_LEN};
    use std::path::PathBuf;
    use std::sync::Arc;

    /// A sealer whose key belongs to `owner`, as a TPM's does.
    struct Owned {
        name: &'static str,
        owner: u8,
    }

    impl Sealer for Owned {
        fn name(&self) -> &str {
            self.name
        }
        fn seal(&self, plain: &[u8], _: &str) -> Result<Vec<u8>, KeyError> {
            Ok([&[self.owner], plain].concat())
        }
        fn unseal(&self, sealed: &[u8], _: &str) -> Result<Vec<u8>, KeyError> {
            match sealed.split_first() {
                Some((owner, plain)) if *owner == self.owner => Ok(plain.to_vec()),
                _ => Err(KeyError::Unavailable("another's key".into())),
            }
        }
        fn hardware(&self) -> bool {
            self.name == "tpm"
        }
    }

    const SERVICE: u8 = 1;
    const USER: u8 = 2;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-v2-keys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// The store in `dir` of one who seals with the TPM as `owner`, if it `works` for them, and
    /// with the user's credentials else.
    fn store(dir: PathBuf, owner: u8, works: bool) -> SealedKeys {
        SealedKeys::new(
            dir,
            Arc::new(HardwareOrStore::new(
                Arc::new(Owned { name: "tpm", owner }),
                Box::new(move || works.then_some(()).ok_or("it is locked out".into())),
                Arc::new(Owned {
                    name: "dpapi",
                    owner: USER,
                }),
            )),
        )
    }

    #[test]
    fn fr56_the_user_opens_what_the_service_sealed_once_it_is_sealed_again() {
        let dir = folder("again");
        let service = store(dir.join("keys"), SERVICE, true);
        let root = Secret::from_bytes([7; SECRET_LEN]);
        let lock = Secret::from_bytes([8; SECRET_LEN]);
        service.store(KeyPurpose::KeyMintRoot, &root).unwrap();
        service.store(KeyPurpose::GuestLock, &lock).unwrap();
        let file = service.path(KeyPurpose::KeyMintRoot);
        let before = std::fs::read(&file).unwrap();
        // What 2.0 found before.
        let user = store(dir.join("keys"), USER, true);
        assert!(opens_all(&user).is_err());

        let next = store(dir.join("keys.next"), USER, true);
        seal_again(&service, &next).unwrap();
        opens_all(&next).unwrap();
        assert_eq!(next.load(KeyPurpose::KeyMintRoot), Ok(Some(root.clone())));
        assert_eq!(next.load(KeyPurpose::GuestLock), Ok(Some(lock)));
        assert_eq!(next.load(KeyPurpose::Backup), Ok(None));
        // This version's is as it was, and opens.
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(service.load(KeyPurpose::KeyMintRoot), Ok(Some(root)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fr56_a_key_in_hardware_is_not_kept_by_less_for_2_0() {
        let dir = folder("less");
        let service = store(dir.join("keys"), SERVICE, true);
        load_or_create(&service, KeyPurpose::KeyMintRoot).unwrap();
        let next = store(dir.join("keys.next"), USER, false);
        let why = seal_again(&service, &next).unwrap_err();
        assert!(why.contains("locked out"), "{why}");
        std::fs::remove_dir_all(&dir).unwrap();
        // A computer that never had any keeps it as before.
        let service = store(dir.join("keys"), SERVICE, false);
        load_or_create(&service, KeyPurpose::KeyMintRoot).unwrap();
        let next = store(dir.join("keys.next"), USER, false);
        seal_again(&service, &next).unwrap();
        opens_all(&next).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fr56_a_key_that_does_not_open_now_stops_it() {
        let dir = folder("locked");
        load_or_create(
            &store(dir.join("keys"), SERVICE, true),
            KeyPurpose::KeyMintRoot,
        )
        .unwrap();
        let other = store(dir.join("keys"), USER, true);
        let next = store(dir.join("keys.next"), USER, true);
        assert!(seal_again(&other, &next).is_err());
        assert!(!dir.join("keys.next").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
