// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * An address space of guest processes, as the host holds it: made, ended, and kept in step
 * with the kernel's page tables.
 */

#include <linux/mm.h>
#include <linux/atomic.h>
#include <linux/errno.h>
#include <linux/fs.h>
#include <linux/kdev_t.h>
#include <linux/gfp.h>
#include <linux/minmax.h>
#include <linux/mm_types.h>
#include <linux/pgtable.h>
#include <linux/sched.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/init.h>
#include <linux/overflow.h>
#include <linux/slab.h>
#include <linux/vmalloc.h>
#include <linux/xarray.h>

#include <asm/host.h>
#include <asm/mmu_context.h>
#include <asm/own.h>
#include <asm/pass.h>
#include <asm/pgtable.h>
#include <asm/processor.h>
#include <asm/tlbflush.h>

static void views_open(struct mm_struct *mm);
static void views_end(struct mm_struct *mm);

int init_new_context(struct task_struct *task, struct mm_struct *mm)
{
	spin_lock_init(&mm->context.lock);
	mm->context.forked = false;
	INIT_LIST_HEAD(&mm->context.pieces);
	mm->context.passes = NULL;
	mm->context.host_at = 0;
	views_open(mm);
	mm->context.queue = __get_free_pages(GFP_KERNEL | __GFP_ZERO, HOSTED_QUEUE_ORDER);
	if (!mm->context.queue)
		return -ENOMEM;
	mm->context.space = hosted_host->space_open(__pa(mm->context.queue),
						    1UL << HOSTED_QUEUE_ORDER);
	if (mm->context.space)
		return 0;
	free_pages(mm->context.queue, HOSTED_QUEUE_ORDER);
	mm->context.queue = 0;
	return -ENOMEM;
}

void destroy_context(struct mm_struct *mm)
{
	if (!mm->context.space)
		return;
	hosted_own_pieces_end(mm);
	hosted_pass_end(mm);
	/* The host lets go of the pages before the kernel has them back. */
	hosted_host->space_close(mm->context.space, mm->context.forked);
	views_end(mm);
	free_pages(mm->context.queue, HOSTED_QUEUE_ORDER);
	mm->context.space = 0;
	mm->context.queue = 0;
}

/*
 * The host's process of the old program can run the new one, which saves making another, if
 * nobody else lives in the old address space: a process made by vfork shares its maker's. The
 * caller still holds the old space, so its count is 1 then. A kernel thread that becomes a
 * process has no thread on the host, and `prev` is not its own.
 *
 * Nor can it when a process that was forked from the old program may still use pages that are
 * in the host process's memory: they go when it runs the new one.
 */
void hosted_activate_mm(struct mm_struct *prev, struct mm_struct *next)
{
	if (current->thread.guest && prev->context.space && !prev->context.forked &&
	    atomic_read(&prev->mm_users) == 1) {
		hosted_host->space_pass(prev->context.space, next->context.space,
					current->thread.guest);
		/* The host process's own pages stay where they are (mm/host.c). */
		next->context.host_at = prev->context.host_at;
	}
}

/* Pages in a row that the host is told of in one call: attached alike, or all absent. */
struct run {
	struct mm_struct *mm;
	unsigned long space;
	unsigned long guest;
	unsigned long pages;
	unsigned long at;
	unsigned int access;
};

#ifdef CONFIG_HOSTED_TEST_MAPPED_APK
/*
 * A test: how many spaces the host was last told show each page of the kernel's memory. A page
 * the kernel frees while one still does may be read through that space after it holds other
 * bytes, with no fault the kernel would see. NULL until the counts are made, before the first
 * program runs: a space made before keeps no record.
 */
static atomic_t *view_counts;

static int __init views_start(void)
{
	view_counts = vzalloc(array_size(hosted_host->memory_size >> PAGE_SHIFT,
					 sizeof(*view_counts)));
	if (!view_counts || !mm->context.views)
		pr_err("hosted views: no memory to count which pages the spaces show\n");
	return 0;
}
arch_initcall(views_start);

static void view_drop(void *entry)
{
	if (xa_is_value(entry))
		atomic_dec(&view_counts[xa_to_value(entry)]);
}

/* The space shows nothing from `guest` for `pages` pages any more. */
static void views_unmap(struct mm_struct *mm, unsigned long guest, unsigned long pages)
{
	unsigned long first = guest >> PAGE_SHIFT;
	unsigned long index;
	void *entry;

	if (!view_counts || !mm->context.views)
		return;
	xa_for_each_range(mm->context.views, index, entry, first, first + pages - 1) {
		xa_erase(mm->context.views, index);
		view_drop(entry);
	}
}

