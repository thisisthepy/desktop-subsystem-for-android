//! The backup of a user's Android data as one file, and what the update to 2.0 needs from
//! Windows ([`dsa_host_core::v2_update`]).
//!
//! The data is read by the service, with every file held so that nothing writes it meanwhile.
//! The backup is the user's own file: it is made, read back, named and opened with the user's
//! rights, so the service writes nowhere the user could not.

use std::fs::{self, File};
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dsa_host_core::data_backup::{
    finish_restore, fits_android, space_needed, verify_backup, write_backup, Header, Restore,
    Source, UserFiles, DISK, FORMAT, KEYMINT_ROOT_KEY,
};
use dsa_host_core::host_api::ProgramPhase;
use dsa_host_core::host_keys::{HostKeyStore, KeyPurpose};
use dsa_host_core::update::next_version::{now, NextManifest};
use dsa_host_core::update::program::Version;
use dsa_host_core::update::store::ImageStore;
use dsa_host_core::v2_carry::space_needed_for;
use dsa_host_core::v2_move::{MovingUser, Need};
use dsa_host_core::v2_update::UpdateHost;
use dsa_transport::Stop;

use crate::disk_return::Compactions;
use crate::durable_files::{move_file, WindowsFiles};
use crate::host_config::HostConfig;
use crate::safe_fs::{as_user, guard_below, hold_to_read, GuardedDir};
use crate::v2_carry::open_vm_disk;
use crate::v2_move::{move_folder, WindowsMove};

/// [`UpdateHost`] on Windows.
pub struct WindowsUpdate {
    config: HostConfig,
    /// The image store the next start boots from, if the service uses one.
    images: Option<Arc<ImageStore>>,
    build: String,
}

/// The accounts of this computer whose Android disk is in their own profile.
fn profile_users(config: &HostConfig) -> Vec<MovingUser> {
    crate::profile::profiles()
        .into_iter()
        .filter(|(sid, _)| crate::vm::is_sid(sid))
        .filter_map(|(sid, _)| {
            let vm = config.user_vm(&sid).ok().filter(|vm| vm.disk_in_profile)?;
            Some(MovingUser::new(&sid, vm.config.data_disk))
        })
        .collect()
}

/// Finishes, or throws away, a restore that was cut off, for every user: called as the service
/// starts, before anybody's Android does.
pub fn finish_restores(config: &HostConfig, build: &str) {
    for user in profile_users(config) {
        match finish_restore(&user.files(), &WindowsFiles) {
            Ok(false) => {}
            Ok(true) => eprintln!(
                "{build}: {}: the restore of their Android data that was cut off is finished",
                user.id
            ),
            Err(why) => eprintln!(
                "{build}: {}: finishing the restore of their Android data: {why}",
                user.id
            ),
        }
    }
}

/// The volume that holds the folder of `path`, as Windows names it, such as `C:\`.
fn volume_name(path: &Path) -> String {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut root = [0u16; 512];
    // SAFETY: a NUL-terminated path and a buffer of the length given.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return path.display().to_string();
    }
    let end = root.iter().position(|c| *c == 0).unwrap_or(root.len());
    String::from_utf16_lossy(&root[..end])
}

fn need_at(path: &Path, needed: u64) -> Result<Need, String> {
    Ok(Need {
        volume: volume_name(path),
        needed,
        free: crate::disk_return::volume(path)?.free_bytes,
    })
}

/// Opens every file of the user's data, held so that nothing writes, moves or removes it.
fn sources(files: &UserFiles) -> Result<Vec<Source>, String> {
    let mut sources = Vec::new();
    for (name, path) in files.all() {
        let file = if name == DISK {
            crate::safe_fs::check_plain_file(&path)?
                .then(|| open_vm_disk(&path))
                .transpose()?
        } else {
            hold_to_read(&path)?
        };
        if let Some(file) = file {
            let size = file
                .metadata()
                .map_err(|e| format!("reading {}: {e}", path.display()))?
                .len();
            sources.push(Source { name, file, size });
        }
    }
    Ok(sources)
}

impl WindowsUpdate {
    pub fn new(config: HostConfig, images: Option<Arc<ImageStore>>, build: &str) -> WindowsUpdate {
        WindowsUpdate {
            config,
            images,
            build: build.to_string(),
        }
    }

    /// The user's files, when they are in their own profile: a disk that the configuration keeps
    /// elsewhere is the administrator's to move.
    fn files_of(&self, sid: &str) -> Result<UserFiles, String> {
        let vm = self.config.user_vm(sid).map_err(|e| e.to_string())?;
        if !vm.disk_in_profile {
            return Err(elsewhere(&vm.config.data_disk));
        }
        // A compaction from the last stop has the disk open.
        Compactions::global().wait(&vm.config.data_disk);
        Ok(UserFiles::of_disk(&vm.config.data_disk))
    }

