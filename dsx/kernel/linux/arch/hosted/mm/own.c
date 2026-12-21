// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * The pages that live in the memory of the guest process that uses them.
 *
 * The host puts a page that one process alone uses into that process's own memory, so the host
 * computer counts it as that process's and has it back as soon as it is free. The kernel hands
 * out, maps and frees such a page as any other, and the bytes stay where they are when it can:
 * its copies from and to a process (uaccess.c) are done by the host in that process's memory,
 * and a copy that a process gets of a page it writes to (copy_user_highpage) is put there.
 * Where the kernel itself touches the bytes it has them brought into its memory first, and
 * they stay there: a page it takes hold of to read or write later (flush_anon_page). A copy of
 * a whole page that the kernel moves (copy_page) stays in the process's memory, and so does a
 * copy for a process that does not run (the child of a fork), which the host keeps for the
 * process until it starts when it has none yet. An atomic operation on a word of a process
 * (futexes) is done by the process's waiting thread, where the word is (uaccess.c), and so is
 * reading or writing another process's memory. A page the kernel pinned to use for longer
 * (process_vm_readv, a disk's transfer straight to a program, io_uring's buffers) goes back into
 * the process's memory once the last pin goes (see unpinned()), and so does one a plain
 * get_user_pages() took (see after_get()). A page that a process lends the kernel that way again
 * and again stays in a piece of the kernel's memory that holds pages of that process alone (see
 * lent_again()). vmsplice copies what it is given rather than taking the program's pages into a
 * pipe.
 */

#include <linux/cacheflush.h>
#include <linux/compiler.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/fsnotify.h>
#include <linux/gfp.h>
#include <linux/highmem.h>
#include <linux/llist.h>
#include <linux/mempool.h>
#include <linux/migrate.h>
#include <linux/mm.h>
#include <linux/mmap_lock.h>
#include <linux/pagewalk.h>
#include <linux/pipe_fs_i.h>
#include <linux/preempt.h>
#include <linux/proc_fs.h>
#include <linux/rcupdate.h>
#include <linux/rmap.h>
#include <linux/sched.h>
#include <linux/sched/mm.h>
#include <linux/sched/signal.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/splice.h>
#include <linux/swap.h>
#include <linux/syscalls.h>
#include <linux/task_work.h>
#include <linux/uio.h>
#include <linux/workqueue.h>
#include <linux/xarray.h>

#include <asm/host.h>
#include <asm/own.h>
#include <asm/records.h>
#include <asm/tlbflush.h>

/*
 * These read a process's pages in ways of their own: swap when it writes one out, and KSM when
 * it compares two.
 */
#if defined(CONFIG_SWAP) || defined(CONFIG_KSM)
#error "this does not ask for the bytes of a process's page yet"
#endif

/* The entry of the page at physical address `at`, NULL where the host has none. */
static struct hosted_owner *owner_of(unsigned long at)
{
	if (!hosted_host->page_owners || at >= hosted_host->memory_size)
		return NULL;
	return &hosted_host->page_owners[at >> PAGE_SHIFT];
}

/* A new page for a process. It reads as zeros, and takes no memory before it is used. */
static void clear_for_one(void *page)
{
	struct hosted_owner *owner = owner_of(__pa(page));

	if (owner)
		WRITE_ONCE(owner->space, HOSTED_PAGE_NEW);
	else
		clear_page(page);
}

bool hosted_page_elsewhere(const void *page)
{
	struct hosted_owner *owner = owner_of(__pa(page));

	return owner && READ_ONCE(owner->space);
}

bool hosted_page_elsewhere_for(const void *page, struct mm_struct *mm)
{
	struct hosted_owner *owner = owner_of(__pa(page));
	unsigned long space;

	if (!owner)
		return false;
	space = READ_ONCE(owner->space);
	return space && space != mm->context.space;
}

/* Has the bytes of the page at `page` be in the kernel's memory, for good. */
void hosted_page_here(const void *page)
{
	struct hosted_owner *owner = owner_of(__pa(page));

	if (owner && READ_ONCE(owner->space))
		hosted_host->page_bring(__pa(page) & PAGE_MASK, current->thread.guest);
}

void flush_anon_page(struct vm_area_struct *vma, struct page *page, unsigned long address)
{
	hosted_page_here(page_to_virt(page));
}

/*
 * Has the records of the pages say they are newly allocated, as their pages may have been given
 * back to the host while they were free (records.c), and has the host make the pages ready before
 * the kernel touches them. The host would do it on the touch as well, but it reports that on the
 * stack the kernel is on, which has no room for it: what it writes there is larger than 10 KiB on
 * a processor with large registers.
 */
void arch_alloc_page(struct page *page, int order)
{
	const unsigned long *ready = hosted_host->memory_ready;
	unsigned long at = page_to_pfn(page) << PAGE_SHIFT;
	unsigned long length = PAGE_SIZE << order;
	unsigned long part;

	hosted_records_ready(page, order);
	if (!ready)
		return;
	/* What the allocation itself allocates, as it finds memory to free, is the kernel's. */
	if (in_task() && current->thread.leaves_page && !(current->flags & PF_MEMALLOC))
		return;
	/*
	 * A large folio for an anonymous mapping, which clear_user_highpage() leaves to the
	 * process. What else a fault allocates (tables, the records of slab) is not movable, and
	 * the kernel's.
	 */
	if (in_task() && order && current->thread.leaves_large &&
	    !(current->flags & PF_MEMALLOC) &&
	    is_migrate_movable(get_pageblock_migratetype(page)))
		return;
	for (part = at >> HOSTED_READY_SHIFT; part <= (at + length - 1) >> HOSTED_READY_SHIFT;
	     part++) {
		if (!test_bit(part, ready)) {
			hosted_host->memory_commit(at, length);
			return;
		}
	}
}

/*
 * A page for a process alone, which reads as zeros. The kernel does not touch it, so nothing is
 * made ready for it: its bytes will be in the process's own memory, and the host would count
 * them twice.
 */
