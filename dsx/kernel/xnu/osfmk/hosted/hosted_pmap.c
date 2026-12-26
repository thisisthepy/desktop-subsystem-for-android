/* SPDX-License-Identifier: Apache-2.0 */
/*
 * The kernel's memory as a host program has it.
 *
 * Physical memory is the memory the host gave (memory_base), where the host shows it: the direct
 * map is that range of addresses, and the kernel's image is its beginning. The kernel's other
 * addresses are the host's window (vmalloc_start to vmalloc_end).
 *
 * The kernel's page tables are what they are on a processor, and the only record of what is
 * where. In the host process no processor walks them. What the host shows in the window follows
 * them instead, as a TLB does: where the kernel would flush one, and where it has entered a page.
 */
#include <mach/mach_types.h>
#include <mach/vm_param.h>
#include <kern/debug.h>
#include <kern/misc_protos.h>
#include <kern/simple_lock.h>
#include <mach-o/loader.h>
#include <libkern/kernel_mach_header.h>
#include <pexpert/boot.h>
#include <vm/pmap.h>
#include <vm/vm_map_xnu.h>
#include <vm/vm_kern_xnu.h>
#include <vm/vm_page_internal.h>
#include <kern/ledger.h>
#include <kern/zalloc_internal.h>
#include <i386/misc_protos.h>
#include <i386/mp.h>
#include <i386/pmap_internal.h>

#include <hosted/host_table.h>
#include <hosted/hosted.h>
#include <hosted/hosted_pages.h>
#include <hosted/hosted_pmap.h>

/* What the host may do with a page it shows: HOSTED_ACCESS_* of the host's table. */
#define ACCESS_READ             1u
#define ACCESS_WRITE            2u
#define ACCESS_EXECUTE          4u

/* The host makes memory ready, and places what it shows of a file, in pieces of this size. */
#define PIECE                   (64 * 1024UL)

/* How far the kernel's addresses may be apart: a note of an event knows its queue by 42 bits. */
#define REACH                   (1UL << 42)
/* The bits of an address that a pointer with a lock in it keeps. */
#define LOCKED_POINTER_BITS     46

extern pmap_paddr_t first_avail;

vm_offset_t vm_min_kernel_address;
vm_offset_t vm_max_kernel_address;
vm_offset_t vm_pack_image;
vm_offset_t vm_pack_window;

EfiMemoryRange hosted_memory_map;

/* The physical address of the first byte of the memory, which is at memory_base, and its size. */
static pmap_paddr_t memory_first;
static vm_size_t memory_size;
/* The part from its beginning on that the kernel may use. Behind that are the guest's first files. */
static vm_size_t memory_own;
/* How much of it the image has, in whole pieces. */
static vm_size_t image_size;
/*
 * Where in the memory the tables of the window are that the compartments of programs lead to, one
 * page for each GiB, and how many there are: 0 where no compartment has the kernel.
 */
static vm_offset_t shared_at;
static vm_size_t shared_count;

/* One view is made or taken away at a time, between reading the tables and doing as they say. */
SIMPLE_LOCK_DECLARE(hosted_views_lock, 0);

static struct {
	uint64_t map_calls;
	uint64_t map_pages;
	uint64_t unmap_calls;
	unsigned int tables;
} counts;

/*
 * Tells the host where the tables of the window are to be, `at` bytes from the beginning of the
 * memory. True when compartments have the kernel's memory, which then begins at the same physical
 * address for the kernel as in each of them: so they walk the very tables the kernel writes.
 */
static bool
share_tables(vm_offset_t at)
{
	const struct hosted_host *host = hosted_table;
	unsigned long count = (host->vmalloc_end - host->vmalloc_start) / NBPDPT;
	unsigned long begins;

	if (!host->inside) {
		return false;
	}
	if (at + ptoa(count) >= memory_own) {
		panic("the tables of %lu GiB of addresses do not fit %#lx bytes", count, memory_own);
	}
	begins = host->inside_maps(host->vmalloc_start, count, at);
	if (begins == 0) {
		panic("the programs' processes have too few addresses for the kernel's memory of %#lx bytes, and its code runs in them",
		    host->memory_size);
	}
	if ((begins ^ host->memory_base) & I386_LPGMASK) {
		panic("the memory at %#lx begins at %#lx in a compartment, elsewhere in a large page",
		    host->memory_base, begins);
	}
	memory_first = begins;
	shared_at = at;
	shared_count = count;
	return true;
}

