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
//! known here, on x86_64 and ARM64.

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "guest.mingw.rs"]
mod host;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "guest.linux.rs"]
mod host;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "guest.macosArm64.rs"]
mod host;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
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

/// The whole life of a guest process's host process, from the line the kernel's process
/// started it with on `input` to the status it ends with, which `run` gives.
pub fn live(input: impl BufRead, run: impl FnOnce(Start) -> Result<i32, Failure>) -> i32 {
    let never = |_, _| Err::<(), Failure>("no process of this host is made ahead".into());
    live_ahead(input, never, |start, _| run(start))
}

/// As [`live`], also for a process that is made before the guest has anything for it to run: `ready`
/// gets everything ready that is the same for every guest process, from where the
/// kernel is ([`Start::kernel`]) and what the host's hypervisor gives ([`Start::platform`]), and `run` has it with the start line, whenever that comes. The end of
/// the input before it means that nobody needs the process.
fn live_ahead<T>(
    mut input: impl BufRead,
    ready: impl FnOnce([u64; crate::start::KERNEL], Vec<u64>) -> Result<T, Failure>,
    run: impl FnOnce(Start, Option<T>) -> Result<i32, Failure>,
) -> i32 {
    let mut made = None;
    let start = {
        let mut line = String::new();
        // A line that is not read whole is no line of the kernel's process.
        let mut read = |line: &mut String| {
            line.clear();
            input.read_line(line).unwrap_or(0) != 0
        };
        read(&mut line);
        if let Some((kernel, platform)) = crate::start::from_ahead_line(&line) {
            match ready(kernel, platform) {
                Ok(ready) => made = Some(ready),
                Err(error) => {
                    eprintln!("a guest process cannot be made ready: {error}");
                    crate::crash::leave(FAILED)
                }
            }
            if !read(&mut line) {
                return 0;
            }
        }
        Start::from_line(&line)
    };
    // Nothing more comes, and the process may run for days.
    drop(input);
    let Some(start) = start else {
        eprintln!("this program is started by a guest's kernel, not by hand");
        return FAILED;
    };
    match run(start, made) {
        Ok(status) => status,
        Err(error) => {
            cannot_run(&error);
            crate::crash::leave(FAILED)
        }
    }
}

/// Says why the process ends, and which one it is to the host. Whose program was in it says the kernel,
/// as it hears that the process is gone.
fn cannot_run(error: &dyn std::fmt::Display) {
    eprintln!(
        "the guest process {} cannot run: {error}",
        std::process::id()
    );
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
        Ok(Some(status)) => crate::ended::now(status),
        Err(error) => {
            cannot_run(&error);
            crate::crash::leave(FAILED)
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

    /// Input that says when it is let go.
    struct Watched<'a>(&'a [u8], &'a std::cell::Cell<bool>);

    impl std::io::Read for Watched<'_> {
        fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(to)
        }
    }

    impl Drop for Watched<'_> {
        fn drop(&mut self) {
            self.1.set(true);
        }
    }

    #[test]
    fn nfr1_a_process_keeps_nothing_of_its_start_line_while_it_runs() {
        let start = Start {
            pool_len: 1 << 40,
            changes_pages: 3,
            ..Default::default()
        };
        let gone = std::cell::Cell::new(false);
        let line = start.to_line();
        let input = std::io::BufReader::with_capacity(8, Watched(line.as_bytes(), &gone));
        let status = live(input, |told| {
            assert_eq!(told, start);
            assert!(gone.get(), "the input is still there");
            Ok(7)
        });
        assert_eq!(status, 7);
    }

    #[test]
    fn x_fr23_a_process_made_ahead_is_ready_before_it_is_told_what_to_run() {
        let start = Start {
            pool: 4,
            pool_len: 8,
            channel: [1, 2, 3],
            control: [4, 5, 6],
            stops: [7, 8],
            bell: 9,
            changes_at: 0,
            changes_pages: 1,
            own_at: 0,
            barriers: 0,
            pool_at: 0,
            block: Default::default(),
            files_end: 0,
            empties: false,
            kernel: [0; crate::start::KERNEL],
            rings: vec![10, 11],
            platform: vec![5, 6],
        };
        let line = start.to_line();
        let lives = |input: &str| {
            let mut ran = None;
            let status = live_ahead(
                input.as_bytes(),
                |kernel, it| Ok((kernel, it)),
                |told, made| {
                    ran = Some((told, made));
                    Ok(3)
                },
            );
            (status, ran)
        };
        assert_eq!(lives(&line), (3, Some((start.clone(), None))));
        let ahead = crate::start::ahead_line(&[1, 2, 3, 4, 5, 6, 7, 8, 9], &[5, 6]);
        let both = lives(&format!("{ahead}{line}"));
        assert_eq!(
            both,
            (
                3,
                Some((start, Some(([1, 2, 3, 4, 5, 6, 7, 8, 9], vec![5, 6]))))
            )
        );
        // Nobody needed it.
        assert_eq!(lives(&ahead), (0, None));
        assert_eq!(lives("by hand\n"), (FAILED, None));
        assert_eq!(lives(&format!("{ahead}{ahead}")), (FAILED, None));
    }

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
