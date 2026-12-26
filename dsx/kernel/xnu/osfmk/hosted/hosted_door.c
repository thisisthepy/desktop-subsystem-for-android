/* SPDX-License-Identifier: Apache-2.0 */
/*
 * The threads of programs, and the kernel's code that runs in their own compartments.
 *
 * A call of a program, its touch of memory that it does not have, and an interrupt while it runs come to
 * the kernel in the program's compartment, on the thread's own kernel stack, while the processor that runs
 * the thread waits in the host (hosted_way_in.s). What that code needs and the compartment does not have, the
 * host's functions, a page of the kernel's that is not there or another thread, it goes on for in the
 * host's process: at the same instruction, on the same stack and with the same registers. So nothing here
 * is written twice. The code leaves by the touch alone, and hosted_go_outside() is such a touch on purpose.
 *
 * All that a thread leaves behind is in the kernel's memory: its registers in its struct hosted_door, and
 * everything else on its stack.
 */
#include <mach/mach_types.h>
#include <mach/exception_types.h>
#include <mach/i386/syscall_sw.h>
#include <mach/vm_param.h>
#include <kern/assert.h>
#include <kern/ast.h>
#include <kern/cpu_data.h>
#include <kern/cpu_number.h>
#include <kern/misc_protos.h>
#include <kern/policy_internal.h>
#include <kern/recount.h>
#include <kern/task.h>
#include <kern/thread.h>
#include <vm/cpm_internal.h>
#include <vm/pmap.h>
#include <vm/vm_map_xnu.h>
#include <vm/vm_page_internal.h>
#include <i386/commpage/commpage.h>
#include <i386/cpu_data.h>
#include <i386/cpuid.h>
#include <i386/eflags.h>
#include <i386/machine_routines.h>
#include <i386/pmap_internal.h>
#include <i386/seg.h>
#include <i386/thread.h>
#include <i386/trap.h>
#include <i386/trap_internal.h>
#include <os/atomic_private.h>
#include <string.h>

#include <hosted/host_table.h>
#include <hosted/hosted.h>
#include <hosted/hosted_door.h>
#include <hosted/hosted_pages.h>
#include <hosted/hosted_pmap.h>
#include <hosted/hosted_space.h>

extern void mach_call_munger64(x86_saved_state_t *state) __attribute__((noreturn));
extern void unix_syscall64(x86_saved_state_t *state) __attribute__((noreturn));
extern void machdep_syscall64(x86_saved_state_t *state) __attribute__((noreturn));
extern int diagCall64(x86_saved_state_t *state);

/* hosted_way_in.s */
extern void hosted_door_enter(struct hosted_registers *registers, uint64_t code, uint64_t address);
extern void hosted_door_back(struct hosted_registers *registers);
extern void hosted_go_on(const struct hosted_registers *registers, bool interrupts_on)
__attribute__((noreturn));
extern vm_size_t hosted_window_copy(void *to, const void *from, vm_size_t length, bool guarded);
extern bool hosted_window_word(void *to, const void *from, vm_size_t length, bool guarded);
extern bool hosted_ring(unsigned long cpu);
extern const char hosted_door_entered[], hosted_door_back_end[];
extern const char hosted_window_copy_from[], hosted_window_copy_to[];
extern const char hosted_window_word_from[], hosted_window_word_done[], hosted_window_word_to[];
extern const char hosted_window_long_from[], hosted_window_long_done[], hosted_window_long_to[];
extern const char hosted_window_word_left[];
extern const char hosted_ring_done[], hosted_ring_not[], hosted_tables_forget_end[];
extern void hosted_door_work(struct hosted_registers *at, uint64_t code, uint64_t address)
__attribute__((noreturn));

/* The addresses of a program begin here in the kernel's tables of a compartment. */
#define WINDOW                  0xffff800000000000ul

/* The bits of the processor's error code of a page fault, as the host hands it on. */
#define FAULT_WRITE             (1ul << 1)
#define FAULT_FETCH             (1ul << 4)