struct folio *vma_alloc_zeroed_movable_folio(struct vm_area_struct *vma, unsigned long address)
{
	bool leaves = hosted_host->page_owners;
	struct folio *folio;

	current->thread.leaves_page = leaves;
	folio = vma_alloc_folio(GFP_HIGHUSER_MOVABLE | __GFP_CMA, 0, vma, address);
	current->thread.leaves_page = false;
	if (folio)
		clear_for_one(folio_address(folio));
	return folio;
}

/*
 * A page of a folio that is cleared for a process. One of a large folio that nothing maps yet
 * and no file holds is a process's private memory (a multi-size THP, a huge page, or one that
 * khugepaged makes): it reads as zeros and is the process's own as its small pages are, so the
 * kernel does not touch it. A small one comes here only for shared memory, which has to be in
 * the kernel's, as do the pages of hugetlbfs, which processes may share.
 */
void clear_user_highpage(struct page *page, unsigned long address)
{
	struct folio *folio = page_folio(page);

	if (hosted_host->page_owners && folio_test_large(folio) && !folio_test_hugetlb(folio) &&
	    !folio->mapping)
		clear_for_one(page_address(page));
	else
		clear_page(page_address(page));
}

static void own_page_freed(unsigned long pfn);

void arch_free_page(struct page *page, int order)
{
	unsigned long at = page_to_pfn(page) << PAGE_SHIFT;
	struct hosted_owner *owner = owner_of(at);
	unsigned long number;

	hosted_views_freed(page, order);
	/* A page given from a piece of a process's is freed alone, as it was given. */
	if (!order)
		own_page_freed(page_to_pfn(page));
	if (!owner)
		return;
	for (number = 0; number < 1UL << order; number++) {
		if (READ_ONCE(owner[number].space)) {
			hosted_host->page_drop(at, 1UL << order);
			return;
		}
	}
}

/*
 * A process wrote to a page it shares, or one it may only read, and gets a copy of its own. The
 * host puts the copy into that process's memory, where the process's own pages are, so the
 * kernel does not touch it: it would count twice and stay in the kernel's memory after the
 * process is gone. A copy for another process than the one that runs (as when a process forks)
 * is the kernel's to make.
 */
void copy_user_highpage(struct page *to, struct page *from, unsigned long address,
			struct vm_area_struct *vma)
{
	unsigned long thread = current->thread.guest;
	unsigned long at = page_to_pfn(to) << PAGE_SHIFT;
	unsigned long space = vma->vm_mm->context.space;

	if (hosted_host->page_owners) {
		if (thread && vma->vm_mm == current->mm &&
		    hosted_host->page_copy(at, page_to_pfn(from) << PAGE_SHIFT, thread))
			return;
		if (vma->vm_mm != current->mm && space &&
		    hosted_host->page_copy_for(at, page_to_pfn(from) << PAGE_SHIFT, space))
			return;
	}
	hosted_copy_user_page(page_address(to), page_address(from));
}

/*
 * The kernel moves a page (to put free memory together, or pages into a larger one). A page that
 * is a process's own is copied in that process's memory, where the copy is the process's own
 * as well; the kernel only maps it.
 */
void hosted_copy_page(void *to, const void *from)
{
	if (hosted_host->page_owners && hosted_page_elsewhere(from) &&
	    hosted_host->page_copy(__pa(to), __pa(from), 0))
		return;
	hosted_page_here(from);
	memcpy(to, from, PAGE_SIZE);
}

/*
 * Pages that go back into the memory of the one process that maps them, once the kernel is done
 * with them. A pin ends where nothing may wait (as a disk's transfer ends), so the page waits on
 * this list for a work item, which finds where the process maps it.
 */
struct going_home {
	struct llist_node node;
	struct folio *folio;
	/* The CPUs' lists of new pages let go of it once already. */
	bool drained;
};

static LLIST_HEAD(going_home);
static void send_home(struct work_struct *work);
static DECLARE_WORK(going_home_work, send_home);
/*
 * Entries of the list kept in reserve: an unpin cannot wait for memory, and a page whose entry
 * it could not have would stay in the kernel's memory.
 */
#define GOING_HOME_KEPT	256
static mempool_t *going_home_entries;

static int __init going_home_start(void)
{
	going_home_entries = mempool_create_kmalloc_pool(GOING_HOME_KEPT,
							 sizeof(struct going_home));
	return going_home_entries ? 0 : -ENOMEM;
}
core_initcall(going_home_start);

/*
 * Whether one process alone maps `folio`, and its bytes are in the kernel's memory. Of a large
 * folio, some of them: it goes home page by page (go_home()).
 */
static bool one_process_here(struct folio *folio)
{
	long page;

	if (!hosted_host->page_owners || !folio_test_anon(folio))
		return false;
	if (!folio_test_large(folio))
		return folio_mapcount(folio) == 1 && !hosted_page_elsewhere(folio_address(folio));
	if (!folio_mapped(folio) || folio_maybe_mapped_shared(folio))
		return false;
	for (page = 0; page < folio_nr_pages(folio); page++)
		if (!hosted_page_elsewhere(folio_address(folio) + page * PAGE_SIZE))
			return true;
	return false;
}

struct mapped_at {
	struct mm_struct *mm;
	unsigned long address;
};

static bool found_mapping(struct folio *folio, struct vm_area_struct *vma, unsigned long address,
			  void *arg)
{
	struct mapped_at *at = arg;

	/* The address space is held from here: the walk's lock keeps it until then. */
	if (mmget_not_zero(vma->vm_mm)) {
		at->mm = vma->vm_mm;
		at->address = address;
	}
	return false;
}

/*
 * Where the one process that maps `folio` has it, with its address space held (mmput() lets
 * go). The folio is locked.
 */
static struct mapped_at mapping_of(struct folio *folio)
{
	struct mapped_at at = {};
	struct rmap_walk_control walk = {
		.arg = &at,
		.rmap_one = found_mapping,
	};

