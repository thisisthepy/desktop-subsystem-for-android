//! logd's reader socket of an Android whose kernel is a program of this host, which the service
//! connects to and passes to the caller's `dsa logcat` over the local API's Unix socket
//! (`SCM_RIGHTS`), as the Windows service puts it into the caller's process.
//!
//! Such an Android's address ([`dsa_host_core::host_api::UserGuest::vm_id`]) is
//! [`kernel_guest`]: which start of it runs, and the folder its kernel's process makes the places
//! of the guest's sockets in (`--reach <folder>/logdr=/dev/socket/logdr,drops,service`). Only the
//! service may connect there: the kernel's process ends the connection of anyone else. An Android in a VM
//! has another address, and its log comes through the service.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;

use dsa_host_core::host_api::LogReader;
use dsa_transport::Passed;

/// What the address of an Android whose kernel is a program of this host begins with.
pub const KERNEL_GUEST: &str = "kernel:";

/// The address of an Android whose kernel is a program of this host: `start` names this start
/// of it, as each boot of an Android has an address of its own, and `folder` has the kernel's
/// places.
pub fn kernel_guest(start: &str, folder: &Path) -> String {
    format!("{KERNEL_GUEST}{start}:{}", folder.display())
}

/// The name of logd's reader socket's place among the kernel's places.
pub const LOG_READER: &str = "logdr";

/// Where logd's reader socket is in the guest.
pub const LOG_READER_PATH: &str = "/dev/socket/logdr";

/// Connects to logd's reader socket of the Android at `address`, through its kernel's process,
/// for the connection to go with the answer to the caller ([`LogReader::Passed`]). `None` for
/// an Android in a VM. The user and the process are not needed: the descriptor goes over the
/// caller's own connection, to the caller alone.
pub fn pass_log_reader(
    address: &str,
    _user: &str,
    _process: Option<u32>,
) -> Result<Option<LogReader>, String> {
    let Some(kernel) = address.strip_prefix(KERNEL_GUEST) else {
        return Ok(None);
    };
    let Some((_, folder)) = kernel.split_once(':') else {
        return Err(format!("{address} is no address of an Android's kernel"));
    };
    let place = Path::new(folder).join(LOG_READER);
    let stream = UnixStream::connect(&place).map_err(|why| {
        format!(
            "logd is not reachable through Android's kernel at {}: {why}",
            place.display()
        )
    })?;
    Ok(Some(LogReader::Passed(Passed::new(OwnedFd::from(stream)))))
}