/* The flags the kernel's code computes with, and those that are always set. */
#define FLAGS_KEPT              0xcd5ul
#define FLAGS_FIXED             0x202ul
/* Those that a program may have, as the host's way back to one keeps them. */
#define FLAGS_OF_PROGRAM        0x250fd5ul

/* Room for all that the host has of a thread's floating point and vector registers. */
#define VECTORS_SIZE            (4 * PAGE_SIZE)
/* What an area as FXSAVE writes it has, and where the parts with values are named in a longer one. */
#define VECTORS_PLAIN           512
#define PARTS_PLAIN             3ul

/* What pass_narrow is asked for: every call of the thread comes to this kernel. */
#define NARROW_ALL              1ul
#define NARROW_WORDS            8

/* What the host's process for a program takes until that runs, about. */
#define PROGRAM_SIZE            (4ul << 20)

/* Of threads that are gone. */
static struct {
	uint64_t came, went, outside;
} totals;

static inline struct hosted_thread *
thread_hosted(thread_t thread)
{
	return thread->machine.hosted;
}

/* Memory of the kernel's whose pages follow each other, by its place there. With zeros. */
static vm_page_t
memory_take(vm_size_t size, void **at)
{
	vm_page_t page = VM_PAGE_NULL;

	if (cpm_allocate(size, &page, 0, 0, TRUE, KMA_ZERO) != KERN_SUCCESS) {
		return VM_PAGE_NULL;
	}
	*at = PHYSMAP_PTOV(ptoa((pmap_paddr_t)VM_PAGE_GET_PHYS_PAGE(page)));
	return page;
}

static void
memory_free(vm_page_t page)
{
	while (page != VM_PAGE_NULL) {
		vm_page_t next = NEXT_PAGE(page);

		*NEXT_PAGE_PTR(page) = VM_PAGE_NULL;
		VM_PAGE_FREE(page);
		page = next;
	}
}

bool
hosted_thread_is_open(thread_t thread)
{
	const struct hosted_thread *hosted = thread_hosted(thread);

	return hosted != NULL && hosted->number != 0 &&
	       hosted->space == current_map()->pmap->pm_space;
}

/* A thread of the host's for `space`. It waits for memory, but not when the host has some and still cannot. */
static unsigned long
host_thread(unsigned long space)
{
	bool again = false;

	for (;;) {
		const uint32_t rooms = hosted_pages_rooms();
		const unsigned long number = hosted_table->guest_open(space);

		if (number != 0) {
			return number;
		}
		if (hosted_table->memory_room(PROGRAM_SIZE) == 1) {
			/* There is memory for it. Somebody else may have had it, but not twice. */
			if (again) {
				return 0;
			}
			again = true;
		} else {
			again = false;
			hosted_pages_wait(rooms);
		}
	}
}

/*
 * On a host without compartments its thread begins once it knows where its own pages are. Its calls go to
 * the host's kernel there unless this one asks for them, and a number of a program's for this kernel would
 * be another call to that one. So it asks for all of them.
 */
static bool
give_host_pages(struct hosted_thread *hosted, vm_map_t map)
{
	static const unsigned long none[NARROW_WORDS];

	if (!hosted_space_thread_pages(map, &hosted->host_at)) {
		return false;
	}
	if (hosted->host_at == 0) {
		return true;
	}
	vm_map_reference(map);
	hosted->host_map = map;
	hosted_table->guest_host_pages(hosted->number, hosted->host_at);
	hosted_table->pass_narrow(hosted->number, none, NARROW_ALL, 0);
	return true;
}