    /// The Android the next start boots.
    fn android_major(&self) -> Option<u32> {
        let store = self.images.as_deref()?;
        store.state().ok().map(|state| state.current.android_major)
    }
}

fn elsewhere(disk: &Path) -> String {
    format!(
        "the configuration's data_dir keeps Android's data in {}, outside the user's profile, \
         where DSA does not move or back it up by itself",
        disk.display()
    )
}

/// Removes the half-written file `path` when it is dropped, with the user's rights, unless it
/// was kept.
struct Unfinished<'a> {
    sid: &'a str,
    path: PathBuf,
}

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        let _ = as_user(self.sid, || fs::remove_file(&self.path));
    }
}

impl UpdateHost for WindowsUpdate {
    fn users(&self) -> Result<Vec<MovingUser>, String> {
        let machine = self.config.machine_root();
        let mut users = Vec::new();
        for (sid, _) in crate::profile::profiles() {
            if !crate::vm::is_sid(&sid) {
                continue;
            }
            let Ok(vm) = self.config.user_vm(&sid) else {
                continue;
            };
            let disk = vm.config.data_disk;
            // Someone signed out may keep their data where only their own registry says; that
            // they used Android at all is in the machine's folder.
            let used = disk.exists()
                || (crate::window_manager::user_token(&sid).is_err()
                    && machine
                        .user_addon_disk(&sid)
                        .parent()
                        .is_some_and(Path::exists));
            // A disk nothing was ever written to holds nobody's data. One in use is written.
            let blank = matches!(space_needed_for(&disk, open_vm_disk), Ok(None));
            if used && !blank {
                users.push(MovingUser::new(&sid, disk));
            }
        }
        Ok(users)
    }

    fn name_of(&self, user: &MovingUser) -> String {
        let name = crate::root_approval::account_name(&user.id);
        if name.is_empty() {
            user.id.clone()
        } else {
            name
        }
    }

    fn obstacle(&self, user: &MovingUser) -> Option<String> {
        let in_profile = self
            .config
            .user_vm(&user.id)
            .is_ok_and(|vm| vm.disk_in_profile);
        if !in_profile {
            return Some(elsewhere(&user.disk));
        }
        // Their key opens, and their files are made, only as them.
        crate::window_manager::user_token(&user.id).err().map(|_| {
            format!(
                "{} has Android data on this computer and is signed out; have them sign in to \
                 Windows, switch back to your own account without signing them out, and try again",
                self.name_of(user)
            )
        })
    }

    fn keys_ready(&self, user: &MovingUser) -> Result<(), String> {
        crate::next_keys::ready(&user.id, &user.files().keys())
            .map_err(|why| format!("{}: {why}; nothing was changed", self.name_of(user)))
    }

    fn addons_need(&self, user: &MovingUser) -> Result<Need, String> {
        let machine = self.config.machine_root();
        let disk = crate::v2_move::addon_places(&machine, &user.id).now;
        let sizes: Vec<u64> = disk
            .files()
            .iter()
            .filter_map(|file| fs::metadata(file).ok())
            .map(|file| file.len())
            .collect();
        // The copy may have to be written once more, for a disk of an older DSA.
        let again = sizes.iter().max().copied().unwrap_or(0);
        need_at(&machine.config_file(), sizes.iter().sum::<u64>() + again)
    }

    fn carry_need(&self, user: &MovingUser) -> Result<Need, String> {
        // While their Android runs the disk is not opened: what its file takes is close enough.
        let needed = match space_needed_for(&user.disk, open_vm_disk) {
            Ok(needed) => needed.unwrap_or(0),
            Err(_) => crate::disk_return::held_bytes(&user.disk)?,
        };
        need_at(&user.disk, needed)
    }

    fn setup_need(&self, next: &NextManifest) -> Result<Need, String> {
        need_at(&move_folder(), next.setup.size + next.return_to.setup.size)
    }

    fn backup_need(&self, user: &MovingUser, target: &Path) -> Result<Need, String> {
        let sources = sources(&self.files_of(&user.id)?)?;
        let need = as_user(&user.id, || need_at(target, space_needed(&sources)))??;
        Ok(need)
    }

