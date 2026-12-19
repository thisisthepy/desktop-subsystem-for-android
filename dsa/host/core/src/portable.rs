//! Portable mode: one folder that holds DSA's images, settings, logs and each account's
//! Android, carried between drives and computers, with `dsa-portable.exe` and `portable.json`
//! beside them.
//!
//! ```text
//! <portable folder>\
//!   apps\            shortcuts to the apps of the account that last ran dsa-portable.exe
//!   configs\         the machine's data folder: settings and logs
//!   datas\<SID>\     each account's own folder
//!   images\          the Android images
//!   dsa-portable.exe
//!   portable.json
//! ```
//!
//! DSA itself never reads `portable.json`: the installer records where the folders are, and
//! that record is the one source. `dsa-portable.exe` keeps the file and decides, from it and
//! from what is installed on this computer, what to do before it opens DSA ([`plan`]).
//!
//! The paths in the file are relative to its folder, since the drive letter changes between
//! computers. The accounts are listed by name and SID: a SID belongs to one computer, so an
//! account met on a new computer is found by name, and its folder renamed to its new SID
//! ([`PortableFile::find_account`]).

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::{Component, Path, PathBuf};

use crate::update::program::Version;

/// The file's name, beside `dsa-portable.exe`.
pub const FILE_NAME: &str = "portable.json";

/// One account that has used the folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableAccount {
    /// The account's name (`DOMAIN\user` or `COMPUTER\user` without the computer).
    pub name: String,
    /// Its SID on the computer it last ran on, which names its folder in `datas`.
    pub sid: String,
    /// When it last ran `dsa-portable.exe`, in seconds since 1970.
    pub last_used: u64,
    /// The computer it last ran on. On another one its keys are restored from the key backup.
    #[serde(default)]
    pub last_computer: String,
    /// Whether a key backup of its Android is in its folder.
    #[serde(default)]
    pub keys_backed_up: bool,
}

/// `portable.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortableFile {
    #[serde(default = "default_apps")]
    pub apps: String,
    #[serde(default = "default_configs")]
    pub configs: String,
    #[serde(default = "default_datas")]
    pub datas: String,
    #[serde(default = "default_images")]
    pub images: String,
    #[serde(default)]
    pub users: Vec<PortableAccount>,
    /// The DSA version that last ran from the folder.
    #[serde(default)]
    pub last_dsa_version: String,
    /// The setup program in the folder, which installs DSA on a computer without it or
    /// updates an older one. The release puts it there.
    pub setup: String,
    /// The DSA version the setup program installs.
    pub setup_version: String,
    /// Where a newer DSA is downloaded from when the folder was last used with a newer one
    /// than its setup program installs.
    #[serde(default)]
    pub update: Option<UpdateSource>,
}

fn default_apps() -> String {
    "apps".into()
}
fn default_configs() -> String {
    "configs".into()
}
fn default_datas() -> String {
    "datas".into()
}
fn default_images() -> String {
    "images".into()
}

/// The folders of a portable folder, as full paths on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableLayout {
    pub root: PathBuf,
    pub apps: PathBuf,
    pub configs: PathBuf,
    pub datas: PathBuf,
    pub images: PathBuf,
    pub setup: PathBuf,
}

impl PortableLayout {
    /// One account's folder.
    pub fn account_dir(&self, sid: &str) -> PathBuf {
        self.datas.join(sid)
    }

    /// Where an account's key backup is kept, in its own folder.
    pub fn key_backup(&self, sid: &str) -> PathBuf {
        self.account_dir(sid).join("keys-backup.dsakeys")
    }
}

/// How an account is found in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountMatch {
    /// Listed with this SID.
    Same(usize),
    /// Listed by name with another SID (another computer's); its folder is renamed.
    Moved { index: usize, old_sid: String },
    /// Not listed by SID or name: the person chooses whose data to continue, or starts anew.
    Unknown,
}

impl PortableFile {
    /// Reads the file, refusing one written for another format.
    pub fn parse(text: &str) -> Result<PortableFile, String> {
        serde_json::from_str(text).map_err(|e| format!("{FILE_NAME} cannot be read: {e}"))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("the file serialises")
    }

