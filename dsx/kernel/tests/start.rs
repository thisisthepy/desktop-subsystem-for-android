//! A kernel is placed in the host's memory, entered with the host's table, and left when it
//! halts.
#![cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]

use dsx_kernel::fault::FaultKind;
use dsx_kernel::image::ImageError;
use dsx_kernel::spaces::{Left, Page, Recorded, Registers, Spaces, ORIG_AX, WHOLE};
use dsx_kernel::start::{ask_power_off, give_input, run, run_with, Ended, Options, StartError};
use dsx_memory::Access;
use dsx_memory::Pool;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

/// The heap, and how many bytes of it are taken.
struct Counted;

static TAKEN: AtomicUsize = AtomicUsize::new(0);

// SAFETY: the system's own heap does the work; only the sizes are added up beside it.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        TAKEN.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's promise is passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        TAKEN.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: as above.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static HEAP: Counted = Counted;

const HEADER: usize = 64;
const SEGMENT: usize = 56;
const CODE_AT: usize = HEADER + 2 * SEGMENT;
const MESSAGE: &[u8] = b"the kernel is in\n";

/// An image whose code prints [`MESSAGE`], prints the first five bytes of its command line,
/// and halts with code 7. It is entered as the kernel is: a System V call with the host's
/// table in `rdi`.
fn sample() -> Vec<u8> {
    let mut code: Vec<u8> = Vec::new();
    code.extend([0x53]); // push rbx
    code.extend([0x48, 0x89, 0xfb]); // mov rbx, rdi
    code.extend([0x48, 0x8d, 0x3d, 30, 0, 0, 0]); // lea rdi, [rip + message]
    code.extend([0xbe, MESSAGE.len() as u8, 0, 0, 0]); // mov esi, length
    code.extend([0xff, 0x53, 0x28]); // call [rbx + 40]: print
    code.extend([0x48, 0x8b, 0x7b, 0x20]); // mov rdi, [rbx + 32]: the command line
    code.extend([0xbe, 5, 0, 0, 0]); // mov esi, 5
    code.extend([0xff, 0x53, 0x28]); // call [rbx + 40]: print
    code.extend([0xbf, 7, 0, 0, 0]); // mov edi, 7
    code.extend([0xff, 0x53, 0x30]); // call [rbx + 48]: halt
    code.extend([0x0f, 0x0b]); // ud2
    assert_eq!(code.len(), 41, "the message follows the code");
    code.extend(MESSAGE);
    image_of(&code)
}

/// An image that is `code`, entered at its first byte, and the note every kernel has: what its
/// memory must begin at a multiple of, here 1 MiB.
fn image_of(code: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; CODE_AT];
    bytes[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    bytes[16..18].copy_from_slice(&3u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
    bytes[24..32].copy_from_slice(&(CODE_AT as u64).to_le_bytes());
    bytes[32..40].copy_from_slice(&(HEADER as u64).to_le_bytes());
    bytes[54..56].copy_from_slice(&(SEGMENT as u16).to_le_bytes());
    bytes[56..58].copy_from_slice(&2u16.to_le_bytes());
    let size = (CODE_AT + code.len()) as u64;
    bytes[HEADER..HEADER + 4].copy_from_slice(&1u32.to_le_bytes());
    bytes[HEADER + 4..HEADER + 8].copy_from_slice(&5u32.to_le_bytes());
    bytes[HEADER + 32..HEADER + 40].copy_from_slice(&size.to_le_bytes());
    bytes[HEADER + 40..HEADER + 48].copy_from_slice(&size.to_le_bytes());
    let note = [
        &4u32.to_le_bytes()[..],
        &8u32.to_le_bytes(),
        &1u32.to_le_bytes(),
        b"DSX\0",
        &(1u64 << 20).to_le_bytes(),
    ]
    .concat();
    // The note is read from the file, after the part that is loaded.
    bytes[NOTE..NOTE + 4].copy_from_slice(&4u32.to_le_bytes());
    bytes[NOTE + 8..NOTE + 16].copy_from_slice(&size.to_le_bytes());
    bytes[NOTE + 32..NOTE + 40].copy_from_slice(&(note.len() as u64).to_le_bytes());
    bytes.extend(code);
    bytes.extend(note);
    bytes
}

const CODE: u64 = CODE_AT as u64;
/// Where the header of the note is.
const NOTE: usize = HEADER + SEGMENT;

/// One kernel runs in a process, and the tests of this file share theirs.
static ONE_KERNEL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    ONE_KERNEL.lock().unwrap_or_else(|held| held.into_inner())
}

fn options() -> Options {
    Options {
        memory: 1 << 20,
        map_range: 1 << 20,
        file_room: 0,
        command_line: "quiet loglevel=0".into(),
        processors: 1,
        folders: Vec::new(),
        first_files: Vec::new(),
        links: Vec::new(),
        served: Vec::new(),
        own_addresses: None,
        reaches: Vec::new(),
        on_fault: None,
    }
}

#[test]
fn fr48_a_kernel_is_entered_with_the_hosts_table_and_left_when_it_halts() {
    let _alone = alone();
    let image = sample();
    // Twice: leaving the kernel puts the host's thread back as it was, so it can enter again.
    for _ in 0..2 {
        let mut printed = Vec::new();
        let code = run(&image, &options(), &mut |text| printed.push(text.to_vec()))
            .expect("the kernel starts");
        assert_eq!(code, Ended::Halted(7), "the code the kernel halted with");
        assert_eq!(printed, [MESSAGE.to_vec(), b"quiet".to_vec()]);
    }
}

