//! Uninstalling waits for no other program: work on a user's files whose every step ends in a
//! known time.
//!
//! A call into Windows that takes longer than it may is ended, and what it was about stays and is
//! reported, as a file that is open is. After [`MOST_HELD`] of them in one piece of work the rest
//! of it stays too.

use std::cell::RefCell;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::IO::CancelSynchronousIo;

/// How long one step may take: far longer than any that only waits for the disk.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// How many steps of one piece of work may be ended before the rest of it stays.
pub const MOST_HELD: u32 = 2;

enum Said {
    Step,
    Done(Vec<String>),
}

struct Steps {
    said: Sender<Said>,
    stopped: Arc<AtomicBool>,
}

thread_local! {
    static STEPS: RefCell<Option<Steps>> = const { RefCell::new(None) };
}

/// Says that the work goes on, before each file or key it touches. An error once the work is to
/// end. Outside of [`run`] it does nothing.
pub fn step() -> Result<(), String> {
    STEPS.with_borrow(|steps| {
        let Some(steps) = steps else {
            return Ok(());
        };
        let _ = steps.said.send(Said::Step);
        if steps.stopped.load(Ordering::Acquire) {
            return Err("it stays, as programs that use other files kept them too long".into());
        }
        Ok(())
    })
}

/// Runs `work`, which says what stays, on a thread of its own, and ends a step of it that takes
/// longer than `patience`. It takes at most [`MOST_HELD`] + 1 times that longer than its steps do
/// by themselves.
pub fn run(patience: Duration, work: impl FnOnce() -> Vec<String> + Send + 'static) -> Vec<String> {
    let (said, heard) = channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let steps = Steps {
        said: said.clone(),
        stopped: Arc::clone(&stopped),
    };
    let worker = std::thread::Builder::new()
        .name("dsa-uninstall".into())
        .spawn(move || {
            STEPS.set(Some(steps));
            let problems = work();
            STEPS.set(None);
            let _ = said.send(Said::Done(problems));
        });
    let worker = match worker {
        Ok(worker) => worker,
        Err(why) => return vec![format!("nothing is removed: starting a thread: {why}")],
    };
    let mut held = 0;
    loop {
        match heard.recv_timeout(patience) {
            Ok(Said::Step) => {}
            Ok(Said::Done(problems)) => return problems,
            Err(RecvTimeoutError::Disconnected) => {
                return vec!["removing them failed before the end, so the rest stays".into()]
            }
            Err(RecvTimeoutError::Timeout) => {
                held += 1;
                if held > MOST_HELD {
                    // Windows did not even end the call. The thread goes with this process.
                    return vec!["Windows does not answer, so the rest stays".into()];
                }
                if held == MOST_HELD {
                    stopped.store(true, Ordering::Release);
                }
                // SAFETY: the handle of a thread that `worker` keeps open. When the thread waits
                // for nothing, nothing is ended.
                unsafe { CancelSynchronousIo(worker.as_raw_handle() as HANDLE) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Pipes::CreatePipe;

    const SOON: Duration = Duration::from_millis(200);

    /// Both ends of a pipe nobody writes to, so that reading it waits.
    fn silent_pipe() -> (File, File) {
        let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: room for the two handles, each owned by the File made of it.
        unsafe {
            assert_ne!(CreatePipe(&mut read, &mut write, std::ptr::null(), 0), 0);
            (
                File::from_raw_handle(read as _),
                File::from_raw_handle(write as _),
            )
        }
    }

    #[test]
    fn fr19_uninstalling_ends_a_step_another_program_holds_up_and_goes_on() {
        let (mut read, write) = silent_pipe();
        let problems = run(SOON, move || {
            step().unwrap();
            let why = read.read(&mut [0; 1]).unwrap_err();
            vec![format!("held: {why}"), format!("next: {:?}", step())]
        });
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("held: "), "{problems:?}");
        assert_eq!(problems[1], "next: Ok(())");
        drop(write);
    }

    #[test]
    fn fr19_uninstalling_leaves_the_rest_once_too_much_was_held_up() {
        let (mut read, write) = silent_pipe();
        let problems = run(SOON, move || {
            (0..1000)
                .map_while(|_| match step() {
                    Ok(()) => Some(read.read(&mut [0; 1]).unwrap_err().to_string()),
                    Err(_) => None,
                })
                .collect()
        });
        assert_eq!(problems.len(), MOST_HELD as usize, "{problems:?}");
        drop(write);
    }

    #[test]
    fn fr19_uninstalling_says_what_stays_also_when_nothing_is_held_up() {
        assert_eq!(run(PATIENCE, || vec!["one".into()]), ["one"]);
        assert_eq!(run(PATIENCE, || panic!("a fault")).len(), 1);
        assert_eq!(step(), Ok(()), "outside of any work");
    }
}
