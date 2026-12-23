//! A guest program on a Linux host: the kernel's process enters a kernel image, the kernel runs
//! the program as its first, and the program runs in a host process of its own, whose calls
//! reach the kernel.
//!
//! It needs a kernel image and the kernel's program with a static host process beside it, which
//! the test of the core's kernel builds, so it runs only when asked for:
//!
//! ```text
//! cargo build --release -p dsx-process --bin dsx-process-kernel
//! cargo rustc --release -p dsx-process --bin dsx-process-host -- -C target-feature=+crt-static
//! DSX_TEST_KERNEL_IMAGE=<vmlinux> DSX_TEST_PROCESS_KERNEL=target/release/dsx-process-kernel \
//!     cargo test -p dsx-process --test guest_linux -- --ignored
//! ```
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod first_files;

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// What the program writes before it ends.
const SAID: &[u8] = b"fr49: a guest program runs on a Linux host\n";

/// The status the program ends with, which the kernel reports when its first program ends.
const STATUS: u8 = 7;

/// Where the program is loaded in the guest.
const BASE: u64 = 0x40_0000;

/// A static x86_64 program that writes [`SAID`] to its output and ends with [`STATUS`].
fn program() -> Vec<u8> {
    const HEADERS: u64 = 64 + 56;
    let mut code = Vec::new();
    // write(1, said, length)
    code.extend([0xb8, 1, 0, 0, 0]);
    code.extend([0xbf, 1, 0, 0, 0]);
    // lea rsi, [rip + to the words], which follow the code
    code.extend([0x48, 0x8d, 0x35]);
    let lea_end = code.len() + 4;
    let code_len = lea_end + 5 + 2 + 5 + 5 + 2;
    code.extend(((code_len - lea_end) as u32).to_le_bytes());
    code.push(0xba);
    code.extend((SAID.len() as u32).to_le_bytes());
    code.extend([0x0f, 0x05]);
    // exit_group(STATUS)
    code.extend([0xb8, 231, 0, 0, 0]);
    code.extend([0xbf, STATUS, 0, 0, 0]);
    code.extend([0x0f, 0x05]);
    assert_eq!(code.len(), code_len);
    code.extend(SAID);
    let total = HEADERS + code.len() as u64;

    let mut elf = Vec::new();
    elf.extend(b"\x7fELF\x02\x01\x01\0");
    elf.extend([0u8; 8]);
    elf.extend(2u16.to_le_bytes()); // ET_EXEC
    elf.extend(62u16.to_le_bytes()); // EM_X86_64
    elf.extend(1u32.to_le_bytes());
    elf.extend((BASE + HEADERS).to_le_bytes()); // entry
    elf.extend(64u64.to_le_bytes()); // program headers
    elf.extend(0u64.to_le_bytes()); // section headers
    elf.extend(0u32.to_le_bytes());
    elf.extend(64u16.to_le_bytes());
    elf.extend(56u16.to_le_bytes());
    elf.extend(1u16.to_le_bytes());
    elf.extend(64u16.to_le_bytes());
    elf.extend(0u16.to_le_bytes());
    elf.extend(0u16.to_le_bytes());
    // PT_LOAD, readable and executable, the whole file
    elf.extend(1u32.to_le_bytes());
    elf.extend(5u32.to_le_bytes());
    elf.extend(0u64.to_le_bytes());
    elf.extend(BASE.to_le_bytes());
    elf.extend(BASE.to_le_bytes());
    elf.extend(total.to_le_bytes());
    elf.extend(total.to_le_bytes());
    elf.extend(0x1000u64.to_le_bytes());
    assert_eq!(elf.len() as u64, HEADERS);
    elf.extend(code);
    elf
}

/// The guest's first files: the program as `/init`, the kernel's first program.
fn first_files() -> Vec<u8> {
    first_files::with_init(&program())
}

#[test]
#[ignore = "needs a kernel image and a static host process (DSX_TEST_KERNEL_IMAGE, DSX_TEST_PROCESS_KERNEL)"]
fn fr49_a_guest_program_runs_in_its_own_host_process_on_linux() {
    let image = std::env::var_os("DSX_TEST_KERNEL_IMAGE").expect("DSX_TEST_KERNEL_IMAGE");
    let kernel = std::env::var_os("DSX_TEST_PROCESS_KERNEL").expect("DSX_TEST_PROCESS_KERNEL");
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("guest-linux");
    std::fs::create_dir_all(&folder).unwrap();
    let files = folder.join("first.cpio");
    std::fs::write(&files, first_files()).unwrap();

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
        "the program's line did not come out of the kernel's console"
    );
    assert!(
        said.contains(&format!(
            "Attempted to kill init! exitcode=0x{:08x}",
            u32::from(STATUS) << 8
        )),
        "the program did not end with its status"
    );
}
