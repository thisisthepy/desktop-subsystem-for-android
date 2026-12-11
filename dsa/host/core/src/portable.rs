//! Portable mode layout and cross-computer key protection.
//!
//! When a folder beside the host executables holds a [`PORTABLE_MARKER`] file
//! (`portable.json`), DSA keeps both its machine and user roots inside that folder rather than
//! in system-wide or per-user profile directories, so the entire installation can live on a
//! secondary drive or removable storage and move between computers.
//!
//! Two policies live here so every host platform shares them:
//!
//! - [`PortableLayout`] and [`PortableHostPaths`], which describe and validate a self-contained
//!   root (`portable.json`, machine folder, user folder) and discover it from an executable's
//!   location (including per-app window wrappers nested under `<user>/apps/<package>/`).
//! - [`PassphraseSealer`] and [`PortableSealers`], which optionally protect a user's secrets
//!   (such as Android's KeyMint root key) with a user passphrase instead of this computer's TPM
//!   hardware so the disk and sealed keys move cleanly to another computer.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use dsa_protocol::auth::hmac_sha256;
use serde::{Deserialize, Serialize};

use crate::host_keys::{Hardware, HostKeyStore, KeyError, KeyPurpose, Sealer, SealerSource};
use crate::host_paths::HostPaths;

/// The marker file placed beside `dsa.exe` / `dsa-hostd.exe` at the root of a portable folder.
pub const PORTABLE_MARKER: &str = "portable.json";

/// Current schema version of [`PortableConfig`].
pub const SCHEMA_VERSION: u32 = 1;

/// Default subfolder inside the portable root for machine data (`images`, `settings`, `logs`).
pub const DEFAULT_MACHINE_DIR: &str = "system";

/// Default subfolder inside the portable root for user data (`android.vhdx`, `apps`, `keys`).
pub const DEFAULT_USER_DIR: &str = "user";

/// The sealer name recorded in `.sealed` files encrypted with [`PassphraseSealer`].
pub const PASSPHRASE_SEALER_NAME: &str = "passphrase-v1";

/// Default PBKDF2-HMAC-SHA256 work factor for passphrase-sealed secrets (OWASP 2023 baseline).
pub const DEFAULT_PBKDF2_ITERATIONS: u32 = 600_000;

const PASSPHRASE_WIRE_VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const WIRE_HEADER_LEN: usize = 1 + 4 + SALT_LEN + NONCE_LEN;
const PASSPHRASE_AAD_PREFIX: &[u8] = b"DSA passphrase seal v1\0";

fn default_version() -> u32 {
    SCHEMA_VERSION
}

fn default_machine_dir() -> String {
    DEFAULT_MACHINE_DIR.into()
}

fn default_user_dir() -> String {
    DEFAULT_USER_DIR.into()
}

/// How secrets in `<user>/keys/` are protected in portable mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortableKeyMode {
    /// Seal with this computer's hardware (TPM / Secure Enclave) and credential store.
    /// Everything stays inside one folder on this computer, but the KeyMint root key stays
    /// bound to this computer's hardware.
    #[default]
    Host,
    /// Seal with a portable passphrase instead of hardware TPM so the folder can move to another
    /// computer without losing wrapped KeyMint keys.
    Passphrase,
}

/// Contents of `portable.json`. Unknown keys are an error so a misspelt setting is never
/// silently ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_machine_dir")]
    pub machine_dir: String,
    #[serde(default = "default_user_dir")]
    pub user_dir: String,
    #[serde(default)]
    pub key_protection: PortableKeyMode,
}

impl Default for PortableConfig {
    fn default() -> PortableConfig {
        PortableConfig {
            version: SCHEMA_VERSION,
            machine_dir: default_machine_dir(),
            user_dir: default_user_dir(),
            key_protection: PortableKeyMode::default(),
        }
    }
}

/// Validates that `rel` is a safe relative subfolder name within the portable root.
fn validate_subdir(field: &str, rel: &str) -> Result<(), String> {
    if rel.is_empty() {
        return Err(format!("{field} cannot be empty"));
    }
    if rel.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(format!("{field} ({rel:?}) contains control characters"));
    }
    if rel.contains(':') {
        return Err(format!("{field} ({rel:?}) must be a relative subfolder"));
    }
    if rel.starts_with(['/', '\\']) || rel.ends_with(['/', '\\']) {
        return Err(format!(
            "{field} ({rel:?}) must not start or end with a path separator"
        ));
    }
    let normalized = rel.replace('\\', "/");
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!(
                "{field} ({rel:?}) must contain plain subfolder names without '.' or '..'"
            ));
        }
    }
    let path = Path::new(rel);
    if path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("{field} ({rel:?}) must be a relative subfolder"));
    }
    Ok(())
}

