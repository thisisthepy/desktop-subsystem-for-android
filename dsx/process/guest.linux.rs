//! What runs inside the host process of a guest process on Linux: the guest's code runs in this
//! process itself, at the guest's addresses, and each call the host's kernel does not carry out
//! itself goes to the guest's kernel through the trap ([`dsx_syscall::trap`]).
//!
//! Every address of the process is the guest's, but for the host's own pages that the guest's
//! kernel set aside (`[host]`, [`crate::layout`]). The host loads this program anywhere, so it
//! begins by moving itself there, in two steps:
//!
//! 1. Placing ([`place`]): the program as the host started it reads its start line, maps its own
//!    segments again from its file inside the host's pages, lays out the stack a new program
//!    starts with there, and leaves through a few instructions copied outside both
//!    ([`dsx_hop`]). Those map the copy's segments, then, from the copy, replace everything
//!    outside the host's pages with empty mappings that take no memory, and start the copy as the
//!    host's kernel starts a program. The C library starts again there and relocates itself.
//! 2. Running ([`run`]): the copy finds every address outside the host's pages taken, so all
//!    that the host's kernel places where the process names no address (the C library's memory)
//!    lands in the one free run left, inside the host's pages. Its own descriptors go above the
//!    guest's; then it waits on its control channel for the threads the kernel starts.
//!
//! A guest thread is a host thread whose pages (its channel, its handler's stack and its own
//! stack) are the run the guest's kernel set aside for it. The control's thread starts it there
//! when the kernel says where ([`Reply::Spawn`]), and waits for it to be gone from them when the
//! kernel says it ended ([`Reply::Release`]).
//!
//! The program is built static and position-independent (`-C target-feature=+crt-static`): it has
//! no loader, and nothing of it is anywhere but where it put itself.

use super::{live, word_op, Failure, FAILED};
use crate::layout::{self, Layout, HEAP, PAGE, STACK};
use crate::Start;
use dsx_kernel::spaces::WORD_LOAD;
use dsx_memory::{AddressSpace, Changes, PoolFile, Room};
use dsx_syscall::channel::Names;
use dsx_syscall::pass::{List, DESCRIPTORS_LEN};
use dsx_syscall::trap::{self, After, Memory, Setup};
use dsx_syscall::{Channel, Reply, Request};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, Error, Result};
use std::mem::ManuallyDrop;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// What the placed copy of the program is started with first, then its start line.
const PLACED: &str = "--placed";

/// The end of the addresses a program of the host has (47 bits, less the last page).
const TOP: u64 = 0x7fff_ffff_f000;

/// A channel's handle that is not there.
const NONE: usize = usize::MAX;

/// The C library's setting for how many pools of memory it keeps (`M_ARENA_MAX`). It keeps one:
/// a pool for each thread would set aside 64 MiB of addresses each, in the host's pages.
const M_ARENA_MAX: libc::c_int = -8;

/// The auxiliary vector's least size of a signal stack, which the C library reads.
const AT_MINSIGSTKSZ: u64 = 51;

/// The most steps the first plan has: with the plan, they fit in a page.
const MOST_OPS: usize = 63;

extern "C" {
    fn mallopt(param: libc::c_int, value: libc::c_int) -> libc::c_int;
    /// The first byte of this program's ELF header, where the host put it: its first segment.
    static __ehdr_start: u8;
    /// The instructions that move the program ([`Plan`]), and where they end.
    fn dsx_hop();
    static dsx_hop_end: u8;
}

// Carries out a plan's steps, then sets the stack pointer and jumps on. It uses no memory but
// the plan's and no stack, and refers to nothing by address, so it runs as well from a copy of
// its bytes anywhere, and from the program's copy before that is relocated. A step that fails
// ends the process with the status of a guest process that could not run.
std::arch::global_asm!(
    ".pushsection .text.dsx_hop,\"ax\",@progbits",
    ".globl dsx_hop",
    ".hidden dsx_hop",
    ".globl dsx_hop_end",
    ".hidden dsx_hop_end",
    ".p2align 4",
    "dsx_hop:",
    "mov r12, rdi",
    "mov r13, [r12]",
    "mov r14, [r12 + 8]",
    "2:",
    "test r14, r14",
    "jz 5f",
    "mov rax, [r13]",
    "cmp rax, 1",
    "je 3f",
    "cmp rax, 2",
    "je 4f",
    "mov rax, [r13 + 8]",
    "mov rdi, [r13 + 16]",
    "mov rsi, [r13 + 24]",
    "mov rdx, [r13 + 32]",
    "mov r10, [r13 + 40]",
    "mov r8, [r13 + 48]",
    "mov r9, [r13 + 56]",
    "syscall",
    "cmp rax, -4095",
    "jae 9f",
    "jmp 6f",
    "3:",
    "mov rdi, [r13 + 16]",
    "mov rsi, [r13 + 24]",
    "mov rcx, [r13 + 32]",
    "cld",
    "rep movsb",
    "jmp 6f",
    "4:",
    "mov rdi, [r13 + 16]",
    "mov rcx, [r13 + 24]",
    "xor eax, eax",
    "cld",
    "rep stosb",
    "6:",
    "add r13, 64",
    "dec r14",
    "jmp 2b",
    "5:",
    "mov rsp, [r12 + 16]",
    "mov rax, [r12 + 24]",
    "mov rdi, [r12 + 32]",
    "xor edx, edx",
    "jmp rax",
    // A call failed: its step's line (the plan's messages, 16 bytes a step) gets the error's
    // number in its last three digits before the newline, and goes to the plan's report.
    "9:",
    "neg rax",
    "mov rbx, r13",
    "sub rbx, [r12]",
    "shr rbx, 2",
    "add rbx, [r12 + 40]",
    "mov rsi, [rbx]",
    "mov rdx, [rbx + 8]",
    "test rdx, rdx",
    "jz 8f",
    "lea rdi, [rsi + rdx - 2]",
    "mov ecx, 3",
    "7:",
    "mov r8, rax",
    "and r8d, 15",
    "add r8d, 48",
    "cmp r8d, 58",
    "jb 11f",
    "add r8d, 39",
    "11:",
    "mov byte ptr [rdi], r8b",
    "shr rax, 4",
    "dec rdi",
    "dec ecx",
    "jnz 7b",
    "mov rdi, [r12 + 48]",
    "mov eax, 1",
    "syscall",
    "8:",
    "mov edi, 125",
    "mov eax, 231",
    "syscall",
    "ud2",
    "dsx_hop_end:",
    ".popsection",
);