pmap_paddr_t
hosted_shared_table(vm_map_offset_t va)
{
	unsigned long index = (va - hosted_table->vmalloc_start) / NBPDPT;

	if (va < hosted_table->vmalloc_start || index >= shared_count) {
		return 0;
	}
	return memory_first + shared_at + ptoa(index);
}

/*
 * Where everything is. Physical addresses do not begin at 0, whose page means "none", and an
 * address has the same place in a large page as its physical address, so the direct map is made
 * of large pages in the tables, but for the image.
 */
void
hosted_vm_init(boot_args *args)
{
	const struct hosted_host *host = hosted_table;
	vm_offset_t base = host->memory_base;
	vm_size_t image = (vm_size_t)_mh_execute_header.reserved * PAGE_SIZE;
	vm_offset_t low, high, pending;

	if ((vm_offset_t)&_mh_execute_header != base || image == 0) {
		panic("the image is at %p, says it has %#lx bytes, and the memory begins at %#lx",
		    &_mh_execute_header, image, base);
	}
	memory_size = host->memory_size;
	memory_own = memory_size;
	if (host->first_files_size != 0) {
		if (host->first_files >= memory_size || host->first_files % PAGE_SIZE != 0 ||
		    memory_size - host->first_files < round_page(host->first_files_size)) {
			panic("the first files are at %#lx, %#lx bytes, of %#lx", host->first_files,
			    host->first_files_size, memory_size);
		}
		memory_own = host->first_files & ~(PIECE - 1);
	}
	image = (image + PIECE - 1) & ~(PIECE - 1);
	image_size = image;
	/*
	 * The words of waiting interrupts are behind the image when programs' compartments are to have
	 * them too, and in the host's own memory otherwise.
	 */
	pending = (vm_offset_t)host->pending;
	if (pending >= base && pending - base < memory_size) {
		if (pending - base > image + PIECE) {
			panic("the words of waiting interrupts are at %#lx, far behind the image", pending);
		}
		image = MAX(image, pending - base + host->processors * sizeof(host->pending[0]));
		if (host->timer_asks != NULL) {
			/* Eight words, and three for each processor, on the pages after those. */
			image = MAX(image, (vm_offset_t)host->timer_asks - base +
			    (HOSTED_ASKS_FIRST + 3 * host->processors) * sizeof(host->timer_asks[0]));
		}
		image = (image + PIECE - 1) & ~(PIECE - 1);
	}
	if (image >= memory_own) {
		panic("the image takes %#lx bytes of %#lx", image, memory_own);
	}

	low = MIN(base, host->vmalloc_start);
	high = MAX(base + host->memory_size, host->vmalloc_end);
	/* Nothing is at the lowest address, so that no packed pointer is 0. */
	vm_min_kernel_address = (low & ~(vm_offset_t)I386_LPGMASK) - I386_LPGBYTES;
	vm_max_kernel_address = high - 1;
	if (high - vm_min_kernel_address >= REACH ||
	    (vm_min_kernel_address ^ vm_max_kernel_address) >> LOCKED_POINTER_BITS) {
		panic("the host put the kernel's memory at %#lx and its window at %#lx to %#lx: they are too "
		    "far apart for the kernel's packed pointers", base, host->vmalloc_start,
		    host->vmalloc_end);
	}

	/* No packed pointer is 0, and no other scheme's base is the second of these. */
	vm_pack_image = base - PAGE_SIZE;
	vm_pack_window = host->vmalloc_start - VM_PACK_IMAGE_REACH - PAGE_SIZE;
	if (image + PAGE_SIZE > VM_PACK_IMAGE_REACH) {
		panic("the image takes %#lx bytes: more than packed pointers have for globals", image);
	}

	memory_first = I386_LPGBYTES + (base & I386_LPGMASK);
	if (share_tables(image)) {
		image += (ptoa(shared_count) + PIECE - 1) & ~(PIECE - 1);
	}
	/* The physical address may be the larger of the two. The sums come out right all the same. */
	physmap_base = base - memory_first;
	physmap_max = physmap_base + ((memory_first + memory_size + GB - 1) & ~(GB - 1));

	hosted_memory_map.Type = kEfiConventionalMemory;
	hosted_memory_map.PhysicalStart = memory_first;
	hosted_memory_map.NumberOfPages = atop(memory_own);
	args->MemoryMapSize = sizeof(hosted_memory_map);
	args->MemoryMapDescriptorSize = sizeof(hosted_memory_map);
	args->MemoryMapDescriptorVersion = 1;
	/* Too short for the address, which hosted_memory_map has. Nothing of this kernel reads it. */
	args->kaddr = (uint32_t)memory_first;
	args->ksize = (uint32_t)image;
	args->PhysicalMemorySize = memory_own;
	first_avail = memory_first + image;
	/*
	 * A processor in a compartment may walk any of them. None is written before it leads somewhere,
	 * and until then the host has nothing in it but a promise.
	 */
	hosted_memory_ready(memory_first + shared_at, ptoa(shared_count));

	i386_vm_init(0, TRUE, args);
}

