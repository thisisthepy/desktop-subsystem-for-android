//! A guest process on Linux applies the kernel's changes from its trap's signal handler, which
//! may have stopped the process anywhere, the program's allocator included. So the way from the
//! queue to the process's memory map takes nothing from the allocator: this program counts what
//! the test's thread asks of it while it goes that way.
#![cfg(target_os = "linux")]

use dsx_memory::{Access, AddressSpace, Change, Changes, Pool, PoolFile, Room, PAGE};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;

const POOL: u64 = 64 * PAGE;
const GUEST: u64 = 64 * PAGE;
/// Where the queue of changes is in the pool, past every page the changes name.
const QUEUE_AT: u64 = 40 * PAGE;
const QUEUE_PAGES: u64 = 4;

thread_local! {
    /// Whether this thread's requests to the allocator are counted now.
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    /// How many this thread made while they were counted.
    static COUNTED: Cell<usize> = const { Cell::new(0) };
}

/// The host's allocator, counting what the thread that asked for it to count asks of it.
struct Counting;

impl Counting {
    fn count() {
        if COUNTING.with(Cell::get) {
            COUNTED.with(|counted| counted.set(counted.get() + 1));
        }
    }
}

// SAFETY: every request goes on to the host's allocator as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::count();
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::count();
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        Self::count();
        // SAFETY: as above.
        unsafe { System.realloc(at, layout, new_size) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        Self::count();
        // SAFETY: as above.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// What `run` returns, and how many requests this thread made of the allocator meanwhile.
fn counted<R>(run: impl FnOnce() -> R) -> (R, usize) {
    COUNTED.with(|counted| counted.set(0));
    COUNTING.with(|counting| counting.set(true));
    let result = run();
    COUNTING.with(|counting| counting.set(false));
    (result, COUNTED.with(Cell::get))
}

/// Addresses of this process that take no memory, for the test alone.
fn reserve(len: u64) -> u64 {
    // SAFETY: a new mapping anywhere the host chooses; nothing of this process is touched.
    let at = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    assert_ne!(at, libc::MAP_FAILED);
    at as u64
}

/// A file of one page that no file system names, as the kernel's process gives one.
fn file() -> OwnedFd {
    // SAFETY: plain values and a name that lives for the call.
    let fd = unsafe { libc::memfd_create(c"page".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    // SAFETY: made just now, and the test's.
    let file = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: plain values.
    assert_eq!(unsafe { libc::ftruncate(fd, PAGE as libc::off_t) }, 0);
    file
}

fn map(guest: u64, pages: u64, at: u64, access: Access) -> Change {
    Change::Map {
        guest,
        pages,
        at,
        access,
    }
}

fn own(guest: u64, pages: u64, at: u64) -> Change {
    Change::MapOwn {
        guest,
        pages,
        at,
        own: at,
        access: Access::READ_WRITE,
    }
}

#[test]
fn fr49_the_trap_applies_the_queue_with_nothing_from_the_allocator() {
    let pool = Arc::new(Pool::create(POOL).unwrap());
    // SAFETY: a plain call; the copy is the guest's own descriptor of the pool's file.
    let copy = unsafe { libc::dup(pool.handle() as libc::c_int) };
    assert!(copy >= 0);
    // SAFETY: the descriptor was made above and nothing else uses it.
    let pool_file = Arc::new(unsafe { PoolFile::open(copy as usize, POOL) });
    let room = Room::new(reserve(Room::len_for(POOL)), POOL);
    let at = reserve(GUEST);
    // SAFETY: the room and the guest's addresses were set aside above for this alone.
    let mut space = unsafe { AddressSpace::new(pool_file.clone(), room) }.unwrap();
    let kernel = Changes::new(pool.clone(), QUEUE_AT, QUEUE_PAGES);
    let place = reserve(QUEUE_PAGES * PAGE);
    // SAFETY: the place was set aside above for this alone.
    let queue = unsafe { Changes::map(&pool_file, QUEUE_AT, QUEUE_PAGES, place) }.unwrap();

    // The kernel's process gives a file as the trap takes it, before the changes that name it.
    let given = file();
    let (given, requests) = counted(|| space.give_file(0, given));
    given.unwrap();
    assert_eq!(requests, 0, "giving a file asked the allocator");

    // Every kind of change, and every way a page of the process's own goes.
    let sent = [
        map(at, 4, 0, Access::READ_WRITE),
        // The same pages with another access.
        map(at, 4, 0, Access::READ),
        own(at + 8 * PAGE, 4, 8 * PAGE),
        // Two of them are parked, then mapped at another address.
        Change::Unmap {
            guest: at + 8 * PAGE,
            pages: 2,
        },
        own(at + 16 * PAGE, 2, 8 * PAGE),
        // One more is mapped at a second address, and moves into the pool.
        own(at + 24 * PAGE, 1, 10 * PAGE),
        Change::MapFile {
            guest: at + 30 * PAGE,
            pages: 1,
            file: 0,
            at: 0,
            access: Access::READ,
        },
        Change::Bring {
            guest: at + 16 * PAGE,
            pages: 2,
            at: 8 * PAGE,
            own: 8 * PAGE,
        },
        Change::Home {
            guest: at,
            pages: 4,
            at: 0,
            own: 0,
        },
        Change::Drop {
            pages: 4,
            at: 0,
            own: 0,
        },
        // Something mapped over a page of its own sends that page onto the shelf.
        map(at + 11 * PAGE, 1, 20 * PAGE, Access::READ_WRITE),
        Change::Unmap {
            guest: at,
            pages: 32,
        },
    ];
    for change in sent {
        assert!(kernel.push(change));
    }
    let (applied, requests) = counted(|| queue.apply(|taken| space.apply(taken)));
    applied.unwrap();
    assert_eq!(requests, 0, "applying the queue asked the allocator");
    assert_eq!(kernel.applied(), sent.len() as u64);

    // What the trap does when the guest runs another program, and when the kernel's process
    // takes a file back.
    let (cleared, requests) = counted(|| {
        space.take_file(0);
        space.clear()
    });
    cleared.unwrap();
    assert_eq!(requests, 0, "letting go of everything asked the allocator");
    assert_eq!(space.pages(), 0);
}
