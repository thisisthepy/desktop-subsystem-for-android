//! An IIO sensor's buffer: the kernel's way of telling a program of each new reading.
//!
//! A channel's sysfs file (`in_magn_x_raw`) is read when a program asks: the kernel never
//! signals a change on it (`iio_read_channel_info` in drivers/iio/industrialio-core.c formats
//! the driver's value and nothing more). The buffer is the one place a reading arrives by
//! itself: the driver pushes a sample when the device reports one (a HID sensor hub reports
//! on change, past the sensitivity it is given), and `poll` on `/dev/iio:deviceN` wakes the
//! reader when a sample is there (`iio_buffer_poll`, with a watermark of one sample by
//! default). A thread that waits there sleeps until the sensor has something new.
//!
//! Setting a buffer up writes files only root may write (its scan elements, its trigger,
//! `buffer/enable`), and the device node is root's alone, so the service does that and hands
//! the open node to the user's lender ([`crate::sensor_buffers`], over
//! [`LENDER_SOCKET`]). The lender's half, asking the service for the node, is the shared device
//! layer's ([`dsx_hal::sensors::host::lend`]). How a sample is laid out is [`crate::iio_scan`].

/// Where the service lends sensor buffers.
pub const LENDER_SOCKET: &str = "/run/dsa/sensors.sock";

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn fr26_the_lender_finds_the_service_beside_the_local_api() {
        assert_eq!(
            Path::new(LENDER_SOCKET),
            crate::sensor_buffers::socket_beside(Path::new(crate::config::DEFAULT_SOCKET))
        );
    }
}
