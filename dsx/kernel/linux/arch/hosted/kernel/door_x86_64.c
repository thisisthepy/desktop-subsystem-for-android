// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A program's system calls in its own compartment, its writes to pages it does not have, and its
 * processor's interrupts while it runs: the kernel's code runs for them there, on the task's own kernel
 * stack, while the processor that runs the task waits in the host.
 *
 * What a call needs that is not in the compartment, the host's calls, a page that is not there or
 * another task, it goes on for in the kernel's process: at the same instruction, on the same stack
 * and with the same registers, up to the call's end. So nothing here is written twice. The code that
 * touches what is not there leaves by that alone, and hosted_go_outside() is such a touch on purpose.
 *
 * All that a thread leaves behind is in the kernel's memory: its registers in its struct hosted_door,
 * and everything else on its stack.
 */

#include <linux/atomic.h>
#include <linux/bug.h>
#include <linux/cache.h>
#include <linux/compiler.h>
#include <linux/init.h>
#include <linux/irqflags.h>
#include <linux/kallsyms.h>
#include <linux/kernel.h>
#include <linux/mm.h>
#include <linux/mman.h>
#include <linux/overflow.h>
#include <linux/printk.h>
#include <linux/resume_user_mode.h>
#include <linux/sched.h>
#include <linux/string.h>
#include <linux/thread_info.h>
#include <linux/unaligned.h>
#include <linux/vmalloc.h>

#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>
#include <asm/hw_breakpoint.h>
#include <asm/inside.h>
#include <asm/irqflags.h>
#include <asm/processor.h>
#include <asm/queue.h>
#include <asm/spent.h>
#include <asm/sections.h>
#include <asm/stack.h>
#include <asm/syscall.h>
#include <asm/tlbflush.h>
#include <asm/unistd.h>

/* The host's table is in its own memory, which no compartment has. The kernel reads a copy. */
static struct hosted_host table __ro_after_init;
/* The host's own, which only the kernel's process can read. */
static const unsigned long *outside __ro_after_init;

/* inside_x86_64.S */
asmlinkage void hosted_inside(struct pt_regs *regs, unsigned long code, unsigned long address);
extern const char hosted_inside_tail[], hosted_inside_tail_end[];
asmlinkage void hosted_take_over(struct pt_regs *record, struct hosted_door *door,
				 unsigned long irqs_on);

/* The addresses of a program begin here in the kernel's tables of a compartment. */
#define WINDOW	0xffff800000000000UL

/* CPUID 7, EBX: the processor refuses ring 0 a program's page (SMAP). */
#define FEATURES	7
#define FEATURE_SMAP	(1u << 20)

void __init hosted_inside_begins(const struct hosted_host *host)
{
	unsigned int a = FEATURES, b, c = 0, d;

	if (!host->inside)
		return;
	table = *host;
	/*
	 * The host may keep the holder of a lock from running once that is a program's thread, and whoever
	 * waits for the lock would spin until it runs again. No thread enters then, and each call leaves its
	 * compartment.
	 */
	if (IS_ENABLED(CONFIG_SMP) && !IS_ENABLED(CONFIG_HOSTED_LOCK_WAIT)) {
		static const char spins[] =
			"hosted: this kernel's locks spin, so its code stays out of the compartments (CONFIG_HOSTED_LOCK_WAIT)\n";

		host->print(spins, sizeof(spins) - 1);
		table.inside = 0;
		hosted_host = &table;
		return;
	}
	outside = (const unsigned long *)host;
	hosted_host = &table;
	asm("cpuid" : "+a" (a), "=b" (b), "+c" (c), "=d" (d));
	hosted_inside_smap = b & FEATURE_SMAP;
	hosted_inside_window = WINDOW;
}

void hosted_go_outside(void)
{
	/* Back in the kernel's process the same instruction reads it. */
	if (hosted_is_inside())
		(void)READ_ONCE(*outside);
	/* Whoever took the call over changed what is said of the thread. */
	barrier();
}

