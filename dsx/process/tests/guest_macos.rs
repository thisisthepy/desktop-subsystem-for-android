//! A guest program on a Mac: the kernel's process enters the macOS kernel image, the kernel runs
//! the program as its first, and the program runs in a host process of its own, in a
//! compartment of Hypervisor.framework, whose calls reach the kernel.
//!
//! The Mac's pages are 16 KiB and the guest's are 4 KiB. The program is built as an app's
//! native code aligned to 4 KiB is: its code and its data are two segments 4 KiB apart in the
//! same 16 KiB, one to be run and one to be written. It finds the page size the kernel told it
//! (`AT_PAGESZ`) to be 4096, writes and reads its data, says so, and ends with status 7. A
//! kernel that gave it 16 KiB pages could not load it at all, which is what Android's 16 KB
//! backcompat mode exists for; this kernel needs no such mode.
//!
//! It needs a Mac with Apple silicon whose hypervisor makes compartments (GitHub's runners have
//! none), the macOS kernel image (the "core-kernel-macos-image" artifact of the core kernel
//! test, built with DSX_KERNEL_HOST=macos), and the kernel's programs signed with the
//! hypervisor's entitlement, so it runs only when asked for:
//!
//! ```text
//! cargo build --release -p dsx-process --bin dsx-process-kernel --bin dsx-process-host
//! for p in dsx-process-kernel dsx-process-host; do
//!     codesign --force --sign - --options runtime \
//!         --entitlements ../subsystems/dsa/host/platform/macos/packaging/dsa-kernel.entitlements \
//!         target/release/$p
//! done
//! DSX_TEST_KERNEL_IMAGE=<vmlinux> DSX_TEST_PROCESS_KERNEL=$PWD/target/release/dsx-process-kernel \
//!     cargo test -p dsx-process --test guest_macos -- --ignored --nocapture
//! ```
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

mod first_files;

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// What the program writes before it ends.
const SAID: &[u8] = b"fr48: a 4 KiB program runs on a Mac with 4096-byte pages\n";

/// The status the program ends with, which the kernel reports when its first program ends.
const STATUS: u8 = 7;

/// Where the program's code is: a 4 KiB boundary that is no 16 KiB boundary.
const CODE_AT: u64 = 0x40_1000;
/// Where its data is: the next 4 KiB, in the same 16 KiB as the code.
const DATA_AT: u64 = 0x40_2000;
/// The ELF header and the two program headers.
const HEADERS: u64 = 64 + 2 * 56;

/// The program's code, ARM64, from its entry: it finds `AT_PAGESZ` past the arguments and the
/// environment on its stack, ends with status 1 unless it is 4096, writes 0x5a to its data and
/// reads it back, writes [`SAID`] and ends with [`STATUS`].
fn code() -> Vec<u8> {
    let words: [u32; 30] = [
        0x9100_03e9,                              // mov x9, sp
        0xf940_012a,                              // ldr x10, [x9]            argc
        0x9100_094a, // add x10, x10, #2         argc, its pointers and their end
        0x8b0a_0d29, // add x9, x9, x10, lsl #3  the environment
        0xf840_852b, // 1: ldr x11, [x9], #8
        0xb5ff_ffeb, // cbnz x11, 1b             past its end
        0xa8c1_312b, // 2: ldp x11, x12, [x9], #16
        0xb400_028b, // cbz x11, fail            no AT_PAGESZ
        0xf100_197f, // cmp x11, #6              AT_PAGESZ
        0x54ff_ffa1, // b.ne 2b
        0xf140_059f, // cmp x12, #4096
        0x5400_0201, // b.ne fail
        0xd2a0_080d, // movz x13, #0x40, lsl #16
        0xf284_000d, // movk x13, #0x2000        DATA_AT
        0x5280_0b4e, // mov w14, #0x5a
        0x3900_01ae, // strb w14, [x13]
        0x3940_01af, // ldrb w15, [x13]
        0x7101_69ff, // cmp w15, #0x5a
        0x5400_0121, // b.ne fail
        0xd280_0020, // mov x0, #1
        0x1000_0141, // adr x1, said
        0xd280_0002 | ((SAID.len() as u32) << 5), // mov x2, #length
        0xd280_0808, // mov x8, #64              write
        0xd400_0001, // svc #0
        0xd280_0000 | (u32::from(STATUS) << 5), // mov x0, #STATUS
        0xd280_0bc8, // mov x8, #94              exit_group
        0xd400_0001, // svc #0
        0xd280_0020, // fail: mov x0, #1
        0xd280_0bc8, // mov x8, #94
        0xd400_0001, // svc #0
    ];
    let mut code: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    code.extend(SAID);
    code
}

