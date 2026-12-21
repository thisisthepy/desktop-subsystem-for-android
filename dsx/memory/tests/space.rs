//! An address space turns the kernel's changes into what a compartment attaches, and a pool
//! is the same memory in every view.
#![cfg(windows)]

use dsx_memory::{Access, AddressSpace, Attach, Change, Memory, Pool, PAGE, VIEW};
use std::cell::RefCell;
use std::sync::Arc;

const AT: u64 = 0x40_0000;

/// A compartment that only writes down what it is asked to do.
#[derive(Default)]
struct Recorder {
    pool_base: usize,
    calls: RefCell<Vec<String>>,
    /// Where each memory that was released begins in the pool, and its length.
    released: RefCell<Vec<(u64, u64)>>,
}

impl Attach for Recorder {
    type Error = std::io::Error;

    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> std::io::Result<()> {
        let kind = match (access.write, access.execute) {
            (true, _) => "rw",
            (false, true) => "rx",
            (false, false) => "r",
        };
        self.calls.borrow_mut().push(format!(
            "attach {:#x}+{} pool {} {kind}",
            guest,
            len / PAGE,
            ((memory.base as usize - self.pool_base) as u64 + at) / PAGE
        ));
        Ok(())
    }

    fn detach(&self, guest: u64, len: u64) -> std::io::Result<()> {
        self.calls
            .borrow_mut()
            .push(format!("detach {:#x}+{}", guest, len / PAGE));
        Ok(())
    }

    fn settle(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn release(&self, memory: Memory) -> std::io::Result<()> {
        let at = (memory.base as usize).wrapping_sub(self.pool_base) as u64;
        self.released.borrow_mut().push((at, memory.len));
        Ok(())
    }
}

fn space() -> (AddressSpace, Recorder) {
    let pool = Arc::new(Pool::create(64 * PAGE).unwrap());
    let recorder = Recorder {
        pool_base: pool.address(0) as usize,
        ..Recorder::default()
    };
    (AddressSpace::new(pool), recorder)
}

fn map(guest: u64, pages: u64, at: u64, access: Access) -> Change {
    Change::Map {
        guest,
        pages,
        at: at * PAGE,
        access,
    }
}

/// A process is given the pieces of the pool that hold pages it has, and each is memory of its
/// own to the compartment: pages that run across two pieces are attached from each, and a piece
/// taken back is released and no part of the process any more.
#[test]
fn fr48_a_process_attaches_only_the_pieces_of_the_pool_it_was_given() {
    let pool = Pool::create(4 * VIEW).unwrap();
    pool.commit(0, 4 * VIEW).unwrap();
    pool.write(2 * VIEW - PAGE, b"one").unwrap();
    pool.write(2 * VIEW, b"two").unwrap();
    let there = Arc::new(Pool::open(pool.len()).unwrap());
    let compartment = Recorder {
        pool_base: there.address(0) as usize,
        ..Recorder::default()
    };
    let mut space = AddressSpace::new(there.clone());
    let give = |at: u64| Change::Give {
        at,
        handle: duplicate(pool.piece(at).unwrap().0) as u64,
    };
    let last = 2 * VIEW / PAGE - 1;
    space
        .apply(
            &compartment,
            [
                give(VIEW),
                give(2 * VIEW),
                map(AT, 2, last, Access::READ_WRITE),
            ],
        )
        .unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        [
            format!("attach 0x400000+1 pool {last} rw"),
            format!("attach 0x401000+1 pool {} rw", last + 1),
        ]
    );
    let mut read = [0; 3];
    there.read(2 * VIEW, &mut read).unwrap();
    assert_eq!(&read, b"two");
    assert_eq!(pieces(&there), [VIEW, 2 * VIEW], "no other piece is mapped");

    space
        .apply(
            &compartment,
            [
                Change::Unmap {
                    guest: AT,
                    pages: 2,
                },
                Change::Take { at: VIEW },
            ],
        )
        .unwrap();
    assert_eq!(
        *compartment.released.borrow(),
        [(VIEW, VIEW), (2 * VIEW, VIEW), (VIEW, VIEW)],
        "each piece goes from the compartment with its last page, and one taken back again"
    );
    assert_eq!(
        pieces(&there),
        [] as [u64; 0],
        "no view of a piece none of whose pages is attached"
    );

    // A page of the piece the process kept is attached again, and its view is back.
    space
        .apply(&compartment, [map(AT, 1, last + 1, Access::READ)])
        .unwrap();
    assert_eq!(pieces(&there), [2 * VIEW]);
    there.read(2 * VIEW, &mut read).unwrap();
    assert_eq!(&read, b"two");
}

/// A second handle of this process to what `handle` names.
fn duplicate(handle: usize) -> usize {
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut own: HANDLE = std::ptr::null_mut();
    // SAFETY: a second handle of this process to the same thing.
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
    own as usize
}

