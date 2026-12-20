//! Where the host finds the running guest.
//!
//! The guest's kernel is a program of this host. It has an ID made for its start, and it opens a
//! named pipe for each connection of one of its programs. The ID is new for each start of the
//! guest, so whoever follows the address sees a guest that started again.

use std::fmt;
use std::str::FromStr;

use crate::guid::{Guid, ParseGuidError};

/// Where the running guest is. Its text form travels in the service's status and between the
/// window manager and its renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuestAddress {
    /// Behind a kernel process, started under this ID, in the host's session of that number:
    /// the session of whoever started it. A program that serves the guest reaches the kernel's
    /// own pipes there, to tell it that it listens again.
    Kernel(Guid, u32),
}

/// What the text form of [`GuestAddress::Kernel`] begins with.
const KERNEL: &str = "kernel:";

/// The container of the host that the kernel's process and the guest's processes run in.
pub const KERNEL_CONTAINER: &str = "dsa.kernel";

/// The name of the pipe behind which a program of the host serves the guest's device `device`.
pub fn pipe_name(kernel: Guid, device: &str) -> String {
    format!("dsa.{kernel}.{device}")
}

/// logd's reader socket, which the host's log readers reach through the kernel's process: by
/// this name among the kernel's pipes ([`pipe_name`]), and by [`LOG_READER_PATH`] in the guest.
pub const LOG_READER: &str = "logdr";

/// Where logd's reader socket is in the guest.
pub const LOG_READER_PATH: &str = "/dev/socket/logdr";

impl fmt::Display for GuestAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestAddress::Kernel(id, session) => write!(f, "{KERNEL}{session}:{id}"),
        }
    }
}

impl FromStr for GuestAddress {
    type Err = ParseGuidError;

    fn from_str(text: &str) -> Result<GuestAddress, ParseGuidError> {
        let kernel = text
            .strip_prefix(KERNEL)
            .ok_or_else(|| ParseGuidError(text.to_owned()))?;
        let (session, id) = kernel
            .split_once(':')
            .ok_or_else(|| ParseGuidError(text.to_owned()))?;
        let session = session
            .parse()
            .map_err(|_| ParseGuidError(text.to_owned()))?;
        Ok(GuestAddress::Kernel(id.parse()?, session))
    }
}

#[cfg(windows)]
pub use listen::{
    give_log_reader, listen_kernel, listen_kernel_as_service, listening_again, pass_on, reach, Form,
};

#[cfg(windows)]
mod listen {
    use dsa_transport::{Listener, TransportError};
    use dsx_process::contain::Container;

    use super::{pipe_name, GuestAddress, KERNEL_CONTAINER};
    use crate::guest_listener::GuestSlot;
    use crate::guid::Guid;
    pub use crate::pipe::LinkForm as Form;
    use crate::pipe::{
        current_user_sid, pipe_path, Inside, LinkListener, OwnedHandle, PassingListener,
    };

    /// [`listen_kernel`] for what only the service may serve and only the guest itself may ask
    /// for. `slot` is where the guest of the user `user` is published: the kernel process that
    /// started under `kernel`, in the host's session `session`, is told by its process.
    pub fn listen_kernel_as_service(
        slot: &GuestSlot,
        user: &str,
        kernel: Guid,
        session: u32,
        device: &str,
        form: Form,
    ) -> Result<Box<dyn Listener>, TransportError> {
        let guest = GuestAddress::Kernel(kernel, session);
        let slot = slot.clone();
        let container = Container::identity(KERNEL_CONTAINER)?;
        Ok(Box::new(LinkListener::bind_for_process(
            &pipe_name(kernel, device),
            &current_user_sid()?,
            user,
            Inside {
                session,
                container: &container,
            },
            form,
            Box::new(move |process| slot.is_kernel(guest, process)),
        )?))
    }

    /// Takes the connections of the guest behind the kernel process `kernel`, in the host's
    /// session `session`, to its device `device` and passes each to `pass`, for another process
    /// to serve.
    pub fn pass_on(
        kernel: Guid,
        session: u32,
        device: &str,
        pass: impl FnMut(OwnedHandle) + Send + 'static,
    ) -> Result<Box<dyn Listener>, TransportError> {
        let container = Container::identity(KERNEL_CONTAINER)?;
        let link = LinkListener::bind(
            &pipe_name(kernel, device),
            &current_user_sid()?,
            Some(Inside {
                session,
                container: &container,
            }),
            Form::Bytes,
        )?;
        Ok(Box::new(PassingListener::new(link, pass)))
    }