/// One step of a [`Plan`]: a call to the host's kernel ([`CALL`]), a copy ([`COPY`]: to, from,
/// length) or zeros ([`ZERO`]: to, length).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Op {
    kind: u64,
    number: u64,
    arguments: [u64; 6],
}

const CALL: u64 = 0;
const COPY: u64 = 1;
const ZERO: u64 = 2;

/// What [`dsx_hop`] does: `count` steps from `ops`, then on at `jump` with the stack at `rsp` and
/// `next` as its first argument. A call that fails has its line from `messages` (where each step's
/// line is and how long it is, [`messages`]) written to the descriptor `report`, then the process
/// ends.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Plan {
    ops: u64,
    count: u64,
    rsp: u64,
    jump: u64,
    next: u64,
    messages: u64,
    report: u64,
}

const _: () = assert!(std::mem::size_of::<Op>() == 64 && std::mem::size_of::<Plan>() == 56);

/// What the step `op` asks of the host's kernel, in words.
fn describe(op: &Op) -> String {
    let [a, b, c, d, e, f] = op.arguments;
    match op.number as libc::c_long {
        libc::SYS_mmap => format!(
            "mmap of {b:#x} bytes at {a:#x}, access {c:#x}, flags {d:#x}, descriptor {}, from \
             byte {f:#x}",
            e as i64
        ),
        libc::SYS_munmap => format!("munmap of {b:#x} bytes at {a:#x}"),
        libc::SYS_mprotect => format!("mprotect of {b:#x} bytes at {a:#x} to access {c:#x}"),
        number => format!("system call {number}"),
    }
}

/// The lines [`dsx_hop`] reports a failed step with, to be at `at`: for each step where its line
/// is and how long (none for a step that makes no call), then the lines. Each ends with three
/// digits that the hop replaces with the error's number, and a newline.
fn messages(ops: &[Op], at: u64, host: (u64, u64)) -> Vec<u8> {
    let mut entries: Vec<u64> = Vec::with_capacity(ops.len() * 2);
    let mut lines = Vec::new();
    let mut line_at = at + ops.len() as u64 * 16;
    for (index, op) in ops.iter().enumerate() {
        if op.kind != CALL {
            entries.extend([0, 0]);
            continue;
        }
        let line = format!(
            "the guest process cannot run: moving it into its host pages at {:#x} to {:#x}, step \
             {index}, {}, failed with error 0x000\n",
            host.0,
            host.1,
            describe(op)
        );
        entries.extend([line_at, line.len() as u64]);
        line_at += line.len() as u64;
        lines.extend_from_slice(line.as_bytes());
    }
    let mut bytes = bytes_of(&entries).to_vec();
    bytes.extend_from_slice(&lines);
    bytes
}

/// Lets go of the area the C library registered for this thread's restartable sequences. It is
/// in memory the move takes away, and the host's kernel writes the thread's processor there each
/// time the thread is scheduled: once it cannot, it ends the process with SIGSEGV. The placed
/// copy registers an area of its own, inside the host's pages.
fn let_go_of_restartable_sequences() -> std::result::Result<(), Failure> {
    extern "C" {
        static __rseq_offset: isize;
        static __rseq_size: u32;
    }
    /// The signature the C library registers with on x86_64.
    const SIGNATURE: u32 = 0x5305_3053;
    const UNREGISTER: u32 = 1;
    // SAFETY: values the C library set at its start and does not change.
    let (offset, size) = unsafe { (__rseq_offset, __rseq_size) };
    if size == 0 {
        return Ok(());
    }
    let thread: u64;
    // SAFETY: reads the thread pointer, the first word of the thread's control block.
    unsafe {
        std::arch::asm!("mov {}, fs:0", out(reg) thread, options(nostack, readonly, preserves_flags))
    };
    let area = thread.wrapping_add_signed(offset as i64);
    // The C library registers at least the area's first 32 bytes.
    let len = size.max(32);
    // SAFETY: plain values; the call only drops the registration of this thread's own area.
    let done = unsafe { libc::syscall(libc::SYS_rseq, area, len, UNREGISTER, SIGNATURE) };
    if done != 0 {
        return Err(format!(
            "the C library's restartable sequences area at {area:#x} ({len} bytes) cannot be let \
             go of before the move: {}",
            Error::last_os_error()
        )
        .into());
    }
    Ok(())
}

