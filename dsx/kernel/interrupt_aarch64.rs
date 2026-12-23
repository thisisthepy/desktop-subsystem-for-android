// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! Interrupts of an ARM64 kernel's code: its registers as the kernel's `struct pt_regs`, the
//! record the host writes on its stack, and the way back from the host into its code.
//!
//! The record is the kernel's (`kernel/interrupt_arm64.S`): the address the thread was at goes 16
//! bytes below its stack pointer, which AAPCS64 keeps 16 bytes aligned, and right below that the
//! thread's registers as a `struct pt_regs`, with its condition flags in pstate and EL1 as its
//! mode, so the kernel never takes them for a guest process's. The kernel's entry gives back
//! every register a C function does not keep, and returns through x15, which the kernel's code
//! never uses. x18 is the host's: the kernel's code never touches it either.

use std::sync::atomic::Ordering;

use super::*;

/// A thread's registers, in the order of the kernel's `struct pt_regs`: x0 to x30 at their own
/// number, then these. What follows them in the kernel's record ([`PT_REGS`]) only the record
/// has.
pub(crate) type Frame = [u64; FRAME];
pub(crate) const FRAME: usize = 34;
pub(crate) const SP: usize = 31;
pub(crate) const PC: usize = 32;
pub(crate) const PSTATE: usize = 33;
/// The register the kernel's entry for interrupts, and the way back from the host, go on
/// through.
pub(crate) const X15: usize = 15;
/// `struct pt_regs`: the frame, then orig_x0 and syscallno.
const PT_REGS: usize = FRAME + 2;
const PT_BYTES: u64 = PT_REGS as u64 * 8;
/// The condition flags of PSTATE, and the mode the kernel's own code says it runs in (EL1h).
const NZCV: u64 = 0xf000_0000;
const EL1H: u64 = 5;

/// The way back from the host keeps these on the stack: where the kernel goes on, its condition
/// flags, x0, x1, the address again (where the record's address goes, 16 bytes below the
/// kernel's stack pointer) and x2. A record made from there puts the first four where
/// `struct pt_regs` has pc, pstate, orig_x0 and syscallno.
const BACK_BYTES: u64 = 48;
const BACK_PC: u64 = 32;

fn at(label: kernel_abi!(type unsafe fn())) -> u64 {
    label as *const () as u64
}

/// Where the thread of a processor of the kernel, stopped with `frame`, goes on so that it
/// takes the interrupts that wait: the address and the stack pointer it gets. `None` when it
/// goes on as it was: it is not in the kernel's code, the kernel's code has interrupts off,
/// or the thread is on its way back from the host and looks at its word itself.
///
/// Nothing here takes a lock or allocates: the thread may be stopped anywhere.
pub(crate) fn bring(frame: &Frame) -> Option<(u64, u64)> {
    let entry = ENTRY.load(Ordering::Acquire);
    if entry == 0 {
        return None;
    }
    let pc = frame[PC];
    let sp = frame[SP];
    // On its way back from the host, after it counts as out of the host and before the
    // kernel's code: it looks at its word again from the start, with what it keeps on the
    // stack as it was.
    if (at(dsx_kernel_back_cleared)..at(dsx_kernel_back_last)).contains(&pc) {
        return Some((at(dsx_kernel_back_check), sp));
    }
    let mut state = *frame;
    let on = ON.load(Ordering::Acquire);
    let out = OUT.load(Ordering::Acquire);
    if pc == at(dsx_kernel_back_last) {
        // Every register is the kernel's again but where it goes on.
        state[PC] = word(sp + BACK_PC)?;
        state[SP] = sp + BACK_BYTES;
    } else if pc == at(dsx_kernel_back_return) || pc == OUT_RETURN.load(Ordering::Acquire) {
        state[PC] = frame[X15];
    } else if (on..out).contains(&pc) {
        // The kernel's entry for interrupts, with its record still whole at the stack
        // pointer: it starts again with that one.
        let end = stack_end(sp)?;
        set_word(end - IRQS_ON_AT, 0);
        return Some((entry, sp));
    } else if pc == out || pc == OUT_FLAGS.load(Ordering::Acquire) {
        // The record is given back and the stack pointer is the one the code had; the address
        // is still 16 bytes below it.
        state[PC] = word(sp - 16)?;
    } else if !kernel_code(pc) {
        return None;
    }
    let record = record(&state)?;
    Some((entry, record))
}

