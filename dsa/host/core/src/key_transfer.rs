//! Carrying a user's KeyMint root key to another computer, as portable mode does.
//!
//! The root key is sealed by this computer's hardware, so a copy of its file does not open
//! anywhere else. To move it, the host writes it out encrypted under the user's backup key,
//! which the user already holds as their recovery key, and the other computer takes it back
//! with that recovery key. Nothing here is bound to a computer: the recovery key alone opens
//! the file, so it is kept like the recovery key itself.
//!
//! The file is `DSAKEYS1`, a 24-byte nonce, then the root key sealed by XChaCha20-Poly1305
//! under a key derived from the backup key for this purpose only.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use dsa_protocol::auth::hmac_sha256;

use crate::host_keys::{Secret, SECRET_LEN};

/// What every key transfer file starts with.
pub const MAGIC: &[u8; 8] = b"DSAKEYS1";
const NONCE: usize = 24;

fn cipher(backup_key: &Secret) -> XChaCha20Poly1305 {
    let key = hmac_sha256(backup_key.bytes(), b"DSA KeyMint root key transfer");
    XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&key))
}

/// The transfer file of `root`, encrypted under `backup_key`.
pub fn seal(root: &Secret, backup_key: &Secret) -> Result<Vec<u8>, String> {
    let mut nonce = [0u8; NONCE];
    getrandom::getrandom(&mut nonce).map_err(|e| format!("no random numbers: {e}"))?;
    let sealed = cipher(backup_key)
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: root.bytes(),
                aad: MAGIC,
            },
        )
        .map_err(|_| "the key could not be encrypted".to_string())?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// The root key in a transfer file, opened with `backup_key`. A file that is not one, was
/// changed, or was made with another backup key is refused.
pub fn open(data: &[u8], backup_key: &Secret) -> Result<Secret, String> {
    let rest = data
        .strip_prefix(MAGIC.as_slice())
        .ok_or("this is not a key backup of DSA")?;
    if rest.len() < NONCE {
        return Err("the key backup is cut short".into());
    }
    let (nonce, sealed) = rest.split_at(NONCE);
    let plain = cipher(backup_key)
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: sealed,
                aad: MAGIC,
            },
        )
        .map_err(|_| {
            "the key backup does not open with this recovery key, or it was changed".to_string()
        })?;
    if plain.len() != SECRET_LEN {
        return Err("the key backup holds no key of the right size".into());
    }
    Secret::from_slice(&plain).ok_or_else(|| "the key backup holds no usable key".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr46_portable_key_backup_opens_only_with_its_recovery_key() {
        let root = Secret::from_bytes([7; SECRET_LEN]);
        let backup = Secret::from_bytes([9; SECRET_LEN]);
        let file = seal(&root, &backup).unwrap();
        assert!(file.starts_with(MAGIC));
        assert_eq!(open(&file, &backup).unwrap().bytes(), root.bytes());
        assert!(open(&file, &Secret::from_bytes([1; SECRET_LEN])).is_err());
        let mut changed = file.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(open(&changed, &backup).is_err());
        assert!(open(b"something else", &backup).is_err());
    }
}