/* Has the host make a part of physical memory ready, before it is touched, or returns false. */
bool
hosted_memory_take(pmap_paddr_t from, vm_size_t length)
{
	const unsigned long *ready = hosted_table->memory_ready;
	unsigned long at, end;

	if (ready == NULL || length == 0) {
		return true;
	}
	if (from < memory_first || from - memory_first + length > memory_size) {
		panic("physical memory from %#llx, %#lx bytes, is not there", from, length);
	}
	at = (from - memory_first) / PIECE;
	end = (from - memory_first + length - 1) / PIECE + 1;
	for (; at < end; at++) {
		if (__atomic_load_n(&ready[at / 64], __ATOMIC_ACQUIRE) >> (at % 64) & 1) {
			continue;
		}
		if (hosted_table->memory_commit(at * PIECE, MIN(PIECE, memory_size - at * PIECE)) == 0) {
			return false;
		}
	}
	return true;
}

/* The same for memory the kernel cannot start without. */
void
hosted_memory_ready(pmap_paddr_t from, vm_size_t length)
{
	if (!hosted_memory_take(from, length)) {
		panic("the host has no memory for the kernel's");
	}
}

pmap_paddr_t
hosted_first_files(vm_size_t *size)
{
	*size = round_page(hosted_table->first_files_size);
	return *size == 0 ? 0 : memory_first + hosted_table->first_files;
}

unsigned long
hosted_memory_at(pmap_paddr_t pa)
{
	if (pa < memory_first || pa - memory_first >= memory_size) {
		panic("physical memory %#llx is mapped, which is not there", pa);
	}
	return pa - memory_first;
}

/* A page of the kernel's tables with nothing in it, as an entry that leads to it. */
static pt_entry_t
take_table(void)
{
	ppnum_t pn;

	if (!pmap_next_page_hi(&pn, FALSE)) {
		panic("no memory for the kernel's page tables");
	}
	pmap_zero_page(pn);
	counts.tables++;
	return pa_to_pte(i386_ptob(pn)) | INTEL_PTE_VALID | INTEL_PTE_WRITE | INTEL_PTE_USER;
}

/*
 * What the page at `va`, in the image, may be used for, as the segment it is in says. In the host
 * process the host sees to that. In a program's compartment these entries do, and there nothing
 * begins before the segments have their last protection, which they are given here at once.
 */
