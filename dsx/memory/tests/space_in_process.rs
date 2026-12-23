//! A guest process on Linux: the kernel's changes become this process's own memory map, at
//! addresses it set aside itself, from the pool's file, from its own private memory and from its
//! shelf.
#![cfg(target_os = "linux")]

use dsx_memory::{Access, AddressSpace, Change, Changes, Pool, PoolFile, Room, PAGE};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

const POOL: u64 = 64 * PAGE;
const GUEST: u64 = 64 * PAGE;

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

/// The kernel's pool, the guest process's address space over a descriptor of the pool's file,
/// and the guest's addresses.
struct Guest {
    pool: Arc<Pool>,
    file: Arc<PoolFile>,
    space: AddressSpace,
    at: u64,
}

fn guest() -> Guest {
    let pool = Arc::new(Pool::create(POOL).unwrap());
    // SAFETY: a plain call; the copy is the guest's own descriptor of the pool's file.
    let copy = unsafe { libc::dup(pool.handle() as libc::c_int) };
    assert!(copy >= 0);
    // SAFETY: the descriptor was made above and nothing else uses it.
    let file = Arc::new(unsafe { PoolFile::open(copy as usize, POOL) });
    let room = Room::new(reserve(Room::len_for(POOL)), POOL);
    let at = reserve(GUEST);
    // SAFETY: the room and the guest's addresses were set aside above for this alone.
    let space = unsafe { AddressSpace::new(file.clone(), room) }.unwrap();
    Guest {
        pool,
        file,
        space,
        at,
    }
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

/// The page at `address`, read whatever the guest's code may do with it, as a debugger reads.
fn peek(address: u64) -> std::io::Result<Vec<u8>> {
    let mut page = vec![0; PAGE as usize];
    File::open("/proc/self/mem")?.read_exact_at(&mut page, address)?;
    Ok(page)
}

/// What this process's memory map says of the page at `address`: its access, as `rw-p`, or
/// `None` when nothing is mapped there.
fn access_at(address: u64) -> Option<String> {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    maps.lines().find_map(|line| {
        let (range, rest) = line.split_once(' ')?;
        let (from, to) = range.split_once('-')?;
        let (from, to) = (
            u64::from_str_radix(from, 16).ok()?,
            u64::from_str_radix(to, 16).ok()?,
        );
        (from <= address && address < to).then(|| rest[..4].to_string())
    })
}

/// Whether nothing of the guest's is at `address`: an empty mapping with no access, which takes
/// no memory and keeps the address from anything else of the host process's, and holds no bytes.
fn nothing_at(address: u64) -> bool {
    access_at(address).as_deref() == Some("---p") && peek(address).ok() == Some(page(0))
}

fn fill(address: u64, byte: u8) {
    // SAFETY: the test mapped a writable page there.
    unsafe { (address as *mut u8).write_bytes(byte, PAGE as usize) };
}

fn page(byte: u8) -> Vec<u8> {
    vec![byte; PAGE as usize]
}

fn read(address: u64) -> Vec<u8> {
    // SAFETY: the test mapped a readable page there.
    unsafe { std::slice::from_raw_parts(address as *const u8, PAGE as usize) }.to_vec()
}

#[test]
fn fr49_a_page_of_the_pool_is_the_pools_file_at_the_guest_address() {
    let mut g = guest();
    g.pool.write(3 * PAGE, &page(7)).unwrap();
    g.space
        .apply([map(g.at, 1, 3 * PAGE, Access::READ_WRITE)])
        .unwrap();
    assert_eq!(read(g.at), page(7));
    // One page in host memory: a write at the guest address is the pool's.
    fill(g.at, 9);
    let mut seen = page(0);
    g.pool.read(3 * PAGE, &mut seen).unwrap();
    assert_eq!(seen, page(9));
    assert_eq!(access_at(g.at).as_deref(), Some("rw-s"));
}

#[test]
fn fr49_another_access_changes_only_the_access() {
    let mut g = guest();
    g.space
        .apply([map(g.at, 2, 0, Access::READ_WRITE)])
        .unwrap();
    fill(g.at, 4);
    g.space.apply([map(g.at, 2, 0, Access::READ)]).unwrap();
    assert_eq!(access_at(g.at).as_deref(), Some("r--s"));
    assert_eq!(read(g.at), page(4));
    assert_eq!(g.space.word(g.at, true), None);
    // Read, it is there: what the process sees of a page it may only read.
    assert_eq!(g.space.word(g.at, false), Some(g.at as *mut u32));
    assert_eq!(g.space.lookup(g.at + PAGE), Some((PAGE, Access::READ)));
}

#[test]
fn fr49_a_page_of_its_own_is_private_memory_at_the_guest_address() {
    let mut g = guest();
    g.space.apply([own(g.at, 1, 5 * PAGE)]).unwrap();
    assert_eq!(read(g.at), page(0));
    fill(g.at, 3);
    assert_eq!(access_at(g.at).as_deref(), Some("rw-p"));
    // The pool's page has nothing of it.
    let mut pooled = page(1);
    g.pool.read(5 * PAGE, &mut pooled).unwrap();
    assert_eq!(pooled, page(0));
    assert_eq!(g.space.word(g.at, true), Some(g.at as *mut u32));
}

#[test]
fn fr49_an_unmapped_page_of_its_own_is_parked_and_moves_where_it_is_mapped_next() {
    let mut g = guest();
    g.space.apply([own(g.at, 1, 5 * PAGE)]).unwrap();
    fill(g.at, 6);
    g.space
        .apply([Change::Unmap {
            guest: g.at,
            pages: 1,
        }])
        .unwrap();
    // Still there, with no access: the guest's code faults on it.
    assert_eq!(access_at(g.at).as_deref(), Some("---p"));
    assert_eq!(peek(g.at).unwrap(), page(6));
    // Mapped where it was: allowed again.
    g.space.apply([own(g.at, 1, 5 * PAGE)]).unwrap();
    assert_eq!(read(g.at), page(6));
    // Mapped elsewhere: it moves there, and nothing is where it was.
    g.space
        .apply([
            Change::Unmap {
                guest: g.at,
                pages: 1,
            },
            own(g.at + 8 * PAGE, 1, 5 * PAGE),
        ])
        .unwrap();
    assert_eq!(read(g.at + 8 * PAGE), page(6));
    assert!(nothing_at(g.at));
}

/// Has a new empty mapping at `address` if nothing is there at this moment, as a thread of the
/// process that maps anywhere the host chooses may get. The address, when it was free.
fn take_if_free(address: u64) -> Option<u64> {
    // SAFETY: a new mapping only where nothing of this process is; nothing is touched.
    let at = unsafe {
        libc::mmap(
            address as *mut libc::c_void,
            PAGE as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE
                | libc::MAP_ANONYMOUS
                | libc::MAP_NORESERVE
                | libc::MAP_FIXED_NOREPLACE,
            -1,
            0,
        )
    };
    if at == libc::MAP_FAILED {
        return None;
    }
    if at as u64 == address {
        return Some(address);
    }
    // A host from before the flag takes the address as a hint only, and placed it elsewhere.
    // SAFETY: the mapping made above, which nothing uses.
    unsafe { libc::munmap(at, PAGE as usize) };
    None
}

#[test]
fn fr49_a_parked_page_that_moves_never_leaves_its_address_free() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const MOVES: u32 = 10_000;
    let mut g = guest();
    let (here, there) = (g.at, g.at + 8 * PAGE);
    g.space.apply([own(here, 1, 5 * PAGE)]).unwrap();
    fill(here, 6);
    // Another thread maps wherever it finds room, as the C library and a new thread's stack do:
    // it tries the two addresses the page moves between, all the while the page moves.
    let done = Arc::new(AtomicBool::new(false));
    let taker = {
        let done = done.clone();
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if let Some(taken) = take_if_free(here).or_else(|| take_if_free(there)) {
                    return Some(taken);
                }
            }
            None
        })
    };
    let mut at = here;
    for _ in 0..MOVES {
        let next = if at == here { there } else { here };
        g.space
            .apply([
                Change::Unmap {
                    guest: at,
                    pages: 1,
                },
                own(next, 1, 5 * PAGE),
            ])
            .unwrap();
        at = next;
    }
    done.store(true, Ordering::Relaxed);
    assert_eq!(taker.join().unwrap(), None);
    assert_eq!(read(at), page(6));
    let left = if at == here { there } else { here };
    assert!(nothing_at(left));
}

