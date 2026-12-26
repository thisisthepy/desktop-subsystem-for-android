//! The kernel's own code in a compartment on a real ARM64 processor, with this test in the kernel's place:
//! what the way in and out, the tables of both and the hypervisor do together. The instructions of the way
//! by themselves have tests that need no hypervisor.
//!
//! Needs a computer whose hypervisor can be used. Without one there is nothing to check here, and each
//! test says so and passes.
#![cfg(all(target_arch = "aarch64", any(windows, target_os = "macos")))]

use dsx_memory::{Access, Pool, PAGE, VIEW};
use dsx_syscall::aarch64::{FRAME_PC, FRAME_PSTATE};
use dsx_syscall::door::{Door, INSIDE, USER};
use dsx_syscall::inside::Kernel;
use dsx_syscall::{Compartment, Exit, Pages, Thread};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Where the program's code and one page of its data are.
const PROGRAM: u64 = 0x40_0000;
const WORDS: u64 = 0x50_0000;
/// The pieces of the kernel's memory: its code, its data, and one that is attached late.
const CODE: u64 = 0;
const DATA: u64 = VIEW;
const LATE: u64 = 2 * VIEW;
const STATE: u64 = DATA + 0x3000;

/// `ldr x1, [x0, #280]`: the call's number, which is what each function of the kernel works with. Its result
/// goes where x0 is.
const NUMBER: u32 = 0xF940_8C01;
const RESULT: u32 = 0xF900_0001;
const RET: u32 = 0xD65F_03C0;
/// Has the number for its result.
const ANSWERS: [u32; 3] = [NUMBER, RESULT, RET];
/// Reads what is at the address that is the number.
const READS: [u32; 4] = [NUMBER, 0xF940_0021, RESULT, RET];
/// Has the host wake what has the number, by the host's function whose address the thread's slot has, and
/// 77 for its result.
const RINGS: [u32; 9] = [
    0xAA1E_03E9,
    0xAA00_03EA,
    0xF940_8D40,
    0xD538_D082,
    0xF940_3842,
    0xD63F_0040,
    0xD280_09A1,
    0xF900_0141,
    0xD65F_0120,
];
/// Counts at the address that is the number, for ever.
const LOOPS: [u32; 5] = [NUMBER, 0xF940_0022, 0x9100_0442, 0xF900_0022, 0x17FF_FFFD];
/// tlbi aside1is for the kernel's number of tables, as the kernel forgets a mapping, and 5 for its result.
const FORGETS: [u32; 8] = [
    0xD2E0_0021,
    0xD503_3A9F,
    0xD508_8341,
    0xD503_3B9F,
    0xD503_3FDF,
    0xD280_00A1,
    RESULT,
    RET,
];
/// Has the processor's counter for its result.
const COUNTS: [u32; 5] = [0xD503_3FDF, 0xD53B_E041, 0xD503_3FDF, RESULT, RET];
/// Adds 1 to the program's word at the address that is the number, with the program's rights, and has what
/// is there then for its result.
const IN_WINDOW: [u32; 8] = [
    0xD2FF_FFE2,
    NUMBER,
    0x8B01_0042,
    0xF840_0841,
    0x9100_0421,
    0xF800_0841,
    RESULT,
    RET,
];

/// The program: a call, a read at x8, a write there, and a loop. Behind each but the last is a `brk`.
const CALLS: u64 = PROGRAM;
const LOADS: u64 = PROGRAM + 8;
const STORES: u64 = PROGRAM + 16;
const SPINS: u64 = PROGRAM + 24;
const PROGRAMS: [u32; 7] = [
    0xD400_0001,
    0xD420_0000,
    0xF940_0100,
    0xD420_0000,
    0xF900_0100,
    0xD420_0000,
    0x1400_0000,
];

struct Guest {
    compartment: Compartment,
    pool: Pool,
    // What the compartment has of the program's stays for as long as it.
    _text: Pages,
    data: Pages,
}

fn bytes(code: &[u32]) -> Vec<u8> {
    code.iter().flat_map(|word| word.to_le_bytes()).collect()
}