#[test]
fn fr48_a_kernel_with_nothing_to_run_waits_in_the_host_until_its_timer_runs_out() {
    let _alone = alone();
    // Asks for the timer 20 ms from now, waits for an interrupt, and halts with the word of
    // waiting interrupts.
    let waits = image_of(&[
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xbf, 0x00, 0x2d, 0x31, 0x01, // mov edi, 20_000_000
        0xff, 0x53, 0x48, // call [rbx + 72]: timer
        0xff, 0x53, 0x50, // call [rbx + 80]: idle
        0x48, 0x8b, 0x43, 0x38, // mov rax, [rbx + 56]: the word of waiting interrupts
        0x8b, 0x38, // mov edi, [rax]
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ]);
    let before = std::time::Instant::now();
    let ended = run(&waits, &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1), "the timer's interrupt waits");
    assert!(
        before.elapsed() >= std::time::Duration::from_millis(20),
        "the kernel waited for its timer: {:?}",
        before.elapsed()
    );
}

#[test]
fn fr48_a_timer_of_a_millisecond_goes_off_on_time_and_not_on_the_hosts_clock_tick() {
    let _alone = alone();
    // Asks for the timer a millisecond from now, waits for its interrupt and clears it, again
    // and again, reading the kernel's clock before the first and after the last, and halts with
    // the microseconds one round took on average. A host whose timed waits end on its clock's
    // tick (15.6 ms on Windows by default) would make each round a tick long.
    const ROUNDS: u32 = 200;
    const MILLISECOND: u32 = 1_000_000;
    let mut code: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x41, 0x54, // push r12
        0x41, 0x56, // push r14: the stack is 16 bytes aligned again
        0xff, 0x53, 0x40, // call [rbx + 64]: clock
        0x49, 0x89, 0xc6, // mov r14, rax
        0x41, 0xbc, // mov r12d, ROUNDS
    ];
    code.extend(ROUNDS.to_le_bytes());
    let round = code.len();
    code.push(0xbf); // mov edi, a millisecond
    code.extend(MILLISECOND.to_le_bytes());
    code.extend([
        0xff, 0x53, 0x48, // call [rbx + 72]: timer
        0xff, 0x53, 0x50, // call [rbx + 80]: idle
        0x48, 0x8b, 0x43, 0x38, // mov rax, [rbx + 56]: the word of waiting interrupts
        0x48, 0xc7, 0x00, 0, 0, 0, 0, // mov qword [rax], 0: taken
        0x41, 0xff, 0xcc, // dec r12d
        0x75, 0, // jnz round
    ]);
    let after = code.len();
    code[after - 1] = (round as isize - after as isize) as i8 as u8;
    code.extend([
        0xff, 0x53, 0x40, // call [rbx + 64]: clock
        0x4c, 0x29, 0xf0, // sub rax, r14: the nanoseconds of all rounds
        0x31, 0xd2, // xor edx, edx
        0xb9, // mov ecx, the nanoseconds in a microsecond of each round
    ]);
    code.extend((ROUNDS * 1000).to_le_bytes());
    code.extend([
        0x48, 0xf7, 0xf1, // div rcx
        0x89, 0xc7, // mov edi, eax
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ]);
    let Ended::Halted(round_micros) = run(&image_of(&code), &options(), &mut |_| {}).unwrap()
    else {
        panic!("the kernel's code faulted");
    };
    // Never before its time, and on average under a millisecond late.
    assert!(
        (1000..2000).contains(&round_micros),
        "a round of a 1 ms timer took {round_micros} µs on average over {ROUNDS} rounds"
    );
}

#[test]
fn fr48_a_processor_the_kernel_starts_runs_on_a_thread_of_its_own_and_interrupts_another() {
    let _alone = alone();
    // The first processor starts the second at `second`, halts with 99 if it could not, and
    // otherwise waits for an interrupt and halts with its word of waiting interrupts. The
    // second sends the first interrupt 4 and stops. The first can only wake if the second
    // ran, on a thread of its own, while the first waited.
    let mut first: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x35, 0, 0, 0, 0, // lea rsi, [rip + second]
        0xbf, 1, 0, 0, 0, // mov edi, 1
        0xff, 0x93, 208, 0, 0, 0, // call [rbx + 208]: processor_start
        0x48, 0x85, 0xc0, // test rax, rax
        0x75, 0x08, // jnz started
        0xbf, 99, 0, 0, 0, // mov edi, 99
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        // started:
        0xff, 0x53, 0x50, // call [rbx + 80]: idle
        0x48, 0x8b, 0x43, 0x38, // mov rax, [rbx + 56]: the words of waiting interrupts
        0x8b, 0x38, // mov edi, [rax]: the first processor's
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let second = first.len() as i32 - 11;
    first[7..11].copy_from_slice(&second.to_le_bytes());
    first.extend([
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x31, 0xff, // xor edi, edi
        0xbe, 4, 0, 0, 0, // mov esi, 4
        0xff, 0x93, 224, 0, 0, 0, // call [rbx + 224]: interrupt_send
        0xff, 0x93, 216, 0, 0, 0, // call [rbx + 216]: processor_stop
        0x0f, 0x0b, // ud2
    ]);
    let two = Options {
        processors: 2,
        ..options()
    };
    let ended = run(&image_of(&first), &two, &mut |_| {}).unwrap();
    assert_eq!(
        ended,
        Ended::Halted(4),
        "the second processor ran and interrupted the first"
    );
    // With one processor the kernel cannot start a second.
    let ended = run(&image_of(&first), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(99), "no second processor to start");
}