/// Where the pieces of `pool` are that this process has a view of.
fn pieces(pool: &Pool) -> Vec<u64> {
    use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_MAPPED};
    (0..pool.len())
        .step_by(VIEW as usize)
        .filter(|&at| {
            // SAFETY: zeros are a value of the type, and the call fills it.
            let mut about: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the address is only asked about.
            let told = unsafe {
                VirtualQuery(
                    pool.address(at).cast(),
                    &mut about,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            told != 0 && about.Type == MEM_MAPPED
        })
        .collect()
}

#[test]
fn fr48_a_mapping_attaches_the_pool_pages_at_the_guest_address_in_one_call() {
    let (mut space, compartment) = space();
    space
        .apply(&compartment, [map(AT, 8, 3, Access::READ_WRITE)])
        .unwrap();
    assert_eq!(*compartment.calls.borrow(), ["attach 0x400000+8 pool 3 rw"]);
    assert_eq!(space.pages(), 8);
    assert_eq!(
        space.lookup(AT + 5 * PAGE + 17),
        Some((8 * PAGE, Access::READ_WRITE))
    );
    assert_eq!(space.lookup(AT + 8 * PAGE), None);
    assert_eq!(space.lookup(AT - 1), None);
}

#[test]
fn fr48_a_private_copy_of_one_shared_page_leaves_its_neighbours_shared() {
    let (mut space, compartment) = space();
    // After a fork: eight pages shared with the other process, read-only.
    space
        .apply(&compartment, [map(AT, 8, 0, Access::READ)])
        .unwrap();
    compartment.calls.borrow_mut().clear();
    // A write to the third page: the kernel gives this process its own copy, pool page 20.
    space
        .apply(
            &compartment,
            [map(AT + 2 * PAGE, 1, 20, Access::READ_WRITE)],
        )
        .unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        ["attach 0x402000+1 pool 20 rw"],
        "the copy takes the shared page's place in one step, and the neighbours are not touched"
    );
    assert_eq!(space.lookup(AT + PAGE), Some((PAGE, Access::READ)));
    assert_eq!(
        space.lookup(AT + 2 * PAGE),
        Some((20 * PAGE, Access::READ_WRITE))
    );
    assert_eq!(space.lookup(AT + 3 * PAGE), Some((3 * PAGE, Access::READ)));
    assert_eq!(space.pages(), 8);
}

#[test]
fn fr48_pages_that_are_attached_as_the_kernel_wants_them_are_left_alone() {
    let (mut space, compartment) = space();
    space
        .apply(&compartment, [map(AT, 8, 0, Access::READ_WRITE)])
        .unwrap();
    compartment.calls.borrow_mut().clear();
    // The kernel tells of the same pages again, whole, in part, and with one page behind them.
    let again = [
        map(AT, 8, 0, Access::READ_WRITE),
        map(AT + 3 * PAGE, 2, 3, Access::READ_WRITE),
        map(AT + 6 * PAGE, 3, 6, Access::READ_WRITE),
    ];
    space.apply(&compartment, again).unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        ["attach 0x408000+1 pool 8 rw"],
        "only the page that was not there is attached"
    );
    assert_eq!(space.pages(), 9);
    compartment.calls.borrow_mut().clear();
    // Another page in the middle, then the whole range as it was: that page alone changes.
    space
        .apply(
            &compartment,
            [
                map(AT + 2 * PAGE, 1, 20, Access::READ_WRITE),
                map(AT, 8, 0, Access::READ_WRITE),
            ],
        )
        .unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        [
            "attach 0x402000+1 pool 20 rw",
            "attach 0x402000+1 pool 2 rw"
        ]
    );
    compartment.calls.borrow_mut().clear();
    // The same pages with another access are not as they were.
    space
        .apply(&compartment, [map(AT, 2, 0, Access::READ)])
        .unwrap();
    assert_eq!(*compartment.calls.borrow(), ["attach 0x400000+2 pool 0 r"]);
    assert_eq!(
        space.lookup(AT + 2 * PAGE),
        Some((2 * PAGE, Access::READ_WRITE))
    );
}

#[test]
fn fr48_a_cleared_address_space_has_nothing_attached_and_takes_new_pages() {
    let (mut space, compartment) = space();
    space
        .apply(
            &compartment,
            [
                map(AT, 2, 0, Access::READ),
                map(AT + 2 * PAGE, 1, 9, Access::READ_WRITE),
                map(AT + 8 * PAGE, 1, 10, Access::READ),
            ],
        )
        .unwrap();
    compartment.calls.borrow_mut().clear();
    space.clear(&compartment).unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        [
            "detach 0x400000+2",
            "detach 0x402000+1",
            "detach 0x408000+1"
        ]
    );
    assert_eq!(space.pages(), 0);
    compartment.calls.borrow_mut().clear();
    space
        .apply(&compartment, [map(AT, 1, 0, Access::READ)])
        .unwrap();
    assert_eq!(*compartment.calls.borrow(), ["attach 0x400000+1 pool 0 r"]);
    space.clear(&compartment).unwrap();
    space.clear(&compartment).unwrap();
}

