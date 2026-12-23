//! Faults on a host with POSIX calls (Linux, macOS): signals, taken on a stack of their own so that a kernel that ran out of
//! stack can still be reported.

use std::ffi::{c_int, c_void};
use std::io;
use std::mem;
use std::ptr;

use super::{going_on, note, FaultKind};

const SIGNALS: [c_int; 4] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE];
const STACK_SIZE: usize = 64 * 1024;

pub struct Installed {
    before: [libc::sigaction; 4],
    stack_before: libc::stack_t,
    _stack: Vec<u8>,
}

impl Installed {
    pub fn new() -> io::Result<Installed> {
        let mut stack = vec![0u8; STACK_SIZE];
        let ours = libc::stack_t {
            ss_sp: stack.as_mut_ptr().cast(),
            ss_flags: 0,
            ss_size: STACK_SIZE,
        };
        // SAFETY: the stack lives in `Installed` until the thread is given its old one back.
        let mut stack_before: libc::stack_t = unsafe { mem::zeroed() };
        if unsafe { libc::sigaltstack(&ours, &mut stack_before) } != 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: zeroed is a valid sigaction, and every field that matters is set below.
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        action.sa_sigaction = taken as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        // SAFETY: the mask is the action's own.
        unsafe { libc::sigemptyset(&mut action.sa_mask) };

        // SAFETY: zeroed sigactions, each filled by the call that reads the old action.
        let mut before: [libc::sigaction; 4] = unsafe { mem::zeroed() };
        for (index, signal) in SIGNALS.into_iter().enumerate() {
            // SAFETY: `taken` only reads the fault and words of this crate, and edits the
            // context it is given.
            if unsafe { libc::sigaction(signal, &action, &mut before[index]) } != 0 {
                let why = io::Error::last_os_error();
                for (signal, old) in SIGNALS.into_iter().zip(&before).take(index) {
                    // SAFETY: putting back what was read above.
                    unsafe { libc::sigaction(signal, old, ptr::null_mut()) };
                }
                // SAFETY: the thread's old stack for signals.
                unsafe { libc::sigaltstack(&stack_before, ptr::null_mut()) };
                return Err(why);
            }
        }
        Ok(Installed {
            before,
            stack_before,
            _stack: stack,
        })
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        for (signal, old) in SIGNALS.into_iter().zip(&self.before) {
            // SAFETY: putting back what `new` read.
            unsafe { libc::sigaction(signal, old, ptr::null_mut()) };
        }
        // SAFETY: the thread's old stack for signals; ours is freed after this.
        unsafe { libc::sigaltstack(&self.stack_before, ptr::null_mut()) };
    }
}

extern "C" fn taken(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY: the system passes a context that lives until this returns.
    let context = unsafe { &mut *context.cast::<libc::ucontext_t>() };
    let instruction = pc(context);
    // SAFETY: these signals carry the address in their information.
    let touched = || Some(unsafe { address(info) });
    // A page of a host file that the kernel has is refused when a program of the host cut the
    // file short meanwhile (an address the file no longer has): the page becomes zeros, and the
    // touch is done again, where the kernel's own cache would still have had the page. A page
    // the host could not read (inside the file, or a memory error) stays the fault it is.
    // SAFETY: as above; the code is set for every signal.
    let cut = unsafe { (*info).si_code } == libc::BUS_ADRERR;
    if signal == libc::SIGBUS && cut && touched().is_some_and(crate::start::zero_cut_page) {
        return;
    }
    let (kind, address) = match signal {
        libc::SIGSEGV | libc::SIGBUS => (FaultKind::Access, touched()),
        libc::SIGILL => (FaultKind::Instruction, None),
        libc::SIGFPE => (FaultKind::Arithmetic, None),
        _ => (FaultKind::Other, None),
    };
    match note(instruction, sp(context), kind, address, true) {
        Some(leave) => {
            go_on(context, leave);
            // `leave` returns to where this thread entered the kernel: its second argument.
            // Code that goes on in the kernel has nothing in that register.
            set_second(context, crate::start::entered_from());
        }
        None => {
            // Not the kernel's code. The instruction runs again when this returns and
            // faults again, and this time the signal does what it does to any process.
            // SAFETY: setting a signal's action back to the default.
            unsafe { libc::signal(signal, libc::SIG_DFL) };
        }
    }
}

/// The address a fault touched.
///
/// # Safety
///
/// info is what the system passed with a fault's signal.
unsafe fn address(info: *const libc::siginfo_t) -> u64 {
    #[cfg(target_os = "linux")]
    return unsafe { (*info).si_addr() } as u64;
    #[cfg(target_os = "macos")]
    unsafe {
        (*info).si_addr as u64
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn pc(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.gregs[libc::REG_RIP as usize] as u64
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn pc(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.pc
}

#[cfg(target_os = "macos")]
fn pc(context: &libc::ucontext_t) -> u64 {
    // SAFETY: the system's context of a signal points at its registers.
    unsafe { (*context.uc_mcontext).__ss.__pc }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn sp(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.gregs[libc::REG_RSP as usize] as u64
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn sp(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.sp
}

#[cfg(target_os = "macos")]
fn sp(context: &libc::ucontext_t) -> u64 {
    // SAFETY: as in pc.
    unsafe { (*context.uc_mcontext).__ss.__sp }
}

/// The register of a call's second argument: rsi, or x1.
fn set_second(context: &mut libc::ucontext_t, value: u64) {
    #[cfg(target_os = "macos")]
    // SAFETY: as in pc.
    unsafe {
        (*context.uc_mcontext).__ss.__x[1] = value;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        context.uc_mcontext.gregs[libc::REG_RSI as usize] = value as i64;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        context.uc_mcontext.regs[1] = value;
    }
}

/// Has the thread go on at `to`, by the way back into the kernel's code where it is that
/// ([`going_on`]). On ARM64 that way goes on at x15.
fn go_on(context: &mut libc::ucontext_t, to: u64) {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: as in pc.
        let registers = unsafe { &mut (*context.uc_mcontext).__ss };
        let (at, sp) = going_on(to, registers.__sp);
        registers.__pc = at;
        registers.__sp = sp;
        registers.__x[crate::interrupt::X15] = to;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let registers = &mut context.uc_mcontext.gregs;
        let (at, sp) = going_on(to, registers[libc::REG_RSP as usize] as u64);
        registers[libc::REG_RIP as usize] = at as i64;
        registers[libc::REG_RSP as usize] = sp as i64;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let registers = &mut context.uc_mcontext;
        let (at, sp) = going_on(to, registers.sp);
        registers.pc = at;
        registers.sp = sp;
        registers.regs[crate::interrupt::X15] = to;
    }
}
