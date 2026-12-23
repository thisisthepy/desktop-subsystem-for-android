//! The kernel's calls about a guest's processes, answered by host processes: what the kernel
//! takes from an address space is gone for every thread of the process.
//!
//! These need the computer's hypervisor. Where it is off, each test says so and passes without
//! running.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_kernel::owners::Owner;
use dsx_kernel::shown::Shown;
use dsx_kernel::spaces::{Left, Registers, Spaces, FLAGS, IP, REGISTERS};
use dsx_memory::{Access, Pool, PAGE, VIEW};
use dsx_process::guests::{Guests, KernelMemory};
use dsx_syscall::Compartment;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const HOST: &str = env!("CARGO_BIN_EXE_dsx-process-host");
const CODE_AT: u64 = 0x40_0000;
const DATA_AT: u64 = 0x60_0000;
/// Where the pages are in the kernel's memory, behind the two of the queue.
const CODE: u64 = 2 * PAGE;
const DATA: u64 = 3 * PAGE;
const QUEUE_PAGES: u64 = 2;
const SOON: Duration = Duration::from_secs(5);

fn counter(pool: &Pool) -> u64 {
    let mut bytes = [0; 8];
    pool.read(DATA, &mut bytes).unwrap();
    u64::from_le_bytes(bytes)
}

/// A thread adds to a word of its page without end, on one of the kernel's processors. On
/// another, the kernel changes `others` pages elsewhere and takes the page away, and hears
/// that this is settled. From then on the page is the kernel's to use for something else.
fn a_page_taken_away_is_gone(others: u64) {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // again: inc qword [DATA_AT]; jmp again
    let code = [0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0xEB, 0xF6];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    pool.write(CODE, &code).unwrap();
    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    let space = guests.open(0, QUEUE_PAGES).unwrap();
    guests.map(space, CODE_AT, 1, CODE, Access::READ_EXECUTE);
    guests.map(space, DATA_AT, 1, DATA, Access::READ_WRITE);
    let thread = guests.thread_open(space).unwrap();

    std::thread::scope(|scope| {
        let (left, why) = mpsc::channel();
        let guests = &guests;
        scope.spawn(move || {
            let mut registers: Registers = [0; REGISTERS];
            registers[IP] = CODE_AT;
            registers[FLAGS] = 0x202;
            let nothing = AtomicU64::new(0);
            left.send(guests.run(1, thread, &mut registers, true, &nothing))
        });
        let began = Instant::now();
        while counter(&pool) == 0 && began.elapsed() < SOON {
            std::thread::yield_now();
        }

        for page in 0..others {
            guests.unmap(space, DATA_AT + (1 + page) * PAGE, 1);
        }
        guests.unmap(space, DATA_AT, 1);
        guests.settle(space);
        let settled = counter(&pool);
        std::thread::sleep(Duration::from_millis(20));
        let later = counter(&pool);
        let why = why.recv_timeout(SOON);
        // A thread that still runs is taken out, for the test to end.
        guests.interrupt(1);

        assert_ne!(settled, 0, "the thread never ran");
        assert_eq!(later, settled, "the thread wrote to a page it has no more");
        assert_eq!(
            why,
            Ok(Left::Memory {
                address: DATA_AT,
                access: Access {
                    read: false,
                    write: true,
                    execute: false
                }
            })
        );
    });
    guests.close(space, false);
}