/// Writes `state`, of the kernel's code with its stack pointer, as the kernel's entry for
/// interrupts reads it, and turns the processor's interrupts off: where the record begins.
/// `None` when the processor does not take interrupts now, or its stack has no room.
fn record(state: &Frame) -> Option<u64> {
    let sp = state[SP];
    if sp % 16 != 0 {
        return None;
    }
    let end = stack_end(sp)?;
    if word(end - IRQS_ON_AT)? == 0 {
        return None;
    }
    let at = sp.checked_sub(16 + PT_BYTES)?;
    if at < end - STACK {
        return None;
    }
    set_word(sp - 16, state[PC]);
    let mut regs = [0u64; PT_REGS];
    regs[..FRAME].copy_from_slice(state);
    regs[PSTATE] = (state[PSTATE] & NZCV) | EL1H;
    // Not a system call's.
    regs[FRAME] = state[0];
    regs[FRAME + 1] = u64::MAX;
    for (index, value) in regs.iter().enumerate() {
        set_word(at + index as u64 * 8, *value);
    }
    set_word(end - IRQS_ON_AT, 0);
    Some(at)
}

/// A fault in the kernel's code that the kernel goes on from, at `to` with its stack pointer at
/// `sp`: where the thread goes on instead, with its stack pointer, so that it comes back into
/// the kernel's code through [`dsx_kernel_back`]. The fault's handler sets x15 to `to`, which is
/// where that way goes on: nothing is written on the kernel's stack, which the handler is on.
pub(crate) fn resume(_to: u64, sp: u64) -> Option<(u64, u64)> {
    interrupts()?;
    stack_end(sp)?;
    Some((at(dsx_kernel_back), sp))
}

kernel_abi! { extern {
    /// The way of every call of the kernel's into the host back into the kernel's code, with
    /// the stack pointer where the kernel had it and the address to go on at in x15. It keeps
    /// every register but x15.
    pub(crate) fn dsx_kernel_back();
    fn dsx_kernel_back_check();
    fn dsx_kernel_back_cleared();
    fn dsx_kernel_back_last();
    fn dsx_kernel_back_return();
} }

/// The word in a static of this program, in `reg`.
#[cfg(not(target_vendor = "apple"))]
macro_rules! load {
    ($reg:literal, $symbol:literal) => {
        concat!(
            "adrp ", $reg, ", ", $symbol, "\n", "ldr ", $reg, ", [", $reg, ", :lo12:", $symbol, "]"
        )
    };
}

// Mach-O names the page and the offset in it with `@PAGE` and `@PAGEOFF`, not with `:lo12:`.
#[cfg(target_vendor = "apple")]
macro_rules! load {
    ($reg:literal, $symbol:literal) => {
        concat!(
            "adrp ",
            $reg,
            ", ",
            $symbol,
            "@PAGE\n",
            "ldr ",
            $reg,
            ", [",
            $reg,
            ", ",
            $symbol,
            "@PAGEOFF]"
        )
    };
}

