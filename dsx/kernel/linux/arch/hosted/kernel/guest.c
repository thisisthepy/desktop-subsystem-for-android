// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A task that runs a guest process: the host runs the process's code in its compartment, and
 * the task is here whenever that code needs the kernel.
 */

#include <linux/build_bug.h>
#include <linux/gfp.h>
#include <linux/mm.h>
#include <linux/nospec.h>
#include <linux/printk.h>
#include <linux/ptrace.h>
#include <linux/resume_user_mode.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/sched/task.h>
#include <linux/seccomp.h>
#include <linux/signal.h>
#include <linux/stddef.h>
#include <linux/uaccess.h>

#include <asm/host.h>
#include <asm/host_pages.h>
#include <asm/hw_breakpoint.h>
#include <asm/pass.h>
#include <asm/processor.h>
#include <asm/syscall.h>
#include <asm/unistd.h>

typedef long (*hosted_syscall_t)(unsigned long, unsigned long, unsigned long,
				 unsigned long, unsigned long, unsigned long);
extern const hosted_syscall_t hosted_syscalls[];
extern const unsigned long hosted_syscall_count;

void hosted_regs_whole(struct task_struct *task)
{
	struct thread_struct *thread = &task->thread;

	BUILD_BUG_ON(sizeof(struct thread_struct) - offsetof(struct thread_struct, regs) <
		     HOSTED_REGISTERS * sizeof(unsigned long));

	unsigned long result = regs_return_value(&thread->regs);

	if (thread->whole || !thread->guest)
		return;
	/* A thread that is gone has no registers to give: the next run ends the task. */
	if (hosted_host->guest_registers(thread->guest, (unsigned long *)&thread->regs))
		thread->whole = true;
	/*
	 * The thread still holds the call's number or argument where the result goes; what the
	 * kernel has there is the result so far.
	 */
	if (thread->in_syscall)
		syscall_set_return_value(task, &thread->regs, 0, result);
}

void hosted_regs_change(struct task_struct *task)
{
	hosted_regs_whole(task);
	task->thread.changed = true;
}

static void guest_syscall(struct pt_regs *regs)
{
	bool traced = test_thread_flag(TIF_SYSCALL_TRACE);
	bool step = test_thread_flag(TIF_SINGLESTEP);
	unsigned long arguments[6];
	long number;

#ifdef __x86_64__
	/* A stack pointer off a word ends the kernel where it first shows, not later. */
	asm volatile("testb $7, %%spl\n\tjz 1f\n\tud2\n1:" ::: "cc");
#endif
	current->thread.in_syscall = true;
	hosted_syscall_enter(regs);
	if (traced || step || hosted_syscall_needs_registers(syscall_get_nr(current, regs)))
		hosted_regs_whole(current);
	if (traced && ptrace_report_syscall_entry(regs))
		return;
	/*
	 * After the debugger, as on x86-64 and ARM64: the filter judges the call that is made. What
	 * it says instead of a call it refuses is the result. It may ask another process, which may
	 * change the call.
	 */
	if (secure_computing())
		goto done;
	number = syscall_get_nr(current, regs);
	current_thread_info()->told = NULL;
	if (number >= 0 && number < hosted_syscall_count) {
		number = array_index_nospec(number, hosted_syscall_count);
		syscall_get_arguments(current, regs, arguments);
		hosted_pass_before(regs, number);
		syscall_set_return_value(current, regs, 0,
					 hosted_syscalls[number](arguments[0], arguments[1],
								 arguments[2], arguments[3],
								 arguments[4], arguments[5]));
		hosted_pass_after(regs, number);
	} else if (number != -1) {
		/* A call the processor's Linux does not have. -1 is one a debugger took away. */
		syscall_set_return_value(current, regs, -ENOSYS, 0);
	}
done:
	/* The call was the one instruction of a step: that ends here, before the next one. */
	if (traced || step)
		ptrace_report_syscall_exit(regs, step);
}