    /// The folders below `root`, the file's own folder. A path that is absolute or leaves
    /// the folder is refused: the folder must carry everything with it.
    pub fn layout(&self, root: &Path) -> Result<PortableLayout, String> {
        let inside = |name: &str, path: &str| -> Result<PathBuf, String> {
            // The file is written on Windows and names folders the Windows way, whichever
            // host reads it: both separators part a path, and a name with a colon is a drive.
            // A "." after the first name and a doubled or last separator name nothing, as
            // Windows reads them.
            let mut relative = PathBuf::new();
            let mut plain = !path.is_empty();
            for (index, part) in path.split(['\\', '/']).enumerate() {
                match part {
                    "" if index > 0 => {}
                    "." if index > 0 => {}
                    "" | "." | ".." => plain = false,
                    part if part.contains(':') => plain = false,
                    part => relative.push(part),
                }
            }
            if !plain || relative.as_os_str().is_empty() {
                return Err(format!(
                    "{FILE_NAME} names {name} as {path:?}, which is not a folder inside it"
                ));
            }
            Ok(root.join(relative))
        };
        Ok(PortableLayout {
            root: root.to_path_buf(),
            apps: inside("apps", &self.apps)?,
            configs: inside("configs", &self.configs)?,
            datas: inside("datas", &self.datas)?,
            images: inside("images", &self.images)?,
            setup: inside("setup", &self.setup)?,
        })
    }

    /// The account with SID `sid` and name `name`: by SID, else by name (a SID is another
    /// computer's), else unknown.
    pub fn find_account(&self, sid: &str, name: &str) -> AccountMatch {
        if let Some(index) = self
            .users
            .iter()
            .position(|user| user.sid.eq_ignore_ascii_case(sid))
        {
            return AccountMatch::Same(index);
        }
        match self
            .users
            .iter()
            .position(|user| user.name.eq_ignore_ascii_case(name))
        {
            Some(index) => AccountMatch::Moved {
                index,
                old_sid: self.users[index].sid.clone(),
            },
            None => AccountMatch::Unknown,
        }
    }

    /// Records that the account at `index` (or a new one, without) ran now on `computer` as
    /// `sid`. Returns its index.
    pub fn record_account(
        &mut self,
        index: Option<usize>,
        name: &str,
        sid: &str,
        computer: &str,
        now: u64,
    ) -> usize {
        let index = match index {
            Some(index) => index,
            None => {
                self.users.push(PortableAccount {
                    name: name.into(),
                    sid: sid.into(),
                    last_used: now,
                    last_computer: computer.into(),
                    keys_backed_up: false,
                });
                return self.users.len() - 1;
            }
        };
        let user = &mut self.users[index];
        user.name = name.into();
        user.sid = sid.into();
        user.last_used = now;
        user.last_computer = computer.into();
        index
    }
}

/// What this computer has installed, as `dsa-portable.exe` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub version: String,
    /// The portable folder the installation points into, if any.
    pub portable_folder: Option<PathBuf>,
}

/// What `dsa-portable.exe` does before it opens DSA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// No DSA here: install it, its folders in the portable folder.
    Install,
    /// The installed DSA is older than the one that last ran from the folder: update it first,
    /// so an older DSA never opens data a newer one changed.
    Update { installed: String, needed: String },
    /// The installed DSA is older than the one that last ran from the folder, and the folder's
    /// setup program is older still: a setup program of at least `needed` is downloaded from
    /// the signed program list ([`download_setup`]) and installed, since an older DSA must not
    /// open data a newer one changed.
    Download {
        installed: Option<String>,
        needed: String,
    },
    /// The installed DSA points elsewhere (another folder, or none, or this folder under
    /// another drive letter): point it at this folder.
    Repoint,
}

