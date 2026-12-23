//! Where a program of the host serves a guest whose kernel is a program of this host, on a host
//! with Unix sockets.
//!
//! The kernel's process opens a connection to a Unix socket of the host for each connection of a
//! guest's program to one of its devices (`/dev/host-<device>`). The socket is at a place that
//! stays from one start of the guest to the next ([`place`]), in a folder of the user's that only
//! the user reaches, so the program listens once and every start finds it. Only the kernel's
//! process of the start that runs now is taken: the host says which process has the other end of
//! a connection (`LOCAL_PEERPID` on macOS, `SO_PEERCRED` on Linux), and a connection of any
//! other is dropped unread.
//!
//! The listener tells the kernel's process that it listens, over <place>.listens, and keeps
//! that connection while it listens, so a connection of the guest that found the queue full
//! waits for room rather than being refused (`dsx_kernel::links::listening_again`).

use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use dsa_transport::stream::{
    accept_when_ready, shut_down_both_ways, FramedConnection, RawStreamConnection, StreamSocket,
};
use dsa_transport::{Closer, Connection, Listener, TransportError};

use crate::wake::ListenWake;

/// What a device's connections carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// The messages of the protocol, each a frame.
    Messages,
    /// Bytes as they are.
    Bytes,
}

/// The socket a program serves the device `device` of the guest at, in `folder`.
pub fn place(folder: &Path, device: &str) -> PathBuf {
    folder.join(format!("{device}.sock"))
}

/// Which process is the kernel of the start that runs now. Clones share it.
#[derive(Clone, Default)]
pub struct KernelProcess(Arc<(Mutex<Kernel>, Condvar)>);

#[derive(Default)]
struct Kernel {
    /// The kernel's process, once it was started.
    process: Option<u32>,
    /// Whether a start is under way, whose kernel's process is not known yet.
    starting: bool,
}

impl KernelProcess {
    fn lock(&self) -> MutexGuard<'_, Kernel> {
        self.0 .0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A start begins: its kernel may connect before it is known which process it is.
    pub fn starting(&self) {
        let mut kernel = self.lock();
        kernel.process = None;
        kernel.starting = true;
    }

    /// The kernel of this start is the process `process`. Whoever started it has not waited for
    /// it yet, so no other process has that number meanwhile.
    pub fn started(&self, process: u32) {
        let mut kernel = self.lock();
        kernel.process = Some(process);
        kernel.starting = false;
        self.0 .1.notify_all();
    }

    /// No kernel runs.
    pub fn ended(&self) {
        let mut kernel = self.lock();
        kernel.process = None;
        kernel.starting = false;
        self.0 .1.notify_all();
    }

    /// Whether `process` is the kernel that runs now. One that connects while its start does not
    /// know its process yet is waited for.
    pub fn is(&self, process: u32) -> bool {
        let kernel = (self.0 .1)
            .wait_while(self.lock(), |kernel| kernel.starting)
            .unwrap_or_else(|e| e.into_inner());
        kernel.process == Some(process)
    }
}

/// The process at the other end of `stream`.
pub fn peer_process(stream: &UnixStream) -> io::Result<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "linux")]
    {
        // SAFETY: zero is a valid ucred; getsockopt fills it in.
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: SO_PEERCRED writes one ucred into a buffer of the size given.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::from_mut(&mut cred).cast(),
                &mut len,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.pid as u32)
    }
    #[cfg(not(target_os = "linux"))]
    {
        /// `SOL_LOCAL` and `LOCAL_PEERPID`, which macOS's headers give.
        const SOL_LOCAL: libc::c_int = 0;
        const LOCAL_PEERPID: libc::c_int = 2;
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: the option writes one pid into a buffer of the size given.
        let result = unsafe {
            libc::getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERPID,
                std::ptr::from_mut(&mut pid).cast(),
                &mut len,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid as u32)
    }
}

struct Socket(UnixStream);

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl StreamSocket for Socket {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }
    fn shutdown(&mut self) {
        shut_down_both_ways(|how| self.0.shutdown(how));
    }
    fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Socket)
    }
}