fn call(number: libc::c_long, arguments: [u64; 6]) -> Op {
    Op {
        kind: CALL,
        number: number as u64,
        arguments,
    }
}

fn map(at: u64, len: u64, prot: libc::c_int, flags: libc::c_int, fd: RawFd, offset: u64) -> Op {
    call(
        libc::SYS_mmap,
        [
            at,
            len,
            prot as u64,
            (flags | libc::MAP_FIXED) as u64,
            i64::from(fd) as u64,
            offset,
        ],
    )
}

/// An empty mapping, with no access and no memory, so that the addresses are taken.
fn taken(at: u64, len: u64) -> Op {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    map(at, len, libc::PROT_NONE, flags, -1, 0)
}

fn bytes_of<T: Copy>(values: &[T]) -> &[u8] {
    // SAFETY: plain `repr(C)` values of whole words, read as their bytes.
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast(), std::mem::size_of_val(values)) }
}

/// Where this process reports what goes wrong: its own copy of the error output it was started
/// with. The guest's descriptor 2 is the guest's.
static REPORT: AtomicI32 = AtomicI32::new(2);

fn report(what: &str) {
    let line = format!("the guest process cannot run: {what}\n");
    // SAFETY: the bytes live for the call.
    unsafe {
        libc::write(
            REPORT.load(Ordering::Relaxed),
            line.as_ptr().cast(),
            line.len(),
        )
    };
}

fn fail(what: &str) -> ! {
    report(what);
    std::process::exit(FAILED)
}

/// The whole life of a guest process's host process: placing itself, as the host started it with
/// the start line on `input`, or running, as its placed copy.
pub fn main(input: impl BufRead) -> i32 {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().as_deref() != Some(OsStr::new(PLACED)) {
        return live(input, place);
    }
    let line = arguments.next().unwrap_or_default();
    let Some(start) = Start::from_line(&line.to_string_lossy()) else {
        fail("the placed program was started without its start line")
    };
    match run(start) {
        Ok(never) => match never {},
        Err(error) => fail(&error.to_string()),
    }
}

/// What the program's ELF headers say.
struct Elf {
    entry: u64,
    /// Where its program headers are among its segments.
    phdr: u64,
    phnum: u64,
    image: u64,
    loads: Vec<Load>,
}

/// One segment to load (`PT_LOAD`).
struct Load {
    vaddr: u64,
    offset: u64,
    filesz: u64,
    memsz: u64,
    prot: libc::c_int,
}

fn read_elf(program: &File) -> std::result::Result<Elf, Failure> {
    let mut header = [0u8; 64];
    program.read_exact_at(&mut header, 0)?;
    let word = |bytes: &[u8], at: usize, len: usize| {
        let mut value = [0u8; 8];
        value[..len].copy_from_slice(&bytes[at..at + len]);
        u64::from_le_bytes(value)
    };
    if &header[..6] != b"\x7fELF\x02\x01" || word(&header, 16, 2) != 3 {
        return Err("the program is not position-independent".into());
    }
    let (phoff, phentsize, phnum) = (
        word(&header, 32, 8),
        word(&header, 54, 2),
        word(&header, 56, 2),
    );
    let mut headers = vec![0u8; (phoff + phentsize * phnum) as usize];
    program.read_exact_at(&mut headers, 0)?;
    let mut phdr = phoff;
    let mut loads = Vec::new();
    for index in 0..phnum {
        let at = (phoff + index * phentsize) as usize;
        let field = |offset: usize| word(&headers, at + offset, 8);
        match word(&headers, at, 4) {
            // PT_LOAD
            1 => {
                let flags = word(&headers, at + 4, 4);
                let mut prot = 0;
                for (bit, given) in [
                    (4, libc::PROT_READ),
                    (2, libc::PROT_WRITE),
                    (1, libc::PROT_EXEC),
                ] {
                    if flags & bit != 0 {
                        prot |= given;
                    }
                }
                loads.push(Load {
                    offset: field(8),
                    vaddr: field(16),
                    filesz: field(32),
                    memsz: field(40),
                    prot,
                });
            }
            // PT_INTERP
            3 => return Err("the program was built to be loaded by another (not static)".into()),
            // PT_PHDR
            6 => phdr = field(16),
            _ => {}
        }
    }
    let image = layout::image_len(&headers).ok_or("the program has no segment")?;
    Ok(Elf {
        entry: word(&header, 24, 8),
        phdr,
        phnum,
        image,
        loads,
    })
}

/// The lowest address a program may map (`vm.mmap_min_addr`).
fn lowest() -> u64 {
    let read = std::fs::read_to_string("/proc/sys/vm/mmap_min_addr").ok();
    let lowest = (read.and_then(|text| text.trim().parse().ok())).unwrap_or(65536);
    layout::up(lowest)
}

