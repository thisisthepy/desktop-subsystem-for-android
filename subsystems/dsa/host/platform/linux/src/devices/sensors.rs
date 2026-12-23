//! The computer's sensors for the apps in Android: the Linux sensors of the shared device
//! layer ([`LinuxSensors`]), with the IIO buffers DSA's service sets up and lends
//! ([`super::iio_buffer`]).

pub use dsx_hal::sensors::host::*;

use dsx_hal::sensors::host::lend::SocketLender;

use super::iio_buffer::LENDER_SOCKET;

/// The computer's sensors, with the buffers the service lends at its socket.
pub fn linux_sensors() -> LinuxSensors {
    LinuxSensors::new(Box::new(SocketLender::new(
        Some(LENDER_SOCKET.into()),
        crate::VERSION.into(),
    )))
}