/*
 * Most of what wakes a task wakes it on a processor that has nothing to do and sleeps in the host. That
 * takes one word of the kernel's memory and one event of the host's, which the program's process has a
 * handle to, so the call goes on here. A processor that runs something is brought out of it by the
 * kernel's process alone.
 *
 * The processor says that it sleeps before it looks for interrupts a last time, and this writes the
 * interrupt before it reads that a last time, so one of the two sees the other. A process that ends in
 * between rings nobody: the host then looks for what it left (Shared::missed in the host's time.rs).
 */
bool hosted_inside_send(unsigned int cpu, unsigned long interrupt)
{
	const unsigned long *sleeps = hosted_host->timer_asks;

	if (!hosted_is_inside() || !sleeps)
		return false;
	sleeps += HOSTED_ASKS_SLEEPS(hosted_host->processors) + cpu;
	if (!READ_ONCE(*sleeps))
		return false;
	atomic_long_or(interrupt, (atomic_long_t *)&hosted_irq_pending[cpu]);
	smp_mb__after_atomic();
	/* It may have the interrupt already. That it gets it once more from the host changes nothing. */
	return READ_ONCE(*sleeps) && hosted_ring(cpu);
}

static unsigned long door_stack(void)
{
	return (unsigned long)hosted_stack_end() - HOSTED_DOOR_STACK;
}

void hosted_door_open(void)
{
	struct thread_struct *thread = &current->thread;

	if (!hosted_host->inside)
		return;
	/* The registers that hosted_take_over() keeps go below this, above the thread's. */
	if (WARN_ON_ONCE(hosted_stack_pointer < door_stack() + 512))
		return;
	memset(&thread->door, 0, sizeof(thread->door));
	/* A thread whose host has no way in leaves its compartment for each call. */
	hosted_host->guest_inside(thread->guest, door_stack(), (unsigned long)&thread->door,
				  (unsigned long)hosted_inside);
}

/* Whether the program has nothing in the `length` bytes from `start`, now. */
static bool nothing_in(unsigned long start, unsigned long length)
{
	unsigned long end;

	/* The call refuses a range that has no end. */
	return check_add_overflow(start, length, &end) || hosted_space_empty(current->mm, start, end);
}

/*
 * The calls that change the program's memory, as far as their arguments tell what each comes to. The host
 * is needed for pages that the program loses. Without any it is the kernel's own work: to note a new
 * mapping, or what one that nobody touched may be used for.
 *
 * It is what is likely, and decides nothing but the way. A call that needs the host after all leaves in the
 * middle, as any other does, but holds the lock of the program's memory as it does.
 */
static bool changes_outside(const struct pt_regs *regs)
{
	unsigned long start = regs->di, length = regs->si, brk;

	switch (regs->orig_ax) {
	case __NR_mmap:
		return (regs->r10 & MAP_FIXED) && !nothing_in(start, length);
	case __NR_brk:
		brk = READ_ONCE(current->mm->brk);
		return start && start < brk &&
		       !nothing_in(PAGE_ALIGN(start), PAGE_ALIGN(brk) - PAGE_ALIGN(start));
	case __NR_mprotect:
	case __NR_pkey_mprotect:
		/* What stays there to be read is changed in the compartment (mm/space.c). */
		return !(regs->dx & PROT_READ) && !nothing_in(start, length);
	case __NR_mremap:
		return (regs->r10 & MREMAP_FIXED) || !nothing_in(start, length);
	case __NR_madvise:
		if (current->thread.door.files_to)
			return false;
		switch ((int)regs->dx) {
		case MADV_NORMAL:
		case MADV_RANDOM:
		case MADV_SEQUENTIAL:
		case MADV_DONTFORK:
		case MADV_DOFORK:
		case MADV_HUGEPAGE:
		case MADV_NOHUGEPAGE:
		case MADV_DONTDUMP:
		case MADV_DODUMP:
		case MADV_WIPEONFORK:
		case MADV_KEEPONFORK:
			return false;
		case MADV_DONTNEED:
		case MADV_FREE:
			return !nothing_in(start, length);
		}
		return true;
	}
	/* munmap */
	return !current->thread.door.files_to && !nothing_in(start, length);
}