/// Joins a validated relative `subdir` onto `base`, keeping `base`'s separator style.
fn join_relative(base: &Path, subdir: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for segment in subdir.split(['/', '\\']) {
        out.push(segment);
    }
    out
}

impl PortableConfig {
    /// Parses `portable.json` text and validates its schema and subfolders.
    pub fn parse(json: &str) -> Result<PortableConfig, String> {
        let config: PortableConfig = serde_json::from_str(json)
            .map_err(|e| format!("{PORTABLE_MARKER} is not valid JSON: {e}"))?;
        config.validate()?;
        Ok(config)
    }

    /// Checks that the schema version is supported and both roots stay safely distinct inside
    /// the portable folder.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != SCHEMA_VERSION {
            return Err(format!(
                "{PORTABLE_MARKER} version {} is not supported (expected {SCHEMA_VERSION})",
                self.version
            ));
        }
        validate_subdir("machine_dir", &self.machine_dir)?;
        validate_subdir("user_dir", &self.user_dir)?;
        let m_norm = self.machine_dir.replace('\\', "/").to_ascii_lowercase();
        let u_norm = self.user_dir.replace('\\', "/").to_ascii_lowercase();
        if m_norm == u_norm {
            return Err(format!(
                "machine_dir and user_dir must name distinct subfolders (both are {:?})",
                self.machine_dir
            ));
        }
        Ok(())
    }

    /// Formats the configuration as readable JSON.
    pub fn to_json(&self) -> Result<String, String> {
        self.validate()?;
        let mut json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("formatting {PORTABLE_MARKER}: {e}"))?;
        json.push('\n');
        Ok(json)
    }
}

/// A discovered, validated portable DSA installation root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableLayout {
    root: PathBuf,
    config: PortableConfig,
}

impl PortableLayout {
    /// Validates `config` and binds it to `root`.
    pub fn new(root: impl Into<PathBuf>, config: PortableConfig) -> Result<PortableLayout, String> {
        config.validate()?;
        Ok(PortableLayout {
            root: root.into(),
            config,
        })
    }

    /// The portable root folder holding executables and [`PORTABLE_MARKER`].
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Parsed `portable.json` settings.
    pub fn config(&self) -> &PortableConfig {
        &self.config
    }

    /// Path to `portable.json` inside `root`.
    pub fn marker_file(&self) -> PathBuf {
        self.root.join(PORTABLE_MARKER)
    }

    /// The machine root (`images`, `updates`, `settings`, `logs`, `tmp`, `dsa-hostd.json`).
    pub fn machine_root(&self) -> PathBuf {
        join_relative(&self.root, &self.config.machine_dir)
    }

    /// The user root (`android.vhdx`, `apps`, `notifications`, `logs`, `keys`, `tmp`).
    pub fn user_root(&self) -> PathBuf {
        join_relative(&self.root, &self.config.user_dir)
    }

    /// Default path to `dsa-hostd.json` inside [`machine_root`](Self::machine_root).
    pub fn config_file(&self) -> PathBuf {
        self.machine_root().join("dsa-hostd.json")
    }