#[test]
fn fr48_the_kernels_clock_counts_nanoseconds_and_never_goes_back() {
    let _alone = alone();
    // Reads the clock, spins until it has moved on by a millisecond, and halts with 5. A
    // clock that stood still or went back would never let it halt.
    let spins = image_of(&[
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x41, 0x54, // push r12
        0x50, // push rax: the stack is 16 bytes aligned again
        0xff, 0x53, 0x40, // call [rbx + 64]: clock
        0x49, 0x89, 0xc4, // mov r12, rax
        0x49, 0x81, 0xc4, 0x40, 0x42, 0x0f, 0x00, // add r12, 1_000_000
        0xff, 0x53, 0x40, // again: call [rbx + 64]
        0x4c, 0x39, 0xe0, // cmp rax, r12
        0x72, 0xf8, // jb again
        0xbf, 0x05, 0x00, 0x00, 0x00, // mov edi, 5
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ]);
    let before = std::time::Instant::now();
    let ended = run(&spins, &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(5));
    assert!(before.elapsed() >= std::time::Duration::from_millis(1));
}

#[test]
fn nfr5_a_fault_in_the_kernels_code_is_reported_and_the_host_process_goes_on() {
    let _alone = alone();
    let mut printed = Vec::new();
    let mut output = |text: &[u8]| printed.push(text.to_vec());

    // An instruction that cannot run, after two that can.
    let stuck = image_of(&[0x90, 0x90, 0x0f, 0x0b]);
    let Ended::Faulted(fault) = run(&stuck, &options(), &mut output).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Instruction);
    assert_eq!(fault.at, CODE + 2, "where the instruction is in the image");
    assert_eq!(
        fault.to_string(),
        format!(
            "the kernel ran an instruction that cannot run at image offset {:#x}, stack pointer {:#x}{}",
            CODE + 2,
            fault.stack,
            fault.top.map(|top| format!(" holding {top:#x}")).unwrap_or_default()
        )
    );

    // A write to an address where nothing is: mov qword ptr [0x1000], 0.
    let astray = image_of(&[
        0x48, 0xc7, 0x04, 0x25, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]);
    let Ended::Faulted(fault) = run(&astray, &options(), &mut output).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Access);
    assert_eq!(fault.at, CODE);
    assert_eq!(fault.address, Some(0x1000));

    // The host's thread is as it was: a kernel that works still runs, and says so.
    let ended = run(&sample(), &options(), &mut output).unwrap();
    assert_eq!(ended, Ended::Halted(7));
    assert_eq!(printed, [MESSAGE.to_vec(), b"quiet".to_vec()]);
}

#[test]
fn nfr5_a_fault_on_one_processor_is_told_at_once_while_another_waits() {
    let _alone = alone();
    // The first processor starts the second at `second` and waits for an interrupt, which the
    // second never sends: its first instruction cannot run. Here the one that is told of the
    // fault wakes the first, which halts.
    let mut code: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x35, 0, 0, 0, 0, // lea rsi, [rip + second]
        0xbf, 1, 0, 0, 0, // mov edi, 1
        0xff, 0x93, 208, 0, 0, 0, // call [rbx + 208]: processor_start
        0xff, 0x53, 0x50, // call [rbx + 80]: idle
        0x31, 0xff, // xor edi, edi
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let second = code.len();
    code[7..11].copy_from_slice(&(second as i32 - 11).to_le_bytes());
    code.extend([0x0f, 0x0b]); // ud2

    static TOLD: std::sync::Mutex<Vec<dsx_kernel::fault::Fault>> =
        std::sync::Mutex::new(Vec::new());
    let two = Options {
        processors: 2,
        on_fault: Some(|fault| {
            TOLD.lock().unwrap().push(fault);
            give_input(b"wake");
        }),
        ..options()
    };
    let Ended::Faulted(fault) = run(&image_of(&code), &two, &mut |_| {}).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Instruction);
    assert_eq!(fault.at, CODE + second as u64);
    assert_eq!(*TOLD.lock().unwrap(), [fault], "told once");
}

#[test]
fn nfr5_a_fault_in_code_the_kernel_made_is_reported_too() {
    let _alone = alone();
    // Writes an instruction that cannot run into its memory, maps that page to be run where
    // its own mappings begin, and goes there.
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0x23, // mov r12, [rbx]: where its memory is
        0x66, 0x41, 0xc7, 0x84, 0x24, 0x40, 0x00, 0x08, 0x00, 0x0f,
        0x0b, // mov word [r12 + 0x80040], ud2
        0x48, 0x8b, 0x7b, 0x10, // mov rdi, [rbx + 16]: map_start
        0xbe, 1, 0, 0, 0, // mov esi, 1
        0xba, 0x00, 0x00, 0x08, 0x00, // mov edx, 0x80000
        0xb9, 5, 0, 0, 0, // mov ecx, 5: to be read and run
        0xff, 0x93, 184, 0, 0, 0, // call [rbx + 184]: kernel_map
        0x48, 0x8b, 0x43, 0x10, // mov rax, [rbx + 16]
        0x48, 0x83, 0xc0, 0x40, // add rax, 0x40
        0xff, 0xe0, // jmp rax
    ];
    let Ended::Faulted(fault) = run(&image_of(&code), &options(), &mut |_| {}).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(
        (fault.kind, fault.at, fault.made),
        (FaultKind::Instruction, 0x40, true)
    );
}

