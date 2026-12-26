/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_SWITCH_TO_H
#define _ASM_HOSTED_SWITCH_TO_H

#include <linux/percpu-defs.h>

#include <asm-generic/switch_to.h>

/*
 * Leave the running task's stack, keeping where it stood in *keep, and go on with the stack
 * at take. It returns in the task that owns that stack, with the task that was left.
 */
struct task_struct *hosted_switch_stack(unsigned long *keep, unsigned long take,
					struct task_struct *left);

/*
 * The task that each processor switched to last, or NULL before its first switch. Unlike with
 * cpu_curr_snapshot() nobody waits for the lock of the processor's run queue, so it can be asked for while
 * one is held, or by whoever reports on a processor that stands still. As with that one, the task is there
 * until an RCU reader, or whoever has interrupts off, is done with it.
 */
DECLARE_PER_CPU(struct task_struct *, hosted_runs);

/* Where a new kernel thread begins: its function and the argument are in its frame. */
void hosted_thread_start(void);

/* Where a task made by a guest process's fork or clone begins. */
void hosted_fork_start(void);

/*
 * struct hosted_switch_frame, and how a new task's frame leads to where it begins
 * (hosted_frame_kernel(), hosted_frame_fork()).
 */
#if defined(CONFIG_HOSTED_WASM)
#include <asm/switch_to_wasm.h>
#elif defined(CONFIG_HOSTED_ARM64)
#include <asm/switch_to_arm64.h>
#else
#include <asm/switch_to_x86_64.h>
#endif

#endif