/// `len` free bytes of this process outside `[avoid.0, avoid.1)`.
fn free_outside(len: u64, avoid: (u64, u64)) -> std::result::Result<u64, Failure> {
    let maps = std::fs::read_to_string("/proc/self/maps")?;
    let mut taken: Vec<(u64, u64)> = (maps.lines())
        .filter_map(|line| {
            let (from, to) = line.split_once(' ')?.0.split_once('-')?;
            Some((
                u64::from_str_radix(from, 16).ok()?,
                u64::from_str_radix(to, 16).ok()?,
            ))
        })
        .collect();
    taken.sort_unstable();
    let mut from = lowest();
    for (start, end) in taken.into_iter().chain([(TOP, TOP)]) {
        for at in [from, avoid.1.max(from)] {
            let clear = at + len <= avoid.0 || at >= avoid.1;
            if at + len <= start.min(TOP) && clear {
                return Ok(at);
            }
        }
        from = from.max(end);
    }
    Err("no room outside the host's pages to move from".into())
}

/// The stack a new program starts with, as the host's kernel lays it out, ending at `top`: the
/// count of arguments, the arguments, no environment, and the auxiliary vector. The bytes from
/// the stack pointer to `top`, and the stack pointer.
fn first_stack(top: u64, arguments: &[&[u8]], auxv: &[(u64, u64)]) -> (Vec<u8>, u64) {
    let mut cursor = top;
    let mut strings = Vec::new();
    for argument in arguments {
        cursor -= argument.len() as u64 + 1;
        strings.push((cursor, *argument));
    }
    cursor -= 16;
    let random_at = cursor;
    let mut random = [0u8; 16];
    // SAFETY: the buffer is this frame's, as many bytes as said.
    unsafe { libc::getrandom(random.as_mut_ptr().cast(), random.len(), 0) };
    let mut words: Vec<u64> = vec![arguments.len() as u64];
    words.extend(strings.iter().map(|(at, _)| *at));
    words.extend([0, 0]);
    for &(key, value) in auxv {
        words.extend([key, value]);
    }
    words.extend([
        libc::AT_RANDOM,
        random_at,
        libc::AT_EXECFN,
        strings[0].0,
        libc::AT_NULL,
        0,
    ]);
    let rsp = (cursor - words.len() as u64 * 8) & !15;
    let mut bytes = vec![0u8; (top - rsp) as usize];
    bytes[..words.len() * 8].copy_from_slice(bytes_of(&words));
    let at = |address: u64| (address - rsp) as usize;
    bytes[at(random_at)..at(random_at) + 16].copy_from_slice(&random);
    for (address, string) in strings {
        bytes[at(address)..at(address) + string.len()].copy_from_slice(string);
    }
    (bytes, rsp)
}

