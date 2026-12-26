/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Where a processor that runs the kernel's own code takes an interrupt, as a machine's
 * processor does between two instructions, on ARM64.
 *
 * A processor is a host thread. When an interrupt waits for one that runs the kernel's code
 * with interrupts on, the host stops the thread where it is, turns its interrupts off, and
 * writes what it was doing on its stack: the address it was at 16 bytes below where its stack
 * pointer was (which AAPCS64 keeps 16 bytes aligned), and right below that its registers as a
 * struct pt_regs, with its condition flags in pstate. The thread then goes on at
 * hosted_interrupt_entry with its stack pointer at that record. Every register the record
 * does not give back here is one a C function keeps, so the code it was in finds them all as
 * they were.
 *
 * ARM64 has no instruction that returns to an address on the stack, so one register carries the
 * address back: x15, which the kernel's code never uses (the Makefile reserves it), so no code
 * loses a value there. x18 is the host's own and is never touched either.
 *
 * The host tells the kernel's code from this one by the labels it was given (init_IRQ): from
 * hosted_interrupt_on, where the processor takes interrupts again, to the last instruction, the
 * host does not stack a second record on the first. It sends the thread to the start with the
 * record it has, or, once the record is given back, makes a new one where the first was: from
 * hosted_interrupt_out the address to go on at is 16 bytes below the stack pointer, and at
 * hosted_interrupt_return it is in x15. So however often interrupts come, one record at a time
 * is on a stack.
 */

#include <linux/linkage.h>
#include <generated/asm-offsets.h>
#include <asm/stack.h>

	.text

SYM_CODE_START(hosted_interrupt_entry)
	mov	x0, sp
	bl	hosted_interrupt
	/* It returns with interrupts off. A call that left a compartment goes on here too (door.c). */
SYM_INNER_LABEL(hosted_interrupt_resume, SYM_L_GLOBAL)
	/* The end of this stack, as hosted_stack_end() finds it: */
	mov	x0, sp
	adrp	x1, hosted_memory_base
	ldr	x1, [x1, :lo12:hosted_memory_base]
	sub	x0, x0, x1
	orr	x0, x0, #(HOSTED_THREAD_SIZE - 1)
	add	x0, x0, x1
	add	x0, x0, #1
	mov	x2, #1
	str	x2, [x0, #-HOSTED_STACK_IRQS_ON * 8]
SYM_INNER_LABEL(hosted_interrupt_on, SYM_L_GLOBAL)
	/*
	 * One that came after hosted_interrupt() last looked found interrupts off, and the host
	 * left it waiting: it is taken now. The processor may be another one by now, if the task
	 * was preempted, and the stack says which.
	 */
	ldr	x2, [x0, #-HOSTED_STACK_CPU * 8]
	adrp	x1, hosted_irq_pending
	ldr	x1, [x1, :lo12:hosted_irq_pending]
	ldr	x3, [x1, x2, lsl #3]
	cbz	x3, 1f
	str	xzr, [x0, #-HOSTED_STACK_IRQS_ON * 8]
	b	hosted_interrupt_entry
1:
	/* And here one whose interrupts are off, which stay so. */
SYM_INNER_LABEL(hosted_interrupt_back, SYM_L_GLOBAL)
	ldr	x15, [sp, #HOSTED_PT_PSTATE]
	msr	nzcv, x15
	ldp	x0, x1, [sp, #HOSTED_PT_REGS + 0 * 8]
	ldp	x2, x3, [sp, #HOSTED_PT_REGS + 2 * 8]
	ldp	x4, x5, [sp, #HOSTED_PT_REGS + 4 * 8]
	ldp	x6, x7, [sp, #HOSTED_PT_REGS + 6 * 8]
	ldp	x8, x9, [sp, #HOSTED_PT_REGS + 8 * 8]
	ldp	x10, x11, [sp, #HOSTED_PT_REGS + 10 * 8]
	ldp	x12, x13, [sp, #HOSTED_PT_REGS + 12 * 8]
	ldr	x14, [sp, #HOSTED_PT_REGS + 14 * 8]
	ldp	x16, x17, [sp, #HOSTED_PT_REGS + 16 * 8]
	ldr	x30, [sp, #HOSTED_PT_REGS + 30 * 8]
	add	sp, sp, #(HOSTED_PT_SIZE + 16)
SYM_INNER_LABEL(hosted_interrupt_out, SYM_L_GLOBAL)
SYM_INNER_LABEL(hosted_interrupt_flags, SYM_L_GLOBAL)
	ldr	x15, [sp, #-16]
SYM_INNER_LABEL(hosted_interrupt_return, SYM_L_GLOBAL)
	br	x15
SYM_CODE_END(hosted_interrupt_entry)