static void guest_signals(struct pt_regs *regs)
{
	struct thread_struct *thread = &current->thread;
	struct ksignal signal;
	bool handled;

	hosted_regs_whole(current);
	handled = get_signal(&signal);
	/* A debugger that gave the thread other registers says so here: no call is made again. */
	if (syscall_get_nr(current, regs) == -1)
		thread->in_syscall = false;
	if (handled) {
		bool step = test_thread_flag(TIF_SINGLESTEP);

		/* A handler runs: the call it broke off fails, or is made again after it. */
		if (thread->in_syscall) {
			switch (syscall_get_return_value(current, regs)) {
			case -ERESTART_RESTARTBLOCK:
			case -ERESTARTNOHAND:
				syscall_set_return_value(current, regs, -EINTR, 0);
				break;
			case -ERESTARTSYS:
				if (!(signal.ka.sa.sa_flags & SA_RESTART)) {
					syscall_set_return_value(current, regs, -EINTR, 0);
					break;
				}
				fallthrough;
			case -ERESTARTNOINTR:
				hosted_syscall_again(regs, false);
				break;
			}
			thread->in_syscall = false;
			thread->broke = false;
		}
		/* The handler's frame has the program's own flags, and a step ends at its entry. */
		if (step)
			user_disable_single_step(current);
		signal_setup_done(hosted_signal_frame(&signal, regs), &signal, step);
		thread->changed = true;
		return;
	}
	/* No handler runs: a call that a signal broke off is made again. */
	if (thread->in_syscall) {
		switch (syscall_get_return_value(current, regs)) {
		case -ERESTARTNOHAND:
		case -ERESTARTSYS:
		case -ERESTARTNOINTR:
			hosted_syscall_again(regs, false);
			thread->changed = true;
			break;
		case -ERESTART_RESTARTBLOCK:
			/*
			 * Where the host's kernel carries out restart_syscall itself, it goes on with
			 * the host's own call: one of this kernel's is made again here instead.
			 */
			if (hosted_host->passes && !thread->broke) {
				hosted_syscall_here(regs);
				thread->restart_here = true;
				break;
			}
			hosted_syscall_again(regs, true);
			thread->changed = true;
			break;
		}
		thread->in_syscall = false;
		thread->broke = false;
	}
	restore_saved_sigmask();
}

static void guest_memory(struct pt_regs *regs, const struct hosted_left *left)
{
	void __user *address = (void __user *)left->address;
	struct thread_struct *thread = &current->thread;
	int error = -EFAULT;

	/* Outside the addresses a process has, there is nothing the kernel could bring. */
	if (left->address >= hosted_user_start && left->address < hosted_user_end)
		error = hosted_user_fault(left->address, left->detail, true);
	/* What a handler reads of the fault: a page fault of user code, and how it touched. */
	hosted_note_memory_fault(thread, left->address, left->detail, error == -EACCES);
	switch (error) {
	case 0:
		return;
	case -ENOMEM:
		pagefault_out_of_memory();
		return;
	case -EACCES:
		hosted_regs_whole(current);
		force_sig_fault(SIGSEGV, SEGV_ACCERR, address);
		return;
	case -EIO:
		hosted_regs_whole(current);
		force_sig_fault(SIGBUS, BUS_ADRERR, address);
		return;
	default:
		hosted_regs_whole(current);
		force_sig_fault(SIGSEGV, SEGV_MAPERR, address);
	}
}


/* Give the host's new thread the extended state its maker left for it. */
/*
 * The host let the thread go (HOSTED_LEFT_AWAY): the task waits, holding no processor, until
 * the thread asks for something, and the loop runs it again then. When the kernel wants the
 * thread first (a signal, or work for its way back to its code), the host takes it back, and it
 * asks; the task waits for that without heeding signals, which it has seen already.
 */
static void guest_away(struct thread_struct *thread)
{
	unsigned long wanted = _TIF_SIGPENDING | _TIF_NOTIFY_SIGNAL | _TIF_NOTIFY_RESUME |
			       _TIF_UPROBE;
	bool taken = false;

	for (;;) {
		unsigned long waited;

		set_current_state(taken ? TASK_IDLE : TASK_INTERRUPTIBLE);
		/* The host holds the task while it keeps it, for the interrupt that wakes it. */
		get_task_struct(current);
		waited = hosted_host->guest_wait(thread->guest, (unsigned long)current);
		if (waited != HOSTED_WAIT_KEPT)
			put_task_struct(current);
		if (waited == HOSTED_WAIT_ASKED)
			break;
		if (!taken && (read_thread_flags() & wanted)) {
			__set_current_state(TASK_RUNNING);
			hosted_host->guest_take(thread->guest);
			taken = true;
			continue;
		}
		schedule();
	}
	__set_current_state(TASK_RUNNING);
}

void hosted_guest_away(void)
{
	guest_away(&current->thread);
}

void hosted_guest_interrupt(void)
{
	unsigned long tasks[16];
	unsigned long count, at;

	do {
		count = hosted_host->guests_woken(tasks, ARRAY_SIZE(tasks));
		for (at = 0; at < count && at < ARRAY_SIZE(tasks); at++) {
			struct task_struct *task = (struct task_struct *)tasks[at];

			wake_up_process(task);
			/* The task still holds itself: this is never the last hold. */
			put_task_struct(task);
		}
	} while (count == ARRAY_SIZE(tasks));
}

