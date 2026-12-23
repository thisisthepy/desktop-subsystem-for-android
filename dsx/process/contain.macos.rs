//! The container on macOS: the host's sandbox, with a profile made for each program started in
//! it. The profile denies everything the container was not let into: the user's files but the
//! folders admitted, every Mach service but those a guest's processes need, and the processes of
//! the host but the container's own. The sandbox is taken on in the started program before it
//! runs anything of its own, and every program it starts inherits it, as the host does for any
//! sandboxed program.
//!
//! The guest is kept from the host's own services ([`dsx_kernel::guard`]). Every connection and
//! datagram of the guest's is made by the kernel's process, or by a guest process on the way to a
//! proxy, and they ask the guard before each. The sandbox stands behind that for a process that
//! no longer does as it was written, as far as its language goes. It names an address as
//! `localhost` or as any, never one of the host's others, and it cannot tell an answer to a
//! datagram from a question. So it refuses connections (TCP) to the host's loopback, and every
//! Unix socket of the host's but the resolver's and those the container was let connect to. A
//! guest process has the same sandbox as the kernel's: it inherits it, and the host lets no
//! process in a sandbox take on another.
//!
//! The host keeps no container by name: a sandbox is a program's own and goes with it. So a
//! container is the folders it was let into, and nothing is left to forget when it goes.

use std::ffi::{c_char, CString};
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Right {
    None,
    Read,
    Write,
}

/// The environment's word to a program started in a container that it is: it then ends with
/// the program that started it ([`follow_starter`]).
const INSIDE: &str = "DSX_CONTAINED";

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> i32;
    fn sandbox_free_error(error: *mut c_char);
}

pub(crate) struct Container {
    folders: Mutex<Vec<(PathBuf, Right)>>,
    /// The Unix sockets, or the folders of them, that programs inside may connect to.
    sockets: Mutex<Vec<PathBuf>>,
}

