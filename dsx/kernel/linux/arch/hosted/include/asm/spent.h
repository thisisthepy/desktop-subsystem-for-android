/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_SPENT_H
#define _ASM_HOSTED_SPENT_H

/*
 * Where the time of the guest's requests goes inside the kernel, for a kernel made to be measured
 * (CONFIG_HOSTED_TEST_SPENT, kernel/spent.c). The host sees how long a request took. Only the kernel
 * knows for how much of that the task ran, waited for a processor or slept, and what it asked the
 * host for. In every other kernel each of these is nothing.
 */

#include <linux/mm_types.h>
#include <linux/types.h>

/* What the kernel asks the host for on behalf of a request. */
enum hosted_spent_what {
	/* Bytes of a process's own memory, by how many at once: 8, 256, less than a page, or more. */
	HOSTED_SPENT_READ_WORD,
	HOSTED_SPENT_READ_SHORT,
	HOSTED_SPENT_READ_PART,
	HOSTED_SPENT_READ_PAGES,
	HOSTED_SPENT_WROTE_WORD,
	HOSTED_SPENT_WROTE_SHORT,
	HOSTED_SPENT_WROTE_PART,
	HOSTED_SPENT_WROTE_PAGES,
	/* A page copied in a process's memory, or moved there out of the kernel's, or brought here. */
	HOSTED_SPENT_COPIED,
	HOSTED_SPENT_HOMED,
	HOSTED_SPENT_BROUGHT,
	/* A process was waited for until none of its threads reaches what was taken away. */
	HOSTED_SPENT_SETTLED,
	HOSTED_SPENT_WHATS,
};

#ifdef CONFIG_HOSTED_TEST_SPENT
/* The code of a call, HOSTED_SPENT_MEMORY or another request left its compartment at `at` in the middle. */
void hosted_spent_left(long number, unsigned long at);
#else
static inline void hosted_spent_left(long number, unsigned long at)
{
}
#endif

/* Why the host was told of a part of an address space (mm/space.c). */
enum hosted_spent_why {
	/* The page a process touched, and those around it. */
	HOSTED_SPENT_FAULT,
	/* A flush: of the whole address space, of a range of it, of one page. */
	HOSTED_SPENT_FLUSH_ALL,
	/* One of an address space that others change at the same time. */
	HOSTED_SPENT_FLUSH_BESIDE,
	/* One of an address space that nobody uses any more. */
	HOSTED_SPENT_FLUSH_ENDED,
	HOSTED_SPENT_FLUSH_RANGE,
	HOSTED_SPENT_FLUSH_PAGE,
	/* Anything else, as memory a driver gives or the end of a run. */
	HOSTED_SPENT_OTHER,
	HOSTED_SPENT_WHYS,
};

/* What became of the page that a program touched, by which its touches are told apart (mm/fault.c). */
enum hosted_spent_touch {
	/* A new page, and one that was only read so far, so that it was the one page of zeros. */
	HOSTED_SPENT_TOUCH_NEW,
	HOSTED_SPENT_TOUCH_ZERO,
	/* Written to while others may have it: it was copied, or nobody had it any more. */
	HOSTED_SPENT_TOUCH_COPIED,
	HOSTED_SPENT_TOUCH_ALONE,
	/* It was in the tables, as fork leaves it, but the program had not used it. */
	HOSTED_SPENT_TOUCH_UNUSED,
	/* A page of a file, or of memory that is shared: it was there, or had to be read first. */
	HOSTED_SPENT_TOUCH_FILE,
	HOSTED_SPENT_TOUCH_FILE_READ,
	/* All else, as a page that another thread touched just before. */
	HOSTED_SPENT_TOUCH_REST,
	HOSTED_SPENT_TOUCHES,
};

/* What a thread left for that is no system call. */
#define HOSTED_SPENT_MEMORY	(-1L)
#define HOSTED_SPENT_REST	(-2L)

#ifdef CONFIG_HOSTED_TEST_SPENT
/* The current task had the host do `what` for a file since `began`, on hosted_spent_now()'s clock (kernel/waits.c). */
void hosted_waits_host(const char *what, u64 began);
/* The current task begins a request at `now`, for the look at those that take long (kernel/waits.c). */
void hosted_waits_begins(u64 now);
/* Says in the log what the named threads waited for since this was last asked. */
void hosted_waits_say(void);

/* What a task's request began with. */
struct hosted_spent_began {
	u64 at;
	u64 ran;
	u64 queued;
	unsigned long slept;
};

/* The current task begins what `number` is, a system call's or one of the above, and is done with it. */
void hosted_spent_begins(struct hosted_spent_began *began, long number);
void hosted_spent_ends(const struct hosted_spent_began *began);

u64 hosted_spent_now(void);
/* What the current task had the host do since `since`, on hosted_spent_now()'s clock. */
void hosted_spent_did(enum hosted_spent_what what, u64 since);
void hosted_spent_reached(unsigned long count, bool write, u64 since);
/*
 * The tables were gone through once: the host was told of `pages` pages that are there, in `runs` calls
 * that also tell of those that are not, and `known` pages were passed over as it knew them.
 */
void hosted_spent_told(enum hosted_spent_why why, unsigned long runs, unsigned long pages,
		       unsigned long known);
/*
 * A program's touch is over, which found `before` in the tables for its page and left `after`.
 * `anonymous` is whether the page is of no file, `write` whether it was a write, and `fault` what the
 * kernel said to it, with VM_FAULT_MAJOR also when that was before it was asked once more.
 */
void hosted_spent_touched(pte_t before, pte_t after, bool anonymous, bool write, vm_fault_t fault);
/* What the tables hold for the page at `address`, with the lock of the address space (mm/space.c). */
pte_t hosted_page_entry(struct mm_struct *mm, unsigned long address);
/* How many pages the host was told of for `why` since the start, and how many it was known to know. */
void hosted_spent_told_of(enum hosted_spent_why why, u64 *pages, u64 *known);
/* How often the tables were gone through for `why` since the start. */
u64 hosted_spent_told_times(enum hosted_spent_why why);

/* Says all of it in the kernel's log, since the start. */
void hosted_spent_say(void);
#else
struct hosted_spent_began {
};

static inline void hosted_waits_host(const char *what, u64 began)
{
}

static inline void hosted_waits_say(void)
{
}

static inline void hosted_spent_begins(struct hosted_spent_began *began, long number)
{
}

static inline void hosted_spent_ends(const struct hosted_spent_began *began)
{
}

static inline u64 hosted_spent_now(void)
{
	return 0;
}

static inline void hosted_spent_did(enum hosted_spent_what what, u64 since)
{
}

static inline void hosted_spent_reached(unsigned long count, bool write, u64 since)
{
}

static inline void hosted_spent_told(enum hosted_spent_why why, unsigned long runs,
				     unsigned long pages, unsigned long known)
{
}

static inline void hosted_spent_touched(pte_t before, pte_t after, bool anonymous, bool write,
					vm_fault_t fault)
{
}

static inline pte_t hosted_page_entry(struct mm_struct *mm, unsigned long address)
{
	return __pte(0);
}

static inline void hosted_spent_say(void)
{
}

static inline void hosted_spent_told_of(enum hosted_spent_why why, u64 *pages, u64 *known)
{
	*pages = 0;
	*known = 0;
}

static inline u64 hosted_spent_told_times(enum hosted_spent_why why)
{
	return 0;
}

#endif

#endif