/// The first step: moves the program into the host's pages of the process that `start` names,
/// and starts it there. Returns only when it cannot.
fn place(start: Start) -> std::result::Result<i32, Failure> {
    // The program's own file, which stays open for the steps that map it.
    // SAFETY: the kernel's process gave this process the descriptor of its program.
    let program = ManuallyDrop::new(unsafe { File::from_raw_fd(crate::kernel::PROGRAM) });
    let elf = read_elf(&program)?;
    let host_at = start.own_at;
    let layout = Layout::new(elf.image, Room::len_for(start.pool_len));
    let host_end = host_at + layout.len;
    if host_at % PAGE != 0 || host_at < lowest() || host_end > TOP {
        return Err("the host's pages of the process are not where a program can be".into());
    }
    let stack_at = host_at + layout.stack;
    // SAFETY: plain values; the call only reads this process's auxiliary vector.
    let aux = |key| unsafe { libc::getauxval(key) };
    let auxv = [
        (libc::AT_PHDR, host_at + elf.phdr),
        (libc::AT_PHENT, 56),
        (libc::AT_PHNUM, elf.phnum),
        (libc::AT_PAGESZ, PAGE),
        (libc::AT_BASE, 0),
        (libc::AT_FLAGS, 0),
        (libc::AT_ENTRY, host_at + elf.entry),
        (libc::AT_UID, aux(libc::AT_UID)),
        (libc::AT_EUID, aux(libc::AT_EUID)),
        (libc::AT_GID, aux(libc::AT_GID)),
        (libc::AT_EGID, aux(libc::AT_EGID)),
        (libc::AT_SECURE, 0),
        (libc::AT_HWCAP, aux(libc::AT_HWCAP)),
        (libc::AT_HWCAP2, aux(libc::AT_HWCAP2)),
        (libc::AT_CLKTCK, aux(libc::AT_CLKTCK)),
        (AT_MINSIGSTKSZ, aux(AT_MINSIGSTKSZ)),
    ];
    let line = start.to_line();
    // The copy goes by the name the program was started with, which is the subsystem's own.
    let started = std::env::args_os().next().unwrap_or_default();
    let name = std::path::Path::new(&started)
        .file_name()
        .unwrap_or(&started);
    let arguments: [&[u8]; 3] = [
        name.as_bytes(),
        PLACED.as_bytes(),
        line.trim_end().as_bytes(),
    ];
    let (first, rsp) = first_stack(stack_at + STACK, &arguments, &auxv);

    // The second plan, at the bottom of the copy's stack: everything outside the host's pages
    // is taken, but the copy's heap, which stays free.
    let lowest = lowest();
    let last = [
        taken(lowest, host_at - lowest),
        taken(host_end, TOP - host_end),
    ];
    let report = REPORT.load(Ordering::Relaxed) as u64;
    let second_ops = stack_at + std::mem::size_of::<Plan>() as u64;
    let second_messages = second_ops + std::mem::size_of_val(&last) as u64;
    let second = Plan {
        ops: second_ops,
        count: last.len() as u64,
        rsp,
        jump: host_at + elf.entry,
        next: 0,
        messages: second_messages,
        report,
    };
    let mut tail = bytes_of(&[second]).to_vec();
    tail.extend_from_slice(bytes_of(&last));
    tail.extend_from_slice(&messages(&last, second_messages, (host_at, host_end)));
    if tail.len() as u64 > STACK {
        return Err("the move's last steps do not fit in the copy's stack".into());
    }

    // Where the first plan runs from: outside the host's pages, and free.
    let hop = dsx_hop as *const () as u64;
    // Both are symbols of this program, whose addresses are taken without reading them.
    let (base, hop_end) = (
        std::ptr::addr_of!(__ehdr_start) as u64,
        std::ptr::addr_of!(dsx_hop_end) as u64,
    );
    let code_len = hop_end - hop;
    let planned = PAGE;
    // The first plan's lines: each step's is at most this long.
    let told = (MOST_OPS as u64) * 16 + (MOST_OPS as u64) * 320;
    let bounce_len = PAGE
        + layout::up(planned)
        + layout::up(first.len() as u64)
        + layout::up(tail.len() as u64)
        + layout::up(told);
    let bounce = free_outside(bounce_len, (host_at, host_end))?;
    let (plan_at, first_at) = (bounce + PAGE, bounce + PAGE + layout::up(planned));
    let tail_at = first_at + layout::up(first.len() as u64);
    let told_at = tail_at + layout::up(tail.len() as u64);

    // The first plan: the host's pages are taken whole, then the copy is mapped into them.
    let private = libc::MAP_PRIVATE;
    let anonymous = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    let mut ops = vec![
        taken(host_at, layout.heap),
        call(libc::SYS_munmap, [host_at + layout.heap, HEAP, 0, 0, 0, 0]),
    ];
    for load in &elf.loads {
        let from = host_at + load.vaddr / PAGE * PAGE;
        let file_end = host_at + load.vaddr + load.filesz;
        let memory_end = layout::up(host_at + load.vaddr + load.memsz);
        let zeros = load.memsz > load.filesz;
        let mut anonymous_from = from;
        if load.filesz > 0 {
            let len = layout::up(file_end) - from;
            let writable = if zeros { libc::PROT_WRITE } else { 0 };
            ops.push(map(
                from,
                len,
                load.prot | writable,
                private,
                crate::kernel::PROGRAM,
                load.offset / PAGE * PAGE,
            ));
            if zeros && layout::up(file_end) > file_end {
                ops.push(Op {
                    kind: ZERO,
                    number: 0,
                    arguments: [file_end, layout::up(file_end) - file_end, 0, 0, 0, 0],
                });
            }
            if zeros && load.prot & libc::PROT_WRITE == 0 {
                ops.push(call(
                    libc::SYS_mprotect,
                    [from, len, load.prot as u64, 0, 0, 0],
                ));
            }
            anonymous_from = layout::up(file_end);
        }
        if memory_end > anonymous_from {
            ops.push(map(
                anonymous_from,
                memory_end - anonymous_from,
                load.prot,
                anonymous,
                -1,
                0,
            ));
        }
    }
    let rw = libc::PROT_READ | libc::PROT_WRITE;
    ops.push(map(stack_at, STACK, rw, anonymous, -1, 0));
    ops.push(Op {
        kind: COPY,
        number: 0,
        arguments: [rsp, first_at, first.len() as u64, 0, 0, 0],
    });
    ops.push(Op {
        kind: COPY,
        number: 0,
        arguments: [stack_at, tail_at, tail.len() as u64, 0, 0, 0],
    });
    if ops.len() > MOST_OPS {
        return Err("the program has more segments than its move has room for".into());
    }
    let plan = Plan {
        ops: plan_at + std::mem::size_of::<Plan>() as u64,
        count: ops.len() as u64,
        rsp,
        // The copy's own instructions, at the same place in it as in this program.
        jump: host_at + (hop - base),
        next: stack_at,
        messages: told_at,
        report,
    };
    let lines = messages(&ops, told_at, (host_at, host_end));
    if lines.len() as u64 > told {
        return Err("the move's steps take more words to report than it has room for".into());
    }
    let_go_of_restartable_sequences()?;

    // SAFETY: new private memory at addresses this process does not use.
    let made = unsafe {
        libc::mmap(
            bounce as *mut libc::c_void,
            bounce_len as usize,
            rw,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
            -1,
            0,
        )
    };
    if made == libc::MAP_FAILED {
        return Err(Error::last_os_error().into());
    }
    let mut planned_bytes = bytes_of(&[plan]).to_vec();
    planned_bytes.extend_from_slice(bytes_of(&ops));
    // SAFETY: the bounce's bytes are this function's, as long as each part says; the code is
    // the instructions between the two symbols.
    unsafe {
        std::ptr::copy_nonoverlapping(hop as *const u8, bounce as *mut u8, code_len as usize);
        std::ptr::copy_nonoverlapping(
            planned_bytes.as_ptr(),
            plan_at as *mut u8,
            planned_bytes.len(),
        );
        std::ptr::copy_nonoverlapping(first.as_ptr(), first_at as *mut u8, first.len());
        std::ptr::copy_nonoverlapping(tail.as_ptr(), tail_at as *mut u8, tail.len());
        std::ptr::copy_nonoverlapping(lines.as_ptr(), told_at as *mut u8, lines.len());
        if libc::mprotect(
            bounce as *mut libc::c_void,
            PAGE as usize,
            libc::PROT_READ | libc::PROT_EXEC,
        ) != 0
        {
            return Err(Error::last_os_error().into());
        }
        let hop: extern "C" fn(*const Plan) -> ! = std::mem::transmute(bounce as usize);
        hop(plan_at as *const Plan)
    }
}

