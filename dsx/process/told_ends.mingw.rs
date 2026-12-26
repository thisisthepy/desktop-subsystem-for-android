//! How the kernel's process hears that something of the host's is about to end a guest process.
//!
//! Windows can watch a program for its end (silent process exit, which the setup turns on for the programs
//! of guest processes, `dsx_setup::endings`). Whoever ends such a program with `TerminateProcess` then waits
//! until a program that Windows starts first has ended, and the one that is to end runs on meanwhile. That
//! first program is a small one of the subsystem's own ([`notice`]). It goes this way:
//!
//! 1. It asks the process that is to end which container it runs in, and connects to every pipe of that
//!    container's kernels ([`Ends`]). The process that started the container serves it, since a program
//!    in the container can make no pipe that others find.
//! 2. That one asks its kernel's process, over a pipe that the kernel's process alone may open
//!    ([`follow`]), which has the guest process leave ([`crate::ending`]).
//! 3. The notice program waits until the guest process has ended by itself, and ends too. Then there is
//!    nothing left for whoever wanted the end.
//!
//! When the kernel's process is gone the guest process ends with it, so nobody waits then either. There is no
//! limit to the wait: to let the process be ended after some time would cut the kernel's work, which is
//! what all of this is there against.
//!
//! The notice program runs as whoever ends the process, which may be an administrator. So its file must be
//! where only administrators write, it reads nothing but the number of a process, and it believes a pipe
//! only when the user of the guest process, the system or the administrators made it. A pipe takes the
//! same three. A program of the user's that says of a process that it ends has that process end, which it
//! could do anyway.

use crate::beside::{self, Beside, Kind, Place, Whose};
use crate::contain::Container;
use crate::guests::Guests;
use dsx_setup::endings;
use std::fs::File;
use std::io::{Error, Read, Result, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    OpenProcess, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

/// What the pipe for the notice programs is called, before the number of who serves it: more than one kernel
/// of a user may run in one container.
const NOTICES: &str = "ends-";
/// What the pipe for the kernel's process is called, before the same number.
const KERNELS: &str = "ends-kernel-";

/// What is said of a guest process: that it leaves, or that this kernel has none of that number.
const LEAVES: u8 = 1;
const NOT_MINE: u8 = 0;

/// Every thread here does no more than ask and wait.
const STACK: usize = 64 << 10;

/// Hears of the ends of a container's programs for its kernel, for as long as it is kept. The process that
/// started the container has this.
pub struct Ends {
    _notices: Beside,
}

impl Ends {
    /// Begins for the programs of `container`, whose kernel's process is started after this with
    /// [`Ends::for_kernel`].
    pub fn start(container: &Container) -> Result<Self> {
        let own = std::process::id();
        let place = Place::of(
            container,
            &format!("{KERNELS}{own}"),
            Whose::Kernels,
            Kind::Bytes,
        )?;
        let kernel = Mutex::new(place.make()?);
        let serve = move |notice: &mut beside::Pipe| {
            let mut process = [0; 4];
            if notice.read_exact(&mut process).is_err() {
                return;
            }
            let answer = {
                let mut kernel = kernel.lock().unwrap_or_else(|held| held.into_inner());
                let mut said = [NOT_MINE];
                // A kernel that has not opened its pipe yet has no guest process, and neither has one
                // that is gone.
                let asked =
                    (kernel.write_all(&process)).and_then(|()| kernel.read_exact(&mut said));
                match asked {
                    Ok(()) => said[0],
                    Err(_) => NOT_MINE,
                }
            };
            let _ = notice.write_all(&[answer]);
            // What was written goes with this end, so the other one closes first.
            let _ = notice.read(&mut [0]);
        };
        let notices = Place::outside(container, &format!("{NOTICES}{own}"))?;
        Ok(Self {
            _notices: Beside::serve(notices, "ends", STACK, Arc::new(serve))?,
        })
    }

    /// The value of the option [`OPTION`] for a kernel's process that this one starts.
    pub fn for_kernel() -> String {
        std::process::id().to_string()
    }
}

/// The option of the kernel's program that says which process serves [`Ends`] for it.
pub const OPTION: &str = "--told-of-ends";

/// Calls `leave` with each process whose end the process of number `by` hears of. It has the process leave,
/// and says whether it is one of the guest's ([`crate::guests::Guests::leave_process`]). The calling process
/// is the kernel's, in its container.
pub fn follow(by: &str, leave: impl Fn(u32) -> bool + Send + 'static) -> Result<()> {
    let container = beside::container()
        .ok_or_else(|| Error::other("the kernel's process is in no container"))?;
    let mut asks = beside::open(&format!("{KERNELS}{by}"), &container)?;
    std::thread::Builder::new()
        .name("ends".into())
        .stack_size(STACK)
        .spawn(move || {
            let mut process = [0; 4];
            while asks.read_exact(&mut process).is_ok() {
                let known = leave(u32::from_le_bytes(process));
                if asks
                    .write_all(&[if known { LEAVES } else { NOT_MINE }])
                    .is_err()
                {
                    return;
                }
            }
        })?;
    Ok(())
}

/// Whether this Windows waits for the program that it starts before the guest process's program at `program`
/// is ended: one is started, which waits for its first line, and ended as anybody else would. Setup had
/// Windows start [`notice`] before.
///
/// It takes as long as such an end does, some tenths of a second.
pub fn is_waited_for(program: &Path) -> Result<bool> {
    let trial = Mutex::new(None::<Child>);
    let trial = Arc::new(trial);
    let (tell, told) = std::sync::mpsc::channel();
    let ended = trial.clone();
    let serve = move |notice: &mut beside::Pipe| {
        let mut process = [0; 4];
        if notice.read_exact(&mut process).is_err() {
            return;
        }
        let mut trial = ended.lock().unwrap_or_else(|held| held.into_inner());
        let its = (trial.as_ref()).is_some_and(|it| it.id() == u32::from_le_bytes(process));
        let _ = notice.write_all(&[if its { LEAVES } else { NOT_MINE }]);
        if let Some(mut trial) = trial.take_if(|_| its) {
            // Whoever ends it waits for the notice program, which waits for this.
            let _ = tell.send(());
            let raw = trial.as_raw_handle() as HANDLE;
            // SAFETY: the handle is open. It has nothing of anybody's to finish.
            let _ = unsafe { crate::ended::host::end_other(raw, 0) };
            let _ = trial.wait();
        }
        let _ = notice.read(&mut [0]);
    };
    let place = Place::alone(&format!("{NOTICES}{}", std::process::id()))?;
    let _notices = Beside::serve(place, "ends", STACK, Arc::new(serve))?;
    let mut child = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    // It runs its own code once it has read this, which is no whole line.
    let mut input = File::from(OwnedHandle::from(child.stdin.take().expect("it is piped")));
    input.write_all(b" ")?;
    input.sync_all()?;
    let process = child.as_handle().try_clone_to_owned()?;
    *trial.lock().unwrap_or_else(|held| held.into_inner()) = Some(child);
    let raw = process.as_raw_handle() as HANDLE;
    // SAFETY: the handle is open, with every right.
    unsafe {
        // It fails when the process ended by itself meanwhile.
        TerminateProcess(raw, 0);
        WaitForSingleObject(raw, INFINITE);
    }
    Ok(told.try_recv().is_ok())
}

/// What [`keep`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// Windows starts the notice program before a guest process is ended.
    Told,
    /// Nothing of the kernel's work is in a guest process, so an end is not held up for it.
    NotInside,
    NotTrusted,
}