bool
hosted_thread_open(thread_t thread)
{
	struct hosted_thread *hosted = thread_hosted(thread);
	void *at;

	assert(thread == current_thread() && ml_get_interrupts_enabled());
	if (hosted == NULL) {
		vm_page_t page = memory_take(HOSTED_THREAD_SIZE, &at);

		if (page == VM_PAGE_NULL) {
			return false;
		}
		hosted = at;
		hosted->page = page;
		thread->machine.hosted = hosted;
	}
	hosted_thread_close(thread);
	if (!hosted_space_host_pages(current_map())) {
		printf("dsx: a program has no room for the host's %lu pages\n", hosted_table->host_pages);
		return false;
	}
	hosted->space = current_map()->pmap->pm_space;
	hosted->number = host_thread(hosted->space);
	if (hosted->number == 0) {
		printf("dsx: the host made no thread for space %lu\n", hosted->space);
		return false;
	}
	if (!give_host_pages(hosted, current_map())) {
		printf("dsx: a program has no room for the host's %lu pages of a thread\n",
		    hosted_table->host_thread_pages);
		hosted_thread_close(thread);
		return false;
	}
	/* It has the registers of a new one. What the kernel has for it, it gets before it runs. */
	hosted->fs_base = 0;
	hosted->debug_changed = thread->machine.ids != NULL;
	bzero(&hosted->door, sizeof(hosted->door));
	if (hosted_table->inside) {
		/* One that the host has no way in for does not run: its process is ended. */
		(void)hosted_table->guest_inside(hosted->number,
		    (unsigned long)&hosted->registers + sizeof(hosted->registers),
		    (unsigned long)&hosted->door, (unsigned long)hosted_door_enter);
	}
	return true;
}

void
hosted_thread_close(thread_t thread)
{
	struct hosted_thread *hosted = thread_hosted(thread);

	if (hosted != NULL && hosted->number != 0) {
		const bool gone = hosted_table->guest_close(hosted->number) != 0;

		hosted->number = 0;
		if (hosted->host_at != 0) {
			/* Those that the host's thread may be on still are nobody else's as long as the map is there. */
			if (gone) {
				hosted_space_thread_pages_gone(hosted->host_map, hosted->host_at);
			}
			hosted->host_at = 0;
			vm_map_deallocate(hosted->host_map);
			hosted->host_map = VM_MAP_NULL;
		}
	}
}

void
hosted_thread_free(thread_t thread)
{
	struct hosted_thread *hosted = thread_hosted(thread);

	if (hosted == NULL) {
		return;
	}
	hosted_thread_close(thread);
	thread->machine.hosted = NULL;
	os_atomic_add(&totals.came, hosted->came, relaxed);
	os_atomic_add(&totals.went, hosted->went, relaxed);
	os_atomic_add(&totals.outside, hosted->outside, relaxed);
	memory_free(hosted->page);
}

void
hosted_thread_changed(thread_t thread)
{
	struct hosted_thread *hosted = thread_hosted(thread);

	if (hosted != NULL) {
		hosted->changed = true;
	}
}

void
hosted_thread_debug_changed(thread_t thread)
{
	struct hosted_thread *hosted = thread_hosted(thread);

	if (hosted != NULL) {
		hosted->debug_changed = true;
	}
}

unsigned long
hosted_thread_debug(thread_t thread)
{
	const struct hosted_thread *hosted = thread_hosted(thread);

	return hosted == NULL ? 0 : hosted->dr6;
}

bool
hosted_thread_vectors(thread_t thread, void *area, vm_size_t size, uint64_t parts, bool give)
{
	const struct hosted_thread *hosted = thread_hosted(thread);
	const unsigned long number = hosted == NULL ? 0 : hosted->number;
	unsigned long length, features, at;
	char *whole;
	void *memory;
	uint64_t *valued;
	vm_page_t pages;
	bool done = false;

	if (number == 0) {
		return false;
	}
	/* The registers of a thread are with the host once it is out of its compartment. */
	hosted_go_outside();
	pages = memory_take(VECTORS_SIZE, &memory);
	if (pages == VM_PAGE_NULL) {
		return false;
	}
	whole = memory;
	at = hosted_memory_at(ptoa((pmap_paddr_t)VM_PAGE_GET_PHYS_PAGE(pages)));
	length = hosted_table->guest_extended(number, at, VECTORS_SIZE, &features);
	if (length >= VECTORS_PLAIN + sizeof(*valued)) {
		valued = (uint64_t *)(void *)(whole + VECTORS_PLAIN);
		size = MIN(size, length);
		if (give) {
			/* What the kernel knows nothing of stays what it is. */
			const uint64_t others = *valued & ~parts;

			memcpy(whole, area, size);
			*valued = others | (size <= VECTORS_PLAIN ? PARTS_PLAIN : *valued & parts);
			done = hosted_table->guest_set_extended(number, at, length) != 0;
		} else {
			memcpy(area, whole, size);
			if (size > VECTORS_PLAIN) {
				valued = (uint64_t *)(void *)((char *)area + VECTORS_PLAIN);
				*valued &= parts;
			}
			done = true;
		}
	}
	memory_free(pages);
	return done;
}

