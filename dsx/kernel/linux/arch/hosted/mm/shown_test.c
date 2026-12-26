// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * x_fr33_the_compartments_find_what_the_kernel_maps
 *
 * What mm/shown_x86_64.c keeps for the kernel's code in the compartments follows what the kernel maps:
 * each page is found where it is, and none is once the kernel dropped the mapping. Where no code runs in
 * a compartment nothing is kept.
 */

#include <linux/init.h>
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/vmalloc.h>

#include <asm/host.h>
#include <asm/shown.h>

#define PAGES	5

static long is_at(void *address)
{
	return page_to_phys(vmalloc_to_page(address));
}

static const char *wrong(void)
{
	char *area = vmalloc(PAGES * PAGE_SIZE);
	const char *what = NULL;
	long was[PAGES];
	unsigned int at;

	if (!area)
		return "no memory";
	for (at = 0; at < PAGES; at++) {
		char *page = area + at * PAGE_SIZE;
		long found = hosted_shown_at((unsigned long)page);

		was[at] = is_at(page);
		if (found != (hosted_host->inside ? was[at] : -1))
			what = "a page that is mapped is not found where it is";
	}
	/* Behind an area is a page with nothing. */
	if (hosted_shown_at((unsigned long)area + PAGES * PAGE_SIZE) != -1)
		what = "a page is found where nothing is mapped";
	vfree(area);
	/* The kernel drops mappings together, later. Others may map something there from then on. */
	vm_unmap_aliases();
	for (at = 0; at < PAGES; at++)
		if (hosted_shown_at((unsigned long)area + at * PAGE_SIZE) == was[at])
			what = "a mapping that is gone is still found";
	return what;
}

static int __init shown_test(void)
{
	const char *what = wrong();

	if (what)
		pr_info("hosted_shown: FAILED: %s\n", what);
	else
		pr_info("hosted_shown: PASSED\n");
	return 0;
}
late_initcall(shown_test);