#[test]
fn fr49_a_page_of_its_own_that_something_is_mapped_over_keeps_its_bytes_on_the_shelf() {
    let mut g = guest();
    let room = g.space.room();
    g.pool.write(2 * PAGE, &page(8)).unwrap();
    g.space.apply([own(g.at, 1, 5 * PAGE)]).unwrap();
    fill(g.at, 6);
    // An empty place on the shelf cannot be read at all.
    assert!(peek(room.shelf(5 * PAGE)).is_err());
    g.space
        .apply([
            Change::Unmap {
                guest: g.at,
                pages: 1,
            },
            map(g.at, 1, 2 * PAGE, Access::READ),
        ])
        .unwrap();
    assert_eq!(read(g.at), page(8));
    // The parked page is on its place, among the room's addresses.
    assert_eq!(read(room.shelf(5 * PAGE)), page(6));
    assert!(room.shelf(5 * PAGE) >= room.at() && room.shelf(5 * PAGE) < room.at() + room.len());
    // A page mapped over without being unmapped first goes there too.
    g.space.apply([own(g.at + PAGE, 1, 6 * PAGE)]).unwrap();
    fill(g.at + PAGE, 2);
    g.space
        .apply([map(g.at + PAGE, 1, 2 * PAGE, Access::READ)])
        .unwrap();
    assert_eq!(read(room.shelf(6 * PAGE)), page(2));
    // Mapped again, each comes off its place with its bytes, and the place is empty again.
    g.space.apply([own(g.at + 9 * PAGE, 2, 5 * PAGE)]).unwrap();
    assert_eq!(read(g.at + 9 * PAGE), page(6));
    assert_eq!(read(g.at + 10 * PAGE), page(2));
    assert!(peek(room.shelf(5 * PAGE)).is_err());
    assert!(peek(room.shelf(6 * PAGE)).is_err());
}