void
hosted_registers_from(x86_saved_state_t *state, const struct hosted_registers *from)
{
	x86_saved_state64_t *to = saved_state64(state);

	to->rdi = from->rdi;
	to->rsi = from->rsi;
	to->rdx = from->rdx;
	to->r10 = from->r10;
	to->r8 = from->r8;
	to->r9 = from->r9;
	to->r15 = from->r15;
	to->r14 = from->r14;
	to->r13 = from->r13;
	to->r12 = from->r12;
	to->r11 = from->r11;
	to->rbp = from->rbp;
	to->rbx = from->rbx;
	to->rcx = from->rcx;
	to->rax = from->rax;
	to->isf.rip = from->rip;
	to->isf.rflags = from->rflags;
	to->isf.rsp = from->rsp;
}

void
hosted_registers_to(struct hosted_registers *to, const x86_saved_state_t *state)
{
	const x86_saved_state64_t *from = &state->ss_64;

	*to = (struct hosted_registers){
		.r15 = from->r15, .r14 = from->r14, .r13 = from->r13, .r12 = from->r12,
		.rbp = from->rbp, .rbx = from->rbx, .r11 = from->r11, .r10 = from->r10,
		.r9 = from->r9, .r8 = from->r8, .rax = from->rax, .rcx = from->rcx,
		.rdx = from->rdx, .rsi = from->rsi, .rdi = from->rdi,
		.rip = from->isf.rip, .cs = from->isf.cs, .rflags = from->isf.rflags,
		.rsp = from->isf.rsp, .ss = from->isf.ss,
	};
	/*
	 * A processor that goes back to a program makes its flags right by itself, and this kernel counts on
	 * that: a new thread has only the one for interrupts. The host's hypervisor runs nothing with a flag
	 * that cannot be.
	 */
	to->rflags = (to->rflags & FLAGS_OF_PROGRAM) | FLAGS_FIXED;
	if (from->isf.cs == SYSCALL_CS) {
		/* What the instruction that ends a call leaves in them, which is also the short way back. */
		to->rcx = to->rip;
		to->r11 = to->rflags;
	}
}

/* As TASK_VTIMER_CHECK in i386/rtclock_asm.h, and what every entry in x86_64/idt64.s does. */
void
hosted_begins(thread_t thread)
{
	thread->iotier_override = THROTTLE_LEVEL_NONE;
	if (get_threadtask(thread)->vtimers != 0) {
		current_cpu_datap()->cpu_pending_ast |= AST_BSD;
		thread_ast_set(thread, AST_BSD);
	}
}

/* As hndl_syscall in x86_64/idt64.s. */
void
hosted_call(x86_saved_state_t *state)
{
	x86_saved_state64_t *registers = saved_state64(state);
	thread_t thread = current_thread();
	const uint32_t number = (uint32_t)registers->rax;

	registers->isf.trapno = T_SYSCALL;
	registers->isf.err = registers->rax;
	registers->isf.cs = SYSCALL_CS;
	switch ((number & SYSCALL_CLASS_MASK) >> SYSCALL_CLASS_SHIFT) {
	case SYSCALL_CLASS_MACH:
		thread->syscalls_mach++;
		(void)ml_set_interrupts_enabled(TRUE);
		mach_call_munger64(state);
	case SYSCALL_CLASS_UNIX:
		thread->syscalls_unix++;
		(void)ml_set_interrupts_enabled(TRUE);
		unix_syscall64(state);
	case SYSCALL_CLASS_MDEP:
		(void)ml_set_interrupts_enabled(TRUE);
		machdep_syscall64(state);
	case SYSCALL_CLASS_DIAG:
		if (diagCall64(state)) {
			thread_exception_return();
		}
		(void)ml_set_interrupts_enabled(TRUE);
		i386_exception(EXC_SYSCALL, 0x6000, 1);
	default:
		(void)ml_set_interrupts_enabled(TRUE);
		i386_exception(EXC_SYSCALL, number, 1);
	}
	/* i386_exception() ends in thread_exception_return() too, though it does not say so. */
	thread_exception_return();
}