/// The steps for `file` at `root` on a computer with `installed`, in order.
pub fn plan(file: &PortableFile, root: &Path, installed: Option<&Installed>) -> Vec<Step> {
    let Some(installed) = installed else {
        if is_older(&file.setup_version, &file.last_dsa_version) {
            return vec![Step::Download {
                installed: None,
                needed: file.last_dsa_version.clone(),
            }];
        }
        return vec![Step::Install];
    };
    let mut steps = Vec::new();
    if is_older(&installed.version, &file.last_dsa_version) {
        let installed = installed.version.clone();
        let needed = file.last_dsa_version.clone();
        if is_older(&file.setup_version, &needed) {
            return vec![Step::Download {
                installed: Some(installed),
                needed,
            }];
        }
        steps.push(Step::Update { installed, needed });
    }
    let here = installed
        .portable_folder
        .as_deref()
        .is_some_and(|folder| same_folder(folder, root));
    if !here {
        steps.push(Step::Repoint);
    }
    steps
}

/// Whether `version` is older than `needed`. A version that cannot be read is not compared.
pub fn is_older(version: &str, needed: &str) -> bool {
    match (Version::parse(version), Version::parse(needed)) {
        (Ok(version), Ok(needed)) => version.cmp(&needed) == Ordering::Less,
        _ => false,
    }
}

/// Whether the account's keys must be restored before Android starts: it last ran on another
/// computer, whose hardware sealed them.
pub fn needs_key_restore(account: &PortableAccount, computer: &str) -> bool {
    !account.last_computer.is_empty() && !account.last_computer.eq_ignore_ascii_case(computer)
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let text = |path: &Path| {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    text(a) == text(b)
}

/// Where the folder finds a newer DSA than the setup program it carries: the signed program
/// lists the service updates DSA from, and the keys that may sign them. The release writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateSource {
    /// The stable channel's program list; its signature is at the same address plus `.sig`.
    #[serde(default)]
    pub program_list: String,
    /// The pre-release channel's program list.
    #[serde(default)]
    pub prerelease_program_list: String,
    /// The channel the folder's DSA follows: `stable` or `prerelease`.
    #[serde(default)]
    pub channel: String,
    /// Ed25519 public keys, 32 bytes in hexadecimal, any of which may sign the lists.
    pub trusted_keys: Vec<String>,
}

/// Reads one document at an address into `out`.
pub type Fetch<'a> = &'a dyn Fn(&str, &mut Vec<u8>) -> Result<(), String>;