#[test]
fn fr49_a_page_of_its_own_brought_into_the_pool_keeps_its_bytes_where_the_code_has_it() {
    let mut g = guest();
    g.space.apply([own(g.at, 2, 4 * PAGE)]).unwrap();
    fill(g.at, 5);
    fill(g.at + PAGE, 1);
    // One of them parked: it is brought too, and is mapped nowhere after.
    g.space
        .apply([
            Change::Unmap {
                guest: g.at + PAGE,
                pages: 1,
            },
            Change::Bring {
                guest: g.at,
                pages: 2,
                at: 4 * PAGE,
                own: 4 * PAGE,
            },
        ])
        .unwrap();
    let mut pooled = page(0);
    g.pool.read(4 * PAGE, &mut pooled).unwrap();
    assert_eq!(pooled, page(5));
    g.pool.read(5 * PAGE, &mut pooled).unwrap();
    assert_eq!(pooled, page(1));
    assert_eq!(read(g.at), page(5));
    assert_eq!(access_at(g.at).as_deref(), Some("rw-s"));
    assert!(nothing_at(g.at + PAGE));
    // It is the pool's page now.
    fill(g.at, 9);
    g.pool.read(4 * PAGE, &mut pooled).unwrap();
    assert_eq!(pooled, page(9));
}

#[test]
fn fr49_a_page_brought_that_the_process_never_had_is_zeros() {
    let mut g = guest();
    g.pool.write(7 * PAGE, &page(3)).unwrap();
    g.space
        .apply([Change::Bring {
            guest: g.at,
            pages: 1,
            at: 7 * PAGE,
            own: 7 * PAGE,
        }])
        .unwrap();
    let mut pooled = page(1);
    g.pool.read(7 * PAGE, &mut pooled).unwrap();
    assert_eq!(pooled, page(0));
}

#[test]
fn fr49_a_page_that_goes_home_keeps_its_bytes_and_is_the_processs_own() {
    let mut g = guest();
    g.pool.write(8 * PAGE, &page(4)).unwrap();
    g.pool.write(9 * PAGE, &page(5)).unwrap();
    g.space
        .apply([map(g.at, 1, 8 * PAGE, Access::READ_WRITE)])
        .unwrap();
    g.space
        .apply([Change::Home {
            guest: g.at,
            pages: 2,
            at: 8 * PAGE,
            own: 8 * PAGE,
        }])
        .unwrap();
    assert_eq!(read(g.at), page(4));
    assert_eq!(access_at(g.at).as_deref(), Some("rw-p"));
    // The kernel gives the pool's pages back: the process's own keep their bytes.
    g.pool.discard(8 * PAGE, 2 * PAGE).unwrap();
    assert_eq!(read(g.at), page(4));
    // The one that was mapped nowhere is on its place, and comes off it when it is mapped.
    assert_eq!(read(g.space.room().shelf(9 * PAGE)), page(5));
    g.space.apply([own(g.at + PAGE, 1, 9 * PAGE)]).unwrap();
    assert_eq!(read(g.at + PAGE), page(5));
}