static void views_map(struct mm_struct *mm, unsigned long guest, unsigned long pages,
		      unsigned long at)
{
	unsigned long i;

	if (!view_counts || !mm->context.views)
		return;
	for (i = 0; i < pages; i++) {
		unsigned long pfn = (at >> PAGE_SHIFT) + i;
		void *old;

		/* Pages past the kernel's memory are the room's views of host files. */
		if (pfn >= hosted_host->memory_size >> PAGE_SHIFT) {
			views_unmap(mm, guest + (i << PAGE_SHIFT), 1);
			continue;
		}
		old = xa_store(mm->context.views, (guest >> PAGE_SHIFT) + i, xa_mk_value(pfn),
			       GFP_ATOMIC);
		if (xa_is_err(old)) {
			pr_err_ratelimited("hosted views: no memory to record a page of pid %d's space\n",
					   task_tgid_nr(current));
			continue;
		}
		atomic_inc(&view_counts[pfn]);
		view_drop(old);
	}
}

static void views_open(struct mm_struct *mm)
{
	mm->context.views = NULL;
	if (!view_counts)
		return;
	mm->context.views = kmalloc(sizeof(*mm->context.views), GFP_KERNEL);
	if (mm->context.views)
		xa_init(mm->context.views);
}

static void views_end(struct mm_struct *mm)
{
	unsigned long index;
	void *entry;

	if (!mm->context.views)
		return;
	xa_for_each(mm->context.views, index, entry)
		view_drop(entry);
	xa_destroy(mm->context.views);
	kfree(mm->context.views);
	mm->context.views = NULL;
}

void hosted_views_freed(struct page *page, int order)
{
	unsigned long pfn = page_to_pfn(page);
	unsigned long i;

	if (!view_counts)
		return;
	for (i = 0; i < 1UL << order; i++) {
		int shown = atomic_read(&view_counts[pfn + i]);

		if (shown)
			pr_err_ratelimited("hosted views: page %#lx is freed while %d space(s) still show it (freed by pid %d (%s))\n",
					   (pfn + i) << PAGE_SHIFT, shown, task_tgid_nr(current),
					   current->comm);
	}
}
#else
static inline void views_unmap(struct mm_struct *mm, unsigned long guest, unsigned long pages) {}
static inline void views_map(struct mm_struct *mm, unsigned long guest, unsigned long pages,
			     unsigned long at) {}
static inline void views_open(struct mm_struct *mm) {}
static inline void views_end(struct mm_struct *mm) {}
#endif

static void run_end(struct run *run)
{
	if (!run->pages)
		return;
	if (run->access)
		views_map(run->mm, run->guest, run->pages, run->at);
	else
		views_unmap(run->mm, run->guest, run->pages);
	if (run->access)
		hosted_host->space_map(run->space, run->guest, run->pages, run->at,
				       run->access);
	else
		hosted_host->space_unmap(run->space, run->guest, run->pages);
	run->pages = 0;
}

static void run_absent(struct run *run, unsigned long address, unsigned long pages)
{
	if (run->pages && !run->access &&
	    run->guest + (run->pages << PAGE_SHIFT) == address) {
		run->pages += pages;
		return;
	}
	run_end(run);
	run->guest = address;
	run->pages = pages;
	run->access = 0;
}

/* What the process may do with a page now, by what the kernel has seen done with it. */
static unsigned int access_of(pte_t pte)
{
	unsigned int access = HOSTED_ACCESS_READ;

	if (!(pte_val(pte) & _PAGE_PRESENT) || !pte_young(pte))
		return 0;
	if (pte_write(pte) && pte_dirty(pte))
		access |= HOSTED_ACCESS_WRITE;
	if (pte_exec(pte))
		access |= HOSTED_ACCESS_EXECUTE;
	return access;
}