static pt_entry_t
image_rights(vm_offset_t va)
{
	kernel_segment_command_t *segment;

	for (segment = firstseg(); segment != NULL;
	    segment = nextsegfromheader(&_mh_execute_header, segment)) {
		if (va < segment->vmaddr || va - segment->vmaddr >= segment->vmsize) {
			continue;
		}
		if ((segment->initprot & VM_PROT_WRITE) && (segment->initprot & VM_PROT_EXECUTE)) {
			panic("segment %.16s can be written and run", segment->segname);
		}
		return (segment->initprot & VM_PROT_WRITE ? INTEL_PTE_WRITE : 0) |
		       (segment->initprot & VM_PROT_EXECUTE ? 0 : INTEL_PTE_NX);
	}
	/*
	 * The loader's own list of addresses, which nobody reads any more. It is behind the data, and the
	 * host has one range of the image that is only read.
	 */
	return INTEL_PTE_WRITE | INTEL_PTE_NX;
}

/* The direct map's entry for the large page at `va`: small pages where the image has any of it. */
static pd_entry_t
direct_entry(vm_offset_t va)
{
	const pt_entry_t there = INTEL_PTE_VALID | INTEL_PTE_WIRED | INTEL_PTE_REF | INTEL_PTE_MOD;
	const vm_offset_t base = hosted_table->memory_base;
	pd_entry_t table;
	pt_entry_t *entries;
	unsigned long i;

	if (va >= base + image_size) {
		return pa_to_pte(va - physmap_base) | INTEL_PTE_PS | INTEL_PTE_WRITE | INTEL_PTE_NX |
		       there;
	}
	table = take_table();
	entries = PHYSMAP_PTOV(pte_to_pa(table));
	for (i = 0; i < NPTEPG; i++, va += PAGE_SIZE) {
		if (va < base) {
			continue;
		}
		entries[i] = pa_to_pte(va - physmap_base) | there |
		    (va < base + image_size ? image_rights(va) : INTEL_PTE_WRITE | INTEL_PTE_NX);
	}
	return table;
}

/*
 * The top of the kernel's tables, with an entry for every part of its range, and the direct map. A
 * program's tables have none of it: no processor walks them, and the host does not show a program
 * the kernel. Called before there is a thread, so no lock is taken.
 */
pml4_entry_t *
hosted_pmap_tables(unsigned int *tables)
{
	pml4_entry_t *top = (pml4_entry_t *)PHYSMAP_PTOV(pte_to_pa(take_table()));
	vm_offset_t va;
	unsigned long i;

	for (i = pml4idx(kernel_pmap, vm_min_kernel_address);
	    i <= pml4idx(kernel_pmap, vm_max_kernel_address); i++) {
		top[i] = take_table();
	}
	for (va = hosted_table->memory_base & ~(vm_offset_t)I386_LPGMASK;
	    va < hosted_table->memory_base + memory_size; va += I386_LPGBYTES) {
		pdpt_entry_t *pdpt = PHYSMAP_PTOV(pte_to_pa(top[pml4idx(kernel_pmap, va)]));
		pdpt_entry_t *pdpte = &pdpt[(va >> PDPTSHIFT) & (NPDPTPG - 1)];
		pd_entry_t *pd;

		if (*pdpte == 0) {
			*pdpte = take_table();
		}
		pd = PHYSMAP_PTOV(pte_to_pa(*pdpte));
		pd[(va >> PDSHIFT) & (NPDPG - 1)] = direct_entry(va);
	}
	*tables = counts.tables;
	return top;
}

static unsigned int
entry_access(pt_entry_t entry)
{
	if ((entry & INTEL_PTE_VALID) == 0) {
		return 0;
	}
	return ACCESS_READ | (entry & INTEL_PTE_WRITE ? ACCESS_WRITE : 0) |
	       (entry & INTEL_PTE_NX ? 0 : ACCESS_EXECUTE);
}

/*
 * The first address after `va` that may have an entry, where `va` has none for want of a table: the
 * window is much larger than what is in it.
 */
static vm_map_offset_t
next_table(vm_map_offset_t va)
{
	vm_map_offset_t covers = pmap_pde(kernel_pmap, va) == NULL ? GB : I386_LPGBYTES;

	return (va + covers) & ~(covers - 1);
}

/* The entry of an address in the window, or NULL when no table is there. */
static pt_entry_t *
window_entry(vm_map_offset_t va)
{
	pd_entry_t *pde = pmap_pde(kernel_pmap, va);

	if (pde == NULL || (*pde & INTEL_PTE_VALID) == 0) {
		return NULL;
	}
	if (*pde & INTEL_PTE_PS) {
		panic("a large page at %#llx: the host shows the window in small ones", va);
	}
	return pmap_pte(kernel_pmap, va);
}