	if (one_process_here(folio) && !folio_maybe_dma_pinned(folio))
		rmap_walk(folio, &walk);
	return at;
}

/*
 * Whether somebody besides what maps `folio` and the caller holds it: they are not done with it
 * yet. A compare of two counts, which takes no lock, maps nothing and copies nothing, so a page
 * that is still held costs next to nothing each time it is looked at again.
 */
static bool held_elsewhere(struct folio *folio)
{
	return folio_ref_count(folio) != folio_expected_ref_count(folio) + 1;
}

/* What became of a page that was to go home. */
enum home {
	/* It went, or it is no page of one process's own any more. */
	HOME_DONE,
	/* Somebody else still holds it. */
	HOME_HELD,
};

/*
 * Has the host move `folio` into the memory of the process that maps it, as the kernel moves a
 * page elsewhere: the folio is locked, its mapping becomes a migration entry, and its count is
 * frozen. A fault, a pin or a read of the process's memory (uaccess.c) that comes meanwhile
 * meets the entry and waits for the folio's lock, then finds the page in the process's memory.
 * No table's lock is held while the host waits for the process to copy the page, and the
 * process has the page again when the entry is put back. The caller holds the folio.
 */
static enum home go_home(struct folio *folio);

/*
 * A large folio goes home page by page: it is split into its pages first, which moves no byte
 * (split_folio()), and each page that is the process's then goes as a small one does. The bytes
 * stay in one place throughout, the kernel's memory until each page goes, so there is one copy.
 * The caller holds `folio`, which is the first page's afterwards.
 */
static enum home go_home_large(struct folio *folio)
{
	unsigned long pfn = folio_pfn(folio);
	long pages = folio_nr_pages(folio);
	enum home result = HOME_DONE;
	long page;
	int split;

	folio_lock(folio);
	split = folio_test_large(folio) && one_process_here(folio) ? split_folio(folio) : -EAGAIN;
	folio_unlock(folio);
	if (split)
		return one_process_here(folio) ? HOME_HELD : HOME_DONE;
	for (page = 0; page < pages; page++) {
		struct folio *one = pfn_folio(pfn + page);

		/* The others are held by their mappings alone: take hold while each goes. */
		if (page && !folio_try_get(one))
			continue;
		if (go_home(one) == HOME_HELD)
			result = HOME_HELD;
		if (page)
			folio_put(one);
	}
	return result;
}

static enum home go_home(struct folio *folio)
{
	enum home result = HOME_DONE;
	struct anon_vma *anon_vma;
	struct mapped_at at;
	int expected;

	if (folio_test_large(folio))
		return go_home_large(folio);
	if (held_elsewhere(folio))
		return HOME_HELD;
	folio_lock(folio);
	at = mapping_of(folio);
	if (!at.mm)
		goto unlock;
	/* Once more with the folio locked, as the move needs it. */
	if (held_elsewhere(folio)) {
		result = HOME_HELD;
		goto put;
	}
	/* Kept until the mapping is back, as migration keeps it. */
	anon_vma = at.mm->context.space ? folio_get_anon_vma(folio) : NULL;
	if (!anon_vma)
		goto put;
	try_to_migrate(folio, 0);
	expected = folio_expected_ref_count(folio) + 1;
	if (!folio_mapped(folio) && folio_ref_freeze(folio, expected)) {
		hosted_host->page_home(folio_pfn(folio) << PAGE_SHIFT, at.mm->context.space,
				       at.address);
		folio_ref_unfreeze(folio, expected);
	} else {
		result = HOME_HELD;
	}
	remove_migration_ptes(folio, folio, 0);
	put_anon_vma(anon_vma);
put:
	mmput_async(at.mm);
unlock:
	folio_unlock(folio);
	return result;
}

/*
 * As go_home(), and once more after the CPUs' lists of new pages let go of the page, the first
 * time one of them may hold it.
 */
static enum home go_home_entry(struct going_home *one)
{
	enum home result = go_home(one->folio);

	if (result == HOME_DONE || one->drained)
		return result;
	one->drained = true;
	lru_add_drain_all();
	return go_home(one->folio);
}

static void send_home(struct work_struct *work)
{
	struct llist_node *list = llist_del_all(&going_home);
	struct going_home *one, *next;

	llist_for_each_entry_safe(one, next, list, node) {
		go_home_entry(one);
		folio_put(one->folio);
		mempool_free(one, going_home_entries);
	}
}

static bool in_own_piece(struct folio *folio, struct mm_struct *mm);

/* Holds `folio` to send it home after a pin of it ends, when it may go. */
static bool may_go_home(struct folio *folio)
{
	/* A page in a piece of its process's is in that process's memory already. */
	if (!one_process_here(folio) || in_own_piece(folio, NULL))
		return false;
	folio_get(folio);
	return true;
}

/* The pin of `folio`, held since may_go_home(), ended. */
static void unpinned(struct folio *folio)
{
	struct going_home *one;

	/*
	 * The caller may hold locks of its own, which finding the mapping must not wait behind, so
	 * the work item does it in every case.
	 */
	one = NULL;
	if (going_home_entries && !folio_maybe_dma_pinned(folio))
		one = mempool_alloc(going_home_entries, GFP_ATOMIC);
	if (!one) {
		folio_put(folio);
		return;
	}
	one->folio = folio;
	one->drained = false;
	llist_add(&one->node, &going_home);
	schedule_work(&going_home_work);
}

/*
 * Every way a pin ends, as the linker sends the callers here (--wrap in the Makefile): the
 * kernel's own function ends the pin, and the page then goes home when it may.
 */
void __real_unpin_user_page(struct page *page);
void __real_unpin_user_pages(struct page **pages, unsigned long npages);
void __real_unpin_user_pages_dirty_lock(struct page **pages, unsigned long npages,
					bool make_dirty);
void __real_unpin_user_page_range_dirty_lock(struct page *page, unsigned long npages,
					     bool make_dirty);