/// The address space and its queue, as the process's threads and its control change them.
struct Held {
    space: AddressSpace,
    changes: Option<Changes>,
}

// SAFETY: the address space's own memory is the process's, reached from one thread at a time
// under the lock.
unsafe impl Send for Held {}

/// The process's memory, as the trap and the control reach it.
struct Process {
    held: Mutex<Held>,
    pool: Arc<PoolFile>,
    /// The files' socket ([`crate::kernel::FILES_SOCKET`]).
    files: RawFd,
    own_from: u64,
    /// Where the queue of changes is, in the host's pages.
    queue_at: u64,
}

impl Process {
    /// Writes where this process shows the kernel's memory and host files to `pipe`, and closes
    /// it. Linux counts the pages processes share itself, so the space says none; the answer is
    /// there so that the kernel asks every host the same way.
    fn tell_views(&self, pipe: usize) {
        use std::io::Write;
        // SAFETY: the kernel's process handed the descriptor over for this alone.
        let mut pipe = unsafe { crate::names::open(pipe) };
        let views = (self.held.lock().unwrap_or_else(|held| held.into_inner()))
            .space
            .views();
        let _ = pipe.write_all(&dsx_memory::views::encode(&views));
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Takes the files the kernel's process sent for the queued changes: each message names the
    /// number the kernel gave a file, with its descriptor to keep or with none to let go of.
    /// Whether every file it gave has a place.
    fn take_files(&self, space: &mut AddressSpace) -> bool {
        // SAFETY: the socket is this process's own, and nothing else reads it.
        while let Some((number, file)) = unsafe { receive(self.files, self.own_from, true) } {
            let number = u32::from_ne_bytes(number);
            match file {
                Some(file) => {
                    if space.give_file(number, file).is_err() {
                        return false;
                    }
                }
                None => space.take_file(number),
            }
        }
        true
    }

    fn apply_held(&self, held: &mut Held) -> bool {
        if !self.take_files(&mut held.space) {
            return false;
        }
        let Held { space, changes } = held;
        changes
            .as_ref()
            .is_none_or(|changes| changes.apply(|taken| space.apply(taken)).is_ok())
    }
}

impl Memory for Process {
    fn apply(&self) -> bool {
        self.apply_held(&mut self.held())
    }

    fn renew(&self, changes_at: u64, changes_pages: u64) -> bool {
        let mut held = self.held();
        // The old queue's place keeps an empty mapping before the new one is mapped there.
        held.changes = None;
        if changes_pages > layout::QUEUE_PAGES || held.space.clear().is_err() {
            return false;
        }
        // Whatever the guest's old program was given goes with it.
        // SAFETY: plain values; the guest's descriptors are below the process's own.
        unsafe { libc::syscall(libc::SYS_close_range, 0u32, self.own_from as u32 - 1, 0u32) };
        // SAFETY: the queue's place is the process's own, among the host's pages.
        let changes = unsafe { Changes::map(&self.pool, changes_at, changes_pages, self.queue_at) };
        match changes {
            Ok(changes) => {
                held.changes = Some(changes);
                true
            }
            Err(_) => false,
        }
    }

    fn word(&self, address: u64, op: u32, operand: u32, expected: u32) -> Option<u32> {
        let mut held = self.held();
        if !self.apply_held(&mut held) {
            return None;
        }
        let word = held.space.word(address, op != WORD_LOAD)?;
        // SAFETY: the word is aligned, in a page mapped for writing, which stays while the
        // address space is held; an atomic is valid for any bytes.
        let word = unsafe { &*word.cast::<AtomicU32>() };
        word_op(word, op, operand, expected)
    }

    fn read_kernel(&self, at: u64, bytes: &mut [u8]) -> bool {
        self.pool.read(at, bytes).is_ok()
    }

