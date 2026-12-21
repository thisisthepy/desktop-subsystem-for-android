/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
/*
 * Where a processor that runs the kernel's own code takes an interrupt, as a machine's
 * processor does between two instructions.
 *
 * A processor is a host thread. When an interrupt waits for one that runs the kernel's code
 * with interrupts on, the host stops the thread where it is, turns its interrupts off, and
 * writes what it was doing on its stack: the flags and the address it was at just below where
 * its stack pointer was, as a call would have left them, and below those, 16 bytes aligned,
 * its registers as a struct pt_regs. The thread then goes on at hosted_interrupt_entry with
 * its stack pointer at that record. Every register the record does not give back here is one
 * a C function keeps, so the code it was in finds them all as they were.
 *
 * The host tells the kernel's code from this one by the labels it was given (init_IRQ): from
 * hosted_interrupt_on, where the processor takes interrupts again, to the last instruction,
 * the host does not stack a second record on the first. It sends the thread to the start
 * with the record it has, or, once the record is given back, makes a new one where the first
 * was. So however often interrupts come, one record at a time is on a stack.
 */

#include <linux/linkage.h>

#include <generated/asm-offsets.h>
#include <asm/stack.h>

	.text
SYM_CODE_START(hosted_interrupt_entry)
	cld
	/* A stack pointer off a word ends the kernel where it first shows, not later. */
	testb	$7, %spl
	jnz	2f
	movq	%rsp, %rdi
	call	hosted_interrupt
	/* It returns with interrupts off. The end of this stack, as hosted_stack_end() finds it: */
	movq	%rsp, %rax
	movq	hosted_memory_base(%rip), %rcx
	subq	%rcx, %rax
	orq	$(HOSTED_THREAD_SIZE - 1), %rax
	leaq	1(%rax, %rcx), %rax
	movq	$1, -HOSTED_STACK_IRQS_ON * 8(%rax)
SYM_INNER_LABEL(hosted_interrupt_on, SYM_L_GLOBAL)
	/*
	 * One that came after hosted_interrupt() last looked found interrupts off, and the host
	 * left it waiting: it is taken now. The processor may be another one by now, if the task
	 * was preempted, and the stack says which.
	 */
	movq	-HOSTED_STACK_CPU * 8(%rax), %rdx
	movq	hosted_irq_pending(%rip), %rcx
	cmpq	$0, (%rcx, %rdx, 8)
	je	1f
	movq	$0, -HOSTED_STACK_IRQS_ON * 8(%rax)
	jmp	hosted_interrupt_entry
1:
	testb	$7, HOSTED_PT_SP(%rsp)
	jnz	2f
	movq	HOSTED_PT_AX(%rsp), %rax
	movq	HOSTED_PT_CX(%rsp), %rcx
	movq	HOSTED_PT_DX(%rsp), %rdx
	movq	HOSTED_PT_SI(%rsp), %rsi
	movq	HOSTED_PT_DI(%rsp), %rdi
	movq	HOSTED_PT_R8(%rsp), %r8
	movq	HOSTED_PT_R9(%rsp), %r9
	movq	HOSTED_PT_R10(%rsp), %r10
	movq	HOSTED_PT_R11(%rsp), %r11
	movq	HOSTED_PT_SP(%rsp), %rsp
SYM_INNER_LABEL(hosted_interrupt_out, SYM_L_GLOBAL)
	leaq	-16(%rsp), %rsp
SYM_INNER_LABEL(hosted_interrupt_flags, SYM_L_GLOBAL)
	popfq
SYM_INNER_LABEL(hosted_interrupt_return, SYM_L_GLOBAL)
	ret
2:
	ud2
SYM_CODE_END(hosted_interrupt_entry)