/// Finds a DSA of at least version `needed` in the signed program lists of `source`, checked
/// as the service checks its own updates (the list's signature against the trusted keys, then
/// the setup file's size and SHA-256), and writes its setup file into `dir`. Returns the file's
/// name in `dir` and its version.
pub fn download_setup(
    source: &UpdateSource,
    needed: &str,
    dir: &Path,
    fetch: Fetch<'_>,
) -> Result<(String, String), String> {
    use crate::update::program::{self, ReleaseChannel};
    use sha2::{Digest, Sha256};

    let keys = source
        .trusted_keys
        .iter()
        .map(|key| crate::update::manifest::parse_key(key).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let channel = ReleaseChannel::parse(&source.channel).unwrap_or(ReleaseChannel::Stable);
    let read = |url: &str| -> Option<Result<program::ProgramManifest, String>> {
        if url.is_empty() {
            return None;
        }
        let list = (|| {
            let mut bytes = Vec::new();
            fetch(url, &mut bytes).map_err(|e| format!("the program list {url}: {e}"))?;
            let mut signature = Vec::new();
            fetch(&format!("{url}.sig"), &mut signature)
                .map_err(|e| format!("the signature of {url}: {e}"))?;
            program::verify(&bytes, &String::from_utf8_lossy(&signature), &keys)
                .map_err(|e| e.to_string())
        })();
        Some(list)
    };
    let stable = read(&source.program_list);
    let prerelease = if channel.takes_prereleases() {
        read(&source.prerelease_program_list)
    } else {
        None
    };
    let mut problems = Vec::new();
    let mut take = |list: Option<Result<program::ProgramManifest, String>>| match list {
        Some(Ok(list)) => Some(list),
        Some(Err(why)) => {
            problems.push(why);
            None
        }
        None => None,
    };
    let (stable, prerelease) = (take(stable), take(prerelease));
    let Some((_, list)) = program::choose(channel, stable.as_ref(), prerelease.as_ref()) else {
        return Err(if problems.is_empty() {
            "the folder names no program list to download DSA from".into()
        } else {
            problems.join("; ")
        });
    };
    if is_older(&list.version, needed) {
        return Err(format!(
            "the newest DSA published is {}, older than the {needed} this folder was last used with",
            list.version
        ));
    }
    let name = list
        .setup
        .url
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_string();
    let plain = !name.is_empty()
        && Path::new(&name)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && Path::new(&name).components().count() == 1;
    if !plain {
        return Err(format!(
            "the setup file's address {:?} does not end in a plain file name",
            list.setup.url
        ));
    }
    let mut setup = Vec::new();
    fetch(&list.setup.url, &mut setup)
        .map_err(|e| format!("downloading DSA {}: {e}", list.version))?;
    if setup.len() as u64 != list.setup.size {
        return Err(format!(
            "the downloaded setup file of DSA {} has {} bytes, not the {} the list gives",
            list.version,
            setup.len(),
            list.setup.size
        ));
    }
    let hash = crate::update::to_hex(&Sha256::digest(&setup));
    if !hash.eq_ignore_ascii_case(&list.setup.sha256) {
        return Err(format!(
            "the downloaded setup file of DSA {} does not have the SHA-256 the list gives",
            list.version
        ));
    }
    let part = dir.join(format!("{name}.part"));
    std::fs::write(&part, &setup).map_err(|e| format!("writing {}: {e}", part.display()))?;
    std::fs::rename(&part, dir.join(&name))
        .map_err(|e| format!("writing {}: {e}", dir.join(&name).display()))?;
    Ok((name, list.version.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> PortableFile {
        PortableFile::parse(
            r#"{
                "users": [{"name": "alice", "sid": "S-1-5-21-1-1001", "lastUsed": 5,
                           "lastComputer": "PC1"}],
                "lastDsaVersion": "1.2.3",
                "setup": "DSA-v1.2.3-win-x64-setup.exe",
                "setupVersion": "1.2.3"
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn fr46_portable_a_newer_dsa_is_downloaded_from_the_signed_program_list() {
        use ed25519_dalek::{Signer, SigningKey};
        use sha2::{Digest, Sha256};
        use std::collections::HashMap;

        let signer = SigningKey::from_bytes(&[3; 32]);
        let setup = b"the setup program of 1.4.0".to_vec();
        let list = format!(
            r#"{{"format": 1, "version": "1.4.0", "setup": {{"url": "https://example/DSA-v1.4.0-win-x64-setup.exe", "size": {}, "sha256": "{}"}}}}"#,
            setup.len(),
            crate::update::to_hex(&Sha256::digest(&setup))
        );
        let signature = crate::update::to_hex(&signer.sign(list.as_bytes()).to_bytes());
        let served: HashMap<String, Vec<u8>> = [
            (
                "https://example/program.json".to_string(),
                list.into_bytes(),
            ),
            (
                "https://example/program.json.sig".to_string(),
                signature.into_bytes(),
            ),
            (
                "https://example/DSA-v1.4.0-win-x64-setup.exe".to_string(),
                setup.clone(),
            ),
        ]
        .into();
        let fetch = |url: &str, out: &mut Vec<u8>| -> Result<(), String> {
            out.extend(served.get(url).ok_or("not found")?);
            Ok(())
        };
        let source = UpdateSource {
            program_list: "https://example/program.json".into(),
            prerelease_program_list: String::new(),
            channel: "stable".into(),
            trusted_keys: vec![crate::update::to_hex(signer.verifying_key().as_bytes())],
        };
        let dir = std::env::temp_dir().join(format!("dsa-portable-setup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (name, version) = download_setup(&source, "1.4.0", &dir, &fetch).unwrap();
        assert_eq!(name, "DSA-v1.4.0-win-x64-setup.exe");
        assert_eq!(version, "1.4.0");
        assert_eq!(std::fs::read(dir.join(&name)).unwrap(), setup);

        // Newer than anything published, signed by another key, or with another hash: nothing.
        assert!(download_setup(&source, "1.5.0", &dir, &fetch).is_err());
        let mut stranger = source.clone();
        stranger.trusted_keys = vec![crate::update::to_hex(
            SigningKey::from_bytes(&[4; 32]).verifying_key().as_bytes(),
        )];
        assert!(download_setup(&stranger, "1.4.0", &dir, &fetch).is_err());
        let tampered = |url: &str, out: &mut Vec<u8>| -> Result<(), String> {
            fetch(url, out)?;
            if url.ends_with(".exe") {
                out[0] ^= 1;
            }
            Ok(())
        };
        assert!(download_setup(&source, "1.4.0", &dir, &tampered).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr46_portable_file_reads_relative_folders_and_refuses_ones_outside() {
        let mut f = file();
        let layout = f.layout(Path::new(r"E:\DSA")).unwrap();
        assert_eq!(layout.configs, Path::new(r"E:\DSA").join("configs"));
        assert_eq!(layout.datas, Path::new(r"E:\DSA").join("datas"));
        assert_eq!(
            layout.key_backup("S-1-5-21-1-1001"),
            Path::new(r"E:\DSA")
                .join("datas")
                .join("S-1-5-21-1-1001")
                .join("keys-backup.dsakeys")
        );
        for bad in [
            "..\\x",
            "C:\\x",
            "",
            "a\\..\\..\\b",
            "../x",
            "\\x",
            "/x",
            ".",
            ".\\x",
            "C:x",
        ] {
            f.images = bad.into();
            assert!(f.layout(Path::new(r"E:\DSA")).is_err(), "{bad}");
        }
        assert!(
            PortableFile::parse(r#"{"setup": "s.exe", "setupVersion": "1.0.0", "extra": 1}"#)
                .is_err()
        );
        let round = PortableFile::parse(&file().to_json()).unwrap();
        assert_eq!(round, file());
    }

    #[test]
    fn fr46_portable_account_is_found_by_sid_then_by_name() {
        let mut f = file();
        assert_eq!(
            f.find_account("S-1-5-21-1-1001", "alice"),
            AccountMatch::Same(0)
        );
        assert_eq!(
            f.find_account("S-1-5-21-9-1001", "Alice"),
            AccountMatch::Moved {
                index: 0,
                old_sid: "S-1-5-21-1-1001".into()
            }
        );
        assert_eq!(
            f.find_account("S-1-5-21-9-1002", "bob"),
            AccountMatch::Unknown
        );
        let at = f.record_account(Some(0), "alice", "S-1-5-21-9-1001", "PC2", 9);
        assert_eq!(f.users[at].sid, "S-1-5-21-9-1001");
        assert_eq!(f.users[at].last_used, 9);
        let bob = f.record_account(None, "bob", "S-1-5-21-9-1002", "PC2", 10);
        assert_eq!(bob, 1);
        assert!(needs_key_restore(&file().users[0], "PC2"));
        assert!(!needs_key_restore(&file().users[0], "pc1"));
    }

    #[test]
    fn fr46_portable_plan_installs_updates_first_and_repoints() {
        let f = file();
        let root = Path::new(r"E:\DSA");
        assert_eq!(plan(&f, root, None), vec![Step::Install]);
        let here = Installed {
            version: "1.2.3".into(),
            portable_folder: Some(PathBuf::from(r"e:\dsa\")),
        };
        assert!(plan(&f, root, Some(&here)).is_empty());
        let older_elsewhere = Installed {
            version: "1.2.0".into(),
            portable_folder: Some(PathBuf::from(r"F:\DSA")),
        };
        assert_eq!(
            plan(&f, root, Some(&older_elsewhere)),
            vec![
                Step::Update {
                    installed: "1.2.0".into(),
                    needed: "1.2.3".into()
                },
                Step::Repoint
            ]
        );
        let normal = Installed {
            version: "1.3.0".into(),
            portable_folder: None,
        };
        assert_eq!(plan(&f, root, Some(&normal)), vec![Step::Repoint]);
        let mut newer = f.clone();
        newer.last_dsa_version = "1.4.0".into();
        assert_eq!(
            plan(&newer, root, Some(&normal)),
            vec![Step::Download {
                installed: Some("1.3.0".into()),
                needed: "1.4.0".into()
            }]
        );
    }
}
