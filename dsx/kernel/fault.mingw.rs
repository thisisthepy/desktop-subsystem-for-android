//! Faults on Windows: a vectored exception handler, which sees an exception before any
//! frame of the thread's stack is asked, so it does not matter that the kernel's frames
//! have no unwind tables.

use std::ffi::c_void;
use std::io;

use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_INT_DIVIDE_BY_ZERO,
    EXCEPTION_INT_OVERFLOW, EXCEPTION_IN_PAGE_ERROR, EXCEPTION_PRIV_INSTRUCTION,
    EXCEPTION_SINGLE_STEP, EXCEPTION_STACK_OVERFLOW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, RemoveVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS,
};

use super::{going_on, kernel_code, note, FaultKind};

const CONTINUE_EXECUTION: i32 = -1;
const CONTINUE_SEARCH: i32 = 0;

pub struct Installed {
    handler: *mut c_void,
}

impl Installed {
    pub fn new() -> io::Result<Installed> {
        // SAFETY: `taken` is a handler for the life of the process's code, and it is removed
        // when this is dropped.
        let handler = unsafe { AddVectoredExceptionHandler(1, Some(taken)) };
        if handler.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Installed { handler })
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        // SAFETY: `handler` is what AddVectoredExceptionHandler returned.
        unsafe {
            RemoveVectoredExceptionHandler(self.handler);
        }
    }
}

unsafe extern "system" fn taken(exception: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes a record and a context that live until this returns.
    let (record, context) = unsafe {
        (
            &*(*exception).ExceptionRecord,
            &mut *(*exception).ContextRecord,
        )
    };
    // A thread stopped for an interrupt while the system still handled the fault of one of its
    // instructions: the fault is that instruction's, with the registers it had.
    if let Some(frame) = crate::interrupt::before_entry(pc(context), sp(context)) {
        restore(context, &frame);
    }
    let touched = || (record.NumberParameters >= 2).then(|| record.ExceptionInformation[1] as u64);
    // Whether what is below the thread's stack is as it was.
    let here = std::ptr::from_ref(&touched) as u64;
    let whole = !crate::start::passed_the_stack(sp(context), here);
    // The processor says whether it was a read (0), a write (1) or code (8).
    if record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2
        && record.ExceptionInformation[0] <= 1
        && crate::start::touched(record.ExceptionInformation[1] as u64, sp(context))
    {
        if whole {
            // The instruction is done again. One of the kernel's gets there as from any call
            // into the host, looking at its interrupts on the way.
            if kernel_code(pc(context)) {
                go_on(context, pc(context));
            }
            return CONTINUE_EXECUTION;
        }
        return leave(
            note(pc(context), sp(context), FaultKind::Stack, touched(), whole),
            context,
        );
    }
    let (kind, address) = match record.ExceptionCode {
        EXCEPTION_ACCESS_VIOLATION | EXCEPTION_IN_PAGE_ERROR => (FaultKind::Access, touched()),
        EXCEPTION_STACK_OVERFLOW => (FaultKind::Access, None),
        EXCEPTION_ILLEGAL_INSTRUCTION | EXCEPTION_PRIV_INSTRUCTION => {
            (FaultKind::Instruction, None)
        }
        EXCEPTION_INT_DIVIDE_BY_ZERO | EXCEPTION_INT_OVERFLOW => (FaultKind::Arithmetic, None),
        // Nothing in this process steps through code, so the trap flag was set by a flags word
        // that should not have had it (a popf of a wrong word). Without this line the process
        // ends with no word on where.
        EXCEPTION_SINGLE_STEP => {
            say_step(context);
            (FaultKind::Other, None)
        }
        // Not a fault of running code: a breakpoint, a debugger's message, a language's own
        // exception.
        _ => return CONTINUE_SEARCH,
    };
    leave(
        note(pc(context), sp(context), kind, address, whole),
        context,
    )
}

