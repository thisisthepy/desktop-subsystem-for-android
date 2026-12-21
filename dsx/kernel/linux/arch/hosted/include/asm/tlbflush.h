/* SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0 */
#ifndef _ASM_HOSTED_TLBFLUSH_H
#define _ASM_HOSTED_TLBFLUSH_H

/*
 * No processor reads the kernel's page tables: they are the kernel's record of what an
 * address space holds. What takes the place of the translation cache is the memory attached
 * to a compartment, so "flush" here means "detach what the tables no longer say".
 */

#include <linux/types.h>

struct mm_struct;
struct page;
struct vm_area_struct;

/*
 * Make what the host holds for `mm` from `start` to `end` what the tables say. A page the
 * tables hold is attached only for what the kernel has already seen done with it: a page
 * that was not used yet is not attached, and one that was not written yet is attached
 * without writing. The first use or write then comes to the kernel as a fault, which is how
 * it learns of them with no processor to mark its tables.
 */
void hosted_space_sync(struct mm_struct *mm, unsigned long start, unsigned long end);

/* Whether the tables hold a page at `address` that this process has not used yet. */
bool hosted_page_unused(struct mm_struct *mm, unsigned long address);

/* Whether the tables hold a page at `address` attached for `access` (HOSTED_ACCESS_*). */
bool hosted_page_attached(struct mm_struct *mm, unsigned long address, unsigned int access);

/*
 * The process used the page at `address`, which the tables already held: attach it, and with
 * it the pages around it that the tables hold too.
 */
void hosted_space_around(struct vm_area_struct *vma, unsigned long address);

#ifdef CONFIG_HOSTED_TEST_MAPPED_APK
/* Compares what the process reads at the page of `address` with the kernel's page (a test). */
void hosted_space_check_back(struct vm_area_struct *vma, unsigned long address);
/* Says a page freed while the host was last told that a space shows it (a test). */
void hosted_views_freed(struct page *page, int order);
#else
static inline void hosted_space_check_back(struct vm_area_struct *vma, unsigned long address) {}
static inline void hosted_views_freed(struct page *page, int order) {}
#endif

void flush_tlb_all(void);
void flush_tlb_mm(struct mm_struct *mm);
void flush_tlb_page(struct vm_area_struct *vma, unsigned long address);
void flush_tlb_range(struct vm_area_struct *vma, unsigned long start, unsigned long end);
void flush_tlb_kernel_range(unsigned long start, unsigned long end);

#endif