// The processor counts as out of the host (it was in it since `call_entered`), then looks at
// its word. Nothing waits: it goes on in the kernel's code. Something does, and its interrupts
// are on: it writes the record that the host writes for a thread it stops (`record`) and goes
// to the kernel's entry for interrupts. Its interrupts are off: the kernel takes what waits
// when it turns them on.
//
// It needs three registers and the condition flags, which wait on the kernel's stack with where
// it goes on (BACK_BYTES). The store that says the processor is out of the host is ordered
// before the read of its word (`dmb ish`), as the host sets the word before it reads whether
// the processor is in the host.
//
// From `cleared` to `last` the host has a thread that it stops start looking again, at `check`;
// at `last` and `ret` the kernel's registers are back and the host takes where it goes on from
// the stack or from x15. The way to the kernel's entry comes after `ret`, so it is not looked at
// again: it goes there anyway.
std::arch::global_asm!(
    ".globl {back}",
    "{back}:",
    "sub sp, sp, #48",
    "stp x0, x1, [sp, #16]",
    "mrs x0, nzcv",
    "stp x15, x0, [sp, #0]",
    "stp x15, x2, [sp, #32]",
    ".globl {check}",
    "{check}:",
    // The end of the kernel's stack, which says which processor this is. On the host's own
    // stack, where the kernel's first instructions run, there is nothing to look at.
    "mov x0, sp",
    load!("x1", "{memory}"),
    "sub x0, x0, x1",
    load!("x2", "{memory_size}"),
    "cmp x0, x2",
    "b.hs 2f",
    "orr x0, x0, #{stack_mask}",
    "add x0, x0, x1",
    "add x0, x0, #1",
    "ldur x2, [x0, #-{processor_at}]",
    load!("x1", "{count}"),
    "cmp x2, x1",
    "b.hs 2f",
    load!("x1", "{in_host}"),
    "strb wzr, [x1, x2]",
    "dmb ish",
    ".globl {cleared}",
    "{cleared}:",
    load!("x1", "{pending}"),
    "ldr x1, [x1, x2, lsl #3]",
    "cbnz x1, 3f",
    "2:",
    "ldr x0, [sp, #8]",
    "msr nzcv, x0",
    "ldr x2, [sp, #40]",
    "ldp x0, x1, [sp, #16]",
    "ldr x15, [sp, #32]",
    ".globl {last}",
    "{last}:",
    "add sp, sp, #48",
    ".globl {ret}",
    "{ret}:",
    "br x15",
    // Something waits, and x0 is the end of the stack.
    "3:",
    "ldur x1, [x0, #-{irqs_on_at}]",
    "cbz x1, 2b",
    "mov x1, #{stack}",
    "sub x1, x0, x1",
    "sub x2, sp, #{record_below}",
    "cmp x2, x1",
    "b.lo 2b",
    "stur xzr, [x0, #-{irqs_on_at}]",
    // The record is at x2; pc, orig_x0 and the address below the stack pointer are where they
    // belong already.
    "str x3, [x2, #24]",
    "stp x4, x5, [x2, #32]",
    "stp x6, x7, [x2, #48]",
    "stp x8, x9, [x2, #64]",
    "stp x10, x11, [x2, #80]",
    "stp x12, x13, [x2, #96]",
    "stp x14, x15, [x2, #112]",
    "stp x16, x17, [x2, #128]",
    "stp x18, x19, [x2, #144]",
    "stp x20, x21, [x2, #160]",
    "stp x22, x23, [x2, #176]",
    "stp x24, x25, [x2, #192]",
    "stp x26, x27, [x2, #208]",
    "stp x28, x29, [x2, #224]",
    "str x30, [x2, #240]",
    "ldp x0, x1, [sp, #16]",
    "stp x0, x1, [x2, #0]",
    "ldr x0, [sp, #40]",
    "str x0, [x2, #16]",
    "add x0, sp, #48",
    "str x0, [x2, #{sp_at}]",
    "ldr x0, [sp, #8]",
    "and x0, x0, #{nzcv}",
    "mov x1, #{el1h}",
    "orr x0, x0, x1",
    "str x0, [sp, #8]",
    "mov x0, #-1",
    "str x0, [sp, #24]",
    "mov sp, x2",
    load!("x0", "{entry}"),
    "br x0",
    back = sym dsx_kernel_back,
    check = sym dsx_kernel_back_check,
    cleared = sym dsx_kernel_back_cleared,
    last = sym dsx_kernel_back_last,
    ret = sym dsx_kernel_back_return,
    memory = sym MEMORY,
    memory_size = sym MEMORY_SIZE,
    count = sym COUNT,
    in_host = sym IN_HOST,
    pending = sym PENDING,
    entry = sym ENTRY,
    stack_mask = const STACK - 1,
    stack = const STACK,
    processor_at = const PROCESSOR_AT,
    irqs_on_at = const IRQS_ON_AT,
    record_below = const PT_BYTES + 16 - BACK_BYTES,
    sp_at = const SP * 8,
    nzcv = const NZCV,
    el1h = const EL1H,
);

