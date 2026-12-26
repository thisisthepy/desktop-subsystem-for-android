//! Whether a compartment on this computer follows what comes and goes at addresses that are attached to
//! it.
//!
//! The kernel's code in a program's compartment reaches the pieces of the kernel's memory that the
//! program's process has: one that comes is there at once, and one that the kernel freed is there no more
//! as soon as its view is taken away, before the memory is anything else. The host's documentation says
//! that the process's addresses are what is behind the compartment's memory, and promises neither. So it
//! is tried once in each kernel's process, before the first program's process is told where the kernel's
//! memory is.

use dsx_memory::{Access, Pool, PAGE, VIEW};
use dsx_syscall::door::Door;
use dsx_syscall::inside::Kernel;
use dsx_syscall::{Compartment, Exit, Pages, Thread};
use std::sync::OnceLock;

/// Whether they do, or why the kernel's code cannot run in a compartment here. The first caller finds it
/// out, which takes a partition, and all others wait for it.
///
/// The calling process has no compartment of its own.
pub fn compartments_follow() -> Result<(), &'static str> {
    static FOLLOW: OnceLock<Result<(), String>> = OnceLock::new();
    let found = FOLLOW.get_or_init(|| {
        // It takes a partition to know the counter as well, and the host has memory for one in a process
        // at a time: the second one fails. Who asks for the counter meanwhile waits for this answer, and
        // whoever comes later has it, so no other partition is made while the one below is there.
        let _ = dsx_syscall::counter::of_this_host();
        tries().map_err(|why| {
            format!("this computer's compartments do not follow their process's memory: {why}")
        })
    });
    found.as_ref().copied().map_err(String::as_str)
}

/// The pieces of the kernel's memory in the try: its code, its data, and one that comes and goes.
const CODE: u64 = 0;
const DATA: u64 = VIEW;
const COMES: u64 = 5 * VIEW;
const PROGRAM_AT: u64 = 0x40_0000;

fn tries() -> Result<(), Box<dyn std::error::Error>> {
    let pool = Pool::create(64 * VIEW)?;
    for at in [CODE, DATA, COMES] {
        pool.commit(at, VIEW)?;
    }
    pool.write(CODE, &code::READS)?;
    let there = Pool::open(pool.len())?;
    let base = there.address(0);
    let mut text = Pages::new(code::CALLS.len());
    text.bytes_mut()[..code::CALLS.len()].copy_from_slice(&code::CALLS);
    let kernel = Kernel {
        base: base as u64,
        len: pool.len(),
        code: CODE..CODE + PAGE,
        constants: 0..0,
        maps: None,
    };
    let Some(compartment) = Compartment::resting_with(kernel)? else {
        // Nor has one a place for the kernel's memory then.
        return Ok(());
    };
    let (memory, len) = (text.bytes_mut().as_mut_ptr(), text.len());
    // SAFETY: the pages outlive the compartment.
    unsafe { compartment.attach(PROGRAM_AT, memory, len, Access::READ_EXECUTE) }?;
    for at in [CODE, DATA] {
        pool.give_beside(&there, at)?;
        // SAFETY: the view of the pool outlives the compartment, and has all its addresses until then.
        unsafe { compartment.attach_kernel_around(at, base) }?;
    }
    if !compartment.has_kernel(COMES) {
        return Err("it refused addresses that have no memory yet".into());
    }
    let mut thread = compartment.thread(PROGRAM_AT, 0x60_0000)?;
    let data = base as u64 + DATA;
    thread.open(Door {
        stack: data + code::STACK,
        state: data + 0x3000,
        enter: base as u64 + CODE,
    })?;
    // Again and again at the same address, so that nothing of the last one may be left.
    for word in 0xD5C0_0001..=0xD5C0_0003_u64 {
        pool.write(COMES, &word.to_le_bytes())?;
        code::begins(&mut thread, base as u64 + COMES)?;
        leaves(&mut thread, "with nothing there", |exit| {
            exit == Exit::KernelMemory { from: COMES }
        })?;
        pool.give_beside(&there, COMES)?;
        leaves(&mut thread, "with a piece there", |exit| {
            matches!(exit, Exit::Fault { .. })
        })?;
        let read = code::result(&thread)?;
        if read != word {
            return Err(format!("its code read {read:#x} where {word:#x} is").into());
        }
        there.take(COMES)?;
        // The memory is another one the next time.
        pool.give_back(COMES, VIEW)?;
        pool.commit(COMES, VIEW)?;
    }
    Ok(())
}

/// Runs `thread` until it leaves, and says so where that is not for the reason that is `right`.
fn leaves(
    thread: &mut Thread<'_>,
    when: &str,
    right: impl Fn(Exit) -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let exit = thread.run()?;
    match right(exit) {
        true => Ok(()),
        false => Err(format!("{when}, its code left with {exit:x?}").into()),
    }
}

/// The code of the try: the kernel's function takes the call's number for the address to read, and has
/// what is there for its result. The program makes one call, and then runs an instruction that faults.
#[cfg(target_arch = "x86_64")]
mod code {
    use dsx_syscall::x86_64::{Reg, Value};
    use dsx_syscall::{Error, Thread};

    // mov rax, [rdi + 120]; mov rax, [rax]; mov [rdi + 80], rax; ret
    pub(super) const READS: [u8; 12] = [
        0x48, 0x8B, 0x47, 0x78, 0x48, 0x8B, 0x00, 0x48, 0x89, 0x47, 0x50, 0xC3,
    ];
    // syscall; ud2
    pub(super) const CALLS: [u8; 4] = [0x0F, 0x05, 0x0F, 0x0B];
    /// Where the kernel's stack is in its data, as its functions need it.
    pub(super) const STACK: u64 = 0x2008;

    pub(super) fn begins(thread: &mut Thread<'_>, number: u64) -> Result<(), Error> {
        thread.set(&[
            (Reg::Rip, Value::Word(super::PROGRAM_AT)),
            (Reg::Rax, Value::Word(number)),
        ])
    }

    pub(super) fn result(thread: &Thread<'_>) -> Result<u64, Error> {
        Ok(thread.get(&[Reg::Rax])?[0])
    }
}

/// The same for an ARM64 processor.
#[cfg(target_arch = "aarch64")]
mod code {
    use dsx_syscall::aarch64::{FRAME_PC, FRAME_PSTATE};
    use dsx_syscall::{Error, Thread};

    // ldr x1, [x0, #280]; ldr x1, [x1]; str x1, [x0]; ret
    pub(super) const READS: [u8; 16] = [
        0x01, 0x8C, 0x40, 0xF9, 0x21, 0x00, 0x40, 0xF9, 0x01, 0x00, 0x00, 0xF9, 0xC0, 0x03, 0x5F,
        0xD6,
    ];
    // svc #0; brk #0
    pub(super) const CALLS: [u8; 8] = [0x01, 0x00, 0x00, 0xD4, 0x00, 0x00, 0x20, 0xD4];
    pub(super) const STACK: u64 = 0x2000;

    pub(super) fn begins(thread: &mut Thread<'_>, number: u64) -> Result<(), Error> {
        // It stands where its last instruction left it, at EL1.
        let mut frame = thread.frame()?;
        (frame[FRAME_PC], frame[FRAME_PSTATE], frame[8]) = (super::PROGRAM_AT, 0, number);
        thread.set_frame(&frame)
    }

    pub(super) fn result(thread: &Thread<'_>) -> Result<u64, Error> {
        Ok(thread.frame()?[0])
    }
}