    /// Checks whether `dir` itself holds [`PORTABLE_MARKER`]. Returns `Ok(None)` when absent.
    pub fn discover_from_dir(dir: &Path) -> Result<Option<PortableLayout>, String> {
        let marker = dir.join(PORTABLE_MARKER);
        let text = match std::fs::read_to_string(&marker) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("reading {}: {e}", marker.display())),
        };
        let config = PortableConfig::parse(&text)?;
        Ok(Some(PortableLayout {
            root: dir.to_path_buf(),
            config,
        }))
    }

    /// Discovers portable mode from an executable path `exe`.
    ///
    /// Matches both executables directly inside the portable root (such as `dsa.exe`,
    /// `dsa-hostd.exe`, `dsa-wm.exe`, `dsa-app-window.exe`) and per-app window wrappers placed
    /// at `<root>/<user_dir>/apps/<package>/<App>.exe`.
    pub fn discover_from_exe(exe: &Path) -> Result<Option<PortableLayout>, String> {
        let Some(dir) = exe.parent() else {
            return Ok(None);
        };
        if let Some(layout) = PortableLayout::discover_from_dir(dir)? {
            return Ok(Some(layout));
        }
        // Check <root>/<user_dir>/apps/<package>/<App>.exe.
        let Some(apps_dir) = dir.parent() else {
            return Ok(None);
        };
        let is_apps = apps_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("apps"));
        if !is_apps {
            return Ok(None);
        }
        let Some(user_dir_path) = apps_dir.parent() else {
            return Ok(None);
        };
        // Walk up one level at a time above `user_dir_path` in case `user_dir` itself is nested,
        // looking for a parent folder with `portable.json` whose `user_root()` matches.
        let mut candidate = user_dir_path.parent();
        while let Some(root) = candidate {
            if let Some(layout) = PortableLayout::discover_from_dir(root)? {
                let expected = layout.user_root();
                if paths_equal_lossless(&expected, user_dir_path) {
                    return Ok(Some(layout));
                }
            }
            candidate = root.parent();
        }
        Ok(None)
    }
}

fn paths_equal_lossless(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

/// [`HostPaths`] implementation rooted entirely inside a [`PortableLayout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableHostPaths {
    layout: PortableLayout,
}

impl PortableHostPaths {
    pub fn new(layout: PortableLayout) -> PortableHostPaths {
        PortableHostPaths { layout }
    }

    pub fn layout(&self) -> &PortableLayout {
        &self.layout
    }

    fn check_user(&self, user: &str) -> Result<PathBuf, String> {
        if user.is_empty() || user.contains(['/', '\\']) || user == "." || user == ".." {
            return Err(format!("{user:?} is not a user"));
        }
        Ok(self.layout.user_root())
    }
}

impl HostPaths for PortableHostPaths {
    fn machine_data(&self) -> PathBuf {
        self.layout.machine_root()
    }
    fn images(&self) -> PathBuf {
        self.layout.machine_root().join("images")
    }
    fn updates(&self) -> PathBuf {
        self.layout.machine_root().join("updates")
    }
    fn settings(&self) -> PathBuf {
        self.layout.machine_root().join("settings")
    }
    fn machine_logs(&self) -> PathBuf {
        self.layout.machine_root().join("logs")
    }
    fn machine_tmp(&self) -> PathBuf {
        self.layout.machine_root().join("tmp")
    }
    fn user_data(&self, user: &str) -> Result<PathBuf, String> {
        self.check_user(user)
    }
    fn apps(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self.check_user(user)?.join("apps"))
    }
    fn user_logs(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self.check_user(user)?.join("logs"))
    }
    fn user_tmp(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self.check_user(user)?.join("tmp"))
    }
}

/// Relative `dsa-hostd.json` written when initializing a portable folder. Uses `{program}` and
/// `{data}` tokens so the file keeps working if the folder moves or changes drive letter.
pub fn default_host_config_json() -> String {
    serde_json::json!({
        "vm_name": "dsa-android",
        "kernel": "{program}\\vm\\bzImage",
        "system_image": "{program}\\vm\\system.vhdx",
        "images_dir": "{data}\\images",
        "settings_dir": "{data}\\settings",
        "log_file": "{data}\\logs\\dsa-hostd.log",
        "data_disk_size_gb": 64,
        "pipe_name": "dsa-host"
    })
    .to_string()
        + "\n"
}

fn zeroize(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: valid, aligned mutable reference to a byte we own.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

/// Derives a 32-byte key from `password` and `salt` via PBKDF2-HMAC-SHA256 (`c = iterations`).
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    assert!(iterations >= 1, "PBKDF2 iterations must be at least 1");
    let mut first_input = Vec::with_capacity(salt.len() + 4);
    first_input.extend_from_slice(salt);
    first_input.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &first_input);
    let mut result = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for (dst, src) in result.iter_mut().zip(u.iter()) {
            *dst ^= *src;
        }
    }
    zeroize(&mut u);
    result
}

/// Owned passphrase bytes wiped from memory on drop.
#[derive(Clone)]
struct PassphraseBuffer(Vec<u8>);

impl PassphraseBuffer {
    fn from_str(passphrase: &str) -> Result<PassphraseBuffer, KeyError> {
        if passphrase.is_empty() {
            return Err(KeyError::Unavailable(
                "portable passphrase cannot be empty".into(),
            ));
        }
        Ok(PassphraseBuffer(passphrase.as_bytes().to_vec()))
    }

    fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for PassphraseBuffer {
    fn drop(&mut self) {
        zeroize(&mut self.0);
    }
}

impl fmt::Debug for PassphraseBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PassphraseBuffer(..)")
    }
}

/// Supplies a user's portable passphrase when sealing or opening passphrase-protected secrets.
pub type PassphraseProvider = Arc<dyn Fn() -> Result<String, KeyError> + Send + Sync>;

/// Seals secrets with PBKDF2-HMAC-SHA256 + XChaCha20-Poly1305 so they can move across hosts.
pub struct PassphraseSealer {
    provider: PassphraseProvider,
    iterations: u32,
}

impl PassphraseSealer {
    /// Creates a sealer with a fixed passphrase and [`DEFAULT_PBKDF2_ITERATIONS`].
    pub fn new(passphrase: &str) -> Result<PassphraseSealer, KeyError> {
        PassphraseSealer::with_iterations(passphrase, DEFAULT_PBKDF2_ITERATIONS)
    }

    /// Creates a sealer with a fixed passphrase and an explicit PBKDF2 iteration count.
    pub fn with_iterations(passphrase: &str, iterations: u32) -> Result<PassphraseSealer, KeyError> {
        let checked = PassphraseBuffer::from_str(passphrase)?;
        if iterations == 0 {
            return Err(KeyError::Failed(
                "PBKDF2 iteration count must be at least 1".into(),
            ));
        }
        let secret_copy = Arc::new(checked);
        let provider: PassphraseProvider = Arc::new(move || {
            String::from_utf8(secret_copy.as_bytes().to_vec())
                .map_err(|_| KeyError::Failed("invalid UTF-8 passphrase".into()))
        });
        Ok(PassphraseSealer {
            provider,
            iterations,
        })
    }

    /// Creates a sealer that asks `provider` only when [`Sealer::seal`] or [`Sealer::unseal`] runs,
    /// leaving metadata inspection ([`HostKeyStore::protection`]) prompt-free.
    pub fn from_provider(
        provider: PassphraseProvider,
        iterations: u32,
    ) -> Result<PassphraseSealer, KeyError> {
        if iterations == 0 {
            return Err(KeyError::Failed(
                "PBKDF2 iteration count must be at least 1".into(),
            ));
        }
        Ok(PassphraseSealer {
            provider,
            iterations,
        })
    }

    fn read_passphrase(&self) -> Result<PassphraseBuffer, KeyError> {
        let mut raw = (self.provider)()?;
        let res = PassphraseBuffer::from_str(&raw);
        // SAFETY: wipe temporary String backing buffer before dropping.
        unsafe { zeroize(raw.as_bytes_mut()) };
        res
    }
}

fn aad(label: &str, header_prefix: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(PASSPHRASE_AAD_PREFIX.len() + label.len() + 1 + header_prefix.len());
    out.extend_from_slice(PASSPHRASE_AAD_PREFIX);
    out.extend_from_slice(label.as_bytes());
    out.push(0);
    out.extend_from_slice(header_prefix);
    out
}

impl Sealer for PassphraseSealer {
    fn name(&self) -> &str {
        PASSPHRASE_SEALER_NAME
    }

    fn kind(&self) -> &str {
        "passphrase"
    }

    fn hardware(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        "a portable passphrase".into()
    }

    fn seal(&self, plain: &[u8], label: &str) -> Result<Vec<u8>, KeyError> {
        let passphrase = self.read_passphrase()?;
        let mut salt = [0u8; SALT_LEN];
        getrandom::getrandom(&mut salt)
            .map_err(|e| KeyError::Failed(format!("the system's random source failed: {e}")))?;
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce)
            .map_err(|e| KeyError::Failed(format!("the system's random source failed: {e}")))?;

        let mut header = Vec::with_capacity(WIRE_HEADER_LEN);
        header.push(PASSPHRASE_WIRE_VERSION);
        header.extend_from_slice(&self.iterations.to_be_bytes());
        header.extend_from_slice(&salt);
        header.extend_from_slice(&nonce);