/// Two processes add to a word of a file that both map, and the file has what they wrote. Then
/// the kernel takes the pages away while both wait in it, and the host may shorten the file.
#[test]
fn fr51_processes_write_a_mapped_file_and_let_go_of_it_while_they_wait() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let path = std::env::temp_dir().join(format!("dsx-mapped-{}", std::process::id()));
    std::fs::write(&path, vec![0; (VIEW + PAGE) as usize]).unwrap();
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let word = || std::fs::read(&path).unwrap()[VIEW as usize];
    // again: inc qword [DATA_AT]; syscall; jmp again
    let code = [
        0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x0F, 0x05, 0xEB, 0xF4,
    ];
    let pool = Arc::new(Pool::with_room(VIEW, 2 * VIEW).unwrap());
    pool.commit(0, VIEW).unwrap();
    let code_page = 2 * QUEUE_PAGES * PAGE;
    pool.write(code_page, &code).unwrap();
    let shown = Shown::new(pool.clone());
    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    let nothing = AtomicU64::new(0);

    // The file's second piece, which has one page, in the room's second place.
    let piece = 2 * VIEW;
    assert_eq!(shown.show(1, &file, VIEW, piece, true).unwrap(), PAGE);
    let mut registers: Registers = [0; REGISTERS];
    registers[IP] = CODE_AT;
    registers[FLAGS] = 0x202;
    let made: Vec<(u64, u64)> = (0..2)
        .map(|index| {
            let space = guests
                .open(index * QUEUE_PAGES * PAGE, QUEUE_PAGES)
                .unwrap();
            guests.map(space, CODE_AT, 1, code_page, Access::READ_EXECUTE);
            guests.map(space, DATA_AT, 1, piece, Access::READ_WRITE);
            (space, guests.thread_open(space).unwrap())
        })
        .collect();
    for (index, (_, thread)) in made.iter().enumerate() {
        let left = guests.run(0, *thread, &mut registers.clone(), true, &nothing);
        assert_eq!(left, Left::Syscall);
        assert_eq!(usize::from(word()), index + 1);
    }

    for (space, _) in &made {
        guests.unmap(*space, DATA_AT, 1);
    }
    assert!(file.set_len(1).is_err(), "the file is held");
    shown.hide(piece, &guests).unwrap();
    file.set_len(1).unwrap();

    // The page is not there now, and the file can be mapped again as it is by then.
    let (space, thread) = made[0];
    let left = guests.run(0, thread, &mut registers.clone(), false, &nothing);
    assert!(matches!(
        left,
        Left::Memory {
            address: DATA_AT,
            ..
        }
    ));
    assert_eq!(shown.show(1, &file, 0, VIEW, true).unwrap(), PAGE);
    guests.map(space, DATA_AT, 1, VIEW, Access::READ_WRITE);
    let left = guests.run(0, thread, &mut registers.clone(), false, &nothing);
    assert_eq!(left, Left::Syscall);
    assert_eq!(std::fs::read(&path).unwrap(), [1]);

    guests.unmap(space, DATA_AT, 1);
    shown.hide(VIEW, &guests).unwrap();
    for (space, _) in made {
        guests.close(space, false);
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn fr48_a_page_taken_away_is_gone_for_a_thread_that_runs_meanwhile() {
    a_page_taken_away_is_gone(0);
}

#[test]
fn fr48_a_page_taken_away_is_gone_when_more_changes_wait_than_the_queue_holds() {
    a_page_taken_away_is_gone(600);
}

/// A guest whose processes each add to the word at `DATA_AT` and ask the kernel something, over
/// and over.
struct Adders {
    pool: Arc<Pool>,
    guests: Guests,
}

/// The kernel's page that a test hands out. Those before it are the queues' and the code's.
const PAGE_AT: u64 = 9 * PAGE;

impl Adders {
    fn new() -> Option<Self> {
        if !Compartment::available() {
            eprintln!("skipped: this computer's hypervisor is off");
            return None;
        }
        // again: inc qword [DATA_AT]; syscall; jmp again
        let code = [
            0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x0F, 0x05, 0xEB, 0xF4,
        ];
        let pool = Arc::new(Pool::create(48 * PAGE).unwrap());
        pool.commit(0, 16 * PAGE).unwrap();
        pool.write(8 * PAGE, &code).unwrap();
        let guests = Guests::new(HOST.into());
        guests.begin(&pool);
        Some(Self { pool, guests })
    }

    fn process(&self, number: u64) -> (u64, u64) {
        let space = self.guests.open(number * 2 * PAGE, QUEUE_PAGES).unwrap();
        self.guests
            .map(space, CODE_AT, 1, 8 * PAGE, Access::READ_EXECUTE);
        (space, self.guests.thread_open(space).unwrap())
    }

    /// Runs the thread from its code's beginning until it leaves it.
    fn add(&self, thread: u64) -> Left {
        let mut registers: Registers = [0; REGISTERS];
        registers[IP] = CODE_AT;
        registers[FLAGS] = 0x202;
        self.guests
            .run(0, thread, &mut registers, true, &AtomicU64::new(0))
    }

    /// The kernel takes the page for a process, as zeros. What is in it is from before.
    fn hand_out(&self, space: u64) {
        self.pool.write(PAGE_AT, &[0xEE; 64]).unwrap();
        self.guests.owners().unwrap().set(PAGE_AT, Owner::New);
        self.guests
            .map(space, DATA_AT, 1, PAGE_AT, Access::READ_WRITE);
    }

    fn owner(&self) -> Owner {
        self.guests.owners().unwrap().of(PAGE_AT)
    }

    /// The word in the kernel's memory, after the kernel asked for it.
    fn word(&self) -> u64 {
        self.guests.bring(PAGE_AT, None);
        assert_eq!(self.owner(), Owner::Kernel);
        let mut bytes = [0; 8];
        self.pool.read(PAGE_AT, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    }
}

#[test]
fn fr44_a_new_page_is_the_processs_own_until_the_kernel_touches_it() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    let own = Owner::Space {
        space,
        guest: DATA_AT,
    };
    assert_eq!(guest.owner(), own);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.owner(), own);
    assert_eq!(guest.word(), 2);
    // From now on both have the same page.
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.word(), 3);
    guest.guests.close(space, false);
}

