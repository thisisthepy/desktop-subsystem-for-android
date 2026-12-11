//! Portable mode layout, HostPaths implementation, PBKDF2-HMAC-SHA256, and passphrase key sealing.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dsa_host_core::host_keys::{
    load_or_create, Hardware, HostKeyStore, KeyError, KeyPurpose, SealedKeys, Sealer, SealerSource,
    Secret,
};
use dsa_host_core::host_paths::HostPaths;
use dsa_host_core::portable::{
    default_host_config_json, pbkdf2_hmac_sha256, reseal_key, PassphraseProvider, PassphraseSealer,
    PortableConfig, PortableHostPaths, PortableKeyMode, PortableLayout, PortableSealers,
    DEFAULT_MACHINE_DIR, DEFAULT_USER_DIR, PASSPHRASE_SEALER_NAME, PORTABLE_MARKER,
};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("portable-core-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn portable_config_defaults_and_validation() {
    let parsed = PortableConfig::parse("{}").unwrap();
    assert_eq!(parsed, PortableConfig::default());
    assert_eq!(parsed.machine_dir, DEFAULT_MACHINE_DIR);
    assert_eq!(parsed.user_dir, DEFAULT_USER_DIR);
    assert_eq!(parsed.key_protection, PortableKeyMode::Host);

    // Round-trip serialization preserves fields.
    let again = PortableConfig::parse(&parsed.to_json().unwrap()).unwrap();
    assert_eq!(again, parsed);

    // Unknown fields are rejected.
    assert!(PortableConfig::parse(r#"{"unknown": 1}"#).is_err());
    // Unsupported schema version is rejected.
    assert!(PortableConfig::parse(r#"{"version": 2}"#).is_err());

    // Unsafe or conflicting directories are rejected.
    for bad in [
        r#"{"machine_dir": ""}"#,
        r#"{"machine_dir": ".."}"#,
        r#"{"user_dir": "a/../b"}"#,
        r#"{"user_dir": "/abs"}"#,
        r#"{"machine_dir": "C:\\DSA"}"#,
        r#"{"user_dir": "user/"}"#,
        r#"{"machine_dir": "same", "user_dir": "SAME"}"#,
    ] {
        assert!(PortableConfig::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn discover_from_dir_and_nested_app_exe() {
    let root = scratch("discover");
    assert_eq!(PortableLayout::discover_from_dir(&root).unwrap(), None);

    let cfg = PortableConfig {
        key_protection: PortableKeyMode::Passphrase,
        ..PortableConfig::default()
    };
    std::fs::write(root.join(PORTABLE_MARKER), cfg.to_json().unwrap()).unwrap();

    let dsa_exe = root.join("dsa.exe");
    let layout = PortableLayout::discover_from_exe(&dsa_exe)
        .unwrap()
        .expect("root exe should find portable.json");
    assert_eq!(layout.root(), root.as_path());
    assert_eq!(layout.machine_root(), root.join("system"));
    assert_eq!(layout.user_root(), root.join("user"));
    assert_eq!(layout.config_file(), root.join("system").join("dsa-hostd.json"));
    assert_eq!(layout.config().key_protection, PortableKeyMode::Passphrase);

    // App wrapper placed inside <root>/<user_dir>/apps/<package>/<App>.exe resolves back to root.
    let app_exe = layout
        .user_root()
        .join("apps")
        .join("com.example.game")
        .join("Example Game.exe");
    let nested = PortableLayout::discover_from_exe(&app_exe)
        .unwrap()
        .expect("app wrapper should find portable.json");
    assert_eq!(nested, layout);

    // An unrelated exe elsewhere does not falsely match.
    let other_root = scratch("nonportable");
    assert_eq!(
        PortableLayout::discover_from_exe(&other_root.join("apps").join("org.test").join("T.exe"))
            .unwrap(),
        None
    );
}

#[test]
fn portable_host_paths_stay_inside_one_folder() {
    let root = PathBuf::from("D:\\Portable Apps\\DSA");
    let layout = PortableLayout::new(&root, PortableConfig::default()).unwrap();
    let paths = PortableHostPaths::new(layout);
    let sid = "S-1-5-21-1-2-3-1001";

    assert_eq!(paths.machine_data(), root.join("system"));
    assert_eq!(paths.images(), root.join("system").join("images"));
    assert_eq!(paths.updates(), root.join("system").join("updates"));
    assert_eq!(paths.settings(), root.join("system").join("settings"));
    assert_eq!(paths.machine_logs(), root.join("system").join("logs"));
    assert_eq!(paths.machine_tmp(), root.join("system").join("tmp"));

    assert_eq!(paths.user_data(sid).unwrap(), root.join("user"));
    assert_eq!(paths.apps(sid).unwrap(), root.join("user").join("apps"));
    assert_eq!(paths.user_logs(sid).unwrap(), root.join("user").join("logs"));
    assert_eq!(paths.user_tmp(sid).unwrap(), root.join("user").join("tmp"));

    for bad_user in ["", ".", "..", "a/b", "a\\b"] {
        assert!(paths.user_data(bad_user).is_err(), "{bad_user:?}");
    }

    let host_json: serde_json::Value = serde_json::from_str(&default_host_config_json()).unwrap();
    assert_eq!(host_json["kernel"], "{program}\\vm\\bzImage");
    assert_eq!(host_json["images_dir"], "{data}\\images");
}

#[test]
fn pbkdf2_hmac_sha256_matches_rfc6070_and_seals_round_trip() {
    // RFC 6070 adapted test vectors for PBKDF2-HMAC-SHA256 (first 32 bytes):
    // ("password", "salt", c=1) and ("password", "salt", c=2) verified against RFC 6070 / IEEE.
    let dk1 = pbkdf2_hmac_sha256(b"password", b"salt", 1);
    let expected1 = [
        0x12, 0x0f, 0xb6, 0xcf, 0xfc, 0xf8, 0xb3, 0x2c, 0x43, 0xe7, 0x22, 0x52, 0x56, 0xc4, 0xf8,
        0x37, 0xa8, 0x65, 0x48, 0xc9, 0x2c, 0xcc, 0x35, 0x48, 0x08, 0x05, 0x98, 0x7c, 0xb7, 0x0b,
        0xe1, 0x7b,
    ];
    assert_eq!(dk1, expected1);

    let dk2 = pbkdf2_hmac_sha256(b"password", b"salt", 2);
    let expected2 = [
        0xae, 0x4d, 0x0c, 0x95, 0xaf, 0x6b, 0x46, 0xd3, 0x2d, 0x0a, 0xdf, 0xf9, 0x28, 0xf0, 0x6d,
        0xd0, 0x2a, 0x30, 0x3f, 0x8e, 0xf3, 0xc2, 0x51, 0xdf, 0xd6, 0xe2, 0xd8, 0x5a, 0x95, 0x47,
        0x4c, 0x43,
    ];
    assert_eq!(dk2, expected2);

    assert!(matches!(
        PassphraseSealer::new(""),
        Err(KeyError::Unavailable(_))
    ));
    let sealer = PassphraseSealer::with_iterations("correct horse battery staple", 4).unwrap();
    let plain = b"0123456789abcdef0123456789abcdef";
    let sealed = sealer.seal(plain, "keymint-root-key").unwrap();
    assert_eq!(sealer.unseal(&sealed, "keymint-root-key").unwrap(), plain);

    // Wrong passphrase -> Unreadable
    let wrong = PassphraseSealer::with_iterations("wrong passphrase", 4).unwrap();
    assert!(matches!(
        wrong.unseal(&sealed, "keymint-root-key"),
        Err(KeyError::Unreadable(_))
    ));

    // Tampered ciphertext -> Unreadable
    let mut tampered = sealed.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    assert!(matches!(
        sealer.unseal(&tampered, "keymint-root-key"),
        Err(KeyError::Unreadable(_))
    ));

    // Label mismatch (AAD binding) -> Unreadable
    assert!(matches!(
        sealer.unseal(&sealed, "backup-key"),
        Err(KeyError::Unreadable(_))
    ));
}

struct StubHostSealer {
    name: &'static str,
    hardware: bool,
}

impl Sealer for StubHostSealer {
    fn name(&self) -> &str {
        self.name
    }
    fn seal(&self, plain: &[u8], label: &str) -> Result<Vec<u8>, KeyError> {
        let mut out = format!("{}:{label}:", self.name).into_bytes();
        out.extend_from_slice(plain);
        Ok(out)
    }
    fn unseal(&self, sealed: &[u8], label: &str) -> Result<Vec<u8>, KeyError> {
        let head = format!("{}:{label}:", self.name).into_bytes();
        sealed
            .strip_prefix(head.as_slice())
            .map(<[u8]>::to_vec)
            .ok_or_else(|| KeyError::Unreadable("wrong host".into()))
    }
    fn hardware(&self) -> bool {
        self.hardware
    }
}

struct StubSealerSource {
    tpm: Arc<dyn Sealer>,
    store: Arc<dyn Sealer>,
}

impl SealerSource for StubSealerSource {
    fn hardware(&self, _: KeyPurpose) -> Hardware {
        Hardware::Usable(Arc::clone(&self.tpm))
    }
    fn fallback(&self, _: KeyPurpose) -> Result<Arc<dyn Sealer>, KeyError> {
        Ok(Arc::clone(&self.store))
    }
    fn named(&self, name: &str, purpose: KeyPurpose) -> Result<Arc<dyn Sealer>, KeyError> {
        if name == self.tpm.name() {
            Ok(Arc::clone(&self.tpm))
        } else if name == self.store.name() {
            Ok(Arc::clone(&self.store))
        } else {
            Err(KeyError::Unreadable(format!(
                "unknown sealer {name} for {}",
                purpose.description()
            )))
        }
    }
}

fn stub_base() -> Arc<dyn SealerSource> {
    Arc::new(StubSealerSource {
        tpm: Arc::new(StubHostSealer {
            name: "tpm+dpapi",
            hardware: true,
        }),
        store: Arc::new(StubHostSealer {
            name: "dpapi",
            hardware: false,
        }),
    })
}

fn fixed_passphrase(value: &str) -> PassphraseProvider {
    let owned = value.to_string();
    Arc::new(move || Ok(owned.clone()))
}

#[test]
fn portable_passphrase_mode_does_not_reseal_into_tpm_and_reseal_key_preserves_secret() {
    let dir_a = scratch("keys-a");
    let dir_b = scratch("keys-b");

    // In Passphrase mode, even when base hardware TPM is usable, keys are sealed with
    // passphrase-v1 and stay passphrase-v1 on subsequent loads.
    let pass_sealers = Arc::new(PortableSealers::with_iterations(
        stub_base(),
        PortableKeyMode::Passphrase,
        fixed_passphrase("move-across-pcs"),
        4,
    ));
    let keys_pass = SealedKeys::new(&dir_a, pass_sealers);
    let created = load_or_create(&keys_pass, KeyPurpose::KeyMintRoot).unwrap();
    let sealed_bytes = std::fs::read(keys_pass.path(KeyPurpose::KeyMintRoot)).unwrap();
    assert_eq!(
        dsa_host_core::host_keys::sealer_of(&sealed_bytes),
        Some(PASSPHRASE_SEALER_NAME)
    );

    // Loading again keeps passphrase-v1 and does not overwrite with tpm+dpapi.
    let reloaded = keys_pass.load(KeyPurpose::KeyMintRoot).unwrap().unwrap();
    assert_eq!(reloaded, created);
    let prot = keys_pass
        .protection(KeyPurpose::KeyMintRoot)
        .unwrap()
        .unwrap();
    assert_eq!(prot.sealed_by, "passphrase");
    assert!(!prot.hardware);

    // Calling protection() with a missing passphrase still reports metadata without failing.
    let no_pw_sealers = Arc::new(PortableSealers::with_iterations(
        stub_base(),
        PortableKeyMode::Passphrase,
        Arc::new(|| Err(KeyError::Unavailable("no passphrase".into()))),
        4,
    ));
    let keys_no_pw = SealedKeys::new(&dir_a, no_pw_sealers);
    let prot2 = keys_no_pw
        .protection(KeyPurpose::KeyMintRoot)
        .unwrap()
        .unwrap();
    assert_eq!(prot2.sealed_by, "passphrase");

    // Reseal from passphrase -> host and back via Memory stores or separate dirs.
    let host_sealers = Arc::new(PortableSealers::with_iterations(
        stub_base(),
        PortableKeyMode::Host,
        fixed_passphrase("unused"),
        4,
    ));
    let keys_host = SealedKeys::new(&dir_b, host_sealers);
    assert!(reseal_key(&keys_pass, &keys_host, KeyPurpose::KeyMintRoot).unwrap());
    let migrated = keys_host.load(KeyPurpose::KeyMintRoot).unwrap().unwrap();
    assert_eq!(migrated, created);
    let bytes_b = std::fs::read(keys_host.path(KeyPurpose::KeyMintRoot)).unwrap();
    assert_eq!(
        dsa_host_core::host_keys::sealer_of(&bytes_b),
        Some("tpm+dpapi")
    );
    assert!(!reseal_key(&keys_pass, &keys_host, KeyPurpose::Backup).unwrap());
}

#[derive(Default)]
struct MemStore(Mutex<HashMap<KeyPurpose, Secret>>);

impl HostKeyStore for MemStore {
    fn load(&self, purpose: KeyPurpose) -> Result<Option<Secret>, KeyError> {
        Ok(self.0.lock().unwrap().get(&purpose).cloned())
    }
    fn store(&self, purpose: KeyPurpose, secret: &Secret) -> Result<(), KeyError> {
        self.0.lock().unwrap().insert(purpose, secret.clone());
        Ok(())
    }
}

#[test]
fn reseal_key_handles_empty_source() {
    let from = MemStore::default();
    let to = MemStore::default();
    assert!(!reseal_key(&from, &to, KeyPurpose::KeyMintRoot).unwrap());
}
