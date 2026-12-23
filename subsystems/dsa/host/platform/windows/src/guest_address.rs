//! Where the host finds the running guest, and listening for it there: behind a kernel process
//! that is a program of this host, over named pipes (`dsa-host-windows-base`, which also has the
//! address itself).

pub use dsa_host_windows_base::guest_address::*;

#[cfg(windows)]
pub use listen::{listen, listen_as_service};

#[cfg(windows)]
mod listen {
    use dsa_transport::{Listener, TransportError};

    use super::{listen_kernel, listen_kernel_as_service, Form, GuestAddress};
    use crate::guest_listener::GuestSlot;

    /// Listens for what only the service may serve and only the guest itself may ask for, as
    /// its device `device` (`/dev/host-<device>`). `slot` is where the guest of the user `user`
    /// is published: its kernel is told by its process.
    pub fn listen_as_service(
        slot: &GuestSlot,
        user: &str,
        guest: GuestAddress,
        device: &str,
        form: Form,
    ) -> Result<Box<dyn Listener>, TransportError> {
        let GuestAddress::Kernel(kernel, session) = guest;
        listen_kernel_as_service(slot, user, kernel, session, device, form)
    }

    /// Listens for the guest at `guest` as this process's user, as its device `device`
    /// (`/dev/host-<device>`).
    pub fn listen(
        guest: GuestAddress,
        device: &str,
        form: Form,
    ) -> Result<Box<dyn Listener>, TransportError> {
        let GuestAddress::Kernel(kernel, session) = guest;
        listen_kernel(kernel, session, device, form)
    }
}