void
hosted_touch(x86_saved_state_t *state, uint64_t address, unsigned long access)
{
	x86_saved_state64_t *registers = saved_state64(state);
	const unsigned int how = access & (HOSTED_ACCESS_READ | HOSTED_ACCESS_WRITE | HOSTED_ACCESS_EXECUTE);

	registers->isf.cs = USER64_CS;
	(void)ml_set_interrupts_enabled(TRUE);
	if (access & HOSTED_ACCESS_REFUSED) {
		/* The page may be there, and the host had no memory to show it with. */
		for (;;) {
			const uint32_t rooms = hosted_pages_rooms();

			if (hosted_table->memory_room(HOSTED_PIECE_PAGES * PAGE_SIZE) == 1) {
				break;
			}
			hosted_pages_wait(rooms);
		}
	}
	if (hosted_space_touch(current_map()->pmap, address, how)) {
		return;
	}
	registers->isf.trapno = T_PAGE_FAULT;
	registers->isf.err = T_PF_USER | (how & HOSTED_ACCESS_WRITE ? T_PF_WRITE : 0) |
	    (how & HOSTED_ACCESS_EXECUTE ? T_PF_EXECUTE : 0);
	registers->cr2 = address;
	(void)ml_set_interrupts_enabled(FALSE);
	user_trap(state);
}

void
hosted_broken_off(thread_t thread, x86_saved_state_t *state)
{
	x86_saved_state64_t *registers = saved_state64(state);

	registers->isf.cs = USER64_CS;
	hosted_take_from_program(registers);
	if (*ast_pending() != AST_NONE && commpage_is_in_pfz64(registers->isf.rip)) {
		/* It is in code that is not to be stopped, and asks for what waits when it is through. */
		registers->rbx = (registers->rbx & ~0xfffffffful) | 1;
		thread_hosted(thread)->lets_be = true;
	}
}

bool
hosted_thread_owes(thread_t thread)
{
	const struct hosted_thread *hosted = thread_hosted(thread);

	return (*ast_pending() != AST_NONE && !hosted->lets_be) || hosted->changed ||
	       hosted->debug_changed || hosted_vectors_owed(thread) || !hosted_thread_is_open(thread);
}

/* From hosted_door_enter, at the beginning of the thread's stack, with interrupts off. */
void
hosted_door_work(struct hosted_registers *at, uint64_t code, uint64_t address)
{
	thread_t thread = current_thread();
	x86_saved_state_t *state = USER_STATE(thread);
	struct hosted_thread *hosted = thread_hosted(thread);

	hosted_registers_from(state, at);
	if (code == HOSTED_INSIDE_INTERRUPT) {
		/* What the interrupt does begins with whose time it was. */
		hosted_broken_off(thread, state);
		thread_exception_return();
	}
	recount_leave_user();
	hosted_begins(thread);
	if (code == 0) {
		hosted->came++;
		saved_state64(state)->rax = at->number;
		hosted_call(state);
	}
	hosted_touch(state, address, code & FAULT_WRITE ? HOSTED_ACCESS_WRITE :
	    code & FAULT_FETCH ? HOSTED_ACCESS_EXECUTE : HOSTED_ACCESS_READ);
	thread_exception_return();
}

void
hosted_door_ends(void)
{
	thread_t thread;
	struct hosted_thread *hosted;

	if (!hosted_is_inside()) {
		return;
	}
	thread = current_thread();
	hosted = thread_hosted(thread);
	thread->iotier_override = THROTTLE_LEVEL_NONE;
	if (hosted_thread_owes(thread)) {
		hosted_go_outside();
		return;
	}
	hosted_registers_to(&hosted->registers, USER_STATE(thread));
	recount_enter_user();
	hosted->lets_be = false;
	/* What is touched from here on stays where it is for as long as the thread lives. */
	current_cpu_datap()->cpu_hosted_inside = 0;
	hosted_door_back(&hosted->registers);
	/* It left the compartment before that, and is in the kernel still. */
	recount_leave_user();
}

