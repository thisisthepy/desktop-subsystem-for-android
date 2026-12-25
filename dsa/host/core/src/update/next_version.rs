//! The next major version of DSA (2.0), which this version tells its user about and never
//! installs by itself.
//!
//! 2.0 is built another way, and a user's apps and data have to move into its shape first
//! ([`crate::v2_move`]). So it is not an update like the others: the ordinary program lists
//! never move a computer over a major version ([`super::program::decide`]), and 2.0 is offered
//! by a signed list of its own, which a version that cannot move the data never reads:
//!
//! ```json
//! {
//!   "format": 1,
//!   "version": "2.0.0",
//!   "android_major": 17,
//!   "setup": {"url": "https://.../setup-2.0.0.exe", "size": 123, "sha256": "..."},
//!   "return_to": {
//!     "version": "1.2.9",
//!     "setup": {"url": "https://.../setup-1.2.9.exe", "size": 123, "sha256": "..."}
//!   }
//! }
//! ```
//!
//! `return_to` is the version of this major that is put back when 2.0 does not start with the
//! user's data. It is never older than the version running, which may have written data an
//! older one cannot read.
//!
//! Each user is told once, and answers in the settings app: update now, later ([`Answer::Later`],
//! asked again after [`ASK_AGAIN`]) or stay on this version ([`Answer::Stay`], never asked
//! again; the settings app still offers the update). A user who does not answer is asked again
//! as if they had said later. What was offered and what each user answered is kept on the disk,
//! so a restart of the service neither asks twice nor forgets. Whether a user is due is looked
//! at when the service checks for updates and when their desktop connects; nothing runs a timer
//! for it.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};

use super::alerts::{AlertKind, Subject, UpdateAlert};
use super::program::{ProgramError, SetupFile, Version};
use super::store::Fetch;
use super::{check_signature, from_hex};

/// The format of the next version's list this build reads.
pub const FORMAT: u32 = 1;

/// How long after a user was asked, or answered later, they are asked again.
pub const ASK_AGAIN: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The signed list that offers the next major version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NextManifest {
    pub format: u32,
    /// The version offered.
    pub version: String,
    /// The major Android version of the image it boots: data of a newer Android cannot move.
    pub android_major: u32,
    pub setup: SetupFile,
    pub return_to: ReturnTo,
}

/// The version put back when the next one does not start with the user's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnTo {
    pub version: String,
    pub setup: SetupFile,
}

/// Checks `signature_hex` over `bytes` against `keys`, then the list itself. Nothing is parsed
/// before the signature has been verified.
pub fn verify(
    bytes: &[u8],
    signature_hex: &str,
    keys: &[VerifyingKey],
) -> Result<NextManifest, ProgramError> {
    check_signature(bytes, signature_hex, keys).map_err(ProgramError::BadSignature)?;
    let list: NextManifest =
        serde_json::from_slice(bytes).map_err(|e| ProgramError::BadList(e.to_string()))?;
    if list.format != FORMAT {
        return Err(ProgramError::BadList(format!(
            "the next version's list has format {} (this build reads format {FORMAT})",
            list.format
        )));
    }
    for (version, setup) in [
        (&list.version, &list.setup),
        (&list.return_to.version, &list.return_to.setup),
    ] {
        Version::parse(version).map_err(ProgramError::BadList)?;
        if from_hex::<32>(&setup.sha256).is_none() {
            return Err(ProgramError::BadList(format!(
                "the hash of the setup file of {version} is not SHA-256 in hexadecimal"
            )));
        }
    }
    Ok(list)
}

/// Whether `list` is an offer to a computer that runs `running`, or why it is not.
pub fn offered_to(running: &str, list: &NextManifest) -> Result<(), String> {
    let running = Version::parse(running)?;
    let next = Version::parse(&list.version)?;
    let back = Version::parse(&list.return_to.version)?;
    if next.major() <= running.major() {
        return Err(format!(
            "the next version's list offers DSA {next}, which is not a later major version than \
             the installed {running}"
        ));
    }
    if back.major() != running.major() || back < running {
        return Err(format!(
            "the next version's list names DSA {back} to go back to, which the data of the \
             installed {running} may not work with, so DSA {next} is not offered"
        ));
    }
    Ok(())
}

/// What a user answered when told about the next version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    /// Ask again after [`ASK_AGAIN`].
    Later,
    /// Never ask again.
    Stay,
}

/// What is known of one user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserAnswer {
    #[serde(default)]
    answer: Option<Answer>,
    /// When they were last told or last answered, in seconds since 1970.
    at: u64,
}