/*
 * A call that takes away what a program has of files alone, no page of which is its own, frees nothing that
 * the host has to take back. So all that is left for the host's process of the program is to have those
 * pages no more, which the thread does itself at the call's end. What a call takes otherwise goes on in the
 * kernel's process, as does this one where a page of the program's comes to it meanwhile.
 */
static void takes_files(const struct pt_regs *regs)
{
	unsigned long start = regs->di, end, length = regs->si;
	struct hosted_door *door = &current->thread.door;
	struct mm_struct *mm = current->mm;
	struct vm_area_struct *vma;
	bool files = false;

	if (regs->orig_ax != __NR_munmap &&
	    (regs->orig_ax != __NR_madvise || (int)regs->dx != MADV_DONTNEED))
		return;
	if (!PAGE_ALIGNED(start) || check_add_overflow(start, PAGE_ALIGN(length), &end) ||
	    nothing_in(start, length) || !mmap_read_trylock(mm))
		return;
	VMA_ITERATOR(vmi, mm, start);
	for_each_vma_range(vmi, vma, end) {
		files = vma->vm_file && !vma->anon_vma &&
			!(vma->vm_flags & (VM_PFNMAP | VM_MIXEDMAP | VM_IO | VM_HUGETLB));
		if (!files)
			break;
	}
	mmap_read_unlock(mm);
	if (!files)
		return;
	door->files_from = start;
	door->files_to = end;
	door->changes_only = true;
}

/*
 * The calls that leave the compartment first, since each does most of its work outside of it: it takes
 * some of the program's memory away, changes its threads, waits for a time or for another process, or
 * makes code.
 */
static bool begins_outside(const struct pt_regs *regs)
{
	switch (regs->orig_ax) {
	case __NR_mmap:
	case __NR_munmap:
	case __NR_mremap:
	case __NR_mprotect:
	case __NR_pkey_mprotect:
	case __NR_brk:
	case __NR_madvise:
		return changes_outside(regs);
	case __NR_process_madvise:
	case __NR_mlock:
	case __NR_mlock2:
	case __NR_munlock:
	case __NR_mlockall:
	case __NR_munlockall:
	case __NR_shmat:
	case __NR_shmdt:
	case __NR_membarrier:
	case __NR_clone:
	case __NR_clone3:
	case __NR_fork:
	case __NR_vfork:
	case __NR_execve:
	case __NR_execveat:
	case __NR_exit:
	case __NR_exit_group:
	case __NR_unshare:
	case __NR_rt_sigreturn:
	case __NR_rt_sigsuspend:
	case __NR_rt_sigtimedwait:
	case __NR_pause:
	case __NR_nanosleep:
	case __NR_clock_nanosleep:
	case __NR_sched_yield:
	case __NR_wait4:
	case __NR_waitid:
	case __NR_ptrace:
	case __NR_process_vm_readv:
	case __NR_process_vm_writev:
	case __NR_mount:
	case __NR_umount2:
	case __NR_pivot_root:
	case __NR_reboot:
	case __NR_bpf:
	case __NR_seccomp:
	case __NR_sync:
	case __NR_syncfs:
	case __NR_fsync:
	case __NR_fdatasync:
		return true;
	}
	return false;
}

/*
 * What the way back to the program does in the kernel's process alone (hosted_guest). A restartable
 * sequence is broken off with all of the thread's registers, which only that process has.
 */
#define WORK	(_TIF_NEED_RESCHED | _TIF_UPROBE | _TIF_SIGPENDING | _TIF_NOTIFY_SIGNAL | \
		 (IS_ENABLED(CONFIG_RSEQ) ? _TIF_NOTIFY_RESUME : 0))
/* A thread that somebody watches: more of its registers are asked for. */
#define WATCHED	(_TIF_SYSCALL_TRACE | _TIF_SINGLESTEP)

/*
 * The end of what the thread came for, whose registers go to `at`, on the thread's stack. It goes on in
 * its program with what is there, unless the kernel's process took the work over: `taken` is set in what
 * this returns then, and hosted_guest() has the thread go on.
 */
static struct hosted_door *ends(struct pt_regs *at)
{
	struct thread_struct *thread = &current->thread;