impl Guest {
    /// With `function` for the kernel's. `None` where no compartment can be made.
    fn new(function: &[u32]) -> Option<Self> {
        if !Compartment::available() {
            eprintln!("skipped: this computer's hypervisor is off");
            return None;
        }
        let pool = Pool::create(64 * VIEW).unwrap();
        pool.commit(CODE, 3 * VIEW).unwrap();
        pool.write(CODE, &bytes(function)).unwrap();
        let kernel = Kernel {
            base: pool.address(0) as u64,
            len: pool.len(),
            code: CODE..CODE + PAGE,
            constants: 0..0,
            maps: None,
        };
        let compartment = Compartment::resting_with(kernel).unwrap();
        let compartment = compartment.expect("there is a place for so little");
        let mut text = Pages::new(PAGE as usize);
        let program = bytes(&PROGRAMS);
        text.bytes_mut()[..program.len()].copy_from_slice(&program);
        let mut data = Pages::new(PAGE as usize);
        for (at, pages, access) in [
            (PROGRAM, &mut text, Access::READ_EXECUTE),
            (WORDS, &mut data, Access::READ_WRITE),
        ] {
            let (memory, len) = (pages.bytes_mut().as_mut_ptr(), pages.len());
            // SAFETY: the pages outlive the compartment, which is dropped first.
            unsafe { compartment.attach(at, memory, len, access) }.unwrap();
        }
        let guest = Self {
            compartment,
            pool,
            _text: text,
            data,
        };
        guest.attach(CODE);
        guest.attach(DATA);
        Some(guest)
    }

    fn attach(&self, from: u64) {
        let memory = self.pool.address(from);
        // SAFETY: the pool outlives the compartment, and keeps the piece.
        unsafe { self.compartment.attach_kernel(from, memory, VIEW as usize) }.unwrap();
    }

    fn at(&self, place: u64) -> u64 {
        self.pool.address(place) as u64
    }

    /// A thread whose calls go to the kernel's function.
    fn thread(&self) -> Thread<'_> {
        let mut thread = self.compartment.thread(PROGRAM, WORDS + PAGE).unwrap();
        thread
            .open(Door {
                stack: self.at(DATA + 0x2000),
                state: self.at(STATE),
                enter: self.at(CODE),
            })
            .unwrap();
        thread
    }

    fn state(&self) -> u32 {
        // SAFETY: the word is in a piece that is there, and is reached as an atomic alone.
        unsafe { &*self.pool.address(STATE).cast::<AtomicU32>() }.load(Ordering::Acquire)
    }
}

/// Has the thread go on in its program at `at`, with `word` in x8 and `x0` in x0.
fn goes(thread: &mut Thread<'_>, at: u64, x0: u64, word: u64) {
    let mut frame = thread.frame().unwrap();
    (frame[FRAME_PC], frame[FRAME_PSTATE]) = (at, 0);
    (frame[0], frame[8]) = (x0, word);
    thread.set_frame(&frame).unwrap();
}

/// Has the program make a call with that number, and gives what is in x0 behind it.
fn call(thread: &mut Thread<'_>, number: u64) -> u64 {
    goes(thread, CALLS, 9, number);
    let exit = thread.run().unwrap();
    assert!(matches!(exit, Exit::Fault { .. }), "{exit:x?}");
    let frame = thread.frame().unwrap();
    assert_eq!(frame[FRAME_PC], CALLS + 4, "it stands behind its call");
    frame[0]
}

#[test]
fn x_fr33_a_call_is_answered_by_the_kernels_code_in_the_compartment() {
    let Some(guest) = Guest::new(&ANSWERS) else {
        return;
    };
    let mut thread = guest.thread();
    for number in 1..200 {
        goes(&mut thread, CALLS, 9, number);
        let mut frame = thread.frame().unwrap();
        for (register, word) in frame[9..30].iter_mut().enumerate() {
            *word = 0x1000 + register as u64;
        }
        thread.set_frame(&frame).unwrap();
        assert!(matches!(thread.run().unwrap(), Exit::Fault { .. }));
        let after = thread.frame().unwrap();
        assert_eq!(after[0], number);
        assert_eq!(
            after[1..31],
            frame[1..31],
            "a register is not the program's"
        );
        assert_eq!(guest.state(), USER);
    }
    // Another thread of the process has a slot of its own.
    let mut other = guest.thread();
    assert_eq!((call(&mut other, 5), call(&mut thread, 6)), (5, 6));
}

