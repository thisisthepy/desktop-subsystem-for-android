//! The names that the programs of a guest process ask for, answered by its host process.
//!
//! The host's resolver is asked here and not in the kernel's process, because the host knows a
//! question by the program that asks it: what filters or routes names by the program sees the
//! guest's program. The host and the guest each keep what they were told for as long as it
//! holds, so nothing is kept here.
//!
//! A question is a stream of bytes from the kernel's process and back ([`pair`]). A DNS message
//! goes over it as it does over TCP, behind its length in two bytes.

#[cfg_attr(windows, path = "names.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "names.linux.rs")]
#[cfg_attr(target_os = "macos", path = "names.macos.rs")]
mod host;

#[cfg(not(target_os = "macos"))]
pub(crate) use host::value;
pub(crate) use host::{open, pair};

use dsx_names::{response_of, HostResolver};
use dsx_syscall::channel::Names;
use host::Resolver;
use std::io::{Read, Result, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The questions a process has the host look at together. The program asks again what had no
/// answer.
const AT_A_TIME: usize = 64;

/// What the resolver's own calls need, with what they load the first time.
const STACK: usize = 256 << 10;

static ASKING: AtomicUsize = AtomicUsize::new(0);

/// One thread that asks, for as long as it does.
struct Asking;

impl Asking {
    fn new() -> Option<Self> {
        let one = Self;
        (ASKING.fetch_add(1, Ordering::Relaxed) < AT_A_TIME).then_some(one)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        ASKING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Answers what comes over `names`, on a thread of its own until the kernel's side is done with
/// it. That side sees the end at once when this cannot.
pub(crate) fn answer(names: Names) {
    // SAFETY: the kernel's process gave this process the handle, for this alone.
    let mut pipe = unsafe { open(names.pipe) };
    let Some(asking) = Asking::new() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("names".into())
        .stack_size(STACK)
        .spawn(move || {
            let _asking = asking;
            // It ends with the pipe, which the kernel's side closes.
            while answer_one(&mut pipe, names.datagrams).is_ok() {}
        });
}

fn answer_one(pipe: &mut (impl Read + Write), datagrams: bool) -> Result<()> {
    let mut length = [0; 2];
    pipe.read_exact(&mut length)?;
    // The program asks no more, and no length is no question.
    let mut query = vec![0; u16::from_be_bytes(length).into()];
    pipe.read_exact(&mut query)?;
    let answer = dsx_names::answer(&query, !datagrams, |_, question| {
        response_of(question, Resolver.resolve(question, &query))
    });
    // What is no question has no answer.
    let answer = answer.ok_or(std::io::ErrorKind::InvalidData)?;
    let length = u16::try_from(answer.len()).map_err(std::io::Error::other)?;
    pipe.write_all(&[&length.to_be_bytes(), &answer[..]].concat())
}