/// Says where a thread of this process stopped on a single step, which nothing here asks for:
/// the address (also from this function, for the program's map), the stack pointer, the
/// flags and the two words at the stack pointer.
fn say_step(context: &CONTEXT) {
    // A function of this program, for placing the address in its map.
    let base = say_step as *const () as u64;
    let at = pc(context);
    let word = |offset| crate::interrupt::word(sp(context) + offset);
    let line = format!(
        "hosted: a processor stopped on a single step at {at:#x} (say_step + {:#x}), \
         stack {:#x}, flags {:#x}, words at the stack {:x?} {:x?}\n",
        at.wrapping_sub(base),
        sp(context),
        flags(context),
        word(0),
        word(8),
    );
    crate::start::say(&line);
}

#[cfg(target_arch = "x86_64")]
fn flags(context: &CONTEXT) -> u64 {
    u64::from(context.EFlags)
}

#[cfg(target_arch = "aarch64")]
fn flags(context: &CONTEXT) -> u64 {
    u64::from(context.Cpsr)
}

/// Has the thread go on at `to`, if the fault was the kernel's.
fn leave(to: Option<u64>, context: &mut CONTEXT) -> i32 {
    match to {
        Some(to) => {
            // The way out of the kernel returns to where this thread entered it: its second
            // argument. Code that goes on in the kernel has nothing in that register.
            set_second(context, crate::start::entered_from());
            go_on(context, to);
            CONTINUE_EXECUTION
        }
        None => CONTINUE_SEARCH,
    }
}

#[cfg(target_arch = "x86_64")]
fn pc(context: &CONTEXT) -> u64 {
    context.Rip
}

#[cfg(target_arch = "x86_64")]
fn sp(context: &CONTEXT) -> u64 {
    context.Rsp
}

#[cfg(target_arch = "aarch64")]
fn pc(context: &CONTEXT) -> u64 {
    context.Pc
}

#[cfg(target_arch = "aarch64")]
fn sp(context: &CONTEXT) -> u64 {
    context.Sp
}

/// Gives the thread the registers of a record of the kernel's entry for interrupts.
#[cfg(target_arch = "x86_64")]
fn restore(context: &mut CONTEXT, frame: &crate::interrupt::Frame) {
    use crate::interrupt::*;
    context.R15 = frame[R15];
    context.R14 = frame[R14];
    context.R13 = frame[R13];
    context.R12 = frame[R12];
    context.Rbp = frame[BP];
    context.Rbx = frame[BX];
    context.R11 = frame[R11];
    context.R10 = frame[R10];
    context.R9 = frame[R9];
    context.R8 = frame[R8];
    context.Rax = frame[AX];
    context.Rcx = frame[CX];
    context.Rdx = frame[DX];
    context.Rsi = frame[SI];
    context.Rdi = frame[DI];
    context.Rip = frame[IP];
    context.EFlags = frame[FLAGS] as u32;
    context.Rsp = frame[SP];
}

/// Gives the thread the registers of a record of the kernel's entry for interrupts: x0 to x30,
/// the stack pointer, the address and the condition flags.
#[cfg(target_arch = "aarch64")]
fn restore(context: &mut CONTEXT, frame: &crate::interrupt::Frame) {
    use crate::interrupt::{PC, PSTATE, SP};
    const NZCV: u64 = 0xf000_0000;
    // SAFETY: both views of the union are the general registers, as words.
    unsafe { context.Anonymous.X.copy_from_slice(&frame[..31]) };
    context.Sp = frame[SP];
    context.Pc = frame[PC];
    context.Cpsr = (context.Cpsr & !(NZCV as u32)) | (frame[PSTATE] & NZCV) as u32;
}

/// The register of a call's second argument: rsi, or x1.
fn set_second(context: &mut CONTEXT, value: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        context.Rsi = value;
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: both views of the union are the general registers, as words.
    unsafe {
        context.Anonymous.X[1] = value;
    }
}

/// Has the thread go on at `to`, by the way back into the kernel's code where it is that
/// ([`going_on`]). On ARM64 that way goes on at x15.
fn go_on(context: &mut CONTEXT, to: u64) {
    let (at, sp) = going_on(to, sp(context));
    #[cfg(target_arch = "x86_64")]
    {
        context.Rip = at;
        context.Rsp = sp;
    }
    #[cfg(target_arch = "aarch64")]
    {
        context.Pc = at;
        context.Sp = sp;
        // SAFETY: as in `set_second`.
        unsafe { context.Anonymous.X[crate::interrupt::X15] = to };
    }
}