impl UserAnswer {
    /// Whether a user of whom this is known is told at `now`. A clock set back to before the
    /// last time counts as no time gone by.
    fn due(&self, now: u64) -> bool {
        self.answer != Some(Answer::Stay) && now.saturating_sub(self.at) >= ASK_AGAIN.as_secs()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    /// The offer read last.
    #[serde(default)]
    offer: Option<NextManifest>,
    #[serde(default)]
    users: BTreeMap<String, UserAnswer>,
}

/// Where the next version is learnt from and where its state is kept.
pub struct NextVersionSettings {
    /// The signed list, its signature at the same URL plus `.sig`.
    pub list_url: String,
    pub keys: Vec<VerifyingKey>,
    /// The version of DSA that is running.
    pub running: String,
    /// The file the offer and the answers are kept in.
    pub state: PathBuf,
}

/// Tells the time, in seconds since 1970.
pub type Clock = Box<dyn Fn() -> u64 + Send + Sync>;

/// The time now, in seconds since 1970.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The offer of the next version and each user's answer.
pub struct NextVersion {
    settings: NextVersionSettings,
    clock: Clock,
    kept: Mutex<Kept>,
    /// Rung when a user may be due to be told.
    bells: crate::queue::Bells,
}

impl NextVersion {
    /// Reads what was kept. A file that cannot be read is an error of its own: the answers in it
    /// are the user's.
    pub fn open(settings: NextVersionSettings, clock: Clock) -> Result<NextVersion, String> {
        let kept = match fs::read(&settings.state) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("reading {}: {e}", settings.state.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Kept::default(),
            Err(e) => return Err(format!("reading {}: {e}", settings.state.display())),
        };
        Ok(NextVersion {
            settings,
            clock,
            kept: Mutex::new(kept),
            bells: crate::queue::Bells::default(),
        })
    }

    /// The next version with `offer` read already, kept nowhere.
    #[cfg(test)]
    pub(crate) fn offering(offer: NextManifest, running: &str, state: PathBuf) -> NextVersion {
        NextVersion {
            settings: NextVersionSettings {
                list_url: String::new(),
                keys: Vec::new(),
                running: running.into(),
                state,
            },
            clock: Box::new(now),
            kept: Mutex::new(Kept {
                offer: Some(offer),
                users: BTreeMap::new(),
            }),
            bells: crate::queue::Bells::default(),
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes what is kept, on the disk first.
    fn change(&self, change: impl FnOnce(&mut Kept)) -> Result<(), String> {
        let mut kept = self.kept();
        let mut new = kept.clone();
        change(&mut new);
        if new != *kept {
            write(&self.settings.state, &new)?;
            *kept = new;
        }
        Ok(())
    }

    /// The version offered to this computer now, if one is.
    pub fn offer(&self) -> Option<NextManifest> {
        self.kept()
            .offer
            .clone()
            .filter(|list| offered_to(&self.settings.running, list).is_ok())
    }

    /// Reads the list and keeps what it offers. Until 2.0 is published there is no list, which
    /// is an error here like any other list that cannot be read, and tells nobody anything; an
    /// offer read before stays.
    pub fn check(&self, fetch: &dyn Fetch) -> Result<NextManifest, ProgramError> {
        let url = &self.settings.list_url;
        let mut bytes = Vec::new();
        fetch
            .fetch(url, &mut bytes)
            .map_err(|e| ProgramError::Download(format!("the next version's list: {e}")))?;
        let mut signature = Vec::new();
        fetch
            .fetch(&format!("{url}.sig"), &mut signature)
            .map_err(|e| ProgramError::BadSignature(format!("fetching the signature: {e}")))?;
        let list = verify(
            &bytes,
            &String::from_utf8_lossy(&signature),
            &self.settings.keys,
        )?;
        offered_to(&self.settings.running, &list).map_err(ProgramError::Refused)?;
        self.change(|kept| kept.offer = Some(list.clone()))
            .map_err(ProgramError::Store)?;
        // Also when nothing changed: a user who said later may be due by now.
        self.bells.ring();
        Ok(list)
    }

    /// The news of the next version, when `user` is due to be told.
    pub fn untold(&self, user: &str) -> Option<UpdateAlert> {
        let offer = self.offer()?;
        let due = self
            .kept()
            .users
            .get(user)
            .is_none_or(|known| known.due((self.clock)()));
        due.then(|| UpdateAlert::new(Subject::Next, AlertKind::Offered, offer.version))
    }

    /// `user`'s desktop showed `alert`. Says nothing of another alert.
    pub fn told(&self, user: &str, alert: &UpdateAlert) -> Result<(), String> {
        if (alert.subject, alert.kind) != (Subject::Next, AlertKind::Offered) {
            return Ok(());
        }
        let at = (self.clock)();
        self.change(|kept| kept.users.entry(user.to_string()).or_default().at = at)
    }

    /// What `user` answered last.
    pub fn answer_of(&self, user: &str) -> Option<Answer> {
        self.kept().users.get(user).and_then(|known| known.answer)
    }

    /// Keeps `user`'s answer.
    pub fn answer(&self, user: &str, answer: Answer) -> Result<(), String> {
        let at = (self.clock)();
        self.change(|kept| {
            kept.users.insert(
                user.to_string(),
                UserAnswer {
                    answer: Some(answer),
                    at,
                },
            );
        })
    }

    /// Rings `bell` when a user may be due to be told.
    pub fn ring_on(&self, bell: &crate::queue::Bell) {
        self.bells.add(bell.clone());
    }
}

/// Puts `kept` at `path`, whole or not at all.
fn write(path: &Path, kept: &Kept) -> Result<(), String> {
    let wrote = |e: io::Error| format!("writing {}: {e}", path.display());
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(wrote)?;
    }
    let new = path.with_extension("json.new");
    let mut file = fs::File::create(&new).map_err(wrote)?;
    file.write_all(&serde_json::to_vec_pretty(kept).expect("the state serialises"))
        .and_then(|()| file.sync_all())
        .map_err(wrote)?;
    drop(file);
    fs::rename(&new, path).map_err(wrote)
}

#[cfg(test)]
mod tests;