/// A path as the profile's language writes a string.
fn quoted(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for letter in text.chars() {
        if matches!(letter, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(letter);
    }
    quoted.push('"');
    quoted
}

/// The profile of a container let into `folders`, whose programs may connect to `sockets`. Of two
/// rules for one thing the later holds.
fn profile(folders: &[(PathBuf, Right)], sockets: &[PathBuf]) -> String {
    let mut text = String::from(
        "(version 1)\n\
         (deny default)\n\
         (import \"system.sb\")\n\
         (allow process-fork)\n\
         (allow signal (target children))\n\
         (allow process-info* (target children))\n\
         (allow process-info-pidinfo)\n\
         (allow sysctl-read)\n\
         (allow ipc-posix-shm*)\n\
         (allow network*)\n\
         ; Nothing inside connects to the host's own services, but to its resolver.\n\
         (deny network-outbound (remote tcp \"localhost:*\"))\n\
         (allow network-outbound (remote tcp \"localhost:53\"))\n\
         (deny network-outbound (remote unix-socket))\n\
         (allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n\
         (allow system-socket)\n\
         ; The kernel's process checks in its own port, which each guest process looks up to\n\
         ; be given the kernel's memory.\n\
         (allow mach-register (global-name-prefix \"org.thisisthepy.dsx.kernel.\"))\n\
         (allow mach-lookup\n\
           (global-name-prefix \"org.thisisthepy.dsx.kernel.\")\n\
           ; getaddrinfo answers the guest's names through mDNSResponder, under either name\n\
           ; the system gives it.\n\
           (global-name \"com.apple.mDNSResponder\")\n\
           (global-name \"com.apple.dnssd.service\")\n\
           ; res_query reads the host's resolver settings from configd's DNS service.\n\
           (global-name \"com.apple.SystemConfiguration.DNSConfiguration\")\n\
           ; A program's way to a destination comes from the host's proxy settings, which\n\
           ; configd keeps.\n\
           (global-name \"com.apple.SystemConfiguration.configd\"))\n\
         (allow file-read-metadata)\n\
         (allow file-read* file-write-data (literal \"/dev/null\") (literal \"/dev/random\") \
          (literal \"/dev/urandom\"))\n",
    );
    for place in sockets {
        let at = quoted(place);
        text.push_str(&format!("(allow network-outbound (subpath {at}))\n"));
    }
    for (folder, right) in folders {
        let at = quoted(folder);
        match right {
            Right::None => {}
            Right::Read => {
                text.push_str(&format!("(allow file-read* process-exec (subpath {at}))\n"));
            }
            Right::Write => {
                text.push_str(&format!("(allow file-read* (subpath {at}))\n"));
                // Below the folder, not the folder itself, which stays.
                text.push_str(&format!(
                    "(allow file-write* (require-all (subpath {at}) \
                     (require-not (literal {at}))))\n"
                ));
            }
        }
    }
    text
}

impl Container {
    pub(crate) fn open(_name: &str) -> Result<Self> {
        Ok(Container {
            folders: Mutex::new(Vec::new()),
            sockets: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn open_for(name: &str, user: &str) -> Result<Self> {
        let named = CString::new(user).map_err(|_| ErrorKind::InvalidInput)?;
        // SAFETY: a name that ends in zero; the record is the host's and read at once.
        let entry = unsafe { libc::getpwnam(named.as_ptr()) };
        if entry.is_null() {
            return Err(Error::new(
                ErrorKind::NotFound,
                "the host knows no such user",
            ));
        }
        // SAFETY: a record the call returned, read before any other such call.
        let uid = unsafe { (*entry).pw_uid };
        // SAFETY: plain queries.
        if uid != unsafe { libc::getuid() } {
            // Programs start as this process's user only: another's would need the host's
            // administrator, which the kernel's process never is.
            return Err(ErrorKind::PermissionDenied.into());
        }
        Self::open(name)
    }

    /// A sandbox goes with its programs: there is nothing to forget.
    pub(crate) fn remove(_name: &str) -> Result<()> {
        Ok(())
    }

    /// What the host sees a program inside as: the user it runs as.
    pub(crate) fn identity(_name: &str) -> Result<String> {
        // SAFETY: a plain query.
        Ok(unsafe { libc::getuid() }.to_string())
    }

    pub(crate) fn admit(&self, folder: &Path, right: Right) -> Result<()> {
        let folder = std::fs::canonicalize(folder)?;
        let mut folders = self.folders.lock().unwrap_or_else(|held| held.into_inner());
        folders.retain(|(known, _)| *known != folder);
        if right != Right::None {
            folders.push((folder, right));
        }
        Ok(())
    }

    pub(crate) fn admit_connecting(&self, place: &Path) -> Result<()> {
        // The host knows a socket by its folder's real path; the socket itself may come later.
        let place = match (
            std::fs::canonicalize(place),
            place.parent(),
            place.file_name(),
        ) {
            (Ok(place), _, _) => place,
            (Err(_), Some(folder), Some(name)) => std::fs::canonicalize(folder)?.join(name),
            (Err(why), _, _) => return Err(why),
        };
        let mut sockets = self.sockets.lock().unwrap_or_else(|held| held.into_inner());
        if !sockets.contains(&place) {
            sockets.push(place);
        }
        Ok(())
    }

    pub(crate) fn start(
        &self,
        program: &Path,
        arguments: &[&str],
        io: Option<(&File, &File)>,
    ) -> Result<Contained> {
        let folders = (self.folders.lock())
            .unwrap_or_else(|held| held.into_inner())
            .clone();
        let sockets = (self.sockets.lock())
            .unwrap_or_else(|held| held.into_inner())
            .clone();
        let profile =
            CString::new(profile(&folders, &sockets)).map_err(|_| ErrorKind::InvalidInput)?;
        let mut command = Command::new(program);
        command.args(arguments).env(INSIDE, "1");
        if let Some((input, output)) = io {
            command
                .stdin(Stdio::from(input.try_clone()?))
                .stdout(Stdio::from(output.try_clone()?))
                .stderr(Stdio::from(output.try_clone()?));
        }
        // SAFETY: between fork and exec the child takes on the sandbox, from a profile made
        // before the fork, and runs nothing else.
        unsafe {
            command.pre_exec(move || {
                let mut error = std::ptr::null_mut();
                if sandbox_init(profile.as_ptr(), 0, &mut error) != 0 {
                    if !error.is_null() {
                        sandbox_free_error(error);
                    }
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        "the host refused the container's sandbox",
                    ));
                }
                Ok(())
            })
        };
        let child = command.spawn()?;
        Ok(Contained {
            id: child.id(),
            ended: Mutex::new(None),
        })
    }
}

/// Whether this process was started in a container, or by a program that was.
pub(crate) fn contained() -> bool {
    std::env::var_os(INSIDE).is_some()
}

/// Ends this process when the program that started it in a container ends, from a thread that
/// waits for the host's word alone. A program not started in one is left as it is.
pub(crate) fn follow_starter() -> Result<()> {
    if !contained() {
        return Ok(());
    }
    crate::tie::follow_parent()
}

/// A program running inside a container, by its process id. It is this process's child, and not
/// waited for until [`Contained::wait`], so the id is no other process's meanwhile.
pub(crate) struct Contained {
    id: u32,
    ended: Mutex<Option<u32>>,
}

impl Contained {
    pub(crate) fn wait(&self) -> Result<u32> {
        let mut ended = self.ended.lock().unwrap_or_else(|held| held.into_inner());
        if let Some(code) = *ended {
            return Ok(code);
        }
        let mut status = 0;
        loop {
            // SAFETY: plain values and this frame's own word.
            if unsafe { libc::waitpid(self.id as libc::pid_t, &mut status, 0) } >= 0 {
                break;
            }
            let error = Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
        // A program ended by a signal ends with 128 and the signal, as a shell says it.
        let code = if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status) as u32
        } else {
            128 + libc::WTERMSIG(status) as u32
        };
        *ended = Some(code);
        Ok(code)
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn end(&self) -> Result<()> {
        if self.ended.try_lock().is_ok_and(|ended| ended.is_some()) {
            return Ok(());
        }
        // SAFETY: plain values; the id names the child alone until it is waited for.
        if unsafe { libc::kill(self.id as libc::pid_t, libc::SIGKILL) } != 0 {
            let error = Error::last_os_error();
            // One that has ended already is ended.
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        Ok(())
    }
}

impl Drop for Contained {
    fn drop(&mut self) {
        let _ = self.end();
        let _ = self.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr48_a_container_on_macos_is_let_into_its_folders_alone() {
        let text = profile(
            &[
                (PathBuf::from("/Applications/DSA.app"), Right::Read),
                (PathBuf::from("/Users/a/Library/DSA \"data\""), Right::Write),
            ],
            &[],
        );
        assert!(text.starts_with("(version 1)\n(deny default)\n"));
        assert!(
            text.contains("(allow file-read* process-exec (subpath \"/Applications/DSA.app\"))")
        );
        assert!(text.contains("(subpath \"/Users/a/Library/DSA \\\"data\\\"\")"));
        assert!(!text.contains("(allow file-write* (subpath \"/Applications"));
    }

    #[test]
    fn fr28_the_macos_sandbox_stands_behind_the_guard() {
        let folder = (PathBuf::from("/Users/a/Documents"), Right::Write);
        let text = profile(&[folder], &[PathBuf::from("/Users/a/DSA/vsock")]);
        let at = |rule: &str| text.find(rule).unwrap_or_else(|| panic!("no {rule}"));
        // The later rule holds.
        let open = at("(allow network*)");
        let loopback = at("(deny network-outbound (remote tcp \"localhost:*\"))");
        let resolver = at("(allow network-outbound (remote tcp \"localhost:53\"))");
        assert!(open < loopback && loopback < resolver);
        let sockets = at("(deny network-outbound (remote unix-socket))");
        assert!(open < sockets);
        assert!(sockets < at("(allow network-outbound (subpath \"/Users/a/DSA/vsock\"))"));
        assert!(sockets < at("(literal \"/private/var/run/mDNSResponder\")"));
        // A folder the guest shares is not one whose sockets it may connect to.
        assert!(!text.contains("(allow network-outbound (subpath \"/Users/a/Documents\"))"));
    }

    #[test]
    fn fr52_the_macos_container_looks_up_only_the_services_the_kernel_uses() {
        let text = profile(&[], &[]);
        let names: Vec<&str> = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("(global-name \""))
            .map(|rest| rest.split('"').next().unwrap_or(rest))
            .collect();
        assert_eq!(
            names,
            [
                "com.apple.mDNSResponder",
                "com.apple.dnssd.service",
                "com.apple.SystemConfiguration.DNSConfiguration",
                "com.apple.SystemConfiguration.configd"
            ]
        );
        assert!(!text.contains("(allow mach-lookup)"));
    }
}