#[test]
fn fr48_an_unmapping_detaches_only_what_is_attached_and_keeps_the_rest() {
    let (mut space, compartment) = space();
    space
        .apply(
            &compartment,
            [
                map(AT, 4, 0, Access::READ_WRITE),
                map(AT + 4 * PAGE, 4, 10, Access::READ_EXECUTE),
            ],
        )
        .unwrap();
    compartment.calls.borrow_mut().clear();
    space
        .apply(
            &compartment,
            [Change::Unmap {
                guest: AT + 3 * PAGE,
                pages: 2,
            }],
        )
        .unwrap();
    assert_eq!(
        *compartment.calls.borrow(),
        ["detach 0x403000+1", "detach 0x404000+1"]
    );
    assert_eq!(space.pages(), 6);
    assert_eq!(space.lookup(AT + 3 * PAGE), None);
    assert_eq!(space.lookup(AT + 4 * PAGE), None);
    assert_eq!(
        space.lookup(AT + 5 * PAGE),
        Some((11 * PAGE, Access::READ_EXECUTE))
    );
    // Nothing is attached there any more, so there is nothing to detach.
    compartment.calls.borrow_mut().clear();
    space
        .apply(
            &compartment,
            [Change::Unmap {
                guest: AT + 3 * PAGE,
                pages: 2,
            }],
        )
        .unwrap();
    assert!(compartment.calls.borrow().is_empty());
}

#[test]
fn fr48_a_pool_opened_from_its_handle_is_the_same_memory() {
    let pool = Pool::create(16 * PAGE).unwrap();
    pool.commit(2 * PAGE, PAGE).unwrap();
    pool.write(2 * PAGE + 5, b"shared").unwrap();
    let other = opened(&pool);
    let mut read = [0; 6];
    other.read(2 * PAGE + 5, &mut read).unwrap();
    assert_eq!(&read, b"shared");
    // A page the maker committed in a piece the other has is there in the other.
    pool.commit(9 * PAGE, PAGE).unwrap();
    other.write(9 * PAGE, b"later").unwrap();
    pool.copy(9 * PAGE, 2 * PAGE, 5).unwrap();
    pool.read(2 * PAGE, &mut read).unwrap();
    assert_eq!(&read, b"laters");
}

#[test]
fn fr48_a_pool_refuses_what_is_outside_it() {
    assert!(Pool::create(PAGE + 1).is_err());
    let pool = Pool::create(4 * PAGE).unwrap();
    assert!(pool.commit(3 * PAGE, 2 * PAGE).is_err());
    assert!(pool.write(4 * PAGE - 2, b"abc").is_err());
    assert!(pool.read(u64::MAX, &mut [0]).is_err());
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

/// A word of the process (a futex's) is reached where the process has it, in the piece of the
/// pool it was given, and only when it is aligned and attached for writing.
#[test]
fn fr48_a_word_of_the_process_is_reached_where_the_process_has_it() {
    let pool = Pool::create(4 * VIEW).unwrap();
    pool.commit(0, 4 * VIEW).unwrap();
    let there = Arc::new(Pool::open(pool.len()).unwrap());
    let compartment = Recorder {
        pool_base: there.address(0) as usize,
        ..Recorder::default()
    };
    let mut space = AddressSpace::new(there.clone());
    let given = Change::Give {
        at: VIEW,
        handle: duplicate(pool.piece(VIEW).unwrap().0) as u64,
    };
    space
        .apply(
            &compartment,
            [
                given,
                map(AT, 1, VIEW / PAGE, Access::READ_WRITE),
                map(AT + PAGE, 1, VIEW / PAGE + 1, Access::READ),
            ],
        )
        .unwrap();
    let word = space.word(AT + 8, true).expect("attached for writing");
    // SAFETY: the word is aligned and in a page of the pool this process has a view of.
    unsafe { word.write_volatile(0x5a6b_7c8d) };
    let mut read = [0; 4];
    pool.read(VIEW + 8, &mut read).unwrap();
    assert_eq!(u32::from_le_bytes(read), 0x5a6b_7c8d, "the same memory");
    assert!(space.word(AT + 2, true).is_none(), "not aligned");
    assert!(space.word(AT + PAGE, true).is_none(), "not to be written");
    // Read, the same page is there: what the process sees of a page it may only read.
    let seen = space.word(AT + PAGE, false).expect("attached for reading");
    // SAFETY: as above, in the next page of the view.
    let seen = unsafe { seen.read_volatile() };
    let mut read = [0; 4];
    pool.read(VIEW + PAGE, &mut read).unwrap();
    assert_eq!(seen, u32::from_le_bytes(read), "the same memory, read");
    assert!(space.word(AT + 2 * PAGE, false).is_none(), "not attached");
}