    fn write_kernel(&self, at: u64, bytes: &[u8]) -> bool {
        self.pool.write(at, bytes).is_ok()
    }
}

static PROCESS: OnceLock<Process> = OnceLock::new();

/// One message from `socket`: up to four bytes, and the descriptor it carried, moved among the
/// process's own from `own_from`. `None` when no message waits and `now` says not to wait, or
/// when the socket is gone.
///
/// # Safety
///
/// `socket` is a socket of this process's.
unsafe fn receive(socket: RawFd, own_from: u64, now: bool) -> Option<([u8; 4], Option<OwnedFd>)> {
    let mut bytes = [0u8; 4];
    let mut io = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut control = [0u64; 4];
    // SAFETY: a zeroed msghdr is valid; the fields set below point at this frame's own buffers.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut io;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control);
    let flags = libc::MSG_CMSG_CLOEXEC | if now { libc::MSG_DONTWAIT } else { 0 };
    // SAFETY: the message's buffers live for the call.
    if unsafe { libc::recvmsg(socket, &mut message, flags) } <= 0 {
        return None;
    }
    // SAFETY: the host's kernel filled the control buffer and its length.
    let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    // SAFETY: `header` points into `control` when it is not null.
    let carried = !header.is_null()
        && unsafe {
            (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS
        };
    let file = carried.then(|| {
        // SAFETY: an SCM_RIGHTS message carries at least one descriptor, now this process's.
        let got = unsafe { libc::CMSG_DATA(header).cast::<RawFd>().read_unaligned() };
        // SAFETY: as above.
        let moved = unsafe { libc::fcntl(got, libc::F_DUPFD_CLOEXEC, own_from as libc::c_int) };
        // SAFETY: as above.
        unsafe { libc::close(got) };
        // SAFETY: made just now, and the caller's.
        (moved >= 0).then(|| unsafe { OwnedFd::from_raw_fd(moved) })
    });
    Some((bytes, file.flatten()))
}

/// Moves `fd` among the process's own descriptors, from `own_from`, and closes it where it was.
fn own(fd: RawFd, own_from: u64) -> Result<RawFd> {
    // SAFETY: plain values; the result is a new descriptor of this process's.
    let moved = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, own_from as libc::c_int) };
    if moved < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: the descriptor was the kernel's process's gift, and is not used where it was.
    unsafe { libc::close(fd) };
    Ok(moved)
}

/// The second step: the placed copy runs the guest's threads until the kernel ends the process.
fn run(start: Start) -> std::result::Result<Infallible, Failure> {
    // SAFETY: plain values, before any thread is made.
    unsafe { mallopt(M_ARENA_MAX, 1) };
    let host_at = start.own_at;
    if std::ptr::addr_of!(__ehdr_start) as u64 != host_at {
        return Err("the program did not start where it placed itself".into());
    }
    let own_from = trap::own_descriptors()?;
    // Its error output stays the process's own; the guest's 0, 1 and 2 are the guest's.
    // SAFETY: plain values.
    let kept = unsafe { libc::fcntl(2, libc::F_DUPFD_CLOEXEC, own_from as libc::c_int) };
    if kept >= 0 {
        REPORT.store(kept, Ordering::Relaxed);
    }
    std::panic::set_hook(Box::new(|panic| report(&panic.to_string())));
    let pool = own(start.pool as RawFd, own_from)?;
    let trap_socket = own(start.channel[0] as RawFd, own_from)?;
    let control_socket = own(start.channel[1] as RawFd, own_from)?;
    let files = own(start.channel[2] as RawFd, own_from)?;
    let control = own(start.control[0] as RawFd, own_from)?;
    let descriptors = own(start.stops[0] as RawFd, own_from)?;
    let bell = own(start.stops[1] as RawFd, own_from)?;
    // SAFETY: plain values; nothing of this process uses them any more.
    unsafe { libc::syscall(libc::SYS_close_range, 0u32, own_from as u32 - 1, 0u32) };

    // SAFETY: the program's headers are in its first page, where it placed itself.
    let headers = unsafe { std::slice::from_raw_parts(host_at as *const u8, PAGE as usize) };
    let image =
        layout::image_len(headers).ok_or("the program's headers are not in its first page")?;
    let layout = Layout::new(image, Room::len_for(start.pool_len));
    let table_at = host_at + layout.descriptors;
    // SAFETY: the table's place is the process's own, among the host's pages.
    let table = unsafe {
        libc::mmap(
            table_at as *mut libc::c_void,
            DESCRIPTORS_LEN,
            libc::PROT_READ,
            libc::MAP_SHARED | libc::MAP_FIXED,
            descriptors,
            0,
        )
    };
    if table == libc::MAP_FAILED {
        return Err(Error::last_os_error().into());
    }
    // SAFETY: the mapping holds the file.
    unsafe { libc::close(descriptors) };
    // SAFETY: the kernel's process gave this process the pool's file, which nothing else uses.
    let pool = Arc::new(unsafe { PoolFile::open(pool as usize, start.pool_len) });
    let queue_at = host_at + layout.queue;
    // SAFETY: the queue's place and the room are the process's own, among the host's pages.
    let (changes, space) = unsafe {
        (
            Changes::map(&pool, start.changes_at, start.changes_pages, queue_at)?,
            AddressSpace::new(
                pool.clone(),
                Room::new(host_at + layout.room, start.pool_len),
            )?,
        )
    };
    let process = PROCESS.get_or_init(|| Process {
        held: Mutex::new(Held {
            space,
            changes: Some(changes),
        }),
        pool,
        files,
        own_from,
        queue_at,
    });
    // SAFETY: the kernel's process made the file for this process's control channel alone.
    let control = unsafe {
        Channel::open_at(
            [control as usize, NONE, NONE],
            Channel::SPIN,
            host_at + layout.control,
        )?
    };
    trap::prepare(Setup {
        list: List::first(),
        host: host_at..host_at + layout.len,
        descriptors: table_at as *const u8,
        socket: trap_socket,
        memory: process,
    })?;
    let mut threads = Threads {
        running: BTreeMap::new(),
        socket: control_socket,
        bell,
        own_from,
    };
    loop {
        let done = match control.request(Request::Spawned) {
            Some(Reply::Spawn([at, ..])) => threads.start(at as u64),
            // The kernel took something away while a thread of the process runs its code.
            Some(Reply::Apply) => {
                if !process.apply() {
                    return Err("the process's memory cannot follow the kernel".into());
                }
                control.request(Request::Applied);
                Ok(())
            }
            // The pipe came over the control's socket just before.
            Some(Reply::Names(asked)) => threads.handed().map(|pipe| {
                crate::names::answer(Names {
                    pipe,
                    datagrams: asked.datagrams,
                })
            }),
            Some(Reply::Proxy(_)) => threads.handed().map(crate::proxy::answer),
            // The pipe came over the control's socket just before.
            Some(Reply::Views(_)) => threads.handed().map(|pipe| process.tell_views(pipe)),
            Some(Reply::Release(at)) => {
                threads.release(at);
                control.request(Request::Applied);
                Ok(())
            }
            Some(other) => Err(format!("the kernel asked the control for {other:?}").into()),
            // The kernel's process is gone: there is nothing this process can do alone.
            None => std::process::exit(FAILED),
        };
        done?;
    }
}