#[test]
fn x_fr33_a_program_reaches_none_of_the_kernels_memory() {
    let Some(guest) = Guest::new(&ANSWERS) else {
        return;
    };
    let mut thread = guest.thread();
    guest.pool.write(DATA + 0x5000, &[7; 8]).unwrap();
    // Once the kernel's code was there, and what the processor looked up for it with it.
    assert_eq!(call(&mut thread, 1), 1);
    const WINDOW: u64 = 0xFFFF_0000_0000_0000;
    for address in [
        guest.at(DATA + 0x5000),
        guest.at(CODE),
        guest.at(STATE),
        WINDOW + PROGRAM,
        // The slots, the page tables and the vectors.
        0xFFFF_FFFF_8000_0000,
        0xFFFF_FFFF_C000_0000,
        0xFFFF_FFFF_FFFF_F000,
    ] {
        for at in [LOADS, STORES] {
            goes(&mut thread, at, 0x55, address);
            let exit = thread.run().unwrap();
            assert!(
                matches!(exit, Exit::Memory { .. } | Exit::Fault { .. }),
                "{exit:x?}"
            );
            let frame = thread.frame().unwrap();
            assert_eq!((frame[0], frame[FRAME_PC]), (0x55, at), "at {address:#x}");
        }
        assert_eq!(call(&mut thread, 2), 2);
    }
    let mut read = [0; 8];
    guest.pool.read(DATA + 0x5000, &mut read).unwrap();
    assert_eq!(read, [7; 8]);
}

#[test]
fn x_fr33_the_kernels_code_leaves_for_a_piece_and_finds_it_then() {
    let Some(guest) = Guest::new(&READS) else {
        return;
    };
    let mut thread = guest.thread();
    guest.pool.write(LATE + 8, &7u64.to_le_bytes()).unwrap();
    let late = guest.at(LATE + 8);
    for _ in 0..3 {
        goes(&mut thread, CALLS, 9, late);
        assert_eq!(thread.run().unwrap(), Exit::KernelMemory { from: LATE });
        assert_eq!(guest.state(), INSIDE);
        let words = thread
            .left_words(0, 0)
            .unwrap()
            .expect("it is in the kernel's code");
        assert_eq!(words[32], guest.at(CODE) + 4, "at its load");
        guest.attach(LATE);
        assert!(matches!(thread.run().unwrap(), Exit::Fault { .. }));
        assert_eq!(thread.frame().unwrap()[0], 7);
        assert_eq!(call(&mut thread, late), 7, "it is there now");
        // Once it is taken away, nothing is left of it that the processor remembers.
        guest
            .compartment
            .detach_kernel(LATE, VIEW as usize)
            .unwrap();
    }
    // An address that is none of the kernel's is a fault, at the instruction that touched it.
    goes(&mut thread, CALLS, 9, 0x10);
    let exit = thread.run().unwrap();
    assert!(
        matches!(exit, Exit::KernelFault { address: 0x10, .. }),
        "{exit:x?}"
    );
}

#[test]
fn x_fr33_the_kernels_code_has_a_processor_woken_and_goes_on() {
    let Some(guest) = Guest::new(&RINGS) else {
        return;
    };
    let mut thread = guest.thread();
    for number in 0..5 {
        goes(&mut thread, CALLS, 9, number);
        assert_eq!(thread.run().unwrap(), Exit::Rings { number });
        assert!(matches!(thread.run().unwrap(), Exit::Fault { .. }));
        assert_eq!(thread.frame().unwrap()[0], 77);
    }
}

