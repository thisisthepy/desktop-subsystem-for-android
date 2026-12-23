//! What every host does the same way when Android's kernel is a program of the host: the kernel
//! program's arguments for a start, and the end of its process as the session hears of it.
//!
//! A host supplies where things are (its folders, the places its programs serve the guest's
//! devices at) and the names its own devices are shown under; it starts the program in its
//! container and reads its console. The rest is here, so every host starts the kernel alike.

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::bootconfig::CMDLINE_FLAG;
use crate::session::GuestExit;

/// A folder of the host the kernel reads Android's disks from, by the name its command line
/// gives the files in it (`hosted_disk=system=image/<file>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelFolder {
    pub name: &'static str,
    pub path: PathBuf,
    /// Whether the kernel may write there: the user's disk is, the system disk is not.
    pub writable: bool,
}

/// A program of the host that serves one of the guest's devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelLink {
    /// The guest's name of the device (`/dev/host-<device>`).
    pub device: &'static str,
    /// Where the program answers, in the host's own form.
    pub place: String,
    /// Whether the host's service serves it, which the kernel checks of whoever answers.
    pub by_service: bool,
    /// What the program may do with the memory the guest's program makes for its connection
    /// (`read` or `write`), when it takes that memory.
    pub memory: Option<&'static str>,
}

/// What one start of the kernel program is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelStart<'a> {
    /// The program of each of Android's processes: none, and it is the one the kernel program
    /// finds beside itself.
    pub guest_program: Option<&'a Path>,
    /// The memory the guest sees as its own, in MiB: the kernel takes it from the host only as
    /// Android uses it.
    pub memory_mb: u32,
    pub processors: u32,
    pub kernel: &'a Path,
    /// The image's command line, as checked.
    pub cmdline: &'a str,
    /// The boot's first files, with its bootconfig at the end.
    pub first_files: &'a Path,
    pub folders: &'a [KernelFolder],
    /// The user's folders their Android may show, by the names the guest mounts them by.
    pub shared: &'a [(String, PathBuf)],
    pub links: &'a [KernelLink],
    /// The guest's sockets that programs of the host connect to through the kernel, each as
    /// `--reach` takes it: `<place>=<path in the guest>`.
    pub reaches: &'a [String],
    /// The options that name the host's own devices as the user knows them, each with its value.
    pub names: &'a [(&'static str, String)],
    /// Whether the key of the disk Android's data is on comes first on the kernel's input.
    pub data_disk: bool,
}

/// The kernel program's arguments for `start`.
pub fn arguments(start: &KernelStart<'_>) -> Vec<String> {
    let mut arguments = Vec::new();
    if let Some(program) = start.guest_program {
        arguments.extend(["--guest-program".to_owned(), program.display().to_string()]);
    }
    arguments.extend([
        "--power-button".to_owned(),
        "--memory".to_owned(),
        start.memory_mb.to_string(),
    ]);
    let mut option = |name: &str, value: String| arguments.extend([name.to_owned(), value]);
    option("--first-files", start.first_files.display().to_string());
    for (name, value) in start.names {
        option(name, value.clone());
    }
    for folder in start.folders {
        option(
            "--folder",
            format!("{}={}", folder.name, folder.path.display()),
        );
    }
    for (name, path) in start.shared {
        option("--folder", format!("{name}={}", path.display()));
    }
    if start.data_disk {
        option("--disk-key", crate::data_disk::DATA_DISK.to_owned());
    }
    for link in start.links {
        let kind = match link.by_service {
            true => "--service-link",
            false => "--link",
        };
        option(kind, format!("{}={}", link.device, link.place));
    }
    for link in start.links {
        if let Some(access) = link.memory {
            option("--link-memory", format!("{}={access}", link.device));
        }
    }
    for reach in start.reaches {
        option("--reach", reach.clone());
    }
    arguments.push(start.kernel.display().to_string());
    // The boot's secret is in the bootconfig at the end of the first files.
    arguments.push(format!(
        "maxcpus={} {} {}",
        start.processors,
        CMDLINE_FLAG,
        start.cmdline.trim()
    ));
    arguments
}

/// The end of the kernel's process, which the thread that reads its console tells.
#[derive(Default)]
pub struct KernelEnd {
    end: Mutex<End>,
    ended: Condvar,
}

#[derive(Default)]
struct End {
    /// The code the kernel's process ended with, or why that is not known.
    code: Option<Result<u32, String>>,
    tell: Option<GuestExit>,
}

impl KernelEnd {
    fn lock(&self) -> MutexGuard<'_, End> {
        self.end.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The kernel's process ended with `code`: whoever waits or asked to be told hears it.
    pub fn ended(&self, code: Result<u32, String>) {
        let tell = {
            let mut end = self.lock();
            end.code = Some(code);
            end.tell.take()
        };
        self.ended.notify_all();
        if let Some(tell) = tell {
            tell.ended();
        }
    }