	local_irq_disable();
	/*
	 * What a call put off to its end, as the last hold of a file that it closed (task_work_add()). With
	 * anything that leaves the compartment all of it is done there.
	 */
	while (!(WORK & _TIF_NOTIFY_RESUME) &&
	       (read_thread_flags() & (WORK | _TIF_NOTIFY_RESUME)) == _TIF_NOTIFY_RESUME) {
		local_irq_enable();
		resume_user_mode_work(&thread->regs);
		local_irq_disable();
	}
	if ((read_thread_flags() & WORK) || thread->changed || READ_ONCE(thread->home_left) ||
	    READ_ONCE(thread->wanted) || hosted_debug_owed(current))
		hosted_go_outside();
	else
		thread->in_syscall = false;
	*at = thread->regs;
	return &thread->door;
}

/* The start of it: nothing changed yet. */
static void begins(bool changes_only)
{
	struct hosted_door *door = &current->thread.door;

	door->owes = 0;
	door->changes_only = changes_only;
	door->lost = 0;
	door->gained = 0;
	door->files_from = 0;
	door->files_to = 0;
}

/* One call. */
asmlinkage __visible struct hosted_door *hosted_inside_work(struct pt_regs *at)
{
	struct pt_regs *regs = &current->thread.regs;
	long number = at->orig_ax;

	*regs = *at;
	begins(number == __NR_mprotect || number == __NR_pkey_mprotect);
	local_irq_enable();
	takes_files(regs);
	if (begins_outside(regs) || (read_thread_flags() & WATCHED))
		hosted_go_outside();
	hosted_guest_syscall(regs);
	return ends(at);
}

/* The bits of the processor's error code of a page fault. */
#define FAULT_WRITE	(1UL << 1)
#define FAULT_FETCH	(1UL << 4)

/*
 * The interrupts of the processor that wait, for which the host stopped the thread in its program. They
 * come as this turns them on, and find that the program ran (hosted_irq_deliver_pending). Another task
 * that is to run, a signal and a call of the host's go on in the kernel's process, as in a call.
 */
static void take_interrupts(struct thread_struct *thread)
{
	thread->broken_off = true;
	local_irq_enable();
	thread->broken_off = false;
}

/*
 * One touch of memory that the program does not have, as `code` says it: the processor brings it here
 * without the host. A new page is queued for the program's process (mm/queue_x86_64.c), and the host's
 * thread there takes it from the host before the program goes on. All else goes on in the kernel's
 * process, as a call does.
 */
asmlinkage __visible struct hosted_door *hosted_inside_touch(struct pt_regs *at, unsigned long code,
							     unsigned long address)
{
	struct pt_regs *regs = &current->thread.regs;

	*regs = *at;
	begins(false);
	if (code == HOSTED_INSIDE_INTERRUPT) {
		take_interrupts(&current->thread);
		return ends(at);
	}
	local_irq_enable();
	if (read_thread_flags() & WATCHED)
		hosted_go_outside();
	/* What another thread queued may be all there is to it. The process has that first. */
	if (hosted_queue_waits(current->mm))
		return ends(at);
	hosted_guest_memory(regs, address, code & FAULT_WRITE ? HOSTED_ACCESS_WRITE :
					   code & FAULT_FETCH ? HOSTED_ACCESS_EXECUTE :
								HOSTED_ACCESS_READ);
	return ends(at);
}

/* Whether the thread came for a touch or an interrupt, and for no call. */
static bool at_touch(const struct thread_struct *thread)
{
	return (long)thread->regs.orig_ax == -1;
}

/* Whether `ip` is one of the host's calls: a call into the host is left at its first instruction. */
static bool host_call(unsigned long ip)
{
	const unsigned long *word = (const unsigned long *)&table;
	const unsigned long *end = word + sizeof(table) / sizeof(*word);

	for (; word < end; word++)
		if (*word == ip)
			return true;
	return false;
}

/*
 * Whether `ip` is the kernel's code: its own, or what was made of a program of BPF's. The kernel does
 * not know the latter by its address when it was a classic one, as the filters of system calls are, so
 * its memory says it, which is the only kind that is made to be run.
 */