/* Whether `ip` is one of the host's functions: a call of one is left at its first instruction. */
static bool
is_host_call(uint64_t ip)
{
	const uint64_t *word = (const uint64_t *)hosted_table;
	const uint64_t *const end = word + sizeof(*hosted_table) / sizeof(*word);

	for (; word < end; word++) {
		if (*word == ip) {
			return true;
		}
	}
	return false;
}

/* Where code goes on that left the compartment at `ip`: elsewhere where it did what only ring 0 may do. */
static uint64_t
goes_on_at(uint64_t ip)
{
	static const struct {
		const char *from, *end, *to;
	} ways[] = {
		{ hosted_window_copy_from, hosted_window_copy_to, hosted_window_copy_to },
		{ hosted_window_word_from, hosted_window_word_done, hosted_window_word_left },
		{ hosted_window_word_done, hosted_window_word_to, hosted_window_word_to },
		{ hosted_window_long_from, hosted_window_long_done, hosted_window_word_left },
		{ hosted_window_long_done, hosted_window_long_to, hosted_window_long_to },
		{ (const char *)hosted_ring, hosted_ring_done, hosted_ring_not },
		{ (const char *)hosted_tables_forget, hosted_tables_forget_end, hosted_tables_forget_end },
	};

	for (size_t i = 0; i < sizeof(ways) / sizeof(ways[0]); i++) {
		if (ip >= (uint64_t)ways[i].from && ip < (uint64_t)ways[i].end) {
			return (uint64_t)ways[i].to;
		}
	}
	return ip;
}

/*
 * This stands on the part of the thread's stack that is kept for hosted_to_program(), and the code that left
 * below it, whose frames are not to be touched.
 */
bool
hosted_went_outside(thread_t thread, bool interrupts_on)
{
	struct hosted_thread *hosted = thread_hosted(thread);
	const unsigned long *words = hosted->door.words;
	uint64_t ip = words[HOSTED_DOOR_IP], sp = words[HOSTED_DOOR_SP], bp = words[5];
	const uint64_t flags = (words[HOSTED_DOOR_FLAGS] & FLAGS_KEPT) | FLAGS_FIXED;
	const uint64_t own = (uint64_t)thread->kernel_stack;
	const uint64_t others = current_cpu_datap()->cpu_int_stack_top;
	struct hosted_registers *record;

	hosted->fs_base = words[HOSTED_DOOR_FSBASE];
	if (ip >= (uint64_t)hosted_door_back && ip < (uint64_t)hosted_door_back_end) {
		return true;
	}
	hosted->went++;
	if (ip >= (uint64_t)hosted_door_enter && ip < (uint64_t)hosted_door_entered) {
		/* It is not on its stack yet. What it came with is in the registers. */
		ip = (uint64_t)hosted_door_entered;
		sp = hosted->stack;
		bp = 0;
		interrupts_on = false;
	}
	ip = goes_on_at(ip);

	/* In the kernel's code, or at a call of the host's, on this stack or in an interrupt. */
	if (!((ip >= vm_kernel_stext && ip < vm_kernel_etext) || is_host_call(ip)) ||
	    !((sp <= hosted->stack && sp >= own + 1024) ||
	    (!interrupts_on && sp <= others && sp >= others - INTSTACK_SIZE + 1024))) {
		return false;
	}

	*(uint64_t *)(sp - 8) = ip;
	*(uint64_t *)(sp - 16) = flags;
	record = (struct hosted_registers *)((sp - 16 - sizeof(*record)) & ~15ul);
	*record = (struct hosted_registers){
		.rax = words[0], .rcx = words[1], .rdx = words[2], .rbx = words[3],
		.rsp = sp, .rbp = bp, .rsi = words[6], .rdi = words[7],
		.r8 = words[8], .r9 = words[9], .r10 = words[10], .r11 = words[11],
		.r12 = words[12], .r13 = words[13], .r14 = words[14], .r15 = words[15],
		.rip = ip, .rflags = flags,
	};
	hosted_go_on(record, interrupts_on);
}

