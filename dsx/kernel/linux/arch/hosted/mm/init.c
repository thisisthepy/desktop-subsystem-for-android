// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * What a mapping's permissions mean in the kernel's page entries, and memory that comes and
 * goes while the kernel runs.
 */

#include <linux/memory_hotplug.h>
#include <linux/mm.h>
#include <linux/pgtable.h>

#include <asm/host.h>
#include <asm/sections.h>

/*
 * A private mapping never has the write bit until a write has made its own copy of the page;
 * a shared mapping has it at once.
 */
static const pgprot_t protection_map[16] = {
	[VM_NONE]					= PAGE_NONE,
	[VM_READ]					= PAGE_READONLY,
	[VM_WRITE]					= PAGE_READONLY,
	[VM_WRITE | VM_READ]				= PAGE_READONLY,
	[VM_EXEC]					= PAGE_READONLY_EXEC,
	[VM_EXEC | VM_READ]				= PAGE_READONLY_EXEC,
	[VM_EXEC | VM_WRITE]				= PAGE_READONLY_EXEC,
	[VM_EXEC | VM_WRITE | VM_READ]			= PAGE_READONLY_EXEC,
	[VM_SHARED]					= PAGE_NONE,
	[VM_SHARED | VM_READ]				= PAGE_READONLY,
	[VM_SHARED | VM_WRITE]				= PAGE_SHARED,
	[VM_SHARED | VM_WRITE | VM_READ]		= PAGE_SHARED,
	[VM_SHARED | VM_EXEC]				= PAGE_READONLY_EXEC,
	[VM_SHARED | VM_EXEC | VM_READ]			= PAGE_READONLY_EXEC,
	[VM_SHARED | VM_EXEC | VM_WRITE]		= PAGE_SHARED_EXEC,
	[VM_SHARED | VM_EXEC | VM_WRITE | VM_READ]	= PAGE_SHARED_EXEC,
};
DECLARE_VM_GET_PAGE_PROT

/*
 * Memory that comes later is in the addresses that follow the kernel's own, where the host
 * shows a part of a file when it is asked to. So there is nothing to map here: the kernel only
 * gets its records of the pages, or lets go of them.
 */
int __ref arch_add_memory(int nid, u64 start, u64 size, struct mhp_params *params)
{
	return __add_pages(nid, PHYS_PFN(start), PHYS_PFN(size), params);
}

void __ref arch_remove_memory(u64 start, u64 size, struct vmem_altmap *altmap)
{
	__remove_pages(PHYS_PFN(start), PHYS_PFN(size), altmap);
}

#ifdef CONFIG_HOSTED_GRANULE_16K
extern char __hosted_init_text_end[];

/*
 * The code freed after the start runs from a part of the image of its own, which this host
 * never lets be written while it can be run. The host makes it the kernel's memory again first,
 * and only then is it freed with the rest. When the host cannot, it is kept: freeing it would
 * write where nothing may be written.
 */
void free_initmem(void)
{
	unsigned long text = __pa(__init_begin);
	unsigned long length = __hosted_init_text_end - __init_begin;

	if (!hosted_host->code_free(text, length)) {
		pr_warn("hosted: the code used to start is kept, as the host cannot make it writable\n");
		free_reserved_area(__hosted_init_text_end, __init_end, POISON_FREE_INITMEM,
				   "unused kernel data");
		return;
	}
	free_initmem_default(POISON_FREE_INITMEM);
}
#endif