#[test]
fn fr49_a_dropped_page_goes_and_comes_back_as_zeros() {
    let mut g = guest();
    let room = g.space.room();
    g.space.apply([own(g.at, 2, 0)]).unwrap();
    fill(g.at, 7);
    fill(g.at + PAGE, 8);
    g.space
        .apply([
            Change::Unmap {
                guest: g.at,
                pages: 1,
            },
            map(g.at + PAGE, 1, 10 * PAGE, Access::READ),
            Change::Drop {
                pages: 2,
                at: 0,
                own: 0,
            },
        ])
        .unwrap();
    // The parked one is gone from its address, the shelved one from its place.
    assert!(nothing_at(g.at));
    assert!(peek(room.shelf(PAGE)).is_err());
    g.space.apply([own(g.at, 2, 0)]).unwrap();
    assert_eq!(read(g.at), page(0));
    assert_eq!(read(g.at + PAGE), page(0));
}

/// The kernel made a copy for the process and did not map it after all, as the first page of its
/// own the process ever had. It goes with the drop, and with the program, and the next page
/// there is zeros.
#[test]
fn fr49_a_page_of_its_own_that_was_never_mapped_goes_too() {
    for next_program in [false, true] {
        let mut g = guest();
        let room = g.space.room();
        g.pool.write(9 * PAGE, &page(5)).unwrap();
        g.space
            .apply([Change::Home {
                guest: 0,
                pages: 1,
                at: 9 * PAGE,
                own: 9 * PAGE,
            }])
            .unwrap();
        assert_eq!(read(room.shelf(9 * PAGE)), page(5));
        if next_program {
            g.space.clear().unwrap();
        } else {
            g.space
                .apply([Change::Drop {
                    pages: 1,
                    at: 9 * PAGE,
                    own: 9 * PAGE,
                }])
                .unwrap();
        }
        assert!(peek(room.shelf(9 * PAGE)).is_err());
        g.space.apply([own(g.at, 1, 9 * PAGE)]).unwrap();
        assert_eq!(read(g.at), page(0));
    }
}

#[test]
fn fr49_a_page_of_its_own_mapped_at_two_addresses_is_one_page() {
    let mut g = guest();
    g.space.apply([own(g.at, 1, 12 * PAGE)]).unwrap();
    fill(g.at, 3);
    g.space.apply([own(g.at + 4 * PAGE, 1, 12 * PAGE)]).unwrap();
    assert_eq!(read(g.at + 4 * PAGE), page(3));
    fill(g.at + 4 * PAGE, 6);
    assert_eq!(read(g.at), page(6));
    // The kernel's process finds it on its place.
    assert_eq!(read(g.space.room().shelf(12 * PAGE)), page(6));
}

#[test]
fn fr49_a_cleared_address_space_has_nothing_mapped() {
    let mut g = guest();
    g.space
        .apply([
            own(g.at, 1, 0),
            map(g.at + PAGE, 1, PAGE, Access::READ),
            own(g.at + 2 * PAGE, 1, 2 * PAGE),
            Change::Unmap {
                guest: g.at + 2 * PAGE,
                pages: 1,
            },
        ])
        .unwrap();
    g.space.clear().unwrap();
    assert_eq!(g.space.pages(), 0);
    for page in 0..3 {
        assert!(nothing_at(g.at + page * PAGE));
    }
}

#[test]
fn fr49_the_queue_reaches_a_process_that_maps_only_its_pages() {
    let g = guest();
    let place = reserve(2 * PAGE);
    let kernel = Changes::new(g.pool.clone(), 20 * PAGE, 2);
    // SAFETY: the place was set aside above for this alone.
    let process = unsafe { Changes::map(&g.file, 20 * PAGE, 2, place) }.unwrap();
    let sent = [
        own(g.at, 3, 4 * PAGE),
        map(g.at + 8 * PAGE, 1, PAGE, Access::READ_EXECUTE),
        Change::Drop {
            pages: 1,
            at: 4 * PAGE,
            own: 4 * PAGE,
        },
    ];
    for change in sent {
        assert!(kernel.push(change));
    }
    assert_eq!(process.take(), sent);
    assert_eq!(kernel.applied(), 3);
    drop(process);
    // The place stays set aside, and takes no memory.
    assert_eq!(access_at(place).as_deref(), Some("---p"));
}

#[test]
fn fr49_the_kernels_memory_is_read_and_written_through_the_pools_file() {
    let g = guest();
    g.file.write(PAGE + 8, b"extended").unwrap();
    let mut seen = [0; 8];
    g.pool.read(PAGE + 8, &mut seen).unwrap();
    assert_eq!(&seen, b"extended");
    g.pool.write(2 * PAGE, b"state").unwrap();
    let mut back = [0; 5];
    g.file.read(2 * PAGE, &mut back).unwrap();
    assert_eq!(&back, b"state");
    assert!(g.file.read(POOL - 2, &mut back).is_err());
}