/// Whether ends are to be told of: the one rule for every subsystem.
fn is_to_be(runs_kernel: bool, trusted: bool) -> Kept {
    match (runs_kernel, trusted) {
        (false, _) => Kept::NotInside,
        (_, false) => Kept::NotTrusted,
        _ => Kept::Told,
    }
}

/// Has Windows start `notice` before a guest process is ended whose program has the file name of `program` or
/// one of `others`, and no other of this subsystem's; or takes all of that back, where the kernel's code
/// does not run in the guest's processes ([`Guests::RUNS_KERNEL`]) or the subsystem is not `trusted`: its
/// programs are neither signed nor a development build's, and a security program may look twice at a
/// program that nobody signed and that is started as others end. A Windows that does not wait for the
/// notice program has nothing set: each end would only take longer. An administrator's rights are needed.
pub fn keep(
    program: &Path,
    others: &[&str],
    notice: &Path,
    trusted: bool,
) -> std::result::Result<Kept, String> {
    let kept = is_to_be(<Guests>::RUNS_KERNEL, trusted);
    if kept != Kept::Told {
        endings::clear(notice)?;
        return Ok(kept);
    }
    let file = (program.file_name().and_then(|it| it.to_str()))
        .ok_or_else(|| format!("{} has no file name", program.display()))?;
    let files: Vec<&str> = std::iter::once(file)
        .chain(others.iter().copied())
        .collect();
    endings::clear_others(&files, notice)?;
    // First the one that is tried.
    endings::set(&files[..1], notice)?;
    if !endings::is_tried(program) {
        let seen = is_waited_for(program)
            .map_err(|why| format!("ending a process to see what Windows does: {why}"))
            .and_then(|waits| match waits {
                true => endings::note_tried(program),
                false => {
                    Err("this Windows does not wait before it lets a program be ended".to_owned())
                }
            });
        if let Err(why) = seen {
            return Err(match endings::clear(notice) {
                Ok(()) => why,
                Err(left) => format!("{why}; {left}"),
            });
        }
    }
    endings::set(&files[1..], notice)?;
    Ok(Kept::Told)
}

/// The whole life of the program that Windows starts before a guest process is ended, with the number of
/// that process as its first argument. It says nothing: there is nobody to read it.
pub fn notice() {
    let process = std::env::args().nth(1).and_then(|it| it.parse().ok());
    if let Some(process) = process {
        let _ = tell(process);
    }
}

fn tell(process: u32) -> Result<()> {
    let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: a plain call; the handle is this function's own.
    let handle = unsafe {
        let handle = OpenProcess(rights, 0, process);
        if handle.is_null() {
            return Err(Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(handle as _)
    };
    let raw = handle.as_raw_handle() as HANDLE;
    let its = beside::Who::of(raw)?;
    // One in no container is that of a try ([`is_waited_for`]).
    let container = its.container.as_deref().unwrap_or(beside::ALONE);
    for mut pipe in beside::open_every(NOTICES, container, &its.user)? {
        if asks(&mut pipe, process).unwrap_or(false) {
            // SAFETY: the handle is open.
            unsafe { WaitForSingleObject(raw, INFINITE) };
            break;
        }
    }
    Ok(())
}

/// Whether the kernel behind `pipe` has the process, and has it leave now.
fn asks(pipe: &mut File, process: u32) -> Result<bool> {
    pipe.write_all(&process.to_le_bytes())?;
    let mut said = [NOT_MINE];
    pipe.read_exact(&mut said)?;
    Ok(said[0] == LEAVES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr35_only_a_guest_with_the_kernels_code_in_its_processes_is_told_of_ends() {
        assert_eq!(is_to_be(true, true), Kept::Told);
        assert_eq!(is_to_be(true, false), Kept::NotTrusted);
        assert_eq!(is_to_be(false, true), Kept::NotInside);
        assert_eq!(is_to_be(false, false), Kept::NotInside);
    }
}
