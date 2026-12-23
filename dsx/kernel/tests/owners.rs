//! Where the bytes of the kernel's pages are, as the kernel and its host both read it.
#![cfg(any(windows, target_os = "linux", target_os = "macos"))]

use dsx_kernel::owners::{Owner, Owners};
use dsx_memory::PAGE;

#[test]
fn fr44_a_page_is_the_kernels_until_a_process_has_it_and_again_after() {
    let owners = Owners::new(2000 * PAGE);
    let one = Owner::Space {
        space: 7,
        guest: 0x40_0000,
    };
    assert_eq!(owners.of(0), Owner::Kernel);
    owners.set(3 * PAGE, Owner::New);
    owners.set(1999 * PAGE, one);
    owners.set(600 * PAGE, one);
    owners.set(601 * PAGE, Owner::Space { space: 8, guest: 0 });
    assert_eq!(owners.of(3 * PAGE), Owner::New);
    assert_eq!(owners.of(1999 * PAGE), one);
    assert_eq!(owners.held_by(7), [600 * PAGE, 1999 * PAGE]);
    owners.set(600 * PAGE, Owner::Kernel);
    assert_eq!(owners.of(600 * PAGE), Owner::Kernel);
    assert_eq!(owners.held_by(7), [1999 * PAGE]);
}

#[test]
fn fr44_the_kernel_reads_and_writes_the_same_entries() {
    let owners = Owners::new(8 * PAGE);
    let entry = (owners.address() + 5 * 16) as *mut u64;
    // SAFETY: the entry of the sixth page, two words, while `owners` lives.
    unsafe { entry.write_volatile(u64::MAX) };
    assert_eq!(owners.of(5 * PAGE), Owner::New);
    let held = Owner::Space {
        space: 9,
        guest: 0x7000,
    };
    owners.set(5 * PAGE, held);
    // SAFETY: as above.
    assert_eq!(
        unsafe { [entry.read_volatile(), entry.add(1).read_volatile()] },
        [9, 0x7000]
    );
}
