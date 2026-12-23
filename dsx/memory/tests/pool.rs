//! Who gets to hold a pool, and what the host keeps for it.
#![cfg(windows)]

use dsx_memory::{Access, AddressSpace, Attach, Change, Memory, Pool, PAGE, VIEW};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
use windows_sys::Win32::System::ProcessStatus::{
    QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// How many of the `pages` pages from `at` hold host memory in this process now.
fn held(pool: &Pool, at: u64, pages: u64) -> usize {
    let mut asked: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = (0..pages)
        .map(|page| {
            // SAFETY: the structure is plain data, and zero is a valid value of it.
            let mut one: PSAPI_WORKING_SET_EX_INFORMATION = unsafe { std::mem::zeroed() };
            one.VirtualAddress = pool.address(at + page * PAGE).cast();
            one
        })
        .collect();
    // SAFETY: the buffer is `asked`, of the length given, and the process is this one.
    let read = unsafe {
        QueryWorkingSetEx(
            GetCurrentProcess(),
            asked.as_mut_ptr().cast(),
            std::mem::size_of_val(asked.as_slice()) as u32,
        )
    };
    assert_ne!(read, 0);
    asked
        .iter()
        // SAFETY: the call filled the attributes; bit 0 says the page is in the working set.
        .filter(|one| unsafe { one.VirtualAttributes.Flags } & 1 != 0)
        .count()
}

/// The host counts what is committed against all it can ever give, so a pool takes only what is
/// used, and gives back what there is of a range that is there only in part.
#[test]
fn nfr1_a_pool_commits_only_what_is_used() {
    const PART: u64 = 64 << 10;
    let pool = Pool::create(64 << 30).unwrap();
    assert_eq!(pool.committed(), 0);
    pool.commit(5 * PART + 10, 1).unwrap();
    pool.commit(5 * PART, PART).unwrap();
    assert_eq!(pool.committed(), PART);

    let place = |at: u64| pool.address(at) as u64;
    assert!(pool.touched(place(8 * PART + 9)));
    assert!(pool.touched(place(8 * PART + 9)), "it is there already");
    assert!(pool.touched(place(pool.len() - 1)));
    assert!(!pool.touched(place(0) - 1), "not the pool's");
    assert!(!pool.touched(place(0) + pool.len()), "not the pool's");
    pool.shut(8 * PART, PAGE, true).unwrap();
    assert!(!pool.touched(place(8 * PART)), "refused, but there");
    pool.shut(8 * PART, PAGE, false).unwrap();
    assert_eq!(pool.committed(), 3 * PART);

    pool.write(5 * PART, &[7; PART as usize]).unwrap();
    pool.write(8 * PART, &[8; PART as usize]).unwrap();
    pool.discard(0, 8 * PART + PAGE).unwrap();
    assert_eq!(
        pool.committed(),
        2 * PART,
        "a part that is free as a whole is committed no more"
    );
    let mut there = [1; PART as usize];
    pool.read(8 * PART, &mut there).unwrap();
    assert_eq!((there[0], there[PAGE as usize]), (0, 8));
    pool.commit(5 * PART, PART).unwrap();
    pool.read(5 * PART, &mut there).unwrap();
    assert!(
        there.iter().all(|&byte| byte == 0),
        "made again, with nothing of before"
    );
}

/// A piece of the pool that the kernel frees as a whole goes, and with it what the host set
/// aside for it. Each is its own, so freeing one costs the same however many there are.
#[test]
fn nfr1_a_piece_that_is_free_as_a_whole_goes_back_with_its_commit() {
    let pool = Pool::create(64 * VIEW).unwrap();
    pool.commit(0, 64 * VIEW).unwrap();
    assert_eq!(pool.committed(), 64 * VIEW);
    let (_, first) = pool.piece(3 * VIEW).expect("committed");
    let gone = pool.give_back(2 * VIEW + PAGE, 3 * VIEW).unwrap();
    assert_eq!(gone.len(), 2, "only the pieces covered whole go: {gone:?}");
    assert_eq!(gone[0], (3 * VIEW, first));
    assert_eq!(gone[1].0, 4 * VIEW);
    assert!(pool.piece(3 * VIEW).is_none() && pool.piece(4 * VIEW).is_none());
    assert_eq!(pool.committed(), 62 * VIEW);
    assert!(!pool.parts().is_null());
    pool.commit(3 * VIEW, PAGE).unwrap();
    let (_, again) = pool.piece(3 * VIEW).expect("made again");
    assert_ne!(
        again, first,
        "a piece made again is told apart from the one before"
    );
    assert_eq!(pool.committed(), 63 * VIEW);
}

/// A process that opened the pool maps the pieces it is given and nothing else of it.
#[test]
fn fr48_a_process_maps_only_the_pieces_of_the_pool_it_is_given() {
    let pool = Pool::create(16 * VIEW).unwrap();
    pool.commit(0, 16 * VIEW).unwrap();
    pool.write(5 * VIEW + 8, b"given").unwrap();
    let there = Pool::open(pool.len()).unwrap();
    assert_eq!(mapped(&there, 16), 0, "nothing at first");
    give(&pool, &there, 5 * VIEW);
    assert_eq!(mapped(&there, 16), 1);
    let mut read = [0; 5];
    there.read(5 * VIEW + 8, &mut read).unwrap();
    assert_eq!(&read, b"given");
    there.take(5 * VIEW).unwrap();
    assert_eq!(mapped(&there, 16), 0, "taken back");
    assert!(
        there.commit(0, PAGE).is_err(),
        "only the maker makes pieces"
    );
}

/// How many of the first `pieces` pieces of `pool` this process has a view of.
fn mapped(pool: &Pool, pieces: u64) -> usize {
    use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_MAPPED};
    (0..pieces)
        .filter(|&piece| {
            // SAFETY: zeros are a value of the type, and the call fills it.
            let mut about: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the address is only asked about.
            let told = unsafe {
                VirtualQuery(
                    pool.address(piece * VIEW).cast(),
                    &mut about,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            told != 0 && about.Type == MEM_MAPPED
        })
        .count()
}

/// What a discard costs does not depend on how large the pool is. Were it to, each of these
/// would take some 10 ms, and all of them more than half a second.
#[test]
fn nfr1_giving_pages_back_costs_the_same_in_a_large_pool() {
    const CHUNK: u64 = 64 << 10;
    let pool = Pool::create(1 << 30).unwrap();
    pool.commit(0, pool.len()).unwrap();
    let chunks: Vec<u64> = (0..64).map(|chunk| chunk * (16 << 20)).collect();
    for &at in &chunks {
        pool.write(at, &[7; CHUNK as usize]).unwrap();
        pool.write(at + CHUNK, &[8]).unwrap();
    }
    let began = std::time::Instant::now();
    for &at in &chunks {
        pool.discard(at, CHUNK).unwrap();
    }
    let took = began.elapsed();
    assert!(took < std::time::Duration::from_millis(200), "{took:?}");
    for &at in &chunks {
        // The piece went as a whole; the kernel's touch would make it again.
        pool.commit(at, CHUNK).unwrap();
        let mut there = [1; CHUNK as usize + 1];
        pool.read(at, &mut there).unwrap();
        assert!(there[..CHUNK as usize].iter().all(|&byte| byte == 0));
        assert_eq!(there[CHUNK as usize], 8, "the page behind is as it was");
        // Reading, writing and no more.
        pool.write(at + CHUNK, &[9]).unwrap();
    }
    // The pool's last pages have none behind them.
    pool.discard(pool.len() - CHUNK, CHUNK).unwrap();
}

#[test]
fn nfr1_the_memory_of_discarded_pages_goes_back_to_the_host() {
    const PAGES: u64 = 256;
    let pool = Pool::create(2 * PAGES * PAGE).unwrap();
    pool.commit(0, PAGES * PAGE).unwrap();
    for page in 0..PAGES {
        pool.write(page * PAGE, &[7]).unwrap();
    }
    assert_eq!(held(&pool, 0, PAGES), PAGES as usize);

    // The kernel frees all but the first eight pages.
    pool.discard(8 * PAGE, (PAGES - 8) * PAGE).unwrap();
    assert_eq!(
        held(&pool, 8 * PAGE, PAGES - 8),
        0,
        "no freed page holds host memory"
    );
    assert_eq!(held(&pool, 0, 8), 8, "the pages in use are not touched");
    let mut byte = [0];
    pool.read(0, &mut byte).unwrap();
    assert_eq!(byte, [7]);
}

/// A compartment that has this process touch what is attached, as a hypervisor does.
struct Touches;

impl Attach for Touches {
    type Error = std::io::Error;

    unsafe fn attach(
        &self,
        _guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        _access: Access,
    ) -> std::io::Result<()> {
        for page in (0..len).step_by(PAGE as usize) {
            // SAFETY: the caller attaches `len` bytes of committed memory.
            unsafe { memory.base.add((at + page) as usize).read_volatile() };
        }
        Ok(())
    }

    fn detach(&self, _guest: u64, _len: u64) -> std::io::Result<()> {
        Ok(())
    }

    fn settle(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn release(&self, _memory: Memory) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn nfr1_an_address_space_lets_go_of_the_pages_it_no_longer_has() {
    const GUEST: u64 = 0x40_0000;
    let pool = Arc::new(Pool::create(64 * PAGE).unwrap());
    pool.commit(0, 64 * PAGE).unwrap();
    for page in 0..32 {
        pool.write(page * PAGE, &[page as u8 + 1]).unwrap();
    }
    let mut space = AddressSpace::new(Arc::clone(&pool));
    let map = |at: u64, pages: u64| Change::Map {
        guest: GUEST,
        pages,
        at: at * PAGE,
        access: Access::READ_WRITE,
    };
    let unmap = |from: u64, pages: u64| Change::Unmap {
        guest: GUEST + from * PAGE,
        pages,
    };
    space.apply(&Touches, [map(0, 16), unmap(4, 12)]).unwrap();
    assert_eq!(held(&pool, 0, 4), 4, "what is attached stays");
    assert_eq!(held(&pool, 4 * PAGE, 12), 0, "what was unmapped does not");
    space.apply(&Touches, [map(16, 4)]).unwrap();
    assert_eq!(held(&pool, 0, 4), 0, "nor what another page replaced");
    space.clear(&Touches).unwrap();
    assert_eq!(
        held(&pool, 16 * PAGE, 4),
        0,
        "nor anything of a space that ended"
    );
    // They are the kernel's to give back or to use again, so nothing in them changed.
    for page in 0..32 {
        let mut byte = [0];
        pool.read(page * PAGE, &mut byte).unwrap();
        assert_eq!(byte, [page as u8 + 1]);
    }
}

#[test]
fn nfr1_a_discarded_page_reads_zero_and_is_used_again_without_a_new_commit() {
    let pool = Pool::create(4 * PAGE).unwrap();
    pool.commit(0, 2 * PAGE).unwrap();
    pool.write(PAGE, &[1, 2, 3]).unwrap();
    pool.discard(PAGE, PAGE).unwrap();
    let mut bytes = [9; 3];
    pool.read(PAGE, &mut bytes).unwrap();
    assert_eq!(
        bytes,
        [0, 0, 0],
        "the next owner of the page sees none of the last one's data"
    );
    pool.write(PAGE, &[4]).unwrap();
    pool.read(PAGE, &mut bytes[..1]).unwrap();
    assert_eq!(bytes[0], 4);
}

#[test]
fn nfr1_pages_are_given_back_whole_and_only_inside_the_pool() {
    let pool = Pool::create(4 * PAGE).unwrap();
    pool.commit(0, 4 * PAGE).unwrap();
    assert!(pool.discard(1, PAGE).is_err());
    assert!(pool.discard(0, PAGE + 1).is_err());
    assert!(pool.discard(3 * PAGE, 2 * PAGE).is_err());
    pool.discard(0, 0).unwrap();
}

/// Gives `there` the piece of `pool` at `at`, as a guest process is given one.
fn give(pool: &Pool, there: &Pool, at: u64) {
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
    let (handle, _) = pool.piece(at).expect("committed");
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

/// Another view of `pool`, as a guest process has it, given every piece that is committed.
fn opened(pool: &Pool) -> Pool {
    let there = Pool::open(pool.len()).unwrap();
    for at in (0..pool.len()).step_by(VIEW as usize) {
        if pool.piece(at).is_some() {
            give(pool, &there, at);
        }
    }
    there
}

#[test]
fn fr48_a_process_that_opened_a_pool_runs_no_code_in_it() {
    let pool = Pool::create(16 * PAGE).unwrap();
    pool.commit(0, PAGE).unwrap();
    let opened = opened(&pool);
    pool.write(0, &[5]).unwrap();
    let mut read = [0u8; 1];
    opened.read(0, &mut read).unwrap();
    assert_eq!(read, [5]);
    assert_eq!(
        opened.allow_code(0, PAGE).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

#[test]
fn fr52_a_process_the_owner_starts_does_not_inherit_the_pool() {
    let pool = Pool::create(4 * PAGE).unwrap();
    pool.commit(0, PAGE).unwrap();
    let (handle, _) = pool.piece(0).expect("committed");
    let mut flags = 0;
    // SAFETY: the handle is the pool's own and open; the call writes its flags.
    let read = unsafe { GetHandleInformation(handle as HANDLE, &mut flags) };
    assert_ne!(read, 0);
    assert_eq!(
        flags & HANDLE_FLAG_INHERIT,
        0,
        "a process is given the pool, it does not come with being started"
    );
}

/// What the host set aside for a piece goes back once the kernel gave the piece back and the last
/// process that was given it took it back: nothing holds a piece nobody maps. A section's commit
/// is the system's, not a process's, so the test asks the section itself who holds it: a handle
/// kept to watch it is the only one left, and no view of it is mapped, so closing that handle
/// ends the section and its commit.
#[test]
fn nfr1_a_pieces_commit_goes_back_when_the_last_process_lets_go_of_it() {
    const PIECES: u64 = 4;
    let pool = Pool::create(PIECES * VIEW).unwrap();
    pool.commit(0, PIECES * VIEW).unwrap();
    let there = opened(&pool);
    let watched: Vec<HANDLE> = (0..PIECES)
        .map(|piece| duplicate(pool.piece(piece * VIEW).expect("committed").0 as HANDLE))
        .collect();
    for &one in &watched {
        assert_eq!(
            handles(one),
            3,
            "the maker's, the process's and the watcher's"
        );
    }
    assert_eq!(mapped(&there, PIECES), PIECES as usize);
    let gone = pool.give_back(0, PIECES * VIEW).unwrap();
    assert_eq!(gone.len(), PIECES as usize);
    assert_eq!(pool.committed(), 0);
    assert_eq!(mapped(&pool, PIECES), 0, "the maker has no view left");
    for &one in &watched {
        assert_eq!(
            handles(one),
            2,
            "the process that was given it still holds it"
        );
    }
    let mut read = [1; 1];
    there.read(VIEW, &mut read).unwrap();
    assert_eq!(read, [0]);
    for (at, _) in gone {
        there.take(at).unwrap();
    }
    assert_eq!(mapped(&there, PIECES), 0);
    for one in watched {
        assert_eq!(handles(one), 1, "nobody but the watcher holds the piece");
        // SAFETY: the handle was made above for this test alone.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(one) };
    }
}

/// A second handle of this process to the object of `handle`.
fn duplicate(handle: HANDLE) -> HANDLE {
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
    let mut own: HANDLE = std::ptr::null_mut();
    // SAFETY: a second handle of this process to the same object.
    let done = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle,
            GetCurrentProcess(),
            &mut own,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    assert_ne!(done, 0);
    own
}

/// How many handles, of any process, the object of `handle` has.
fn handles(handle: HANDLE) -> u32 {
    use windows_sys::Wdk::Foundation::{NtQueryObject, ObjectBasicInformation};
    use windows_sys::Win32::System::WindowsProgramming::PUBLIC_OBJECT_BASIC_INFORMATION;
    let mut about = PUBLIC_OBJECT_BASIC_INFORMATION::default();
    // SAFETY: the structure is the size given, and the handle is this process's.
    let status = unsafe {
        NtQueryObject(
            handle,
            ObjectBasicInformation,
            (&raw mut about).cast(),
            size_of::<PUBLIC_OBJECT_BASIC_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(status, 0);
    about.HandleCount
}

/// A piece kept without a view takes part in the free range around it, so taking a neighbour
/// back, or showing the piece again, finds the addresses as the host has them.
#[test]
fn fr48_a_hidden_piece_lets_its_neighbours_come_and_go() {
    let pool = Pool::create(8 * VIEW).unwrap();
    pool.commit(0, 8 * VIEW).unwrap();
    pool.write(3 * VIEW, b"three").unwrap();
    let there = Pool::open(pool.len()).unwrap();
    give(&pool, &there, VIEW);
    give(&pool, &there, 3 * VIEW);
    there.hide(3 * VIEW).unwrap();
    assert_eq!(mapped(&there, 8), 1);
    there.take(VIEW).unwrap();
    assert_eq!(mapped(&there, 8), 0);
    give(&pool, &there, 2 * VIEW);
    let mut read = [0; 5];
    there.read(3 * VIEW, &mut read).unwrap();
    assert_eq!(&read, b"three", "shown again beside a new neighbour");
    there.hide(2 * VIEW).unwrap();
    there.hide(3 * VIEW).unwrap();
    there.take(3 * VIEW).unwrap();
    there.take(2 * VIEW).unwrap();
    assert_eq!(mapped(&there, 8), 0);
}

/// Each process that maps the pool says where it shows which piece, so the host counts a piece
/// the kernel's process and a guest process both have once.
#[test]
fn nfr1_the_pool_says_where_it_shows_each_of_its_pieces() {
    use dsx_memory::views::Key;
    let pool = Pool::create(4 * VIEW).unwrap();
    pool.commit(VIEW, 2 * VIEW).unwrap();
    let views = pool.views();
    for at in [VIEW, 2 * VIEW] {
        let address = pool.address(at) as u64;
        let view = views
            .iter()
            .find(|view| (view.address..view.address + view.length).contains(&address))
            .expect("a committed piece is shown");
        assert_eq!(
            view.key.after(address - view.address),
            Key::Kernel(at),
            "the piece's own place"
        );
    }
}