static void run_page(struct run *run, unsigned long address, pte_t pte)
{
	unsigned int access = access_of(pte);
	unsigned long at = pte_pfn(pte) << PAGE_SHIFT;

	if (!access) {
		run_absent(run, address, 1);
		return;
	}
	/*
	 * A page of a file's cache is the kernel's and every process's that maps it. Should its
	 * bytes be in one process's memory, another process would map other bytes than the
	 * kernel's cache holds: said here, where it shows, with what names the page.
	 */
	if (at < hosted_host->memory_size && hosted_page_elsewhere(__va(at))) {
		struct folio *folio = page_folio(pfn_to_page(pte_pfn(pte)));

		if (!folio_test_anon(folio) && folio->mapping && folio->mapping->host)
			pr_err_ratelimited("hosted: page %lu of file %lu of device %u:%u is mapped at %#lx, but its bytes are in a process's memory\n",
					   folio->index +
						   folio_page_idx(folio, pfn_to_page(pte_pfn(pte))),
					   folio->mapping->host->i_ino,
					   MAJOR(folio->mapping->host->i_sb->s_dev),
					   MINOR(folio->mapping->host->i_sb->s_dev), address);
	}
	/*
	 * A file's page is mapped only once it holds the file's bytes: one mapped before shows
	 * the process other bytes (zeros) until it is filled.
	 */
	if (at < hosted_host->memory_size) {
		struct folio *folio = page_folio(pfn_to_page(pte_pfn(pte)));

		if (!folio_test_anon(folio) && folio->mapping && folio->mapping->host &&
		    !folio_test_uptodate(folio))
			pr_err_ratelimited("hosted: page %lu of file %lu of device %u:%u is mapped at %#lx for pid %d before it holds the file's bytes\n",
					   folio->index +
						   folio_page_idx(folio, pfn_to_page(pte_pfn(pte))),
					   folio->mapping->host->i_ino,
					   MAJOR(folio->mapping->host->i_sb->s_dev),
					   MINOR(folio->mapping->host->i_sb->s_dev), address,
					   task_tgid_nr(current));
	}
	if (run->pages && run->access == access &&
	    run->guest + (run->pages << PAGE_SHIFT) == address &&
	    run->at + (run->pages << PAGE_SHIFT) == at) {
		run->pages++;
		return;
	}
	run_end(run);
	run->guest = address;
	run->pages = 1;
	run->at = at;
	run->access = access;
}

/* Whoever changed the tables calls this, and holds what keeps them in place meanwhile. */
void hosted_space_sync(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	struct run run = { .mm = mm, .space = mm->context.space };
	unsigned long address = max(start & PAGE_MASK, hosted_user_start);
	unsigned long next;

	if (!run.space)
		return;
	end = min(PAGE_ALIGN(end), TASK_SIZE);
	while (address < end) {
		p4d_t *p4d = p4d_offset(pgd_offset(mm, address), address);

		next = pgd_addr_end(address, end);
		if (!p4d_none(*p4d)) {
			pud_t *pud = pud_offset(p4d, address);

			next = pud_addr_end(address, end);
			if (!pud_none(*pud)) {
				pmd_t *pmd = pmd_offset(pud, address);

				next = pmd_addr_end(address, end);
				if (pmd_leaf(*pmd)) {
					/* A huge page: its pages in a row, as one entry says. */
					pte_t huge;

					spin_lock(&mm->context.lock);
					huge = hosted_huge_pte(pmdp_get(pmd), address);
					for (; address < next; address += PAGE_SIZE) {
						run_page(&run, address, huge);
						huge = __pte(pte_val(huge) + PAGE_SIZE);
					}
					if (run.access)
						run_end(&run);
					spin_unlock(&mm->context.lock);
					continue;
				}
				if (!pmd_none(*pmd)) {
					pte_t *pte = pte_offset_kernel(pmd, address);

					spin_lock(&mm->context.lock);
					for (; address < next; address += PAGE_SIZE, pte++)
						run_page(&run, address, ptep_get(pte));
					/*
					 * Absent pages may be told of later: a page that came
					 * meanwhile is attached again at its next use.
					 */
					if (run.access)
						run_end(&run);
					spin_unlock(&mm->context.lock);
					continue;
				}
			}
		}
		run_absent(&run, address, (next - address) >> PAGE_SHIFT);
		address = next;
	}
	run_end(&run);
}

/*
 * The table that holds the entry of `address`, or NULL when there is none. A huge page's entry
 * is its own table: see entry_of().
 */
static pmd_t *table_of(struct mm_struct *mm, unsigned long address)
{
	p4d_t *p4d = p4d_offset(pgd_offset(mm, address), address);
	pud_t *pud;
	pmd_t *pmd;

	if (p4d_none(*p4d))
		return NULL;
	pud = pud_offset(p4d, address);
	if (pud_none(*pud))
		return NULL;
	pmd = pmd_offset(pud, address);
	return pmd_none(*pmd) ? NULL : pmd;
}