struct run {
	vm_map_offset_t va;
	unsigned long pages;
	unsigned long at;
	unsigned int access;    /* 0: nothing is there */
};

static void
show(const struct run *run)
{
	if (run->pages == 0) {
		return;
	}
	if (run->access == 0) {
		hosted_table->kernel_unmap(run->va, run->pages);
		counts.unmap_calls++;
		return;
	}
	if (hosted_table->kernel_map(run->va, run->pages, run->at, run->access) == 0) {
		panic("the host cannot show %ld pages at %#llx", run->pages, run->va);
	}
	counts.map_calls++;
	counts.map_pages += run->pages;
}

/*
 * What the host shows from `start` to `end` is what the kernel's tables say now. The lock is held
 * from the reading of an entry to the end of what the host does, so of two callers for the same
 * page the last one has read what the other one wrote.
 */
void
hosted_views_follow(vm_map_offset_t start, vm_map_offset_t end)
{
	struct run run = { 0 };
	vm_map_offset_t va = MAX(trunc_page_64(start), hosted_table->vmalloc_start);

	end = MIN(end, hosted_table->vmalloc_end);
	if (va >= end) {
		return;
	}
	simple_lock(&hosted_views_lock, LCK_GRP_NULL);
	while (va < end) {
		pt_entry_t *ptep = window_entry(va);
		unsigned int access;
		unsigned long at = 0;
		pt_entry_t entry;

		if (ptep == NULL) {
			/* A table of the kernel's stays once it is there: nothing was ever shown here. */
			show(&run);
			run.pages = 0;
			va = next_table(va);
			continue;
		}
		entry = __c11_atomic_load((_Atomic pt_entry_t *)ptep, memory_order_acquire);
		access = entry_access(entry);
		if (access != 0) {
			at = hosted_memory_at(pte_to_pa(entry));
		}
		if (run.pages != 0 && run.access == access &&
		    (access == 0 || run.at + ptoa(run.pages) == at)) {
			run.pages++;
		} else {
			show(&run);
			run = (struct run){ .va = va, .pages = 1, .at = at, .access = access };
		}
		va += PAGE_SIZE;
	}
	show(&run);
	simple_unlock(&hosted_views_lock);
}

bool
hosted_views_write(vm_map_offset_t start, vm_size_t length)
{
	for (vm_map_offset_t va = trunc_page_64(start); va < start + length; va += PAGE_SIZE) {
		pt_entry_t *ptep = window_entry(va);

		if (ptep == NULL || !(entry_access(*ptep) & ACCESS_WRITE)) {
			return false;
		}
	}
	return true;
}

/*
 * What the kernel's mappings and memory cost, counted from the tables: how many pages the host
 * shows, how many of them go on where the one before ends in physical memory too, and how many
 * whole pieces of the host's they fill, which one view could show.
 */