/// One program header: a `PT_LOAD` of `flags` from file offset `offset` at `at`, `len` bytes.
fn load(elf: &mut Vec<u8>, flags: u32, offset: u64, at: u64, len: u64) {
    elf.extend(1u32.to_le_bytes());
    elf.extend(flags.to_le_bytes());
    elf.extend(offset.to_le_bytes());
    elf.extend(at.to_le_bytes());
    elf.extend(at.to_le_bytes());
    elf.extend(len.to_le_bytes());
    elf.extend(len.to_le_bytes());
    elf.extend(0x1000u64.to_le_bytes()); // aligned to 4 KiB, as such an app is
}

/// A static ARM64 program whose code and data are 4 KiB apart in one 16 KiB.
fn program() -> Vec<u8> {
    let code = code();
    let code_len = HEADERS + code.len() as u64;
    let mut elf = Vec::new();
    elf.extend(b"\x7fELF\x02\x01\x01\0");
    elf.extend([0u8; 8]);
    elf.extend(2u16.to_le_bytes()); // ET_EXEC
    elf.extend(183u16.to_le_bytes()); // EM_AARCH64
    elf.extend(1u32.to_le_bytes());
    elf.extend((CODE_AT + HEADERS).to_le_bytes()); // entry
    elf.extend(64u64.to_le_bytes()); // program headers
    elf.extend(0u64.to_le_bytes()); // section headers
    elf.extend(0u32.to_le_bytes());
    elf.extend(64u16.to_le_bytes());
    elf.extend(56u16.to_le_bytes());
    elf.extend(2u16.to_le_bytes());
    elf.extend(64u16.to_le_bytes());
    elf.extend(0u16.to_le_bytes());
    elf.extend(0u16.to_le_bytes());
    load(&mut elf, 5, 0, CODE_AT, code_len); // to read and run
    load(&mut elf, 6, 0x1000, DATA_AT, 16); // to read and write
    assert_eq!(elf.len() as u64, HEADERS);
    elf.extend(code);
    elf.resize(0x1000, 0);
    elf.extend([0u8; 16]);
    elf
}

#[test]
fn fr48_the_program_is_two_segments_4_kib_apart_in_one_16_kib() {
    let elf = program();
    assert_eq!(CODE_AT % 0x1000, 0);
    assert_ne!(CODE_AT % 0x4000, 0, "the code is at no 16 KiB boundary");
    assert_eq!(
        CODE_AT / 0x4000,
        DATA_AT / 0x4000,
        "code and data share 16 KiB"
    );
    assert_eq!(elf.len(), 0x1000 + 16);
    // The `adr` of the line reaches the line, which follows the thirty words of code.
    assert_eq!(&elf[HEADERS as usize + 30 * 4..][..SAID.len()], SAID);
}

#[test]
#[ignore = "needs a Mac whose hypervisor makes compartments, the macOS kernel image and the signed kernel's programs (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr48_a_guest_process_on_a_mac_has_4096_byte_pages_and_runs_4_kib_aligned_code() {
    let image = std::env::var_os("DSX_TEST_KERNEL_IMAGE").expect("DSX_TEST_KERNEL_IMAGE");
    let kernel = std::env::var_os("DSX_TEST_PROCESS_KERNEL").expect("DSX_TEST_PROCESS_KERNEL");
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("guest-macos");
    std::fs::create_dir_all(&folder).unwrap();
    let files = folder.join("first.cpio");
    std::fs::write(&files, first_files::with_init(&program())).unwrap();

    let mut run = Command::new(kernel)
        .arg("--first-files")
        .arg(&files)
        .arg(image)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the kernel's process did not start");
    let pid = run.id() as libc::pid_t;
    let (mut out, mut errors) = (run.stdout.take().unwrap(), run.stderr.take().unwrap());
    let (send, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut said = Vec::new();
        let _ = out.read_to_end(&mut said);
        let mut told = Vec::new();
        let _ = errors.read_to_end(&mut told);
        let _ = send.send((said, told, run.wait()));
    });
    let (said, told, status) = match ended.recv_timeout(Duration::from_secs(120)) {
        Ok(ended) => ended,
        Err(_) => {
            // SAFETY: plain values; the process is this test's child, not waited for yet.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            ended.recv().unwrap()
        }
    };
    let said = String::from_utf8_lossy(&said);
    let told = String::from_utf8_lossy(&told);
    println!("{said}\n{told}\nthe kernel's process ended: {status:?}");
    assert!(
        said.contains("Run /init as init process"),
        "the kernel did not start its first program"
    );
    assert!(
        said.contains(std::str::from_utf8(SAID).unwrap().trim_end()),
        "the program did not say its pages are 4096 bytes and its 4 KiB segments work"
    );
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "the program did not end with its status (1: its page size was not 4096, or its data \
         4 KiB beside its code could not be written)"
    );
}