void __real_unpin_user_folio(struct folio *folio, unsigned long npages);
void __real_unpin_folio(struct folio *folio);
void __real_unpin_folios(struct folio **folios, unsigned long nfolios);
void __wrap_unpin_user_page(struct page *page);
void __wrap_unpin_user_pages(struct page **pages, unsigned long npages);
void __wrap_unpin_user_pages_dirty_lock(struct page **pages, unsigned long npages,
					bool make_dirty);
void __wrap_unpin_user_page_range_dirty_lock(struct page *page, unsigned long npages,
					     bool make_dirty);
void __wrap_unpin_user_folio(struct folio *folio, unsigned long npages);
void __wrap_unpin_folio(struct folio *folio);
void __wrap_unpin_folios(struct folio **folios, unsigned long nfolios);

void __wrap_unpin_user_page(struct page *page)
{
	struct folio *folio = page_folio(page);
	bool home = may_go_home(folio);

	__real_unpin_user_page(page);
	if (home)
		unpinned(folio);
}

void __wrap_unpin_user_pages(struct page **pages, unsigned long npages)
{
	unsigned long at;

	for (at = 0; at < npages; at++)
		__wrap_unpin_user_page(pages[at]);
}

void __wrap_unpin_user_pages_dirty_lock(struct page **pages, unsigned long npages,
					bool make_dirty)
{
	unsigned long at;

	for (at = 0; at < npages; at++) {
		struct folio *folio = page_folio(pages[at]);
		bool home = may_go_home(folio);

		__real_unpin_user_pages_dirty_lock(&pages[at], 1, make_dirty);
		if (home)
			unpinned(folio);
	}
}

void __wrap_unpin_user_page_range_dirty_lock(struct page *page, unsigned long npages,
					     bool make_dirty)
{
	unsigned long at;

	for (at = 0; at < npages; at++) {
		/* By its frame number, which holds however the memmap is laid out. */
		struct page *one = pfn_to_page(page_to_pfn(page) + at);
		struct folio *folio = page_folio(one);
		bool home = may_go_home(folio);

		__real_unpin_user_page_range_dirty_lock(one, 1, make_dirty);
		if (home)
			unpinned(folio);
	}
}

void __wrap_unpin_user_folio(struct folio *folio, unsigned long npages)
{
	bool home = may_go_home(folio);

	__real_unpin_user_folio(folio, npages);
	if (home)
		unpinned(folio);
}

void __wrap_unpin_folio(struct folio *folio)
{
	bool home = may_go_home(folio);

	__real_unpin_folio(folio);
	if (home)
		unpinned(folio);
}

void __wrap_unpin_folios(struct folio **folios, unsigned long nfolios)
{
	unsigned long at;

	for (at = 0; at < nfolios; at++)
		__wrap_unpin_folio(folios[at]);
}

/*
 * Pieces of the kernel's memory that hold pages of one process alone. A page that a process
 * lends the kernel again and again (a FUSE server's buffer, which every request is read into)
 * would go home after each time and be brought back for the next: two copies of the page, and
 * two waits for the process, each time. So a page that went home after it was lent, and is lent
 * once more, moves into such a piece instead and stays there. Only that process and the kernel
 * map the piece, so it is still that process's memory: the host counts it as the process's own
 * (piece_own), and lending the page again moves nothing.
 *
 * A piece is a block of the kernel's allocator, of the size the host gives a process at once
 * (HOSTED_PIECE_SHIFT). Its pages go to the process one at a time, and those not given yet stay
 * the piece's. A page the process frees goes back to the allocator, which may hand it to anybody,
 * so the piece is let go then: the pages not given go back too, and the process's other pages
 * there move into another piece the next time it lends them. One that a page leaves when the
 * kernel moves it is let go the same way, and all of a process's go when it ends.
 */
#define PIECE_ORDER	(HOSTED_PIECE_SHIFT - PAGE_SHIFT)
#define PIECE_PAGES	(1UL << PIECE_ORDER)

struct own_piece {
	/* On its address space's list (mm->context.pieces), under own_pieces_lock. */
	struct list_head node;
	struct llist_node leaving;
	struct rcu_head rcu;
	/* The address space whose pages it holds; NULL once it is let go. Under own_pieces_lock. */
	struct mm_struct *mm;
	/* Its first page. */
	unsigned long pfn;
	/* A bit for each page not given yet. Under own_pieces_lock. */
	unsigned long kept;
	/* A bit for each page given to the process. */
	unsigned long given;
	/* Bit 0 once it is to be let go. */
	unsigned long gone;
};

/* Every piece, by its first page's frame number over PIECE_PAGES. */
static DEFINE_XARRAY_FLAGS(own_pieces, XA_FLAGS_LOCK_IRQ);
static DEFINE_SPINLOCK(own_pieces_lock);
/* Pieces that a page of left, for a work item to let go: a page may be freed anywhere. */
static LLIST_HEAD(pieces_to_let_go);
static void let_go_left(struct work_struct *work);
static DECLARE_WORK(pieces_to_let_go_work, let_go_left);

static_assert(PIECE_PAGES <= BITS_PER_LONG);

/* Whether `folio` is in a piece of `mm`'s, or of any address space's with `mm` NULL. */
static bool in_own_piece(struct folio *folio, struct mm_struct *mm)
{
	struct own_piece *piece;
	bool in;

	if (xa_empty(&own_pieces))
		return false;
	rcu_read_lock();
	piece = xa_load(&own_pieces, folio_pfn(folio) >> PIECE_ORDER);
	in = piece && !test_bit(0, &piece->gone) && (!mm || READ_ONCE(piece->mm) == mm);
	rcu_read_unlock();
	return in;
}

