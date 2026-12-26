// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What assembly needs to know from C.
 */

#include <linux/kbuild.h>
#include <linux/stddef.h>
#include <linux/thread_info.h>

#include <asm/door.h>
#include <asm/ptrace.h>

int main(void)
{
	/* The size of a task's kernel stack. */
	DEFINE(HOSTED_THREAD_SIZE, THREAD_SIZE);
	/* Where the registers an interrupt of the kernel's own code gives back are kept. */
#ifdef CONFIG_HOSTED_ARM64
	OFFSET(HOSTED_PT_REGS, pt_regs, regs);
	OFFSET(HOSTED_PT_SP, pt_regs, sp);
	OFFSET(HOSTED_PT_PC, pt_regs, pc);
	OFFSET(HOSTED_PT_PSTATE, pt_regs, pstate);
	DEFINE(HOSTED_PT_SIZE, sizeof(struct pt_regs));
#else
	OFFSET(HOSTED_PT_AX, pt_regs, ax);
	OFFSET(HOSTED_PT_CX, pt_regs, cx);
	OFFSET(HOSTED_PT_DX, pt_regs, dx);
	OFFSET(HOSTED_PT_SI, pt_regs, si);
	OFFSET(HOSTED_PT_DI, pt_regs, di);
	OFFSET(HOSTED_PT_R8, pt_regs, r8);
	OFFSET(HOSTED_PT_R9, pt_regs, r9);
	OFFSET(HOSTED_PT_R10, pt_regs, r10);
	OFFSET(HOSTED_PT_R11, pt_regs, r11);
	OFFSET(HOSTED_PT_SP, pt_regs, sp);
	OFFSET(HOSTED_PT_BP, pt_regs, bp);
	OFFSET(HOSTED_PT_BX, pt_regs, bx);
	OFFSET(HOSTED_PT_R12, pt_regs, r12);
	OFFSET(HOSTED_PT_R13, pt_regs, r13);
	OFFSET(HOSTED_PT_R14, pt_regs, r14);
	OFFSET(HOSTED_PT_R15, pt_regs, r15);
#endif
	OFFSET(HOSTED_DOOR_TAKEN, hosted_door, taken);
	OFFSET(HOSTED_DOOR_BACK, hosted_door, back);
	OFFSET(HOSTED_DOOR_OWES, hosted_door, owes);
	DEFINE(HOSTED_ASKS_AT, HOSTED_SLOT_ASKED);
	DEFINE(HOSTED_ASKS_CHANGES, HOSTED_ASKED_CHANGES);
	return 0;
}
