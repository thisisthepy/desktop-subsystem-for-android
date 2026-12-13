//! `dsa-portable.exe`: runs DSA from a portable folder, which holds DSA's images, settings,
//! logs and each account's Android, beside this program and `portable.json`.
//!
//! Each run, once, with nothing left watching:
//!
//! 1. refuses a folder that is not on NTFS;
//! 2. installs DSA from the folder's setup program, or updates an older one first; when the
//!    folder was last used with a newer DSA than its setup program installs, downloads that
//!    one from the signed program list first;
//! 3. finds the account in `portable.json` by SID, else by name (a SID belongs to one
//!    computer), else asks whose data to continue;
//! 4. as an administrator: renames the account's folder to its SID here, sets the folders'
//!    access lists, and points the installation and its service at the folder;
//! 5. writes `apps` for the account at the folder's current paths;
//! 6. on another computer than last time, restores the account's KeyMint root key from its
//!    key backup, or does not open DSA and says why;
//! 7. records the run in `portable.json`, opens DSA's settings, and refreshes the key backup.
//!
//! `--prepare <old SID or -> <SID>` is step 4, in the elevated copy, on its own folder.

#[cfg(windows)]
fn main() {
    std::process::exit(windows::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("dsa-portable runs on Windows only");
    std::process::exit(1);
}

#[cfg(windows)]
mod windows {
    use std::io::{BufRead, Write};
    use std::path::{Path, PathBuf};

    use dsa_host_core::portable::{self, AccountMatch, Step};
    use dsa_host_windows::portable as host;

    pub fn run() -> i32 {
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        if arguments.first().map(String::as_str) == Some("--prepare") {
            return prepare(&arguments[1..]);
        }
        let words = host::texts(dsa_host_windows::ui_language::user_language());
        match open(&words) {
            Ok(code) => code,
            Err(why) => {
                eprintln!("{}", host::say(words.failed, &[("why", &why)]));
                1
            }
        }
    }

    fn folder() -> Result<PathBuf, String> {
        let exe = std::env::current_exe().map_err(|e| format!("this program's path: {e}"))?;
        exe.parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "this program has no folder".into())
    }

    /// The elevated copy's step, on the folder of this program. Whatever fails, reading
    /// `portable.json` included, its reason is left in a file there for the user's process,
    /// which shows it.
    fn prepare(arguments: &[String]) -> i32 {
        let result = folder().and_then(|root| {
            let done = (|| {
                let [old_sid, sid] = arguments else {
                    return Err(format!(
                        "the administrator's part was given {} arguments, not 2",
                        arguments.len()
                    ));
                };
                let layout = host::read_file(&root)?.layout(&root)?;
                let old_sid = (old_sid != "-").then_some(old_sid.as_str());
                host::prepare(&layout, old_sid, sid)
            })();
            if let Err(why) = &done {
                std::fs::write(host::prepare_error_file(&root), why).map_err(|e| {
                    format!("{why} (and the reason could not be written down: {e})")
                })?;
            }
            done
        });
        i32::from(result.is_err())
    }

    fn ask(question: &str) -> String {
        println!("{question}");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        line.trim().to_string()
    }

    fn open(words: &host::Texts) -> Result<i32, String> {
        let root = folder()?;
        let mut file = host::read_file(&root)?;
        let layout = file.layout(&root)?;
        if let Err(fs) = host::check_ntfs(&root) {
            eprintln!("{}", host::say(words.not_ntfs, &[("fs", &fs)]));
            return Ok(1);
        }

        let steps = portable::plan(&file, &root, host::installed().as_ref());
        let mut repoint = false;
        for step in &steps {
            match step {
                Step::Download { needed, .. } => {
                    println!("{}", host::say(words.downloading, &[("needed", needed)]));
                    host::download_setup(&mut file, &root, needed)?;
                    let layout = file.layout(&root)?;
                    host::run_setup(&layout)?;
                    repoint = true;
                }
                Step::Install | Step::Update { .. } => {
                    println!("{}", words.installing);
                    host::run_setup(&layout)?;
                    repoint = true;
                }
                Step::Repoint => repoint = true,
            }
        }

        let sid = dsa_host_windows::paths::current_sid()?;
        let name = host::account_name();
        let computer = host::computer_name();
        let (index, old_sid) = match file.find_account(&sid, &name) {
            AccountMatch::Same(index) => (Some(index), None),
            AccountMatch::Moved { index, old_sid } => (Some(index), Some(old_sid)),
            AccountMatch::Unknown if file.users.is_empty() => (None, None),
            AccountMatch::Unknown => {
                for (number, user) in file.users.iter().enumerate() {
                    println!("{}. {}", number + 1, user.name);
                }
                let answer = ask(&host::say(words.choose_account, &[("name", &name)]));
                match answer.parse::<usize>() {
                    Ok(number) if (1..=file.users.len()).contains(&number) => {
                        let index = number - 1;
                        (Some(index), Some(file.users[index].sid.clone()))
                    }
                    _ => (None, None),
                }
            }
        };
        let moved_computer = index
            .map(|index| portable::needs_key_restore(&file.users[index], &computer))
            .unwrap_or(false);

        if repoint || old_sid.is_some() || moved_computer || index.is_none() {
            let error_file = host::prepare_error_file(&root);
            let _ = std::fs::remove_file(&error_file);
            let arguments = format!("--prepare {} {sid}", old_sid.as_deref().unwrap_or("-"));
            match host::run_elevated(&arguments)? {
                host::Elevated::Refused => {
                    eprintln!("{}", words.admin_refused);
                    return Ok(1);
                }
                host::Elevated::Ended(0) => {}
                host::Elevated::Ended(code) => {
                    let why = std::fs::read_to_string(&error_file).unwrap_or_else(|e| {
                        format!(
                            "the administrator's part ended with {code} and left no reason ({e})"
                        )
                    });
                    let _ = std::fs::remove_file(&error_file);
                    return Err(why);
                }
            }
        }

        for problem in host::rewrite_apps(&layout, &sid) {
            eprintln!("{problem}");
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| time.as_secs())
            .unwrap_or_default();
        let index = file.record_account(index, &name, &sid, &computer, now);
        if moved_computer {
            let account = file.users[index].clone();
            if !account.keys_backed_up || !layout.key_backup(&account.sid).is_file() {
                eprintln!("{}", words.no_key_backup);
                return Ok(1);
            }
            let key = ask(words.ask_recovery_key);
            host::restore_keys(&layout, &account, &key)?;
        }
        if let Some(installed) = host::installed() {
            if !installed.version.is_empty()
                && !portable::is_older(&installed.version, &file.last_dsa_version)
            {
                file.last_dsa_version = installed.version;
            }
        }
        host::write_file(&root, &file)?;
        host::open_dsa()?;

        // The key backup follows the key, so the next computer opens what this one sealed.
        let account = file.users[index].clone();
        match host::back_up_keys(&layout, &account, !account.keys_backed_up) {
            Ok(key) => {
                if let Some(key) = key {
                    println!("{}", host::say(words.recovery_key, &[("key", &key)]));
                }
                file.users[index].keys_backed_up = true;
                host::write_file(&root, &file)?;
            }
            Err(why) => eprintln!("{why}"),
        }
        Ok(0)
    }
}
