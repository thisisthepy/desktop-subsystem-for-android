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
pub use listen::{listen_kernel, listen_kernel_as_service, listening_again, pass_on, reach, Form};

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
    /// kernel's process lets in only its own user and the service, and carries the connection to
    /// the guest's socket itself.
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
