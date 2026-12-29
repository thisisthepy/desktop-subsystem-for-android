//! `dsa next-version` and `dsa data-backup`: the choice of the next major version of DSA, and a
//! backup of the user's Android data as one file.
//!
//! ```text
//! dsa next-version [status | later | stay] [--json]
//! dsa next-version update (--backup <file> | --without-backup) [--other-accounts] [--json]
//! dsa data-backup <file> [--json]
//! dsa data-backup restore <file> --yes [--json]
//! ```
//!
//! The next major version keeps Android's data another way, so it is never installed by itself.
//! `dsa next-version` says whether one is there, what the user answered, the free space the move
//! needs, which other accounts' data moves too, and what keeps it from starting. `later` has
//! DSA ask again after a while, and `stay` never again. `update` starts it: with `--backup` the
//! data is backed up to that file first; `--without-backup` says that the user goes on although
//! the update cannot be undone then, and `--other-accounts` that they go on with the data of
//! the accounts named. It returns once the data has moved and the installation begins. With
//! `--json` the state is `version` (null when none is offered), `answer` (`later`, `stay` or
//! null), `needs` (each `volume`, `needed_bytes`, `free_bytes` and `short_bytes`),
//! `other_accounts` and `obstacle` (null when it can start), and the update prints `installing`
//! and `detail`.
//!
//! `dsa data-backup <file>` stops Android and writes its whole data to one file, with the key
//! that opens it sealed for this account on this computer, so `restore` works here and for this
//! account only. `restore` stops Android and replaces its data with the file's; a file that is
//! damaged changes nothing. With `--json` both print `path`, `bytes`, `made_at` (seconds since
//! 1970) and `dsa_version`.

use std::path::{Path, PathBuf};

use dsa_host_core::host_api::{DataBackup, HostApiClient};
use dsa_host_core::update::next_version::Answer;
use dsa_host_core::v2_update::{NextState, Start};
use serde_json::json;

use crate::human_size;

pub const NEXT_USAGE: &str = "usage: dsa next-version [status | later | stay | \
     update (--backup <file> | --without-backup) [--other-accounts]] [--json]";
pub const BACKUP_USAGE: &str =
    "usage: dsa data-backup <file> [--json] | dsa data-backup restore <file> --yes [--json]";

/// What restoring a backup replaces.
pub const RESTORE_WARNING: &str = "Restoring replaces Android's data with the backup's: apps, \
     accounts and data newer than the backup are lost. Android stops first. This cannot be \
     undone.";

/// What to do about the next major version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextAction {
    Status,
    Answer(Answer),
    Update(Start),
}

/// What to do with a backup of Android's data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupAction {
    Save(PathBuf),
    Restore(PathBuf),
}

/// Reads the words after `dsa next-version`.
pub fn parse_next(words: &[String]) -> Result<NextAction, String> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["status"] => Ok(NextAction::Status),
        ["later"] => Ok(NextAction::Answer(Answer::Later)),
        ["stay"] => Ok(NextAction::Answer(Answer::Stay)),
        ["update", flags @ ..] => {
            let mut start = Start::default();
            let mut flags = flags.iter();
            while let Some(flag) = flags.next() {
                match *flag {
                    "--backup" => {
                        let file = flags
                            .next()
                            .filter(|file| !file.starts_with("--"))
                            .ok_or_else(|| {
                                format!("--backup needs the file to back up to\n{NEXT_USAGE}")
                            })?;
                        start.backup = Some(file.into());
                    }
                    "--without-backup" => start.without_backup = true,
                    "--other-accounts" => start.other_accounts = true,
                    _ => return Err(NEXT_USAGE.into()),
                }
            }
            if start.backup.is_some() && start.without_backup {
                return Err(format!(
                    "--backup and --without-backup cannot go together\n{NEXT_USAGE}"
                ));
            }
            Ok(NextAction::Update(start))
        }
        _ => Err(NEXT_USAGE.into()),
    }
}

/// Reads the words after `dsa data-backup`.
pub fn parse_backup(words: &[String]) -> Result<BackupAction, String> {
    match words {
        [file] if file != "restore" => Ok(BackupAction::Save(file.into())),
        [word, file] if word == "restore" => Ok(BackupAction::Restore(file.into())),
        _ => Err(BACKUP_USAGE.into()),
    }
}