/// Making a process takes the host thousands of times as long as a call of another process does.
/// Those calls are answered meanwhile.
#[test]
fn nfr1_a_process_is_not_held_up_while_others_are_made() {
    const MADE: u64 = 3;
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    let done = AtomicBool::new(false);
    let calls = std::thread::scope(|scope| {
        let calls = scope.spawn(|| {
            let mut calls = 0;
            while !done.load(Ordering::Relaxed) {
                assert_eq!(guest.add(thread), Left::Syscall);
                calls += 1;
            }
            calls
        });
        for number in 1..=MADE {
            guest.process(number);
        }
        done.store(true, Ordering::Relaxed);
        calls.join().unwrap()
    });
    // A process that is held up is answered about once for each that is made.
    assert!(calls > 10 * MADE, "{calls} calls while {MADE} were made");
}

#[test]
fn fr44_the_thread_that_waits_in_the_kernel_brings_its_processs_page() {
    let Some(guest) = Adders::new() else { return };
    let ((space, thread), (_, other)) = (guest.process(0), guest.process(1));
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.bring(PAGE_AT, Some(thread));
    assert_eq!(guest.word(), 1);
    // The call it waits in is answered as if nothing had been asked of it meanwhile.
    let mut registers: Registers = [0; REGISTERS];
    let left = guest
        .guests
        .run(0, thread, &mut registers, false, &AtomicU64::new(0));
    assert_eq!(left, Left::Syscall);
    assert_eq!(guest.word(), 2);

    // A thread of another process cannot, and the page comes all the same.
    guest.guests.unmap(space, DATA_AT, 1);
    guest.guests.drop_pages(PAGE_AT, 1);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.bring(PAGE_AT, Some(other));
    assert_eq!(guest.word(), 1);
}

/// The kernel's memory is committed when it is first touched. A process touches it through a view
/// of its own, where nobody answers.
#[test]
fn nfr1_a_process_has_pages_of_memory_the_kernel_never_touched() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let read = |at: u64| {
        let mut bytes = [0; 8];
        guest.pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    // One the process writes in its own memory, which comes to the kernel's, and one that is
    // the kernel's from the start.
    for (at, owner) in [(20 * PAGE, Owner::New), (40 * PAGE, Owner::Kernel)] {
        guest.guests.owners().unwrap().set(at, owner);
        guest.guests.map(space, DATA_AT, 1, at, Access::READ_WRITE);
        assert_eq!(guest.add(thread), Left::Syscall);
        guest.guests.bring(at, None);
        assert_eq!(read(at), 1);
        guest.guests.unmap(space, DATA_AT, 1);
    }
}

#[test]
fn fr44_a_page_another_process_has_too_is_the_same_page_for_both() {
    let Some(guest) = Adders::new() else { return };
    let ((maker, first), (made, second)) = (guest.process(0), guest.process(1));
    guest.hand_out(maker);
    assert_eq!(guest.add(first), Left::Syscall);
    guest
        .guests
        .map(made, DATA_AT, 1, PAGE_AT, Access::READ_WRITE);
    assert_eq!(guest.owner(), Owner::Kernel);
    assert_eq!(guest.add(second), Left::Syscall);
    assert_eq!(guest.add(first), Left::Syscall);
    assert_eq!(guest.word(), 3);
    guest.guests.close(maker, true);
    guest.guests.close(made, false);
}

