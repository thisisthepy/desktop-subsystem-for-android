//! A system call's way to the kernel's side of a channel and back.
#![cfg(any(windows, target_os = "macos"))]

use dsx_syscall::{Call, Channel, Reply, Request, DEBUG_PAIRS, KEYS};
use std::sync::Arc;
use std::time::Duration;

fn call(number: u64) -> Call {
    Call {
        number,
        arguments: [number + 1, 2, 3, 4, 5, 6],
        next: 7,
    }
}

/// A kernel's side that answers each call with the sum of its number and first argument.
fn kernel(channel: Arc<Channel>) -> std::thread::JoinHandle<u64> {
    std::thread::spawn(move || {
        let mut served = 0;
        while let Some(Request::Syscall(call)) = channel.next() {
            channel.answer(call.number + call.arguments[0]);
            served += 1;
        }
        served
    })
}

#[test]
fn fr48_a_call_reaches_the_kernel_side_and_its_answer_returns() {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let kernel = kernel(channel.clone());
    for number in 0..10_000 {
        assert_eq!(channel.call(call(number)), Some(2 * number + 1));
    }
    channel.close();
    assert_eq!(kernel.join().unwrap(), 10_000);
}

#[test]
fn fr48_a_side_that_sleeps_is_woken_by_the_other() {
    // With no time awake, each side sleeps at once and every call wakes both.
    let channel = Arc::new(Channel::create(Duration::ZERO).unwrap());
    let kernel = kernel(channel.clone());
    for number in 0..2_000 {
        assert_eq!(channel.call(call(number)), Some(2 * number + 1));
    }
    // A call after both sides have slept for a while still gets through.
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(channel.call(call(7)), Some(15));
    channel.close();
    assert_eq!(kernel.join().unwrap(), 2_001);
}

#[test]
fn fr48_closing_a_channel_releases_both_sides() {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    // The kernel's side takes a call and never answers it.
    let stuck = {
        let channel = channel.clone();
        std::thread::spawn(move || {
            let first = channel.next();
            (first, channel.next())
        })
    };
    let caller = {
        let channel = channel.clone();
        std::thread::spawn(move || channel.call(call(1)))
    };
    std::thread::sleep(Duration::from_millis(50));
    channel.close();
    assert_eq!(caller.join().unwrap(), None);
    assert_eq!(
        stuck.join().unwrap(),
        (Some(Request::Syscall(call(1))), None)
    );
    assert_eq!(channel.call(call(2)), None);
}

#[test]
fn fr48_another_end_opened_from_the_handles_shares_the_channel() {
    let channel = Channel::create(Channel::SPIN).unwrap();
    // Within one process the two ends cannot both own the same handles, so the second end
    // is never dropped.
    // SAFETY: the handles are this process's own, and `other` is leaked, so only `channel`
    // closes them.
    let other = std::mem::ManuallyDrop::new(Arc::new(unsafe {
        Channel::open(channel.handles(), Channel::SPIN).unwrap()
    }));
    let kernel = kernel(Arc::clone(&other));
    assert_eq!(channel.call(call(20)), Some(41));
    channel.close();
    assert_eq!(kernel.join().unwrap(), 1);
}

#[cfg(windows)]
#[test]
fn fr52_a_process_the_owner_starts_does_not_inherit_a_channel() {
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
    let channel = Channel::create(Duration::ZERO).unwrap();
    for handle in channel.handles() {
        let mut flags = 0;
        // SAFETY: the handle is the channel's own and open; the call writes its flags.
        let read = unsafe { GetHandleInformation(handle as HANDLE, &mut flags) };
        assert_ne!(read, 0);
        assert_eq!(
            flags & HANDLE_FLAG_INHERIT,
            0,
            "a process is given its channels, they do not come with being started"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn fr52_a_process_the_owner_starts_does_not_inherit_a_channel() {
    let channel = Channel::create(Duration::ZERO).unwrap();
    let fd = channel.handles()[0] as i32;
    // SAFETY: the descriptor is the channel's own and open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    assert_ne!(flags, -1);
    assert_ne!(
        flags & libc::FD_CLOEXEC,
        0,
        "a process is given its channels, they do not come with being started"
    );
}

#[test]
fn nfr1_a_long_wait_is_told_of_once_and_goes_on() {
    let channel = Arc::new(Channel::create(Duration::ZERO).unwrap());
    let there = channel.clone();
    let (told, hears) = std::sync::mpsc::channel();
    let caller = std::thread::spawn(move || {
        let told = || told.send(()).unwrap();
        let quick = Duration::from_secs(60);
        let first = there.request_or_after(Request::Syscall(call(1)), quick, &told);
        assert!(matches!(first, Some(Reply::Return(2))));
        let soon = Duration::from_millis(10);
        there.request_or_after(Request::Syscall(call(2)), soon, &told)
    });
    channel.next().expect("a call");
    channel.answer(2);
    channel.next().expect("another call");
    hears.recv().expect("told of the long wait");
    std::thread::sleep(Duration::from_millis(50));
    channel.answer(3);
    assert!(matches!(caller.join().unwrap(), Some(Reply::Return(3))));
    assert!(hears.recv().is_err(), "told of more than one long wait");
}

#[test]
fn fr48_an_arm64_exception_and_its_debug_registers_pass_whole() {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let thread = {
        let channel = channel.clone();
        std::thread::spawn(move || {
            channel.request(Request::Exception {
                syndrome: 0x9600_0045,
                address: 0xdead_beef_f000,
            })
        })
    };
    assert_eq!(
        channel.next(),
        Some(Request::Exception {
            syndrome: 0x9600_0045,
            address: 0xdead_beef_f000,
        })
    );
    let pairs: [u64; DEBUG_PAIRS] = std::array::from_fn(|index| 0x1000 + index as u64);
    channel.reply(Reply::SetDebugPairs(pairs));
    assert_eq!(thread.join().unwrap(), Some(Reply::SetDebugPairs(pairs)));
    channel.close();
}

#[test]
fn fr48_an_arm64_threads_pointer_authentication_keys_pass_whole() {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let keys: [u64; KEYS] = std::array::from_fn(|index| 0x5eed_0000 + index as u64);
    let thread = {
        let channel = channel.clone();
        std::thread::spawn(move || channel.request(Request::KeysSet { taken: true }))
    };
    assert_eq!(channel.next(), Some(Request::KeysSet { taken: true }));
    channel.reply(Reply::SetKeys {
        keys,
        enabled: 0b0101,
    });
    assert_eq!(
        thread.join().unwrap(),
        Some(Reply::SetKeys {
            keys,
            enabled: 0b0101
        })
    );
    channel.close();
}

// On macOS there is no such question.
#[cfg(not(target_os = "macos"))]
#[test]
fn nfr1_the_kernels_question_where_a_process_shows_its_memory_passes_whole() {
    let channel = Arc::new(Channel::create(Channel::SPIN).unwrap());
    let control = {
        let channel = channel.clone();
        std::thread::spawn(move || channel.request(Request::Spawned))
    };
    assert_eq!(channel.next(), Some(Request::Spawned));
    channel.reply(Reply::Views(0x1234));
    assert_eq!(control.join().unwrap(), Some(Reply::Views(0x1234)));
    channel.close();
}