static bool take_extended(struct thread_struct *thread)
{
	bool taken;

	if (!thread->extended)
		return true;
	taken = hosted_host->guest_set_extended(thread->guest, __pa(thread->extended),
						thread->extended_length);
	free_pages(thread->extended, HOSTED_EXTENDED_ORDER);
	thread->extended = 0;
	return taken;
}

void hosted_guest(void)
{
	struct thread_struct *thread = &current->thread;
	struct pt_regs *regs = &thread->regs;
	struct hosted_left left;
	bool asked = false;

	for (;;) {
		unsigned long work;

		/*
		 * The host's thread exists before anything is asked of it: a signal that waits
		 * for a new thread needs the thread's extended state for its frame.
		 */
		/*
		 * Interrupts are off from the look at what waits to the run: one that arrives
		 * in between is kept, and the host returns from the run at once for it.
		 */
		if (!thread->guest) {
			thread->guest = hosted_host->guest_open(current->mm->context.space);
			if (!thread->guest || !hosted_host_thread_pages() || !take_extended(thread)) {
				pr_err("hosted: the host cannot run a thread of this process\n");
				do_group_exit(SIGKILL);
			}
		}
		/*
		 * A thread that was let go and asked waits for its request to be taken, which the
		 * run does before anything else is asked of the thread.
		 */
		if (asked) {
			asked = false;
			local_irq_disable();
			goto run;
		}
		hosted_pass_enter();
		if (test_thread_flag(TIF_SINGLESTEP))
			hosted_step_prepare(regs);
		hosted_keys_prepare(current);
		local_irq_disable();
		/* The breakpoints of the processor, when the host thread has others. */
		if (hosted_debug_owed(current)) {
			local_irq_enable();
			hosted_debug_give(current);
			continue;
		}
		work = read_thread_flags();
		if (work & _TIF_NEED_RESCHED) {
			local_irq_enable();
			schedule();
			continue;
		}
		/* Before signals: one that came meanwhile is for the thread after the instruction. */
		if (work & _TIF_UPROBE) {
			local_irq_enable();
			hosted_regs_change(current);
			uprobe_notify_resume(regs);
			continue;
		}
		if (work & (_TIF_SIGPENDING | _TIF_NOTIFY_SIGNAL)) {
			local_irq_enable();
			guest_signals(regs);
			continue;
		}
		if (work & _TIF_NOTIFY_RESUME) {
			local_irq_enable();
			if (IS_ENABLED(CONFIG_RSEQ))
				hosted_regs_whole(current);
			resume_user_mode_work(regs);
			continue;
		}
		/* A call of this kernel's own that a signal broke off, made again as it was. */
		if (thread->restart_here) {
			local_irq_enable();
			thread->restart_here = false;
			guest_syscall(regs);
			continue;
		}
run:
		thread->in_syscall = false;
		thread->broke = false;
		hosted_host->guest_run(thread->guest, (unsigned long *)regs, thread->changed,
				       &left);
		thread->whole = false;
		thread->changed = false;
		/* What waits is handled as interrupts come on again: it finds the process's code. */
		thread->broken_off = left.reason == HOSTED_LEFT_INTERRUPT;
		local_irq_enable();
		thread->broken_off = false;

		/* No system call: what reads the registers finds that in the call's number. */
		if (left.reason != HOSTED_LEFT_SYSCALL)
			hosted_no_syscall(regs);
		switch (left.reason) {
		case HOSTED_LEFT_SYSCALL:
			guest_syscall(regs);
			break;
		case HOSTED_LEFT_MEMORY:
			guest_memory(regs, &left);
			break;
		case HOSTED_LEFT_FAULT:
			hosted_regs_whole(current);
			hosted_guest_fault(regs, &left);
			break;
		case HOSTED_LEFT_INTERRUPT:
			break;
		case HOSTED_LEFT_AWAY:
			guest_away(thread);
			asked = true;
			break;
		case HOSTED_LEFT_BROKEN:
			/* As if the thread had made the call here and a signal broke it off. */
			hosted_syscall_broken(regs, left.address, left.detail);
			thread->in_syscall = true;
			thread->broke = true;
			if (!signal_pending(current)) {
				/*
				 * Nothing for the thread: the host's kernel makes the call again.
				 * The thread is given all its registers back, so every one is
				 * taken from the host first: those the run did not hand over
				 * would otherwise go back as they were before the run. The host
				 * writes neither the call's number nor its first argument, which
				 * hosted_syscall_broken() kept, and the result stays.
				 */
				hosted_regs_whole(current);
				hosted_syscall_again(regs, false);
				thread->changed = true;
				thread->in_syscall = false;
				thread->broke = false;
			}
			break;
		default:
			do_group_exit(SIGKILL);
		}
	}
}
