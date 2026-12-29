//! What the user can do about 2.0, and about a backup of their Android data as one file: the
//! rules the settings app, the command line and the service share. The platform does the work
//! ([`UpdateHost`]).
//!
//! The update starts only when the user asked for it, and only with a backup made as part of it
//! or with their word that they go on without one. Then every Android stops, the room the move
//! needs is looked at before anything is written, the backup is made, and each user's data is
//! carried ([`crate::v2_move`]). Whatever ends it there, this version goes on as it was. Once
//! the helper has it, no Android starts here any more.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use crate::data_backup::Header;
use crate::data_reset::RESET_STOP_WAIT;
use crate::host_api::{ProgramPhase, ProgramUpdate, UserAndroid, UserAndroids};
use crate::session::SessionState;
use crate::update::next_version::{Answer, NextManifest, NextVersion};
use crate::update::program_service::ProgramStatus;
use crate::v2_move::{needs, shortage, MovingUser, Need};

/// How long the service waits for every Android to stop.
const STOP_WAIT: Duration = RESET_STOP_WAIT;

/// How long a client waits for the answer to a backup, a restore or the start of the update.
/// Each reads and writes a user's whole data, up to hundreds of gigabytes on a hard disk; what
/// it is doing meanwhile is in the status.
pub const ANSWER_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

/// What the platform does for the update and the backup.
pub trait UpdateHost: Send + Sync {
    /// Every account of this computer with Android data in a VM disk.
    fn users(&self) -> Result<Vec<MovingUser>, String>;
    /// The account's name, as its owner knows it.
    fn name_of(&self, user: &MovingUser) -> String;
    /// Why the data of `user` cannot move now, in words that say what to do about it.
    fn obstacle(&self, user: &MovingUser) -> Option<String>;
    /// Whether `user`'s keys open now and can be sealed for the next version, which both change
    /// nothing. The text says what to do about it when they cannot.
    fn keys_ready(&self, user: &MovingUser) -> Result<(), String>;
    /// The room a copy of `user`'s add-ons takes on the volume they are on.
    fn addons_need(&self, user: &MovingUser) -> Result<Need, String>;
    /// The room carrying `user`'s data takes, on the volume of their VM disk. An estimate while
    /// their Android runs.
    fn carry_need(&self, user: &MovingUser) -> Result<Need, String>;
    /// The room `user`'s backup takes on the volume of `target`.
    fn backup_need(&self, user: &MovingUser, target: &Path) -> Result<Need, String>;
    /// The room the setup files take on the volume they are kept on.
    fn setup_need(&self, next: &NextManifest) -> Result<Need, String>;
    /// Writes `user`'s data to `target`, checked, or leaves nothing there. Their Android is
    /// stopped.
    fn back_up(&self, user: &MovingUser, target: &Path) -> Result<Header, String>;
    /// Puts the data in `source` in place of `user`'s. Their Android is stopped. On an error
    /// their data is as it was.
    fn restore(&self, user: &str, source: &Path) -> Result<Header, String>;
    /// Prepares the move to `next` and hands it to the helper ([`crate::v2_move::Move::prepare`]);
    /// `phase` is told what it does.
    fn move_to(
        &self,
        next: &NextManifest,
        users: Vec<MovingUser>,
        phase: &dyn Fn(ProgramPhase),
    ) -> Result<(), String>;
}

/// What the user chose when they started the update.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Start {
    /// Where their data is backed up to first.
    pub backup: Option<PathBuf>,
    /// They were told that without a backup this cannot be undone, and go on.
    pub without_backup: bool,
    /// They were told which other accounts' data moves too, and go on.
    pub other_accounts: bool,
}

/// What there is to say about 2.0 to one user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NextState {
    /// The version offered; `None` when none is.
    pub version: Option<String>,
    pub answer: Option<Answer>,
    /// The room the move needs, by volume.
    pub needs: Vec<Need>,
    /// The other accounts of this computer whose data moves too.
    pub others: Vec<String>,
    /// Why the update cannot start now, when it cannot.
    pub obstacle: Option<String>,
}