/// Listens for the guest's connections to one device, from the kernel that runs now alone.
/// Dropping it removes the socket's file.
pub struct KernelLinkListener {
    listener: UnixListener,
    path: PathBuf,
    form: Form,
    kernel: KernelProcess,
    wake: ListenWake,
    /// The connection over which the kernel's process heard that this listens, kept while it
    /// listens, so a connection that found the queue full waits for room.
    listening: Option<dsx_kernel::links::Listening>,
}

impl KernelLinkListener {
    /// Listens at `path`, which only this process's user may connect to, for the connections of
    /// `kernel`. A socket left there by a run before is replaced; any other file there is an
    /// error.
    pub fn bind(
        path: &Path,
        form: Form,
        kernel: KernelProcess,
    ) -> Result<KernelLinkListener, TransportError> {
        use std::os::unix::fs::FileTypeExt;
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => fs::remove_file(path)?,
            Ok(_) => {
                return Err(TransportError::Io {
                    kind: io::ErrorKind::AlreadyExists,
                    message: format!("{} exists and is not a socket", path.display()),
                })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
        }
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(KernelLinkListener {
            listener,
            path: path.to_path_buf(),
            form,
            kernel,
            wake: ListenWake::new()?,
            // A kernel that runs already hears that this listens again; one that starts later
            // connects when it starts.
            listening: dsx_kernel::links::listening_again(&path.to_string_lossy()).ok(),
        })
    }
}

impl Drop for KernelLinkListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Listener for KernelLinkListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        let fd = self.listener.as_raw_fd();
        let kernel = self.kernel.clone();
        let stream = accept_when_ready(
            timeout,
            || {
                let (stream, _) = self.listener.accept()?;
                stream.set_nonblocking(false)?;
                // A connection of any process but the kernel's is dropped, and the wait goes on.
                match peer_process(&stream) {
                    Ok(process) if kernel.is(process) => Ok(stream),
                    _ => Err(io::Error::from(io::ErrorKind::ConnectionAborted)),
                }
            },
            |timeout| self.wake.wait(fd, timeout),
        )?;
        // The kernel that connected listens for this program's word that it has room, from the
        // first connection after this program or the kernel started.
        let place = self.path.to_string_lossy().into_owned();
        let said = match &self.listening {
            Some(listening) => listening.has_room().is_ok(),
            None => false,
        };
        if !said {
            self.listening = dsx_kernel::links::listening_again(&place).ok();
        }
        Ok(match self.form {
            Form::Messages => Box::new(FramedConnection::new(Socket(stream))),
            Form::Bytes => Box::new(RawStreamConnection::new(Socket(stream))),
        })
    }

    fn closer(&self) -> Closer {
        self.wake.closer()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr48_each_device_of_the_guest_has_a_place_of_its_own() {
        let folder = Path::new("/u/kernel");
        assert_eq!(
            place(folder, "control"),
            Path::new("/u/kernel/control.sock")
        );
        assert_ne!(place(folder, "control"), place(folder, "log"));
    }

    #[test]
    fn fr48_only_the_kernel_that_runs_now_is_taken() {
        let kernel = KernelProcess::default();
        assert!(!kernel.is(7));
        kernel.starting();
        kernel.started(7);
        assert!(kernel.is(7));
        assert!(!kernel.is(8));
        kernel.ended();
        assert!(!kernel.is(7));
    }

    #[test]
    fn fr48_a_connection_of_another_process_is_dropped() {
        let folder = std::env::temp_dir().join(format!("dsa-kernel-link-{}", std::process::id()));
        let path = place(&folder, "control");
        let kernel = KernelProcess::default();
        let mut listener = KernelLinkListener::bind(&path, Form::Messages, kernel.clone()).unwrap();
        // This process is no kernel: its connection is taken and dropped, and the accept waits on.
        let _client = UnixStream::connect(&path).unwrap();
        assert!(matches!(
            listener.accept(Some(Duration::from_millis(200))),
            Err(TransportError::Timeout)
        ));
        kernel.started(std::process::id());
        let _client = UnixStream::connect(&path).unwrap();
        assert!(listener.accept(Some(Duration::from_secs(5))).is_ok());
        drop(listener);
        let _ = fs::remove_dir_all(&folder);
    }
}