#[test]
fn fr44_what_a_process_wrote_outlives_it_when_another_has_the_page() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.unmap(space, DATA_AT, 1);
    guest.guests.thread_close(thread);
    guest.guests.close(space, true);
    assert_eq!(guest.word(), 1);
}

#[test]
fn fr44_a_freed_page_holds_nothing_of_the_process_that_had_it() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    for _ in 0..3 {
        guest.hand_out(space);
        assert_eq!(guest.add(thread), Left::Syscall);
        guest.guests.unmap(space, DATA_AT, 1);
        guest.guests.drop_pages(PAGE_AT, 1);
        assert_eq!(guest.owner(), Owner::Kernel);
    }
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.word(), 1);
    guest.guests.close(space, false);
}

/// The kernel frees a page of a process that is closing while the host brings that process's
/// pages, and fills it with a file's bytes at once. The bring does not write over them.
#[test]
fn fr44_a_page_freed_while_its_process_closes_keeps_what_the_kernel_puts_in_it() {
    let Some(guest) = Adders::new() else { return };
    let file = [0x5A; 64];
    for _ in 0..50 {
        let (space, thread) = guest.process(0);
        guest.hand_out(space);
        assert_eq!(guest.add(thread), Left::Syscall);
        guest.guests.thread_close(thread);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let (guest, start) = (&guest, &start);
            scope.spawn(move || {
                start.wait();
                guest.guests.close(space, true);
            });
            start.wait();
            guest.guests.drop_pages(PAGE_AT, 1);
            guest.pool.write(PAGE_AT, &file).unwrap();
        });
        let mut there = [0; 64];
        guest.pool.read(PAGE_AT, &mut there).unwrap();
        assert_eq!(
            there, file,
            "the closing process's bring wrote over a page the kernel had freed"
        );
    }
}

#[test]
fn fr44_a_new_page_for_a_program_that_does_not_run_yet_is_zeros_in_the_kernels_memory() {
    let Some(guest) = Adders::new() else { return };
    let space = guest.guests.open(0, QUEUE_PAGES).unwrap();
    guest.hand_out(space);
    assert_eq!(guest.owner(), Owner::Kernel);
    let mut there = [1; 64];
    guest.pool.read(PAGE_AT, &mut there).unwrap();
    assert_eq!(there, [0; 64]);
    guest.guests.close(space, false);
}

impl Adders {
    /// The word at `at` of the kernel's memory, read where the host keeps it, or `None` when the
    /// host did not read it there.
    fn own_word(&self, at: u64) -> Option<u64> {
        let mut bytes = [0u8; 8];
        // SAFETY: eight bytes of this function's own, to be written.
        let read = unsafe { (self.guests).own_bytes(at, bytes.as_mut_ptr(), 8, false) };
        read.then(|| u64::from_le_bytes(bytes))
    }

    /// Writes the word at `at` where the host keeps it. `false` when the host did not.
    fn set_own_word(&self, at: u64, word: u64) -> bool {
        let mut bytes = word.to_le_bytes();
        // SAFETY: eight bytes of this function's own, to be read.
        unsafe { (self.guests).own_bytes(at, bytes.as_mut_ptr(), 8, true) }
    }
}

/// What the kernel copies to and from a process (a read or write call, a signal's frame) stays in
/// the process's own memory, where the host counts it as the process's.
#[test]
fn fr44_the_kernel_reads_and_writes_a_processs_own_page_where_it_is() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    assert!(guest.set_own_word(PAGE_AT, 41));
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(42));
    let own = Owner::Space {
        space,
        guest: DATA_AT,
    };
    assert_eq!(guest.owner(), own);
    // A page that is the kernel's is not read there.
    assert_eq!(guest.own_word(PAGE_AT + PAGE), None);
    guest.guests.close(space, false);
}

/// A page the process has not touched yet is zeros where it will be, also for the kernel.
#[test]
fn fr44_the_kernel_reads_a_new_page_of_a_process_as_zeros() {
    let Some(guest) = Adders::new() else { return };
    let (space, _) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.own_word(PAGE_AT), Some(0));
    guest.guests.close(space, false);
}