/// The guest's threads, each a host thread on its run of the host's pages.
struct Threads {
    running: BTreeMap<u64, libc::pthread_t>,
    /// The control's socket, which a new thread's channel comes over.
    socket: RawFd,
    bell: RawFd,
    own_from: u64,
}

/// What a new thread is started with.
struct Entered {
    channel: Channel,
    at: u64,
}

impl Threads {
    /// The descriptor that came over the control's socket, the caller's own.
    fn handed(&self) -> std::result::Result<usize, Failure> {
        // SAFETY: the socket is this process's own, and only this thread reads it.
        let file = unsafe { receive(self.socket, self.own_from, false) }
            .and_then(|(_, file)| file)
            .ok_or("what the kernel handed the control did not come")?;
        Ok(file.into_raw_fd() as usize)
    }

    /// Starts the guest thread whose pages of the host's are at `at`, on the channel whose file
    /// came over the control's socket.
    fn start(&mut self, at: u64) -> std::result::Result<(), Failure> {
        // A thread that went on into another program is gone from its pages first.
        self.release(at);
        // SAFETY: the socket is this process's own, and only this thread reads it.
        let file = unsafe { receive(self.socket, self.own_from, false) }
            .and_then(|(_, file)| file)
            .ok_or("the new thread's channel did not come")?;
        let stack = at + layout::THREAD_STACK_AT;
        // SAFETY: the thread's run is the process's own, among the host's pages.
        let mapped = unsafe {
            libc::mmap(
                stack as *mut libc::c_void,
                layout::THREAD_STACK as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(Error::last_os_error().into());
        }
        // SAFETY: the file is this thread's channel's, and its page is the thread's own.
        let channel = unsafe {
            Channel::open_at(
                [file.into_raw_fd() as usize, NONE, NONE],
                Channel::SPIN,
                at + layout::THREAD_CHANNEL,
            )?
        };
        // SAFETY: the bell is open for the process's life.
        unsafe { channel.rings(self.bell as usize) };
        let entered = Box::into_raw(Box::new(Entered { channel, at }));
        let mut thread: libc::pthread_t = 0;
        // SAFETY: the attributes are initialized before use and destroyed after; the stack is the
        // thread's own pages; `entered` goes to the new thread, or back here when it is not made.
        let made = unsafe {
            let mut attributes: libc::pthread_attr_t = std::mem::zeroed();
            libc::pthread_attr_init(&mut attributes);
            libc::pthread_attr_setstack(
                &mut attributes,
                stack as *mut libc::c_void,
                layout::THREAD_STACK as usize,
            );
            let made = libc::pthread_create(&mut thread, &attributes, enter_thread, entered.cast());
            libc::pthread_attr_destroy(&mut attributes);
            made
        };
        if made != 0 {
            // SAFETY: the thread was not made, so `entered` is still this function's.
            drop(unsafe { Box::from_raw(entered) });
            return Err(Error::from_raw_os_error(made).into());
        }
        self.running.insert(at, thread);
        Ok(())
    }

    /// Waits until the thread whose pages are at `at` is gone, and lets go of the pages: they
    /// keep an empty mapping, which takes no memory, until the kernel maps something there.
    fn release(&mut self, at: u64) {
        let Some(thread) = self.running.remove(&at) else {
            return;
        };
        // SAFETY: the thread is joinable and nobody else joins it.
        unsafe { libc::pthread_join(thread, std::ptr::null_mut()) };
        // SAFETY: the run is the process's own, and nothing of it is used any more.
        unsafe {
            libc::mmap(
                at as *mut libc::c_void,
                (layout::THREAD_PAGES * PAGE) as usize,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED,
                -1,
                0,
            )
        };
    }
}

extern "C" fn enter_thread(entered: *mut libc::c_void) -> *mut libc::c_void {
    // SAFETY: `Threads::start` gave the thread this value.
    let Entered { channel, at } = *unsafe { Box::from_raw(entered.cast::<Entered>()) };
    match trap::enter(channel, at + layout::THREAD_SIGNAL_STACK) {
        // The thread ends; the process goes on, and the control lets go of its pages.
        After::End | After::Run => {}
        After::Exit(status) => std::process::exit(status),
        After::Lost(why) => fail(why),
    }
    std::ptr::null_mut()
}