/* The entry of the page at `address`, in its table or in the huge page it is part of. */
static pte_t entry_of(pmd_t *pmd, unsigned long address)
{
	pmd_t table = pmdp_get(pmd);

	if (pmd_leaf(table))
		return hosted_huge_pte(table, address);
	return ptep_get(pte_offset_kernel(pmd, address));
}

static bool unused(pte_t pte)
{
	return (pte_val(pte) & _PAGE_PRESENT) && !pte_young(pte);
}

bool hosted_page_unused(struct mm_struct *mm, unsigned long address)
{
	pmd_t *pmd = table_of(mm, address);

	return pmd && unused(entry_of(pmd, address));
}

bool hosted_page_attached(struct mm_struct *mm, unsigned long address, unsigned int access)
{
	pmd_t *pmd = table_of(mm, address);

	access |= HOSTED_ACCESS_READ;
	return pmd && !(access & ~access_of(entry_of(pmd, address)));
}

/* As many bytes as the kernel maps around a page of a file that a process touches. */
#define AROUND	(64UL << 10)

/*
 * A process made by fork has its maker's pages in its tables, each marked as not used by it,
 * so each would come to the kernel as a fault of its own. One fault costs far more than
 * attaching a page with another, so the pages around the one it used count as used too, as
 * they do when a process touches a page of a file. When memory runs short, the kernel may
 * therefore take such a page for one in use once, until it looks again.
 */
void hosted_space_around(struct vm_area_struct *vma, unsigned long address)
{
	unsigned long start = max(ALIGN_DOWN(address, AROUND), vma->vm_start);
	unsigned long end = min(ALIGN_DOWN(address, AROUND) + AROUND, vma->vm_end);
	struct mm_struct *mm = vma->vm_mm;
	pmd_t *pmd = table_of(mm, address);
	pte_t *first, *pte;
	spinlock_t *lock;

	/* The bytes are in one table: they are aligned, and a table holds a multiple of them. */
	first = pmd ? pte_offset_map_lock(mm, pmd, start, &lock) : NULL;
	if (first) {
		unsigned long at = start;

		for (pte = first; at < end; at += PAGE_SIZE, pte++)
			if (unused(ptep_get(pte)))
				set_pte(pte, pte_mkyoung(ptep_get(pte)));
		pte_unmap_unlock(first, lock);
	}
	hosted_space_sync(mm, start, end);
}

static void check_file_pages(struct vm_area_struct *vma, unsigned long address, pte_t *ptep,
			     unsigned int count);

#ifdef CONFIG_TRANSPARENT_HUGEPAGE
void update_mmu_cache_pmd(struct vm_area_struct *vma, unsigned long address, pmd_t *pmdp)
{
	pte_t first = hosted_huge_pte(pmdp_get(pmdp), address & PMD_MASK);

	check_file_pages(vma, address & PMD_MASK, &first, 1);
	hosted_code_mapped_pmd(vma, pmdp);
	hosted_space_sync(vma->vm_mm, address & PMD_MASK, (address & PMD_MASK) + PMD_SIZE);
}
#endif

/*
 * A page of a file mapped at `address` is the page of the file the mapping names there: one
 * that is not shows the process another part of the file. Said with both, where it happens.
 */
static void check_file_pages(struct vm_area_struct *vma, unsigned long address, pte_t *ptep,
			     unsigned int count)
{
	unsigned int i;

	if (!vma->vm_file)
		return;
	for (i = 0; i < count; i++, address += PAGE_SIZE) {
		pte_t pte = ptep_get(ptep + i);
		unsigned long wanted, holds;
		struct folio *folio;
		struct page *page;

		if (!(pte_val(pte) & _PAGE_PRESENT) ||
		    (pte_pfn(pte) << PAGE_SHIFT) >= hosted_host->memory_size)
			continue;
		page = pfn_to_page(pte_pfn(pte));
		folio = page_folio(page);
		if (folio_test_anon(folio) || folio->mapping != vma->vm_file->f_mapping)
			continue;
		wanted = vma->vm_pgoff + ((address - vma->vm_start) >> PAGE_SHIFT);
		holds = folio->index + folio_page_idx(folio, page);
		if (wanted != holds || !folio_test_uptodate(folio))
			pr_err_ratelimited("hosted: pid %d (%s) maps page %lu of file %lu at %#lx where the mapping names page %lu (folio of %ld pages at %lu, %s)\n",
					   task_tgid_nr(current), current->comm, holds,
					   folio->mapping->host->i_ino, address, wanted,
					   folio_nr_pages(folio), folio->index,
					   folio_test_uptodate(folio) ? "filled" : "not filled");
	}
}