    fn back_up(&self, user: &MovingUser, target: &Path) -> Result<Header, String> {
        let sid = user.id.as_str();
        let files = self.files_of(sid)?;
        let _guards = guard_below(&files.root, &files.root)?;
        let sources = sources(&files)?;
        let mut name = target.as_os_str().to_os_string();
        name.push(".new");
        let unfinished = Unfinished {
            sid,
            path: PathBuf::from(name),
        };
        let mut out = as_user(sid, || {
            // Only a backup is replaced by a backup.
            if let Ok(mut there) = File::open(target) {
                if !dsa_host_core::data_backup::is_backup(&mut there) {
                    return Err(format!(
                        "{} is there already and is not a DSA backup; choose another name",
                        target.display()
                    ));
                }
            }
            File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&unfinished.path)
                .map_err(|e| format!("creating {}: {e}", unfinished.path.display()))
        })??;
        let mut header = Header {
            format: FORMAT,
            made_at: now(),
            dsa_version: crate::VERSION.into(),
            image_version: fs::read_to_string(files.disk.with_extension("image-version"))
                .ok()
                .map(|version| version.trim().to_string()),
            parts: Vec::new(),
        };
        write_backup(sources, &mut out, &mut header, &|_| {})?;
        out.seek(SeekFrom::Start(0))
            .map_err(|e| format!("reading the backup back: {e}"))?;
        let header = verify_backup(&mut out, &|_| {})?;
        drop(out);
        as_user(sid, || move_file(&unfinished.path, target, true))??;
        eprintln!(
            "{}: {sid}: their Android data is backed up to {}",
            self.build,
            target.display()
        );
        Ok(header)
    }

    fn restore(&self, user: &str, source: &Path) -> Result<Header, String> {
        let files = self.files_of(user)?;
        let mut input = as_user(user, || File::open(source))?
            .map_err(|e| format!("opening {}: {e}", source.display()))?;
        let size = input
            .metadata()
            .map_err(|e| format!("reading {}: {e}", source.display()))?
            .len();
        dsa_host_core::durable_files::DurableFiles::create_folder(&WindowsFiles, &files.root)?;
        let _guards = guard_below(&files.root, &files.root)?;
        let need = need_at(&files.disk, size)?;
        if need.short() > 0 {
            return Err(format!(
                "{} needs {} MiB more free space to restore the backup; nothing was changed",
                need.volume,
                need.short().div_ceil(1 << 20)
            ));
        }
        let restore = Restore::new(files.clone(), &WindowsFiles);
        let header = restore.unpack(
            &mut input,
            &|path| {
                let _guard = GuardedDir::open(&restore.stage())?;
                // Never through something that is there already.
                File::options()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .map_err(|e| format!("creating {}: {e}", path.display()))
            },
            &|_| {},
        )?;
        let checked = fits_android(&header, self.android_major()).and_then(|()| {
            if !header
                .parts
                .iter()
                .any(|part| part.name == KEYMINT_ROOT_KEY)
            {
                return Ok(());
            }
            match crate::credential_store::for_user(user, &restore.stage())
                .load(KeyPurpose::KeyMintRoot)
            {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err("the backup's key is not there".to_string()),
                Err(why) => Err(format!(
                    "the backup's key does not open, so Android could not read the data: a \
                     backup is restored on the computer and to the Windows account it was made \
                     from ({why:?})"
                )),
            }
        });
        if let Err(why) = checked {
            restore.discard()?;
            return Err(why);
        }
        restore.apply(&header)?;
        eprintln!(
            "{}: {user}: their Android data is the backup's in {}",
            self.build,
            source.display()
        );
        Ok(header)
    }

    fn move_to(
        &self,
        next: &NextManifest,
        users: Vec<MovingUser>,
        phase: &dyn Fn(ProgramPhase),
    ) -> Result<(), String> {
        for user in &users {
            Compactions::global().wait(&user.disk);
        }
        let running = crate::VERSION;
        // The return installs the version the list names, never one older than this.
        let from = match (
            Version::parse(running),
            Version::parse(&next.return_to.version),
        ) {
            (Ok(running), Ok(back)) if back >= running => next.return_to.version.as_str(),
            _ => running,
        };
        let build = self.build.clone();
        let work = WindowsMove::new(self.config.machine_root(), Stop::new(), move |line| {
            eprintln!("{build}: {line}")
        });
        work.as_move().prepare(from, next, users, phase)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr56_what_a_backup_reads_is_held_and_complete() {
        let dir = std::env::temp_dir().join(format!("dsa-backup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let files = UserFiles::of_disk(&dir.join("android.vhdx"));
        fs::create_dir_all(files.keys()).unwrap();
        fs::write(&files.disk, b"a disk").unwrap();
        fs::write(files.keymint_root_key(), b"a sealed key").unwrap();
        let held = sources(&files).unwrap();
        let names: Vec<_> = held
            .iter()
            .map(|source| (source.name, source.size))
            .collect();
        assert_eq!(names, [(DISK, 6), (KEYMINT_ROOT_KEY, 12)]);
        // Nothing writes it while it is read.
        assert!(File::options().write(true).open(&files.disk).is_err());
        drop(held);
        assert!(File::options().write(true).open(&files.disk).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fr56_the_room_is_that_of_the_files_volume() {
        let here = std::env::temp_dir().join("a file");
        let need = need_at(&here, 5).unwrap();
        assert_eq!(need.needed, 5);
        assert!(need.free > 0);
        assert!(need.volume.ends_with('\\'), "{}", need.volume);
    }
}