/* `piece`, which is off its address space's list, goes: the host is told, its pages go back. */
static void let_go(struct own_piece *piece)
{
	unsigned long flags;
	unsigned long index;

	xa_lock_irqsave(&own_pieces, flags);
	__xa_erase(&own_pieces, piece->pfn >> PIECE_ORDER);
	xa_unlock_irqrestore(&own_pieces, flags);
	hosted_host->piece_own(piece->pfn << PAGE_SHIFT, 0);
	for_each_set_bit(index, &piece->kept, PIECE_PAGES)
		__free_page(pfn_to_page(piece->pfn + index));
	kfree_rcu(piece, rcu);
}

/* Takes `piece` off its address space's list, when it is still on it. */
static void take_off(struct own_piece *piece)
{
	unsigned long flags;

	spin_lock_irqsave(&own_pieces_lock, flags);
	if (piece->mm) {
		list_del(&piece->node);
		piece->mm = NULL;
	}
	spin_unlock_irqrestore(&own_pieces_lock, flags);
}

static void let_go_left(struct work_struct *work)
{
	struct llist_node *list = llist_del_all(&pieces_to_let_go);
	struct own_piece *piece, *next;

	/*
	 * Each was marked gone here first, so it is this work's to let go, also when
	 * hosted_own_pieces_end() took it off already.
	 */
	llist_for_each_entry_safe(piece, next, list, leaving) {
		take_off(piece);
		let_go(piece);
	}
}

/* The page `pfn` was freed. A piece it was given from is not one process's alone any more. */
static void own_page_freed(unsigned long pfn)
{
	struct own_piece *piece;

	if (xa_empty(&own_pieces))
		return;
	rcu_read_lock();
	piece = xa_load(&own_pieces, pfn >> PIECE_ORDER);
	if (piece && test_bit(pfn - piece->pfn, &piece->given) &&
	    !test_and_set_bit(0, &piece->gone)) {
		llist_add(&piece->leaving, &pieces_to_let_go);
		schedule_work(&pieces_to_let_go_work);
	}
	rcu_read_unlock();
}

void hosted_own_pieces_end(struct mm_struct *mm)
{
	struct own_piece *piece, *next;
	unsigned long flags;
	LIST_HEAD(ending);

	spin_lock_irqsave(&own_pieces_lock, flags);
	list_for_each_entry_safe(piece, next, &mm->context.pieces, node) {
		list_del(&piece->node);
		piece->mm = NULL;
		/* One that a page left already waits for the work item, which lets it go. */
		if (!test_and_set_bit(0, &piece->gone))
			list_add(&piece->node, &ending);
	}
	spin_unlock_irqrestore(&own_pieces_lock, flags);
	list_for_each_entry_safe(piece, next, &ending, node)
		let_go(piece);
}

#define PIECE_GFP	(GFP_HIGHUSER | __GFP_NORETRY | __GFP_NOWARN)

/*
 * The pages of a piece that are not given yet are committed, but nothing touches them: nothing
 * zeroes them when the block is split, and a page is written only when it is given, by the move
 * that copies a whole page into it. So the host backs them with no memory, and the piece's
 * commitment is a charge only. Where something did touch them (an allocator that fills or checks
 * new pages, init_on_alloc or page poisoning, or a move that copied and then failed), the host
 * forgets what is in them, and they read as zeros and take no memory again.
 */
static void untouched(unsigned long pfn, unsigned long pages)
{
	hosted_host->memory_free(pfn << PAGE_SHIFT, pages << PAGE_SHIFT);
}

/*
 * Has the part of the kernel's memory that the page `pfn` is in be ready before a move writes
 * the page, as arch_alloc_page() does: a piece whose pages were all not given may not be.
 */
static void ready_to_give(unsigned long pfn)
{
	const unsigned long *ready = hosted_host->memory_ready;
	unsigned long at = pfn << PAGE_SHIFT;

	if (ready && !test_bit(at >> HOSTED_READY_SHIFT, ready))
		hosted_host->memory_commit(at, PAGE_SIZE);
}

/* A page of a piece of `mm`'s, for a page of `mm`'s to move to. NULL when there is none. */
static struct folio *own_piece_page(struct mm_struct *mm)
{
	struct own_piece *piece = NULL, *one;
	unsigned long flags;
	unsigned long index;
	struct folio *folio;
	struct page *pages;

	if (!mm->context.space)
		return NULL;
	spin_lock_irqsave(&own_pieces_lock, flags);
	list_for_each_entry(one, &mm->context.pieces, node) {
		if (one->kept && !test_bit(0, &one->gone)) {
			piece = one;
			break;
		}
	}
	if (piece)
		goto give;
	spin_unlock_irqrestore(&own_pieces_lock, flags);

	piece = kmalloc(sizeof(*piece), GFP_KERNEL);
	if (!piece)
		return NULL;
	/* A block of the allocator starts where a piece does, as its size is a power of two. */
	pages = alloc_pages(PIECE_GFP, PIECE_ORDER);
	if (!pages) {
		kfree(piece);
		return NULL;
	}
	split_page(pages, PIECE_ORDER);
	/* The first is given now, and the move writes all of it. */
	if (want_init_on_alloc(PIECE_GFP) || page_poisoning_enabled_static())
		untouched(page_to_pfn(pages) + 1, PIECE_PAGES - 1);
	piece->mm = mm;
	piece->pfn = page_to_pfn(pages);
	piece->kept = PIECE_PAGES == BITS_PER_LONG ? ~0UL : BIT(PIECE_PAGES) - 1;
	piece->given = 0;
	piece->gone = 0;
	if (xa_insert_irq(&own_pieces, piece->pfn >> PIECE_ORDER, piece, GFP_KERNEL)) {
		for (index = 0; index < PIECE_PAGES; index++)
			__free_page(pages + index);
		kfree(piece);
		return NULL;
	}
	hosted_host->piece_own(piece->pfn << PAGE_SHIFT, mm->context.space);
	spin_lock_irqsave(&own_pieces_lock, flags);
	list_add(&piece->node, &mm->context.pieces);
give:
	index = __ffs(piece->kept);
	piece->kept &= ~BIT(index);
	set_bit(index, &piece->given);
	spin_unlock_irqrestore(&own_pieces_lock, flags);
	ready_to_give(piece->pfn + index);
	folio = pfn_folio(piece->pfn + index);
	/* A page that moves here was lent again; it is still one when the piece is let go. */
	set_bit(PG_arch_1, &folio->flags.f);
	return folio;
}