#[test]
fn nfr5_a_kernel_goes_on_after_a_touch_it_said_may_fail() {
    let _alone = alone();
    let code = [
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x3d, 20, 0, 0, 0, // lea rdi, [rip + touch]
        0x48, 0x8d, 0x35, 20, 0, 0, 0, // lea rsi, [rip + after]
        0x48, 0x8d, 0x15, 21, 0, 0, 0, // lea rdx, [rip + failed]
        0xff, 0x93, 64, 1, 0, 0, // call [rbx + 320]: fault_continue
        0x8b, 0x04, 0x25, 0x00, 0x10, 0x00, 0x00, // touch: mov eax, [0x1000]
        0xbf, 98, 0, 0, 0, // after: mov edi, 98
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0xbf, 8, 0, 0, 0, // failed: mov edi, 8
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(8));

    // The same touch outside of what the kernel named is a fault, also in the next kernel.
    let mut outside = code;
    outside[14] = 13; // `after` is `touch` itself: the stretch is empty
    for code in [&outside[..], &code[31..]] {
        let Ended::Faulted(fault) = run(&image_of(code), &options(), &mut |_| {}).unwrap() else {
            panic!("the kernel faulted");
        };
        assert_eq!(fault.kind, FaultKind::Access);
    }
}

/// Room after the code for a stack of the image's own.
const OWN_STACK: usize = 65536;

/// The host writes what it knows of a touch on the stack the touch was made on. A kernel that
/// went on when that was longer than the stack would have lost what is below it.
#[cfg(windows)]
#[test]
fn nfr5_a_kernel_does_not_go_on_when_the_hosts_report_went_past_its_stack() {
    let _alone = alone();
    let ended = |stack: [u8; 2]| {
        let mut code = vec![
            0x48, 0x89, 0xfb, // mov rbx, rdi
            0x48, 0x8b, 0x23, // mov rsp, [rbx]: where its memory is
            0x48, 0x81, 0xc4, stack[0], stack[1], 0, 0, // add rsp, stack
            0x48, 0x8d, 0x3d, 20, 0, 0, 0, // lea rdi, [rip + touch]
            0x48, 0x8d, 0x35, 20, 0, 0, 0, // lea rsi, [rip + after]
            0x48, 0x8d, 0x15, 21, 0, 0, 0, // lea rdx, [rip + failed]
            0xff, 0x93, 64, 1, 0, 0, // call [rbx + 320]: fault_continue
            0x8b, 0x04, 0x25, 0x00, 0x10, 0x00, 0x00, // touch: mov eax, [0x1000]
            0xbf, 98, 0, 0, 0, // after: mov edi, 98
            0xff, 0x53, 0x30, // call [rbx + 48]: halt
            0xbf, 8, 0, 0, 0, // failed: mov edi, 8
            0xff, 0x53, 0x30, // call [rbx + 48]: halt
            0x0f, 0x0b, // ud2
        ];
        code.resize(OWN_STACK, 0);
        run(&image_of(&code), &options(), &mut |_| {}).unwrap()
    };
    // 2 KiB above the end of a stack, which is less than any report takes, and all 16 above it.
    let Ended::Faulted(fault) = ended([0x00, 0x88]) else {
        panic!("the kernel went on");
    };
    assert_eq!(fault.kind, FaultKind::Stack);
    assert_eq!(ended([0xf0, 0xbf]), Ended::Halted(8));
}

/// What a kernel allocates it has made ready, and its touch then is no fault at all.
#[cfg(windows)]
#[test]
fn nfr1_the_kernel_has_memory_made_ready_and_sees_that_it_is() {
    let _alone = alone();
    // Looks at the bit of the part at 0x80000 of its memory, has a page there made ready, and
    // halts with the bit after, and the bit before in the next byte.
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0xa3, 0xf8, 0x01, 0, 0, // mov r12, [rbx + 504]: memory_ready
        0x45, 0x0f, 0xb6, 0x6c, 0x24, 1, // movzx r13d, byte [r12 + 1]: parts 8 to 15
        0xbf, 0x00, 0x00, 0x08, 0x00, // mov edi, 0x80000
        0xbe, 0x00, 0x10, 0x00, 0x00, // mov esi, 0x1000
        0xff, 0x93, 0x00, 0x02, 0, 0, // call [rbx + 512]: memory_commit
        0x41, 0x0f, 0xb6, 0x7c, 0x24, 1, // movzx edi, byte [r12 + 1]
        0x41, 0xc1, 0xe5, 8, // shl r13d, 8
        0x44, 0x09, 0xef, // or edi, r13d
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1));
}

#[test]
fn fr48_a_kernel_on_a_stack_of_its_own_calls_the_host_and_is_left_from_there() {
    let _alone = alone();
    // Moves to a stack inside its own image, as the kernel does for its first task, and
    // halts with 9 from there.
    let mut code = vec![
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x25, 0xde, 0xff, 0x00, 0x00, // lea rsp, [rip + 65502]: 16 bytes aligned
        0xbf, 0x09, 0x00, 0x00, 0x00, // mov edi, 9
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    code.resize(OWN_STACK, 0);
    for _ in 0..2 {
        let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
        assert_eq!(ended, Ended::Halted(9));
    }
}

#[test]
fn nfr5_a_fault_on_a_stack_of_the_kernels_own_is_still_reported() {
    let _alone = alone();
    let mut code = vec![
        0x48, 0x8d, 0x25, 0xe9, 0xff, 0x00, 0x00, // lea rsp, [rip + 65513]
        0x0f, 0x0b, // ud2
    ];
    code.resize(OWN_STACK, 0);
    let Ended::Faulted(fault) = run(&image_of(&code), &options(), &mut |_| {}).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Instruction);
    assert_eq!(fault.at, CODE + 7);

    // And the host's thread is as it was.
    let ended = run(&sample(), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(7));
}

