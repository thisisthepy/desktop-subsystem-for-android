//! The two things that a kernel's process finds out of this computer with a partition of its own, asked at the
//! same moment as a start asks them: how a compartment's counter goes with the host's, and whether a
//! compartment follows its process's memory. The host has memory for one partition in a process at a time, so
//! the one that came second failed: programs then had no clock without a call, or no way into the kernel.
//!
//! Needs a computer whose hypervisor can be used; without one there is nothing to check here and it says so
//! and passes.
#![cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]

use dsx_syscall::counter::{of_this_host, Unsure};
use dsx_syscall::Compartment;
use std::process::Command;
use std::sync::Barrier;

const TEST: &str = "x_fr33_a_start_asks_two_things_of_the_host_at_once_and_has_both_answers";
/// Set for a run of this test that asks: each finds both out once.
const ASKS: &str = "DSX_TEST_ASKS_AT_ONCE";
const TIMES: usize = 20;

#[test]
fn x_fr33_a_start_asks_two_things_of_the_host_at_once_and_has_both_answers() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    if std::env::var_os(ASKS).is_none() {
        let program = std::env::current_exe().unwrap();
        for time in 0..TIMES {
            let asked = Command::new(&program)
                .args(["--exact", TEST, "--nocapture"])
                .env(ASKS, "1")
                .status()
                .unwrap();
            assert!(asked.success(), "time {time}: {asked}");
        }
        return;
    }
    let both = Barrier::new(2);
    let (follows, counter) = std::thread::scope(|scope| {
        let follows = scope.spawn(|| {
            both.wait();
            dsx_process::follows::compartments_follow()
        });
        both.wait();
        let counter = of_this_host();
        (follows.join().unwrap(), counter)
    });
    assert_eq!(follows, Ok(()));
    // A computer may have no counter that can be told, or a busy one. No call of the host's may fail.
    if let Err(Unsure::Failed(why)) = counter {
        panic!("the counter was not found out: {why}");
    }
}