#[test]
fn x_fr33_the_kernels_code_uses_the_programs_memory_with_the_programs_rights() {
    let Some(mut guest) = Guest::new(&IN_WINDOW) else {
        return;
    };
    guest.data.bytes_mut()[..8].copy_from_slice(&41u64.to_le_bytes());
    let mut thread = guest.thread();
    assert_eq!(call(&mut thread, WORDS), 42);
    assert_eq!(call(&mut thread, WORDS), 43);
    // The program may not write its code, so neither does the kernel for it.
    for address in [PROGRAM, WORDS + (1 << 30)] {
        goes(&mut thread, CALLS, 9, address);
        let exit = thread.run().unwrap();
        assert!(matches!(exit, Exit::KernelFault { .. }), "{exit:x?}");
        assert!(thread.left_words(0, 0).unwrap().is_some());
        thread.begin(PROGRAM, WORDS + PAGE).unwrap();
    }
}

#[test]
fn x_fr33_the_kernels_code_has_the_processors_forget_its_tables() {
    let Some(guest) = Guest::new(&FORGETS) else {
        return;
    };
    let mut thread = guest.thread();
    for _ in 0..1000 {
        assert_eq!(call(&mut thread, 1), 5);
    }
}

#[test]
fn x_fr33_a_thread_is_stopped_in_the_kernels_code_and_in_its_own() {
    let Some(guest) = Guest::new(&LOOPS) else {
        return;
    };
    let mut thread = guest.thread();
    let counter = guest.at(DATA + 0x6000);
    // SAFETY: a word of a piece that is there, reached as an atomic alone.
    let counted = unsafe { &*guest.pool.address(DATA + 0x6000).cast::<AtomicU32>() };
    let place = thread.place();
    for _ in 0..200 {
        goes(&mut thread, CALLS, 9, counter);
        let before = counted.load(Ordering::Relaxed);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while counted.load(Ordering::Relaxed) == before {
                    std::thread::yield_now();
                }
                guest.compartment.stop(place).unwrap();
            });
            assert_eq!(thread.run().unwrap(), Exit::KernelStopped);
        });
        let words = thread.left_words(0, 0).unwrap().expect("it can go on");
        let code = guest.at(CODE);
        assert!(
            (code + 4..code + 20).contains(&words[32]),
            "{:#x}",
            words[32]
        );
        assert_eq!(words[1], counter);
        thread.begin(PROGRAM, WORDS + PAGE).unwrap();
    }
    for _ in 0..200 {
        goes(&mut thread, SPINS, 9, 0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_micros(200));
                guest.compartment.stop(place).unwrap();
            });
            assert_eq!(thread.run().unwrap(), Exit::Stopped);
        });
        assert_eq!(thread.frame().unwrap()[FRAME_PC], SPINS);
    }
}

/// What the counter of a compartment is beside the host's, on each of its processors: a host whose
/// platform does not say so can go by it only if this holds.
///
/// It checks nothing that a host promised, but for macOS, where both are one counter. On Windows it says
/// what it found, for whoever decides.
#[test]
fn x_fr33_how_the_compartments_counter_stands_to_the_hosts() {
    fn now() -> u64 {
        let now: u64;
        // SAFETY: the instructions read a counter that every program may read.
        unsafe { std::arch::asm!("isb", "mrs {}, cntvct_el0", "isb", out(reg) now) };
        now
    }
    let Some(guest) = Guest::new(&COUNTS) else {
        return;
    };
    let frequency: u64;
    // SAFETY: as above.
    unsafe { std::arch::asm!("mrs {}, cntfrq_el0", out(reg) frequency) };
    // The least and the most that the compartment's may be ahead.
    let bounds = |thread: &mut Thread<'_>| {
        let (mut low, mut high) = (i64::MIN, i64::MAX);
        for _ in 0..2000 {
            let before = now();
            let between = call(thread, 1);
            let after = now();
            low = low.max(between.wrapping_sub(after) as i64);
            high = high.min(between.wrapping_sub(before) as i64);
        }
        (low, high)
    };
    let mut threads: Vec<_> = (0..4).map(|_| guest.thread()).collect();
    for round in 0..2 {
        for (number, thread) in threads.iter_mut().enumerate() {
            let (low, high) = bounds(thread);
            println!(
                "counter: round {round}, thread {number}: the compartment's is {low} to {high} counts \
                 ahead, at {frequency} in a second"
            );
            if cfg!(target_os = "macos") {
                assert!(low <= 0 && 0 <= high, "it is another counter");
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