/* `folio`, from own_piece_page(), was not used. */
static void own_piece_page_back(struct folio *folio)
{
	unsigned long pfn = folio_pfn(folio);
	struct own_piece *piece;
	unsigned long flags;
	bool kept = false;

	clear_bit(PG_arch_1, &folio->flags.f);
	/* A move may have copied into it before it failed; nobody else has it yet. */
	untouched(pfn, 1);
	rcu_read_lock();
	spin_lock_irqsave(&own_pieces_lock, flags);
	piece = xa_load(&own_pieces, pfn >> PIECE_ORDER);
	/* A piece that is let go has its pages not given go back; this one goes with them. */
	if (piece && piece->mm) {
		clear_bit(pfn - piece->pfn, &piece->given);
		piece->kept |= BIT(pfn - piece->pfn);
		kept = true;
	}
	spin_unlock_irqrestore(&own_pieces_lock, flags);
	rcu_read_unlock();
	if (!kept)
		folio_put(folio);
}

/* The page a page moves to (migrate_pages()), and what to do with it when it does not. */
struct own_piece_target {
	struct folio *folio;
};

static struct folio *own_piece_target_take(struct folio *from, unsigned long target)
{
	struct own_piece_target *to = (struct own_piece_target *)target;
	struct folio *folio = to->folio;

	to->folio = NULL;
	return folio;
}

static void own_piece_target_back(struct folio *folio, unsigned long target)
{
	((struct own_piece_target *)target)->folio = folio;
}

/*
 * Moves a page of one process that went home once after it was lent, and is lent again, into a
 * piece of that process's, where it stays. The kernel moves it as it moves any page
 * (migrate_pages()), from the kernel's memory, where the lending brought it, to the piece, which
 * is the kernel's memory too: the copy is the kernel's own, and the process waits for nothing.
 * Without a piece it goes home as a page lent once does. The entry's hold of the page goes with
 * HOME_DONE, and stays with HOME_HELD.
 */
static enum home lent_again(struct going_home *one)
{
	struct folio *folio = one->folio;
	struct own_piece_target to;
	struct mapped_at at;
	LIST_HEAD(moving);
	enum home result;

	/* A large folio goes home page by page first; a piece takes pages one at a time. */
	if (folio_test_large(folio)) {
		result = go_home_entry(one);
		if (result == HOME_DONE)
			folio_put(folio);
		return result;
	}
	if (held_elsewhere(folio)) {
		if (one->drained)
			return HOME_HELD;
		/* The CPUs' lists of new pages may hold it, the first time. */
		one->drained = true;
		lru_add_drain_all();
		if (held_elsewhere(folio))
			return HOME_HELD;
	}
	folio_lock(folio);
	at = mapping_of(folio);
	folio_unlock(folio);
	if (!at.mm) {
		folio_put(folio);
		return HOME_DONE;
	}
	to.folio = own_piece_page(at.mm);
	if (!to.folio) {
		mmput_async(at.mm);
		result = go_home_entry(one);
		if (result == HOME_DONE)
			folio_put(folio);
		return result;
	}
	if (!isolate_folio_to_list(folio, &moving)) {
		own_piece_page_back(to.folio);
		mmput_async(at.mm);
		return HOME_HELD;
	}
	/* The isolation holds it now. A move wants no hold but that and the mappings'. */
	folio_put(folio);
	migrate_pages(&moving, own_piece_target_take, own_piece_target_back, (unsigned long)&to,
		      MIGRATE_SYNC, MR_LONGTERM_PIN, NULL);
	/* One that did not move, as somebody took hold of it meanwhile, waits for its next lend. */
	putback_movable_pages(&moving);
	if (to.folio)
		own_piece_page_back(to.folio);
	mmput_async(at.mm);
	return HOME_DONE;
}

/*
 * Pages that a plain get_user_pages() brought into the kernel's memory for a while (a FUSE
 * server's buffer as it reads a request, a MSG_ZEROCOPY send, a socket map's message). Their
 * holders let go with put_page(), which no code of this architecture sees, so the task that took
 * them sends them home when it returns to its program: by then most holders are done. A page
 * lent before goes to a piece of its process's instead (lent_again()), and one there already is
 * left where it is (got()).
 *
 * A page still held at a return is looked at again at the task's next return. That look is
 * held_elsewhere(), a compare of the page's count with what its mappings hold: no lock, no
 * mapping taken away, no copy. So a holder that keeps a page for long costs its task a few loads
 * a return, and the page moves once, when it is let go. A thread of the kernel and an I/O worker
 * do not return to a program, so their pages wait for the next task that takes one.
 */
static LLIST_HEAD(held_by_get);

static void after_get(struct callback_head *work);

static void arm_after_get(void)
{
	struct thread_struct *thread = &current->thread;

	if ((current->flags & (PF_KTHREAD | PF_IO_WORKER)) || thread->home_armed)
		return;
	init_task_work(&thread->home_work, after_get);
	if (!task_work_add(current, &thread->home_work, TWA_RESUME))
		thread->home_armed = true;
}

static void after_get(struct callback_head *work)
{
	struct llist_node *list = llist_del_all(&held_by_get);
	struct going_home *one, *next;
	bool left = false;

	current->thread.home_armed = false;
	llist_for_each_entry_safe(one, next, list, node) {
		struct folio *folio = one->folio;

		if (test_bit(PG_arch_1, &folio->flags.f)) {
			if (lent_again(one) == HOME_HELD) {
				llist_add(&one->node, &held_by_get);
				left = true;
				continue;
			}
		} else {
			if (go_home_entry(one) == HOME_HELD) {
				llist_add(&one->node, &held_by_get);
				left = true;
				continue;
			}
			/* The next time it is lent, it is lent again. */
			set_bit(PG_arch_1, &folio->flags.f);
			folio_put(folio);
		}
		mempool_free(one, going_home_entries);
	}
	if (left)
		arm_after_get();
}

