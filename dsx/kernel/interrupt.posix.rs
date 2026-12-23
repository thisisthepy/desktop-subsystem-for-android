//! Interrupts on a host with POSIX calls (Linux, macOS): a signal of its own, sent to the processor's thread, whose handler
//! brings the thread to its interrupts if it runs the kernel's code.
//!
//! The handler runs on a stack of its own that each processor's thread has, not on the
//! kernel's, which has little room. Calls of the host that the signal breaks off go on.

use std::ffi::{c_int, c_void};
use std::io;
use std::mem;
use std::ptr;

use super::{bring, Frame};

/// The room of a thread's stack for signals. Its pages cost memory only once a signal is
/// taken on them.
const STACK_SIZE: usize = 64 * 1024;

#[cfg(target_os = "linux")]
fn signal() -> c_int {
    libc::SIGRTMIN() + 1
}

/// macOS has no signals for programs to number for themselves: the kernel's process uses the
/// second of the user's two, which nothing else in it takes.
#[cfg(target_os = "macos")]
fn signal() -> c_int {
    libc::SIGUSR2
}

/// The signal's handler, for the whole process while the kernel runs.
pub(super) struct Installed {
    before: libc::sigaction,
}

impl Installed {
    pub(super) fn new() -> io::Result<Installed> {
        // SAFETY: zeroed is a valid sigaction, and every field that matters is set below.
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        action.sa_sigaction = taken as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESTART;
        // SAFETY: the mask is the action's own.
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        // SAFETY: zeroed, and filled by the call with the action it replaces.
        let mut before: libc::sigaction = unsafe { mem::zeroed() };
        // SAFETY: `taken` reads and writes the context it is given and the kernel's memory.
        if unsafe { libc::sigaction(signal(), &action, &mut before) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Installed { before })
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        // SAFETY: putting back what `new` read.
        unsafe { libc::sigaction(signal(), &self.before, ptr::null_mut()) };
    }
}

/// A processor's thread, and the stack its signals are taken on.
pub(super) struct Thread {
    id: libc::pthread_t,
    stack_before: libc::stack_t,
    _stack: Vec<u8>,
}

impl Thread {
    /// The calling thread, which takes its signals on a stack of its own from now on.
    pub(super) fn current() -> Option<Thread> {
        let mut stack = vec![0u8; STACK_SIZE];
        let ours = libc::stack_t {
            ss_sp: stack.as_mut_ptr().cast(),
            ss_flags: 0,
            ss_size: STACK_SIZE,
        };
        // SAFETY: zeroed, and filled by the call.
        let mut stack_before: libc::stack_t = unsafe { mem::zeroed() };
        // SAFETY: the stack lives in the value until the thread has its old one back, which
        // the value's drop gives it on the same thread.
        if unsafe { libc::sigaltstack(&ours, &mut stack_before) } != 0 {
            return None;
        }
        Some(Thread {
            // SAFETY: no argument.
            id: unsafe { libc::pthread_self() },
            stack_before,
            _stack: stack,
        })
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        // Dropped on the thread itself, as it leaves the kernel.
        // SAFETY: the thread's stack for signals before this one.
        unsafe { libc::sigaltstack(&self.stack_before, ptr::null_mut()) };
    }
}

// SAFETY: a pthread_t names the thread from any thread; the stack is only the system's to use.
unsafe impl Send for Thread {}

/// Sends `thread` the signal. Its handler does the rest, on the thread.
pub(super) fn reach(thread: &Thread) {
    // SAFETY: no argument.
    let me = unsafe { libc::pthread_self() };
    // SAFETY: both name threads of this process.
    if unsafe { libc::pthread_equal(thread.id, me) } != 0 {
        // Its own interrupt: it is in the host, and looks at its word on the way back.
        return;
    }
    // SAFETY: the thread has not ended: its slot holds it until it leaves the kernel, and the
    // caller holds the slot.
    unsafe { libc::pthread_kill(thread.id, signal()) };
}

extern "C" fn taken(_signal: c_int, _info: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY: the system passes a context that lives until this returns.
    let context = unsafe { &mut *context.cast::<libc::ucontext_t>() };
    if let Some((at, sp)) = bring(&frame(context)) {
        go_on(context, at, sp);
    }
}

/// The registers of the thread the signal stopped, in the order of the kernel's `struct pt_regs`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn frame(context: &libc::ucontext_t) -> Frame {
    let registers = &context.uc_mcontext.gregs;
    let at = |register: c_int| registers[register as usize] as u64;
    [
        at(libc::REG_R15),
        at(libc::REG_R14),
        at(libc::REG_R13),
        at(libc::REG_R12),
        at(libc::REG_RBP),
        at(libc::REG_RBX),
        at(libc::REG_R11),
        at(libc::REG_R10),
        at(libc::REG_R9),
        at(libc::REG_R8),
        at(libc::REG_RAX),
        at(libc::REG_RCX),
        at(libc::REG_RDX),
        at(libc::REG_RSI),
        at(libc::REG_RDI),
        u64::MAX,
        at(libc::REG_RIP),
        at(libc::REG_CSGSFS) & 0xffff,
        at(libc::REG_EFL),
        at(libc::REG_RSP),
        0,
    ]
}

#[cfg(target_os = "macos")]
fn frame(context: &libc::ucontext_t) -> Frame {
    // SAFETY: the system's context of a signal points at its registers.
    let registers = unsafe { &(*context.uc_mcontext).__ss };
    let mut frame = [0; super::FRAME];
    frame[..29].copy_from_slice(&registers.__x);
    frame[29] = registers.__fp;
    frame[30] = registers.__lr;
    frame[super::SP] = registers.__sp;
    frame[super::PC] = registers.__pc;
    frame[super::PSTATE] = registers.__cpsr as u64;
    frame
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn frame(context: &libc::ucontext_t) -> Frame {
    let registers = &context.uc_mcontext;
    let mut frame = [0; super::FRAME];
    frame[..31].copy_from_slice(&registers.regs);
    frame[super::SP] = registers.sp;
    frame[super::PC] = registers.pc;
    frame[super::PSTATE] = registers.pstate;
    frame
}

/// Has the thread go on at `at` with its stack pointer at `sp` when the handler returns.
fn go_on(context: &mut libc::ucontext_t, at: u64, sp: u64) {
    #[cfg(target_os = "macos")]
    // SAFETY: as in rame.
    unsafe {
        (*context.uc_mcontext).__ss.__pc = at;
        (*context.uc_mcontext).__ss.__sp = sp;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let registers = &mut context.uc_mcontext.gregs;
        registers[libc::REG_RIP as usize] = at as i64;
        registers[libc::REG_RSP as usize] = sp as i64;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        context.uc_mcontext.pc = at;
        context.uc_mcontext.sp = sp;
    }
}