void
hosted_report_memory(void)
{
	const struct hosted_host *host = hosted_table;
	unsigned long pages = 0, follow = 0, pieces = 0, streak = 0, ready = 0, piece;
	pmap_paddr_t before = 0;
	unsigned int before_access = 0;
	vm_map_offset_t va = host->vmalloc_start;
	struct hosted_pages_counts pieces_now;

	while (va < host->vmalloc_end) {
		pt_entry_t *ptep = window_entry(va);
		unsigned int access;
		pmap_paddr_t pa;

		if (ptep == NULL) {
			va = next_table(va);
			before_access = 0;
			streak = 0;
			continue;
		}
		access = entry_access(*ptep);
		pa = pte_to_pa(*ptep);
		if (access == 0) {
			streak = 0;
		} else {
			pages++;
			if (access == before_access && pa == before + PAGE_SIZE) {
				follow++;
				streak++;
			} else {
				streak = 1;
			}
			/* The piece ends here, and its sixteen pages are one piece of the memory. */
			if (streak >= atop(PIECE) && ((va + PAGE_SIZE) & (PIECE - 1)) == 0 &&
			    ((pa + PAGE_SIZE - memory_first) & (PIECE - 1)) == 0) {
				pieces++;
			}
		}
		before = pa;
		before_access = access;
		va += PAGE_SIZE;
	}
	for (piece = 0; piece < (memory_size + PIECE - 1) / PIECE; piece++) {
		if (host->memory_ready == NULL || host->memory_ready[piece / 64] >> (piece % 64) & 1) {
			ready++;
		}
	}
	hosted_pages_count(&pieces_now);
	printf("dsx: addresses %lu MiB for what the kernel maps, none of them memory by itself\n",
	    (host->vmalloc_end - host->vmalloc_start) >> 20);
	printf("dsx: views now %lu, of them %lu go on in memory where the one before ends, %lu whole "
	    "pieces of 64 KiB\n", pages, follow, pieces);
	printf("dsx: views made %llu in %llu calls, %llu calls took views away\n",
	    counts.map_pages, counts.map_calls, counts.unmap_calls);
	printf("dsx: physical memory %lu KiB, ready in the host %lu KiB, wired %u pages, free %u pages, "
	    "page tables %u\n", memory_size / 1024, ready * PIECE / 1024, vm_page_wire_count,
	    vm_page_free_count, inuse_ptepages_count);
	printf("dsx: pieces of 64 KiB: %u away, %u free and not given back, %llu came, %llu went, %llu of "
	    "records went, %u pages on the free queue\n", pieces_now.away, pieces_now.whole,
	    pieces_now.brought, pieces_now.gone, pieces_now.records_gone, vm_page_queue_free.vmpfq_count);
	printf("dsx: %u pieces are for programs' pages alone, with %u of them free, %llu were closed when "
	    "nothing was in them, %llu are for anybody again\n", pieces_now.closed, vm_page_kept_count,
	    pieces_now.emptied, pieces_now.opened);
}

/* The table an entry leads to, as the host process has it, or NULL when it leads out of the memory. */
static const pt_entry_t *
table_in(pt_entry_t entry)
{
	pmap_paddr_t at = pte_to_pa(entry) - memory_first;

	return at < memory_size ? (const pt_entry_t *)(hosted_table->memory_base + at) : NULL;
}

/*
 * From the page that the host was told, for each GiB of the window, and not from the top of the
 * kernel's own tables: the host leads a compartment there. A mapping counts when the way ends at
 * the very entry the kernel uses, and the entry lets the kernel alone at memory that is there.
 */
void
hosted_report_inside(void)
{
	const struct hosted_host *host = hosted_table;
	unsigned long mappings = 0, found = 0;
	vm_map_offset_t va = host->vmalloc_start;

	if (shared_count == 0) {
		printf("dsx: where a compartment finds the kernel's mappings was not checked: this host has none\n");
		return;
	}
	while (va < host->vmalloc_end) {
		pt_entry_t *own = window_entry(va);
		const pt_entry_t *table;
		pt_entry_t entry;

		if (own == NULL) {
			va = next_table(va);
			continue;
		}
		entry = os_atomic_load(own, relaxed);
		if (entry & INTEL_PTE_VALID) {
			mappings++;
			table = (const pt_entry_t *)(host->memory_base + shared_at +
			    ptoa((va - host->vmalloc_start) / NBPDPT));
			entry = table[(va >> PDSHIFT) & (NPDPG - 1)];
			table = (entry & INTEL_PTE_VALID) && !(entry & INTEL_PTE_PS) ? table_in(entry) : NULL;
			if (table != NULL && &table[(va >> PTESHIFT) & (NPTEPG - 1)] == own) {
				entry = os_atomic_load(own, relaxed);
				/* It may have gone since it was counted. */
				if (!(entry & INTEL_PTE_VALID) ||
				    (!(entry & INTEL_PTE_USER) && table_in(entry) != NULL)) {
					found++;
				}
			}
		}
		va += PAGE_SIZE;
	}
	printf("dsx: %lu of %lu mappings are where a compartment finds them, with the memory at %#llx\n",
	    found, mappings, memory_first);
}