void update_mmu_cache_range(struct vm_fault *fault, struct vm_area_struct *vma,
			    unsigned long address, pte_t *ptep, unsigned int count)
{
	check_file_pages(vma, address, ptep, count);
	hosted_code_mapped(vma, ptep, count);
	hosted_space_sync(vma->vm_mm, address, address + ((unsigned long)count << PAGE_SHIFT));
}

/*
 * The tables hold less than before. The caller uses the pages for something else next, so no
 * thread of the process may still have them, wherever it runs.
 */
static void take_away(struct mm_struct *mm, unsigned long start, unsigned long end)
{
	hosted_space_sync(mm, start, end);
	if (mm->context.space)
		hosted_host->space_settle(mm->context.space);
}

void flush_tlb_all(void)
{
	hosted_not_yet("flush_tlb_all");
}

void flush_tlb_mm(struct mm_struct *mm)
{
	take_away(mm, 0, TASK_SIZE);
}

void flush_tlb_page(struct vm_area_struct *vma, unsigned long address)
{
	take_away(vma->vm_mm, address, address + PAGE_SIZE);
}

void flush_tlb_range(struct vm_area_struct *vma, unsigned long start, unsigned long end)
{
	take_away(vma->vm_mm, start, end);
}

#ifdef CONFIG_HOSTED_TEST_MAPPED_APK
/*
 * A test: does the process read the bytes of the kernel's page at a page of
 * PermissionController.apk it just faulted on? The faulting thread reads four words of it back
 * through its own memory, as the program's code would, and each is compared with the kernel's
 * page that the tables name. A word that differs is said with both values.
 */
void hosted_space_check_back(struct vm_area_struct *vma, unsigned long address)
{
	static const unsigned int offsets[] = { 0, 1024, 2048, PAGE_SIZE - 4 };
	static atomic_t checked = ATOMIC_INIT(0);
	unsigned long thread = current->thread.guest;
	unsigned long page_at = address & PAGE_MASK;
	pmd_t *pmd;
	pte_t pte;
	unsigned int i;
	u32 *kernel;

	if (!thread || !vma->vm_file ||
	    strncmp(vma->vm_file->f_path.dentry->d_name.name, "PermissionController", 20))
		return;
	pmd = table_of(vma->vm_mm, page_at);
	if (!pmd)
		return;
	pte = entry_of(pmd, page_at);
	if (!(pte_val(pte) & _PAGE_PRESENT) ||
	    (pte_pfn(pte) << PAGE_SHIFT) >= hosted_host->memory_size)
		return;
	kernel = __va(pte_pfn(pte) << PAGE_SHIFT);
	if (atomic_inc_return(&checked) == 1)
		pr_err("hosted mapped apk: pid %d (%s) reads back the APK's pages through its own memory\n",
		       task_tgid_nr(current), current->comm);
	for (i = 0; i < ARRAY_SIZE(offsets); i++) {
		unsigned long done = hosted_host->user_word(thread, page_at + offsets[i],
							    HOSTED_WORD_LOAD, 0, 0);
		u32 want = READ_ONCE(kernel[offsets[i] / 4]);

		if (!(done >> 32)) {
			pr_err_ratelimited("hosted mapped apk: pid %d (%s) could not read back %#lx of file %lu (page %lu)\n",
					   task_tgid_nr(current), current->comm,
					   page_at + offsets[i], file_inode(vma->vm_file)->i_ino,
					   vma->vm_pgoff + ((page_at - vma->vm_start) >> PAGE_SHIFT));
			return;
		}
		if ((u32)done != want)
			pr_err_ratelimited("hosted mapped apk: pid %d (%s) reads %#x at %#lx of file %lu (page %lu, byte %u), the kernel's page holds %#x\n",
					   task_tgid_nr(current), current->comm, (u32)done,
					   page_at + offsets[i], file_inode(vma->vm_file)->i_ino,
					   vma->vm_pgoff + ((page_at - vma->vm_start) >> PAGE_SHIFT),
					   offsets[i], want);
	}
}
#endif