/// The file as the service can find it, from whatever folder it runs in.
fn full(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// `dsa next-version`.
pub fn next_version(
    action: &NextAction,
    json: bool,
    client: &mut HostApiClient,
) -> Result<String, String> {
    match action {
        NextAction::Status => {
            let state = client.next_version().map_err(|e| e.to_string())?;
            Ok(if json {
                state_json(&state).to_string()
            } else {
                describe(&state)
            })
        }
        NextAction::Answer(answer) => {
            client
                .answer_next_version(*answer)
                .map_err(|e| e.to_string())?;
            let (word, text) = match answer {
                Answer::Later => ("later", "DSA asks again after a while"),
                Answer::Stay => (
                    "stay",
                    "DSA stays on this major version and does not ask again; dsa next-version \
                     update still updates it",
                ),
            };
            Ok(if json {
                json!({ "answer": word }).to_string()
            } else {
                text.into()
            })
        }
        NextAction::Update(start) => {
            let start = Start {
                backup: start.backup.as_deref().map(full).transpose()?,
                ..start.clone()
            };
            let update = client
                .start_next_version(&start)
                .map_err(|e| e.to_string())?;
            Ok(if json {
                json!({ "installing": update.installing, "detail": update.detail }).to_string()
            } else {
                update.detail
            })
        }
    }
}

/// `dsa data-backup`.
pub fn data_backup(
    action: &BackupAction,
    yes: bool,
    json: bool,
    client: &mut HostApiClient,
) -> Result<String, String> {
    let (backup, done) = match action {
        BackupAction::Save(file) => (client.back_up_data(&full(file)?), "is backed up to"),
        BackupAction::Restore(file) => {
            if !yes {
                return Err(format!(
                    "{RESTORE_WARNING}\nRun dsa data-backup restore <file> --yes to restore."
                ));
            }
            (
                client.restore_data(&full(file)?),
                "was replaced with the backup",
            )
        }
    };
    let backup = backup.map_err(|e| e.to_string())?;
    Ok(if json {
        backup_json(&backup).to_string()
    } else {
        format!(
            "Android's data {done} {} ({})",
            backup.path,
            human_size(backup.bytes)
        )
    })
}

fn state_json(state: &NextState) -> serde_json::Value {
    json!({
        "version": state.version,
        "answer": state.answer.map(|answer| match answer {
            Answer::Later => "later",
            Answer::Stay => "stay",
        }),
        "needs": state.needs.iter().map(|need| json!({
            "volume": need.volume,
            "needed_bytes": need.needed,
            "free_bytes": need.free,
            "short_bytes": need.short(),
        })).collect::<Vec<_>>(),
        "other_accounts": state.others,
        "obstacle": state.obstacle,
    })
}

fn backup_json(backup: &DataBackup) -> serde_json::Value {
    json!({
        "path": backup.path,
        "bytes": backup.bytes,
        "made_at": backup.made_at,
        "dsa_version": backup.dsa_version,
    })
}

fn describe(state: &NextState) -> String {
    let Some(version) = &state.version else {
        return "There is no next major version of DSA to choose yet".into();
    };
    let mut lines = vec![format!(
        "DSA {version} can be installed. It keeps Android's data in another way: your apps and \
         data move to it, and the old data is removed only after DSA {version} has opened them."
    )];
    match state.answer {
        Some(Answer::Later) => lines.push("You chose to be asked again later.".into()),
        Some(Answer::Stay) => lines.push("You chose to stay on this major version.".into()),
        None => {}
    }
    for need in &state.needs {
        lines.push(format!(
            "Free space on {}: {} needed, {} free",
            need.volume,
            human_size(need.needed),
            human_size(need.free)
        ));
    }
    if !state.others.is_empty() {
        lines.push(format!(
            "The Android data of these accounts moves too: {}",
            state.others.join(", ")
        ));
    }
    lines.push(match &state.obstacle {
        Some(why) => format!("It cannot start now: {why}"),
        None => "Start it with dsa next-version update --backup <file>".into(),
    });
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::v2_move::Need;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn fr55_the_next_version_is_answered_or_started_from_the_command_line() {
        assert_eq!(parse_next(&[]), Ok(NextAction::Status));
        assert_eq!(
            parse_next(&words("later")),
            Ok(NextAction::Answer(Answer::Later))
        );
        assert_eq!(
            parse_next(&words("stay")),
            Ok(NextAction::Answer(Answer::Stay))
        );
        assert_eq!(
            parse_next(&words("update --backup E:/a.dsabackup --other-accounts")),
            Ok(NextAction::Update(Start {
                backup: Some("E:/a.dsabackup".into()),
                without_backup: false,
                other_accounts: true,
            }))
        );
        for wrong in [
            "now",
            "update --backup",
            "update --backup --other-accounts",
            "update --backup a --without-backup",
        ] {
            assert!(parse_next(&words(wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn fr56_what_the_move_needs_and_what_is_missing_is_said() {
        let state = NextState {
            version: Some("2.0.0".into()),
            answer: Some(Answer::Later),
            needs: vec![Need {
                volume: "C:\\".into(),
                needed: 5 << 30,
                free: 2 << 30,
            }],
            others: vec!["PC\\bob".into()],
            obstacle: Some("there is not enough free space".into()),
        };
        let text = describe(&state);
        for part in [
            "2.0.0",
            "C:\\",
            "PC\\bob",
            "cannot start now: there is not enough free space",
        ] {
            assert!(text.contains(part), "{part} is not in {text}");
        }
        assert_eq!(state_json(&state)["needs"][0]["short_bytes"], 3u64 << 30);
        assert_eq!(state_json(&state)["answer"], "later");
        assert_eq!(
            state_json(&NextState::default())["version"],
            serde_json::Value::Null
        );
    }
}