/// The place of a page the process gave back holds what it held until the process has applied
/// that: the kernel brings such a page instead, and reaches its place again once it is applied.
#[test]
fn fr44_the_kernel_reaches_no_place_whose_memory_is_still_to_go_back() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.unmap(space, DATA_AT, 1);
    guest.guests.drop_pages(PAGE_AT, 1);
    guest.hand_out(space);
    assert_eq!(guest.own_word(PAGE_AT), None);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    guest.guests.close(space, false);
}

/// A process that writes to a page it shares, or may only read, gets a copy of its own. The copy
/// is in its own memory from the start, and the kernel never holds it: in a debug build the
/// kernel's memory for the page is shut, and touching it there would fault.
#[test]
fn fr44_a_copy_for_one_process_is_in_its_own_memory() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let (from, to) = (PAGE_AT + PAGE, PAGE_AT);
    guest.pool.commit(from, PAGE).unwrap();
    guest.pool.write(from, &7u64.to_le_bytes()).unwrap();
    guest.pool.write(to, &[0xEE; 64]).unwrap();
    assert!(guest.guests.own_copy(to, from, thread));
    assert!(matches!(guest.owner(), Owner::Space { space: whose, .. } if whose == space));
    assert_eq!(guest.own_word(to), Some(7));
    guest.guests.map(space, DATA_AT, 1, to, Access::READ_WRITE);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(to), Some(8));
    guest.guests.close(space, false);
}

/// The kernel copies a page for a process that writes to it, and lets go of the copy without
/// mapping it when another thread changed the mapping meanwhile. It is the first page of its own
/// the process ever had. The next page there is zeros all the same.
#[test]
fn fr44_a_copy_that_was_never_mapped_leaves_nothing_in_the_next_page() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let from = PAGE_AT + PAGE;
    guest.pool.commit(from, PAGE).unwrap();
    guest.pool.write(from, &7u64.to_le_bytes()).unwrap();
    assert!(guest.guests.own_copy(PAGE_AT, from, thread));
    guest.guests.drop_pages(PAGE_AT, 1);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    guest.guests.close(space, false);
}

/// The pieces of the kernel's memory that no process was given are the kernel's own, and are
/// told apart from those processes share, so that each counts once; one that goes counts no more.
#[test]
fn nfr1_the_kernels_own_pieces_are_told_apart_from_those_processes_share() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    // The code adds to the word at `DATA_AT`, so a page is there, as the process's own.
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.pool.commit(32 * PAGE, PAGE).unwrap();
    let shared = KernelMemory {
        alone: VIEW,
        shared: VIEW,
        own: 0,
    };
    assert_eq!(
        guest.guests.memory(),
        shared,
        "the queue's and the code's piece is shared"
    );
    guest.pool.give_back(32 * PAGE, VIEW).unwrap();
    assert_eq!(
        guest.guests.memory(),
        KernelMemory {
            alone: 0,
            shared: VIEW,
            own: 0
        }
    );
}

/// A piece that the kernel keeps for pages of one process alone counts as that process's own
/// while no other process was given it, and as shared once one is; one the kernel lets go of
/// counts as before.
#[test]
fn nfr1_a_piece_of_one_process_alone_counts_as_its_own() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    // The code adds to the word at `DATA_AT`, so a page is there, as the process's own.
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.own_piece(0, Some(space));
    assert_eq!(
        guest.guests.memory(),
        KernelMemory {
            alone: 0,
            shared: 0,
            own: VIEW
        },
        "the piece holds the pages of the one process given it"
    );
    let (made, other) = guest.process(1);
    // A page of the other process's own, in the same piece.
    let page = PAGE_AT + PAGE;
    guest.guests.owners().unwrap().set(page, Owner::New);
    guest.guests.map(made, DATA_AT, 1, page, Access::READ_WRITE);
    assert_eq!(guest.add(other), Left::Syscall);
    assert_eq!(
        guest.guests.memory(),
        KernelMemory {
            alone: 0,
            shared: VIEW,
            own: 0
        },
        "another process was given the piece"
    );
    guest.guests.own_piece(0, None);
    assert_eq!(
        guest.guests.memory(),
        KernelMemory {
            alone: 0,
            shared: VIEW,
            own: 0
        }
    );
}