static bool is_code(unsigned long ip)
{
	const struct vm_struct *area;

	if (core_kernel_text(ip) || kernel_text_address(ip))
		return true;
	area = is_vmalloc_addr((void *)ip) ? find_vm_area((void *)ip) : NULL;
	return area && (area->flags & VM_FLUSH_RESET_PERMS);
}

/*
 * The place in the kernel's code that left at `ip`: of a call of the host's and of hosted_go_outside(),
 * whoever called that. A call of the host's is left with the address it returns to on top of the stack.
 * hosted_go_outside() may have a frame of its own there, with whatever its caller had in the registers it
 * keeps, so the first of the values that is the kernel's code is its caller.
 */
static unsigned long left_from(unsigned long ip, unsigned long sp)
{
	const unsigned long *values = (const unsigned long *)sp;
	unsigned int at;

	if (!host_call(ip) && ip - (unsigned long)hosted_go_outside >= 64)
		return ip;
	for (at = 0; at < 8 && (unsigned long)(values + at) < door_stack(); at++) {
		unsigned long value = READ_ONCE(values[at]);

		if (core_kernel_text(value))
			return value;
	}
	return ip;
}

/* The flags the kernel's code computes with, and the one that is always set. */
#define FLAGS_KEPT	0xcd5UL
#define FLAGS_FIXED	0x202UL

bool hosted_went_outside(unsigned long irqs_on)
{
	struct thread_struct *thread = &current->thread;
	struct hosted_door *door = &thread->door;
	const unsigned long *words = door->words;
	unsigned long ip = READ_ONCE(words[HOSTED_DOOR_IP]);
	unsigned long sp = READ_ONCE(words[HOSTED_DOOR_SP]);
	unsigned long flags = READ_ONCE(words[HOSTED_DOOR_FLAGS]);
	unsigned long mended = hosted_user_fixup(ip);
	unsigned long bottom = (unsigned long)hosted_stack_end() - THREAD_SIZE;
	struct pt_regs *record;

	if (mended)
		ip = mended;
	/* It stands on this stack, with room for its registers below, and in the kernel's code. */
	if (sp > door_stack() || sp < bottom + 1024 ||
	    (!host_call(ip) && !is_code(ip))) {
		pr_err("hosted: %s[%d] left the kernel at %lx, with its stack at %lx\n",
		       current->comm, task_pid_nr(current), ip, sp);
		return false;
	}
	hosted_spent_left(at_touch(thread) ? HOSTED_SPENT_MEMORY : thread->regs.orig_ax,
			  left_from(ip, sp));
	/* The rest of the program's registers were in thread->regs as the call began. */
	thread->fsbase = words[HOSTED_DOOR_FSBASE];
	thread->gsbase = words[HOSTED_DOOR_GSBASE];
	thread->whole = true;
	thread->changed = true;
	WRITE_ONCE(thread->wanted, false);
	/* The call was at its end, and only its way back is left. */
	if (ip >= (unsigned long)hosted_inside_tail && ip < (unsigned long)hosted_inside_tail_end)
		goto done;

	/* As the host leaves the registers of code that an interrupt broke off (interrupt_x86_64.S). */
	put_unaligned(ip, (unsigned long *)(sp - 8));
	put_unaligned((flags & FLAGS_KEPT) | FLAGS_FIXED, (unsigned long *)(sp - 16));
	record = (struct pt_regs *)ALIGN_DOWN(sp - 16 - sizeof(*record), 16);
	*record = (struct pt_regs) {
		.ax = words[0], .cx = words[1], .dx = words[2], .bx = words[3],
		.sp = sp, .bp = words[5], .si = words[6], .di = words[7],
		.r8 = words[8], .r9 = words[9], .r10 = words[10], .r11 = words[11],
		.r12 = words[12], .r13 = words[13], .r14 = words[14], .r15 = words[15],
		.orig_ax = -1, .ip = ip, .flags = flags,
	};
	WRITE_ONCE(door->taken, 1);
	hosted_take_over(record, door, irqs_on);
	WRITE_ONCE(door->taken, 0);
done:
	WRITE_ONCE(door->state, HOSTED_DOOR_USER);
	return true;
}