// The record the way back makes lies where `record` puts it: its pc, pstate, orig_x0 and
// syscallno are the words the way back keeps first, and the address below the stack pointer is
// the one it keeps again.
const _: () = assert!(PT_BYTES + 16 - BACK_BYTES == 256);
const _: () = assert!(BACK_PC == BACK_BYTES - 16);
const _: () = assert!(PC as u64 * 8 == PT_BYTES + 16 - BACK_BYTES);

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share the words above.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    /// Two kernel stacks of memory, as the kernel's would be, and labels of its code.
    struct Kernel {
        memory: Vec<u64>,
        base: u64,
    }

    const CODE_AT: u64 = 0x10_0000;
    const ENTRY_AT: u64 = CODE_AT + 0x100;
    const ON_AT: u64 = ENTRY_AT + 0x40;
    const OUT_AT: u64 = ENTRY_AT + 0xa0;
    const OUT_RETURN_AT: u64 = OUT_AT + 4;

    impl Kernel {
        fn new() -> Kernel {
            let mut memory = vec![0u64; (3 * STACK / 8) as usize];
            let start = memory.as_mut_ptr() as u64;
            let base = (start + STACK - 1) & !(STACK - 1);
            MEMORY.store(base, Ordering::Release);
            MEMORY_SIZE.store(2 * STACK, Ordering::Release);
            CODE[0].store(CODE_AT, Ordering::Release);
            CODE[1].store(CODE_AT + 0x1000, Ordering::Release);
            // `out` and `flags` are one instruction on ARM64.
            told(ENTRY_AT, ON_AT, OUT_AT, OUT_AT, OUT_RETURN_AT);
            Kernel { memory, base }
        }

        /// The end of the first stack, with its interrupts on or off.
        fn stack(&self, irqs_on: bool) -> u64 {
            let end = self.base + STACK;
            set_word(end - IRQS_ON_AT, u64::from(irqs_on));
            end
        }
    }

    impl Drop for Kernel {
        fn drop(&mut self) {
            ENTRY.store(0, Ordering::Release);
            MEMORY_SIZE.store(0, Ordering::Release);
            CODE[1].store(0, Ordering::Release);
            self.memory.clear();
        }
    }

    fn frame(pc: u64, sp: u64) -> Frame {
        let mut frame = [0; FRAME];
        for (index, value) in frame.iter_mut().enumerate() {
            *value = 0x1000 + index as u64;
        }
        frame[PC] = pc;
        frame[SP] = sp;
        frame[PSTATE] = 0x6000_0000;
        frame
    }

    #[test]
    fn fr48_arm64_kernel_code_with_interrupts_on_is_brought_to_them() {
        let _one = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        let kernel = Kernel::new();
        let end = kernel.stack(true);
        let sp = end - 1024;
        let (pc, record) = bring(&frame(CODE_AT + 0x500, sp)).expect("brought");
        assert_eq!(pc, ENTRY_AT);
        // Right below the address, which is 16 bytes below the stack pointer.
        assert_eq!(record, sp - 16 - PT_BYTES);
        assert_eq!(word(sp - 16), Some(CODE_AT + 0x500));
        // The record is the code's registers, with its stack pointer, its flags at EL1, and
        // no system call.
        assert_eq!(word(record), Some(0x1000));
        assert_eq!(word(record + 30 * 8), Some(0x1000 + 30));
        assert_eq!(word(record + SP as u64 * 8), Some(sp));
        assert_eq!(word(record + PC as u64 * 8), Some(CODE_AT + 0x500));
        assert_eq!(word(record + PSTATE as u64 * 8), Some(0x6000_0005));
        assert_eq!(word(record + (FRAME as u64 + 1) * 8), Some(u64::MAX));
        // And the processor's interrupts are off until the kernel turns them on.
        assert_eq!(word(end - IRQS_ON_AT), Some(0));
    }

    #[test]
    fn fr48_arm64_kernel_code_with_interrupts_off_or_a_stack_out_of_line_goes_on() {
        let _one = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        let kernel = Kernel::new();
        let end = kernel.stack(false);
        assert_eq!(bring(&frame(CODE_AT + 0x500, end - 512)), None);
        let end = kernel.stack(true);
        // A stack pointer that is not 16 bytes aligned has no room the record could be in.
        assert_eq!(bring(&frame(CODE_AT + 0x500, end - 520)), None);
        // Nor does code that is not the kernel's.
        assert_eq!(bring(&frame(CODE_AT + 0x2000, end - 512)), None);
        assert_eq!(word(end - IRQS_ON_AT), Some(1));
    }

    #[test]
    fn fr48_arm64_the_entry_for_interrupts_makes_one_record_at_a_time() {
        let _one = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        let kernel = Kernel::new();
        let end = kernel.stack(true);
        let sp = end - 1024;
        let first = sp - 16 - PT_BYTES;
        // From `on`, with the record at the stack pointer, it starts again with that one.
        assert_eq!(bring(&frame(ON_AT + 8, first)), Some((ENTRY_AT, first)));
        // Once it is given back, a new one goes where the first was: the address is 16 bytes
        // below the stack pointer at `out`, and in x15 at the return.
        set_word(sp - 16, CODE_AT + 0x700);
        kernel.stack(true);
        let (entry, record) = bring(&frame(OUT_AT, sp)).expect("brought");
        assert_eq!((entry, record), (ENTRY_AT, first));
        assert_eq!(word(record + PC as u64 * 8), Some(CODE_AT + 0x700));
        assert_eq!(word(record + SP as u64 * 8), Some(sp));
        kernel.stack(true);
        let mut at_return = frame(OUT_RETURN_AT, sp);
        at_return[X15] = CODE_AT + 0x720;
        let (_, record) = bring(&at_return).expect("brought");
        assert_eq!(record, first);
        assert_eq!(word(record + PC as u64 * 8), Some(CODE_AT + 0x720));
        assert_eq!(word(sp - 16), Some(CODE_AT + 0x720));
    }

    #[test]
    fn nfr5_arm64_a_fault_reported_at_the_entry_for_interrupts_is_the_recorded_instructions() {
        let _one = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        let kernel = Kernel::new();
        let end = kernel.stack(true);
        let sp = end - 1024;
        let before = frame(CODE_AT + 0x500, sp);
        let (pc, record) = bring(&before).expect("brought");
        assert_eq!(word(end - IRQS_ON_AT), Some(0));
        let mut recorded = before;
        recorded[PSTATE] = (before[PSTATE] & NZCV) | EL1H;
        assert_eq!(before_entry(pc, record), Some(recorded));
        // The processor takes interrupts as it did before it was stopped.
        assert_eq!(word(end - IRQS_ON_AT), Some(1));
        // A fault anywhere else is the instruction's own.
        assert_eq!(before_entry(pc + 4, record), None);
        assert_eq!(before_entry(CODE_AT + 0x500, sp), None);
    }

    #[test]
    fn fr48_arm64_a_thread_on_its_way_back_from_the_host_looks_again() {
        let _one = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        let kernel = Kernel::new();
        let end = kernel.stack(true);
        let cleared = at(dsx_kernel_back_cleared);
        let check = at(dsx_kernel_back_check);
        assert_eq!(bring(&frame(cleared, end - 512)), Some((check, end - 512)));
        // At its last two instructions it is as good as in the kernel's code.
        let sp = end - 1024;
        set_word(sp + BACK_PC, CODE_AT + 0x40);
        let last = at(dsx_kernel_back_last);
        let (entry, record) = bring(&frame(last, sp)).expect("brought");
        assert_eq!(entry, ENTRY_AT);
        assert_eq!(word(record + PC as u64 * 8), Some(CODE_AT + 0x40));
        assert_eq!(word(record + SP as u64 * 8), Some(sp + BACK_BYTES));
        kernel.stack(true);
        let mut at_return = frame(at(dsx_kernel_back_return), sp + BACK_BYTES);
        at_return[X15] = CODE_AT + 0x44;
        let (_, record) = bring(&at_return).expect("brought");
        assert_eq!(word(record + PC as u64 * 8), Some(CODE_AT + 0x44));
    }
}