/*
 * Holds the pages that `count` pages from `pages` are, of a process alone and in the kernel's
 * memory, to send them home or to a piece of their process's. A page in a piece of the lending
 * process's stays where it is.
 */
static void got(struct page **pages, unsigned long count)
{
	bool any = false;
	unsigned long at;

	for (at = 0; at < count; at++) {
		struct folio *folio = page_folio(pages[at]);
		struct going_home *one;

		if (!one_process_here(folio) || in_own_piece(folio, current->mm))
			continue;
		one = mempool_alloc(going_home_entries, GFP_ATOMIC);
		if (!one)
			break;
		folio_get(folio);
		one->folio = folio;
		one->drained = false;
		llist_add(&one->node, &held_by_get);
		any = true;
	}
	if (any)
		arm_after_get();
}

ssize_t __real_iov_iter_get_pages2(struct iov_iter *i, struct page **pages, size_t maxsize,
				   unsigned int maxpages, size_t *start);
ssize_t __real_iov_iter_get_pages_alloc2(struct iov_iter *i, struct page ***pages,
					 size_t maxsize, size_t *start);
ssize_t __wrap_iov_iter_get_pages2(struct iov_iter *i, struct page **pages, size_t maxsize,
				   unsigned int maxpages, size_t *start);
ssize_t __wrap_iov_iter_get_pages_alloc2(struct iov_iter *i, struct page ***pages,
					 size_t maxsize, size_t *start);

ssize_t __wrap_iov_iter_get_pages2(struct iov_iter *i, struct page **pages, size_t maxsize,
				   unsigned int maxpages, size_t *start)
{
	bool user = user_backed_iter(i);
	ssize_t length = __real_iov_iter_get_pages2(i, pages, maxsize, maxpages, start);

	if (user && length > 0 && going_home_entries)
		got(pages, DIV_ROUND_UP(length + *start, PAGE_SIZE));
	return length;
}

ssize_t __wrap_iov_iter_get_pages_alloc2(struct iov_iter *i, struct page ***pages,
					 size_t maxsize, size_t *start)
{
	bool user = user_backed_iter(i);
	ssize_t length = __real_iov_iter_get_pages_alloc2(i, pages, maxsize, start);

	if (user && length > 0 && going_home_entries)
		got(*pages, DIV_ROUND_UP(length + *start, PAGE_SIZE));
	return length;
}

/*
 * vmsplice into a pipe would put a program's own pages into the pipe, held for as long as the
 * pipe keeps them, where the kernel reads them. Each page is copied into a page of the pipe's
 * own instead. The rest is vmsplice's own way, so a program sees what it would: a buffer for each
 * part of a page it gave, as many as the pipe takes now, the count of what went, and the same
 * waiting, EAGAIN, EPIPE and SIGPIPE. Reading from a pipe into a program is the kernel's own
 * call.
 */
long __real_sys_vmsplice(int fd, const struct iovec __user *uiov, unsigned long nr_segs,
			 unsigned int flags);
long __wrap_sys_vmsplice(int fd, const struct iovec __user *uiov, unsigned long nr_segs,
			 unsigned int flags);

static void copied_page_release(struct pipe_inode_info *pipe, struct pipe_buffer *buf)
{
	put_page(buf->page);
}

/* A page given as a gift may be taken as it is: it is the pipe's own copy. */
static bool copied_page_try_steal(struct pipe_inode_info *pipe, struct pipe_buffer *buf)
{
	return (buf->flags & PIPE_BUF_FLAG_GIFT) && generic_pipe_buf_try_steal(pipe, buf);
}

static const struct pipe_buf_operations copied_page_ops = {
	.release	= copied_page_release,
	.try_steal	= copied_page_try_steal,
	.get		= generic_pipe_buf_get,
};

/* As splice.c's: a pipe with no space waits, or says why it does not. */
static int wait_for_space(struct pipe_inode_info *pipe, unsigned int flags)
{
	for (;;) {
		if (unlikely(!pipe->readers)) {
			send_sig(SIGPIPE, current, 0);
			return -EPIPE;
		}
		if (!pipe_is_full(pipe))
			return 0;
		if (flags & SPLICE_F_NONBLOCK)
			return -EAGAIN;
		if (signal_pending(current))
			return -ERESTARTSYS;
		pipe_wait_writable(pipe);
	}
}

/* Where the next bytes the program gives are, and how many of them lie in one page. */
static unsigned long next_part(const struct iov_iter *from, size_t *length)
{
	const struct iovec *part = iter_iov(from);
	size_t skip = from->iov_offset;
	unsigned long nr = from->nr_segs;
	unsigned long at;

	if (!iter_is_ubuf(from)) {
		while (nr > 1 && part->iov_len == skip) {
			part++;
			nr--;
			skip = 0;
		}
	}
	at = (unsigned long)part->iov_base + skip;
	*length = min_t(size_t, iter_is_ubuf(from) ? iov_iter_count(from) : part->iov_len - skip,
			PAGE_SIZE - offset_in_page(at));
	return at;
}

/* As splice.c's iter_to_pipe(), with a copy of each part of a page in place of the page. */
static ssize_t copy_to_pipe(struct iov_iter *from, struct pipe_inode_info *pipe,
			    unsigned int buf_flag)
{
	struct pipe_buffer buf = {
		.ops = &copied_page_ops,
		.flags = buf_flag,
	};
	ssize_t total = 0, ret = 0;

	while (iov_iter_count(from)) {
		size_t length, copied;
		unsigned long at = next_part(from, &length);

		buf.page = alloc_page(GFP_HIGHUSER);
		if (!buf.page) {
			ret = -ENOMEM;
			break;
		}
		buf.offset = offset_in_page(at);
		buf.len = length;
		copied = copy_page_from_iter(buf.page, buf.offset, length, from);
		if (copied != length) {
			/* A page the program cannot give, as getting its page fails. */
			iov_iter_revert(from, copied);
			put_page(buf.page);
			ret = -EFAULT;
			break;
		}
		ret = add_to_pipe(pipe, &buf);
		if (unlikely(ret < 0)) {
			/* add_to_pipe() let go of the page. */
			iov_iter_revert(from, length);
			break;
		}
		total += ret;
	}
	return total ? total : ret;
}

