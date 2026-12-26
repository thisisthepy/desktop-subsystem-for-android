/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Where a program's system call, or its touch of memory it does not have, enters the kernel's code in its
 * compartment, and where the kernel's process goes on with one that left it, on ARM64 (door.c).
 */

#include <linux/linkage.h>

#include <asm/door.h>
#include <generated/asm-offsets.h>

	.text

/*
 * void hosted_inside(struct pt_regs *regs, unsigned long code, unsigned long address)
 *
 * As the one of inside_x86_64.S, with the syndrome for `code`. What the host keeps of the thread is where
 * TPIDR_EL1 says, which only the thread itself, at EL1 in its compartment, reads: between
 * hosted_inside_tail and its end nothing is taken over any more, and a call that was taken over before
 * goes the other way.
 */
SYM_FUNC_START(hosted_inside)
	stp	x29, x30, [sp, #-16]!
	mov	x29, sp
	cbnz	x1, 2f
	bl	hosted_inside_work
1:
	ldp	x29, x30, [sp], #16
SYM_INNER_LABEL(hosted_inside_tail, SYM_L_GLOBAL)
	ldr	w1, [x0, #HOSTED_DOOR_TAKEN]
	cbnz	w1, 3f
	ldr	w1, [x0, #HOSTED_DOOR_OWES]
	cbz	w1, 4f
	mrs	x3, tpidr_el1
	ldr	x1, [x3, #HOSTED_SLOT_ASKED]
	orr	x1, x1, #HOSTED_ASKED_CHANGES
	str	x1, [x3, #HOSTED_SLOT_ASKED]
4:
	ret
SYM_INNER_LABEL(hosted_inside_tail_end, SYM_L_GLOBAL)
2:
	bl	hosted_inside_touch
	b	1b
3:
	ldr	x9, [x0, #HOSTED_DOOR_BACK]
	mov	sp, x9
	ldp	x19, x20, [sp, #0]
	ldp	x21, x22, [sp, #16]
	ldp	x23, x24, [sp, #32]
	ldp	x25, x26, [sp, #48]
	ldp	x27, x28, [sp, #64]
	ldp	x29, x30, [sp, #80]
	add	sp, sp, #96
	ret
SYM_FUNC_END(hosted_inside)

/*
 * void hosted_take_over(struct pt_regs *record, struct hosted_door *door, unsigned long irqs_on)
 *
 * Called with interrupts off. Goes on with the registers in `record`, which is written as the host
 * writes one for an interrupt, and returns when hosted_inside() is over.
 */
SYM_FUNC_START(hosted_take_over)
	sub	sp, sp, #96
	stp	x19, x20, [sp, #0]
	stp	x21, x22, [sp, #16]
	stp	x23, x24, [sp, #32]
	stp	x25, x26, [sp, #48]
	stp	x27, x28, [sp, #64]
	stp	x29, x30, [sp, #80]
	mov	x9, sp
	str	x9, [x1, #HOSTED_DOOR_BACK]
	ldr	x19, [x0, #HOSTED_PT_REGS + 19 * 8]
	ldp	x20, x21, [x0, #HOSTED_PT_REGS + 20 * 8]
	ldp	x22, x23, [x0, #HOSTED_PT_REGS + 22 * 8]
	ldp	x24, x25, [x0, #HOSTED_PT_REGS + 24 * 8]
	ldp	x26, x27, [x0, #HOSTED_PT_REGS + 26 * 8]
	ldp	x28, x29, [x0, #HOSTED_PT_REGS + 28 * 8]
	mov	sp, x0
	/* With interrupts on it goes on as after one, and takes those that came meanwhile first. */
	cbz	x2, 1f
	b	hosted_interrupt_resume
1:
	b	hosted_interrupt_back
SYM_FUNC_END(hosted_take_over)
