//! Where a pool for a kernel begins, which the kernel's pages depend on, and what that costs.
#![cfg(any(windows, target_os = "linux", target_os = "macos"))]

use dsx_memory::{Pool, VIEW};

const BLOCK: u64 = 32 << 20;

/// The kernel finds a page's place in its block by the page's address, so in a pool that began
/// anywhere else it would write one page's bytes to the disk in another's place. All the pools
/// are there at once, so the host has to choose another place for each.
#[test]
fn fr51_a_kernels_pool_begins_at_a_multiple_of_its_largest_block() {
    let pools: Vec<Pool> = (1..=16)
        // Lengths that are no whole block, so that the next free place is none either.
        .map(|n| Pool::for_kernel(n * VIEW, (n % 2) * 3 * VIEW, BLOCK).unwrap())
        .collect();
    for pool in &pools {
        let at = pool.address(0) as u64;
        assert_eq!(at % BLOCK, 0, "a pool begins at {at:#x}");
        // Its first and last bytes are its own to use.
        pool.commit(0, pool.len()).unwrap();
        pool.write(0, &[1]).unwrap();
        pool.write(pool.len() - 1, &[2]).unwrap();
    }
    assert!(Pool::for_kernel(VIEW, 0, 3 * VIEW).is_err());
}

/// Beginning there takes addresses only: the host has set nothing aside for any of a new pool.
#[test]
#[cfg(windows)]
fn nfr1_a_kernels_pool_commits_nothing_for_where_it_begins() {
    use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_RESERVE};

    let pool = Pool::for_kernel(16 << 30, 16 << 30, BLOCK).unwrap();
    assert_eq!(pool.committed(), 0);
    let mut at = 0;
    while at < pool.len() + pool.room() {
        // SAFETY: the structure is plain data, and zero is a valid value of it.
        let mut about: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the buffer is `about`, of the size given.
        let read = unsafe {
            VirtualQuery(
                pool.address(0).wrapping_add(at as usize).cast(),
                &mut about,
                std::mem::size_of_val(&about),
            )
        };
        assert_ne!(read, 0);
        assert_eq!(about.State, MEM_RESERVE, "at {at:#x}");
        at += about.RegionSize as u64;
    }
}