        let mut key = pbkdf2_hmac_sha256(passphrase.as_bytes(), &salt, self.iterations);
        let cipher = XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&key));
        zeroize(&mut key);

        let header_prefix = &header[..1 + 4 + SALT_LEN];
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plain,
                    aad: &aad(label, header_prefix),
                },
            )
            .map_err(|e| KeyError::Failed(format!("sealing {label} with passphrase failed: {e}")))?;

        let mut out = header;
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    fn unseal(&self, sealed: &[u8], label: &str) -> Result<Vec<u8>, KeyError> {
        let wrong = || {
            KeyError::Unreadable(format!(
                "the portable passphrase did not open the {label} (wrong passphrase or damaged \
                 key file)"
            ))
        };
        if sealed.len() < WIRE_HEADER_LEN || sealed[0] != PASSPHRASE_WIRE_VERSION {
            return Err(wrong());
        }
        let iterations = u32::from_be_bytes(sealed[1..5].try_into().unwrap_or_default());
        if iterations == 0 {
            return Err(wrong());
        }
        let salt = &sealed[5..5 + SALT_LEN];
        let nonce = &sealed[5 + SALT_LEN..WIRE_HEADER_LEN];
        let ciphertext = &sealed[WIRE_HEADER_LEN..];
        let header_prefix = &sealed[..5 + SALT_LEN];

        let passphrase = self.read_passphrase()?;
        let mut key = pbkdf2_hmac_sha256(passphrase.as_bytes(), salt, iterations);
        let cipher = XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&key));
        zeroize(&mut key);

        cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: &aad(label, header_prefix),
                },
            )
            .map_err(|_| wrong())
    }
}

/// [`SealerSource`] that layers portable [`PortableKeyMode`] policy on top of a host's native
/// [`SealerSource`].
pub struct PortableSealers {
    base: Arc<dyn SealerSource>,
    mode: PortableKeyMode,
    passphrase: PassphraseProvider,
    iterations: u32,
}

impl PortableSealers {
    pub fn new(
        base: Arc<dyn SealerSource>,
        mode: PortableKeyMode,
        passphrase: PassphraseProvider,
    ) -> PortableSealers {
        PortableSealers {
            base,
            mode,
            passphrase,
            iterations: DEFAULT_PBKDF2_ITERATIONS,
        }
    }

    pub fn with_iterations(
        base: Arc<dyn SealerSource>,
        mode: PortableKeyMode,
        passphrase: PassphraseProvider,
        iterations: u32,
    ) -> PortableSealers {
        PortableSealers {
            base,
            mode,
            passphrase,
            iterations,
        }
    }
}

impl SealerSource for PortableSealers {
    fn hardware(&self, purpose: KeyPurpose) -> Hardware {
        match self.mode {
            PortableKeyMode::Host => self.base.hardware(purpose),
            PortableKeyMode::Passphrase => Hardware::Unusable(
                "portable mode uses a passphrase instead of this computer's TPM so the folder can \
                 move to another computer"
                    .into(),
            ),
        }
    }

    fn fallback(&self, purpose: KeyPurpose) -> Result<Arc<dyn Sealer>, KeyError> {
        match self.mode {
            PortableKeyMode::Host => self.base.fallback(purpose),
            PortableKeyMode::Passphrase => {
                let sealer = PassphraseSealer::from_provider(
                    Arc::clone(&self.passphrase),
                    self.iterations,
                )?;
                Ok(Arc::new(sealer))
            }
        }
    }

    fn named(&self, name: &str, purpose: KeyPurpose) -> Result<Arc<dyn Sealer>, KeyError> {
        if name == PASSPHRASE_SEALER_NAME {
            let sealer =
                PassphraseSealer::from_provider(Arc::clone(&self.passphrase), self.iterations)?;
            return Ok(Arc::new(sealer));
        }
        self.base.named(name, purpose)
    }
}

/// Copies a secret for `purpose` from `from` into `to` (using `to`'s sealing policy) and reads it
/// back to verify it opens identically. Returns `Ok(false)` when `from` holds no secret yet.
pub fn reseal_key(
    from: &dyn HostKeyStore,
    to: &dyn HostKeyStore,
    purpose: KeyPurpose,
) -> Result<bool, KeyError> {
    let Some(secret) = from.load(purpose)? else {
        return Ok(false);
    };
    to.store(purpose, &secret)?;
    match to.load(purpose)? {
        Some(kept) if kept == secret => Ok(true),
        _ => Err(KeyError::Failed(format!(
            "the destination store did not keep the resealed {}",
            purpose.description()
        ))),
    }
}