#[test]
fn nfr1_memory_the_kernel_frees_goes_back_to_the_host() {
    let _alone = alone();
    // Writes 8 at 0x80000 of its memory and at 0x90000, frees 64 KiB from the first, and halts
    // with the answer, 1, and what it then reads at both: 1 + 0 + 8.
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0x23, // mov r12, [rbx]: where its memory is
        0x41, 0xc6, 0x84, 0x24, 0x00, 0x00, 0x08, 0x00, 8, // mov byte [r12 + 0x80000], 8
        0x41, 0xc6, 0x84, 0x24, 0x00, 0x00, 0x09, 0x00, 8, // mov byte [r12 + 0x90000], 8
        0xbf, 0x00, 0x00, 0x08, 0x00, // mov edi, 0x80000
        0xbe, 0x00, 0x00, 0x01, 0x00, // mov esi, 0x10000
        0xff, 0x93, 0xb0, 0x01, 0x00, 0x00, // call [rbx + 432]: memory_free
        0x41, 0x02, 0x84, 0x24, 0x00, 0x00, 0x08, 0x00, // add al, [r12 + 0x80000]
        0x41, 0x02, 0x84, 0x24, 0x00, 0x00, 0x09, 0x00, // add al, [r12 + 0x90000]
        0x0f, 0xb6, 0xf8, // movzx edi, al
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(9));
}

#[test]
fn nfr1_the_host_writes_to_memory_the_kernel_has_not_touched() {
    let _alone = alone();
    // Has the host fill 256 KiB at 0x40000 of its memory with random bytes, which nobody has
    // touched, and halts with 1 if the host did and the last 8 are not zeros.
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0x23, // mov r12, [rbx]: where its memory is
        0x49, 0x8d, 0xbc, 0x24, 0x00, 0x00, 0x04, 0x00, // lea rdi, [r12 + 0x40000]
        0xbe, 0x00, 0x80, 0x00, 0x00, // mov esi, 0x8000
        0xff, 0x93, 0xb8, 0x01, 0x00, 0x00, // call [rbx + 440]: random
        0x31, 0xff, // xor edi, edi
        0x49, 0x83, 0xbc, 0x24, 0xf8, 0xff, 0x07, 0x00, 0x00, // cmp qword [r12 + 0x7fff8], 0
        0x40, 0x0f, 0x95, 0xc7, // setne dil
        0x21, 0xc7, // and edi, eax
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1));
}