/*
 * Where the compartment shows the kernel the `length` bytes at `other` of the current thread's program, or
 * NULL when the code is not in it, or the bytes are not that program's or not all shown.
 */
static void *
window(vm_map_t map, vm_map_offset_t other, vm_size_t length)
{
	const struct hosted_thread *hosted;
	vm_map_offset_t end;

	if (map == VM_MAP_NULL || !hosted_is_inside()) {
		return NULL;
	}
	hosted = thread_hosted(current_thread());
	if (hosted == NULL || map->pmap->pm_space != hosted->space ||
	    os_add_overflow(other, length, &end) ||
	    other < hosted_table->user_start || end > hosted_table->user_end ||
	    (other < HOSTED_INSIDE_GAP_END && end > HOSTED_INSIDE_GAP)) {
		return NULL;
	}
	return (void *)(WINDOW + other);
}

static bool
guarded(void)
{
	return (cpuid_leaf7_features() & CPUID_LEAF7_FEATURE_SMAP) != 0;
}

vm_size_t
hosted_window_bytes(vm_map_t map, vm_map_offset_t other, void *kernel, vm_size_t length, bool write)
{
	void *there = window(map, other, length);

	if (there == NULL) {
		return 0;
	}
	return length - (write ? hosted_window_copy(there, kernel, length, guarded()) :
	       hosted_window_copy(kernel, there, length, guarded()));
}

bool
hosted_window_one(vm_map_t map, vm_map_offset_t other, void *kernel, vm_size_t length, bool write)
{
	void *there = window(map, other, length);

	return there != NULL && (write ? hosted_window_word(there, kernel, length, guarded()) :
	       hosted_window_word(kernel, there, length, guarded()));
}

/*
 * Most of what wakes a thread wakes it on a processor that has nothing to do and sleeps in the host. That
 * takes one word of the kernel's memory and one event of the host's, which the program's process has too, so
 * the call goes on in the compartment. A processor that runs something is brought out of it by the host alone.
 *
 * The processor says that it sleeps before it looks for interrupts a last time, and this writes the interrupt
 * before it reads that a last time, so one of the two sees the other. When the process ends in between, the
 * host looks for what it left.
 */
void
hosted_send(int cpu, unsigned long bit)
{
	const volatile unsigned long *sleeps = hosted_table->timer_asks;

	if (sleeps != NULL && hosted_is_inside()) {
		sleeps += HOSTED_ASKS_FIRST + 2 * hosted_table->processors + cpu;
		if (*sleeps != 0) {
			(void)__atomic_fetch_or(cpu_datap(cpu)->cpu_hosted_pending, bit, __ATOMIC_SEQ_CST);
			__atomic_thread_fence(__ATOMIC_SEQ_CST);
			/* It may have the interrupt already. That the host sends it once more changes nothing. */
			if (*sleeps != 0 && hosted_ring((unsigned long)cpu)) {
				return;
			}
		}
	}
	hosted_table->interrupt_send((unsigned long)cpu, bit);
}

void
hosted_counter_unknown(void)
{
	struct hosted_thread *hosted = thread_hosted(current_thread());

	if (hosted != NULL) {
		hosted->door.clock = 1;
	}
	hosted_go_outside();
}

/* With no lock and from any state of the kernel. */
void
hosted_programs_report(void)
{
	thread_t thread = current_thread();
	const struct hosted_thread *hosted = thread == THREAD_NULL ? NULL : thread_hosted(thread);
	uint64_t came = totals.came, went = totals.went, outside = totals.outside;
	char text[192];

	if (hosted != NULL) {
		came += hosted->came;
		went += hosted->went;
		outside += hosted->outside;
	}
	(void)snprintf(text, sizeof(text), "dsx: programs made %llu calls in their compartments, which were "
	    "left %llu times, and %llu outside of them\n", came, went, outside);
	hosted_print(text);
}
