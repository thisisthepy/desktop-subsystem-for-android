//! The queue that carries the kernel's changes of an address space to its process.
#![cfg(windows)]

use dsx_memory::{Access, Change, Changes, Pool, PAGE};
use std::sync::Arc;

fn change(number: u64) -> Change {
    if number % 3 == 0 {
        Change::Unmap {
            guest: number * PAGE,
            pages: number + 1,
        }
    } else if number % 5 == 0 {
        Change::MapFile {
            guest: number * PAGE,
            pages: number + 1,
            file: 0xF000_0000 | number as u32,
            at: number << 33,
            access: Access::READ,
        }
    } else if number % 7 == 0 {
        Change::MapOwn {
            guest: number * PAGE,
            pages: number + 1,
            at: number << 33,
            own: (number % 64) * PAGE,
            access: Access::READ_WRITE,
        }
    } else if number % 11 == 0 {
        Change::Bring {
            guest: number * PAGE,
            pages: number + 1,
            at: number << 33,
            own: (number % 64 + 1) * PAGE,
        }
    } else if number % 17 == 0 {
        Change::Home {
            guest: number * PAGE,
            pages: number + 1,
            at: number << 33,
            own: (number % 64 + 1) * PAGE,
        }
    } else if number % 13 == 0 {
        Change::Drop {
            pages: number + 1,
            at: number << 33,
            own: (number % 64 + 1) * PAGE,
        }
    } else {
        Change::Map {
            guest: number * PAGE,
            pages: number + 1,
            at: (number % 8) * PAGE,
            access: [Access::READ, Access::READ_WRITE, Access::READ_EXECUTE][number as usize % 3],
        }
    }
}

#[test]
fn fr48_changes_arrive_in_order_and_once_through_another_view_of_the_pool() {
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(4 * PAGE, PAGE).unwrap();
    let other = Arc::new(opened(&pool));
    let kernel = Changes::new(pool, 4 * PAGE, 1);
    let process = Changes::new(other, 4 * PAGE, 1);

    assert!(process.take().is_empty());
    // More rounds than the queue is long, so the records wrap.
    let mut next = 0;
    for round in 0..40 {
        let count = round % 7 + 1;
        for number in next..next + count {
            assert!(kernel.push(change(number)));
        }
        let expected: Vec<Change> = (next..next + count).map(change).collect();
        assert_eq!(process.take(), expected);
        assert!(process.take().is_empty());
        next += count;
    }
    assert!(next > kernel.capacity());
}

#[test]
fn fr48_a_full_queue_takes_no_more_until_the_process_applies_it() {
    let pool = Arc::new(Pool::create(4 * PAGE).unwrap());
    pool.commit(0, PAGE).unwrap();
    let queue = Changes::new(pool, 0, 1);
    for number in 0..queue.capacity() {
        assert!(queue.push(change(number)));
    }
    assert!(!queue.push(change(999)));
    assert_eq!(queue.take().len() as u64, queue.capacity());
    assert!(queue.push(change(999)));
    assert_eq!(queue.take(), [change(999)]);
}

/// The kernel's side reaches the memory a change gives back only once the process has applied
/// the change, not when it has read it.
#[test]
fn fr44_changes_count_as_applied_once_the_process_is_done_with_them() {
    let pool = Arc::new(Pool::create(4 * PAGE).unwrap());
    pool.commit(0, PAGE).unwrap();
    let queue = Changes::new(pool, 0, 1);
    for number in 0..3 {
        assert!(queue.push(change(number)));
    }
    assert_eq!((queue.written(), queue.applied()), (3, 0));
    let applied = queue.apply(|taken| {
        assert_eq!(taken.len(), 3);
        // Read, and not applied yet.
        queue.applied()
    });
    assert_eq!(applied, 0);
    assert_eq!(queue.applied(), 3);
    assert_eq!(queue.apply(|taken| taken.len()), 0);
}

/// Another view of `pool` in this process, as a guest process has it: given each piece of it
/// that is committed now, through a handle of its own.
fn opened(pool: &dsx_memory::Pool) -> dsx_memory::Pool {
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let there = dsx_memory::Pool::open(pool.len()).unwrap();
    for at in (0..pool.len()).step_by(dsx_memory::VIEW as usize) {
        let Some((handle, _)) = pool.piece(at) else {
            continue;
        };
        let mut own: HANDLE = std::ptr::null_mut();
        // SAFETY: a second handle of this process to the same piece.
        let done = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle as HANDLE,
                GetCurrentProcess(),
                &mut own,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        assert_ne!(done, 0);
        // SAFETY: the handle was made above for this view alone.
        unsafe { there.give(at, own as usize) }.unwrap();
    }
    there
}
