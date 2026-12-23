//! What runs inside the host process of a guest process.
//!
//! One host thread for each guest thread, and one loop in each: run the guest's code until it
//! needs the kernel, tell the kernel's process why it stopped, do what the kernel answers, and
//! run again. Nothing here decides anything about the guest; the kernel does.
//!
//! What is the same on every host is here: how the process begins from the line the kernel's
//! process started it with ([`Start`]) and ends, a futex's operation on a word of the guest's
//! ([`word_op`]), and how large an extended state may be. How a host runs a thread's code is
//! in that host's file: on Windows, `guest.mingw.rs`, which runs it in a compartment; on Linux,
//! `guest.linux.rs`, which runs it in the process itself. Each has `main`.
//!
//! This file names no host's interface and is built for every host whose kernel's calls are
//! known here (Windows and Linux); the Windows file on x86_64 and ARM64, the Linux file on
//! x86_64.

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "guest.mingw.rs"]
mod host;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "guest.linux.rs"]
mod host;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "guest.macosArm64.rs"]
mod host;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub use host::*;

use crate::Start;
use std::io::BufRead;
use std::sync::atomic::{AtomicU32, Ordering};

/// The status of a guest process whose host process could not run it: the kernel's process
/// is gone, or the host refused something the process cannot run without.
pub const FAILED: i32 = 125;

/// Why a guest process cannot run on.
pub type Failure = Box<dyn std::error::Error>;

/// More than any processor's extended state: an XSAVE area, or an ARM64 thread's records with
/// SVE registers of 2048 bits. A longer one is not an area.
pub const EXTENDED_MOST: u64 = 64 << 10;

/// The whole life of a guest process's host process, from the line the kernel's process
/// started it with on `input` to the status it ends with, which `run` gives.
pub fn live(mut input: impl BufRead, run: impl FnOnce(Start) -> Result<i32, Failure>) -> i32 {
    let mut line = String::new();
    let start = match input.read_line(&mut line) {
        Ok(_) => Start::from_line(&line),
        Err(_) => None,
    };
    let Some(start) = start else {
        eprintln!("this program is started by a guest's kernel, not by hand");
        return FAILED;
    };
    match run(start) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("the guest process cannot run: {error}");
            FAILED
        }
    }
}

/// Ends the process if that is how a thread's loop ended; returns when only the thread ended.
/// `Some` is the status the whole process ends with; `None` means only the thread ended.
///
/// A process none of whose threads runs is not over: the kernel may have made another that it
/// has not started here yet. The kernel lets go of the process when it is over, and this
/// process ends with that.
pub fn end_with(ended: Result<Option<i32>, Failure>) {
    match ended {
        Ok(None) => {}
        // The other threads stop here with the process, wherever they are: that is what the
        // kernel decided, or there is nothing they could go on with.
        Ok(Some(status)) => std::process::exit(status),
        Err(error) => {
            eprintln!("the guest process cannot run: {error}");
            std::process::exit(FAILED)
        }
    }
}

/// A futex's operation on `word`, or a compare and exchange, and what the word held before.
/// `None` for an operation there is none of.
pub fn word_op(word: &AtomicU32, op: u32, operand: u32, expected: u32) -> Option<u32> {
    use dsx_kernel::spaces::{
        WORD_ADD, WORD_ANDN, WORD_CMPXCHG, WORD_LOAD, WORD_OR, WORD_SET, WORD_XOR,
    };
    let order = Ordering::SeqCst;
    Some(match op {
        WORD_SET => word.swap(operand, order),
        WORD_ADD => word.fetch_add(operand, order),
        WORD_OR => word.fetch_or(operand, order),
        WORD_ANDN => word.fetch_and(!operand, order),
        WORD_XOR => word.fetch_xor(operand, order),
        WORD_LOAD => word.load(order),
        WORD_CMPXCHG => match word.compare_exchange(expected, operand, order, order) {
            Ok(held) | Err(held) => held,
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_kernel::spaces::{
        WORD_ADD, WORD_ANDN, WORD_CMPXCHG, WORD_LOAD, WORD_OR, WORD_SET, WORD_XOR,
    };

    #[test]
    fn fr48_a_word_of_the_guest_changes_as_the_futex_operation_says() {
        let word = AtomicU32::new(0b1100);
        let done = |op, operand, expected| word_op(&word, op, operand, expected);
        assert_eq!(done(WORD_SET, 0b1010, 0), Some(0b1100));
        assert_eq!(done(WORD_ADD, 1, 0), Some(0b1010));
        assert_eq!(done(WORD_OR, 0b0100, 0), Some(0b1011));
        assert_eq!(done(WORD_ANDN, 0b0011, 0), Some(0b1111));
        assert_eq!(done(WORD_XOR, 0b0101, 0), Some(0b1100));
        // The exchange writes only where the word holds what was expected.
        assert_eq!(done(WORD_CMPXCHG, 7, 0), Some(0b1001));
        assert_eq!(done(WORD_CMPXCHG, 7, 0b1001), Some(0b1001));
        assert_eq!(done(WORD_LOAD, 1, 0), Some(7));
        assert_eq!(done(99, 1, 0), None);
        assert_eq!(word.into_inner(), 7);
    }
}