#[test]
fn fr48_the_kernels_random_numbers_begin_with_the_hosts() {
    let _alone = alone();
    // Asks for two words on its stack, and halts with 1 if it got them and they differ from
    // each other and from what was there.
    let code = [
        0x48, 0x83, 0xec, 0x18, // sub rsp, 24
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0xc7, 0x04, 0x24, 0x00, 0x00, 0x00, 0x00, // mov qword [rsp], 0
        0x48, 0xc7, 0x44, 0x24, 0x08, 0x00, 0x00, 0x00, 0x00, // mov qword [rsp + 8], 0
        0x48, 0x89, 0xe7, // mov rdi, rsp
        0xbe, 0x02, 0x00, 0x00, 0x00, // mov esi, 2
        0xff, 0x93, 0xb8, 0x01, 0x00, 0x00, // call [rbx + 440]: random
        0x31, 0xff, // xor edi, edi
        0x48, 0x8b, 0x0c, 0x24, // mov rcx, [rsp]
        0x48, 0x85, 0xc9, // test rcx, rcx
        0x74, 0x09, // jz out
        0x48, 0x3b, 0x4c, 0x24, 0x08, // cmp rcx, [rsp + 8]
        0x74, 0x02, // jz out
        0x89, 0xc7, // mov edi, eax
        0xff, 0x53, 0x30, // out: call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1));
}

#[test]
fn fr48_the_kernel_finds_the_guests_first_files_in_its_memory() {
    let _alone = alone();
    // Prints the bytes the table says are the first files, and halts with 7.
    let code = [
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8b, 0x3b, // mov rdi, [rbx]: where the kernel's memory is
        0x48, 0x03, 0xbb, 0xd8, 0x01, 0x00, 0x00, // add rdi, [rbx + 472]: first_files
        0x48, 0x8b, 0xb3, 0xe0, 0x01, 0x00, 0x00, // mov rsi, [rbx + 480]: first_files_size
        0xff, 0x53, 0x28, // call [rbx + 40]: print
        0xbf, 0x07, 0x00, 0x00, 0x00, // mov edi, 7
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    // More than a page, and not a whole number of them.
    let files: Vec<u8> = (0..5000u32).map(|at| (at % 251) as u8).collect();
    let options = Options {
        first_files: files.clone(),
        links: Vec::new(),
        ..options()
    };
    let mut printed = Vec::new();
    let ended = run(&image_of(&code), &options, &mut |text| {
        printed.extend_from_slice(text)
    });
    assert_eq!(ended.unwrap(), Ended::Halted(7));
    assert!(printed == files, "the files are in the kernel's memory");
}

#[test]
fn nfr1_the_kernel_has_all_its_memory_from_the_start() {
    let _alone = alone();
    // Prints the table's word that says where the first files are, and halts with 7.
    let code = [
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0xbb, 0xd8, 0x01, 0x00, 0x00, // lea rdi, [rbx + 472]: first_files
        0xbe, 0x08, 0x00, 0x00, 0x00, // mov esi, 8
        0xff, 0x53, 0x28, // call [rbx + 40]: print
        0xbf, 0x07, 0x00, 0x00, 0x00, // mov edi, 7
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    // It takes up no part of its memory later: the first files are at the end of all of it.
    for (memory, end) in [(4usize << 30, 4u64 << 30), (1 << 29, 1 << 29)] {
        let options = Options {
            memory,
            first_files: vec![1; 5000],
            links: Vec::new(),
            ..options()
        };
        let mut printed = Vec::new();
        let ended = run(&image_of(&code), &options, &mut |text| {
            printed.extend_from_slice(text)
        });
        assert_eq!(ended.unwrap(), Ended::Halted(7));
        assert_eq!(printed, (end - 8192).to_le_bytes());
    }
}

#[test]
fn nfr1_a_running_kernel_keeps_no_copy_of_the_files_it_started_from() {
    let _alone = alone();
    const LARGE: usize = 4 << 20;
    let before = TAKEN.load(Ordering::Relaxed);
    let mut file = sample();
    // As the symbols at the end of a kernel's file: read with it, and not part of the kernel.
    file.resize(LARGE, 0);
    let options = Options {
        memory: 16 << 20,
        first_files: vec![1; LARGE],
        ..options()
    };
    let mut while_it_ran = None;
    let ended = run_with(
        file,
        options,
        &mut |_| while_it_ran = Some(TAKEN.load(Ordering::Relaxed)),
        &Recorded::new(),
    );
    assert_eq!(ended.unwrap(), Ended::Halted(7));
    let kept = while_it_ran.unwrap().saturating_sub(before);
    assert!(
        kept < LARGE / 2,
        "{kept} bytes are kept while the kernel runs"
    );
}

/// Opens an address space, maps two pages at 0x400000 from 0x3000 to read and write, unmaps
/// the second, closes the space if `close`, and halts with the space's number.
fn space_user(close: bool) -> Vec<u8> {
    let mut code = vec![
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xff, 0x53, 0x58, // call [rbx + 88]: space_open
        0x49, 0x89, 0xc4, // mov r12, rax
        0x4c, 0x89, 0xe7, // mov rdi, r12
        0xbe, 0x00, 0x00, 0x40, 0x00, // mov esi, 0x400000
        0xba, 0x02, 0x00, 0x00, 0x00, // mov edx, 2
        0xb9, 0x00, 0x30, 0x00, 0x00, // mov ecx, 0x3000
        0x41, 0xb8, 0x03, 0x00, 0x00, 0x00, // mov r8d, 3
        0xff, 0x53, 0x68, // call [rbx + 104]: space_map
        0x4c, 0x89, 0xe7, // mov rdi, r12
        0xbe, 0x00, 0x10, 0x40, 0x00, // mov esi, 0x401000
        0xba, 0x01, 0x00, 0x00, 0x00, // mov edx, 1
        0xff, 0x53, 0x70, // call [rbx + 112]: space_unmap
    ];
    if close {
        code.extend([
            0x4c, 0x89, 0xe7, // mov rdi, r12
            0xff, 0x53, 0x60, // call [rbx + 96]: space_close
        ]);
    }
    code.extend([
        0x44, 0x89, 0xe7, // mov edi, r12d
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ]);
    code
}

#[test]
fn fr48_the_kernel_tells_its_host_of_an_address_space_and_its_pages() {
    let _alone = alone();
    let spaces = Recorded::new();
    let ended = run_with(
        image_of(&space_user(false)),
        options(),
        &mut |_| {},
        &spaces,
    );
    // The kernel's number for a space is never 0, which says "none" to it.
    let Ended::Halted(named) = ended.unwrap() else {
        panic!("the kernel halts");
    };
    assert_ne!(named, 0);
    let [space] = spaces.open_now()[..] else {
        panic!("one space is open");
    };
    assert_eq!(
        spaces.pages(space).unwrap(),
        [(
            0x40_0000,
            Page {
                at: 0x3000,
                access: Access::READ_WRITE
            }
        )]
    );

    // A space the kernel closed is gone, and the next one is another.
    let ended = run_with(image_of(&space_user(true)), options(), &mut |_| {}, &spaces);
    assert!(matches!(ended.unwrap(), Ended::Halted(code) if code != 0));
    assert_eq!(spaces.open_now(), [space]);
    assert_eq!(spaces.made(), 2);
}

/// Opens a space and a thread in it, runs the thread once with registers of its own to set,
/// closes the thread, and halts with why the thread left plus the system call it left for.
fn thread_user() -> Vec<u8> {
    vec![
        0x48, 0x81, 0xec, 0xd8, 0x00, 0x00, 0x00, // sub rsp, 216
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xff, 0x53, 0x58, // call [rbx + 88]: space_open
        0x48, 0x89, 0xc7, // mov rdi, rax
        0xff, 0x53, 0x78, // call [rbx + 120]: guest_open
        0x49, 0x89, 0xc4, // mov r12, rax
        0x4c, 0x89, 0xe7, // mov rdi, r12
        0x48, 0x89, 0xe6, // mov rsi, rsp: the registers
        0xba, 0x01, 0x00, 0x00, 0x00, // mov edx, 1: set
        0x48, 0x8d, 0x8c, 0x24, 0xb8, 0x00, 0x00, 0x00, // lea rcx, [rsp + 184]: why it left
        0xff, 0x93, 0x88, 0x00, 0x00, 0x00, // call [rbx + 136]: guest_run
        0x4c, 0x89, 0xe7, // mov rdi, r12
        0xff, 0x93, 0x80, 0x00, 0x00, 0x00, // call [rbx + 128]: guest_close
        0x8b, 0x7c, 0x24, 0x78, // mov edi, [rsp + 120]: orig_ax
        0x03, 0xbc, 0x24, 0xb8, 0x00, 0x00, 0x00, // add edi, [rsp + 184]: the reason
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ]
}

/// A host whose one thread leaves for system call 60 as soon as it runs.
#[derive(Default)]
struct OneCall {
    spaces: Recorded,
    seen: std::sync::Mutex<Vec<String>>,
}

impl OneCall {
    fn saw(&self, what: String) {
        self.seen.lock().unwrap().push(what);
    }
}

impl Spaces for OneCall {
    fn begin(&self, _memory: &Arc<Pool>) {}
    fn addresses(&self) -> (u64, u64) {
        WHOLE
    }
    fn open(&self, queue_at: u64, queue_pages: u64) -> Option<u64> {
        self.spaces.open(queue_at, queue_pages)
    }
    fn interrupt(&self, _processor: usize) {}
    fn close(&self, space: u64, shared: bool) {
        self.spaces.close(space, shared)
    }
    fn map(&self, space: u64, guest: u64, pages: u64, at: u64, access: Access) {
        self.spaces.map(space, guest, pages, at, access)
    }
    fn unmap(&self, space: u64, guest: u64, pages: u64) {
        self.spaces.unmap(space, guest, pages)
    }
    fn settle(&self, _space: u64) {}
    fn forget_file(&self, _file: u32) {}

    fn thread_open(&self, space: u64) -> Option<u64> {
        self.saw(format!("open in {space}"));
        Some(0)
    }
    fn thread_close(&self, thread: u64) {
        self.saw(format!("close {thread}"));
    }
    fn run(
        &self,
        _processor: usize,
        thread: u64,
        registers: &mut Registers,
        set: bool,
        _waiting: &AtomicU64,
    ) -> Left {
        self.saw(format!("run {thread} set {set}"));
        registers[ORIG_AX] = 60;
        Left::Syscall
    }
    fn registers(&self, _thread: u64, _registers: &mut Registers) -> bool {
        false
    }
    fn extended(&self, thread: u64, at: u64, capacity: u64) -> Option<(u64, u64)> {
        self.saw(format!("extended of {thread} at {at:#x} in {capacity:#x}"));
        Some((40, 3))
    }
    fn set_extended(&self, thread: u64, at: u64, len: u64) -> bool {
        self.saw(format!("extended of {thread} from {at:#x} of {len}"));
        true
    }
}

/// Asks for the extended state of the kernel's thread 1, gives it back as it came, and halts
/// with the area's length, plus whether it was taken, plus the parts it has.
fn extended_user() -> Vec<u8> {
    vec![
        0x48, 0x83, 0xec, 0x18, // sub rsp, 24
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xbf, 0x01, 0x00, 0x00, 0x00, // mov edi, 1: the thread
        0xbe, 0x00, 0x30, 0x00, 0x00, // mov esi, 0x3000: where in the kernel's memory
        0xba, 0x00, 0x20, 0x00, 0x00, // mov edx, 0x2000: how much is free there
        0x48, 0x89, 0xe1, // mov rcx, rsp: the parts
        0xff, 0x93, 0xa8, 0x00, 0x00, 0x00, // call [rbx + 168]: guest_extended
        0x49, 0x89, 0xc4, // mov r12, rax
        0xbf, 0x01, 0x00, 0x00, 0x00, // mov edi, 1
        0xbe, 0x00, 0x30, 0x00, 0x00, // mov esi, 0x3000
        0x4c, 0x89, 0xe2, // mov rdx, r12
        0xff, 0x93, 0xb0, 0x00, 0x00, 0x00, // call [rbx + 176]: guest_set_extended
        0x41, 0x01, 0xc4, // add r12d, eax
        0x44, 0x03, 0x24, 0x24, // add r12d, [rsp]
        0x44, 0x89, 0xe7, // mov edi, r12d
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ]
}

#[test]
fn fr48_the_kernel_reads_and_replaces_a_threads_extended_state_through_its_host() {
    let _alone = alone();
    let host = OneCall::default();
    let ended = run_with(image_of(&extended_user()), options(), &mut |_| {}, &host);
    // 40 bytes, taken, parts 3.
    assert_eq!(ended.unwrap(), Ended::Halted(44));
    // The kernel's thread 1 is the host's thread 0.
    assert_eq!(
        *host.seen.lock().unwrap(),
        [
            "extended of 0 at 0x3000 in 0x2000".to_string(),
            "extended of 0 from 0x3000 of 40".to_string()
        ]
    );
}

#[test]
fn fr48_the_kernel_has_its_host_run_a_thread_and_hears_why_it_left() {
    let _alone = alone();
    let host = OneCall::default();
    let ended = run_with(image_of(&thread_user()), options(), &mut |_| {}, &host);
    // 60 for the call, and 1 for "it left for a system call".
    assert_eq!(ended.unwrap(), Ended::Halted(61));
    let space = host.spaces.open_now()[0];
    // The host's own number of a thread may be 0; the kernel's never is.
    assert_eq!(
        *host.seen.lock().unwrap(),
        [
            format!("open in {space}"),
            "run 0 set true".to_string(),
            "close 0".to_string()
        ]
    );
}

#[test]
fn fr48_a_host_that_holds_no_processes_gives_the_kernel_no_address_space() {
    let _alone = alone();
    let ended = run(&image_of(&space_user(true)), &options(), &mut |_| {});
    assert_eq!(ended.unwrap(), Ended::Halted(0));
}

#[test]
fn nfr5_a_kernel_that_cannot_be_started_is_an_error_with_the_reason() {
    let _alone = alone();
    let image = sample();
    let mut nothing = |_: &[u8]| panic!("nothing ran, so nothing is printed");

    let small = Options {
        memory: 4096,
        ..options()
    };
    assert_eq!(
        run(&image, &small, &mut nothing).unwrap_err().to_string(),
        "the kernel's image and its first files take 4096 bytes and its memory is only 4096"
    );

    let full = Options {
        first_files: vec![0; (1 << 20) - 4096],
        links: Vec::new(),
        ..options()
    };
    assert!(matches!(
        run(&image, &full, &mut nothing),
        Err(StartError::TooLittleMemory { .. })
    ));

    let split = Options {
        command_line: "a\0b".into(),
        ..options()
    };
    assert!(matches!(
        run(&image, &split, &mut nothing),
        Err(StartError::CommandLine)
    ));

    let ragged = Options {
        memory: (1 << 20) + 1,
        ..options()
    };
    assert!(matches!(
        run(&image, &ragged, &mut nothing),
        Err(StartError::Memory(_))
    ));

    assert!(matches!(
        run(&image[..40], &options(), &mut nothing),
        Err(StartError::Image(ImageError::Truncated("header")))
    ));

    // One that does not say where its memory must begin, as a kernel built before it said so.
    let mut silent = image.clone();
    silent[NOTE..NOTE + 4].copy_from_slice(&0u32.to_le_bytes());
    assert!(matches!(
        run(&silent, &options(), &mut nothing),
        Err(StartError::Image(ImageError::NoBlock))
    ));
}

#[test]
fn fr51_a_kernels_memory_begins_at_a_multiple_of_what_its_image_says() {
    let _alone = alone();
    // Prints the table's first word, where the kernel's memory begins, and halts with 7.
    let code = [
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xbe, 0x08, 0x00, 0x00, 0x00, // mov esi, 8
        0xff, 0x53, 0x28, // call [rbx + 40]: print
        0xbf, 0x07, 0x00, 0x00, 0x00, // mov edi, 7
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let mut printed = Vec::new();
    let ended = run(&image_of(&code), &options(), &mut |text| {
        printed.extend_from_slice(text)
    });
    assert_eq!(ended.unwrap(), Ended::Halted(7));
    let base = u64::from_le_bytes(printed.try_into().unwrap());
    assert_eq!(base % (1 << 20), 0, "the memory begins at {base:#x}");
}

#[test]
fn fr48_a_second_kernel_in_the_same_process_is_refused_while_one_runs() {
    let _alone = alone();
    let image = sample();
    let mut refused = None;
    let ended = run(&image, &options(), &mut |_| {
        // The first kernel is printing, so it is running: a second cannot start now.
        refused.get_or_insert_with(|| run(&image, &options(), &mut |_| {}));
    })
    .unwrap();
    assert_eq!(ended, Ended::Halted(7));
    assert!(matches!(refused, Some(Err(StartError::AlreadyRunning))));
}

#[test]
fn fr46_bytes_the_host_gives_the_console_reach_the_kernel_through_an_interrupt() {
    let _alone = alone();
    // The kernel prints "ready", then waits for an interrupt, takes what input waits, and
    // waits again while none does. It prints what it took and halts with 7. The bytes are
    // given while it runs, from its output, so the kernel can only print them if the host
    // woke it for them.
    let mut code: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x83, 0xec, 0x20, // sub rsp, 32
        0x48, 0x8d, 0x3d, 0, 0, 0, 0, // lea rdi, [rip + ready]
        0xbe, 6, 0, 0, 0, // mov esi, 6
        0xff, 0x53, 0x28, // call [rbx + 40]: print
        // again:
        0xff, 0x53, 0x50, // call [rbx + 80]: idle
        0x48, 0x8b, 0x43, 0x38, // mov rax, [rbx + 56]: the words of waiting interrupts
        0x48, 0xc7, 0x00, 0, 0, 0, 0, // mov qword [rax], 0: taken
        0x48, 0x89, 0xe7, // mov rdi, rsp
        0xbe, 32, 0, 0, 0, // mov esi, 32
        0xff, 0x93, 232, 0, 0, 0, // call [rbx + 232]: input
        0x48, 0x85, 0xc0, // test rax, rax
        0x74, 0xdf, // jz again
        0x48, 0x89, 0xe7, // mov rdi, rsp
        0x48, 0x89, 0xc6, // mov rsi, rax
        0xff, 0x53, 0x28, // call [rbx + 40]: print
        0xbf, 7, 0, 0, 0, // mov edi, 7
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let ready = code.len() as i32 - 15;
    code[11..15].copy_from_slice(&ready.to_le_bytes());
    code.extend(b"ready\n");
    let mut shown = Vec::new();
    let ended = run(&image_of(&code), &options(), &mut |text| {
        shown.extend_from_slice(text);
        if shown.ends_with(b"ready\n") {
            give_input(b"typed");
        }
    })
    .unwrap();
    assert_eq!(ended, Ended::Halted(7));
    assert_eq!(shown, b"ready\ntyped");
}

/// A machine's power button reaches a kernel that has nothing to do, and one that has not
/// started when it is pressed.
#[test]
fn fr2_a_kernel_hears_that_it_is_to_power_off() {
    let _alone = alone();
    let mut code = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi: the table
        0x48, 0x83, 0xec, 0x20, // sub rsp, 32
        0x48, 0x8d, 0x3d, 0, 0, 0, 0, // lea rdi, [rip + ready]
        0xbe, 6, 0, 0, 0, // mov esi, 6
        0xff, 0x53, 0x28, // call [rbx + 40]: print
        // again:
        0xff, 0x53, 0x50, // call [rbx + 80]: idle
        0x48, 0x8b, 0x43, 0x38, // mov rax, [rbx + 56]: the words of waiting interrupts
        0xf7, 0x00, 0x80, 0, 0, 0, // test dword [rax], 128
        0x74, 0xf1, // jz again
        0xbf, 7, 0, 0, 0, // mov edi, 7
        0xff, 0x53, 0x30, // call [rbx + 48]: halt
        0x0f, 0x0b, // ud2
    ];
    let ready = code.len() as i32 - 15;
    code[11..15].copy_from_slice(&ready.to_le_bytes());
    code.extend(b"ready\n");
    for before in [false, true] {
        if before {
            ask_power_off();
        }
        let ended = run(&image_of(&code), &options(), &mut |_| {
            if !before {
                ask_power_off();
            }
        })
        .unwrap();
        assert_eq!(ended, Ended::Halted(7));
    }
}