    /// Waits up to `timeout` for the end, and says whether it came.
    pub fn wait(&self, timeout: Duration) -> bool {
        let (end, _) = self
            .ended
            .wait_timeout_while(self.lock(), timeout, |end| end.code.is_none())
            .unwrap_or_else(|e| e.into_inner());
        end.code.is_some()
    }

    /// How the kernel ended by itself, once it has.
    pub fn exited(&self) -> Option<String> {
        Some(match self.lock().code.as_ref()? {
            Ok(code) => format!("Android's kernel ended by itself (code {code})"),
            Err(why) => format!("Android's kernel ended by itself ({why})"),
        })
    }

    /// Tells `exit` when the kernel has ended (at once, when it has), with a line in the log of
    /// `id`, the user's name for their Android.
    pub fn tell(&self, id: &str, exit: GuestExit) {
        let mut end = self.lock();
        if end.code.is_some() {
            drop(end);
            exit.ended();
            return;
        }
        let id = id.to_owned();
        end.tell = Some(GuestExit::new(move || {
            eprintln!("{id}: Android's kernel has ended");
            exit.ended();
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn fr48_the_kernel_program_is_given_the_same_arguments_on_every_host() {
        let folders = [KernelFolder {
            name: "image",
            path: PathBuf::from("/i"),
            writable: false,
        }];
        let links = [
            KernelLink {
                device: "control",
                place: "/s/control".into(),
                by_service: true,
                memory: None,
            },
            KernelLink {
                device: "graphics",
                place: "/u/graphics".into(),
                by_service: false,
                memory: Some("write"),
            },
        ];
        let names = [("--guest-name", "Android".to_owned())];
        let shared = [("share-Pictures".to_owned(), PathBuf::from("/h/Pictures"))];
        let arguments = arguments(&KernelStart {
            guest_program: Some(Path::new("/p/guest")),
            memory_mb: 8192,
            processors: 8,
            kernel: Path::new("/k/Image"),
            cmdline: " ro ",
            first_files: Path::new("/b/first-files"),
            folders: &folders,
            shared: &shared,
            links: &links,
            reaches: &["/s/logdr=/dev/socket/logdr".to_owned()],
            names: &names,
            data_disk: true,
        });
        let expected = [
            "--guest-program",
            "/p/guest",
            "--power-button",
            "--memory",
            "8192",
            "--first-files",
            "/b/first-files",
            "--guest-name",
            "Android",
            "--folder",
            "image=/i",
            "--folder",
            "share-Pictures=/h/Pictures",
            "--disk-key",
            crate::data_disk::DATA_DISK,
            "--service-link",
            "control=/s/control",
            "--link",
            "graphics=/u/graphics",
            "--link-memory",
            "graphics=write",
            "--reach",
            "/s/logdr=/dev/socket/logdr",
            "/k/Image",
        ];
        assert_eq!(arguments[..expected.len()], expected);
        assert_eq!(
            arguments.last().unwrap(),
            &format!("maxcpus=8 {CMDLINE_FLAG} ro")
        );
    }

    #[test]
    fn fr48_the_session_hears_of_the_kernels_end_once() {
        let end = KernelEnd::default();
        assert!(!end.wait(Duration::ZERO));
        assert_eq!(end.exited(), None);
        let told = Arc::new(AtomicBool::new(false));
        let heard = Arc::clone(&told);
        end.tell(
            "a",
            GuestExit::new(move || heard.store(true, Ordering::SeqCst)),
        );
        end.ended(Ok(3));
        assert!(told.load(Ordering::SeqCst));
        assert!(end.wait(Duration::ZERO));
        assert_eq!(
            end.exited().as_deref(),
            Some("Android's kernel ended by itself (code 3)")
        );
    }

    /// The user's folders are the kernel's own, by the names the guest mounts them by: no file
    /// server and no connection carries them.
    #[test]
    fn fr29_the_kernel_is_given_the_users_folders_by_the_names_the_guest_mounts() {
        let folders = [KernelFolder {
            name: crate::hosted_boot::USER_FOLDER,
            path: PathBuf::from("/disks"),
            writable: true,
        }];
        let shared = [(
            crate::hosted_boot::shared_folder("Pictures"),
            PathBuf::from("/home/a/Pictures"),
        )];
        let arguments = arguments(&KernelStart {
            guest_program: None,
            memory_mb: 1,
            processors: 1,
            kernel: Path::new("/k"),
            cmdline: "",
            first_files: Path::new("/f"),
            folders: &folders,
            shared: &shared,
            links: &[],
            reaches: &[],
            names: &[],
            data_disk: false,
        });
        let given: Vec<&str> = (arguments.windows(2))
            .filter(|pair| pair[0] == "--folder")
            .map(|pair| pair[1].as_str())
            .collect();
        assert_eq!(given, ["user=/disks", "share-Pictures=/home/a/Pictures"]);
    }
}
