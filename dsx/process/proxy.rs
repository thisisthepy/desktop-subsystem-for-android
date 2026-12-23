//! The way to a destination, for a program of the guest process that speaks to a proxy.
//!
//! The host's settings say for each destination whether a connection goes through a proxy, and
//! they are asked here and the connection is made here, because the host knows a connection by
//! the program that makes it: what filters or routes by the program sees the guest's program.
//! The kernel's process takes the socket over then ([`dsx_kernel::links::Links::through`]) and
//! carries what goes over it, so nothing waits here once the way is found.

#[cfg_attr(windows, path = "proxy.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "proxy.linux.rs")]
#[cfg_attr(target_os = "macos", path = "proxy.macos.rs")]
mod host;

use crate::names::open;
use std::io::{Read, Result, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The ways a process finds at a time. A program that asks for more is told there is none.
const AT_A_TIME: usize = 64;

/// What the host's calls need, with what they load the first time.
const STACK: usize = 256 << 10;

static FINDING: AtomicUsize = AtomicUsize::new(0);

/// One thread that finds a way, for as long as it does.
struct Finding;

impl Finding {
    fn new() -> Option<Self> {
        let one = Self;
        (FINDING.fetch_add(1, Ordering::Relaxed) < AT_A_TIME).then_some(one)
    }
}

impl Drop for Finding {
    fn drop(&mut self) {
        FINDING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Finds the way for the request that comes over `pipe`, on a thread of its own. The kernel's
/// side sees the end of the pipe at once when there is no thread for it.
pub(crate) fn answer(pipe: usize) {
    // SAFETY: the kernel's process gave this process the handle, for this alone.
    let mut pipe = unsafe { open(pipe) };
    let Some(finding) = Finding::new() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("proxy".into())
        .stack_size(STACK)
        .spawn(move || {
            let _finding = finding;
            let _ = find(&mut pipe);
        });
}

fn find(pipe: &mut (impl Read + Write)) -> Result<()> {
    let mut length = [0; 4];
    pipe.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > dsx_proxy::LONGEST {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut head = vec![0; length];
    pipe.read_exact(&mut head)?;
    let reached = dsx_proxy::reach_guarded(
        &head,
        dsx_proxy::host::ways,
        &*host::signer(),
        &host::refuses,
    );
    let socket = reached.stream.as_ref().map_or(0, host::value);
    let told = u32::try_from(reached.told.len()).map_err(std::io::Error::other)?;
    pipe.write_all(
        &[
            &socket.to_le_bytes()[..],
            &told.to_le_bytes(),
            &reached.told,
        ]
        .concat(),
    )?;
    // The kernel's process has a socket of its own once it lets go of the pipe, and this one's
    // is let go of then.
    let _ = pipe.read(&mut [0]);
    Ok(())
}