/// The backup of a user's data and their update to 2.0.
pub struct V2Update {
    host: Arc<dyn UpdateHost>,
    androids: Arc<dyn UserAndroids>,
    status: Arc<ProgramStatus>,
    /// One of them at a time.
    busy: Mutex<()>,
}

impl V2Update {
    pub fn new(
        host: Arc<dyn UpdateHost>,
        androids: Arc<dyn UserAndroids>,
        status: Arc<ProgramStatus>,
    ) -> V2Update {
        V2Update {
            host,
            androids,
            status,
            busy: Mutex::new(()),
        }
    }

    fn next(&self) -> Option<&Arc<NextVersion>> {
        self.status.next()
    }

    fn take(&self) -> Result<MutexGuard<'_, ()>, String> {
        match self.busy.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::Poisoned(guard)) => Ok(guard.into_inner()),
            Err(TryLockError::WouldBlock) => {
                Err("a backup, a restore or the update is under way; try again after it".into())
            }
        }
    }

    /// Where 2.0 stands for `user`.
    pub fn state(&self, user: &str) -> NextState {
        let Some((next, offer)) = self
            .next()
            .and_then(|next| next.offer().map(|offer| (next, offer)))
        else {
            return NextState::default();
        };
        let mut state = NextState {
            version: Some(offer.version.clone()),
            answer: next.answer_of(user),
            ..NextState::default()
        };
        let looked = self.host.users().and_then(|users| {
            state.others = self.others(&users, user);
            state.obstacle = users.iter().find_map(|user| self.host.obstacle(user));
            let mut each = self.carry_needs(&users)?;
            each.push(self.host.setup_need(&offer)?);
            state.needs = add_up(each);
            Ok(())
        });
        if let Err(why) = looked {
            state.obstacle.get_or_insert(why);
        }
        if state.obstacle.is_none() {
            state.obstacle = shortage(&state.needs);
        }
        state
    }

    fn others(&self, users: &[MovingUser], user: &str) -> Vec<String> {
        users
            .iter()
            .filter(|other| other.id != user)
            .map(|other| self.host.name_of(other))
            .collect()
    }

    fn carry_needs(&self, users: &[MovingUser]) -> Result<Vec<Need>, String> {
        let mut each = Vec::new();
        for user in users {
            each.push(self.host.carry_need(user)?);
            each.push(self.host.addons_need(user)?);
        }
        Ok(each)
    }

    /// Keeps `user`'s answer to the offer.
    pub fn answer(&self, user: &str, answer: Answer) -> Result<(), String> {
        self.next()
            .filter(|next| next.offer().is_some())
            .ok_or(NOTHING_OFFERED)?
            .answer(user, answer)
    }

    /// Starts the update for the whole computer, as `user` chose it. Returns once the helper has
    /// it, which stops this service and installs 2.0. On an error nothing changed.
    pub fn start(&self, user: &str, start: &Start) -> Result<ProgramUpdate, String> {
        let offer = self
            .next()
            .and_then(|next| next.offer())
            .ok_or(NOTHING_OFFERED)?;
        let _busy = self.take()?;
        let users = self.host.users()?;
        let own = users.iter().find(|moving| moving.id == user).cloned();
        let own = own.as_ref();
        // Nobody's data is at stake where there is none.
        if own.is_some() && start.backup.is_none() && !start.without_backup {
            return Err(
                "choose where to back up Android's data first, or say that you go on without a \
                 backup; the update cannot be undone then"
                    .into(),
            );
        }
        let others = self.others(&users, user);
        if !others.is_empty() && !start.other_accounts {
            return Err(format!(
                "the Android data of other accounts on this computer moves too, and is not backed \
                 up by you: {}; say that you go on with them",
                others.join(", ")
            ));
        }
        if let Some(why) = users.iter().find_map(|user| self.host.obstacle(user)) {
            return Err(why);
        }
        // Before a backup that may take hours, and before anything stops.
        for moving in &users {
            self.host.keys_ready(moving)?;
        }
        // No Android starts and no other update of DSA begins from here on.
        if !self.status.hold(&offer.version) {
            return Err("DSA is being updated already".into());
        }
        let phase = |phase| self.status.set_progress(phase, &offer.version);
        let started = (|| {
            phase(ProgramPhase::StoppingAndroid);
            self.stop_every_android()?;
            // Looked at again now that nothing writes the disks, before anything is written.
            let mut each = self.carry_needs(&users)?;
            each.push(self.host.setup_need(&offer)?);
            let backup = start.backup.as_deref().zip(own);
            if let Some((target, own)) = backup {
                each.push(self.host.backup_need(own, target)?);
            }
            if let Some(why) = shortage(&add_up(each)) {
                return Err(why);
            }
            if let Some((target, own)) = backup {
                phase(ProgramPhase::BackingUp);
                self.host.back_up(own, target)?;
            }
            self.host.move_to(&offer, users, &phase)
        })();
        match started {
            Ok(()) => Ok(ProgramUpdate {
                installing: Some(offer.version.clone()),
                detail: format!(
                    "the data is ready, and DSA {} is being installed; Android's old data is \
                     removed only after DSA {} has opened the new",
                    offer.version, offer.version
                ),
            }),
            Err(why) => {
                self.status.clear_progress();
                self.status.hold_starts(None);
                Err(why)
            }
        }
    }

    fn stop_every_android(&self) -> Result<(), String> {
        let running = self.androids.stop_all(STOP_WAIT);
        if running.is_empty() {
            return Ok(());
        }
        Err(format!(
            "these users' Android did not stop in time, so nothing was changed: {}",
            running
                .iter()
                .map(|(user, state)| format!("{user} ({state})"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    /// Backs `user`'s data up to `target`. Their Android stops first, and may start again after.
    pub fn back_up(&self, user: &str, target: &Path) -> Result<Header, String> {
        let _busy = self.take()?;
        let own = self
            .host
            .users()?
            .into_iter()
            .find(|moving| moving.id == user)
            .ok_or("there is no Android data to back up: Android has never been started")?;
        self.with_android_stopped(user, "backed up", || {
            if let Some(why) = shortage(&[self.host.backup_need(&own, target)?]) {
                return Err(why);
            }
            self.host.back_up(&own, target)
        })
    }

    /// Puts the data in `source` in place of `user`'s. Their Android stops first.
    pub fn restore(&self, user: &str, source: &Path) -> Result<Header, String> {
        let _busy = self.take()?;
        self.with_android_stopped(user, "replaced", || self.host.restore(user, source))
    }

    /// Runs `work` while the Android of `user` is stopped and none starts.
    fn with_android_stopped<T>(
        &self,
        user: &str,
        done: &str,
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let android = self.androids.android(user)?;
        let ran = android.state() != SessionState::Stopped;
        let held = Held::take(
            &self.status,
            &format!("Android's data is being {done}; Android can start again when that is done"),
        )?;
        let worked = stop(android.as_ref())
            .map_err(|why| format!("{why}, so its data was not {done}; stop it and try again"))
            .and_then(|()| work());
        drop(held);
        if ran {
            android.start_because("the end of the work on its data");
        }
        worked
    }
}

const NOTHING_OFFERED: &str = "there is no next major version to choose yet";

/// Starts held back until this is dropped, however the work ends.
struct Held<'a>(&'a ProgramStatus);

impl<'a> Held<'a> {
    fn take(status: &'a ProgramStatus, what: &str) -> Result<Held<'a>, String> {
        if status.hold_for(what) {
            Ok(Held(status))
        } else {
            Err("DSA is being updated; try again after it".into())
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.hold_starts(None);
    }
}

fn stop(android: &dyn UserAndroid) -> Result<(), String> {
    crate::data_reset::stop_android(android, STOP_WAIT).map_err(|state| {
        format!(
            "Android did not stop within {} s (it is {state})",
            STOP_WAIT.as_secs()
        )
    })
}

fn add_up(each: Vec<Need>) -> Vec<Need> {
    needs(
        each.into_iter()
            .map(|need| (need.volume, need.free, need.needed)),
    )
}

#[cfg(test)]
mod tests;
