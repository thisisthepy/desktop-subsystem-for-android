// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * x_fr2_a_programs_memory_is_only_used_where_it_is_and_is_closed_again
 *
 * What the kernel's code inside a program's compartment relies on (asm/direct.h), as far as code in the
 * kernel's process can see it: here it does nothing, each instruction that may only run inside has a
 * place to go on at outside, which closes the program's memory and says what is left, and no range that
 * goes past the program's addresses is used.
 */

#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/printk.h>
#include <linux/string.h>

#include <asm/direct.h>
#include <asm/door.h>
#include <asm/host.h>

#define AC	0x40000

/* Goes on at `fixup` as code that left with these registers, and with the program's memory open. */
static unsigned long goes_on(unsigned long fixup, unsigned long result, unsigned long left, u32 *old,
			     bool *open)
{
	unsigned long flags;

	asm volatile("pushfq\n\t"
		     "orq %[ac], (%%rsp)\n\t"
		     "popfq\n\t"
		     "call *%[fixup]\n\t"
		     "pushfq\n\t"
		     "popq %[flags]\n\t"
		     "pushfq\n\t"
		     "andq %[not], (%%rsp)\n\t"
		     "popfq"
		     : "+a" (result), "+c" (left), [flags] "=&r" (flags)
		     : [fixup] "r" (fixup), "S" (old), [ac] "i" (AC), [not] "i" (~AC)
		     : "memory", "cc");
	*open = flags & AC;
	return result;
}

static const char *wrong_ways(void)
{
	const struct hosted_direct_way *way;
	unsigned long before = 0;

	for (way = hosted_direct_ways; way < hosted_direct_ways_end; way++) {
		unsigned long begin = (unsigned long)&way->begin + way->begin;
		unsigned long end = (unsigned long)&way->end + way->end;
		unsigned long fixup = (unsigned long)&way->fixup + way->fixup;

		if (begin < before || end <= begin)
			return "the ways are not in order";
		if (hosted_user_fixup(begin) != fixup || hosted_user_fixup(end - 1) != fixup)
			return "an instruction has no place to go on at";
		if (begin != before && hosted_user_fixup(begin - 1))
			return "an instruction before a way goes on elsewhere";
		if (hosted_user_fixup(fixup))
			return "a place to go on at has another";
		before = end;
	}
	if (hosted_direct_ways_end - hosted_direct_ways != 5)
		return "a function is not among the ways";
	if (hosted_user_fixup(before) || hosted_user_fixup((unsigned long)wrong_ways))
		return "code that uses no program's memory goes on elsewhere";
	return NULL;
}

static const char *wrong_fixups(void)
{
	/* The copy's, and those of the word before and after it was changed. */
	const struct hosted_direct_way *copy = &hosted_direct_ways[0], *word = &hosted_direct_ways[2];
	const struct hosted_direct_way *ring = &hosted_direct_ways[4];
	unsigned long left = (unsigned long)&copy->fixup + copy->fixup;
	unsigned long not = (unsigned long)&word->fixup + word->fixup;
	unsigned long done = (unsigned long)&word[1].fixup + word[1].fixup;
	unsigned long unrung = (unsigned long)&ring->fixup + ring->fixup;
	u32 old = 1;
	bool open;

	if (goes_on(left, 9, 5, &old, &open) != 5 || open)
		return "a copy that stopped does not say what is left, or leaves the memory open";
	if (goes_on(not, 9, 0, &old, &open) || open || old != 1)
		return "a word that was not changed is said to be, or its memory stays open";
	if (goes_on(done, 9, 0, &old, &open) != 1 || open || old != 9)
		return "a word that was changed is not said to be, or its memory stays open";
	if (goes_on(unrung, 9, 0, &old, &open) != 0)
		return "a processor that was not rung is said to be";
	return NULL;
}

static const char *wrong_outside(void)
{
	char to[8] = "before", from[8] = "after";
	u32 word = 3, old = 3;

	if (hosted_is_inside())
		return "the kernel's process is taken for a compartment";
	if (hosted_direct_copy(to, from, sizeof(to), true) != sizeof(to) || strcmp(to, "before"))
		return "a copy was made outside";
	if (hosted_direct_clear(to, sizeof(to), true) != sizeof(to) || strcmp(to, "before"))
		return "bytes were cleared outside";
	if (hosted_direct_word(&word, &old, 4, true) || word != 3 || old != 3)
		return "a word was changed outside";
	if (hosted_ring(0) || hosted_inside_send(0, HOSTED_IRQ_RESCHEDULE))
		return "a processor is rung outside";
	return NULL;
}

static const char *wrong_range(void)
{
	const unsigned long end = 1UL << 47, gap = HOSTED_INSIDE_GAP, behind = HOSTED_INSIDE_GAP_END;

	if (!hosted_direct_has(0, gap, end) || !hosted_direct_has(gap - 4, 4, end) ||
	    !hosted_direct_has(behind, end - behind, end) || !hosted_direct_has(end - 4, 4, end))
		return "a program's own bytes are refused";
	if (hosted_direct_has(gap - 4, 5, end) || hosted_direct_has(gap, 4, end) ||
	    hosted_direct_has(behind - 1, 2, end) || hosted_direct_has(0, end, end))
		return "the way into the kernel is taken for a program's bytes";
	if (hosted_direct_has(end - 4, 5, end) || hosted_direct_has(end, 1, end) ||
	    hosted_direct_has(end - 4, 8, end - 4))
		return "bytes behind a program's addresses are used";
	if (hosted_direct_has(16, ULONG_MAX, end) || hosted_direct_has(behind, ULONG_MAX - 3, end) ||
	    hosted_direct_has(ULONG_MAX - 3, 8, end) || hosted_direct_has(-(1UL << 47), 8, end))
		return "bytes that go round the end of all addresses are used";
	return NULL;
}

static int __init direct_test(void)
{
	const char *wrong = wrong_ways() ?: wrong_fixups() ?: wrong_outside() ?: wrong_range();

	pr_info("hosted_direct: %s: %s\n", wrong ? "FAILED" : "PASSED",
		wrong ?: "a program's memory is used only inside, and closed again");
	return 0;
}
late_initcall(direct_test);