    /// Tells the kernel process `kernel`, in the host's session `session`, that this process
    /// listens again for its device `device`, so the guest's programs that wait for it connect
    /// again: what served their connections went away, and the pipe they come through stayed.
    pub fn listening_again(kernel: Guid, session: u32, device: &str) -> std::io::Result<()> {
        let container = Container::identity(KERNEL_CONTAINER)?;
        dsx_kernel::links::listening_again(
            &pipe_path(&pipe_name(kernel, device)),
            Some(Inside {
                session,
                container: &container,
            }),
        )
    }

    /// Connects to the guest's socket that the kernel process `kernel`, in the host's session
    /// `session`, gives programs of the host as `name` (such as [`super::LOG_READER`]). The
    /// kernel's process lets in the service, and for some sockets its own user too (not
    /// [`super::LOG_READER`], which only the service opens), and carries the connection to the
    /// guest's socket itself.
    pub fn reach(kernel: Guid, session: u32, name: &str) -> std::io::Result<std::fs::File> {
        let container = Container::identity(KERNEL_CONTAINER)?;
        dsx_kernel::links::reach(
            &pipe_name(kernel, name),
            Some(Inside {
                session,
                container: &container,
            }),
        )
    }

    /// Gives the process `process`, which must run as `user` (a SID), a connection to logd's
    /// reader socket of the guest at `address` (a [`GuestAddress`]'s text): the value of the
    /// handle in that process, which owns it from then on. This process opens the connection, as
    /// the service only it and the kernel's process may, and keeps no copy of it, so it neither
    /// reads nor keeps the log. `None` for a guest in a VM, whose log comes through the service.
    pub fn give_log_reader(
        address: &str,
        user: &str,
        process: Option<u32>,
    ) -> Result<Option<u64>, String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
        use windows_sys::Win32::Security::TOKEN_QUERY;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_DUP_HANDLE,
            PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let Ok(GuestAddress::Kernel(kernel, session)) = address.parse::<GuestAddress>() else {
            return Ok(None);
        };
        let Some(process) = process else {
            return Err(
                "Windows does not say which process asked, so the connection cannot be \
                        given to it"
                    .into(),
            );
        };
        // The process is held from here on, so the one checked is the one given to, whatever
        // its number names by then.
        // SAFETY: plain values; the handle is closed by OwnedHandle.
        let target = unsafe {
            OpenProcess(
                PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                process,
            )
        };
        if target.is_null() {
            return Err(format!(
                "process {process} cannot be reached: {}",
                std::io::Error::last_os_error()
            ));
        }
        let target = OwnedHandle(target);
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: a process handle with query access, and an out pointer.
        if unsafe { OpenProcessToken(target.0, TOKEN_QUERY, &mut token) } == 0 {
            return Err(format!(
                "who runs process {process} cannot be read: {}",
                std::io::Error::last_os_error()
            ));
        }
        let runs_as = crate::pipe::token_user_sid(&OwnedHandle(token))
            .map_err(|why| format!("who runs process {process} cannot be read: {why}"))?;
        if runs_as != user {
            return Err(format!(
                "process {process} runs as {runs_as}, not as {user}, whose Android it is"
            ));
        }
        let connection = reach(kernel, session, super::LOG_READER)
            .map_err(|why| format!("logd is not reachable through Android's kernel: {why}"))?;
        // The user's programs may make instances of the kernel's pipes too, as the kernel's
        // process does, so the one that served this connection must be the kernel's: a process
        // of that user in the kernel's container.
        served_by_kernel(&connection, user)?;
        let mut given: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's open connection, a process handle with the right to take a
        // handle, and an out pointer. This process's own handle closes when `connection` goes.
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                connection.as_raw_handle(),
                target.0,
                &mut given,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if duplicated == 0 {
            return Err(format!(
                "the connection cannot be given to process {process}: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Some(given as usize as u64))
    }

    /// Whether the pipe `connection` was opened on is served by a process of `user` in the
    /// kernel's container ([`KERNEL_CONTAINER`]), as Windows names the serving process.
    fn served_by_kernel(connection: &std::fs::File, user: &str) -> Result<(), String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::Security::{
            GetTokenInformation, TokenAppContainerSid, TOKEN_APPCONTAINER_INFORMATION, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let mut server = 0;
        // SAFETY: an open pipe and an out pointer.
        if unsafe { GetNamedPipeServerProcessId(connection.as_raw_handle(), &mut server) } == 0 {
            return Err(format!(
                "who serves logd's pipe cannot be read: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: plain values; the handle is closed by OwnedHandle.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, server) };
        if process.is_null() {
            return Err(format!(
                "process {server}, which serves logd's pipe, cannot be reached: {}",
                std::io::Error::last_os_error()
            ));
        }
        let process = OwnedHandle(process);
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: a process handle with query access, and an out pointer.
        if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } == 0 {
            return Err(format!(
                "who runs process {server} cannot be read: {}",
                std::io::Error::last_os_error()
            ));
        }
        let token = OwnedHandle(token);
        let runs_as = crate::pipe::token_user_sid(&token)
            .map_err(|why| format!("who runs process {server} cannot be read: {why}"))?;
        let mut room = [0u64; 64];
        let mut length = 0;
        // SAFETY: room of the size given, aligned for the answer, whose SID lies in that room.
        let told = unsafe {
            GetTokenInformation(
                token.0,
                TokenAppContainerSid,
                room.as_mut_ptr().cast(),
                std::mem::size_of_val(&room) as u32,
                &mut length,
            )
        };
        if told == 0 {
            return Err(format!(
                "the container of process {server} cannot be read: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: what was just written.
        let container =
            unsafe { (*room.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer };
        let container = if container.is_null() {
            None
        } else {
            // SAFETY: the SID the token names, inside `room`.
            Some(
                unsafe { dsx_base::user::text_of_sid(container) }
                    .map_err(|why| format!("the container of process {server}: {why}"))?,
            )
        };
        let kernel = Container::identity(KERNEL_CONTAINER).map_err(|why| why.to_string())?;
        if runs_as != user || container.as_deref() != Some(kernel.as_str()) {
            return Err(format!(
                "logd's pipe is served by process {server}, which is not Android's kernel"
            ));
        }
        Ok(())
    }

    /// Listens as this process's user for the guest behind the kernel process `kernel`, in the
    /// host's session `session`, as its device `device` (`/dev/host-<device>`).
    pub fn listen_kernel(
        kernel: Guid,
        session: u32,
        device: &str,
        form: Form,
    ) -> Result<Box<dyn Listener>, TransportError> {
        let container = Container::identity(KERNEL_CONTAINER)?;
        Ok(Box::new(LinkListener::bind(
            &pipe_name(kernel, device),
            &current_user_sid()?,
            Some(Inside {
                session,
                container: &container,
            }),
            form,
        )?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: Guid = Guid::new(0x1234_5678, 0x9abc, 0xdef0, [1, 2, 3, 4, 5, 6, 7, 8]);

    #[test]
    fn pr1_an_address_is_read_back_from_its_text() {
        for address in [GuestAddress::Kernel(ID, 0), GuestAddress::Kernel(ID, 3)] {
            assert_eq!(address.to_string().parse(), Ok(address));
        }
        // A VM's runtime ID, which an earlier release's status named, is no guest's address.
        assert!(ID.to_string().parse::<GuestAddress>().is_err());
        assert!("kernel:".parse::<GuestAddress>().is_err());
        // The session the kernel runs in is part of where it is.
        assert!(format!("kernel:{ID}").parse::<GuestAddress>().is_err());
        assert!(format!("kernel:x:{ID}").parse::<GuestAddress>().is_err());
        assert!("".parse::<GuestAddress>().is_err());
    }

    #[test]
    fn pr1_each_start_of_a_kernel_has_pipes_of_its_own() {
        let other = Guid::new(1, 2, 3, [0; 8]);
        assert_ne!(pipe_name(ID, "graphics"), pipe_name(other, "graphics"));
        assert_ne!(pipe_name(ID, "graphics"), pipe_name(ID, "control"));
    }
}