long __wrap_sys_vmsplice(int fd, const struct iovec __user *uiov, unsigned long nr_segs,
			 unsigned int flags)
{
	struct iovec iovstack[UIO_FASTIOV];
	struct iovec *iov = iovstack;
	struct pipe_inode_info *pipe;
	struct iov_iter iter;
	struct file *file;
	ssize_t done;

	if (!hosted_host->page_owners || (flags & ~SPLICE_F_ALL))
		return __real_sys_vmsplice(fd, uiov, nr_segs, flags);
	file = fget(fd);
	if (!file)
		return -EBADF;
	pipe = file->f_mode & FMODE_WRITE ? get_pipe_info(file, true) : NULL;
	if (!pipe) {
		fput(file);
		return __real_sys_vmsplice(fd, uiov, nr_segs, flags);
	}
	done = import_iovec(ITER_SOURCE, uiov, nr_segs, ARRAY_SIZE(iovstack), &iov, &iter);
	if (done < 0)
		goto out;
	done = 0;
	if (iov_iter_count(&iter)) {
		/* As splice.c's pipe_clear_nowait(): others' waiting on the pipe is as vmsplice leaves it. */
		fmode_t mode = READ_ONCE(file->f_mode);

		while ((mode & FMODE_NOWAIT) &&
		       !try_cmpxchg(&file->f_mode, &mode, mode & ~FMODE_NOWAIT))
			;
		pipe_lock(pipe);
		done = wait_for_space(pipe, flags);
		if (!done)
			done = copy_to_pipe(&iter, pipe, flags & SPLICE_F_GIFT ? PIPE_BUF_FLAG_GIFT : 0);
		pipe_unlock(pipe);
		if (done > 0) {
			smp_mb();
			if (waitqueue_active(&pipe->rd_wait))
				wake_up_interruptible(&pipe->rd_wait);
			kill_fasync(&pipe->fasync_readers, SIGIO, POLL_IN);
			fsnotify_modify(file);
		}
	}
	kfree(iov);
out:
	fput(file);
	return done;
}

/*
 * /proc/hosted_anon: where the bytes of the reading process's private pages are, for its own
 * checks and measurements. It reads as five numbers of 64 bits. The first four count pages that
 * the process maps: those in its own memory, those that are zeros nobody wrote yet (which become
 * its own when it does), those in the kernel's memory, and those of them all that are part of a
 * large folio. The fifth is 1 where processes have memory of their own, and 0 on a host that
 * keeps all of it in the kernel's.
 */
struct whose {
	unsigned long own;
	unsigned long fresh;
	unsigned long kernel;
	unsigned long large;
};

static void whose_page(struct whose *whose, unsigned long pfn)
{
	struct hosted_owner *owner = owner_of(pfn << PAGE_SHIFT);
	struct folio *folio = pfn_folio(pfn);
	unsigned long space = owner ? READ_ONCE(owner->space) : 0;

	if (!folio_test_anon(folio))
		return;
	if (space == HOSTED_PAGE_NEW)
		whose->fresh++;
	else if (space)
		whose->own++;
	else
		whose->kernel++;
	if (folio_test_large(folio))
		whose->large++;
}

static int whose_pte(pte_t *pte, unsigned long address, unsigned long next, struct mm_walk *walk)
{
	pte_t entry = ptep_get(pte);

	if (pte_present(entry) && !pte_special(entry) && pfn_valid(pte_pfn(entry)))
		whose_page(walk->private, pte_pfn(entry));
	return 0;
}

static int whose_pmd(pmd_t *pmd, unsigned long address, unsigned long next, struct mm_walk *walk)
{
	spinlock_t *lock = pmd_trans_huge_lock(pmd, walk->vma);
	unsigned long pfn;

	if (!lock)
		return 0;
	if (pmd_present(*pmd))
		for (pfn = pmd_pfn(*pmd) + ((address & ~PMD_MASK) >> PAGE_SHIFT);
		     address < next; address += PAGE_SIZE, pfn++)
			whose_page(walk->private, pfn);
	spin_unlock(lock);
	/* Its pages are counted: the walk does not split it to look at them one by one. */
	walk->action = ACTION_CONTINUE;
	return 0;
}

static const struct mm_walk_ops whose_walk = {
	.pmd_entry = whose_pmd,
	.pte_entry = whose_pte,
	.walk_lock = PGWALK_RDLOCK,
};

static ssize_t whose_read(struct file *file, char __user *buffer, size_t length, loff_t *at)
{
	struct mm_struct *mm = get_task_mm(current);
	struct whose whose = {};
	unsigned long counts[5];
	int error;

	if (!mm)
		return -ESRCH;
	error = mmap_read_lock_killable(mm);
	if (!error) {
		walk_page_range(mm, 0, TASK_SIZE, &whose_walk, &whose);
		mmap_read_unlock(mm);
	}
	mmput(mm);
	if (error)
		return error;
	counts[0] = whose.own;
	counts[1] = whose.fresh;
	counts[2] = whose.kernel;
	counts[3] = whose.large;
	counts[4] = !!hosted_host->page_owners;
	return simple_read_from_buffer(buffer, length, at, counts, sizeof(counts));
}

static const struct proc_ops whose_ops = {
	.proc_read = whose_read,
	.proc_lseek = default_llseek,
};

static int __init whose_start(void)
{
	return proc_create("hosted_anon", 0444, NULL, &whose_ops) ? 0 : -ENOMEM;
}
late_initcall(whose_start);
